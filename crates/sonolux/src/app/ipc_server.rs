//! The daemon side of the IPC socket.
//!
//! An accept thread hands each connection to its own reader thread, which
//! parses requests and forwards them to the main loop through a
//! [`Dispatcher`] (which waits for the answer). A per-connection writer thread
//! sends responses and, after `subscribe`, pushed events. Nothing here touches
//! GL or the windowing system.

use std::fs::File;
use std::io::{BufReader, ErrorKind as IoErrorKind, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sonolux_core::ipc::{
    is_trusted_uid, peer_uid, ClientMessage, ErrorKind, IpcError, LineReader, Request, Response,
    ServerMessage, UnixListener, UnixStream, PROTOCOL_VERSION,
};
#[cfg(unix)]
use sonolux_core::paths::current_uid;

use super::events::{encode, EventBus, Line};
use super::restart::{IpcFds, IpcHandles};

/// Handles one request on behalf of a connection; called on connection
/// threads, so it must forward to the main loop and wait for the reply.
pub type Dispatcher = Arc<dyn Fn(Request) -> Response + Send + Sync>;

/// Queue length per connection (responses + events).
const QUEUE: usize = 256;
/// How long a stuck client may block its writer thread.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// Most simultaneous client connections; more are refused with one error line.
/// (Each costs two threads; the CLI and the GUI need three at most.)
pub const MAX_CONNECTIONS: usize = 32;

/// What is at the socket path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketState {
    /// Nothing there.
    Free,
    /// A socket file nobody listens on (a crashed daemon).
    Stale,
    /// A live daemon of ours.
    Live,
    /// Something served by another user (with that uid): never ours to use.
    Foreign(u32),
}

/// Look at `path` without changing anything.
pub fn probe(path: &Path) -> SocketState {
    match UnixStream::connect(path) {
        Ok(stream) => match peer_uid(&stream) {
            Ok(uid) if !is_trusted_uid(uid) => SocketState::Foreign(uid),
            _ => SocketState::Live,
        },
        Err(e) if e.kind() == IoErrorKind::NotFound => SocketState::Free,
        Err(_) if std::fs::symlink_metadata(path).is_ok() => SocketState::Stale,
        Err(_) => SocketState::Free,
    }
}

/// The socket directory is not safe to use.
#[cfg(unix)]
#[derive(Debug, thiserror::Error)]
#[error("refusing to use the socket directory {}: {reason}.\n{hint}", .dir.display())]
pub struct UnsafeSocketDir {
    /// The directory.
    pub dir: PathBuf,
    /// What is wrong with it.
    pub reason: String,
    /// What to do about it.
    pub hint: &'static str,
}

#[cfg(unix)]
const DIR_HINT: &str =
    "Remove it if it is not yours, or point XDG_RUNTIME_DIR (or --socket / SONOLUX_SOCKET) \
                        somewhere private, such as /run/user/$UID.";

/// Make sure the socket's directory exists. `%LOCALAPPDATA%`, where it is
/// by default, is private to the user; Windows keeps it so.
#[cfg(windows)]
pub fn prepare_socket_dir(path: &Path) -> Result<()> {
    let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return Ok(());
    };
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))
}

/// Make sure the socket's directory is safe, like ssh-agent and tmux do:
///
/// * Sonolux's own runtime directory (`$XDG_RUNTIME_DIR/sonolux`, or the
///   `/tmp/sonolux-$UID` fallback) is created with mode 0700; an existing one
///   must be a real directory (not a symlink) owned by us, and is tightened
///   to 0700 if needed. One owned by someone else (squatted) is refused.
/// * For a custom `--socket` path, the directory must be owned by us or root,
///   and if others may write to it, it must be sticky (like `/tmp`).
#[cfg(unix)]
pub fn prepare_socket_dir(path: &Path) -> Result<()> {
    let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return Ok(());
    };
    let own = dir == sonolux_core::paths::runtime_dir();
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == IoErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .with_context(|| format!("cannot create socket directory {}", dir.display()))?;
            std::fs::symlink_metadata(dir).with_context(|| format!("cannot inspect {}", dir.display()))?
        }
        Err(e) => return Err(e).with_context(|| format!("cannot inspect {}", dir.display())),
    };
    check_socket_dir(dir, &meta, own, current_uid())?;
    if own && meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("cannot restrict permissions of {}", dir.display()))?;
    }
    Ok(())
}

/// The ownership and mode rules of [`prepare_socket_dir`] (pure, for tests).
#[cfg(unix)]
fn check_socket_dir(
    dir: &Path,
    meta: &std::fs::Metadata,
    own: bool,
    uid: u32,
) -> Result<(), UnsafeSocketDir> {
    let refuse = |reason: String| UnsafeSocketDir { dir: dir.to_owned(), reason, hint: DIR_HINT };
    if meta.file_type().is_symlink() {
        return Err(refuse("it is a symbolic link".into()));
    }
    if !meta.is_dir() {
        return Err(refuse("it is not a directory".into()));
    }
    let owner = meta.uid();
    if own {
        if owner != uid {
            return Err(refuse(format!("it belongs to another user (uid {owner})")));
        }
    } else {
        if owner != uid && owner != 0 {
            return Err(refuse(format!("it belongs to another user (uid {owner})")));
        }
        let sticky = meta.mode() & 0o1000 != 0;
        if owner != uid && meta.mode() & 0o022 != 0 && !sticky {
            return Err(refuse("other users can write to it and it is not sticky".into()));
        }
    }
    Ok(())
}

/// A bound daemon socket plus the lock that makes this process its only owner.
#[derive(Debug)]
pub struct BoundSocket {
    /// The listening socket.
    pub listener: UnixListener,
    /// `flock`ed for the process lifetime: a second daemon (or one racing us
    /// on a stale socket) fails to take it and reports "already running".
    lock: File,
}

impl BoundSocket {
    /// Take over the socket and lock that the previous image of this
    /// process handed over across an in-place restart (`restart::exec`).
    ///
    /// # Safety
    /// `listener` must be the inherited listening socket and `lock` its lock
    /// file, open in this process and used by nothing else.
    #[cfg(unix)]
    pub unsafe fn adopt((listener, lock): IpcFds) -> Self {
        for fd in [listener, lock] {
            // SAFETY: fcntl on a descriptor this process owns; close it on the
            // next exec again.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        // SAFETY: forwarded from this function's contract.
        unsafe { Self { listener: UnixListener::from_raw_fd(listener), lock: File::from_raw_fd(lock) } }
    }

    /// Nothing is handed over on Windows, so this is never called.
    ///
    /// # Safety
    /// None needed.
    #[cfg(windows)]
    pub unsafe fn adopt(fds: IpcFds) -> Self {
        match fds {}
    }
}

/// Take the start-up lock next to the socket (`<socket>.lock`), without waiting.
fn lock_socket(path: &Path) -> Result<File> {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let lock_path = PathBuf::from(name);
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    let file = options
        .open(&lock_path)
        .with_context(|| format!("cannot open the lock file {}", lock_path.display()))?;
    #[cfg(windows)]
    let result = file.try_lock().map_err(std::io::Error::from);
    #[cfg(unix)]
    let result = {
        // SAFETY: flock on a file descriptor we own; it has no memory effects.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    };
    if let Err(err) = result {
        if err.kind() == IoErrorKind::WouldBlock {
            bail!(AlreadyRunning(path.to_owned()));
        }
        return Err(err).with_context(|| format!("cannot lock {}", lock_path.display()));
    }
    Ok(file)
}

/// Bind the daemon socket: checks the directory, takes the lock, refuses if
/// another daemon is live, and removes a stale socket file of ours.
pub fn bind(path: &Path) -> Result<BoundSocket> {
    prepare_socket_dir(path)?;
    let lock = lock_socket(path)?;
    match probe(path) {
        SocketState::Live => bail!(AlreadyRunning(path.to_owned())),
        SocketState::Foreign(uid) => {
            bail!("refusing to use {}: another user (uid {uid}) is listening on it", path.display())
        }
        SocketState::Stale => {
            #[cfg(unix)]
            let meta = std::fs::symlink_metadata(path)
                .with_context(|| format!("cannot inspect {}", path.display()))?;
            #[cfg(unix)]
            if meta.uid() != current_uid() {
                bail!(
                    "refusing to remove {}: it belongs to another user (uid {})",
                    path.display(),
                    meta.uid()
                );
            }
            tracing::info!("removing stale socket {}", path.display());
            std::fs::remove_file(path)
                .with_context(|| format!("cannot remove stale socket {}", path.display()))?;
        }
        SocketState::Free => {}
    }
    let listener =
        UnixListener::bind(path).with_context(|| format!("cannot listen on {}", path.display()))?;
    // Only we may connect (connecting needs write permission on the socket).
    // In a private directory this is belt and braces; for a custom path in a
    // shared directory it matters, so a failure is fatal.
    #[cfg(unix)]
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("cannot restrict permissions of {}", path.display()))?;
    Ok(BoundSocket { listener, lock })
}

/// Another daemon already owns the socket.
#[derive(Debug, thiserror::Error)]
#[error("Sonolux is already running (socket {})", .0.display())]
pub struct AlreadyRunning(pub PathBuf);

#[derive(Debug)]
struct Connection {
    stream: UnixStream,
    thread: JoinHandle<()>,
}

/// A running IPC server. Dropping it (or calling [`IpcServer::shutdown`])
/// stops accepting, finishes in-flight replies and removes the socket.
pub struct IpcServer {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    /// Gives the listener back when it ends.
    accept: Option<JoinHandle<UnixListener>>,
    connections: Arc<Mutex<Vec<Connection>>>,
    bus: EventBus,
    /// Held until the socket is removed.
    lock: Option<File>,
}

impl std::fmt::Debug for IpcServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IpcServer").field("path", &self.path).finish_non_exhaustive()
    }
}

/// Shared between the accept thread and the connection threads.
struct Shared {
    stop: Arc<AtomicBool>,
    connections: Arc<Mutex<Vec<Connection>>>,
    active: Arc<AtomicUsize>,
    bus: EventBus,
    dispatch: Dispatcher,
}

impl IpcServer {
    /// Start serving `socket` (bound at `path`).
    pub fn start(socket: BoundSocket, path: PathBuf, bus: EventBus, dispatch: Dispatcher) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let connections: Arc<Mutex<Vec<Connection>>> = Arc::default();
        let shared = Shared {
            stop: stop.clone(),
            connections: connections.clone(),
            active: Arc::default(),
            bus: bus.clone(),
            dispatch,
        };
        let listener = socket.listener;
        let accept = std::thread::Builder::new()
            .name("ipc-accept".into())
            .spawn(move || {
                accept_loop(&listener, &shared);
                listener
            })
            .context("cannot start IPC thread")?;
        tracing::info!("listening on {}", path.display());
        Ok(Self { path, stop, accept: Some(accept), connections, bus, lock: Some(socket.lock) })
    }

    /// Stop accepting and let connections flush; returns the listener.
    fn stop_serving(&mut self) -> Option<UnixListener> {
        let accept = self.accept.take()?;
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocking accept() with a throwaway connection.
        let _ = UnixStream::connect(&self.path);
        let listener = accept.join().ok();
        // Readers see end-of-stream; writers flush what is queued and exit.
        self.bus.close();
        let conns = std::mem::take(&mut *self.connections.lock().unwrap_or_else(|p| p.into_inner()));
        for c in &conns {
            let _ = c.stream.shutdown(std::net::Shutdown::Read);
        }
        for c in conns {
            #[cfg(windows)]
            for _ in 0..200 {
                if c.thread.is_finished() {
                    break;
                }
                sonolux_core::windows::cancel_io(&c.stream);
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = c.thread.join();
        }
        listener
    }

    /// Stop serving but keep the socket and its lock, for the next image of
    /// this process (an in-place restart): clients that connect meanwhile
    /// wait in the listen backlog instead of finding no daemon.
    #[cfg(unix)]
    pub fn hand_over(&mut self) -> Option<IpcHandles> {
        let listener = self.stop_serving()?;
        let lock = self.lock.take()?;
        Some((OwnedFd::from(listener), OwnedFd::from(lock)))
    }

    /// Stop serving and free the socket: on Windows the next process opens
    /// its own.
    #[cfg(windows)]
    pub fn hand_over(&mut self) -> Option<IpcHandles> {
        self.shutdown();
        None
    }

    /// Stop accepting, let connections flush, remove the socket.
    pub fn shutdown(&mut self) {
        if self.stop_serving().is_none() {
            return;
        }
        match std::fs::remove_file(&self.path) {
            Ok(()) => tracing::debug!("removed {}", self.path.display()),
            Err(e) if e.kind() == IoErrorKind::NotFound => {}
            Err(e) => tracing::warn!("cannot remove {}: {e}", self.path.display()),
        }
        // Only now may another daemon take over.
        self.lock = None;
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Counts a live connection; decrements when its thread ends.
struct ActiveGuard(Arc<AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn accept_loop(listener: &UnixListener, shared: &Shared) {
    static NEXT_CONN: AtomicU64 = AtomicU64::new(1);
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        let mut stream = match stream {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("IPC accept failed: {e}");
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        // Only our own user (or root) may control the daemon, whatever the
        // socket's file permissions say.
        match peer_uid(&stream) {
            Ok(uid) if is_trusted_uid(uid) => {}
            Ok(uid) => {
                tracing::warn!("refused an IPC connection from another user (uid {uid})");
                continue;
            }
            Err(e) => {
                tracing::warn!("refused an IPC connection: cannot read its credentials: {e}");
                continue;
            }
        }
        if shared.active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            shared.active.fetch_sub(1, Ordering::SeqCst);
            tracing::warn!("too many IPC clients (limit {MAX_CONNECTIONS}); refusing one");
            let reply = ServerMessage::response(
                0,
                error(ErrorKind::Unsupported, format!("too many clients (limit {MAX_CONNECTIONS})")),
            );
            let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
            let _ = stream.write_all(&encode(&reply));
            continue;
        }
        let guard = ActiveGuard(shared.active.clone());
        let id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
        let Ok(keep) = stream.try_clone() else { continue };
        let (bus, dispatch) = (shared.bus.clone(), shared.dispatch.clone());
        let spawned = std::thread::Builder::new().name(format!("ipc-conn-{id}")).spawn(move || {
            let _guard = guard;
            serve_connection(id, stream, &bus, &dispatch);
        });
        match spawned {
            Ok(thread) => {
                let mut conns = shared.connections.lock().unwrap_or_else(|p| p.into_inner());
                conns.retain(|c| !c.thread.is_finished());
                conns.push(Connection { stream: keep, thread });
            }
            Err(e) => tracing::warn!("cannot start IPC connection thread: {e}"),
        }
    }
}

fn writer_loop(mut stream: UnixStream, rx: Receiver<Line>) {
    for line in rx {
        if stream.write_all(&line).is_err() {
            break;
        }
    }
}

/// The request id of a line that failed to parse, if one can be found, so
/// the error reply can still be matched by the sender.
fn lenient_id(line: &[u8]) -> u64 {
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) {
        return v.get("id").and_then(serde_json::Value::as_u64).unwrap_or(0);
    }
    // Not JSON at all (for example a number out of range): look for `"id": N`.
    let text = String::from_utf8_lossy(line);
    text.find("\"id\"")
        .map(|i| text[i + 4..].trim_start())
        .and_then(|rest| rest.strip_prefix(':'))
        .map(|rest| rest.trim_start().chars().take_while(char::is_ascii_digit).collect::<String>())
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(0)
}

/// Parse one request line into a request, or the error to answer with.
fn parse_request(line: &[u8]) -> (u64, Result<Request, Response>) {
    let raw: serde_json::Value = match serde_json::from_slice(line) {
        Ok(v) => v,
        Err(e) => {
            return (
                lenient_id(line),
                Err(error(ErrorKind::InvalidArgument, format!("not valid JSON: {e}"))),
            );
        }
    };
    let id = raw.get("id").and_then(serde_json::Value::as_u64).unwrap_or(0);
    match raw.get("v").and_then(serde_json::Value::as_u64) {
        Some(v) if v == u64::from(PROTOCOL_VERSION) => {}
        other => {
            let got = other.map_or_else(|| "none".to_owned(), |v| v.to_string());
            return (
                id,
                Err(error(
                    ErrorKind::InvalidArgument,
                    format!(
                        "unsupported protocol version {got} (this daemon speaks version {PROTOCOL_VERSION})"
                    ),
                )),
            );
        }
    }
    match serde_json::from_value::<ClientMessage>(raw) {
        Ok(msg) => (id, Ok(msg.request)),
        Err(e) => (id, Err(error(ErrorKind::InvalidArgument, format!("unknown or malformed request: {e}")))),
    }
}

/// Serve one client until it disconnects.
fn serve_connection(conn: u64, stream: UnixStream, bus: &EventBus, dispatch: &Dispatcher) {
    tracing::debug!("IPC client {conn} connected");
    let (tx, rx) = sync_channel::<Line>(QUEUE);
    let writer = match stream.try_clone() {
        Ok(w) => {
            let _ = w.set_write_timeout(Some(WRITE_TIMEOUT));
            std::thread::Builder::new().name(format!("ipc-write-{conn}")).spawn(move || writer_loop(w, rx))
        }
        Err(e) => {
            tracing::warn!("IPC client {conn}: {e}");
            return;
        }
    };
    let mut reader = LineReader::new(BufReader::new(stream));
    loop {
        let line = match reader.read_line() {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(IpcError::Protocol(e)) => {
                // An oversized line: one error, then the reader resyncs at
                // the next newline.
                let reply = ServerMessage::response(0, error(ErrorKind::InvalidArgument, e));
                if tx.send(encode(&reply)).is_err() {
                    break;
                }
                continue;
            }
            Err(e) => {
                tracing::debug!("IPC client {conn}: {e}");
                break;
            }
        };
        let (id, request) = parse_request(&line);
        let response = match request {
            Ok(Request::Subscribe { levels }) => {
                // Queue the reply before registering, so no event can overtake it.
                if tx.send(encode(&ServerMessage::response(id, Response::Ok))).is_err() {
                    break;
                }
                bus.subscribe(conn, tx.clone(), levels);
                continue;
            }
            Ok(request) => dispatch(request),
            Err(response) => response,
        };
        if tx.send(encode(&ServerMessage::response(id, response))).is_err() {
            break;
        }
    }
    bus.unsubscribe(conn);
    drop(tx);
    if let Ok(w) = writer {
        let _ = w.join();
    }
    tracing::debug!("IPC client {conn} disconnected");
}

/// Shorthand for an error response.
pub fn error(kind: ErrorKind, message: impl Into<String>) -> Response {
    Response::Error { kind, message: message.into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonolux_core::ipc::{read_message, Client, Event};

    fn temp_socket(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sonolux-srv-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("sub").join("s.sock")
    }

    fn echo_dispatch() -> Dispatcher {
        Arc::new(|req| match req {
            Request::Ping => Response::Pong { version: "test".into() },
            Request::Quit => Response::Ok,
            _ => error(ErrorKind::Unsupported, "nope"),
        })
    }

    #[test]
    fn serves_requests_and_events_then_cleans_up() {
        let path = temp_socket("basic");
        assert_eq!(probe(&path), SocketState::Free);
        let listener = bind(&path).unwrap();
        #[cfg(unix)]
        {
            let mode = std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        let bus = EventBus::new();
        let mut server = IpcServer::start(listener, path.clone(), bus.clone(), echo_dispatch()).unwrap();
        assert_eq!(probe(&path), SocketState::Live);
        assert!(bind(&path).unwrap_err().downcast_ref::<AlreadyRunning>().is_some());

        let mut client = Client::connect(&path).unwrap();
        assert_eq!(client.request(Request::Ping).unwrap(), Response::Pong { version: "test".into() });
        assert!(matches!(
            client.request(Request::Status),
            Err(IpcError::Remote { kind: ErrorKind::Unsupported, .. })
        ));

        let mut sub = Client::connect(&path).unwrap();
        sub.request(Request::Subscribe { levels: false }).unwrap();
        bus.publish(Event::ConfigReloaded);
        assert_eq!(sub.next_event(Some(Duration::from_secs(5))).unwrap(), Event::ConfigReloaded);

        server.shutdown();
        assert!(!path.exists());
        assert_eq!(probe(&path), SocketState::Free);
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn malformed_lines_get_an_error_reply() {
        let path = temp_socket("bad");
        let listener = bind(&path).unwrap();
        let _server = IpcServer::start(listener, path.clone(), EventBus::new(), echo_dispatch()).unwrap();
        let mut stream = UnixStream::connect(&path).unwrap();
        stream
            .write_all(b"this is not json\n{\"v\":1,\"id\":9,\"request\":{\"type\":\"frobnicate\"}}\n")
            .unwrap();
        let mut reader = BufReader::new(stream);
        let a: ServerMessage = read_message(&mut reader).unwrap().unwrap();
        let b: ServerMessage = read_message(&mut reader).unwrap().unwrap();
        assert!(matches!(a.response, Some(Response::Error { kind: ErrorKind::InvalidArgument, .. })));
        assert_eq!(b.id, Some(9));
        assert!(matches!(b.response, Some(Response::Error { kind: ErrorKind::InvalidArgument, .. })));
    }

    fn send_lines(path: &Path, text: &[u8]) -> LineReader<BufReader<UnixStream>> {
        let mut stream = UnixStream::connect(path).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        stream.write_all(text).unwrap();
        LineReader::new(BufReader::new(stream))
    }

    #[test]
    fn oversized_lines_versions_and_ids() {
        let path = temp_socket("framing");
        let _server =
            IpcServer::start(bind(&path).unwrap(), path.clone(), EventBus::new(), echo_dispatch()).unwrap();
        let mut text = vec![b'x'; 3 << 20];
        // The tail of the long line is a valid request: it must not run.
        text.extend_from_slice(b"{\"v\":1,\"id\":1,\"request\":{\"type\":\"quit\"}}\n\n\n");
        text.extend_from_slice(b"{\"v\":99,\"id\":2,\"request\":{\"type\":\"ping\"}}\n");
        text.extend_from_slice(
            b"{\"v\":1,\"id\":3,\"request\":{\"type\":\"set_opacity\",\"opacity\":1e400}}\n",
        );
        text.extend_from_slice(b"{\"v\":1,\"id\":4,\"request\":{\"type\":\"ping\"}}\n");
        let mut reader = send_lines(&path, &text);
        let mut next = || reader.read_message::<ServerMessage>().unwrap().unwrap();
        let big = next();
        assert!(
            matches!(&big.response, Some(Response::Error { message, .. }) if message.contains("too large"))
        );
        let version = next();
        assert_eq!(version.id, Some(2));
        assert!(
            matches!(&version.response, Some(Response::Error { message, .. }) if message.contains("version 99"))
        );
        let not_json = next();
        assert_eq!(not_json.id, Some(3), "the id is found even when the JSON is invalid");
        let ping = next();
        assert_eq!(ping.id, Some(4));
        assert_eq!(ping.response, Some(Response::Pong { version: "test".into() }));
    }

    #[test]
    fn connections_are_capped() {
        let path = temp_socket("cap");
        let _server =
            IpcServer::start(bind(&path).unwrap(), path.clone(), EventBus::new(), echo_dispatch()).unwrap();
        let mut clients: Vec<Client> =
            (0..MAX_CONNECTIONS).map(|_| Client::connect(&path).unwrap()).collect();
        // Every admitted client is served.
        assert!(clients[MAX_CONNECTIONS - 1].request(Request::Ping).is_ok());
        let mut refused = send_lines(&path, b"");
        let msg: ServerMessage = refused.read_message().unwrap().unwrap();
        assert!(
            matches!(&msg.response, Some(Response::Error { message, .. }) if message.contains("too many"))
        );
        assert!(refused.read_message::<ServerMessage>().unwrap().is_none(), "then closed");
        // Closing one frees a slot.
        clients.pop();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match Client::connect(&path).and_then(|mut c| c.request(Request::Ping)) {
                Ok(_) => break,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                Err(e) => panic!("{e}"),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn socket_directories_must_be_private() {
        let base = std::env::temp_dir().join(format!("sonolux-srv-dirs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let me = current_uid();
        let other = me.wrapping_add(4242);
        let dir = |name: &str, mode: u32| {
            let d = base.join(name);
            std::fs::create_dir(&d).unwrap();
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode)).unwrap();
            let meta = std::fs::symlink_metadata(&d).unwrap();
            (d, meta)
        };
        let (d, m) = dir("private", 0o700);
        assert!(check_socket_dir(&d, &m, true, me).is_ok());
        // Squatted: the fallback directory belongs to someone else.
        assert!(check_socket_dir(&d, &m, true, other).unwrap_err().reason.contains("another user"));
        // A custom directory owned by another non-root user is refused.
        if m.uid() != 0 {
            assert!(check_socket_dir(&d, &m, false, other).is_err());
        }
        // World-writable without the sticky bit: refused unless it is ours.
        let (d, m) = dir("open", 0o777);
        if m.uid() == 0 && me != 0 {
            assert!(check_socket_dir(&d, &m, false, me).is_err());
        }
        assert!(check_socket_dir(&d, &m, false, other).is_err() || m.uid() == other);
        let (d, m) = dir("sticky", 0o1777);
        if m.uid() == 0 {
            assert!(check_socket_dir(&d, &m, false, other).is_ok(), "like /tmp");
        }
        let link = base.join("link");
        std::os::unix::fs::symlink(base.join("private"), &link).unwrap();
        let m = std::fs::symlink_metadata(&link).unwrap();
        assert!(check_socket_dir(&link, &m, true, me).unwrap_err().reason.contains("symbolic link"));

        // prepare_socket_dir tightens our own directory and refuses symlinks.
        let path = base.join("private").join("s.sock");
        std::fs::set_permissions(base.join("private"), std::fs::Permissions::from_mode(0o755)).unwrap();
        prepare_socket_dir(&path).unwrap();
        assert!(prepare_socket_dir(&link.join("s.sock")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_held_lock_means_already_running() {
        let path = temp_socket("lock");
        prepare_socket_dir(&path).unwrap();
        drop(UnixListener::bind(&path).unwrap()); // a stale socket
        let _other_daemon = lock_socket(&path).unwrap();
        let err = bind(&path).unwrap_err();
        assert!(err.downcast_ref::<AlreadyRunning>().is_some(), "{err:#}");
        assert!(path.exists(), "the other daemon's socket is left alone");
    }

    #[test]
    fn stale_sockets_are_replaced() {
        let path = temp_socket("stale");
        prepare_socket_dir(&path).unwrap();
        drop(UnixListener::bind(&path).unwrap()); // leaves the file behind
        assert_eq!(probe(&path), SocketState::Stale);
        let listener = bind(&path).unwrap();
        let _server = IpcServer::start(listener, path.clone(), EventBus::new(), echo_dispatch()).unwrap();
        assert_eq!(probe(&path), SocketState::Live);
    }
}
