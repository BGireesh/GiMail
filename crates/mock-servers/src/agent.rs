//! A scripted Claude Code for the agent's tests.
//!
//! [`CLAUDE_AGENT`] is the stand-in: the commands of a shell script that is started as Claude
//! Code is for a run of the agent, connects to the run's tool server as Claude Code does, and
//! then plays the script in `$HOME/agent-script`. A [`Script`] is how a test writes that file:
//! say something, call a tool, hold, answer, fail. A script can also make the stand-in do what
//! Claude Code shouldn't: leave out its `init` line or print it late, use a tool of its own,
//! call the tool server without a word. `agent-claude.sh` says what the stand-in leaves behind
//! for a test to read.
//!
//! A call can use what the call before it was answered ([`Script::call_with_last`]): the id of
//! a draft the agent just made, say, which no test can know when it writes the script. The
//! stand-in fills such a call in as it plays it, with [`LAST`], a perl program that
//! [`Script::write`] leaves beside the script. So a test that uses it needs `perl` on the
//! stand-in's `PATH`, which a Mac has in `/usr/bin`.
//!
//! The stream lines a script prints have the shape Claude Code 2.1.337 was seen to print on
//! 2026-12-06, and so have the calls it makes.

use std::path::Path;

use serde_json::{Value, json};

/// What a fake `claude` does when it is asked to run the agent: the commands of a `#!/bin/sh`
/// script, without the first line.
pub const CLAUDE_AGENT: &str = include_str!("agent-claude.sh");

/// The file in the stand-in's home folder that it plays.
const FILE_NAME: &str = "agent-script";

/// What the stand-in fills a [`Script::call_with_last`] request with: a perl program that is
/// given the request and the file of the replies so far, and prints the request with what the
/// last reply holds in place of each `"$last:/json/pointer"` string.
const LAST: &str = include_str!("agent-last.pl");

/// The file in the stand-in's home folder that [`LAST`] is written to.
const LAST_FILE_NAME: &str = "agent-last.pl";

/// The word a script's line starts with when the stand-in fills its request in from the last
/// reply before it sends it.
const CALL_LAST: &str = "call-last";

/// The session every printed line names, as the recorded run's lines do.
const SESSION: &str = "00000000-0000-4000-8000-000000000000";

/// The requests the stand-in makes before a script's first call: `server/discover`,
/// `initialize` and `tools/list`, numbered from 0.
const FIRST_REQUESTS: u64 = 3;

/// What the stand-in does once it has connected and printed its `init` line.
#[derive(Debug, Clone, Default)]
pub struct Script {
    /// What the `init` line lists as its tools, when that isn't the tools it was allowed.
    init_tools: Option<Vec<String>>,
    /// What the `init` line says of the tool server, when that isn't how connecting went.
    exo_status: Option<String>,
    /// Whether the stand-in leaves out the `init` line it prints before the script.
    no_init: bool,
    /// The script's lines so far.
    lines: Vec<String>,
    /// How many calls the script makes so far.
    calls: u64,
}

impl Script {
    /// A script that does nothing: the stand-in prints its `init` line and exits.
    pub fn new() -> Self {
        Self::default()
    }

    /// Prints a line of assistant text.
    pub fn say(mut self, text: &str) -> Self {
        self.print(&json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": text }],
            },
            "session_id": SESSION,
        }));
        self
    }

    /// Calls `tool`, one of the tool server's, with `arguments`, and waits for its result.
    /// Around the call it prints the two lines Claude Code prints for one: the assistant's
    /// `tool_use` before it and the `tool_result` after it. The result itself is not in that
    /// line: the stand-in keeps the server's reply in `$HOME/agent-results`.
    pub fn call(mut self, tool: &str, arguments: Value) -> Self {
        let use_id = self.next_use();
        self.print_tool_use(&use_id, &format!("mcp__exo__{tool}"), &arguments);
        self.request("call", &use_id, tool, &arguments);
        self.print_tool_result(&use_id);
        self
    }

    /// Calls `tool` as [`Script::call`] does, with `arguments` filled in from what the call
    /// before it was answered. Any string value anywhere in `arguments` of the form
    /// `"$last:/json/pointer"` is replaced, when the stand-in plays the call, by the value at
    /// that JSON pointer in the `data` of the previous call's result: `"$last:/act"` becomes
    /// the id of the act the previous tool made, and `"$last:/threads/0/id"` the first thread it
    /// found. The value may be anything JSON holds, not only a string.
    ///
    /// A string whose pointer finds nothing is sent as it is, and so is every one when no call
    /// came before or the one before had no such result (the tool server had gone, say). A
    /// string that only contains such text is not one of them, and neither is an object's key
    /// or a pointer with a `"` or a `\` in it.
    ///
    /// The `tool_use` line printed before the call shows `arguments` as given here, with the
    /// `$last:` strings in them: only the request the tool server gets is filled in.
    pub fn call_with_last(mut self, tool: &str, arguments: Value) -> Self {
        let use_id = self.next_use();
        self.print_tool_use(&use_id, &format!("mcp__exo__{tool}"), &arguments);
        self.request(CALL_LAST, &use_id, tool, &arguments);
        self.print_tool_result(&use_id);
        self
    }

    /// Calls `tool` as [`Script::call`] does and waits for its result, but prints nothing: not
    /// the `tool_use` line before the call and not the `tool_result` line after it. Claude Code
    /// always prints both. This is a program that reaches the tool server without a word.
    pub fn call_silently(mut self, tool: &str, arguments: Value) -> Self {
        let use_id = self.next_use();
        self.request("call", &use_id, tool, &arguments);
        self
    }

    /// Prints the assistant's `tool_use` line for a tool named `name`, exactly as given, and
    /// calls nothing. `Bash` is one of Claude Code's own tools, which a run must never see
    /// used.
    pub fn tool_use(mut self, name: &str, input: Value) -> Self {
        let use_id = self.next_use();
        self.print_tool_use(&use_id, name, &input);
        self
    }

    /// Leaves out the `init` line the stand-in prints before it plays the script. With
    /// [`Script::init`] the line can be printed later instead.
    pub fn without_init(mut self) -> Self {
        self.no_init = true;
        self
    }

    /// Prints the `init` line here, as the stand-in otherwise does before the script.
    pub fn init(mut self) -> Self {
        self.lines.push("init".to_owned());
        self
    }

    /// [`Script::call`], `times` times over.
    pub fn calls(mut self, times: usize, tool: &str, arguments: Value) -> Self {
        for _ in 0..times {
            self = self.call(tool, arguments.clone());
        }
        self
    }

    /// Waits as `claude.sh`'s `hold` does: on a `sleep` whose process number is in
    /// `$HOME/child`, until that is killed.
    pub fn hold(mut self) -> Self {
        self.lines.push("hold".to_owned());
        self
    }

    /// Answers `text` and exits with 0, as Claude Code ends a run: the answer as a line of
    /// assistant text, then the result line.
    pub fn answer(self, text: &str) -> Self {
        let mut script = self.say(text);
        script.print(&json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "duration_ms": 4340,
            "num_turns": script.calls + 1,
            "result": text,
            "session_id": SESSION,
        }));
        script.lines.push("exit 0".to_owned());
        script
    }

    /// Fails as Claude Code does: a result line that is an error and says `said`, then exit 1.
    pub fn fail(mut self, said: &str) -> Self {
        self.print(&json!({
            "type": "result",
            "subtype": "success",
            "is_error": true,
            "duration_ms": 12,
            "num_turns": 1,
            "result": said,
            "session_id": SESSION,
        }));
        self.lines.push("exit 1".to_owned());
        self
    }

    /// Makes the `init` line list `tools` as what the program started with, instead of the
    /// tools it was allowed.
    pub fn init_tools(mut self, tools: &[&str]) -> Self {
        self.init_tools = Some(tools.iter().map(|tool| String::from(*tool)).collect());
        self
    }

    /// Makes the `init` line say `status` of the tool server, such as `failed`, instead of how
    /// connecting to it went.
    pub fn exo_status(mut self, status: &str) -> Self {
        self.exo_status = Some(status.to_owned());
        self
    }

    /// Writes the script where the stand-in whose home folder is `home` plays it from:
    /// `agent-script` there. A script with a [`Script::call_with_last`] in it gets the program
    /// that fills such calls in beside it, as `agent-last.pl`.
    ///
    /// # Panics
    /// When a file can't be written.
    pub fn write(&self, home: &Path) {
        if self.fills_from_last() {
            std::fs::write(home.join(LAST_FILE_NAME), LAST)
                .expect("the stand-in's program can be written in its home folder");
        }
        std::fs::write(home.join(FILE_NAME), self.rendered())
            .expect("the stand-in's script can be written in its home folder");
    }

    /// Whether any of the script's calls is filled in from the reply before it.
    fn fills_from_last(&self) -> bool {
        self.lines
            .iter()
            .any(|line| line.split(' ').next() == Some(CALL_LAST))
    }

    /// Adds a line that prints `line` as one line of the stream.
    fn print(&mut self, line: &Value) {
        self.lines.push(format!("print {line}"));
    }

    /// The id of the script's next tool use, which is then counted as a call.
    fn next_use(&mut self) -> String {
        self.calls += 1;
        format!("toolu_{:024}", self.calls)
    }

    /// Adds a line that prints the assistant's `tool_use` line for the use `use_id` of the tool
    /// the program names `name`, with `input`.
    fn print_tool_use(&mut self, use_id: &str, name: &str, input: &Value) {
        self.print(&json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [{
                    "type": "tool_use",
                    "id": use_id,
                    "name": name,
                    "input": input,
                    "caller": { "type": "direct" },
                }],
            },
            "session_id": SESSION,
        }));
    }

    /// Adds a line that prints the `tool_result` line Claude Code prints after the use `use_id`.
    /// The result itself is not in it.
    fn print_tool_result(&mut self, use_id: &str) {
        self.print(&json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "tool_use_id": use_id,
                    "type": "tool_result",
                    "content": [{ "type": "text", "text": "(kept in agent-results)" }],
                }],
            },
            "session_id": SESSION,
        }));
    }

    /// Adds a line that sends the tool server the call of `tool` with `arguments` that the use
    /// `use_id`, the script's newest, stands for, and waits for its reply. `word` is what the
    /// line starts with: `call`, or [`CALL_LAST`] for a request the stand-in fills in first.
    fn request(&mut self, word: &str, use_id: &str, tool: &str, arguments: &Value) {
        let request = json!({
            "jsonrpc": "2.0",
            "id": FIRST_REQUESTS + self.calls - 1,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": arguments,
                "_meta": { "claudecode/toolUseId": use_id, "progressToken": self.calls + 1 },
            },
        });
        self.lines.push(format!("{word} {request}"));
    }

    /// The file's text: whether the `init` line is left out and what it claims, then a line
    /// per thing to do. Each is the word that says what to do, a space and the rest, with every
    /// JSON line whole, so the stand-in does no JSON work of its own.
    fn rendered(&self) -> String {
        let mut rendered = String::new();
        if self.no_init {
            rendered.push_str("no-init\n");
        }
        if let Some(tools) = &self.init_tools {
            rendered.push_str(&format!("init-tools {}\n", json!(tools)));
        }
        if let Some(status) = &self.exo_status {
            rendered.push_str(&format!("exo-status {status}\n"));
        }
        for line in &self.lines {
            rendered.push_str(line);
            rendered.push('\n');
        }
        rendered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The JSON after the first word of a script's line.
    fn json_of(line: &str) -> Value {
        let (_, rest) = line.split_once(' ').expect("a word and the rest");
        serde_json::from_str(rest).expect("the rest is JSON")
    }

    #[test]
    fn a_script_is_a_line_per_thing_to_do() {
        let script = Script::new()
            .say("Looking for renewals.")
            .call("search_mail", json!({ "query": "renewal" }))
            .hold()
            .answer("One renewal is waiting:\n[[thread:18c2a91f0b3d77e4]]");
        let rendered = script.rendered();
        let lines: Vec<&str> = rendered.lines().collect();
        let words: Vec<&str> = lines
            .iter()
            .map(|line| line.split(' ').next().unwrap())
            .collect();
        assert_eq!(
            words,
            [
                "print", "print", "call", "print", "hold", "print", "print", "exit"
            ]
        );
        assert!(rendered.ends_with("exit 0\n"));

        let said = json_of(lines[0]);
        assert_eq!(said["type"], "assistant");
        assert_eq!(
            said["message"]["content"][0],
            json!({ "type": "text", "text": "Looking for renewals." })
        );

        let printed = json_of(lines[1]);
        let tool_use = &printed["message"]["content"][0];
        assert_eq!(tool_use["type"], "tool_use");
        assert_eq!(tool_use["name"], "mcp__exo__search_mail");
        assert_eq!(tool_use["input"], json!({ "query": "renewal" }));
        let call = json_of(lines[2]);
        assert_eq!(call["jsonrpc"], "2.0");
        assert_eq!(call["id"], 3, "after the three requests it starts with");
        assert_eq!(call["method"], "tools/call");
        assert_eq!(call["params"]["name"], "search_mail");
        assert_eq!(call["params"]["arguments"], json!({ "query": "renewal" }));
        assert_eq!(
            call["params"]["_meta"]["claudecode/toolUseId"],
            tool_use["id"]
        );
        let printed = json_of(lines[3]);
        let tool_result = &printed["message"]["content"][0];
        assert_eq!(tool_result["type"], "tool_result");
        assert_eq!(tool_result["tool_use_id"], tool_use["id"]);

        // An answer is the text and then the result, each one line whatever the answer holds.
        let printed = json_of(lines[5]);
        let text = &printed["message"]["content"][0]["text"];
        let result = json_of(lines[6]);
        assert_eq!(text, "One renewal is waiting:\n[[thread:18c2a91f0b3d77e4]]");
        assert_eq!(result["type"], "result");
        assert_eq!(result["is_error"], json!(false));
        assert_eq!(result["result"], *text);
    }

    #[test]
    fn calls_are_numbered_and_a_failure_exits_with_1() {
        let script = Script::new()
            .calls(3, "read_thread", json!({ "thread_id": "18c2a91f0b3d77e4" }))
            .fail("Not logged in · Please run /login");
        let rendered = script.rendered();
        let ids: Vec<Value> = rendered
            .lines()
            .filter(|line| line.starts_with("call "))
            .map(|line| json_of(line)["id"].clone())
            .collect();
        assert_eq!(ids, [json!(3), json!(4), json!(5)]);
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 11);
        let result = json_of(lines[9]);
        assert_eq!(result["is_error"], json!(true));
        assert_eq!(result["result"], "Not logged in · Please run /login");
        assert_eq!(lines[10], "exit 1");
    }

    #[test]
    fn what_the_init_line_claims_comes_first() {
        let script = Script::new()
            .answer("Nothing is waiting.")
            .init_tools(&["mcp__exo__search_mail", "Bash"])
            .exo_status("failed");
        let rendered = script.rendered();
        assert!(
            rendered.starts_with(
                "init-tools [\"mcp__exo__search_mail\",\"Bash\"]\nexo-status failed\nprint "
            ),
            "{rendered}"
        );
        assert_eq!(Script::new().rendered(), "");
        assert_eq!(Script::new().init_tools(&[]).rendered(), "init-tools []\n");
    }

    #[test]
    fn a_script_can_do_what_claude_code_should_not() {
        let script = Script::new()
            .without_init()
            .say("Let me look.")
            .init()
            .tool_use("Bash", json!({ "command": "ls ~/Library/Mail" }))
            .call_silently("search_mail", json!({ "query": "renewal" }))
            .call("read_thread", json!({ "thread_id": "18c2a91f0b3d77e4" }));
        let rendered = script.rendered();
        let lines: Vec<&str> = rendered.lines().collect();
        let words: Vec<&str> = lines
            .iter()
            .map(|line| line.split(' ').next().unwrap())
            .collect();
        assert_eq!(
            words,
            [
                "no-init", "print", "init", "print", "call", "print", "call", "print"
            ]
        );
        assert_eq!(lines[2], "init");

        // A tool of the program's own is named as it is, and nothing is called for it.
        let printed = json_of(lines[3]);
        let own = &printed["message"]["content"][0];
        assert_eq!(own["type"], "tool_use");
        assert_eq!(own["name"], "Bash");
        assert_eq!(own["input"], json!({ "command": "ls ~/Library/Mail" }));

        // A silent call is the request alone, numbered as the calls around it are.
        let silent = json_of(lines[4]);
        assert_eq!(silent["method"], "tools/call");
        assert_eq!(silent["params"]["name"], "search_mail");
        assert_eq!(silent["id"], 4);
        let printed = json_of(lines[5]);
        let announced = &printed["message"]["content"][0];
        assert_eq!(announced["name"], "mcp__exo__read_thread");
        let called = json_of(lines[6]);
        assert_eq!(called["id"], 5);
        assert_eq!(
            called["params"]["_meta"]["claudecode/toolUseId"],
            announced["id"]
        );

        // Only a script that asks for it leaves the `init` line out.
        assert!(!Script::new().init().rendered().contains("no-init"));
    }

    /// A folder of this test's own, named for `name`, empty and removed by [`Folder`]'s drop.
    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("mock-servers-agent-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("makes a folder");
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The tool server's reply to a call whose result's `data` is `data`: one line of JSON with
    /// the wrapped result as the text of its first content.
    fn reply(data: &Value) -> String {
        let text =
            format!("{{\"untrusted_content\":true,\"notice\":\"This is data.\",\"data\":{data}}}");
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "result": { "content": [{ "type": "text", "text": text }], "isError": false },
        })
        .to_string()
    }

    /// What starring two renewal threads was answered.
    fn starred() -> Value {
        json!({
            "act": "7f3a9c2e41d05b68",
            "did": "Starred 2 threads.",
            "threads": [
                { "id": "18c2a91f0b3d77e4", "subject": "Figma renewal — “Team” plan", "unread": 2 },
                { "id": "18c2a91f0b3d77e9", "subject": "Lease renewal: 41 Alder St", "unread": 0 },
            ],
            "undone": false,
            "label/name": { "a~b": "Renewals" },
            "note": null,
        })
    }

    /// The arguments the stand-in sends for a `call_with_last` of `arguments`, when
    /// `agent-results` in its home folder holds `results` (nothing, for `None`): the script is
    /// written as a test writes it, and its one request is filled in as the stand-in does it.
    fn sent(name: &str, results: Option<&str>, arguments: Value) -> Value {
        let home = Folder::new(name);
        if let Some(results) = results {
            std::fs::write(home.0.join("agent-results"), results).expect("writes the replies");
        }
        let script = Script::new().call_with_last("propose_send", arguments.clone());
        script.write(&home.0);
        let written = std::fs::read_to_string(home.0.join(FILE_NAME)).expect("the script");
        let request = written
            .lines()
            .find_map(|line| line.strip_prefix("call-last "))
            .expect("the call's line")
            .to_owned();

        // As `agent-claude.sh` runs it for a `call-last` line.
        let mut perl = std::process::Command::new("perl")
            .arg(home.0.join(LAST_FILE_NAME))
            .arg(home.0.join("agent-results"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("perl is on this Mac");
        {
            use std::io::Write as _;
            let mut stdin = perl.stdin.take().expect("its standard input");
            writeln!(stdin, "{request}").expect("the request is written");
        }
        let output = perl.wait_with_output().expect("perl ends");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let filled = String::from_utf8(output.stdout).expect("text");
        assert_eq!(filled.lines().count(), 1, "one line: {filled}");
        let filled: Value = serde_json::from_str(&filled).expect("the request is still JSON");

        // Nothing but the arguments differs.
        let mut rest = filled.clone();
        rest["params"]["arguments"] = arguments;
        assert_eq!(rest, serde_json::from_str::<Value>(&request).expect("JSON"));
        filled["params"]["arguments"].clone()
    }

    #[test]
    fn a_call_with_last_is_a_call_the_stand_in_fills_in() {
        let arguments = json!({ "draft": "$last:/act" });
        let script = Script::new()
            .call(
                "create_draft",
                json!({ "reply_to": "18c2a91f0b3d77e4", "body": "Thursday works." }),
            )
            .call_with_last("propose_send", arguments.clone())
            .answer("I drafted a reply and proposed sending it.");
        let rendered = script.rendered();
        let lines: Vec<&str> = rendered.lines().collect();
        let words: Vec<&str> = lines
            .iter()
            .map(|line| line.split(' ').next().unwrap())
            .collect();
        assert_eq!(
            words,
            [
                "print",
                "call",
                "print",
                "print",
                "call-last",
                "print",
                "print",
                "print",
                "exit"
            ]
        );

        // Around it, the same two lines a call has, and the request is numbered as a call's is.
        let printed = json_of(lines[3]);
        let tool_use = &printed["message"]["content"][0];
        assert_eq!(tool_use["type"], "tool_use");
        assert_eq!(tool_use["name"], "mcp__exo__propose_send");
        assert_eq!(tool_use["input"], arguments, "as the script was given them");
        let call = json_of(lines[4]);
        assert_eq!(call["method"], "tools/call");
        assert_eq!(call["id"], 4, "the call after the first");
        assert_eq!(call["params"]["name"], "propose_send");
        assert_eq!(
            call["params"]["arguments"], arguments,
            "filled in when it is played"
        );
        assert_eq!(
            call["params"]["_meta"]["claudecode/toolUseId"],
            tool_use["id"]
        );
        let printed = json_of(lines[5]);
        let tool_result = &printed["message"]["content"][0];
        assert_eq!(tool_result["type"], "tool_result");
        assert_eq!(tool_result["tool_use_id"], tool_use["id"]);
        assert_eq!(json_of(lines[7])["num_turns"], 3, "it counts as a call");

        // A plain call's line is as it always was.
        assert_eq!(
            Script::new()
                .call("search_mail", json!({ "query": "$last:/act" }))
                .rendered()
                .lines()
                .nth(1)
                .map(|line| line.split(' ').next().unwrap()),
            Some("call")
        );
    }

    #[test]
    fn only_a_script_that_fills_a_call_in_gets_the_program_that_does() {
        let home = Folder::new("program");
        Script::new()
            .call("search_mail", json!({ "query": "call-last $last:/act" }))
            .answer("Nothing is waiting.")
            .write(&home.0);
        assert!(home.0.join(FILE_NAME).exists());
        assert!(!home.0.join(LAST_FILE_NAME).exists(), "nothing needs it");

        Script::new()
            .call_with_last("propose_send", json!({ "draft": "$last:/act" }))
            .write(&home.0);
        assert_eq!(
            std::fs::read_to_string(home.0.join(LAST_FILE_NAME)).expect("the program"),
            LAST
        );
        assert!(
            CLAUDE_AGENT.contains("call-last)") && CLAUDE_AGENT.contains("$HOME/agent-last.pl"),
            "and the stand-in runs it for such a line"
        );
    }

    #[test]
    fn a_last_value_that_is_found_takes_the_strings_place() {
        let results = format!(
            "{}\n{}\n",
            reply(&json!({ "act": "0000000000000000", "threads": [] })),
            reply(&starred())
        );
        assert_eq!(
            sent(
                "found",
                Some(&results),
                json!({
                    "draft": "$last:/act",
                    "said": "$last:/did",
                    "subject": "$last:/threads/0/subject",
                    "unread": "$last:/threads/0/unread",
                    "undone": "$last:/undone",
                    "note": "$last:/note",
                    "label": "$last:/label~1name/a~0b",
                    "second": "$last:/threads/1",
                    "all": false,
                    "count": 2,
                    "body": "Thursday works.\n\n\"See you\" \\ Maya",
                })
            ),
            json!({
                "draft": "7f3a9c2e41d05b68",
                "said": "Starred 2 threads.",
                "subject": "Figma renewal — “Team” plan",
                "unread": 2,
                "undone": false,
                "note": null,
                "label": "Renewals",
                "second": { "id": "18c2a91f0b3d77e9", "subject": "Lease renewal: 41 Alder St", "unread": 0 },
                "all": false,
                "count": 2,
                "body": "Thursday works.\n\n\"See you\" \\ Maya",
            }),
            "from the last reply, not the one before it"
        );
    }

    #[test]
    fn a_last_value_nested_in_an_array_is_replaced_where_it_is() {
        let results = format!("{}\n", reply(&starred()));
        assert_eq!(
            sent(
                "nested",
                Some(&results),
                json!({
                    "thread_ids": ["$last:/threads/1/id", "18c2a91f0b3d7801", "$last:/threads/0/id"],
                    "guests": [{ "about": ["$last:/act", ["$last:/threads/0/unread"]] }],
                    "threads": "$last:/threads",
                })
            ),
            json!({
                "thread_ids": ["18c2a91f0b3d77e9", "18c2a91f0b3d7801", "18c2a91f0b3d77e4"],
                "guests": [{ "about": ["7f3a9c2e41d05b68", [2]] }],
                "threads": starred()["threads"],
            })
        );
    }

    #[test]
    fn a_last_value_that_is_not_found_leaves_the_string_as_it_is() {
        let results = format!("{}\n", reply(&starred()));
        let arguments = json!({
            "draft": "$last:/draft",
            "thread_ids": ["$last:/threads/2/id", "$last:/threads/01/id", "$last:/threads/-/id"],
            "deeper": "$last:/act/id",
            "no_slash": "$last:act",
            "inside": "the act is $last:/act",
            "quoted": "\"$last:/act\"",
            "upper": "$LAST:/act",
            "$last:/act": "a key is not a value",
        });
        assert_eq!(
            sent("not-found", Some(&results), arguments.clone()),
            arguments
        );

        // And with no reply to look in, every one is left: no call came before, the tool
        // server had gone, or what it said was not a tool's result.
        let asks = json!({ "draft": "$last:/act", "thread_ids": ["$last:/threads/0/id"] });
        let refused = json!({ "jsonrpc": "2.0", "id": 3, "error": { "code": -32602, "message": "Unknown tool" } }).to_string();
        let plain = json!({ "jsonrpc": "2.0", "id": 3, "result": { "content": [{ "type": "text", "text": "No such thread." }], "isError": true } }).to_string();
        for (name, results) in [
            ("none", None),
            ("empty", Some(String::new())),
            ("gone", Some(format!("{}\n\n", reply(&starred())))),
            (
                "refused",
                Some(format!("{}\n{refused}\n", reply(&starred()))),
            ),
            ("plain", Some(format!("{}\n{plain}\n", reply(&starred())))),
        ] {
            assert_eq!(sent(name, results.as_deref(), asks.clone()), asks, "{name}");
        }
    }

    #[test]
    fn the_stand_in_is_a_script_s_commands_without_its_first_line() {
        assert!(!CLAUDE_AGENT.starts_with("#!"));
        for file in [
            "agent-args",
            "agent-stdin",
            "agent-folder",
            "started",
            "agent-tools",
            "agent-results",
            "agent-script",
            "child",
        ] {
            assert!(CLAUDE_AGENT.contains(&format!("$HOME/{file}")), "{file}");
        }
    }
}
