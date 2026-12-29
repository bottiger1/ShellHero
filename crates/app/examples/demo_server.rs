//! A throwaway SSH server for trying the app by hand. It only listens on this PC, uses a random
//! password and stops with Ctrl+C or after an hour.
//!
//!   cargo run --release --example demo_server -- <empty folder>
//!
//! It fills the folder with saved servers that point to it. Copy ShellHero.exe there and start it
//! with APPDATA and USERPROFILE set to that folder, so that it cannot read real settings or
//! known_hosts.

use std::{borrow::Cow, collections::HashMap, io::{Read, Write}, path::PathBuf, sync::Arc, time::Duration};

use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use russh::{
    Channel, ChannelId, ChannelOpenFailure, Preferred, Pty,
    keys::{Algorithm, PrivateKey, key::safe_rng},
    server::{self, Auth, ChannelOpenHandle, Msg, Session},
};
use shellhero_core::store::{PqMode, Secret, Server, Store, Theme, Tunnel, built_in, new_id};
use tokio::net::{TcpListener, TcpStream};

#[path = "../../core/src/ssh/file_server.rs"]
mod file_server;

/// Permissions that were set, for all connections.
static MODES: std::sync::LazyLock<Arc<std::sync::Mutex<HashMap<String, u32>>>> = std::sync::LazyLock::new(Arc::default);

struct Shell {
    input: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
}

struct Peer {
    password: Arc<str>,
    size: PtySize,
    shells: HashMap<ChannelId, Shell>,
    files: Arc<PathBuf>,
    /// The latest session, until it is known what it is for.
    opened: Option<Channel<Msg>>,
    script: Option<(ChannelId, String)>,
}

impl server::Handler for Peer {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if password == &*self.password { Auth::Accept } else { Auth::reject() })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.opened = Some(channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        let Some(channel) = self.opened.take().filter(|_| name == "sftp") else { return session.channel_failure(id) };
        session.channel_success(id)?;
        let setup = file_server::Setup {
            root: self.files.to_path_buf(),
            links: vec![("/current", "/site"), ("/broken", "/nowhere")],
            // Slow enough to see the progress.
            slow: Duration::from_millis(15),
            slow_delete: Duration::from_millis(60),
            posix_rename: true,
            modes: MODES.clone(),
            not_mine: "/notes.txt",
            ..Default::default()
        };
        russh_sftp::server::run(channel.into_stream(), file_server::FileServer::new(setup)).await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _: &str,
        cols: u32,
        rows: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.size = PtySize { cols: cols as u16, rows: rows as u16, pixel_width: 0, pixel_height: 0 };
        session.channel_success(channel)
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        let pty = native_pty_system().openpty(self.size).expect("open a pty");
        let mut command = CommandBuilder::new("powershell.exe");
        command.args(["-NoLogo", "-NoProfile"]);
        let mut child = pty.slave.spawn_command(command).expect("start PowerShell");
        let mut output = pty.master.try_clone_reader().expect("read the pty");
        let input = pty.master.take_writer().expect("write to the pty");
        let (handle, runtime) = (session.handle(), tokio::runtime::Handle::current());
        std::thread::spawn(move || {
            let mut buf = vec![0; 32 * 1024];
            while let Ok(n @ 1..) = output.read(&mut buf) {
                if runtime.block_on(handle.data(channel, buf[..n].to_vec())).is_err() {
                    break;
                }
            }
        });
        let (handle, runtime) = (session.handle(), tokio::runtime::Handle::current());
        std::thread::spawn(move || {
            let code = child.wait().map_or(1, |s| s.exit_code());
            let _ = runtime.block_on(async {
                handle.exit_status_request(channel, code).await?;
                handle.close(channel).await
            });
        });
        self.opened = None;
        self.shells.insert(channel, Shell { input, master: pty.master });
        session.channel_success(channel)
    }

    async fn exec_request(&mut self, channel: ChannelId, command: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        if command != b"sh" {
            return session.channel_failure(channel);
        }
        self.opened = None;
        self.script = Some((channel, String::new()));
        session.channel_success(channel)
    }

    async fn channel_eof(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        if let Some((_, script)) = self.script.take_if(|(c, _)| *c == channel) {
            let text = file_server::times(&self.files, &script);
            session.exit_status_request(channel, if text.is_some() { 0 } else { 3 })?;
            session.data(channel, text.unwrap_or_default().into_bytes())?;
            session.close(channel)?;
        }
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        cols: u32,
        rows: u32,
        _: u32,
        _: u32,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(shell) = self.shells.get(&channel) {
            let size = PtySize { cols: cols as u16, rows: rows as u16, pixel_width: 0, pixel_height: 0 };
            let _ = shell.master.resize(size);
        }
        Ok(())
    }

    async fn data(&mut self, channel: ChannelId, data: &[u8], _: &mut Session) -> Result<(), Self::Error> {
        if let Some((_, script)) = self.script.as_mut().filter(|(c, _)| *c == channel) {
            script.push_str(&String::from_utf8_lossy(data));
        }
        if let Some(shell) = self.shells.get_mut(&channel) {
            let _ = shell.input.write_all(data);
        }
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _: &str,
        _: u32,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        match TcpStream::connect((host, port as u16)).await {
            Ok(mut socket) => {
                reply.accept().await;
                tokio::spawn(async move {
                    let _ = tokio::io::copy_bidirectional(&mut channel.into_stream(), &mut socket).await;
                });
            }
            Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
        }
        Ok(())
    }
}

/// Serves on a free port and returns it.
async fn serve(password: Arc<str>, files: Arc<PathBuf>, classical: bool) -> u16 {
    let mut config = server::Config::default();
    config.keys = vec![PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).expect("make a host key")];
    config.auth_rejection_time = Duration::from_millis(100);
    if classical {
        config.preferred = Preferred { kex: Cow::Borrowed(&[russh::kex::CURVE25519]), ..Preferred::DEFAULT };
    }
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listen on this PC");
    let port = listener.local_addr().expect("the port").port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let size = PtySize { cols: 80, rows: 24, pixel_width: 0, pixel_height: 0 };
            let peer = Peer { password: password.clone(), size, shells: HashMap::new(), files: files.clone(), opened: None, script: None };
            let config = config.clone();
            tokio::spawn(async move {
                if let Ok(session) = server::run_stream(config, socket, peer).await {
                    let _ = session.await;
                }
            });
        }
    });
    port
}

#[tokio::main]
async fn main() {
    let folder = PathBuf::from(std::env::args().nth(1).expect("give an empty folder"));
    let password: Arc<str> = format!("{}{}", new_id(), new_id()).into();
    let files = Arc::new(folder.join("files"));
    std::fs::create_dir_all(files.join("site/images")).expect("make the files");
    std::fs::write(files.join("site/index.html"), "<h1>Hello</h1>").expect("make the files");
    std::fs::write(files.join("notes.txt"), "Some notes").expect("make the files");
    std::fs::write(files.join("backup.tar"), vec![1; 30_000_000]).expect("make the files");
    let modern = serve(password.clone(), files.clone(), false).await;
    let old = serve(password.clone(), files, true).await;

    let secret = Secret::new(&password).expect("encrypt the password");
    let server = |name: &str, folder: &str, port| Server {
        name: name.into(),
        folder: folder.into(),
        host: "127.0.0.1".into(),
        port,
        username: "me".into(),
        password: Some(secret.clone()),
        ..Default::default()
    };
    let tunnel = |port, about: &str| Tunnel {
        listen_port: port,
        target_host: "127.0.0.1".into(),
        target_port: modern,
        description: about.into(),
        ..Default::default()
    };
    let mut store = Store::open(&folder).expect("open the folder");
    store.settings.import_offered = true;
    store.servers = vec![
        // The second tunnel wants a port that is in use, so it fails.
        Server { tunnels: vec![tunnel(47022, "works"), tunnel(modern, "fails")], ..server("web-1", "Work", modern) },
        server("db-1", "Work/Databases", modern),
        Server { post_quantum: Some(PqMode::Require), ..server("old box", "Work", old) },
        server("classic", "Personal", old),
        Server { password: None, ..server("asks", "Personal", modern) },
    ];
    store.custom_themes = vec![Theme { name: "Mine".into(), ..built_in()[2].clone() }];
    store.save().expect("save the servers");
    // The "asks" server has no saved password. This one is worthless once the program stops.
    std::fs::write(folder.join("password.txt"), &*password).expect("write the password");
    println!("ready");
    tokio::time::sleep(Duration::from_secs(3600)).await;
}
