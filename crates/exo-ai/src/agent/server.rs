//! The run's tool server: MCP over a Unix socket in the run's private folder.
//!
//! Claude Code wants a command to launch for a tool server, so it is given `/usr/bin/nc -U
//! <socket>` ([`relay`], named in the `mcp.json` [`config`] writes), which relays its standard
//! input and output to the socket byte for byte. Only the user can reach the socket, because the
//! folder it is in is theirs alone, so there is no token.
//!
//! The protocol is MCP's stdio framing: one JSON-RPC object a line, each way ([`answer`]). The
//! server ([`Server`]) reports every tool call to the run ([`Called`]), which is where a run's
//! steps come from, and refuses the calls past the run's limit without running them.
//!
//! The other end is a program Exo didn't write, so nothing it sends is trusted to be small or to
//! stop. No call is run before the run has checked what the program started with. A call's
//! arguments have a size limit ([`MAX_ARGUMENTS`]), a call has a time limit
//! ([`Limits::tool_limit`]), a tool that panics is answered for, and a connection has only so
//! many answers under way at a time ([`AT_ONCE`]).
//!
//! What Claude Code 2.1.337 sent was recorded on 2026-12-06 (`tests/fixtures/mcp-calls.log`): it
//! asks `server/discover` first, which must get an error, and then `initialize`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Semaphore, watch};
use tokio::task::{AbortHandle, JoinSet};

use super::{Limits, ToolResult, Tools};
use crate::run::MAX_LINE;

/// The socket's file name in the run's folder. It is short because the whole path must be.
const SOCKET: &str = "t.sock";

/// A Unix socket's path must be shorter than this on macOS, in bytes. A longer one can't be
/// listened on.
const PATH_LIMIT: usize = 104;

/// The program that relays standard input and output to a Unix socket. It is part of macOS.
const RELAY: &str = "/usr/bin/nc";

/// The name Claude Code knows the server by. Its tools are then `mcp__exo__` and their name.
const NAME: &str = "exo";

/// The protocol versions the server speaks, newest first.
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// The version a client that asks for one the server doesn't know is answered with.
const VERSION: &str = "2025-06-18";

/// JSON-RPC's code for a line that isn't JSON.
const PARSE_ERROR: i64 = -32700;
/// JSON-RPC's code for JSON that isn't a request.
const INVALID_REQUEST: i64 = -32600;
/// JSON-RPC's code for a method the server doesn't have.
const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC's code for a call that names no tool, or one the server doesn't have.
const INVALID_PARAMS: i64 = -32602;

/// What a call past the run's limit is answered with, for the model to read.
const STEP_LIMIT: &str = "Step limit reached. Call no more tools. Answer now from what you have, \
                          and say the answer may be incomplete.";

/// The longest arguments a call may have, written as JSON, in bytes. A call with longer ones
/// is answered with [`TOO_LONG`] and not run, and its arguments go no further.
pub(crate) const MAX_ARGUMENTS: usize = 16 * 1024;

/// What a call whose arguments are over [`MAX_ARGUMENTS`] is answered with.
const TOO_LONG: &str = "That request was too long.";

/// What a call that took longer than the run's [`Limits::tool_limit`] is answered with.
const TOO_SLOW: &str = "That took too long.";

/// What a call whose tool panicked is answered with. It never has the panic's own words, which
/// may be a mail's.
const BROKE: &str = "That didn't work.";

/// The few words a step shows for a call that took too long.
const TOO_SLOW_SUMMARY: &str = "took too long";

/// The few words a step shows for a call whose tool panicked.
const BROKE_SUMMARY: &str = "didn't work";

/// How many requests of one connection are being answered at a time. While that many are, the
/// connection's next request isn't read, so a client that asks and never reads its replies
/// can't pile up work.
const AT_ONCE: usize = 8;

/// How long the server waits before it listens again after a connection couldn't be taken.
const ACCEPT_PAUSE: Duration = Duration::from_millis(50);

/// What the server tells the run about a tool call.
pub(crate) enum Called {
    /// A call began.
    Started {
        /// The call's number in this run, from 1.
        id: u64,
        /// The tool's name.
        name: String,
        /// What it was called with.
        arguments: Value,
    },
    /// A call ended.
    Finished {
        /// The number its [`Called::Started`] had.
        id: u64,
        /// Whether it worked.
        ok: bool,
        /// A few words on what it found.
        summary: String,
        /// Whether its result left something out.
        cut_short: bool,
    },
    /// A call past the run's limit was answered with [`STEP_LIMIT`] and not run.
    Refused,
    /// A call that couldn't be taken was answered and not run: it named no tool, or one the
    /// server doesn't have, or its arguments were over [`MAX_ARGUMENTS`].
    Unusable,
    /// The program asked `initialize` or `tools/list`: it is there, and getting ready.
    Alive,
}

/// What every connection of one run shares: the tools, the limits and the count of calls.
pub(crate) struct Session {
    /// The tools the run may call.
    tools: Arc<dyn Tools>,
    /// How many calls are run. A later one is refused.
    limit: u64,
    /// How long one call may take.
    tool_limit: Duration,
    /// How many calls were asked for so far, the refused ones too.
    calls: AtomicU64,
    /// Where each call is reported.
    called: UnboundedSender<Called>,
    /// Whether the run has checked what the program started with. No call is run before.
    checked: watch::Receiver<bool>,
}

impl Session {
    /// A run's session, with no call made yet. It runs `limits.tool_calls` calls, each for at
    /// most `limits.tool_limit`, and none before `checked` holds `true`.
    pub(crate) fn new(
        tools: Arc<dyn Tools>,
        limits: Limits,
        called: UnboundedSender<Called>,
        checked: watch::Receiver<bool>,
    ) -> Session {
        Session {
            tools,
            limit: u64::try_from(limits.tool_calls).unwrap_or(u64::MAX),
            tool_limit: limits.tool_limit,
            calls: AtomicU64::new(0),
            called,
            checked,
        }
    }

    /// Answers a `tools/call` with `params`: the result to send back, or why the call is not
    /// one the server can take. A call within the limit is run and reported as it starts and as
    /// it ends. One past the limit is reported as refused and not run. One that names no tool
    /// of the server's, or whose arguments are over [`MAX_ARGUMENTS`], is reported as unusable
    /// and not run, and doesn't count towards the limit.
    ///
    /// A call waits here until the run has checked what the program started with, so a program
    /// that failed the check, or was never checked, gets nothing from a tool.
    async fn call(&self, params: Option<&Value>) -> Result<Value, &'static str> {
        let field = |name: &'static str| params.and_then(|params| params.get(name));
        let Some(name) = field("name").and_then(Value::as_str) else {
            let _ = self.called.send(Called::Unusable);
            return Err("A tool call needs the tool's name");
        };
        if !self.tools.specs().iter().any(|spec| spec.name == name) {
            let _ = self.called.send(Called::Unusable);
            return Err("Unknown tool");
        }
        let given = field("arguments").filter(|arguments| !arguments.is_null());
        if given.is_some_and(|arguments| arguments.to_string().len() > MAX_ARGUMENTS) {
            let _ = self.called.send(Called::Unusable);
            return Ok(content(TOO_LONG, true));
        }
        let arguments = given.cloned().unwrap_or_else(|| json!({}));

        let mut checked = self.checked.clone();
        let passed = checked.wait_for(|passed| *passed).await.is_ok();
        if !passed {
            // The run ended without ever passing the check.
            return Ok(content(BROKE, true));
        }

        let id = self.calls.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        if id > self.limit {
            let _ = self.called.send(Called::Refused);
            return Ok(content(STEP_LIMIT, true));
        }
        let _ = self.called.send(Called::Started {
            id,
            name: name.to_owned(),
            arguments: arguments.clone(),
        });
        let running = Running {
            called: &self.called,
            id,
            reported: false,
        };
        let result = self.ran(name, arguments).await;
        running.finished(&result);
        Ok(content(&result.text, result.is_error))
    }

    /// Runs the tool named `name` with `arguments`, for at most the run's time for one call.
    ///
    /// The tool runs in a task of its own, so a panic in it ends that task and nothing else,
    /// and the call is still answered: with [`BROKE`], and never with the panic's own words. A
    /// call that takes too long is stopped and answered with [`TOO_SLOW`]. The task is stopped
    /// too when this is dropped.
    async fn ran(&self, name: &str, arguments: Value) -> ToolResult {
        let tools = Arc::clone(&self.tools);
        let name = name.to_owned();
        let mut task = tokio::spawn(async move { tools.call(&name, arguments).await });
        let _stop = Stop(task.abort_handle());
        let failed = |text: &str, summary: &str| ToolResult {
            text: text.to_owned(),
            is_error: true,
            summary: summary.to_owned(),
            cut_short: false,
        };
        match tokio::time::timeout(self.tool_limit, &mut task).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => failed(BROKE, BROKE_SUMMARY),
            Err(_) => failed(TOO_SLOW, TOO_SLOW_SUMMARY),
        }
    }
}

/// Stops a tool call's task when it is dropped: the call took too long, or nobody waits for it
/// any more. A task that has ended is left as it is.
struct Stop(AbortHandle);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A call that was reported as started. Its end is reported once whatever happens: by
/// [`Running::finished`], or as a failure when the call is dropped before it ends, so the run
/// never waits for a call that is gone.
struct Running<'s> {
    /// Where the end is reported.
    called: &'s UnboundedSender<Called>,
    /// The call's number.
    id: u64,
    /// Whether the end was reported.
    reported: bool,
}

impl Running<'_> {
    /// Reports that the call ended with `result`.
    fn finished(mut self, result: &ToolResult) {
        self.reported = true;
        let _ = self.called.send(Called::Finished {
            id: self.id,
            ok: !result.is_error,
            summary: result.summary.clone(),
            cut_short: result.cut_short,
        });
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if !self.reported {
            let _ = self.called.send(Called::Finished {
                id: self.id,
                ok: false,
                summary: String::new(),
                cut_short: false,
            });
        }
    }
}

/// A run's tool server, listening on a socket in the run's folder. Dropping it stops the
/// listening, ends every connection and every call under way, and removes the socket's file.
pub(crate) struct Server {
    /// The socket's file.
    socket: PathBuf,
    /// The task that takes connections. The connections' tasks end with it.
    accepting: AbortHandle,
}

impl Server {
    /// Starts listening on a socket in `dir`, the run's folder, for calls to `tools`. The first
    /// `limits.tool_calls` calls are run, each for at most `limits.tool_limit`, and the later
    /// ones refused, and each is reported to `called`. No call is run before `checked` holds
    /// `true`, which is for the run to say once it has checked what the program started with.
    /// Call this inside a tokio runtime: the server's tasks run there.
    ///
    /// # Errors
    /// When the socket's path is too long for a Unix socket (104 bytes or more on macOS) or
    /// isn't UTF-8, which the relay command's arguments must be, and when the socket can't be
    /// listened on.
    pub(crate) fn start(
        dir: &Path,
        tools: Arc<dyn Tools>,
        limits: Limits,
        called: UnboundedSender<Called>,
        checked: watch::Receiver<bool>,
    ) -> std::io::Result<Server> {
        let socket = dir.join(SOCKET);
        let fits = socket.to_str().is_some_and(|path| path.len() < PATH_LIMIT);
        if !fits {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the tool server's socket would have too long a path",
            ));
        }
        let listener = UnixListener::bind(&socket)?;
        let session = Arc::new(Session::new(tools, limits, called, checked));
        let accepting = tokio::spawn(accept(listener, session)).abort_handle();
        Ok(Server { socket, accepting })
    }

    /// The socket's file: `t.sock` in the run's folder.
    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.accepting.abort();
        // The run's folder may have gone already, and the file with it.
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// The command Claude Code launches to reach the server at `socket`: the program and its
/// arguments. It relays its standard input and output to the socket.
pub(crate) fn relay(socket: &Path) -> (String, Vec<String>) {
    (
        RELAY.to_owned(),
        vec!["-U".to_owned(), socket.to_string_lossy().into_owned()],
    )
}

/// What goes in the run's `mcp.json`: one tool server, named `exo` ([`NAME`]), reached with
/// [`relay`]'s command. It is one line of JSON.
pub(crate) fn config(socket: &Path) -> String {
    let (command, args) = relay(socket);
    json!({ "mcpServers": { "exo": { "command": command, "args": args } } }).to_string()
}

/// Takes connections for as long as the server lives. Each is served in a task of its own, and
/// all of them end when this does.
async fn accept(listener: UnixListener, session: Arc<Session>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((connection, _)) => {
                    connections.spawn(serve(connection, Arc::clone(&session)));
                }
                // Out of file descriptors, say. Trying again at once would only spin.
                Err(_) => tokio::time::sleep(ACCEPT_PAUSE).await,
            },
            // A connection that ended is cleared away.
            Some(_) = connections.join_next() => {}
        }
    }
}

/// Serves one connection to its end: reads a request a line and answers each as it is done, so
/// a slow tool call doesn't hold up the next. Each reply is written whole, one at a time. A
/// line over [`MAX_LINE`] ends the connection. At most [`AT_ONCE`] requests are being answered
/// at a time: the next isn't read until one of them is done.
async fn serve(connection: UnixStream, session: Arc<Session>) {
    let (reading, writing) = connection.into_split();
    let writing = Arc::new(tokio::sync::Mutex::new(writing));
    let mut reading = BufReader::new(reading);
    let most = u64::try_from(MAX_LINE)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let places = Arc::new(Semaphore::new(AT_ONCE));
    let mut answering = JoinSet::new();
    loop {
        // Nobody closes the places, so this fails only if that changes.
        let Ok(place) = Arc::clone(&places).acquire_owned().await else {
            break;
        };
        let mut line = Vec::new();
        let read = (&mut reading).take(most).read_until(b'\n', &mut line).await;
        if !matches!(read, Ok(count) if count > 0) {
            break;
        }
        if line.len() > MAX_LINE && !line.ends_with(b"\n") {
            break;
        }
        // The answers that are done are cleared away.
        while answering.try_join_next().is_some() {}
        let session = Arc::clone(&session);
        let writing = Arc::clone(&writing);
        answering.spawn(async move {
            // Kept until the reply is written, or was given up on.
            let _place = place;
            let line = String::from_utf8_lossy(&line);
            let Some(mut reply) = answer(&line, &session).await else {
                return;
            };
            reply.push('\n');
            let mut writing = writing.lock().await;
            // The other end may have gone. Its call still ran, and the run was told.
            let _ = writing.write_all(reply.as_bytes()).await;
            let _ = writing.flush().await;
        });
    }
    // Calls under way finish and are reported, though nobody reads their replies.
    while answering.join_next().await.is_some() {}
}

/// Answers one line a client sent: a JSON-RPC request in, at most one line of JSON out, without
/// a line end. A blank line and a notification, which has no `id`, get nothing.
///
/// `initialize`, `ping`, `tools/list` and `tools/call` are answered. Every other method, such
/// as the `server/discover` Claude Code asks first, gets JSON-RPC's `Method not found`. The
/// `id` goes back as it came, a number or a string.
pub(crate) async fn answer(line: &str, session: &Session) -> Option<String> {
    if line.trim().is_empty() {
        return None;
    }
    let Ok(request) = serde_json::from_str::<Value>(line) else {
        return Some(error(&Value::Null, PARSE_ERROR, "Parse error"));
    };
    let Value::Object(request) = request else {
        // An array is a batch, which this protocol doesn't have.
        return Some(error(&Value::Null, INVALID_REQUEST, "Invalid Request"));
    };
    let id = request.get("id")?;
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        // A reply to something the server never asked needs no reply of its own.
        if request.contains_key("result") || request.contains_key("error") {
            return None;
        }
        return Some(error(id, INVALID_REQUEST, "Invalid Request"));
    };
    let params = request.get("params");
    let result = match method {
        "initialize" => {
            let _ = session.called.send(Called::Alive);
            initialized(params)
        }
        "ping" => json!({}),
        "tools/list" => {
            let _ = session.called.send(Called::Alive);
            listed(session.tools.as_ref())
        }
        "tools/call" => match session.call(params).await {
            Ok(result) => result,
            Err(why) => return Some(error(id, INVALID_PARAMS, why)),
        },
        _ => return Some(error(id, METHOD_NOT_FOUND, "Method not found")),
    };
    Some(one_line(
        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
    ))
}

/// The answer to `initialize`: the client's protocol version when the server speaks it, and
/// otherwise the server's own, with what the server has, which is tools.
fn initialized(params: Option<&Value>) -> Value {
    let asked = params
        .and_then(|params| params.get("protocolVersion"))
        .and_then(Value::as_str);
    let version = VERSIONS
        .into_iter()
        .find(|known| Some(*known) == asked)
        .unwrap_or(VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": NAME, "version": env!("CARGO_PKG_VERSION") },
    })
}

/// The answer to `tools/list`: every tool with its description and its arguments' schema.
fn listed(tools: &dyn Tools) -> Value {
    let tools: Vec<Value> = tools
        .specs()
        .into_iter()
        .map(|spec| {
            json!({
                "name": spec.name,
                "description": spec.description,
                "inputSchema": spec.schema,
            })
        })
        .collect();
    json!({ "tools": tools })
}

/// The answer to `tools/call`: `text` for the model to read, and whether the call failed.
fn content(text: &str, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

/// The reply that request `id` failed with JSON-RPC's `code`.
fn error(id: &Value, code: i64, message: &str) -> String {
    one_line(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    }))
}

/// `message` as one line of JSON. A line end inside a text is written as `\n` by `serde_json`,
/// never as the byte, which is what keeps a reply one frame however many lines a mail has. The
/// two characters JavaScript also takes for line ends are written the long way too.
fn one_line(message: &Value) -> String {
    message
        .to_string()
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::super::{Calling, ToolSpec};
    use super::*;

    /// What a test waits for at most.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// How long a test waits to see that something does not happen.
    const A_WHILE: Duration = Duration::from_millis(300);

    /// The thread the fake mailbox has.
    const FIGMA: &str = "18c2a91f0b3d77e4";

    /// What `search_mail` finds in the fake mailbox.
    const FOUND: &str = r#"{"threads":[{"id":"18c2a91f0b3d77e4","from":"Figma <billing@figma.com>","subject":"Your plan renews Dec 14","cite":"[[thread:18c2a91f0b3d77e4]]"}],"more":false}"#;

    /// A mail whose lines end in the ways a mail's can.
    const LETTER: &str = "Dear Maya,\nYour plan renews.\u{2028}Reply";

    /// Two tools over a fake mailbox, which count how often they ran.
    #[derive(Default)]
    struct Mailbox {
        /// How many calls ran.
        runs: AtomicUsize,
    }

    impl Tools for Mailbox {
        fn specs(&self) -> Vec<ToolSpec> {
            vec![
                ToolSpec {
                    name: "search_mail",
                    description: "Searches this account's mail.".to_owned(),
                    schema: json!({
                        "type": "object",
                        "properties": { "query": { "type": "string" } },
                        "required": ["query"],
                    }),
                },
                ToolSpec {
                    name: "read_thread",
                    description: "Reads one thread.".to_owned(),
                    schema: json!({
                        "type": "object",
                        "properties": { "thread_id": { "type": "string" } },
                        "required": ["thread_id"],
                    }),
                },
            ]
        }

        fn call(&self, name: &str, arguments: Value) -> Calling {
            self.runs.fetch_add(1, Ordering::SeqCst);
            let result = match name {
                "search_mail" => ToolResult {
                    text: FOUND.to_owned(),
                    is_error: false,
                    summary: "1 thread".to_owned(),
                    cut_short: false,
                },
                "read_thread" if arguments["thread_id"] == FIGMA => ToolResult {
                    text: LETTER.to_owned(),
                    is_error: false,
                    summary: "1 message".to_owned(),
                    cut_short: true,
                },
                _ => ToolResult {
                    text: "No such thread.".to_owned(),
                    is_error: true,
                    summary: "not found".to_owned(),
                    cut_short: false,
                },
            };
            // A thread takes a moment to read, a search none.
            let slow = name == "read_thread";
            Box::pin(async move {
                if slow {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
                result
            })
        }
    }

    /// What a run that has checked what its program started with tells the server.
    fn passed() -> watch::Receiver<bool> {
        watch::channel(true).1
    }

    /// A session over a fake mailbox that runs `limit` calls, the mailbox, and what the session
    /// reports. Its run has passed the check.
    fn session(limit: usize) -> (Session, Arc<Mailbox>, UnboundedReceiver<Called>) {
        let mailbox = Arc::new(Mailbox::default());
        let (called, reports) = unbounded_channel();
        let limits = Limits {
            tool_calls: limit,
            ..Limits::default()
        };
        (
            Session::new(mailbox.clone(), limits, called, passed()),
            mailbox,
            reports,
        )
    }

    /// A mailbox whose tools go wrong: `search_mail` doesn't return until it is let go, and
    /// `read_thread` panics with a mail's words, at once or, asked `late`, once under way.
    struct Faulty {
        /// How many calls ran.
        runs: AtomicUsize,
        /// How many searches were stopped before they returned.
        stopped: Arc<AtomicUsize>,
        /// What a search waits for. It has nothing until a test adds to it.
        go: Arc<Semaphore>,
    }

    impl Faulty {
        fn new() -> Faulty {
            Faulty {
                runs: AtomicUsize::new(0),
                stopped: Arc::new(AtomicUsize::new(0)),
                go: Arc::new(Semaphore::new(0)),
            }
        }
    }

    /// A search under way. Dropped before it is done, it counts as stopped.
    struct Searching {
        stopped: Arc<AtomicUsize>,
        done: bool,
    }

    impl Drop for Searching {
        fn drop(&mut self) {
            if !self.done {
                self.stopped.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    impl Tools for Faulty {
        fn specs(&self) -> Vec<ToolSpec> {
            Mailbox::default().specs()
        }

        fn call(&self, name: &str, arguments: Value) -> Calling {
            self.runs.fetch_add(1, Ordering::SeqCst);
            let panics = name == "read_thread";
            if panics && arguments["late"].as_bool() != Some(true) {
                panic!("{LETTER}");
            }
            let go = Arc::clone(&self.go);
            let stopped = Arc::clone(&self.stopped);
            Box::pin(async move {
                if panics {
                    tokio::task::yield_now().await;
                    panic!("{LETTER}");
                }
                let mut searching = Searching {
                    stopped,
                    done: false,
                };
                // Given straight back, so one is enough for every search that waits.
                let _ = go.acquire().await;
                searching.done = true;
                ToolResult {
                    text: FOUND.to_owned(),
                    is_error: false,
                    summary: "1 thread".to_owned(),
                    cut_short: false,
                }
            })
        }
    }

    /// A session over a faulty mailbox within `limits`, the mailbox, and what the session
    /// reports. Its run has passed the check.
    fn faulty(limits: Limits) -> (Session, Arc<Faulty>, UnboundedReceiver<Called>) {
        let mailbox = Arc::new(Faulty::new());
        let (called, reports) = unbounded_channel();
        (
            Session::new(mailbox.clone(), limits, called, passed()),
            mailbox,
            reports,
        )
    }

    /// Waits until `seen` holds, and panics when it doesn't in time.
    async fn until(what: &str, seen: impl Fn() -> bool) {
        let waiting = async {
            while !seen() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        assert!(
            tokio::time::timeout(PATIENCE, waiting).await.is_ok(),
            "gave up waiting for {what}"
        );
    }

    /// The reply to `request`, which must get one.
    async fn replied(session: &Session, request: &Value) -> Value {
        let line = answer(&request.to_string(), session)
            .await
            .expect("a request with an id gets a reply");
        assert!(!line.contains('\n'), "a reply is one line");
        let reply: Value = serde_json::from_str(&line).expect("a reply is JSON");
        assert_eq!(reply["jsonrpc"], "2.0");
        reply
    }

    /// A `tools/call` request.
    fn call(id: u64, name: &str, arguments: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        })
    }

    #[tokio::test]
    async fn discover_gets_method_not_found() {
        let (session, mailbox, mut reports) = session(40);
        // The first thing Claude Code 2.1.337 sent, as recorded.
        let discover = json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "server/discover",
            "params": { "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": {
                    "name": "claude-code",
                    "title": "Claude Code",
                    "version": "2.1.337",
                },
            } },
        });
        let reply = replied(&session, &discover).await;
        assert_eq!(reply["id"], 0);
        assert_eq!(reply["error"]["code"], -32601);
        assert_eq!(reply["error"]["message"], "Method not found");
        assert!(reply.get("result").is_none());

        for method in ["resources/list", "prompts/list", "tools/call/now", ""] {
            let asked = json!({ "jsonrpc": "2.0", "id": 5, "method": method });
            let reply = replied(&session, &asked).await;
            assert_eq!(reply["error"]["code"], -32601, "{method}");
        }
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 0);
        assert!(reports.try_recv().is_err());
    }

    #[tokio::test]
    async fn initialize_echoes_a_known_version() {
        let (session, _, _reports) = session(40);
        let initialize = |version: Value| {
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": version,
                    "capabilities": { "roots": { "listChanged": true } },
                    "clientInfo": { "name": "claude-code", "version": "2.1.337" },
                },
            })
        };
        for (asked, answered) in [
            (json!("2025-11-25"), "2025-11-25"),
            (json!("2024-11-05"), "2024-11-05"),
            (json!("2026-07-28"), "2025-06-18"),
            (json!(""), "2025-06-18"),
            (json!(7), "2025-06-18"),
            (Value::Null, "2025-06-18"),
        ] {
            let reply = replied(&session, &initialize(asked.clone())).await;
            assert_eq!(reply["id"], 1);
            let result = &reply["result"];
            assert_eq!(result["protocolVersion"], answered, "{asked}");
            assert_eq!(
                result["capabilities"],
                json!({ "tools": { "listChanged": false } })
            );
            assert_eq!(result["serverInfo"]["name"], "exo");
            assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
        }

        let no_params = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" });
        let reply = replied(&session, &no_params).await;
        assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
        let ping = json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" });
        assert_eq!(replied(&session, &ping).await["result"], json!({}));
    }

    #[tokio::test]
    async fn a_notification_gets_no_reply() {
        let (session, mailbox, mut reports) = session(40);
        for line in [
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3}}"#,
            // With no id, even a call is a notification, and isn't run.
            r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"search_mail"}}"#,
            // A reply to something the server never asked.
            r#"{"jsonrpc":"2.0","id":9,"result":{}}"#,
            "",
            "   ",
            "\r\n",
        ] {
            assert_eq!(answer(line, &session).await, None, "{line}");
        }
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 0);
        assert!(reports.try_recv().is_err());
    }

    #[tokio::test]
    async fn tools_list_names_both_tools_with_their_schemas() {
        let (session, mailbox, _reports) = session(40);
        let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        let reply = replied(&session, &list).await;
        assert_eq!(reply["id"], 2);
        let tools = reply["result"]["tools"]
            .as_array()
            .expect("a list of tools");
        let specs = mailbox.specs();
        assert_eq!(tools.len(), 2);
        for (tool, spec) in tools.iter().zip(&specs) {
            assert_eq!(tool["name"], spec.name);
            assert_eq!(tool["description"], spec.description);
            assert_eq!(tool["inputSchema"], spec.schema);
            assert_eq!(tool.as_object().map(serde_json::Map::len), Some(3));
        }
        assert_eq!(tools[0]["name"], "search_mail");
        assert_eq!(tools[1]["inputSchema"]["required"], json!(["thread_id"]));
    }

    #[tokio::test]
    async fn a_call_runs_the_tool_and_returns_its_text() {
        let (session, mailbox, mut reports) = session(40);
        // As Claude Code sends it: its own notes ride along in `_meta`.
        let search = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "search_mail",
                "arguments": { "query": "renewal" },
                "_meta": {
                    "claudecode/toolUseId": "toolu_01No62vYnW3CZJeBH2ri4z38",
                    "progressToken": 2,
                },
            },
        });
        let reply = replied(&session, &search).await;
        assert_eq!(reply["id"], 3);
        assert_eq!(
            reply["result"],
            json!({ "content": [{ "type": "text", "text": FOUND }], "isError": false })
        );
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 1);

        let Ok(Called::Started {
            id,
            name,
            arguments,
        }) = reports.try_recv()
        else {
            panic!("the call's start wasn't reported first");
        };
        assert_eq!((id, name.as_str()), (1, "search_mail"));
        assert_eq!(arguments, json!({ "query": "renewal" }));
        let Ok(Called::Finished {
            id,
            ok,
            summary,
            cut_short,
        }) = reports.try_recv()
        else {
            panic!("the call's end wasn't reported next");
        };
        assert_eq!(
            (id, ok, summary.as_str(), cut_short),
            (1, true, "1 thread", false)
        );
        assert!(reports.try_recv().is_err());

        // A tool that fails says so in its result, which is still a result. A call with no
        // arguments is one with none.
        let missing = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "read_thread" },
        });
        let reply = replied(&session, &missing).await;
        assert_eq!(reply["result"]["isError"], json!(true));
        assert_eq!(reply["result"]["content"][0]["text"], "No such thread.");
        let Ok(Called::Started { id, arguments, .. }) = reports.try_recv() else {
            panic!("the second call's start wasn't reported");
        };
        assert_eq!((id, arguments), (2, json!({})));
        let Ok(Called::Finished { id, ok, .. }) = reports.try_recv() else {
            panic!("the second call's end wasn't reported");
        };
        assert_eq!((id, ok), (2, false));
    }

    #[tokio::test]
    async fn an_unknown_tool_is_refused() {
        let (session, mailbox, mut reports) = session(40);
        for params in [
            json!({ "name": "send_mail", "arguments": { "to": "lena@ortizproperty.com" } }),
            json!({ "name": "mcp__exo__search_mail", "arguments": { "query": "renewal" } }),
            json!({ "name": 7 }),
            json!({ "arguments": { "query": "renewal" } }),
            Value::Null,
        ] {
            let asked = json!({
                "jsonrpc": "2.0",
                "id": "call-1",
                "method": "tools/call",
                "params": params,
            });
            let reply = replied(&session, &asked).await;
            assert_eq!(reply["id"], "call-1");
            assert_eq!(reply["error"]["code"], -32602, "{params}");
            assert!(reply.get("result").is_none());
            // Nothing ran. The run is told, so it can end a program that keeps asking.
            assert!(
                matches!(reports.try_recv(), Ok(Called::Unusable)),
                "{params}"
            );
            assert!(reports.try_recv().is_err());
        }
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 0);

        // And none of them counted towards the limit.
        let reply = replied(
            &session,
            &call(1, "search_mail", json!({ "query": "renewal" })),
        )
        .await;
        assert_eq!(reply["result"]["isError"], json!(false));
        assert!(matches!(
            reports.try_recv(),
            Ok(Called::Started { id: 1, .. })
        ));
    }

    #[tokio::test]
    async fn a_line_that_is_not_json_gets_a_parse_error() {
        let (session, _, _reports) = session(40);
        for line in [
            "Content-Length: 52",
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list""#,
            "{'id': 1}",
        ] {
            let reply = answer(line, &session).await.expect("a reply");
            let reply: Value = serde_json::from_str(&reply).unwrap();
            assert_eq!(reply["error"]["code"], -32700, "{line}");
            assert_eq!(reply["id"], Value::Null);
            assert!(reply.as_object().unwrap().contains_key("id"));
        }
        // JSON that isn't one request: a batch, a bare word, a request with no method.
        for (line, id) in [
            (
                r#"[{"jsonrpc":"2.0","id":1,"method":"tools/list"}]"#,
                Value::Null,
            ),
            ("\"tools/list\"", Value::Null),
            ("17", Value::Null),
            (r#"{"jsonrpc":"2.0","id":6}"#, json!(6)),
            (r#"{"jsonrpc":"2.0","id":6,"method":17}"#, json!(6)),
        ] {
            let reply = answer(line, &session).await.expect("a reply");
            let reply: Value = serde_json::from_str(&reply).unwrap();
            assert_eq!(reply["error"]["code"], -32600, "{line}");
            assert_eq!(reply["id"], id, "{line}");
        }
    }

    #[tokio::test]
    async fn string_and_number_ids_come_back_as_they_came() {
        let (session, _, _reports) = session(40);
        for id in [
            json!(0),
            json!(41),
            json!("41"),
            json!("3f2a-renewal"),
            json!(-2),
            Value::Null,
        ] {
            let list = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list" });
            let reply = replied(&session, &list).await;
            assert_eq!(reply["id"], id);
            assert!(reply["result"]["tools"].is_array());

            let unknown = json!({ "jsonrpc": "2.0", "id": id, "method": "server/discover" });
            let reply = replied(&session, &unknown).await;
            assert_eq!(reply["id"], id);
            assert_eq!(reply["error"]["code"], -32601);
        }
    }

    #[tokio::test]
    async fn a_result_with_line_breaks_is_one_line_on_the_wire() {
        let (session, _, _reports) = session(40);
        let read = call(7, "read_thread", json!({ "thread_id": FIGMA }));
        let line = answer(&read.to_string(), &session).await.expect("a reply");
        assert!(!line.as_bytes().contains(&b'\n'), "{}", line.len());
        assert!(!line.as_bytes().contains(&b'\r'));
        assert!(
            !line.contains('\u{2028}'),
            "a line end JavaScript knows is written the long way"
        );
        assert!(line.contains("\\u2028"));
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["result"]["content"][0]["text"], LETTER);
        assert_eq!(reply["result"]["isError"], json!(false));
    }

    #[tokio::test]
    async fn the_41st_call_is_refused_and_not_run() {
        let (session, mailbox, mut reports) = session(40);
        for number in 1..=40u64 {
            let search = call(number, "search_mail", json!({ "query": "renewal" }));
            let reply = replied(&session, &search).await;
            assert_eq!(reply["result"]["isError"], json!(false), "call {number}");
        }
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 40);
        let mut finished = 0;
        while let Ok(report) = reports.try_recv() {
            match report {
                Called::Started { id, .. } => assert_eq!(id, finished + 1),
                Called::Finished { id, ok, .. } => {
                    assert!(ok);
                    finished = id;
                }
                Called::Refused | Called::Unusable | Called::Alive => {
                    panic!("a call within the limit wasn't run")
                }
            }
        }
        assert_eq!(finished, 40);

        for number in 41..=43u64 {
            let search = call(number, "search_mail", json!({ "query": "renewal" }));
            let reply = replied(&session, &search).await;
            assert_eq!(reply["id"], number);
            assert_eq!(reply["result"]["isError"], json!(true));
            assert_eq!(reply["result"]["content"][0]["text"], STEP_LIMIT);
            assert!(matches!(reports.try_recv(), Ok(Called::Refused)));
            assert!(reports.try_recv().is_err());
        }
        assert_eq!(
            mailbox.runs.load(Ordering::SeqCst),
            40,
            "a refused call ran"
        );
    }

    #[test]
    fn the_config_names_the_relay_and_the_socket() {
        let socket = Path::new("/private/tmp/run/t.sock");
        assert_eq!(
            relay(socket),
            (
                "/usr/bin/nc".to_owned(),
                vec!["-U".to_owned(), "/private/tmp/run/t.sock".to_owned()]
            )
        );
        let config = config(socket);
        assert!(!config.contains('\n') && !config.contains(": "), "{config}");
        assert_eq!(
            serde_json::from_str::<Value>(&config).unwrap(),
            json!({ "mcpServers": { "exo": {
                "command": "/usr/bin/nc",
                "args": ["-U", "/private/tmp/run/t.sock"],
            } } })
        );
    }

    /// Sends `line` and its line end over `connection`.
    async fn send(connection: &mut BufReader<UnixStream>, line: &str) {
        let writing = connection.get_mut();
        writing.write_all(line.as_bytes()).await.unwrap();
        writing.write_all(b"\n").await.unwrap();
    }

    /// The next reply on `connection`.
    async fn next(connection: &mut BufReader<UnixStream>) -> Value {
        let mut line = String::new();
        let read = tokio::time::timeout(PATIENCE, connection.read_line(&mut line))
            .await
            .expect("a reply came in time")
            .unwrap();
        assert!(read > 0, "the server hung up");
        serde_json::from_str(&line).expect("a reply is a line of JSON")
    }

    #[tokio::test]
    async fn the_server_answers_over_its_socket_until_it_is_dropped() {
        let dir = crate::run::folder().unwrap();
        let mailbox = Arc::new(Mailbox::default());
        let (called, mut reports) = unbounded_channel();
        let server = Server::start(
            dir.path(),
            mailbox.clone(),
            Limits::default(),
            called,
            passed(),
        )
        .unwrap();
        let socket = server.socket().to_path_buf();
        assert_eq!(socket, dir.path().join("t.sock"));
        assert!(socket.exists());

        // Two connections at once, as two relays would make.
        let mut first = BufReader::new(UnixStream::connect(&socket).await.unwrap());
        let mut second = BufReader::new(UnixStream::connect(&socket).await.unwrap());
        send(
            &mut first,
            r#"{"jsonrpc":"2.0","id":0,"method":"server/discover"}"#,
        )
        .await;
        assert_eq!(next(&mut first).await["error"]["code"], -32601);
        send(
            &mut second,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        )
        .await;
        send(
            &mut second,
            r#"{"jsonrpc":"2.0","id":"list","method":"tools/list"}"#,
        )
        .await;
        assert_eq!(next(&mut second).await["id"], "list");

        // A slow call doesn't hold up the one asked after it.
        let read = call(1, "read_thread", json!({ "thread_id": FIGMA }));
        let search = call(2, "search_mail", json!({ "query": "renewal" }));
        send(&mut first, &read.to_string()).await;
        send(&mut first, &search.to_string()).await;
        assert_eq!(next(&mut first).await["id"], 2, "the search is done first");
        let reply = next(&mut first).await;
        assert_eq!(reply["id"], 1);
        assert_eq!(reply["result"]["content"][0]["text"], LETTER);
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 2);
        let mut started = Vec::new();
        while let Ok(report) = reports.try_recv() {
            if let Called::Started { id, name, .. } = report {
                started.push((id, name));
            }
        }
        assert_eq!(
            started,
            [(1, "read_thread".to_owned()), (2, "search_mail".to_owned())]
        );

        drop(server);
        assert!(!socket.exists(), "the socket's file was left behind");
        // The connections end, and nothing listens any more.
        let mut rest = String::new();
        let ended = tokio::time::timeout(PATIENCE, first.read_line(&mut rest))
            .await
            .expect("the connection ended in time");
        assert!(matches!(ended, Ok(0) | Err(_)), "{ended:?}");
        assert!(UnixStream::connect(&socket).await.is_err());
    }

    #[tokio::test]
    async fn a_socket_whose_path_is_too_long_is_refused() {
        let dir = crate::run::folder().unwrap();
        let deep = dir.path().join("renewals-to-answer-".repeat(6));
        std::fs::create_dir(&deep).unwrap();
        assert!(deep.join("t.sock").as_os_str().len() >= 104);
        let (called, _reports) = unbounded_channel();
        let refused = Server::start(
            &deep,
            Arc::new(Mailbox::default()),
            Limits::default(),
            called,
            passed(),
        );
        assert!(refused.is_err());
        assert!(!deep.join("t.sock").exists());

        // A folder as a run gets it is short enough, wherever the system keeps them.
        let (called, _reports) = unbounded_channel();
        let server = Server::start(
            dir.path(),
            Arc::new(Mailbox::default()),
            Limits::default(),
            called,
            passed(),
        );
        assert!(server.is_ok(), "{}", dir.path().display());
    }

    #[tokio::test]
    async fn getting_ready_tells_the_run_the_program_is_there() {
        let (session, _, mut reports) = session(40);
        for method in ["initialize", "tools/list"] {
            let asked = json!({ "jsonrpc": "2.0", "id": 1, "method": method });
            assert!(replied(&session, &asked).await["result"].is_object());
            assert!(matches!(reports.try_recv(), Ok(Called::Alive)), "{method}");
            assert!(reports.try_recv().is_err());
        }
        // A ping could go on for ever, and what the server doesn't answer is no sign of a run.
        for method in ["ping", "server/discover"] {
            let asked = json!({ "jsonrpc": "2.0", "id": 2, "method": method });
            replied(&session, &asked).await;
            assert!(reports.try_recv().is_err(), "{method}");
        }
        let notified = r#"{"jsonrpc":"2.0","method":"tools/list"}"#;
        assert_eq!(answer(notified, &session).await, None);
        assert!(reports.try_recv().is_err());
    }

    #[tokio::test]
    async fn arguments_over_the_limit_are_refused_and_not_run() {
        let (session, mailbox, mut reports) = session(1);
        // `{"query":"` and `"}` are 12 bytes around the query.
        let query = |bytes: usize| json!({ "query": "r".repeat(bytes - 12) });
        assert_eq!(query(MAX_ARGUMENTS).to_string().len(), MAX_ARGUMENTS);

        for bytes in [MAX_ARGUMENTS + 1, 3 * MAX_ARGUMENTS] {
            let reply = replied(&session, &call(1, "search_mail", query(bytes))).await;
            assert_eq!(reply["result"]["isError"], json!(true), "{bytes}");
            assert_eq!(
                reply["result"]["content"][0]["text"],
                "That request was too long."
            );
            // The run is told a call wasn't taken, and gets none of its arguments.
            assert!(matches!(reports.try_recv(), Ok(Called::Unusable)));
            assert!(reports.try_recv().is_err());
        }
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 0, "a refused call ran");

        // The longest that may be is run, and is the run's first call: the refused ones
        // didn't count towards its limit.
        let reply = replied(&session, &call(2, "search_mail", query(MAX_ARGUMENTS))).await;
        assert_eq!(reply["result"]["isError"], json!(false));
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 1);
        let Ok(Called::Started { id, arguments, .. }) = reports.try_recv() else {
            panic!("the call's start wasn't reported");
        };
        assert_eq!(id, 1);
        assert_eq!(arguments.to_string().len(), MAX_ARGUMENTS);
    }

    #[tokio::test]
    async fn a_call_that_never_returns_is_given_up_on() {
        let limits = Limits {
            tool_limit: Duration::from_millis(100),
            ..Limits::default()
        };
        let (session, mailbox, mut reports) = faulty(limits);
        let search = call(1, "search_mail", json!({ "query": "renewal" }));
        let reply = tokio::time::timeout(PATIENCE, replied(&session, &search))
            .await
            .expect("a call that never returns is answered all the same");
        assert_eq!(reply["id"], 1);
        assert_eq!(
            reply["result"],
            json!({
                "content": [{ "type": "text", "text": "That took too long." }],
                "isError": true,
            })
        );

        assert!(matches!(
            reports.try_recv(),
            Ok(Called::Started { id: 1, .. })
        ));
        let Ok(Called::Finished {
            id,
            ok,
            summary,
            cut_short,
        }) = reports.try_recv()
        else {
            panic!("the call's end wasn't reported");
        };
        assert_eq!(
            (id, ok, summary.as_str(), cut_short),
            (1, false, "took too long", false)
        );
        assert!(reports.try_recv().is_err());

        // The search itself was stopped, and isn't left running with nobody to tell.
        until("the search to be stopped", || {
            mailbox.stopped.load(Ordering::SeqCst) == 1
        })
        .await;
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_tool_that_panics_is_answered_without_its_words() {
        let (session, mailbox, mut reports) = faulty(Limits::default());
        for (number, arguments) in [
            (1, json!({ "thread_id": FIGMA })),
            (2, json!({ "thread_id": FIGMA, "late": true })),
        ] {
            let read = call(number, "read_thread", arguments);
            let line = tokio::time::timeout(PATIENCE, answer(&read.to_string(), &session))
                .await
                .expect("a call whose tool panicked is answered in time")
                .expect("a call whose tool panicked is answered");
            for word in ["Maya", "renews", "Reply", "panic"] {
                assert!(!line.contains(word), "{word} is in the reply");
            }
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["id"], number);
            assert_eq!(
                reply["result"],
                json!({
                    "content": [{ "type": "text", "text": "That didn't work." }],
                    "isError": true,
                })
            );

            assert!(matches!(reports.try_recv(), Ok(Called::Started { .. })));
            let Ok(Called::Finished {
                id, ok, summary, ..
            }) = reports.try_recv()
            else {
                panic!("the call's end wasn't reported");
            };
            assert_eq!((id, ok, summary.as_str()), (number, false, "didn't work"));
            assert!(reports.try_recv().is_err());
        }
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 2);

        // And the server goes on answering.
        let list = json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" });
        assert!(replied(&session, &list).await["result"]["tools"].is_array());
    }

    #[tokio::test]
    async fn no_call_runs_before_the_run_has_checked_its_program() {
        let mailbox = Arc::new(Mailbox::default());
        let (called, mut reports) = unbounded_channel();
        let (checked, passed) = watch::channel(false);
        let session = Session::new(mailbox.clone(), Limits::default(), called, passed);

        let search = call(1, "search_mail", json!({ "query": "renewal" })).to_string();
        let asking = answer(&search, &session);
        tokio::pin!(asking);
        assert!(
            tokio::time::timeout(A_WHILE, &mut asking).await.is_err(),
            "a call was answered before the check"
        );
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 0);
        assert!(reports.try_recv().is_err(), "and the run heard of it");

        // The program can still get ready meanwhile.
        let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        assert!(replied(&session, &list).await["result"]["tools"].is_array());
        assert!(matches!(reports.try_recv(), Ok(Called::Alive)));

        checked.send_replace(true);
        let line = tokio::time::timeout(PATIENCE, asking)
            .await
            .expect("the call is answered once the check has passed")
            .expect("a reply");
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["result"]["content"][0]["text"], FOUND);
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 1);
        assert!(matches!(
            reports.try_recv(),
            Ok(Called::Started { id: 1, .. })
        ));

        // A run that ended without passing the check never runs a call.
        let (called, mut reports) = unbounded_channel();
        let (checked, passed) = watch::channel(false);
        let session = Session::new(mailbox.clone(), Limits::default(), called, passed);
        drop(checked);
        let reply = replied(
            &session,
            &call(3, "search_mail", json!({ "query": "renewal" })),
        )
        .await;
        assert_eq!(reply["result"]["isError"], json!(true));
        assert_ne!(reply["result"]["content"][0]["text"], FOUND);
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 1);
        assert!(reports.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_connection_has_eight_answers_under_way_at_most() {
        let dir = crate::run::folder().unwrap();
        let mailbox = Arc::new(Faulty::new());
        let (called, _reports) = unbounded_channel();
        let server = Server::start(
            dir.path(),
            mailbox.clone(),
            Limits::default(),
            called,
            passed(),
        )
        .unwrap();
        let mut client = BufReader::new(UnixStream::connect(server.socket()).await.unwrap());

        // Twelve searches that don't return, asked without reading a reply.
        for number in 1..=12u64 {
            let search = call(number, "search_mail", json!({ "query": "renewal" }));
            send(&mut client, &search.to_string()).await;
        }
        until("eight searches to be under way", || {
            mailbox.runs.load(Ordering::SeqCst) >= 8
        })
        .await;
        tokio::time::sleep(A_WHILE).await;
        assert_eq!(
            mailbox.runs.load(Ordering::SeqCst),
            8,
            "a ninth request was taken while eight were under way"
        );

        // The rest waited, and are answered once there is room.
        mailbox.go.add_permits(1);
        let mut answered = Vec::new();
        for _ in 0..12 {
            let reply = next(&mut client).await;
            assert_eq!(reply["result"]["isError"], json!(false));
            answered.push(reply["id"].as_u64().expect("the request's number"));
        }
        answered.sort_unstable();
        assert_eq!(answered, (1..=12).collect::<Vec<u64>>());
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 12);
    }
}
