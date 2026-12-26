use std::fs;

use super::*;
use crate::ssh::{
    Command, Event, Question, connect, file_server,
    tests::{self, PASSWORD, Setup, TestServer, options},
};

struct Window {
    files: Files,
    _server: TestServer,
    _commands: mpsc::UnboundedSender<Command>,
    events: mpsc::Receiver<Event>,
    /// The folder on the "server", and one on this PC.
    there: tempfile::TempDir,
    here: tempfile::TempDir,
}

fn path(p: &str) -> RemotePath {
    RemotePath::from(p)
}

impl Window {
    async fn open(setup: impl FnOnce(&mut file_server::Setup)) -> Self {
        let there = tempfile::tempdir().unwrap();
        let mut files = file_server::Setup { root: there.path().into(), posix_rename: true, ..Default::default() };
        setup(&mut files);
        let server = TestServer::start(Setup { files: Some(files), ..Default::default() }).await;
        let options = options(&server);
        options.known_hosts.add("127.0.0.1", server.port, &server.key);
        let (commands, mut events) = connect(options, &tokio::runtime::Handle::current());
        while !matches!(events.recv().await.expect("connected"), Event::Connected(_)) {}
        let (files, desk) = files_pair();
        commands.send(Command::Files(desk)).unwrap();
        Self { files, _server: server, _commands: commands, events, there, here: tempfile::tempdir().unwrap() }
    }

    fn ask(&self, ask: Ask) {
        self.files.asks.send(ask).unwrap();
    }

    async fn next(&mut self) -> Told {
        let next = async {
            loop {
                tokio::select! {
                    told = self.files.told.recv() => return told.expect("files ended"),
                    // The shell's output has to go somewhere.
                    _ = self.events.recv() => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), next).await.expect("nothing happened")
    }

    async fn list(&mut self, p: &str) -> Result<Listing, String> {
        self.ask(Ask::List { path: path(p), ticket: 7 });
        loop {
            if let Told::Listed { ticket: 7, result } = self.next().await {
                return result;
            }
        }
    }

    async fn changed(&mut self, ask: Ask) -> Result<(), String> {
        self.ask(ask);
        loop {
            if let Told::Changed(result) = self.next().await {
                return result;
            }
        }
    }

    /// Waits until no job can go on by itself.
    async fn settled(&mut self) -> Vec<Job> {
        loop {
            if let Told::Jobs(jobs) = self.next().await
                && !jobs.is_empty()
                && !jobs.iter().any(|j| matches!(j.state, State::Waiting | State::Running))
            {
                return jobs;
            }
        }
    }

    async fn upload(&mut self, names: &[&str], to: &str) -> Vec<Job> {
        self.ask(Ask::Upload { from: names.iter().map(|n| self.here.path().join(n)).collect(), to: path(to) });
        self.settled().await
    }

    async fn download(&mut self, names: &[&str]) -> Vec<Job> {
        self.ask(Ask::Download { from: names.iter().map(|n| path(n)).collect(), to: self.here.path().into() });
        self.settled().await
    }
}

fn files_pair() -> (Files, Desk) {
    super::files()
}

fn make(dir: &tempfile::TempDir, name: &str, data: &[u8]) {
    let path = dir.path().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn get(dir: &tempfile::TempDir, name: &str) -> Vec<u8> {
    fs::read(dir.path().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// All files in a folder, so that nothing unfinished goes unnoticed.
fn all(dir: &tempfile::TempDir) -> Vec<String> {
    fn walk(dir: &Path, root: &Path, found: &mut Vec<String>) {
        for e in fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            found.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
            if path.is_dir() {
                walk(&path, root, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(dir.path(), dir.path(), &mut found);
    found.sort();
    found
}

const DONE: State = State::Done { left_out: 0 };

#[test]
fn names_from_the_server_are_made_safe() {
    let cases = [
        ("a.txt", "a.txt"), ("..", "_"), ("...", "_"), ("a/../b", "a_.._b"), ("C:\\x", "C__x"), ("a:stream", "a_stream"),
        ("CON", "_CON"), ("nul.txt", "_nul.txt"), ("com1", "_com1"), ("LPT¹.x", "_LPT¹.x"), ("COM10", "COM10"),
        ("name. ", "name"), ("a\nb", "a_b"), ("", "_"), (".bashrc", ".bashrc"),
    ];
    for (name, safe) in cases {
        assert_eq!(local_name(name.as_bytes()), safe, "{name:?}");
    }
    assert_eq!(shown("gpj.\u{202e}exe".as_bytes()), "gpj.\u{fffd}exe");
    let mut taken = HashSet::new();
    assert_eq!(["A.txt", "a.txt", "a.TXT", ".x", ".X"].map(|n| free_name(n, &mut taken)), ["A.txt", "a (2).txt", "a (3).TXT", ".x", ".X (2)"]);
    assert_eq!([parent(&path("/a/b/")), parent(&path("/a")), parent(&path("/"))], [path("/a"), path("/"), path("/")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn folders_are_listed_and_changed() {
    let mut w = Window::open(|f| f.links = vec![("/to-dir", "/dir"), ("/broken", "/nowhere")]).await;
    make(&w.there, "dir/inner.txt", b"12345");
    make(&w.there, "file.txt", b"123");
    let top = w.list("").await.unwrap();
    assert_eq!(top.path, path("/"));
    let mut seen: Vec<_> = top.entries.iter().map(|e| (e.name.as_str(), e.kind, e.link, e.modified.is_some())).collect();
    seen.sort_by_key(|e| e.0);
    assert_eq!(seen, [
        ("broken", Kind::Other, true, true),
        ("dir", Kind::Folder, false, true),
        ("file.txt", Kind::File, false, true),
        ("to-dir", Kind::Folder, true, true),
    ]);
    // Through a link, to where it really is.
    let inner = w.list("/to-dir").await.unwrap();
    assert_eq!((inner.path, inner.entries[0].size), (path("/dir"), 5));
    assert_eq!(w.list("/none").await.unwrap_err(), "/none: It does not exist.");

    w.changed(Ask::MakeFolder(path("/new"))).await.unwrap();
    w.changed(Ask::Rename { from: path("/file.txt"), to: path("/new/moved.txt") }).await.unwrap();
    let taken = w.changed(Ask::Rename { from: path("/new/moved.txt"), to: path("/dir") }).await;
    assert_eq!(taken.unwrap_err(), "dir exists already.");
    // Deleting a link leaves what it leads to.
    w.changed(Ask::Delete(vec![path("/to-dir"), path("/new")])).await.unwrap();
    assert_eq!(all(&w.there), ["dir", "dir/inner.txt"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_and_folders_are_copied_both_ways() {
    let mut w = Window::open(|_| {}).await;
    let big: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
    make(&w.here, "up/big.bin", &big);
    make(&w.here, "up/deep/er/small.txt", b"small");
    make(&w.here, "up/empty", b"");
    fs::create_dir(w.here.path().join("up/none")).unwrap();
    let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::options().write(true).open(w.here.path().join("up/empty")).unwrap().set_modified(old).unwrap();
    let jobs = w.upload(&["up"], "/").await;
    assert_eq!((jobs[0].state.clone(), jobs[0].done, jobs[0].total), (DONE, 3_000_005, 3_000_005));
    let expected = ["up", "up/big.bin", "up/deep", "up/deep/er", "up/deep/er/small.txt", "up/empty", "up/none"];
    assert_eq!(all(&w.there), expected);
    assert!(get(&w.there, "up/big.bin") == big);
    assert_eq!(fs::metadata(w.there.path().join("up/empty")).unwrap().modified().unwrap(), old);

    fs::remove_dir_all(w.here.path().join("up")).unwrap();
    let jobs = w.download(&["/up", "/up/deep/er/small.txt"]).await;
    assert!(jobs.iter().all(|j| j.state == DONE), "{jobs:?}");
    assert_eq!(all(&w.here), [&["small.txt"][..], &expected].concat());
    assert!(get(&w.here, "up/big.bin") == big);
    assert_eq!(fs::metadata(w.here.path().join("up/empty")).unwrap().modified().unwrap(), old);
    w.ask(Ask::Clear);
    while !matches!(w.next().await, Told::Jobs(jobs) if jobs.is_empty()) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_replaced_without_asking() {
    for posix_rename in [true, false] {
        let mut w = Window::open(|f| f.posix_rename = posix_rename).await;
        make(&w.here, "d/a", b"new a");
        make(&w.here, "d/b", b"new b");
        make(&w.there, "d/a", b"old");
        let jobs = w.upload(&["d"], "/").await;
        assert_eq!(jobs[0].state, State::Exists(vec!["a".into()]));
        assert_eq!(all(&w.there), ["d", "d/a"]);
        // A job that waits for an answer does not hold up others.
        make(&w.here, "other", b"x");
        assert_eq!(w.upload(&["other"], "/").await[2 - 1].state, DONE);
        w.ask(Ask::Decide { id: jobs[0].id, replace: false });
        assert_eq!(w.settled().await[0].state, DONE);
        assert_eq!((get(&w.there, "d/a"), get(&w.there, "d/b")), (b"old".to_vec(), b"new b".to_vec()));

        let id = w.upload(&["d"], "/").await[2].id;
        w.ask(Ask::Decide { id, replace: true });
        assert_eq!(w.settled().await[2].state, DONE);
        assert_eq!(get(&w.there, "d/a"), b"new a");
        assert_eq!(all(&w.there), ["d", "d/a", "d/b", "other"]);

        make(&w.there, "d/a", b"from the server");
        let id = w.download(&["/d"]).await[3].id;
        assert_eq!(get(&w.here, "d/a"), b"new a");
        w.ask(Ask::Decide { id, replace: true });
        assert_eq!(w.settled().await[3].state, DONE);
        assert_eq!(get(&w.here, "d/a"), b"from the server");
        assert_eq!(all(&w.here), ["d", "d/a", "d/b", "other"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_in_a_fixed_folder_can_be_replaced() {
    let mut w = Window::open(|f| f.fixed = "/fixed").await;
    make(&w.there, "fixed/a", b"old and longer");
    make(&w.here, "a", b"new");
    make(&w.here, "b", b"new");
    let jobs = w.upload(&["a", "b"], "/fixed").await;
    assert_eq!(jobs[1].state, State::Failed("b: Permission denied.".into()));
    w.ask(Ask::Decide { id: jobs[0].id, replace: true });
    assert_eq!(w.settled().await[0].state, DONE);
    assert_eq!(get(&w.there, "fixed/a"), b"new");
    assert_eq!(all(&w.there), ["fixed", "fixed/a"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_job_leaves_nothing_behind() {
    let mut w = Window::open(|f| f.slow = Duration::from_millis(20)).await;
    let big = vec![7; 8_000_000];
    make(&w.here, "up", &big);
    make(&w.there, "down", &big);
    w.ask(Ask::Upload { from: vec![w.here.path().join("up")], to: path("/") });
    w.ask(Ask::Download { from: vec![path("/down")], to: w.here.path().into() });
    let mut stopped = 0;
    loop {
        if let Told::Jobs(jobs) = w.next().await {
            if jobs.iter().filter(|j| j.state == State::Stopped).count() == 2 {
                break;
            }
            if let Some(j) = jobs.iter().find(|j| j.state == State::Running && j.done > 0 && j.id > stopped) {
                // Folders can be opened meanwhile.
                assert!(w.list("/").await.unwrap().entries.iter().any(|e| e.name == "down"));
                stopped = j.id;
                w.ask(Ask::Stop(j.id));
            }
        }
    }
    assert_eq!((all(&w.here), all(&w.there)), (vec!["up".to_string()], vec!["down".to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_server_cannot_write_elsewhere() {
    let mut w = Window::open(|f| {
        f.odd = vec![b"../../up", b"..\\..\\up", b"C:\\x", b"NUL", b"ok", b"OK", b"\xff"];
        f.links = vec![("/loop/again", "/loop"), ("/loop/file", "/real")];
    })
    .await;
    make(&w.there, "loop/x", b"x");
    make(&w.there, "real", b"real");
    let jobs = w.download(&["/odd", "/loop"]).await;
    assert_eq!(jobs[0].state, DONE);
    // The link to the folder it is in was left out.
    assert_eq!(jobs[1].state, State::Done { left_out: 1 });
    let expected = ["loop", "loop/file", "loop/x", "odd", "odd/.._.._up", "odd/C__x", "odd/OK (2)", "odd/_NUL", "odd/ok", "odd/\u{fffd}"];
    assert_eq!(all(&w.here), expected);
    assert_eq!(get(&w.here, "loop/file"), b"real");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_files_says_so() {
    let server = TestServer::start(Setup::default()).await;
    let options = options(&server);
    options.known_hosts.add("127.0.0.1", server.port, &server.key);
    let (commands, _events) = connect(options, &tokio::runtime::Handle::current());
    let (mut files, desk) = files_pair();
    commands.send(Command::Files(desk)).unwrap();
    assert!(matches!(files.told.recv().await, Some(Told::Refused(why)) if why.contains("SFTP")));
    assert!(files.told.recv().await.is_none());
}

/// Copying must not hold up the shell, so it gets a connection of its own when nobody has to be asked.
#[tokio::test(flavor = "multi_thread")]
async fn files_log_in_again_unless_there_are_questions() {
    let code = "123456";
    for (method, answer, logins) in [
        (russh::MethodKind::Password, PASSWORD, vec![PASSWORD, PASSWORD]),
        (russh::MethodKind::KeyboardInteractive, code, vec![code]),
    ] {
        let there = tempfile::tempdir().unwrap();
        make(&there, "a", b"a");
        let files = file_server::Setup { root: there.path().into(), ..Default::default() };
        let setup = Setup { files: Some(files), methods: vec![method], ask: tests::Ask::Code, ..Default::default() };
        let server = TestServer::start(setup).await;
        let mut options = options(&server);
        options.password = None;
        options.known_hosts.add("127.0.0.1", server.port, &server.key);
        let (commands, mut events) = connect(options, &tokio::runtime::Handle::current());
        loop {
            match events.recv().await.unwrap() {
                Event::Ask(Question::Prompts { reply, .. }) => reply.send(vec![answer.to_owned().into()]).unwrap(),
                Event::Connected(_) => break,
                _ => {}
            }
        }
        let (mut files, desk) = files_pair();
        commands.send(Command::Files(desk)).unwrap();
        files.asks.send(Ask::List { path: path("/"), ticket: 1 }).unwrap();
        assert!(matches!(files.told.recv().await, Some(Told::Listed { result: Ok(l), .. }) if l.entries.len() == 1));
        assert_eq!(server.seen(), logins);
        // Both end with the tab.
        commands.send(Command::Close).unwrap();
        while files.told.recv().await.is_some() {}
    }
}

/// A slow line to a server: this many bytes per second in each direction, shared by all connections.
async fn slow_line(port: u16, rate: u64) -> u16 {
    use tokio::net::TcpSocket;
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(32 * 1024).unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(8).unwrap();
    let here = listener.local_addr().unwrap().port();
    let lines = [Arc::new(tokio::sync::Mutex::new(())), Arc::new(tokio::sync::Mutex::new(()))];
    tokio::spawn(async move {
        while let Ok((near, _)) = listener.accept().await {
            let socket = TcpSocket::new_v4().unwrap();
            socket.set_recv_buffer_size(32 * 1024).unwrap();
            let far = socket.connect(([127, 0, 0, 1], port).into()).await.unwrap();
            let (near_read, near_write) = near.into_split();
            let (far_read, far_write) = far.into_split();
            for (mut read, mut write, line) in [(near_read, far_write, &lines[0]), (far_read, near_write, &lines[1])] {
                let line = line.clone();
                tokio::spawn(async move {
                    let mut buffer = vec![0; 8 * 1024];
                    while let Ok(n @ 1..) = read.read(&mut buffer).await {
                        let turn = line.lock().await;
                        tokio::time::sleep(Duration::from_micros(n as u64 * 1_000_000 / rate)).await;
                        drop(turn);
                        if write.write_all(&buffer[..n]).await.is_err() {
                            return;
                        }
                    }
                });
            }
        }
    });
    here
}

/// How long typing takes to come back, in milliseconds: the middle and the longest of a few.
async fn typing(commands: &mpsc::UnboundedSender<Command>, events: &mut mpsc::Receiver<Event>) -> (u128, u128) {
    let mut times = Vec::new();
    for _ in 0..15 {
        let start = std::time::Instant::now();
        commands.send(Command::Input(b"k".to_vec())).unwrap();
        while !matches!(events.recv().await.unwrap(), Event::Output(d) if d.contains(&b'k')) {}
        times.push(start.elapsed().as_millis());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    times.sort();
    (times[times.len() / 2], times[times.len() - 1])
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "measures"]
async fn typing_while_copying() {
    let (there, here) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    make(&there, "down", &vec![1; 60_000_000]);
    make(&here, "up", &vec![1; 60_000_000]);
    let setup = file_server::Setup { root: there.path().into(), ..Default::default() };
    let server = TestServer::start(Setup { files: Some(setup), ..Default::default() }).await;
    let port = slow_line(server.port, 1_000_000).await;
    let open = async || {
        let mut options = options(&server);
        options.port = port;
        options.known_hosts.add("127.0.0.1", port, &server.key);
        let (commands, mut events) = connect(options, &tokio::runtime::Handle::current());
        while !matches!(events.recv().await.unwrap(), Event::Connected(_)) {}
        (commands, events)
    };
    let (commands, mut events) = open().await;
    println!("idle {:?}", typing(&commands, &mut events).await);
    for up in [true, false] {
        let (files, desk) = files_pair();
        commands.send(Command::Files(desk)).unwrap();
        files.asks.send(if up {
            Ask::Upload { from: vec![here.path().join("up")], to: path("/") }
        } else {
            Ask::Download { from: vec![path("/down")], to: here.path().into() }
        }).unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        println!("upload {up} {:?}", typing(&commands, &mut events).await);
        drop(files);
        tokio::time::sleep(Duration::from_secs(4)).await;
    }
}

/// OpenSSH's own file server, as it comes with Git for Windows, instead of the one made for these tests.
#[tokio::test(flavor = "multi_thread")]
async fn openssh_agrees() {
    let program = Path::new("C:/Program Files/Git/usr/lib/ssh/sftp-server.exe");
    if !program.exists() {
        return;
    }
    let mut child = tokio::process::Command::new(program)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pipe = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let sftp = Arc::new(SftpSession::new(pipe).await.unwrap());
    let (there, here) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = path(&format!("/{}", there.path().to_string_lossy().replace('\\', "/").replacen(':', "", 1)));
    let big: Vec<u8> = (0..2_000_000u32).map(|n| (n % 251) as u8).collect();
    make(&here, "d/big", &big);
    make(&here, "d/deep/small", b"new");
    make(&there, "d/deep/small", b"old and longer");
    let (_stop, stopped) = watch::channel(false);
    let copy = |id, replace| Copy {
        sftp: sftp.clone(),
        id,
        replace,
        progress: Progress { done: Arc::default(), total: Arc::default(), stop: stopped.clone() },
    };
    let to = root.join("d");
    let clash = copy(1, None).upload(here.path().join("d"), to.clone()).await;
    assert!(matches!(clash, Err(Halt::Exists(names)) if names == ["small"]));
    copy(2, Some(true)).upload(here.path().join("d"), to.clone()).await.unwrap();
    assert_eq!(all(&there), ["d", "d/big", "d/deep", "d/deep/small"]);
    assert_eq!(get(&there, "d/deep/small"), b"new");
    copy(3, None).download(to.clone(), here.path().join("back")).await.unwrap();
    assert!(get(&here, "back/big") == big);
    let listing = list(&sftp, to.clone()).await.unwrap();
    assert_eq!(listing.entries.len(), 2);
    assert!(listing.entries.iter().any(|e| e.name == "big" && e.size == 2_000_000 && e.kind == Kind::File));
    let renamed = root.join("e");
    assert!(matches!(answer(&sftp, Ask::Rename { from: to.clone(), to: renamed.clone() }).await, Told::Changed(Ok(()))));
    delete(&sftp, renamed).await.unwrap();
    assert_eq!(all(&there), [""; 0]);
}
