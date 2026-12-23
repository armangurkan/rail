//! A relay between a `rail` under test and its daemon, for flows in which a daemon reply comes
//! late. The daemon listens in the test's `run` directory as always; the program under test
//! gets the relay's directory as `RAIL_RUNTIME_DIR` and reaches the daemon through the relay, or,
//! with `start_in_run`, keeps the `run` directory and finds the relay at the daemon's place.
//! The relay passes every line on in both directions, but holds back the reply to each request
//! of the operations it holds until the test lets it go. It counts the requests of every
//! operation and the daemon's replies to them, so a test can wait until the daemon has answered.
//! It can also hold every notification the daemon sends (a line with a method and no id), so the
//! program hears nothing of what the daemon does until the test passes them on.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::{KillsChild, rail_cmd};

/// Bound on every wait of the relay.
const LIMIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(20);

/// The relay of one test; it stops, and closes every connection it passed on, when dropped.
pub(crate) struct Relay {
    dir: PathBuf,
    shared: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    stopped: bool,
    /// The operations whose replies wait for `release`.
    held: Vec<String>,
    /// How many requests of each operation the program sent.
    requests: HashMap<String, usize>,
    /// How many of them the daemon answered, held or passed on.
    answers: HashMap<String, usize>,
    /// Each held reply by its operation and request number (0 is the first).
    replies: HashMap<(String, usize), Held>,
    /// Whether the daemon's notifications wait for `pass_notifications`.
    quiet: bool,
    /// The notifications held so far, in the order they came, each with where it goes.
    notes: Vec<(Vec<u8>, Writer)>,
    /// Every stream of every connection, to close them all at the end.
    streams: Vec<UnixStream>,
}

/// A reply the relay holds: the daemon's line once it answered, and where it goes.
struct Held {
    line: Option<Vec<u8>>,
    to: Writer,
}

/// The program's end of one connection, written by the reader of the daemon's replies and by
/// `release`, a whole line at a time.
type Writer = Arc<Mutex<UnixStream>>;
/// The requests of one connection still waiting for a reply: their operation, and their number
/// when the relay holds the reply.
type Open = Arc<Mutex<HashMap<String, (String, Option<usize>)>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Relay {
    /// Listen in `dir`'s `relay` directory, pass each connection on to the daemon in `dir`'s
    /// `run` directory, and hold the replies to the operations named in `held`.
    pub(crate) fn start(dir: &tempfile::TempDir, held: &[&str]) -> Self {
        let relay = dir.path().join("relay");
        std::fs::create_dir_all(&relay).unwrap();
        Self::listen(relay, dir.path().join("run").join("rail.sock"), held)
    }

    /// `start`, but listening in `dir`'s `run` directory itself, after the daemon's socket there
    /// moved aside to `daemon.sock`. The program under test then keeps its usual run directory,
    /// which also holds the files it hands to the daemon, such as a confirmed split cleanup.
    pub(crate) fn start_in_run(dir: &tempfile::TempDir, held: &[&str]) -> Self {
        let run = dir.path().join("run");
        let daemon = run.join("daemon.sock");
        std::fs::rename(run.join("rail.sock"), &daemon).unwrap();
        Self::listen(run, daemon, held)
    }

    /// Listen at `dir`'s `rail.sock` and pass each connection on to the daemon at `daemon`.
    fn listen(dir: PathBuf, daemon: PathBuf, held: &[&str]) -> Self {
        let listener = UnixListener::bind(dir.join("rail.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let state = State {
            held: held.iter().map(|name| (*name).to_string()).collect(),
            ..State::default()
        };
        let shared = Arc::new(Mutex::new(state));
        let accepting = shared.clone();
        std::thread::spawn(move || accept(&listener, &daemon, &accepting));
        Self { dir, shared }
    }

    /// The run directory to give the program under test.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// How many requests of `operation` the program sent so far.
    pub(crate) fn requests(&self, operation: &str) -> usize {
        lock(&self.shared)
            .requests
            .get(operation)
            .copied()
            .unwrap_or(0)
    }

    /// How many requests of `operation` the daemon answered so far, held or passed on.
    pub(crate) fn answers(&self, operation: &str) -> usize {
        lock(&self.shared)
            .answers
            .get(operation)
            .copied()
            .unwrap_or(0)
    }

    /// From now on, hold the replies to `operation`, as `start` does from the first one.
    pub(crate) fn hold(&self, operation: &str) {
        lock(&self.shared).held.push(operation.to_string());
    }

    /// Wait until `done` holds; `what` names it if the wait runs out.
    pub(crate) fn wait_for(&self, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + LIMIT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(POLL);
        }
    }

    /// Wait until the daemon has answered request `number` (0 is the first) of `operation`,
    /// whose reply the relay holds.
    pub(crate) fn wait_answered(&self, operation: &str, number: usize) {
        let key = (operation.to_string(), number);
        let what = format!("the daemon's reply to request {number} of {operation}");
        self.wait_for(&what, || {
            let state = lock(&self.shared);
            state
                .replies
                .get(&key)
                .is_some_and(|held| held.line.is_some())
        });
    }

    /// Pass on the daemon's reply to request `number` of `operation`, once it has answered.
    pub(crate) fn release(&self, operation: &str, number: usize) {
        self.wait_answered(operation, number);
        let key = (operation.to_string(), number);
        let (line, to) = {
            let mut state = lock(&self.shared);
            let held = state.replies.get_mut(&key).unwrap();
            let line = held.line.take().expect("a reply is passed on once");
            (line, held.to.clone())
        };
        let _ = lock(&to).write_all(&line);
    }

    /// Stop holding the replies to `operation`: each reply held so far goes on, in the order of
    /// the requests, as soon as the daemon has answered it, and later replies go straight on.
    pub(crate) fn pass(&self, operation: &str) {
        let mut answered: Vec<(usize, Vec<u8>, Writer)> = {
            let mut state = lock(&self.shared);
            state.held.retain(|name| name != operation);
            state
                .replies
                .iter_mut()
                .filter(|((name, _), _)| name == operation)
                .filter_map(|((_, number), held)| {
                    Some((*number, held.line.take()?, held.to.clone()))
                })
                .collect()
        };
        answered.sort_by_key(|(number, ..)| *number);
        for (_, line, to) in answered {
            let _ = lock(&to).write_all(&line);
        }
    }

    /// From now on, hold every notification the daemon sends on any connection.
    pub(crate) fn hold_notifications(&self) {
        lock(&self.shared).quiet = true;
    }

    /// Pass on the held notifications in the order they came, and every later one at once.
    pub(crate) fn pass_notifications(&self) {
        let mut state = lock(&self.shared);
        state.quiet = false;
        // Written under the state's lock, so no later notification overtakes them.
        for (line, to) in state.notes.drain(..) {
            let _ = lock(&to).write_all(&line);
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let mut state = lock(&self.shared);
        state.stopped = true;
        for stream in state.streams.drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

/// Take connections until the relay stops; each goes on to the daemon at `daemon`.
fn accept(listener: &UnixListener, daemon: &Path, shared: &Arc<Mutex<State>>) {
    loop {
        if lock(shared).stopped {
            return;
        }
        match listener.accept() {
            Ok((program, _)) => pass_on(program, daemon, shared),
            Err(error) if error.kind() == ErrorKind::WouldBlock => std::thread::sleep(POLL),
            Err(_) => return,
        }
    }
}

/// One connection: the program's requests go on to the daemon, the daemon's lines back.
fn pass_on(program: UnixStream, daemon: &Path, shared: &Arc<Mutex<State>>) {
    // An accepted socket keeps the listener's mode on some systems.
    let _ = program.set_nonblocking(false);
    let Ok(daemon) = UnixStream::connect(daemon) else {
        let _ = program.shutdown(Shutdown::Both);
        return;
    };
    let copies = (program.try_clone(), daemon.try_clone());
    let ends = (program.try_clone(), daemon.try_clone());
    let ((Ok(writer), Ok(replies_from)), (Ok(program_end), Ok(daemon_end))) = (copies, ends) else {
        return;
    };
    {
        let mut state = lock(shared);
        if state.stopped {
            return;
        }
        state.streams.extend([program_end, daemon_end]);
    }
    let writer: Writer = Arc::new(Mutex::new(writer));
    let open = Open::default();
    let (up, down) = (shared.clone(), shared.clone());
    let (open_up, writer_up) = (open.clone(), writer.clone());
    std::thread::spawn(move || requests(program, daemon, &open_up, &writer_up, &up));
    std::thread::spawn(move || replies(replies_from, &writer, &open, &down));
}

/// The JSON line's `method` and `id`, when it has them.
fn method_and_id(line: &[u8]) -> (Option<String>, Option<String>) {
    let Ok(message) = serde_json::from_slice::<Value>(line) else {
        return (None, None);
    };
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_string);
    (method, message.get("id").map(Value::to_string))
}

/// The program's lines, each counted and noted under its id before it goes to the daemon.
fn requests(
    program: UnixStream,
    mut daemon: UnixStream,
    open: &Open,
    writer: &Writer,
    shared: &Mutex<State>,
) {
    let mut lines = BufReader::new(program);
    let mut line = Vec::new();
    while lines
        .read_until(b'\n', &mut line)
        .is_ok_and(|read| read > 0)
    {
        if let (Some(method), Some(id)) = method_and_id(&line) {
            let mut state = lock(shared);
            let count = state.requests.entry(method.clone()).or_default();
            let number = *count;
            *count += 1;
            let held = state.held.contains(&method).then_some(number);
            if held.is_some() {
                let key = (method.clone(), number);
                state.replies.insert(
                    key,
                    Held {
                        line: None,
                        to: writer.clone(),
                    },
                );
            }
            lock(open).insert(id, (method, held));
        }
        if daemon.write_all(&line).is_err() {
            break;
        }
        line.clear();
    }
    let _ = daemon.shutdown(Shutdown::Both);
    let _ = lock(writer).shutdown(Shutdown::Both);
}

/// Whether `line` is a notification the relay holds now; then it waits in the state, for
/// `writer`.
fn note_held(line: &mut Vec<u8>, writer: &Writer, shared: &Mutex<State>) -> bool {
    let mut state = lock(shared);
    if !state.quiet {
        return false;
    }
    state.notes.push((std::mem::take(line), writer.clone()));
    true
}

/// The daemon's lines: a reply to a held request, or a notification while they are held,
/// waits in the state; every other line goes on to the program.
fn replies(daemon: UnixStream, writer: &Writer, open: &Open, shared: &Mutex<State>) {
    let mut lines = BufReader::new(daemon);
    let mut line = Vec::new();
    while lines
        .read_until(b'\n', &mut line)
        .is_ok_and(|read| read > 0)
    {
        let answered = match method_and_id(&line) {
            (None, Some(id)) => lock(open).remove(&id),
            (Some(_), None) if note_held(&mut line, writer, shared) => continue,
            _ => None,
        };
        if let Some((method, held)) = answered {
            let mut state = lock(shared);
            *state.answers.entry(method.clone()).or_default() += 1;
            // A reply that `pass` let go before the daemon answered goes on at once.
            if let Some(number) = held
                && state.held.contains(&method)
            {
                let reply = state.replies.get_mut(&(method, number)).unwrap();
                reply.line = Some(std::mem::take(&mut line));
                continue;
            }
        }
        if lock(writer).write_all(&line).is_err() {
            break;
        }
        line.clear();
    }
    let _ = lock(writer).shutdown(Shutdown::Both);
}

/// `rail daemon run` in `dir`, with `settings` (the mocks' addresses), that does not idle out
/// while the test runs, so a program that reaches it through a relay never starts its own;
/// killed when dropped. Returns once its socket answers.
pub(crate) fn run_daemon(
    dir: &tempfile::TempDir,
    settings: impl FnOnce(&mut Command) -> &mut Command,
) -> KillsChild {
    let mut cmd = rail_cmd(dir);
    settings(&mut cmd)
        .env("RAIL_TEST_IDLE_SECS", "300")
        .args(["daemon", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let daemon = KillsChild(Some(cmd.spawn().unwrap()));
    let socket = dir.path().join("run").join("rail.sock");
    let deadline = Instant::now() + LIMIT;
    while UnixStream::connect(&socket).is_err() {
        assert!(Instant::now() < deadline, "the daemon never listened");
        std::thread::sleep(POLL);
    }
    daemon
}
