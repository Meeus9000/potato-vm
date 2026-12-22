//! A folder and a clipboard that Windows and macOS share.
//!
//! Both are off until the user turns them on. A small server in the process
//! that `potato start` leaves behind offers them to macOS. The switches work at
//! once: when both are off, there is no server, and the private network lets
//! nothing through to it. Nothing in macOS can turn them on.

mod clipboard;
mod files;
pub(crate) mod guest;
mod http;

use std::{
    fs,
    io::{self, BufRead, Read},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{Config, Vm};
use http::{Connection, Request, Response};

const POLL: Duration = Duration::from_millis(20);
/// How often the settings file is read.
const READ_SETTINGS: Duration = Duration::from_millis(300);
const MOST_CONNECTIONS: usize = 32;

/// The local port of the server.
pub fn port(control_port: u16) -> u16 {
    control_port + 3
}

/// What to type in macOS when it does not have the helper yet.
pub fn setup_command(config: &Config) -> String {
    format!("curl 10.0.2.2:{}/setup | sh", port(config.control_port))
}

/// What the user allows right now.
#[derive(Default)]
pub struct Switches {
    folder: AtomicBool,
    clipboard: AtomicBool,
}

impl Switches {
    pub fn any(&self) -> bool {
        self.folder() || self.clipboard()
    }

    fn folder(&self) -> bool {
        self.folder.load(Ordering::Relaxed)
    }

    fn clipboard(&self) -> bool {
        self.clipboard.load(Ordering::Relaxed)
    }

    fn set(&self, config: &Config) {
        self.folder.store(config.shared_folder, Ordering::Relaxed);
        self.clipboard
            .store(config.shared_clipboard, Ordering::Relaxed);
    }
}

struct Server {
    switches: Arc<Switches>,
    root: PathBuf,
    port: u16,
    clipboard: Mutex<Clipboard>,
    connections: AtomicUsize,
}

#[derive(Default)]
struct Clipboard {
    /// When the user last had the macOS window in front.
    active: Option<Instant>,
    /// The last text that went over, in either direction.
    shared: String,
}

/// Follows the settings until the process ends. `in_front` says whether the
/// user works in the macOS window.
pub fn run(vm: &Vm, switches: Arc<Switches>, in_front: impl Fn() -> bool) {
    let server = Arc::new(Server {
        switches,
        root: vm.shared_folder(),
        port: port(vm.config.control_port),
        clipboard: Mutex::default(),
        connections: AtomicUsize::new(0),
    });
    let mut listener = None;
    let mut read: Option<Instant> = None;
    loop {
        if read.is_none_or(|time| time.elapsed() >= READ_SETTINGS) {
            read = Some(Instant::now());
            // While the menu writes the file, it can be empty for a moment.
            if let Ok(config) = Config::load(&vm.home) {
                server.switches.set(&config);
            }
            if server.switches.clipboard() && in_front() {
                server.clipboard().active = Some(Instant::now());
            }
            if !server.switches.any() {
                listener = None;
            } else if listener.is_none() {
                listener = listen(server.port).ok();
                if server.switches.folder() {
                    files::clean_up(&server.root);
                }
            }
        }
        match listener.as_ref().map(TcpListener::accept) {
            Some(Ok((stream, _))) => serve(&server, stream),
            _ => thread::sleep(POLL),
        }
    }
}

fn listen(port: u16) -> io::Result<TcpListener> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn serve(server: &Arc<Server>, stream: TcpStream) {
    if server.connections.fetch_add(1, Ordering::Relaxed) >= MOST_CONNECTIONS {
        server.connections.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    let server = server.clone();
    thread::spawn(move || {
        // An error only means that this connection is over.
        let _ = server.talk(stream);
        server.connections.fetch_sub(1, Ordering::Relaxed);
    });
}

impl Server {
    fn talk(&self, stream: TcpStream) -> io::Result<()> {
        let folder = AtomicBool::new(false);
        let mut connection = Connection::new(stream, || {
            // A file on its way stops when the folder is turned off.
            if folder.load(Ordering::Relaxed) {
                self.switches.folder()
            } else {
                self.switches.any()
            }
        })?;
        loop {
            // macOS keeps connections for later, and stands still for a minute
            // when it uses one that was closed here.
            while let Err(error) = connection.fill_buf() {
                if !http::is_timeout(&error) {
                    return Err(error);
                }
            }
            let Some(request) = Request::read(&mut connection)? else {
                return Ok(());
            };
            folder.store(request.path.starts_with(files::PREFIX), Ordering::Relaxed);
            if request.wants_continue() {
                io::Write::write_all(connection.get_mut(), b"HTTP/1.1 100 Continue\r\n\r\n")?;
            }
            let mut body = request.body(&mut connection)?;
            let response = self.answer(&request, &mut body);
            body.finish()?;
            response.send(connection.get_mut(), request.method == "HEAD")?;
            folder.store(false, Ordering::Relaxed);
        }
    }

    fn answer(&self, request: &Request, body: &mut impl Read) -> Response {
        // Only macOS uses this address. A website in a Windows browser that
        // tries to get here sends another one.
        if request.header("host") != Some(&format!("10.0.2.2:{}", self.port)) {
            return Response::new(403);
        }
        match (&*request.method, &*request.path) {
            ("GET", "/state") => Response::with(
                200,
                format!(
                    "folder={} clipboard={}\n",
                    u8::from(self.switches.folder()),
                    u8::from(self.switches.clipboard())
                ),
            ),
            ("GET", "/setup") => Response::with(200, guest::setup(self.port)),
            ("GET", "/clipboard") if self.switches.clipboard() => self.send(request),
            ("PUT", "/clipboard") if self.switches.clipboard() => self.receive(body),
            (_, path) if path.starts_with(files::PREFIX) && self.switches.folder() => {
                if fs::create_dir_all(&self.root).is_err() {
                    return Response::new(404);
                }
                files::answer(&self.root, request, body)
            }
            _ => Response::new(404),
        }
    }

    fn clipboard(&self) -> std::sync::MutexGuard<'_, Clipboard> {
        self.clipboard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the user worked in the macOS window a moment ago. Without this,
    /// macOS could read everything that is copied in Windows, and replace it
    /// before it is pasted there.
    fn is_active(&self) -> bool {
        const MOMENT: Duration = Duration::from_secs(2);
        self.clipboard()
            .active
            .is_some_and(|time| time.elapsed() < MOMENT)
    }

    /// Waits for a new text. Answers without one now and then, so macOS notices
    /// when the server is gone.
    fn send(&self, request: &Request) -> Response {
        const LONGEST_WAIT: Duration = Duration::from_secs(15);
        let known = request.header("if-none-match").unwrap_or_default();
        let start = Instant::now();
        while start.elapsed() < LONGEST_WAIT && self.switches.clipboard() {
            let version = clipboard::version().to_string();
            if version != known && self.is_active() {
                let text = clipboard::read();
                let mut state = self.clipboard();
                return match text.filter(|text| *text != state.shared) {
                    Some(text) => {
                        state.shared.clone_from(&text);
                        Response::with(200, text)
                    }
                    None => Response::new(204),
                }
                .header("ETag", version);
            }
            thread::sleep(Duration::from_millis(100));
        }
        Response::new(304)
    }

    fn receive(&self, body: &mut impl Read) -> Response {
        let mut text = Vec::new();
        let most = clipboard::LONGEST as u64 + 1;
        if body.take(most).read_to_end(&mut text).is_err() || text.len() > clipboard::LONGEST {
            return Response::new(413);
        }
        let Ok(text) = String::from_utf8(text) else {
            return Response::new(403);
        };
        if !self.is_active() {
            // The two sides differ now, so the next text counts as new.
            self.clipboard().shared.clear();
            return Response::new(409);
        }
        let mut state = self.clipboard();
        // macOS reports what it got from Windows a moment ago, too.
        if text.is_empty() || text == state.shared {
            return Response::new(204);
        }
        if !clipboard::write(&text) {
            return Response::new(409);
        }
        state.shared = text;
        Response::new(204)
    }
}

/// The folder in the settings, seen from the data folder.
pub fn folder(home: &Path, config: &Config) -> PathBuf {
    home.join(&config.shared_folder_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn server(root: &Path, folder: bool, clipboard: bool) -> Server {
        let switches = Switches::default();
        switches.set(&Config {
            shared_folder: folder,
            shared_clipboard: clipboard,
            ..Config::default()
        });
        Server {
            switches: Arc::new(switches),
            root: root.into(),
            port: 4458,
            clipboard: Mutex::default(),
            connections: AtomicUsize::new(0),
        }
    }

    fn ask(server: &Server, line: &str, host: &str) -> (u16, String) {
        let text = format!("{line} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let request = Request::read(&mut text.as_bytes()).unwrap().unwrap();
        let response = server.answer(&request, &mut io::empty());
        let status = response.status;
        let mut sent = Vec::new();
        response.send(&mut sent, false).unwrap();
        (status, String::from_utf8(sent).unwrap())
    }

    const HOST: &str = "10.0.2.2:4458";

    #[test]
    fn only_what_is_on_answers() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), "a").unwrap();
        for (folder, clipboard) in [(false, false), (true, false), (false, true)] {
            let server = server(dir.path(), folder, clipboard);
            let expected = if folder { 200 } else { 404 };
            assert_eq!(ask(&server, "GET /folder/a", HOST).0, expected);
            // Nobody works in macOS, so this never touches the real clipboard.
            let expected = if clipboard { 409 } else { 404 };
            assert_eq!(ask(&server, "PUT /clipboard", HOST).0, expected);
        }
    }

    #[test]
    fn websites_get_no_answer() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), "a").unwrap();
        let server = server(dir.path(), true, true);
        for host in ["127.0.0.1:4458", "localhost:4458", "evil.example", ""] {
            assert_eq!(ask(&server, "GET /folder/a", host).0, 403, "{host}");
            assert_eq!(ask(&server, "GET /state", host).0, 403, "{host}");
        }
    }

    #[test]
    fn turning_it_off_ends_connections() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), "hello").unwrap();
        let server = Arc::new(server(dir.path(), true, false));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        serve(&server, listener.accept().unwrap().0);
        let get = format!("GET /folder/a HTTP/1.1\r\nHost: {HOST}\r\n\r\n");
        for _ in 0..2 {
            stream.write_all(get.as_bytes()).unwrap();
            let mut answer = Vec::new();
            while !answer.ends_with(b"hello") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                answer.push(byte[0]);
            }
        }
        server.switches.set(&Config::default());
        // The connection closes without another answer.
        let _ = stream.write_all(get.as_bytes());
        let mut rest = Vec::new();
        let _ = stream.read_to_end(&mut rest);
        assert!(rest.is_empty());
    }
}
