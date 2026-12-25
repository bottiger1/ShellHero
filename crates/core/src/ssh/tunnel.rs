//! Port forwarding. Each tunnel belongs to one connection.

use std::sync::{Arc, Mutex};

use russh::client::Handle;
use tokio::{
    io::{AsyncRead, AsyncWrite, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinSet,
    time::timeout,
};

use super::{Client, socks};
use crate::store::{Tunnel, TunnelKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TunnelState {
    Off,
    On,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TunnelStatus {
    pub id: u64,
    pub tunnel: Tunnel,
    pub state: TunnelState,
    /// Why the latest connection through a working tunnel failed.
    pub last_error: Option<String>,
}

/// Where connections arriving at a port on the server should go.
struct Incoming {
    id: u64,
    addr: String,
    port: u32,
    host: String,
    target_port: u16,
    tasks: JoinSet<()>,
}

/// Shared with the connection's handler, which receives the server's channels.
#[derive(Clone, Default)]
pub(super) struct Remotes(Arc<Mutex<Vec<Incoming>>>);

type Notes = mpsc::UnboundedSender<(u64, String)>;

impl Remotes {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Incoming>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Finds the tunnel a new channel belongs to and runs `work` as part of it.
    pub(super) fn route<F: Future<Output = ()> + Send + 'static>(
        &self,
        addr: &str,
        port: u32,
        work: impl FnOnce(u64, String, u16) -> F,
    ) {
        let mut all = self.lock();
        // Servers may report the address differently from how it was requested.
        let found = all
            .iter()
            .position(|i| i.port == port && i.addr == addr)
            .or_else(|| all.iter().position(|i| i.port == port));
        if let Some(i) = found {
            let entry = &mut all[i];
            while entry.tasks.try_join_next().is_some() {}
            entry.tasks.spawn(work(entry.id, entry.host.clone(), entry.target_port));
        }
    }
}

struct Entry {
    status: TunnelStatus,
    /// Dropping this stops the listener and every connection through it.
    running: Option<JoinSet<()>>,
}

pub(super) struct Tunnels {
    handle: Arc<Handle<Client>>,
    remotes: Remotes,
    notes: Notes,
    entries: Vec<Entry>,
    next_id: u64,
}

fn listen_host(addr: &str) -> &str {
    match addr.trim() {
        "" | "localhost" => "127.0.0.1",
        "*" => "0.0.0.0",
        other => other.trim_matches(['[', ']']),
    }
}

fn listen_error(e: &std::io::Error, port: u16) -> String {
    match e.kind() {
        std::io::ErrorKind::AddrInUse => {
            format!("port {port} is already in use, maybe by another tab or program")
        }
        std::io::ErrorKind::PermissionDenied => format!("Windows does not allow listening on port {port}"),
        std::io::ErrorKind::AddrNotAvailable => "this PC does not have that listen address".into(),
        _ => e.to_string(),
    }
}

/// How long the server may take to answer. The tab waits meanwhile.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 1 } else { 10 });

impl Tunnels {
    pub(super) fn new(handle: Arc<Handle<Client>>, remotes: Remotes, notes: Notes, tunnels: Vec<Tunnel>) -> Self {
        let mut all = Self { handle, remotes, notes, entries: Vec::new(), next_id: 0 };
        for tunnel in tunnels {
            all.add(tunnel);
        }
        all
    }

    pub(super) fn add(&mut self, tunnel: Tunnel) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let status = TunnelStatus { id, tunnel, state: TunnelState::Off, last_error: None };
        self.entries.push(Entry { status, running: None });
        id
    }

    pub(super) fn auto_start(&self) -> Vec<u64> {
        self.entries.iter().filter(|e| e.status.tunnel.auto_start).map(|e| e.status.id).collect()
    }

    pub(super) fn statuses(&self) -> Vec<TunnelStatus> {
        self.entries.iter().map(|e| e.status.clone()).collect()
    }

    pub(super) fn note(&mut self, id: u64, text: String) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.status.id == id) {
            e.status.last_error = Some(text);
        }
    }

    pub(super) async fn remove(&mut self, id: u64) {
        self.stop(id).await;
        self.entries.retain(|e| e.status.id != id);
    }

    pub(super) async fn stop(&mut self, id: u64) {
        let Some(e) = self.entries.iter_mut().find(|e| e.status.id == id) else { return };
        if let Some(mut tasks) = e.running.take() {
            // Waiting makes sure the port is free again before saying so.
            tasks.shutdown().await;
        }
        e.status.state = TunnelState::Off;
        e.status.last_error = None;
        let gone = {
            let mut all = self.remotes.lock();
            all.iter().position(|i| i.id == id).map(|i| all.remove(i))
        };
        if let Some(gone) = gone {
            let _ = timeout(PATIENCE, self.handle.cancel_tcpip_forward(gone.addr.clone(), gone.port)).await;
        }
    }

    pub(super) async fn start(&mut self, id: u64) {
        let Some(i) = self.entries.iter().position(|e| e.status.id == id) else { return };
        if self.entries[i].status.state == TunnelState::On {
            return;
        }
        let tunnel = self.entries[i].status.tunnel.clone();
        let result = match tunnel.kind {
            TunnelKind::Remote => self.start_remote(id, &tunnel).await.map(|()| None),
            _ => self.start_listener(id, &tunnel).await.map(Some),
        };
        let e = &mut self.entries[i];
        e.status.last_error = None;
        e.status.state = match result {
            Ok(tasks) => {
                e.running = tasks;
                TunnelState::On
            }
            Err(reason) => TunnelState::Failed(reason),
        };
    }

    async fn start_remote(&self, id: u64, t: &Tunnel) -> Result<(), String> {
        let addr = match t.listen_addr.trim() {
            // Blank asks for every interface in the protocol, so it takes an explicit `*`.
            "*" => String::new(),
            "" => "localhost".into(),
            other => other.trim_matches(['[', ']']).to_owned(),
        };
        // Registered first, because connections can arrive before the reply does.
        self.remotes.lock().push(Incoming {
            id,
            addr: addr.clone(),
            port: t.listen_port.into(),
            host: t.target_host.clone(),
            target_port: t.target_port,
            tasks: JoinSet::new(),
        });
        let answer = timeout(PATIENCE, self.handle.tcpip_forward(addr, t.listen_port.into())).await;
        match answer {
            Err(_) => {
                self.remotes.lock().retain(|i| i.id != id);
                Err("the server did not answer the request to listen".into())
            }
            Ok(Ok(chosen)) => {
                if t.listen_port == 0
                    && let Some(i) = self.remotes.lock().iter_mut().find(|i| i.id == id)
                {
                    i.port = chosen;
                }
                Ok(())
            }
            Ok(Err(_)) => {
                self.remotes.lock().retain(|i| i.id != id);
                Err(format!(
                    "the server refused to listen on port {}. It may be in use, or not allowed",
                    t.listen_port
                ))
            }
        }
    }

    async fn start_listener(&self, id: u64, t: &Tunnel) -> Result<JoinSet<()>, String> {
        let listener = TcpListener::bind((listen_host(&t.listen_addr), t.listen_port))
            .await
            .map_err(|e| listen_error(&e, t.listen_port))?;
        let (handle, notes) = (self.handle.clone(), self.notes.clone());
        let target = (t.kind == TunnelKind::Local).then(|| (t.target_host.clone(), t.target_port));
        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => match accepted {
                        Ok((socket, from)) => {
                            let (handle, notes, target) = (handle.clone(), notes.clone(), target.clone());
                            connections.spawn(async move {
                                if let Err(e) = outgoing(&handle, socket, from, target).await {
                                    let _ = notes.send((id, e));
                                }
                            });
                        }
                        // Usually one client that gave up. Avoid spinning if it is worse.
                        Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
                    },
                    Some(_) = connections.join_next() => {}
                }
            }
        });
        Ok(tasks)
    }
}

/// Carries one connection from this PC to the server.
async fn outgoing(
    handle: &Handle<Client>,
    mut socket: TcpStream,
    from: std::net::SocketAddr,
    target: Option<(String, u16)>,
) -> Result<(), String> {
    let _ = socket.set_nodelay(true);
    let (version, host, port) = match target {
        Some((host, port)) => (None, host, port),
        None => {
            let wanted = tokio::time::timeout(std::time::Duration::from_secs(30), socks::accept(&mut socket));
            let (v, host, port) = wanted.await.map_err(|_| "a program connected but asked for nothing")?.map_err(|e| e.to_string())?;
            (Some(v), host, port)
        }
    };
    let opened = handle
        .channel_open_direct_tcpip(host.clone(), port.into(), from.ip().to_string(), from.port().into())
        .await;
    if let Some(version) = version {
        socks::answer(&mut socket, version, opened.is_ok()).await.map_err(|e| e.to_string())?;
    }
    let channel = opened.map_err(|_| format!("the server could not connect to {host} port {port}"))?;
    carry(channel.into_stream(), socket).await;
    Ok(())
}

pub(super) async fn carry(mut channel: impl AsyncRead + AsyncWrite + Unpin, mut socket: TcpStream) {
    // Either side closing early is normal.
    let _ = copy_bidirectional(&mut channel, &mut socket).await;
}
