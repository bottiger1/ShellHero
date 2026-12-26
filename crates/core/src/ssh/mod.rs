//! One SSH connection: reaching the server, checking it, logging in, the shell and tunnels.

mod auth;
mod kex;
pub mod known_hosts;
mod link;
pub mod sftp;
mod socks;
mod tunnel;

use std::{
    os::windows::io::AsSocket as _,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use russh::{
    AlgorithmKind, Channel, ChannelMsg, ChannelOpenFailure, Disconnect,
    client::{self, ChannelOpenHandle, DisconnectReason, Msg},
    keys::{HashAlg, PublicKeyOrCertificate},
};
use tokio::{
    io::{AsyncWriteExt, BufReader, copy, copy_buf, split},
    net::TcpStream,
    sync::{OwnedSemaphorePermit, mpsc, oneshot, watch},
    task::JoinSet,
};
use zeroize::Zeroizing;

use crate::store::{KeyChoice, PqMode, Proxy, Secret, Server, Settings, StoredKey, Tunnel};
use known_hosts::{KnownHosts, Verdict};
pub use kex::{Advice, advice, is_post_quantum, methods};
pub use link::Link;
pub use tunnel::{TunnelState, TunnelStatus};

/// Messages that only say it ended. A better reason replaces them when there is one.
const LOST: &str = "The connection was lost.";
const CLOSED: &str = "The server closed the connection.";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a server may stay silent before login, not counting time spent on questions.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Everything needed to connect, with global settings already applied.
#[derive(Clone, Debug)]
pub struct Options {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<Secret>,
    pub key: Option<LoginKey>,
    pub passphrase: Option<Secret>,
    pub proxy: Option<Proxy>,
    pub post_quantum: PqMode,
    /// Names of methods never to use.
    pub rejected: Vec<String>,
    pub keepalive: Option<Duration>,
    pub nagle: bool,
    pub tunnels: Vec<Tunnel>,
    /// Only for the server's files: no shell and no tunnels.
    pub files: bool,
    pub known_hosts: KnownHosts,
    pub cols: u16,
    pub rows: u16,
    #[cfg(test)]
    pub panic: bool,
}

/// The private key to log in with.
#[derive(Clone, Debug)]
pub enum LoginKey {
    File(PathBuf),
    Stored(StoredKey),
    /// It was deleted.
    Gone,
}

impl Options {
    pub fn new(server: &Server, settings: &Settings, keys: &[StoredKey], known_hosts: &KnownHosts) -> Self {
        let stored = |id: &String| keys.iter().find(|k| k.id == *id).map_or(LoginKey::Gone, |k| LoginKey::Stored(k.clone()));
        let user = if server.fill_username { server.username.trim().into() } else { String::new() };
        let password = server.password.clone().filter(|_| server.fill_password);
        let (key, passphrase) = match &server.key {
            _ if !server.use_key => (None, None),
            KeyChoice::Default => match &settings.default_stored_key {
                Some(id) => (Some(stored(id)), None),
                None => (settings.default_key.clone().map(LoginKey::File), settings.default_key_passphrase.clone()),
            },
            KeyChoice::Path(p) => (Some(LoginKey::File(p.clone())), server.key_passphrase.clone()),
            KeyChoice::Stored(id) => (Some(stored(id)), None),
            KeyChoice::None => (None, None),
        };
        Self {
            host: server.host.trim().into(),
            port: server.port,
            user,
            password,
            key,
            passphrase,
            proxy: server.proxy.clone(),
            post_quantum: server.post_quantum.unwrap_or(settings.post_quantum),
            rejected: settings.rejected_methods.clone(),
            keepalive: (settings.keepalive_seconds > 0)
                .then(|| Duration::from_secs(settings.keepalive_seconds.into())),
            nagle: settings.nagle,
            tunnels: server.tunnels.clone(),
            files: false,
            known_hosts: known_hosts.clone(),
            cols: 80,
            rows: 24,
            #[cfg(test)]
            panic: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub text: String,
    /// Whether typing may be shown.
    pub echo: bool,
}

/// Something only the user can answer. Dropping `reply` cancels the connection.
#[derive(Debug)]
pub enum Question {
    HostKey {
        host: String,
        kind: String,
        fingerprint: String,
        reply: oneshot::Sender<bool>,
    },
    Prompts {
        /// Always worded by this app.
        title: String,
        /// Set when the server wrote the prompts. Holds anything else it wants to say.
        /// Show it as the server's words: it may imitate this app to get a passphrase.
        from_server: Option<String>,
        prompts: Vec<Prompt>,
        /// One answer per prompt.
        reply: oneshot::Sender<Vec<Zeroizing<String>>>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndKind {
    /// The user closed or cancelled it, or the shell ended.
    Normal,
    /// The server's key is not the one on record.
    HostKeyChanged { host: String, port: u16, old: Vec<String>, new: String },
    /// Post-quantum is required and the server has none.
    NoPostQuantum,
    /// The network or the server went away, or cannot be reached. It may work again later.
    Lost,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct End {
    pub kind: EndKind,
    pub message: String,
}

impl End {
    fn normal(message: impl Into<String>) -> Self {
        Self { kind: EndKind::Normal, message: message.into() }
    }

    fn error(message: impl Into<String>) -> Self {
        Self { kind: EndKind::Error, message: message.into() }
    }

    fn lost(message: impl Into<String>) -> Self {
        Self { kind: EndKind::Lost, message: message.into() }
    }

    fn cancelled() -> Self {
        Self::normal("Cancelled.")
    }
}

fn what(kind: &AlgorithmKind) -> &'static str {
    match kind {
        AlgorithmKind::Kex => "key exchange",
        AlgorithmKind::Key => "server key",
        AlgorithmKind::Cipher => "encryption",
        AlgorithmKind::Compression => "compression",
        AlgorithmKind::Mac => "integrity check",
    }
}

impl From<russh::Error> for End {
    fn from(e: russh::Error) -> Self {
        use russh::Error as E;
        let gone = matches!(e, E::KeepaliveTimeout | E::IO(_) | E::Disconnect | E::HUP | E::SendError | E::RecvError);
        let message = match e {
            E::NoCommonAlgo { kind, theirs, .. } => {
                format!(
                    "This app and the server have no {} method in common. The server offers: {}.",
                    what(&kind),
                    clean(&theirs.join(", "))
                )
            }
            E::KeepaliveTimeout => "The server stopped responding.".into(),
            E::IO(e) => lost(&e),
            E::Version => "This does not look like an SSH server.".into(),
            E::Disconnect | E::HUP | E::SendError | E::RecvError => CLOSED.into(),
            e => format!("Connection failed: {e}."),
        };
        if gone { End::lost(message) } else { End::error(message) }
    }
}

fn lost(e: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::ConnectionRefused => "The server refused the connection. Nothing is listening on that port.".into(),
        K::TimedOut => "The server did not answer.".into(),
        K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe | K::UnexpectedEof => {
            LOST.into()
        }
        K::NetworkUnreachable | K::HostUnreachable => "The server cannot be reached from this network.".into(),
        _ => format!("Connection failed: {e}."),
    }
}

/// How a connection is protected, by the names of the methods in use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Security {
    pub kex: String,
    /// The kind of key that identifies the server, and its fingerprint.
    pub server_key: String,
    pub fingerprint: String,
    /// Encryption and integrity check of what is sent, and of what is received.
    pub sent: (String, String),
    pub received: (String, String),
}

impl Security {
    pub fn post_quantum(&self) -> bool {
        kex::is_post_quantum(&self.kex)
    }
}

#[derive(Debug)]
pub struct Connected {
    pub security: Security,
    /// A password the user just typed that worked, ready to be saved if they want.
    pub typed_password: Option<Secret>,
    /// The username that was used.
    pub user: String,
}

#[derive(Debug)]
pub enum Event {
    Output(bytes::Bytes),
    /// A line from the app itself, not from the server's shell.
    Notice(String),
    /// The server's greeting. To be labelled as such, because it can say anything.
    Banner(String),
    Ask(Question),
    Connected(Connected),
    Tunnels(Vec<TunnelStatus>),
    /// Sent when it changes.
    Link(Link),
    /// Always the last event.
    Closed(End),
}

#[derive(Debug)]
pub enum Command {
    Input(Vec<u8>),
    /// An automatic answer from the terminal. The permit is given back once it is sent.
    Reply(Vec<u8>, OwnedSemaphorePermit),
    Resize { cols: u16, rows: u16 },
    StartTunnel(u64),
    StopTunnel(u64),
    AddTunnel(Tunnel),
    RemoveTunnel(u64),
    /// Gives a window the server's files, on a connection that is for those.
    Files(sftp::Desk),
    Close,
}

/// Makes server text safe to show: no escape sequences, and not endless.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .filter(|c| !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(4000)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[derive(Clone)]
struct Events {
    out: mpsc::Sender<Event>,
    /// True while a question waits for the user, so timeouts do not count.
    asking: Arc<AtomicBool>,
    /// True when files are served, so closing gives copies a moment to tidy up on the server.
    serving: Arc<AtomicBool>,
}

impl Events {
    async fn send(&self, event: Event) -> Result<(), End> {
        self.out.send(event).await.map_err(|_| End::cancelled())
    }

    async fn notice(&self, text: String) {
        let _ = self.out.send(Event::Notice(text)).await;
    }

    async fn ask(&self, question: Question) -> Result<(), End> {
        self.send(Event::Ask(question)).await
    }
}

#[derive(Default)]
struct Shared {
    security: Security,
    /// Why the handler gave up, when it knows better than russh.
    end: Option<End>,
}

type SharedRef = Arc<Mutex<Shared>>;

fn lock(shared: &SharedRef) -> std::sync::MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct Client {
    host: String,
    port: u16,
    known_hosts: KnownHosts,
    events: Events,
    shared: SharedRef,
    /// Closes when the network connection is gone.
    alive: watch::Receiver<()>,
    remotes: tunnel::Remotes,
    notes: mpsc::UnboundedSender<(u64, String)>,
}

impl Client {
    async fn verify(&self, key: &russh::keys::PublicKey) -> Result<(), End> {
        let named = known_hosts::host_name(&self.host, self.port);
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        match self.known_hosts.check(&self.host, self.port, key) {
            Verdict::Known => {
                self.known_hosts.used(&self.host, self.port, key);
                Ok(())
            }
            Verdict::Revoked => Err(End::error("This server's key is marked as revoked. Not connecting.")),
            Verdict::Changed(old) => Err(End {
                kind: EndKind::HostKeyChanged {
                    host: self.host.clone(),
                    port: self.port,
                    old,
                    new: format!("{} {fingerprint}", key.algorithm()),
                },
                message: "The server's identity has changed. Someone may be intercepting the connection, or the server was reinstalled. Nothing was sent.".into(),
            }),
            Verdict::Unknown => {
                let (reply, answer) = oneshot::channel();
                self.events
                    .ask(Question::HostKey { host: named, kind: key.algorithm().to_string(), fingerprint, reply })
                    .await?;
                self.events.asking.store(true, Ordering::Relaxed);
                let mut alive = self.alive.clone();
                let answer = tokio::select! {
                    a = answer => a.unwrap_or(false),
                    _ = alive.changed() => return Err(End::error("The connection was lost while waiting for an answer.")),
                };
                self.events.asking.store(false, Ordering::Relaxed);
                if !answer {
                    return Err(End::cancelled());
                }
                self.known_hosts.add(&self.host, self.port, key);
                self.known_hosts.used(&self.host, self.port, key);
                Ok(())
            }
        }
    }
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn auth_banner(&mut self, banner: &str, _: &mut client::Session) -> Result<(), Self::Error> {
        let _ = self.events.out.send(Event::Banner(clean(banner))).await;
        Ok(())
    }

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        match self.verify(&key.public_key()).await {
            Ok(()) => {
                let key = key.public_key();
                let security = &mut lock(&self.shared).security;
                security.server_key = key.algorithm().to_string();
                security.fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
                Ok(true)
            }
            Err(end) => {
                lock(&self.shared).end = Some(end);
                Ok(false)
            }
        }
    }

    async fn kex_done(&mut self, _: Option<&[u8]>, names: &russh::Names, _: &mut client::Session) -> Result<(), Self::Error> {
        let pair = |cipher: &str, mac: &str| {
            // These check the integrity themselves, so the agreed method is not used.
            let own = cipher.contains("gcm") || cipher.contains("poly1305");
            (cipher.to_owned(), if own { "part of the encryption".into() } else { mac.to_owned() })
        };
        let security = &mut lock(&self.shared).security;
        security.kex = names.kex.as_ref().to_owned();
        security.sent = pair(names.client_cipher.as_ref(), names.client_mac.as_ref());
        security.received = pair(names.server_cipher.as_ref(), names.server_mac.as_ref());
        Ok(())
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        connected_address: &str,
        connected_port: u32,
        _: &str,
        _: u32,
        reply: ChannelOpenHandle,
        _: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let notes = self.notes.clone();
        // Not one of our tunnels: `reply` is dropped, which refuses it.
        self.remotes.route(connected_address, connected_port, |id, host, port| async move {
            let connect = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host.as_str(), port)));
            match connect.await {
                Ok(Ok(socket)) => {
                    let _ = socket.set_nodelay(true);
                    reply.accept().await;
                    tunnel::carry(channel.into_stream(), socket).await;
                }
                _ => {
                    reply.reject(ChannelOpenFailure::ConnectFailed).await;
                    let _ = notes.send((id, format!("this PC could not connect to {host} port {port}")));
                }
            }
        });
        Ok(())
    }

    async fn disconnected(&mut self, reason: DisconnectReason<Self::Error>) -> Result<(), Self::Error> {
        let mut shared = lock(&self.shared);
        match reason {
            DisconnectReason::ReceivedDisconnect(info) => {
                let text = clean(&info.message);
                shared.end.get_or_insert(End::lost(if text.is_empty() {
                    CLOSED.into()
                } else {
                    format!("The server closed the connection: {text}")
                }));
                Ok(())
            }
            DisconnectReason::Error(e) => {
                // Kept in one place because the original can only be used once.
                if shared.end.is_none() && !matches!(e, russh::Error::UnknownKey | russh::Error::NoCommonAlgo { .. }) {
                    shared.end = Some(match &e {
                        russh::Error::IO(io) => End::lost(lost(io)),
                        russh::Error::KeepaliveTimeout => End::lost("The server stopped responding."),
                        russh::Error::HUP | russh::Error::Disconnect => End::lost(LOST),
                        _ => return Err(e),
                    });
                }
                Err(e)
            }
        }
    }
}

/// Starts connecting. Everything that happens arrives as events.
///
/// The event queue is short on purpose. When the terminal cannot keep up, reading stops and
/// the server has to wait, so memory use stays small.
pub fn connect(options: Options, runtime: &tokio::runtime::Handle) -> (mpsc::UnboundedSender<Command>, mpsc::Receiver<Event>) {
    let (commands, mut inbox) = mpsc::unbounded_channel();
    let (out, events) = mpsc::channel(32);
    runtime.spawn(async move {
        let (forward, queue) = mpsc::unbounded_channel();
        let sender = Events { out: out.clone(), asking: Arc::default(), serving: Arc::default() };
        let serving = sender.serving.clone();
        let mut work = JoinSet::new();
        work.spawn(run(options, queue, sender));
        let end = loop {
            tokio::select! {
                command = inbox.recv() => match command {
                    None | Some(Command::Close) => {
                        if serving.load(Ordering::Relaxed) {
                            drop(forward);
                            let _ = tokio::time::timeout(sftp::TIDY_UP, work.join_next()).await;
                        }
                        work.shutdown().await;
                        break End::normal("Closed.");
                    }
                    Some(command) => { let _ = forward.send(command); }
                },
                Some(result) = work.join_next() => break match result {
                    Ok(end) => end,
                    // A bug in one connection must only end that tab.
                    Err(_) => End::error("Something went wrong inside the app, so this connection was closed."),
                },
            }
        };
        let _ = out.send(Event::Closed(end)).await;
    });
    (commands, events)
}

async fn run(options: Options, commands: mpsc::UnboundedReceiver<Command>, events: Events) -> End {
    let shared = SharedRef::default();
    match session(options, commands, &events, &shared).await {
        Ok(end) => end,
        Err(end) if [LOST, CLOSED].contains(&end.message.as_str()) => {
            // The handler learns the reason a moment after the channel closes.
            tokio::time::sleep(Duration::from_millis(50)).await;
            match lock(&shared).end.take() {
                // Not during a login, see there.
                Some(End { kind: EndKind::Lost, message }) => End { message, ..end },
                better => better.unwrap_or(end),
            }
        }
        Err(end) => end,
    }
}

async fn open_socket(options: &Options) -> Result<TcpStream, End> {
    let reach = |host: String, port: u16| async move {
        let connect = async {
            let mut last = None;
            for addr in tokio::net::lookup_host((host.as_str(), port)).await.map_err(|_| End::lost(format!("Cannot find a server called {host}.")))? {
                match TcpStream::connect(addr).await {
                    Ok(socket) => return Ok(socket),
                    Err(e) => last = Some(e),
                }
            }
            Err(End::lost(last.map_or_else(|| format!("Cannot find a server called {host}."), |e| lost(&e))))
        };
        tokio::time::timeout(CONNECT_TIMEOUT, connect)
            .await
            .unwrap_or_else(|_| Err(End::lost("The server did not answer.")))
    };
    let host = options.host.trim_matches(['[', ']']).to_owned();
    let Some(proxy) = options.proxy.as_ref().filter(|p| !p.host.trim().is_empty()) else {
        return reach(host, options.port).await;
    };
    let through = |e: End| End { message: format!("Proxy: {}", e.message), ..e };
    let mut socket = reach(proxy.host.trim().into(), proxy.port).await.map_err(through)?;
    let password = proxy.password.as_ref().map(Secret::reveal).transpose().map_err(|e| End::error(format!("Proxy: {e}.")))?;
    let login = (!proxy.username.is_empty())
        .then(|| (proxy.username.as_str(), password.as_ref().map_or("", |p| p.as_str())));
    tokio::time::timeout(CONNECT_TIMEOUT, socks::connect(&mut socket, &host, options.port, login))
        .await
        .map_err(|_| End::lost("The proxy did not answer."))?
        .map_err(|e| End::error(format!("Proxy: {e}.")))?;
    Ok(socket)
}

/// Runs `work` until the network connection goes away. Used while waiting for the user.
async fn while_alive<T>(alive: &watch::Receiver<()>, work: impl Future<Output = Result<T, End>>) -> Result<T, End> {
    let mut alive = alive.clone();
    tokio::pin!(work);
    tokio::select! {
        result = &mut work => return result,
        _ = alive.changed() => {}
    }
    // Let a login that failed at the same moment give its own, better reason.
    tokio::time::timeout(Duration::from_millis(300), work)
        .await
        .unwrap_or_else(|_| Err(End::lost(LOST)))
}

/// Goes on until the window closes or the connection is lost.
async fn serve_files(
    handle: Arc<client::Handle<Client>>,
    mut alive: watch::Receiver<()>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: &Events,
) -> Result<End, End> {
    let mut desks = JoinSet::new();
    events.serving.store(true, Ordering::Relaxed);
    loop {
        tokio::select! {
            _ = alive.changed() => return Err(End::lost(LOST)),
            command = commands.recv() => match command {
                Some(Command::Files(desk)) => {
                    desks.spawn(sftp::run(handle.clone(), alive.clone(), desk));
                }
                Some(Command::Close) | None => break,
                Some(_) => {}
            }
        }
    }
    // Each ends when its window is gone. The caller does not wait forever.
    while desks.join_next().await.is_some() {}
    Ok(End::normal("Closed."))
}

async fn session(
    options: Options,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: &Events,
    shared: &SharedRef,
) -> Result<End, End> {
    #[cfg(test)]
    assert!(!options.panic, "test panic");
    // Dropped with this function, which ends everything belonging to the connection.
    let mut background = JoinSet::new();

    let known = options.known_hosts.algorithms(&options.host, options.port);
    let preferred = kex::preferred(options.post_quantum, &known, &options.rejected).map_err(|what| {
        End::error(format!("Settings reject every {what} method that could be used for this server. Allow one to connect."))
    })?;

    let mut user = options.user.clone();
    if user.is_empty() {
        let prompts = vec![Prompt { text: "Username".into(), echo: true }];
        user = auth::ask(events, &format!("Log in to {}", options.host), None, prompts)
            .await?
            .pop()
            .unwrap_or_default()
            .trim()
            .to_owned();
    }

    let socket = open_socket(&options).await?;
    let _ = socket.set_nodelay(!options.nagle);
    // A second handle to the same connection. Both are closed when this function ends.
    let measured = socket.as_socket().try_clone_to_owned().ok();
    let proxied = options.proxy.as_ref().is_some_and(|p| !p.host.trim().is_empty());
    let server = socket.peer_addr().ok().filter(|_| !proxied);
    // The connection goes through a small pipe so that losing it is noticed even while
    // russh is waiting for an answer about the server's key.
    let (pipe, inner) = tokio::io::duplex(256 * 1024);
    let (still_alive, alive) = watch::channel(());
    background.spawn(async move {
        let (net_read, mut net_write) = socket.into_split();
        let (mut pipe_read, mut pipe_write) = split(pipe);
        let mut net_read = BufReader::with_capacity(64 * 1024, net_read);
        tokio::select! {
            _ = copy_buf(&mut net_read, &mut pipe_write) => {}
            _ = copy(&mut pipe_read, &mut net_write) => {}
        }
        let _ = pipe_write.shutdown().await;
        drop(still_alive);
    });

    let mut config = client::Config::default();
    config.preferred = preferred;
    config.inactivity_timeout = None;
    config.keepalive_interval = options.keepalive;
    config.keepalive_max = 3;
    let remotes = tunnel::Remotes::default();
    let (notes, mut notes_in) = mpsc::unbounded_channel();
    let client = Client {
        host: options.host.clone(),
        port: options.port,
        known_hosts: options.known_hosts.clone(),
        events: events.clone(),
        shared: shared.clone(),
        alive: alive.clone(),
        remotes: remotes.clone(),
        notes: notes.clone(),
    };
    let patience = async {
        let mut waited = Duration::ZERO;
        while waited < HANDSHAKE_TIMEOUT {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if !events.asking.load(Ordering::Relaxed) {
                waited += Duration::from_secs(1);
            }
        }
    };
    let mut handle = tokio::select! {
        connected = client::connect_stream(Arc::new(config), inner, client) => connected.map_err(|e| {
            if let Some(end) = lock(shared).end.take() {
                return end;
            }
            match e {
                russh::Error::NoCommonAlgo { kind, theirs, .. } if theirs.iter().any(|t| options.rejected.contains(t)) => {
                    let names: Vec<_> = theirs.iter().filter(|t| options.rejected.contains(t)).cloned().collect();
                    End::error(format!(
                        "The only {} methods in common with this server are rejected in Settings: {}. Nothing was sent.",
                        what(&kind),
                        names.join(", ")
                    ))
                }
                russh::Error::NoCommonAlgo { kind: AlgorithmKind::Kex, .. } if options.post_quantum == PqMode::Require => End {
                    kind: EndKind::NoPostQuantum,
                    message: "This server has no post-quantum encryption, and your settings require it. Nothing was sent.".into(),
                },
                e => e.into(),
            }
        })?,
        () = patience => return Err(End::lost("The server accepted the connection but did not respond. It may not be an SSH server.")),
    };

    let login = auth::Login {
        user: user.clone(),
        password: options.password.clone(),
        key: options.key.clone(),
        passphrase: options.passphrase.clone(),
    };
    let typed = while_alive(&alive, auth::log_in(&mut handle, login, events)).await.map_err(|end| match end.kind {
        // Servers hang up after a wrong password too. Trying that again could lock the user out.
        EndKind::Lost => End { kind: EndKind::Error, ..end },
        _ => end,
    })?;

    if options.files {
        let connected = Connected { security: lock(shared).security.clone(), typed_password: typed.password, user };
        events.send(Event::Connected(connected)).await?;
        let handle = Arc::new(handle);
        if let Some(socket) = measured {
            background.spawn(link::watch(socket, server, handle.clone(), events.clone()));
        }
        return serve_files(handle, alive, commands, events).await;
    }

    let channel = handle.channel_open_session().await?;
    let (mut reader, writer) = channel.split();
    let (mut cols, mut rows) = (options.cols, options.rows);
    // The window may have changed size during login.
    let mut waiting = Vec::new();
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::Resize { cols: c, rows: r } => (cols, rows) = (c, r),
            // Typed before login, so perhaps a password meant for a question that was not open yet.
            Command::Input(_) => {}
            other => waiting.push(other),
        }
    }
    writer.request_pty(true, "xterm-256color", cols.into(), rows.into(), 0, 0, &[]).await?;
    writer.request_shell(true).await?;

    let security = lock(shared).security.clone();
    events
        .send(Event::Connected(Connected {
            security,
            typed_password: typed.password,
            user,
        }))
        .await?;

    let output = events.clone();
    let mut shell = JoinSet::new();
    shell.spawn(async move {
        let mut status = None;
        while let Some(message) = reader.wait().await {
            match message {
                ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                    if output.send(Event::Output(data)).await.is_err() {
                        break;
                    }
                }
                ChannelMsg::ExitStatus { exit_status } => status = Some(format!("The session ended (exit status {exit_status}).")),
                ChannelMsg::ExitSignal { .. } => status = Some("The session was ended by the server.".into()),
                ChannelMsg::Failure => output.notice("The server refused to start a shell or terminal.".into()).await,
                ChannelMsg::Close => {
                    status.get_or_insert("The session ended.".into());
                    break;
                }
                _ => {}
            }
        }
        status
    });

    // Typing gets its own task: a server that stops reading must not block anything else.
    let writer = Arc::new(writer);
    let (input, mut typed_input) = mpsc::unbounded_channel::<(Vec<u8>, Option<OwnedSemaphorePermit>)>();
    let sender = writer.clone();
    background.spawn(async move {
        while let Some((data, _permit)) = typed_input.recv().await {
            for piece in data.chunks(16 * 1024) {
                if sender.data_bytes(piece.to_vec()).await.is_err() {
                    return;
                }
            }
        }
    });

    let handle = Arc::new(handle);
    if let Some(socket) = measured {
        background.spawn(link::watch(socket, server, handle.clone(), events.clone()));
    }
    let mut tunnels = tunnel::Tunnels::new(handle.clone(), remotes, notes, options.tunnels.clone());
    let mut to_start = tunnels.auto_start();
    to_start.reverse();
    events.send(Event::Tunnels(tunnels.statuses())).await?;
    waiting.reverse();

    loop {
        let command = if let Some(command) = waiting.pop() {
            command
        } else if let Some(id) = to_start.pop() {
            Command::StartTunnel(id)
        } else {
            tokio::select! {
                ended = shell.join_next() => {
                    if let Some(Ok(Some(status))) = ended {
                        let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                        return Ok(End::normal(status));
                    }
                    return Err(End::lost(LOST));
                }
                Some(command) = commands.recv() => command,
                Some((id, text)) = notes_in.recv() => {
                    tunnels.note(id, text);
                    events.send(Event::Tunnels(tunnels.statuses())).await?;
                    continue;
                }
            }
        };
        match command {
            Command::Input(data) => {
                let _ = input.send((data, None));
                continue;
            }
            Command::Reply(data, permit) => {
                let _ = input.send((data, Some(permit)));
                continue;
            }
            Command::Resize { cols, rows } => {
                let _ = writer.window_change(cols.into(), rows.into(), 0, 0).await;
                continue;
            }
            Command::StartTunnel(id) => tunnels.start(id).await,
            Command::StopTunnel(id) => tunnels.stop(id).await,
            Command::AddTunnel(tunnel) => {
                let id = tunnels.add(tunnel);
                tunnels.start(id).await;
            }
            Command::RemoveTunnel(id) => tunnels.remove(id).await,
            // Files have connections of their own, or typing would wait behind what is copied.
            Command::Files(_) => continue,
            Command::Close => return Ok(End::normal("Closed.")),
        }
        events.send(Event::Tunnels(tunnels.statuses())).await?;
    }
}

#[cfg(test)]
mod file_server;
#[cfg(test)]
pub(crate) mod tests;
