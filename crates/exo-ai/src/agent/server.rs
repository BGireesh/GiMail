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
use tokio::task::{AbortHandle, JoinSet};

use super::{ToolResult, Tools};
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
}

/// What every connection of one run shares: the tools, the limit and the count of calls.
pub(crate) struct Session {
    /// The tools the run may call.
    tools: Arc<dyn Tools>,
    /// How many calls are run. A later one is refused.
    limit: u64,
    /// How many calls were asked for so far, the refused ones too.
    calls: AtomicU64,
    /// Where each call is reported.
    called: UnboundedSender<Called>,
}

impl Session {
    /// A run's session, with no call made yet.
    pub(crate) fn new(
        tools: Arc<dyn Tools>,
        limit: usize,
        called: UnboundedSender<Called>,
    ) -> Session {
        Session {
            tools,
            limit: u64::try_from(limit).unwrap_or(u64::MAX),
            calls: AtomicU64::new(0),
            called,
        }
    }

    /// Answers a `tools/call` with `params`: the result to send back, or why the call is not
    /// one the server can take. A call within the limit is run and reported as it starts and as
    /// it ends. One past the limit is reported as refused and not run.
    async fn call(&self, params: Option<&Value>) -> Result<Value, &'static str> {
        let field = |name: &'static str| params.and_then(|params| params.get(name));
        let Some(name) = field("name").and_then(Value::as_str) else {
            return Err("A tool call needs the tool's name");
        };
        if !self.tools.specs().iter().any(|spec| spec.name == name) {
            return Err("Unknown tool");
        }
        let arguments = match field("arguments") {
            Some(arguments) if !arguments.is_null() => arguments.clone(),
            _ => json!({}),
        };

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
        let result = self.tools.call(name, arguments).await;
        running.finished(&result);
        Ok(content(&result.text, result.is_error))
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
    /// `limit` calls are run and the later ones refused, and each is reported to `called`. Call
    /// this inside a tokio runtime: the server's tasks run there.
    ///
    /// # Errors
    /// When the socket's path is too long for a Unix socket (104 bytes or more on macOS) or
    /// isn't UTF-8, which the relay command's arguments must be, and when the socket can't be
    /// listened on.
    pub(crate) fn start(
        dir: &Path,
        tools: Arc<dyn Tools>,
        limit: usize,
        called: UnboundedSender<Called>,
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
        let session = Arc::new(Session::new(tools, limit, called));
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
/// line over [`MAX_LINE`] ends the connection.
async fn serve(connection: UnixStream, session: Arc<Session>) {
    let (reading, writing) = connection.into_split();
    let writing = Arc::new(tokio::sync::Mutex::new(writing));
    let mut reading = BufReader::new(reading);
    let most = u64::try_from(MAX_LINE)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut answering = JoinSet::new();
    loop {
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
        "initialize" => initialized(params),
        "ping" => json!({}),
        "tools/list" => listed(session.tools.as_ref()),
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

    /// A session over a fake mailbox that runs `limit` calls, the mailbox, and what the session
    /// reports.
    fn session(limit: usize) -> (Session, Arc<Mailbox>, UnboundedReceiver<Called>) {
        let mailbox = Arc::new(Mailbox::default());
        let (called, reports) = unbounded_channel();
        (
            Session::new(mailbox.clone(), limit, called),
            mailbox,
            reports,
        )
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
        }
        assert_eq!(mailbox.runs.load(Ordering::SeqCst), 0);
        assert!(
            reports.try_recv().is_err(),
            "nothing ran, so nothing is told"
        );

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
                Called::Refused => panic!("a call within the limit was refused"),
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
        let server = Server::start(dir.path(), mailbox.clone(), 40, called).unwrap();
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
        let refused = Server::start(&deep, Arc::new(Mailbox::default()), 40, called);
        assert!(refused.is_err());
        assert!(!deep.join("t.sock").exists());

        // A folder as a run gets it is short enough, wherever the system keeps them.
        let (called, _reports) = unbounded_channel();
        let server = Server::start(dir.path(), Arc::new(Mailbox::default()), 40, called);
        assert!(server.is_ok(), "{}", dir.path().display());
    }
}
