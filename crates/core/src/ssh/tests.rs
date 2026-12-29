//! Runs against a throwaway server inside the test, never a real one.

use std::{borrow::Cow, time::Instant};

use russh::{
    Channel, ChannelId, MethodKind, MethodSet, Preferred,
    keys::{Algorithm, PrivateKey, PublicKey, key::safe_rng},
    server::{self, Auth, ChannelOpenHandle, Response, VerifiedPublicKey},
};
use tokio::{io::AsyncReadExt, net::TcpListener, task::AbortHandle};

use super::*;
use crate::{keys, store::TunnelKind};

const PASSWORD: &str = "pw-in-test";

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Shell {
    Echo,
    Flood,
    /// Accepts typing but never reads it.
    Quiet,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Ask {
    Password,
    Code,
    PasswordThenCode,
    /// Offers questions but refuses without asking any.
    Nothing,
}

#[derive(Clone)]
pub(crate) struct Setup {
    pub kex: Option<Vec<russh::kex::Name>>,
    pub methods: Vec<MethodKind>,
    pub login_key: Option<PublicKey>,
    /// The key alone is not enough: the questions come after it.
    pub key_is_half: bool,
    /// Never answers when asked to listen for a remote tunnel.
    pub ignore_forwards: bool,
    pub ask: Ask,
    pub shell: Shell,
    pub files: Option<file_server::Setup>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            kex: None,
            methods: vec![MethodKind::Password],
            login_key: None,
            key_is_half: false,
            ignore_forwards: false,
            ask: Ask::Password,
            shell: Shell::Echo,
            files: None,
        }
    }
}

pub(crate) struct TestServer {
    pub port: u16,
    pub key: PublicKey,
    /// Every credential the server was shown, in order.
    seen: Arc<Mutex<Vec<String>>>,
    task: AbortHandle,
    connections: Arc<Mutex<JoinSet<()>>>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TestServer {
    pub async fn start(setup: Setup) -> Self {
        let key = PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap();
        let public = key.public_key().clone();
        let mut config = server::Config::default();
        config.keys = vec![key];
        config.auth_rejection_time = Duration::from_millis(1);
        config.methods = MethodSet::empty();
        for m in &setup.methods {
            config.methods.push(*m);
        }
        let mut kex = setup.kex.clone().unwrap_or_else(|| Preferred::DEFAULT.kex.into_owned());
        kex.push(russh::kex::EXTENSION_SUPPORT_AS_SERVER);
        kex.push(russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER);
        config.preferred.kex = Cow::Owned(kex);
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let connections: Arc<Mutex<JoinSet<()>>> = Arc::default();
        let (seen2, connections2) = (seen.clone(), connections.clone());
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let peer = Peer { setup: setup.clone(), seen: seen2.clone(), step: 0, forwards: Vec::new(), shell: None, opened: None, script: None };
                let config = config.clone();
                // Goes through a pipe so a test can cut the connection.
                connections2.lock().unwrap().spawn(async move {
                    let (mut ours, theirs) = tokio::io::duplex(65536);
                    let mut socket = socket;
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut ours, &mut socket) => {}
                        _ = async { if let Ok(s) = server::run_stream(config, theirs, peer).await { let _ = s.await; } std::future::pending::<()>().await } => {}
                    }
                });
            }
        });
        Self { port, key: public, seen, task: task.abort_handle(), connections }
    }

    pub fn cut(&self) {
        self.connections.lock().unwrap().abort_all();
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

struct Peer {
    setup: Setup,
    seen: Arc<Mutex<Vec<String>>>,
    step: usize,
    forwards: Vec<(u32, AbortHandle)>,
    shell: Option<ChannelId>,
    /// The latest session, until it is known what it is for.
    opened: Option<Channel<server::Msg>>,
    /// For the shell of another program.
    script: Option<(ChannelId, String)>,
}

impl Peer {
    fn check(&self, password: &str) -> bool {
        self.seen.lock().unwrap().push(password.into());
        password == PASSWORD
    }
}

impl server::Handler for Peer {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, password: &str) -> Result<Auth, Self::Error> {
        // Like OpenSSH, keep accepting the same methods after a wrong password.
        let mut again = MethodSet::empty();
        self.setup.methods.iter().for_each(|m| again.push(*m));
        let reject = Auth::Reject { proceed_with_methods: Some(again), partial_success: false };
        Ok(if self.check(password) { Auth::Accept } else { reject })
    }

    async fn auth_publickey(&mut self, _: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        let ok = self.setup.login_key.as_ref().is_some_and(|k| k.key_data() == key.public_key.key_data());
        if ok && self.setup.key_is_half {
            let next = MethodSet::from(&[MethodKind::KeyboardInteractive][..]);
            return Ok(Auth::Reject { proceed_with_methods: Some(next), partial_success: true });
        }
        Ok(if ok { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_keyboard_interactive<'a>(&'a mut self, _: &str, _: &str, response: Option<Response<'a>>) -> Result<Auth, Self::Error> {
        let prompt = |text: &'static str| Auth::Partial {
            name: "ShellHero: unlock your key".into(),
            instructions: "Type your\x1b[31m passphrase".into(),
            prompts: vec![(Cow::Borrowed(text), false)].into(),
        };
        if self.setup.ask == Ask::Nothing {
            return Ok(Auth::reject());
        }
        let first = if self.setup.ask == Ask::Code { "One-time code: " } else { "Password: " };
        let Some(answers) = response else {
            self.step = 0;
            return Ok(prompt(first));
        };
        let answer = answers.map(|a| String::from_utf8_lossy(&a).into_owned()).collect::<String>();
        self.step += 1;
        let ok = self.check(&answer);
        Ok(match (self.setup.ask, self.step) {
            (Ask::PasswordThenCode, 1) if ok => prompt("One-time code: "),
            (Ask::PasswordThenCode, 2) | (Ask::Code, 1) if answer == "123456" => Auth::Accept,
            (Ask::Password, 1) if ok => Auth::Accept,
            _ => Auth::reject(),
        })
    }

    async fn channel_open_session(&mut self, channel: Channel<server::Msg>, reply: ChannelOpenHandle, _: &mut server::Session) -> Result<(), Self::Error> {
        self.opened = Some(channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut server::Session) -> Result<(), Self::Error> {
        match (&self.setup.files, self.opened.take()) {
            (Some(files), Some(channel)) if name == "sftp" => {
                session.channel_success(id)?;
                russh_sftp::server::run(channel.into_stream(), file_server::FileServer::new(files.clone())).await;
                Ok(())
            }
            _ => session.channel_failure(id),
        }
    }

    async fn pty_request(&mut self, channel: ChannelId, term: &str, cols: u32, rows: u32, _: u32, _: u32, _: &[(russh::Pty, u32)], session: &mut server::Session) -> Result<(), Self::Error> {
        session.data(channel, format!("{term} {cols}x{rows}\r\n").into_bytes())?;
        session.channel_success(channel)
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut server::Session) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        self.opened = None;
        self.shell = Some(channel);
        if self.setup.shell == Shell::Flood {
            let handle = session.handle();
            tokio::spawn(async move { while handle.data(channel, vec![b'y'; 32000]).await.is_ok() {} });
        }
        Ok(())
    }

    async fn exec_request(&mut self, channel: ChannelId, command: &[u8], session: &mut server::Session) -> Result<(), Self::Error> {
        if command != b"sh" || self.setup.files.as_ref().is_none_or(|f| f.no_shell) {
            return session.channel_failure(channel);
        }
        self.opened = None;
        self.script = Some((channel, String::new()));
        session.channel_success(channel)
    }

    async fn channel_eof(&mut self, channel: ChannelId, session: &mut server::Session) -> Result<(), Self::Error> {
        if let Some((_, script)) = self.script.take_if(|(c, _)| *c == channel) {
            let text = file_server::times(&self.setup.files.as_ref().expect("checked before").root, &script);
            session.exit_status_request(channel, if text.is_some() { 0 } else { 3 })?;
            session.data(channel, text.unwrap_or_default().into_bytes())?;
            session.close(channel)?;
        }
        Ok(())
    }

    async fn window_change_request(&mut self, channel: ChannelId, cols: u32, rows: u32, _: u32, _: u32, session: &mut server::Session) -> Result<(), Self::Error> {
        session.data(channel, format!("resized {cols}x{rows}\r\n").into_bytes())
    }

    async fn data(&mut self, channel: ChannelId, data: &[u8], session: &mut server::Session) -> Result<(), Self::Error> {
        if let Some((_, script)) = self.script.as_mut().filter(|(c, _)| *c == channel) {
            script.push_str(&String::from_utf8_lossy(data));
            return Ok(());
        }
        // Called for tunnel channels too, which `carry` already looks after.
        if self.shell != Some(channel) || self.setup.shell == Shell::Quiet {
            return Ok(());
        }
        if data == b"exit" {
            session.exit_status_request(channel, 3)?;
            return session.close(channel);
        }
        session.data(channel, data.to_vec())
    }

    fn adjust_window(&mut self, _: ChannelId, current: u32) -> u32 {
        // Never giving more room is how a stuck program looks from outside.
        if self.setup.shell == Shell::Quiet { 0 } else { current }
    }

    async fn channel_open_direct_tcpip(&mut self, channel: Channel<server::Msg>, host: &str, port: u32, _: &str, _: u32, reply: ChannelOpenHandle, _: &mut server::Session) -> Result<(), Self::Error> {
        match TcpStream::connect((host, port as u16)).await {
            Ok(socket) => {
                reply.accept().await;
                tokio::spawn(tunnel::carry(channel.into_stream(), socket));
            }
            Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
        }
        Ok(())
    }

    async fn tcpip_forward(&mut self, address: &str, port: &mut u32, session: &mut server::Session) -> Result<bool, Self::Error> {
        if self.setup.ignore_forwards {
            std::future::pending::<()>().await;
        }
        let Ok(listener) = TcpListener::bind((address, *port as u16)).await else { return Ok(false) };
        self.seen.lock().unwrap().push(format!("listen {address}"));
        *port = listener.local_addr().unwrap().port().into();
        let (handle, address, port) = (session.handle(), address.to_owned(), *port);
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                if let Ok(channel) = handle.channel_open_forwarded_tcpip(&address, port, "127.0.0.1", 1).await {
                    tokio::spawn(tunnel::carry(channel.into_stream(), socket));
                }
            }
        });
        self.forwards.push((port, task.abort_handle()));
        Ok(true)
    }

    async fn cancel_tcpip_forward(&mut self, _: &str, port: u32, _: &mut server::Session) -> Result<bool, Self::Error> {
        self.forwards.iter().filter(|f| f.0 == port).for_each(|f| f.1.abort());
        Ok(true)
    }
}

struct Tab {
    commands: mpsc::UnboundedSender<Command>,
    events: mpsc::Receiver<Event>,
}

pub(crate) fn options(server: &TestServer) -> Options {
    Options {
        host: "127.0.0.1".into(),
        port: server.port,
        password: Some(Secret::new(PASSWORD).unwrap()),
        ..Options::new(&Server { username: "me".into(), ..Default::default() }, &Settings::default(), &[], &KnownHosts::default())
    }
}

impl Tab {
    /// Connects to a server whose key is already trusted.
    fn open(server: &TestServer, change: impl FnOnce(&mut Options)) -> Self {
        let mut options = options(server);
        options.known_hosts.add("127.0.0.1", server.port, &server.key);
        change(&mut options);
        Self::with(options)
    }

    fn with(options: Options) -> Self {
        let (commands, events) = connect(options, &tokio::runtime::Handle::current());
        Self { commands, events }
    }

    async fn next(&mut self) -> Event {
        tokio::time::timeout(Duration::from_secs(20), self.events.recv()).await.expect("nothing happened").expect("no more events")
    }

    async fn connected(&mut self) -> Connected {
        loop {
            match self.next().await {
                Event::Connected(c) => return c,
                Event::Ask(q) => panic!("unexpected question {q:?}"),
                Event::Closed(end) => panic!("closed: {end:?}"),
                _ => {}
            }
        }
    }

    async fn closed(&mut self) -> End {
        loop {
            if let Event::Closed(end) = self.next().await {
                return end;
            }
        }
    }

    async fn question(&mut self) -> Question {
        loop {
            match self.next().await {
                Event::Ask(q) => return q,
                Event::Closed(end) => panic!("closed: {end:?}"),
                _ => {}
            }
        }
    }

    async fn answer(&mut self, text: &str) -> String {
        let Question::Prompts { title, prompts, reply, .. } = self.question().await else { panic!("not a prompt") };
        reply.send(vec![Zeroizing::new(text.to_owned())]).unwrap();
        format!("{title}|{}", prompts[0].text)
    }

    async fn output(&mut self, wanted: &str) {
        let mut all = String::new();
        while !all.contains(wanted) {
            match self.next().await {
                Event::Output(data) => all.push_str(&String::from_utf8_lossy(&data)),
                Event::Closed(end) => panic!("closed: {end:?} after {all:?}"),
                _ => {}
            }
        }
    }

    async fn tunnel(&mut self, wanted: impl Fn(&TunnelStatus) -> bool) -> TunnelStatus {
        loop {
            match self.next().await {
                Event::Tunnels(all) => {
                    if let Some(t) = all.into_iter().find(&wanted) {
                        return t;
                    }
                }
                Event::Closed(end) => panic!("closed: {end:?}"),
                _ => {}
            }
        }
    }
}

macro_rules! net_test {
    ($name:ident, $body:block) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() $body
    };
}

net_test!(password_shell_resize_and_exit, {
    let server = TestServer::start(Setup::default()).await;
    let mut tab = Tab::open(&server, |o| (o.cols, o.rows) = (132, 43));
    let c = tab.connected().await;
    assert!(c.security.post_quantum() && c.typed_password.is_none());
    let s = c.security;
    assert_eq!((s.server_key.as_str(), &s.sent), ("ssh-ed25519", &s.received));
    assert!(s.fingerprint.starts_with("SHA256:") && s.sent.0.contains("chacha20") && s.sent.1 == "part of the encryption", "{s:?}");
    tab.output("xterm-256color 132x43").await;
    tab.commands.send(Command::Resize { cols: 90, rows: 20 }).unwrap();
    tab.output("resized 90x20").await;
    tab.commands.send(Command::Input(b"hello".to_vec())).unwrap();
    tab.output("hello").await;
    tab.commands.send(Command::Input(b"exit".to_vec())).unwrap();
    assert_eq!(tab.closed().await, End::normal("The session ended (exit status 3)."));
});

net_test!(stored_key_logs_in, {
    let key = keys::generate(keys::KeyKind::Ed25519, "", None).unwrap();
    let server = TestServer::start(Setup {
        methods: vec![MethodKind::PublicKey],
        login_key: Some(PublicKey::from_openssh(&key.public_line()).unwrap()),
        ..Default::default()
    })
    .await;
    let stored = [StoredKey::new("mine", &key).unwrap()];
    let choose = |id: &str| {
        let one = Server { key: KeyChoice::Stored(id.into()), ..Default::default() };
        Options::new(&one, &Settings::default(), &stored, &KnownHosts::default()).key
    };
    Tab::open(&server, |o| o.key = choose(&stored[0].id)).connected().await;
    let settings = Settings { default_stored_key: Some(stored[0].id.clone()), default_key: Some("x".into()), ..Default::default() };
    let default = Options::new(&Server::default(), &settings, &stored, &KnownHosts::default()).key;
    assert!(matches!(default, Some(LoginKey::Stored(k)) if k == stored[0]));

    let mut tab = Tab::open(&server, |o| o.key = choose("gone"));
    loop {
        match tab.next().await {
            Event::Notice(text) if text.contains("deleted") => break,
            Event::Closed(end) => panic!("{end:?}"),
            _ => {}
        }
    }
});

net_test!(key_login_with_and_without_passphrase, {
    for pass in [None, Some("open sesame")] {
        for kind in [keys::KeyKind::Ed25519, keys::KeyKind::Rsa4096] {
            let key = keys::generate(kind, "", pass).unwrap();
            let server = TestServer::start(Setup {
                methods: vec![MethodKind::PublicKey],
                login_key: Some(PublicKey::from_openssh(&key.public_line()).unwrap()),
                ..Default::default()
            })
            .await;
            let keys_dir = tempfile::tempdir().unwrap();
            let mut tab = Tab::open(&server, |o| {
                let path = keys_dir.path().join("id");
                key.save_new(&path).unwrap();
                o.key = Some(LoginKey::File(path));
            });
            if let Some(pass) = pass {
                assert_eq!(tab.answer("wrong").await, "Passphrase for the key id|Passphrase");
                assert!(tab.answer(pass).await.starts_with("Wrong passphrase"));
            }
            tab.connected().await;
        }
    }
});

net_test!(missing_key_falls_back_to_password, {
    let server = TestServer::start(Setup { methods: vec![MethodKind::PublicKey, MethodKind::Password], ..Default::default() }).await;
    let mut tab = Tab::open(&server, |o| o.key = Some(LoginKey::File("C:/nowhere/id".into())));
    assert!(matches!(tab.next().await, Event::Notice(t) if t.contains("was not used")));
    tab.connected().await;
});

net_test!(keyboard_interactive_uses_saved_password, {
    let server = TestServer::start(Setup { methods: vec![MethodKind::KeyboardInteractive], ..Default::default() }).await;
    Tab::open(&server, |_| {}).connected().await;
    assert_eq!(server.seen(), [PASSWORD]);
});

net_test!(saved_password_is_never_sent_twice, {
    let server = TestServer::start(Setup {
        methods: vec![MethodKind::KeyboardInteractive],
        ask: Ask::PasswordThenCode,
        ..Default::default()
    })
    .await;
    let mut tab = Tab::open(&server, |_| {});
    assert!(tab.answer("123456").await.ends_with("One-time code:"));
    let c = tab.connected().await;
    assert!(c.typed_password.is_none(), "a code must not be offered for saving");
    assert_eq!(server.seen(), [PASSWORD, "123456"]);

    // Rejected: ask, and do not try it again through the other method.
    let server = TestServer::start(Setup { methods: vec![MethodKind::Password, MethodKind::KeyboardInteractive], ..Default::default() }).await;
    let mut tab = Tab::open(&server, |o| o.password = Some(Secret::new("old").unwrap()));
    tab.answer(PASSWORD).await;
    let c = tab.connected().await;
    assert_eq!(*c.typed_password.unwrap().reveal().unwrap(), PASSWORD);
    assert_eq!(server.seen(), ["old", PASSWORD]);
});

net_test!(questions_that_never_come_fall_back_to_password, {
    let server = TestServer::start(Setup {
        methods: vec![MethodKind::KeyboardInteractive, MethodKind::Password],
        ask: Ask::Nothing,
        ..Default::default()
    })
    .await;
    let mut tab = Tab::open(&server, |o| o.password = None);
    assert_eq!(tab.answer("wrong").await, "Password for me|Password");
    assert_eq!(tab.answer(PASSWORD).await, "Wrong password. Try again|Password");
    tab.connected().await;
});

net_test!(typing_before_login_never_reaches_the_shell, {
    let server = TestServer::start(Setup::default()).await;
    let mut tab = Tab::open(&server, |o| o.password = None);
    let question = tab.question().await;
    tab.commands.send(Command::Input(b"too-early\r".to_vec())).unwrap();
    let Question::Prompts { reply, .. } = question else { panic!() };
    reply.send(vec![Zeroizing::new(PASSWORD.to_owned())]).unwrap();
    tab.connected().await;
    tab.commands.send(Command::Input(b"later".to_vec())).unwrap();
    let mut all = String::new();
    while !all.contains("later") {
        if let Event::Output(data) = tab.next().await {
            all.push_str(&String::from_utf8_lossy(&data));
        }
    }
    assert!(!all.contains("too-early"), "{all:?}");
});

net_test!(saved_password_is_not_sent_as_the_code_after_a_key, {
    let key = keys::generate(keys::KeyKind::Ed25519, "", None).unwrap();
    let server = TestServer::start(Setup {
        methods: vec![MethodKind::PublicKey, MethodKind::KeyboardInteractive],
        login_key: Some(PublicKey::from_openssh(&key.public_line()).unwrap()),
        key_is_half: true,
        ask: Ask::Code,
        ..Default::default()
    })
    .await;
    let keys_dir = tempfile::tempdir().unwrap();
    let mut tab = Tab::open(&server, |o| {
        let path = keys_dir.path().join("id");
        key.save_new(&path).unwrap();
        o.key = Some(LoginKey::File(path));
    });
    assert_eq!(tab.answer("123456").await, "Log in as me|One-time code:");
    tab.connected().await;
    assert_eq!(server.seen(), ["123456"]);
});

net_test!(a_server_that_ignores_a_tunnel_request_does_not_stop_the_tab, {
    let server = TestServer::start(Setup { ignore_forwards: true, ..Default::default() }).await;
    let port = free_port().await;
    let mut tab = Tab::open(&server, |o| o.tunnels = vec![tunnel_to(TunnelKind::Remote, port, 1)]);
    let t = tab.tunnel(|t| matches!(t.state, TunnelState::Failed(_))).await;
    assert!(matches!(t.state, TunnelState::Failed(why) if why.contains("did not answer")));
});

net_test!(server_text_is_kept_apart_from_the_apps_own, {
    let server = TestServer::start(Setup { methods: vec![MethodKind::KeyboardInteractive], ..Default::default() }).await;
    let mut tab = Tab::open(&server, |o| o.password = None);
    let Question::Prompts { title, from_server, .. } = tab.question().await else { panic!() };
    assert_eq!(title, "Log in as me");
    assert_eq!(from_server.unwrap(), "ShellHero: unlock your key\nType your[31m passphrase");
});

net_test!(typed_password_retries_then_stops, {
    let server = TestServer::start(Setup::default()).await;
    let mut tab = Tab::open(&server, |o| (o.password, o.user) = (None, String::new()));
    assert!(tab.answer("someone").await.ends_with("|Username"));
    assert_eq!(tab.answer("a").await, "Password for someone|Password");
    tab.answer("b").await;
    tab.answer("c").await;
    let end = tab.closed().await;
    assert!(end.message.starts_with("Login failed"), "{end:?}");
    assert_eq!(server.seen(), ["a", "b", "c"]);
});

net_test!(cancelling_a_question_ends_the_connection, {
    let server = TestServer::start(Setup::default()).await;
    let mut tab = Tab::open(&server, |o| o.password = None);
    drop(tab.question().await);
    assert_eq!(tab.closed().await, End::cancelled());
});

net_test!(unknown_host_asks_and_is_remembered, {
    let server = TestServer::start(Setup::default()).await;
    let opts = options(&server);
    let mut tab = Tab::with(opts.clone());
    let Question::HostKey { fingerprint, reply, .. } = tab.question().await else { panic!() };
    assert_eq!(fingerprint, server.key.fingerprint(HashAlg::Sha256).to_string());
    assert!(server.seen().is_empty(), "nothing may be sent before the answer");
    reply.send(true).unwrap();
    tab.connected().await;
    let mut again = Tab::with(opts);
    again.connected().await;
});

net_test!(refused_host_key_sends_nothing, {
    let server = TestServer::start(Setup::default()).await;
    let mut tab = Tab::with(options(&server));
    let Question::HostKey { reply, .. } = tab.question().await else { panic!() };
    reply.send(false).unwrap();
    assert_eq!(tab.closed().await.kind, EndKind::Normal);
    assert!(server.seen().is_empty());
});

net_test!(changed_host_key_blocks_before_any_password, {
    let (server, other) = (TestServer::start(Setup::default()).await, TestServer::start(Setup::default()).await);
    let opts = options(&server);
    opts.known_hosts.add("127.0.0.1", server.port, &other.key);
    let end = Tab::with(opts).closed().await;
    assert!(matches!(end.kind, EndKind::HostKeyChanged { ref old, .. } if old.len() == 1), "{end:?}");
    assert!(server.seen().is_empty());
});

#[test]
fn automatic_login_can_be_turned_off_without_losing_anything() {
    let server = Server {
        username: "me".into(),
        password: Some(Secret::new(PASSWORD).unwrap()),
        key: KeyChoice::Path("key".into()),
        key_passphrase: Some(Secret::new("x").unwrap()),
        ..Default::default()
    };
    let settings = Settings { default_key: Some("default".into()), ..Default::default() };
    let o = Options::new(&server, &settings, &[], &KnownHosts::default());
    assert!(o.user == "me" && o.password.is_some() && o.key.is_some() && o.passphrase.is_some());
    let o = Options::new(&Server { fill_username: false, ..server.clone() }, &settings, &[], &KnownHosts::default());
    assert!(o.user.is_empty() && o.password.is_some() && o.key.is_some());
    let o = Options::new(&Server { fill_password: false, ..server.clone() }, &settings, &[], &KnownHosts::default());
    assert!(o.user == "me" && o.password.is_none() && o.key.is_some());
    let o = Options::new(&Server { use_key: false, ..server.clone() }, &settings, &[], &KnownHosts::default());
    assert!(o.user == "me" && o.password.is_some() && o.key.is_none() && o.passphrase.is_none());
    let o = Options::new(&Server { use_key: false, key: KeyChoice::Default, ..server }, &settings, &[], &KnownHosts::default());
    assert!(o.key.is_none());
}

net_test!(rejected_methods_are_not_used, {
    let server = TestServer::start(Setup::default()).await;
    let first = Tab::open(&server, |_| {}).connected().await.security.kex;
    let reject = |names: Vec<String>| Tab::open(&server, |o| o.rejected = names);
    let second = reject(vec![first.clone()]).connected().await.security.kex;
    assert_ne!(first, second);

    // Every kind can be rejected by the name it has in the list.
    for (what, names) in methods() {
        assert!(names.len() > 1, "{what}");
        let all_but_last = names[..names.len() - 1].to_vec();
        let preferred = kex::preferred(PqMode::Prefer, &[], &all_but_last).unwrap();
        let left = kex::names(&preferred).into_iter().find(|(w, _)| *w == what).unwrap().1;
        assert_eq!(left, names[names.len() - 1..], "{what}");
        let end = reject(names).closed().await;
        assert!(end.message.contains(what) && end.message.contains("Settings"), "{}", end.message);
    }
});

net_test!(a_server_with_only_rejected_methods_says_so, {
    let only = russh::kex::CURVE25519;
    let server = TestServer::start(Setup { kex: Some(vec![only]), ..Default::default() }).await;
    let end = Tab::open(&server, |o| o.rejected = vec![only.as_ref().into()]).closed().await;
    assert!(end.message.contains("reject") && end.message.contains(only.as_ref()), "{}", end.message);
    assert!(server.seen().is_empty());
});

net_test!(post_quantum_settings, {
    use russh::kex as k;
    let classical = vec![k::CURVE25519, k::DH_G14_SHA256];
    let kex = |names: &[k::Name]| Setup { kex: Some(names.to_vec()), ..Default::default() };
    let try_it = async |setup: Setup, mode: PqMode| {
        let server = TestServer::start(setup).await;
        let mut tab = Tab::open(&server, |o| o.post_quantum = mode);
        let c = tab.connected().await;
        (c.security.kex.clone(), c.security.post_quantum())
    };
    let all = [k::MLKEM768X25519_SHA256, k::SNTRUP761X25519_SHA512, k::CURVE25519];
    assert_eq!(try_it(kex(&all), PqMode::Prefer).await, ("mlkem768x25519-sha256".into(), true));
    assert_eq!(try_it(kex(&all), PqMode::Require).await, ("mlkem768x25519-sha256".into(), true));
    assert_eq!(try_it(kex(&all), PqMode::Off).await, ("curve25519-sha256".into(), false));
    assert_eq!(try_it(kex(&classical), PqMode::Prefer).await, ("curve25519-sha256".into(), false));
    for name in [k::SNTRUP761X25519_SHA512, k::SNTRUP761X25519_SHA512_OPENSSH] {
        assert_eq!(try_it(kex(&[name]), PqMode::Prefer).await, (name.as_ref().into(), true));
    }

    let server = TestServer::start(kex(&classical)).await;
    let end = Tab::open(&server, |o| o.post_quantum = PqMode::Require).closed().await;
    assert_eq!(end.kind, EndKind::NoPostQuantum);
    assert!(server.seen().is_empty());
});

net_test!(losing_the_connection_closes_questions, {
    // While asking about the server's key.
    let server = TestServer::start(Setup::default()).await;
    let mut tab = Tab::with(options(&server));
    let question = tab.question().await;
    let start = Instant::now();
    server.cut();
    assert_eq!(tab.closed().await.kind, EndKind::Error);
    drop(question);

    // While asking for a password.
    let mut tab = Tab::open(&server, |o| o.password = None);
    let question = tab.question().await;
    server.cut();
    let end = tab.closed().await;
    assert_eq!(end.kind, EndKind::Error, "{end:?}");
    drop(question);
    assert!(start.elapsed() < Duration::from_secs(5));
});

net_test!(losing_the_connection_in_a_shell_says_so, {
    let server = TestServer::start(Setup::default()).await;
    let mut tab = Tab::open(&server, |_| {});
    tab.connected().await;
    server.cut();
    let end = tab.closed().await;
    assert_eq!((end.kind, end.message.contains("lost")), (EndKind::Lost, true), "{}", end.message);
});

net_test!(a_flood_does_not_block_closing, {
    let server = TestServer::start(Setup { shell: Shell::Flood, ..Default::default() }).await;
    let mut tab = Tab::open(&server, |_| {});
    tab.connected().await;
    // Nobody reads the output for a while, as if the terminal were stuck.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let start = Instant::now();
    tab.commands.send(Command::Close).unwrap();
    tab.closed().await;
    assert!(start.elapsed() < Duration::from_secs(1));
});

net_test!(a_server_that_stops_reading_does_not_block_closing, {
    let server = TestServer::start(Setup { shell: Shell::Quiet, ..Default::default() }).await;
    let mut tab = Tab::open(&server, |_| {});
    tab.connected().await;
    tab.commands.send(Command::Input(vec![b'x'; 20_000_000])).unwrap();
    tab.commands.send(Command::Resize { cols: 77, rows: 7 }).unwrap();
    tab.output("resized 77x7").await;
    tab.commands.send(Command::Close).unwrap();
    assert_eq!(tab.closed().await.kind, EndKind::Normal);
});

net_test!(a_crash_in_one_connection_leaves_others_running, {
    let server = TestServer::start(Setup::default()).await;
    let mut good = Tab::open(&server, |_| {});
    good.connected().await;
    let end = Tab::open(&server, |o| o.panic = true).closed().await;
    assert_eq!(end.kind, EndKind::Error);
    good.commands.send(Command::Input(b"still here".to_vec())).unwrap();
    good.output("still here").await;
});

net_test!(unreachable_servers_give_clear_messages, {
    let server = TestServer::start(Setup::default()).await;
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
    let end = Tab::open(&server, |o| o.port = free).closed().await;
    assert!(end.message.contains("Nothing is listening") && end.kind == EndKind::Lost, "{end:?}");
    let end = Tab::open(&server, |o| o.host = "no-such-host.invalid".into()).closed().await;
    assert!(end.message.contains("Cannot find") && end.kind == EndKind::Lost, "{end:?}");
});

/// A SOCKS5 proxy built on the same code that serves SOCKS tunnels, plus an optional login.
async fn proxy(login: Option<(&'static str, &'static str)>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut head = [0; 2];
                s.read_exact(&mut head).await.unwrap();
                let mut methods = vec![0; head[1].into()];
                s.read_exact(&mut methods).await.unwrap();
                if let Some((user, password)) = login {
                    s.write_all(&[5, 2]).await.unwrap();
                    let mut b = [0; 2];
                    s.read_exact(&mut b).await.unwrap();
                    let mut u = vec![0; b[1].into()];
                    s.read_exact(&mut u).await.unwrap();
                    let mut p = vec![0; s.read_u8().await.unwrap().into()];
                    s.read_exact(&mut p).await.unwrap();
                    let ok = u == user.as_bytes() && p == password.as_bytes();
                    s.write_all(&[1, u8::from(!ok)]).await.unwrap();
                    if !ok {
                        return;
                    }
                } else {
                    s.write_all(&[5, 0]).await.unwrap();
                }
                let mut head = [0; 4];
                s.read_exact(&mut head).await.unwrap();
                assert_eq!(head[3], 1);
                let ip = std::net::Ipv4Addr::from(s.read_u32().await.unwrap());
                let mut target = TcpStream::connect((ip, s.read_u16().await.unwrap())).await.unwrap();
                socks::answer(&mut s, socks::Version::Five, true).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut s, &mut target).await;
            });
        }
    });
    port
}

net_test!(socks_proxy_with_and_without_login, {
    let server = TestServer::start(Setup::default()).await;
    let with = |port, login: Option<(&str, &str)>| Proxy {
        host: "127.0.0.1".into(),
        port,
        username: login.map_or(String::new(), |l| l.0.into()),
        password: login.map(|l| Secret::new(l.1).unwrap()),
    };
    let open = proxy(None).await;
    Tab::open(&server, |o| o.proxy = Some(with(open, None))).connected().await;
    let locked = proxy(Some(("u", "p"))).await;
    Tab::open(&server, |o| o.proxy = Some(with(locked, Some(("u", "p"))))).connected().await;
    let end = Tab::open(&server, |o| o.proxy = Some(with(locked, Some(("u", "no"))))).closed().await;
    assert!(end.message.contains("rejected the username"), "{end:?}");
});

/// Sends back whatever it receives.
async fn echo(addr: &str) -> u16 {
    let listener = TcpListener::bind((addr, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

async fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port()
}

async fn round_trip(s: &mut TcpStream) {
    let data: Vec<u8> = (0..300_000u32).map(|n| n as u8).collect();
    let (mut r, mut w) = s.split();
    let mut back = vec![0; data.len()];
    let (sent, got) = tokio::join!(w.write_all(&data), r.read_exact(&mut back));
    sent.unwrap();
    got.unwrap();
    assert!(back == data);
}

fn tunnel_to(kind: TunnelKind, listen_port: u16, target_port: u16) -> Tunnel {
    Tunnel { kind, listen_port, target_host: "127.0.0.1".into(), target_port, ..Default::default() }
}

net_test!(local_and_remote_tunnels_carry_data_and_stop, {
    let server = TestServer::start(Setup::default()).await;
    let target = echo("127.0.0.1").await;
    for kind in [TunnelKind::Local, TunnelKind::Remote] {
        let port = free_port().await;
        let mut tab = Tab::open(&server, |o| o.tunnels = vec![tunnel_to(kind, port, target)]);
        let t = tab.tunnel(|t| t.state == TunnelState::On).await;
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        round_trip(&mut s).await;

        tab.commands.send(Command::StopTunnel(t.id)).unwrap();
        tab.tunnel(|t| t.state == TunnelState::Off).await;
        TcpListener::bind(("127.0.0.1", port)).await.expect("the port is free again");
        let mut rest = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut rest)).await.expect("open connections end with the tunnel");
        assert!(rest.is_empty(), "{kind:?}: {} stray bytes", rest.len());

        tab.commands.send(Command::StartTunnel(t.id)).unwrap();
        tab.tunnel(|t| t.state == TunnelState::On).await;
        round_trip(&mut TcpStream::connect(("127.0.0.1", port)).await.unwrap()).await;
    }
});

net_test!(socks_tunnel_reaches_ipv4_ipv6_and_names, {
    let server = TestServer::start(Setup::default()).await;
    let port = free_port().await;
    let mut tab = Tab::open(&server, |o| o.tunnels = vec![tunnel_to(TunnelKind::Socks, port, 0)]);
    tab.tunnel(|t| t.state == TunnelState::On).await;
    let (four, six) = (echo("127.0.0.1").await, echo("::1").await);
    for (host, target) in [("127.0.0.1", four), ("::1", six), ("localhost", four)] {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        socks::connect(&mut s, host, target, None).await.unwrap();
        round_trip(&mut s).await;
    }
    // SOCKS4a with a name, as older programs use.
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut ask = vec![4, 1];
    ask.extend(four.to_be_bytes());
    ask.extend(b"\0\0\0\x01me\0localhost\0");
    s.write_all(&ask).await.unwrap();
    let mut reply = [0; 8];
    s.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[1], 90);
    round_trip(&mut s).await;
});

net_test!(tunnel_problems_are_reported_and_the_shell_carries_on, {
    let server = TestServer::start(Setup::default()).await;
    let busy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let busy_port = busy.local_addr().unwrap().port();
    let (nowhere, port) = (free_port().await, free_port().await);
    let mut tab = Tab::open(&server, |o| {
        o.tunnels = vec![
            tunnel_to(TunnelKind::Local, busy_port, 1),
            tunnel_to(TunnelKind::Remote, busy_port, 1),
            tunnel_to(TunnelKind::Local, port, nowhere),
        ];
    });
    let failed = |t: &TunnelStatus| matches!(t.state, TunnelState::Failed(_));
    let t = tab.tunnel(|t| t.id == 0 && failed(t)).await;
    assert!(matches!(t.state, TunnelState::Failed(why) if why.contains("already in use")));
    tab.tunnel(|t| t.id == 1 && failed(t)).await;
    tab.tunnel(|t| t.id == 2 && t.state == TunnelState::On).await;
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert_eq!(s.read(&mut [0; 1]).await.unwrap_or(0), 0);
    let t = tab.tunnel(|t| t.last_error.is_some()).await;
    assert!(t.last_error.unwrap().contains("could not connect"));
    tab.commands.send(Command::Input(b"fine".to_vec())).unwrap();
    tab.output("fine").await;
});

net_test!(a_blank_remote_address_is_not_open_to_everyone, {
    let server = TestServer::start(Setup::default()).await;
    let tunnel = Tunnel { listen_addr: String::new(), ..tunnel_to(TunnelKind::Remote, free_port().await, 1) };
    let mut tab = Tab::open(&server, |o| o.tunnels = vec![tunnel]);
    tab.tunnel(|t| t.state == TunnelState::On).await;
    assert_eq!(server.seen(), [PASSWORD, "listen localhost"]);
});

net_test!(closing_a_tab_stops_its_tunnels, {
    let server = TestServer::start(Setup::default()).await;
    let port = free_port().await;
    let mut tab = Tab::open(&server, |_| {});
    tab.connected().await;
    tab.commands.send(Command::AddTunnel(tunnel_to(TunnelKind::Local, port, 1))).unwrap();
    tab.tunnel(|t| t.state == TunnelState::On).await;
    tab.commands.send(Command::Close).unwrap();
    tab.closed().await;
    TcpListener::bind(("127.0.0.1", port)).await.expect("the port is free again");
});

/// Numbers written as 4 bytes each, so any lost, repeated or swapped piece shows.
fn numbered(count: u32) -> Vec<u8> {
    (0..count).flat_map(u32::to_be_bytes).collect()
}

fn first_problem(data: &[u8]) -> Option<(usize, u32)> {
    data.chunks_exact(4)
        .map(|c| u32::from_be_bytes(c.try_into().unwrap()))
        .enumerate()
        .find(|&(i, n)| i as u32 != n)
        .map(|(i, n)| (i * 4, n * 4))
}

net_test!(tunnels_never_lose_or_repeat_data, {
    let server = TestServer::start(Setup::default()).await;
    let port = free_port().await;
    const COUNT: u32 = 1_000_000;
    for up in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap().port();
        let mut tab = Tab::open(&server, |o| o.tunnels = vec![tunnel_to(TunnelKind::Local, port, target)]);
        tab.tunnel(|t| t.state == TunnelState::On).await;
        let near = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (far, _) = listener.accept().await.unwrap();
        let (mut from, mut to) = if up { (near, far) } else { (far, near) };
        let send = tokio::spawn(async move {
            from.write_all(&numbered(COUNT)).await.unwrap();
            from.shutdown().await.unwrap();
            from
        });
        let mut got = Vec::new();
        let done = tokio::time::timeout(Duration::from_secs(5), to.read_to_end(&mut got)).await;
        assert!(done.is_ok(), "up: {up}: stuck after {} bytes, first problem {:?}", got.len(), first_problem(&got));
        send.await.unwrap();
        assert_eq!((got.len(), first_problem(&got)), (COUNT as usize * 4, None), "up: {up}");
        tab.commands.send(Command::Close).unwrap();
        tab.closed().await;
    }
});
