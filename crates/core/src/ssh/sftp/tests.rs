use std::fs;

use super::*;
use crate::ssh::{
    Command, Event, Question, connect, file_server,
    tests::{self, Setup, TestServer, options},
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
        Self::open_at(setup, Duration::ZERO).await
    }

    async fn open_at(setup: impl FnOnce(&mut file_server::Setup), delay: Duration) -> Self {
        let there = tempfile::tempdir().unwrap();
        let mut files = file_server::Setup { root: there.path().into(), posix_rename: true, ..Default::default() };
        setup(&mut files);
        let server = TestServer::start(Setup { files: Some(files), ..Default::default() }).await;
        let mut options = options(&server);
        options.files = true;
        if !delay.is_zero() {
            options.port = far_away(server.port, delay).await;
        }
        options.known_hosts.add("127.0.0.1", options.port, &server.key);
        let (commands, mut events) = connect(options, &tokio::runtime::Handle::current());
        while !matches!(events.recv().await.expect("connected"), Event::Connected(_)) {}
        let (files, desk) = super::files();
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

    async fn until(&mut self, good: impl Fn(&[Job]) -> bool) -> Vec<Job> {
        loop {
            if let Told::Jobs(jobs) = self.next().await
                && good(&jobs)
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
fn a_name_listed_again_and_again_does_not_take_forever() {
    let (mut taken, start) = (Names::default(), Instant::now());
    let last = (0..100_000).map(|_| taken.free("a.txt")).last().unwrap();
    assert_eq!(last, "a (100000).txt");
    assert!(start.elapsed() < Duration::from_secs(5));
}

/// A server that takes this long to reach. Returns the port to connect to.
async fn far_away(port: u16, delay: Duration) -> u16 {
    async fn carry(mut from: tokio::net::tcp::OwnedReadHalf, mut to: tokio::net::tcp::OwnedWriteHalf, delay: Duration) {
        let (send, mut queue) = mpsc::unbounded_channel();
        let read = async move {
            let mut data = vec![0; 64 * 1024];
            while let Ok(n @ 1..) = from.read(&mut data).await {
                let _ = send.send((Instant::now() + delay, data[..n].to_vec()));
            }
        };
        let write = async move {
            while let Some((due, data)) = queue.recv().await {
                tokio::time::sleep_until(due.into()).await;
                if to.write_all(&data).await.is_err() {
                    return;
                }
            }
        };
        tokio::join!(read, write);
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let near = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let server = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let _ = (client.set_nodelay(true), server.set_nodelay(true));
            let ((from_client, to_client), (from_server, to_server)) = (client.into_split(), server.into_split());
            tokio::spawn(carry(from_client, to_server, delay));
            tokio::spawn(carry(from_server, to_client, delay));
        }
    });
    near
}

#[tokio::test(flavor = "multi_thread")]
async fn many_small_files_do_not_wait_for_each_other() {
    let mut w = Window::open_at(|_| {}, Duration::from_millis(20)).await;
    let names: Vec<_> = (0..60).map(|i| format!("many/{i}.txt")).collect();
    names.iter().for_each(|n| make(&w.here, n, n.as_bytes()));
    let start = Instant::now();
    assert_eq!(w.upload(&["many"], "/").await[0].state, DONE);
    let up = start.elapsed();
    fs::remove_dir_all(w.here.path().join("many")).unwrap();
    w.ask(Ask::Clear);
    let start = Instant::now();
    assert_eq!(w.download(&["/many"]).await[0].state, DONE);
    let down = start.elapsed();
    println!("60 files: up {up:?}, down {down:?}");
    assert!(names.iter().all(|n| get(&w.here, n) == n.as_bytes() && get(&w.there, n) == n.as_bytes()));
    assert_eq!((all(&w.here).len(), all(&w.there).len()), (61, 61));
    // One after the other, the waiting alone takes 7 seconds or more.
    assert!(up + down < Duration::from_secs(7), "{up:?} {down:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn files_copied_at_the_same_time_leave_nothing_behind() {
    let mut w = Window::open(|f| f.slow = Duration::from_millis(20)).await;
    (0..12).for_each(|i| make(&w.here, &format!("many/{i}"), &vec![1; 2_000_000]));
    w.ask(Ask::Upload { from: vec![w.here.path().join("many")], to: path("/") });
    let id = w.until(|jobs| jobs[0].done > 0).await[0].id;
    w.ask(Ask::Stop(id));
    assert_eq!(w.settled().await[0].state, State::Stopped);
    assert!(!all(&w.there).iter().any(|n| n.ends_with(".part")), "{:?}", all(&w.there));
}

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
    assert_eq!(local_name("invoice\u{202e}fdp.exe".as_bytes()), "invoice_fdp.exe");
    assert_eq!(shown("gpj.\u{202e}exe".as_bytes()), "gpj.\u{fffd}exe");
    let mut taken = Names::default();
    assert_eq!(["A.txt", "a.txt", "a.TXT", ".x", ".X"].map(|n| taken.free(n)), ["A.txt", "a (2).txt", "a (3).TXT", ".x", ".X (2)"]);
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
    w.changed(Ask::MakeFile(path("/new/empty.txt"))).await.unwrap();
    assert_eq!(fs::read(w.there.path().join("new/empty.txt")).unwrap(), b"");
    let taken = w.changed(Ask::MakeFile(path("/dir/inner.txt"))).await;
    assert_eq!(taken.unwrap_err(), "inner.txt exists already.");
    assert_eq!(fs::read(w.there.path().join("dir/inner.txt")).unwrap().len(), 5);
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
    let mut options = options(&server);
    options.files = true;
    options.known_hosts.add("127.0.0.1", server.port, &server.key);
    let (commands, _events) = connect(options, &tokio::runtime::Handle::current());
    let (mut files, desk) = super::files();
    commands.send(Command::Files(desk)).unwrap();
    assert!(matches!(files.told.recv().await, Some(Told::Refused(why)) if why.contains("SFTP")));
    assert!(files.told.recv().await.is_none());
}

/// A connection for files can ask like any other, and closing it tidies up first.
#[tokio::test(flavor = "multi_thread")]
async fn files_ask_and_tidy_up() {
    let (there, here) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    make(&here, "up", &vec![7; 8_000_000]);
    let files = file_server::Setup { root: there.path().into(), slow: Duration::from_millis(20), ..Default::default() };
    let methods = vec![russh::MethodKind::KeyboardInteractive];
    let server = TestServer::start(Setup { files: Some(files), methods, ask: tests::Ask::Code, ..Default::default() }).await;
    let mut options = options(&server);
    (options.password, options.files) = (None, true);
    let (commands, mut events) = connect(options, &tokio::runtime::Handle::current());
    loop {
        match events.recv().await.unwrap() {
            Event::Ask(Question::HostKey { reply, .. }) => reply.send(true).unwrap(),
            Event::Ask(Question::Prompts { reply, .. }) => reply.send(vec!["123456".to_owned().into()]).unwrap(),
            Event::Connected(_) => break,
            _ => {}
        }
    }
    let (Files { asks, mut told }, desk) = super::files();
    commands.send(Command::Files(desk)).unwrap();
    asks.send(Ask::Upload { from: vec![here.path().join("up")], to: path("/") }).unwrap();
    while !matches!(told.recv().await.unwrap(), Told::Jobs(jobs) if jobs[0].done > 0) {}
    assert_eq!(all(&there), ["up.1.part"]);
    drop((asks, told, commands));
    // No shell was opened, so there is no output.
    let end = loop {
        match events.recv().await {
            Some(Event::Link(_)) => {}
            end => break end,
        }
    };
    assert!(matches!(end, Some(Event::Closed(_))), "{end:?}");
    assert_eq!(all(&there), [""; 0]);
}

/// OpenSSH's own file server, as it comes with Git for Windows, instead of the one made for these tests.
#[tokio::test(flavor = "multi_thread")]
async fn openssh_agrees() {
    let program = Path::new("C:/Program Files/Git/usr/lib/ssh/sftp-server.exe");
    if !program.exists() {
        return;
    }
    let start = || {
        let mut child = tokio::process::Command::new(program)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pipe = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
        (child, pipe)
    };
    let (mut first, pipe) = start();
    let files = SftpSession::new(pipe).await.unwrap();
    let (mut second, pipe) = start();
    let folders = RawSftpSession::new(pipe);
    folders.init().await.unwrap();
    let sftp = Arc::new(Server { files, folders, lsetstat: false, lsetstat_works: AtomicBool::new(false) });
    let (there, here) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = path(&format!("/{}", there.path().to_string_lossy().replace('\\', "/").replacen(':', "", 1)));
    let big: Vec<u8> = (0..2_000_000u32).map(|n| (n % 251) as u8).collect();
    make(&here, "d/big", &big);
    make(&here, "d/deep/small", b"new");
    make(&there, "d/deep/small", b"old and longer");
    let (_stop, stopped) = watch::channel(false);
    let copy = |id, replace, asked| Copy {
        sftp: sftp.clone(),
        id,
        replace,
        asked,
        progress: Progress::new(stopped.clone()),
    };
    let to = root.join("d");
    let clash = copy(1, None, Places::new()).upload(here.path().join("d"), to.clone()).await;
    let Err(Halt::Exists(names, asked)) = clash else { panic!("{clash:?}") };
    assert_eq!(names, ["small"]);
    copy(2, Some(true), asked).upload(here.path().join("d"), to.clone()).await.unwrap();
    assert_eq!(all(&there), ["d", "d/big", "d/deep", "d/deep/small"]);
    assert_eq!(get(&there, "d/deep/small"), b"new");
    copy(3, None, Places::new()).download(to.clone(), here.path().join("back")).await.unwrap();
    assert!(get(&here, "back/big") == big);
    let listing = list(&sftp, to.clone(), Arc::default()).await.unwrap();
    assert_eq!(listing.entries.len(), 2);
    assert!(listing.entries.iter().any(|e| e.name == "big" && e.size == 2_000_000 && e.kind == Kind::File));
    assert!(listing.entries.iter().all(|e| e.permissions.len() == 10 && !e.owner.is_empty()), "{listing:?}");
    let renamed = root.join("e");
    assert!(matches!(answer(&sftp, Ask::Rename { from: to.clone(), to: renamed.clone() }).await, Told::Changed(Ok(()))));
    copy(4, None, Places::new()).delete(vec![renamed]).await.unwrap();
    assert_eq!(all(&there), [""; 0]);
    let _ = (first.kill().await, second.kill().await);
}

/// Saying yes to one file is not a yes to others that came later.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_only_counts_for_what_was_asked() {
    let mut w = Window::open(|_| {}).await;
    for name in ["d/a", "d/b"] {
        make(&w.there, name, b"there");
        make(&w.here, name, b"here");
    }
    fs::remove_file(w.here.path().join("d/b")).unwrap();
    let jobs = w.download(&["/d"]).await;
    assert_eq!(jobs[0].state, State::Exists(vec!["a".into()]));
    make(&w.here, "d/b", b"precious");
    w.ask(Ask::Decide { id: jobs[0].id, replace: true });
    assert_eq!(w.settled().await[0].state, State::Exists(vec!["b".into()]));
    assert_eq!((get(&w.here, "d/a"), get(&w.here, "d/b")), (b"here".to_vec(), b"precious".to_vec()));
    w.ask(Ask::Decide { id: jobs[0].id, replace: true });
    assert_eq!(w.settled().await[0].state, DONE);
    assert_eq!((get(&w.here, "d/a"), get(&w.here, "d/b")), (b"there".to_vec(), b"there".to_vec()));

    // The same towards the server.
    fs::remove_file(w.there.path().join("d/b")).unwrap();
    let id = w.upload(&["d"], "/").await[1].id;
    make(&w.there, "d/b", b"precious");
    w.ask(Ask::Decide { id, replace: true });
    assert_eq!(w.settled().await[1].state, State::Exists(vec!["b".into()]));
    assert_eq!(get(&w.there, "d/b"), b"precious");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_never_ends_is_given_up() {
    let mut w = Window::open(|f| (f.odd, f.endless) = (vec![b"a" as &[u8], b"b"], true)).await;
    assert_eq!(w.list("/odd").await.unwrap_err(), "/odd: There are too many files.");
    assert_eq!(w.download(&["/odd"]).await[0].state, State::Failed("There are too many files.".into()));
    w.ask(Ask::Delete(vec![path("/odd")]));
    let why = State::Failed("odd: There are too many files.".into());
    w.until(|jobs| jobs.iter().any(|j| j.task == Task::Delete && j.state == why)).await;
    // Everything else still works.
    make(&w.there, "x", b"x");
    assert_eq!(w.list("/").await.unwrap().entries.len(), 1);
}

#[test]
fn owners_and_permissions_are_described() {
    let line = "-rwsr-xr-t    1 root     adm      54256 Jan  1 00:00 a name";
    assert_eq!(owner(line), Some(("root".into(), "adm".into())));
    assert_eq!(owner("-rw-r--r--    1 first last staff 12 Jan 1 00:00 x"), None);
    assert_eq!(owner(""), None);
    let mut m = Metadata { uid: Some(0), gid: Some(4), ..Metadata::empty() };
    assert_eq!((owner_text(&m), permission_text(&m)), ("0:4".into(), String::new()));
    let modes = [(0o104755, "-rwsr-xr-x"), (0o041777, "drwxrwxrwt"), (0o120777, "lrwxrwxrwx"), (0o102640, "-rw-r-S---"), (0o644, "-rw-r--r--")];
    for (mode, text) in modes {
        m.permissions = Some(mode);
        assert_eq!(permission_text(&m), text);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn broken_links_are_marked() {
    let mut w = Window::open(|f| f.links = vec![("/good", "/x"), ("/bad", "/nowhere")]).await;
    make(&w.there, "x", b"x");
    let entries = w.list("/").await.unwrap().entries;
    let find = |name: &str| entries.iter().find(|e| e.name == name).unwrap();
    assert!(find("good").link && !find("good").broken && find("good").kind == Kind::File);
    assert!(find("bad").link && find("bad").broken);
    assert!(!find("x").link && !find("x").broken);
    assert_eq!(find("x").owner, "web:staff");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edited_file_goes_back_only_over_the_version_it_came_from() {
    let mut w = Window::open(|_| {}).await;
    make(&w.there, "x", b"one");
    let local = w.here.path().join("x");
    w.ask(Ask::Fetch { path: path("/x"), to: local.clone(), ticket: 1 });
    let first = loop {
        if let Told::Fetched { ticket: 1, result } = w.next().await {
            break result.unwrap();
        }
    };
    assert_eq!(get(&w.here, "x"), b"one");
    async fn save(w: &mut Window, from: &Path, expected: Option<Stamp>) -> Saved {
        w.ask(Ask::Save { from: from.into(), to: path("/x"), expected, ticket: 2 });
        loop {
            if let Told::Saved { ticket: 2, result } = w.next().await {
                return result.unwrap();
            }
        }
    }
    make(&w.here, "x", b"two!");
    let Saved::Done(second) = save(&mut w, &local, Some(first)).await else { panic!() };
    assert_eq!((get(&w.there, "x"), second.size), (b"two!".to_vec(), 4));
    // Someone else changes it.
    make(&w.there, "x", b"theirs");
    let Saved::Changed(Some(now)) = save(&mut w, &local, Some(second)).await else { panic!() };
    assert_eq!(get(&w.there, "x"), b"theirs");
    assert!(matches!(save(&mut w, &local, Some(now)).await, Saved::Done(_)));
    assert_eq!(get(&w.there, "x"), b"two!");
    fs::remove_file(w.there.path().join("x")).unwrap();
    assert_eq!(save(&mut w, &local, Some(now)).await, Saved::Changed(None));
    assert!(matches!(save(&mut w, &local, None).await, Saved::Done(_)));
    assert_eq!((all(&w.there), all(&w.here)), (vec!["x".to_string()], vec!["x".to_string()]));
}

/// What Explorer reads when files are dragged to it.
#[tokio::test(flavor = "multi_thread")]
async fn files_can_be_read_from_outside() {
    let mut w = Window::open(|f| f.odd = vec![b"..", b"a:b", b"x/../../y"]).await;
    let big: Vec<u8> = (0..700_000u32).map(|n| (n % 251) as u8).collect();
    make(&w.there, "d/deep/big", &big);
    let source = loop {
        if let Told::Ready(source) = w.next().await {
            break source;
        }
    };
    let reads = tokio::task::spawn_blocking(move || {
        let (items, left_out) = source.everything(&[path("/d"), path("/odd")]).unwrap();
        let names: Vec<_> = items.iter().map(|i| i.to.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!((names, left_out), (["d", "d/deep", "d/deep/big", "odd", "odd/a_b"].map(String::from).to_vec(), 0));
        assert_eq!((items[2].size, items[0].from.is_none()), (700_000, true));
        let read = |path: &str, at| {
            let (mut reader, mut all) = (source.read(path.into(), at), Vec::<u8>::new());
            loop {
                let mut part = vec![0; 100_000];
                let n = reader.read(&mut part)?;
                all.extend(&part[..n]);
                if n < part.len() {
                    return Ok::<_, String>(all);
                }
            }
        };
        assert!(read("/d/deep/big", 0).unwrap() == big && read("/d/deep/big", 5).unwrap() == big[5..]);
        assert_eq!(read("/missing", 0), Err("It does not exist.".into()));
        source
    });
    let source = reads.await.unwrap();
    // Never the end of a file when it is the end of the connection.
    drop(w);
    let end = tokio::task::spawn_blocking(move || source.read("/d/deep/big".into(), 0).read(&mut [0; 10]));
    assert!(end.await.unwrap().is_err());
}

/// Entries are kept with their whole path, so a long one must not get around the limit.
#[test]
fn long_paths_count_in_full() {
    let entry = || russh_sftp::protocol::File { filename: path("a"), longname: String::new(), attrs: Metadata::empty() };
    let name = Name { id: 0, files: vec![entry()] };
    let folder = |n: usize| path(&"x".repeat(n));
    let mut room = Room { entries: Arc::new(100.into()), bytes: Arc::new(100_000.into()), ..Room::new() };
    assert!(room.take(&folder(20_000), &name).is_ok());
    assert!(room.bytes.load(Ordering::Relaxed) <= 20_000);
    assert!(room.take(&folder(20_000), &name).is_err());
    let mut room = Room::new();
    assert!(room.take(&folder(LONGEST_PATH - 2), &name).is_ok());
    assert_eq!(say(&room.take(&folder(LONGEST_PATH), &name).unwrap_err()), TOO_LONG);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shell_tells_when_files_were_made() {
    let mut w = Window::open(|_| {}).await;
    make(&w.there, "it's/a b.txt", b"1");
    let mut listing = w.list("/it's").await.unwrap();
    assert_eq!(listing.entries[0].created, None);
    w.ask(Ask::Created(path("/it's")));
    let Told::Created { path: of, times } = w.next().await else { panic!("no times") };
    assert_eq!(of, path("/it's"));
    listing.add_times(times);
    assert_eq!(listing.entries[0].created, listing.entries[0].modified);
    // A server without a shell is only asked once, and everything else works.
    let mut w = Window::open(|f| f.no_shell = true).await;
    make(&w.there, "x", b"1");
    w.ask(Ask::Created(path("/")));
    w.ask(Ask::Created(path("/")));
    assert_eq!(w.list("/").await.unwrap().entries.len(), 1);
}

#[test]
fn times_are_only_taken_when_they_fit() {
    let entry = |name: &str, modified| Entry {
        path: path("/").join(name),
        name: name.into(),
        kind: Kind::File,
        link: false,
        broken: false,
        size: 0,
        modified: Some(modified),
        created: None,
        mode: None,
        permissions: String::new(),
        owner: String::new(),
    };
    let list = || Listing { path: path("/"), entries: vec![entry("a", 10), entry("b c", 20), entry("d", 30)], read: Instant::now() };
    let made = |l: &Listing| l.entries.iter().map(|e| e.created).collect::<Vec<_>>();
    let mut good = list();
    good.add_times(read_times(b"Last login: today\n5 1 .\n7 10 ./a\n8 21 ./b c\n0 30 ./d\n- 1 ./e\n"));
    assert_eq!(made(&good), [Some(7), Some(8), None]);
    // Another folder with the same names.
    let mut other = list();
    other.add_times(read_times(b"7 1 ./a\n8 2 ./b c\n9 30 ./d\n"));
    assert_eq!(made(&other), [None; 3]);
    other.keep_times(&good);
    assert_eq!(made(&other), [Some(7), Some(8), None]);
}

#[test]
fn the_time_left_follows_the_last_seconds() {
    let (start, mut meter) = (Instant::now(), Meter::default());
    let mut at = |ms, done| meter.pace(start + Duration::from_millis(ms), done, 10_000);
    assert_eq!(at(0, 1_000), Pace::default());
    // Too early to tell.
    assert_eq!(at(500, 2_000), Pace::default());
    assert_eq!(at(2_000, 3_000), Pace { speed: 1_000, left: Some(7) });
    // Slower since.
    assert_eq!(at(6_000, 3_400), Pace { speed: 100, left: Some(66) });
    assert_eq!(at(12_000, 3_400), Pace::default());
    assert_eq!(at(14_000, 3_500), Pace { speed: 50, left: Some(130) });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_copy_waits_and_nothing_waits_for_it() {
    let mut w = Window::open(|f| f.slow = Duration::from_millis(20)).await;
    make(&w.here, "big", &vec![1; 6_000_000]);
    make(&w.here, "small", b"1");
    make(&w.there, "old/deep/file", b"1");
    w.ask(Ask::Upload { from: vec![w.here.path().join("big")], to: path("/") });
    let id = w.until(|jobs| jobs[0].done > 0).await[0].id;
    w.ask(Ask::Pause { id, pause: true });
    w.until(|jobs| jobs[0].paused).await;
    w.ask(Ask::Upload { from: vec![w.here.path().join("small")], to: path("/") });
    let jobs = w.until(|jobs| jobs.len() == 2 && jobs[1].state == DONE).await;
    assert_eq!((jobs[0].state.clone(), jobs[0].done < 6_000_000), (State::Running, true));
    w.changed(Ask::Delete(vec![path("/old"), path("/small")])).await.unwrap();
    assert!(!w.there.path().join("old").exists() && !w.there.path().join("small").exists());
    w.ask(Ask::Pause { id, pause: false });
    w.until(|jobs| jobs[0].state == DONE).await;
    assert_eq!(get(&w.there, "big").len(), 6_000_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_keeps_to_its_limit() {
    let mut w = Window::open(|_| {}).await;
    make(&w.here, "first", &vec![1; 8_000_000]);
    make(&w.here, "file", &vec![1; 300_000]);
    // The limit is there before the second one starts.
    w.ask(Ask::Upload { from: ["first", "file"].map(|n| w.here.path().join(n)).into(), to: path("/") });
    let id = w.until(|jobs| jobs.len() == 2).await[1].id;
    w.ask(Ask::Limit { id, limit: 200_000 });
    w.until(|jobs| jobs[1].limit == 200_000 && jobs[1].state == State::Running).await;
    let start = Instant::now();
    w.until(|jobs| jobs[1].state == DONE).await;
    assert!(start.elapsed() > Duration::from_millis(1000), "{:?}", start.elapsed());
    assert_eq!(get(&w.there, "file").len(), 300_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_shows_how_far_it_is_and_stops() {
    let mut w = Window::open(|f| f.slow_delete = Duration::from_millis(20)).await;
    for i in 0..300 {
        make(&w.there, &format!("d/{i}"), b"");
    }
    w.ask(Ask::Delete(vec![path("/d")]));
    let jobs = w.until(|jobs| jobs.first().is_some_and(|j| j.done > 0)).await;
    assert_eq!((jobs[0].task, jobs[0].total, jobs[0].name.as_str()), (Task::Delete, 301, "d"));
    w.ask(Ask::Stop(jobs[0].id));
    let jobs = w.settled().await;
    assert_eq!(jobs[0].state, State::Stopped);
    let left = all(&w.there).len() as u64;
    assert!(left > 1);
    assert_eq!(left + jobs[0].done, 301);
}

#[test]
fn a_change_of_permissions_fits_what_it_is_for() {
    let change = |scope, run_files| Change { mask: 0o7777, bits: 0o2755, scope, run_files };
    // Chosen or inside, folder or file.
    let all = |c: Change| [c.mode(0o600, true, false), c.mode(0o600, false, false), c.mode(0o600, true, true), c.mode(0o600, false, true)];
    assert_eq!(all(change(Scope::Chosen, false)), [0o2755, 0o2755, 0o600, 0o600]);
    assert_eq!(all(change(Scope::All, false)), [0o2755, 0o2755, 0o755, 0o644]);
    assert_eq!(all(change(Scope::All, true)), [0o2755, 0o2755, 0o755, 0o755]);
    assert_eq!(all(change(Scope::Files, false)), [0o600, 0o2755, 0o600, 0o755]);
    assert_eq!(all(change(Scope::Folders, false)), [0o2755, 0o600, 0o755, 0o600]);
    // A program inside stays one, and what is not in the mask stays as it is.
    assert_eq!(change(Scope::All, false).mode(0o4711, false, true), 0o4755);
    assert_eq!(Change { mask: 0o020, bits: 0, scope: Scope::Chosen, run_files: false }.mode(0o1777, true, false), 0o1757);
}

#[tokio::test(flavor = "multi_thread")]
async fn permissions_are_changed_inside_folders_but_not_through_links() {
    let mut modes = Arc::default();
    let mut w = Window::open(|f| {
        f.links = vec![("/d/link", "/other")];
        f.not_mine = "/d/sub/theirs";
        // Nobody can look into this one yet.
        f.modes.lock().unwrap().insert("/d/sub".into(), 0);
        modes = f.modes.clone();
    })
    .await;
    for name in ["d/a", "d/sub/b", "d/sub/theirs", "other"] {
        make(&w.there, name, b"");
    }
    let mode = |path: &str| modes.lock().unwrap().get(path).copied();
    let change = Change { mask: 0o777, bits: 0o750, scope: Scope::All, run_files: true };
    w.ask(Ask::Permissions { paths: vec![path("/d")], change });
    let jobs = w.settled().await;
    assert_eq!((jobs[0].task, &jobs[0].state), (Task::Permissions, &State::Failed("theirs: Permission denied.".into())));
    assert_eq!(["/d", "/d/a", "/d/sub", "/d/sub/b"].map(mode), [Some(0o750); 4]);
    assert_eq!(["/other", "/d/link", "/d/sub/theirs"].map(mode), [None; 3]);
    assert_eq!(w.list("/d").await.unwrap().entries.iter().find(|e| e.name == "sub").unwrap().permissions, "drwxr-x---");

    // Taking away the way in must not stop it halfway.
    w.ask(Ask::Clear);
    std::fs::remove_file(w.there.path().join("d/sub/theirs")).unwrap();
    w.changed(Ask::Permissions { paths: vec![path("/d")], change: Change { bits: 0, ..change } }).await.unwrap();
    assert_eq!(["/d", "/d/a", "/d/sub", "/d/sub/b"].map(mode), [Some(0); 4]);
}

#[tokio::test(flavor = "multi_thread")]
async fn properties_count_what_is_inside() {
    let w = Window::open(|f| {
        f.links = vec![("/d/link", "/d")];
        f.modes.lock().unwrap().insert("/d/closed".into(), 0);
    })
    .await;
    for (name, data) in [("d/a", "123"), ("d/sub/deep/b", "4567"), ("d/closed/c", "8")] {
        make(&w.there, name, data.as_bytes());
    }
    let facts = async |path: Option<RemotePath>, folders| {
        let (tell, mut told) = mpsc::unbounded_channel();
        w.ask(Ask::Properties { path, folders, tell });
        let mut facts = Vec::new();
        while let Some(fact) = told.recv().await {
            facts.push(fact);
        }
        facts
    };
    let found = facts(Some(path("/d")), vec![path("/d")]).await;
    assert!(matches!(&found[0], Fact::About(a) if a.modified.is_some() && a.target.is_none()), "{found:?}");
    // The link is counted, not followed. Its own size is 1 here.
    assert_eq!(found.last(), Some(&Fact::Inside(Inside { files: 3, folders: 3, bytes: 8, unread: 1, done: true })));
    let found = facts(Some(path("/d/link")), Vec::new()).await;
    assert!(matches!(&found[..], [Fact::About(a)] if a.target == Some(path("/d"))), "{found:?}");
    assert_eq!(facts(Some(path("/none")), Vec::new()).await, [Fact::Failed("It does not exist.".into())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_became_a_link_is_not_followed() {
    // Without the request for it, with it, and with one that never works.
    for (lsetstat, plain) in [None, Some(true), Some(false)].into_iter().flat_map(|l| [(l, false), (l, true)]) {
        let mut modes = Arc::default();
        let mut w = Window::open(|f| {
            f.plain_realpath = plain;
            (f.lsetstat, f.swap) = (lsetstat, Some(("/d/a", "/other")));
            modes = f.modes.clone();
        })
        .await;
        for name in ["d/a", "d/b", "other"] {
            make(&w.there, name, b"");
        }
        let change = Change { mask: 0o777, bits: 0o750, scope: Scope::All, run_files: true };
        w.ask(Ask::Permissions { paths: vec![path("/d")], change });
        let state = w.settled().await[0].state.clone();
        assert!(matches!(&state, State::Failed(why) if why.contains("replaced")), "{state:?}");
        let mode = |path: &str| modes.lock().unwrap().get(path).copied();
        assert_eq!(["/d", "/d/b", "/other"].map(mode), [Some(0o750), Some(0o750), None], "{lsetstat:?} {plain}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_became_a_link_is_not_entered() {
    for (lsetstat, plain) in [None, Some(true), Some(false)].into_iter().flat_map(|l| [(l, false), (l, true)]) {
        let mut modes = Arc::default();
        let mut w = Window::open(|f| {
            f.plain_realpath = plain;
            // The folder is chosen by way of a link, which is fine.
            f.links = vec![("/way", "/top")];
            (f.lsetstat, f.swap) = (lsetstat, Some(("/top/d/sub", "/other")));
            modes = f.modes.clone();
        })
        .await;
        for name in ["top/d/sub/x", "top/d/b", "other/x"] {
            make(&w.there, name, b"");
        }
        let change = Change { mask: 0o777, bits: 0o750, scope: Scope::All, run_files: true };
        w.ask(Ask::Permissions { paths: vec![path("/way/d")], change });
        let state = w.settled().await[0].state.clone();
        let mode = |path: &str| modes.lock().unwrap().get(path).copied();
        assert_eq!(["/top/d", "/top/d/b", "/other", "/other/x"].map(mode), [Some(0o750), Some(0o750), None, None], "{lsetstat:?} {plain}");
        assert!(matches!(&state, State::Failed(why) if why.contains("replaced")), "{state:?}");
    }
}

#[test]
fn folders_read_at_the_same_time_share_the_limit() {
    let file = russh_sftp::protocol::File { filename: "a".into(), longname: String::new(), attrs: Metadata::empty() };
    let name = Name { id: 0, files: vec![file; MOST_STEPS / 2] };
    let mut rooms = [Room::new(), Room::new()];
    rooms[1] = rooms[0].clone();
    let full = |room: &mut Room| room.take(&path("/"), &name).is_err();
    assert_eq!([full(&mut rooms[0]), full(&mut rooms[1]), full(&mut rooms[0])], [false, false, true]);
}
