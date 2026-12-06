//! `Ai::run` against a scripted Claude Code (`mock-servers`' `CLAUDE_AGENT`) and a fake mailbox's
//! tools. The stand-in is started with the real command line, connects to the run's real tool
//! server through `/usr/bin/nc`, and plays what a test scripted. No test starts the real `claude`.

mod fakes;

use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use exo_ai::agent::{
    self, Calling, Done, Limits, Message, Role, Run, Step, Steps, ToolResult, ToolSpec, Tools,
};
use exo_ai::ai::{Ai, Config};
use exo_ai::api::Endpoints;
use exo_ai::key::MemoryKeys;
use exo_ai::tools::NO_ANSWER;
use exo_ai::{AiError, Choice, Provider, Request, Saved, Tool};
use mock_servers::agent::{CLAUDE_AGENT, Script};
use serde_json::{Value, json};

const CLAUDE: Choice = Choice::Tool(Tool::Claude);
const CODEX: Choice = Choice::Tool(Tool::Codex);

/// A time limit no test should reach unless it sets a shorter one.
const LONG: Duration = Duration::from_secs(120);

/// How long a test waits to see that something does not happen.
const A_WHILE: Duration = Duration::from_millis(300);

/// How long a run may be quiet in the tests that wait for that. A busy machine can take a good
/// part of a second to start the stand-in's shell and the programs it runs before it connects,
/// and none of that may look like quiet.
const QUIET: Duration = Duration::from_secs(3);

/// What the app's instructions are like: fixed wording with nothing of the user's.
const INSTRUCTIONS: &str =
    "You answer questions about one mailbox, using only the tools you are given.";

/// What is known for a run.
const CONTEXT: &str = "Today is Sunday 2026-12-06. The account is maya@brightmoor.co.";

/// What the user asks.
const QUESTION: &str = "are there renewal emails I haven't responded to?";

/// The thread in the fake mailbox that is waiting for an answer.
const FIGMA: &str = "18c2a91f0b3d77e4";

/// What the scripted Claude Code answers.
const ANSWER: &str = "One renewal is waiting: [[thread:18c2a91f0b3d77e4]]";

/// What `search_mail` finds in the fake mailbox.
const FOUND: &str = r#"{"threads":[{"id":"18c2a91f0b3d77e4","from":"Figma <billing@figma.com>","subject":"Your plan renews Dec 14","date":"2026-11-30","answered":false,"cite":"[[thread:18c2a91f0b3d77e4]]"},{"id":"18c3b07d5e1a9c42","from":"Datadog <renewals@datadoghq.com>","subject":"Renewal quote attached","date":"2026-12-02","answered":true,"cite":"[[thread:18c3b07d5e1a9c42]]"}],"more":false}"#;

/// What `read_thread` reads of [`FIGMA`].
const LETTER: &str = "From: Figma <billing@figma.com>\nSubject: Your plan renews Dec 14\n\nHi Maya,\nYour Professional plan renews on Dec 14 for $180.";

/// `Ai::stop` kills every tool this process has running. Under a test runner that runs the
/// tests of one file as threads of one program, the test that stops takes this alone and every
/// other test shares it.
static TURN: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

/// What the fake `claude` does: it says it is signed in, answers a single request (`Ai::ask`)
/// with one line after noting it in `$HOME/asked`, and for a run of the agent, which is when it
/// is given `--mcp-config`, it is the scripted stand-in.
fn claude_body() -> String {
    format!(
        "if [ \"$1\" = auth ]; then\necho '{{\"loggedIn\":true}}'\nexit 0\nfi\n\
         case \" $* \" in\n*\" --mcp-config \"*) ;;\n*)\ncat > /dev/null\n\
         echo asked >> \"$HOME/asked\"\n\
         printf '{{\"is_error\":false,\"result\":\"He and I go.\"}}\\n'\nexit 0\n;;\nesac\n\
         {CLAUDE_AGENT}"
    )
}

/// A made-up Mac: a home folder with one search folder in it, and a state folder.
struct Mac(tempfile::TempDir);

impl Mac {
    /// A Mac with the fake `claude` on it and the stand-in's `script` in its home folder.
    fn with(script: &Script) -> Mac {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        let mac = Mac(root);
        fakes::tool(&mac.bin(), "claude", &claude_body());
        script.write(&mac.home());
        mac
    }

    fn home(&self) -> PathBuf {
        self.0.path().join("home")
    }

    /// The one folder searched for tools.
    fn bin(&self) -> PathBuf {
        self.home().join("bin")
    }

    fn state(&self) -> PathBuf {
        self.0.path().join("state")
    }

    /// A file the fakes write in their home folder.
    fn file(&self, name: &str) -> PathBuf {
        self.home().join(name)
    }

    /// What a fake wrote to the file `name`. Nothing when the file isn't there.
    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.file(name)).unwrap_or_default()
    }

    /// The `Ai` of this Mac with the switch on and `default` chosen. Call inside a test's
    /// runtime.
    fn on_with(&self, default: Choice) -> Ai {
        self.load(true, default)
    }

    /// The `Ai` of this Mac as an earlier launch left it: the switch `on` or off, and `default`
    /// chosen.
    fn load(&self, on: bool, default: Choice) -> Ai {
        Saved {
            on,
            default: Some(default),
            ..Saved::default()
        }
        .save(&self.state())
        .unwrap();
        Ai::load(Config {
            state: self.state(),
            home: self.home(),
            user: "maya".to_owned(),
            folders: vec![self.bin()],
            keys: Arc::new(MemoryKeys::default()),
            endpoints: Endpoints::mock("http://127.0.0.1:1"),
            runtime: tokio::runtime::Handle::current(),
            status_limit: LONG,
            ask_limit: LONG,
            changed: Arc::new(|| {}),
        })
    }

    /// The stand-in's process number, once it has started.
    async fn stand_in(&self) -> i32 {
        let file = self.file("started");
        fakes::wait_for("the stand-in to start", || fakes::pid_in(&file)).await
    }

    /// The `sleep` a stand-in that holds is waiting on, once it is.
    async fn held(&self) -> i32 {
        let file = self.file("child");
        fakes::wait_for("the stand-in to hold", || fakes::pid_in(&file)).await
    }

    /// The folder the stand-in runs in, which is the run's.
    fn run_folder(&self) -> PathBuf {
        let written = self.read("agent-folder");
        PathBuf::from(
            written
                .strip_suffix('\n')
                .expect("the stand-in wrote where it runs"),
        )
    }
}

/// Two tools over a fake mailbox with a Figma and a Datadog thread in it.
#[derive(Default)]
struct Mailbox {
    /// How many calls ran.
    calls: AtomicUsize,
    /// How long a call takes.
    takes: Duration,
    /// Whether a call never returns.
    stuck: bool,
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        let result = match name {
            "search_mail" if arguments["query"].is_string() => ToolResult {
                text: FOUND.to_owned(),
                is_error: false,
                summary: "2 threads".to_owned(),
                cut_short: false,
            },
            "read_thread" if arguments["thread_id"] == FIGMA => ToolResult {
                text: LETTER.to_owned(),
                is_error: false,
                summary: "1 message".to_owned(),
                cut_short: false,
            },
            _ => ToolResult {
                text: "There is no such thread.".to_owned(),
                is_error: true,
                summary: "not found".to_owned(),
                cut_short: false,
            },
        };
        let (takes, stuck) = (self.takes, self.stuck);
        Box::pin(async move {
            if stuck {
                std::future::pending::<()>().await;
            }
            tokio::time::sleep(takes).await;
            result
        })
    }
}

/// A run that asks `question` of `mailbox`, within `limits`.
fn asking(question: &str, mailbox: &Arc<Mailbox>, limits: Limits) -> Run {
    Run {
        instructions: INSTRUCTIONS.to_owned(),
        context: CONTEXT.to_owned(),
        messages: vec![Message {
            role: Role::User,
            text: question.to_owned(),
        }],
        tools: mailbox.clone(),
        limits,
    }
}

/// A run that asks [`QUESTION`] of a new fake mailbox, with the limits a run has in the app.
fn run() -> Run {
    asking(QUESTION, &Arc::new(Mailbox::default()), Limits::default())
}

/// The run's next step, which must come long before a test gives up. `None` once it has ended.
async fn next(steps: &mut Steps) -> Option<Step> {
    tokio::time::timeout(fakes::PATIENCE, steps.next())
        .await
        .expect("the run's next step came in time")
}

/// Every step the run still has, to its end.
async fn rest(steps: &mut Steps) -> Vec<Step> {
    let mut all = Vec::new();
    while let Some(step) = next(steps).await {
        all.push(step);
    }
    all
}

/// The step a run that failed for `why` ends with.
fn failed(why: &str) -> Step {
    Step::Failed(AiError::Failed(CLAUDE, why.to_owned()))
}

/// The lines a fake wrote to the file `name`.
fn lines(mac: &Mac, name: &str) -> Vec<String> {
    mac.read(name).lines().map(str::to_owned).collect()
}

/// Keeps every line logged in this test program.
struct Capture(Mutex<Vec<String>>);

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        let line = format!("{} {}", record.level(), record.args());
        self.0.lock().unwrap().push(line);
    }

    fn flush(&self) {}
}

static CAPTURE: Capture = Capture(Mutex::new(Vec::new()));

/// Starts keeping what is logged. Tests that run as threads of one program share what is kept,
/// so a test looks only for lines with something of its own in them.
fn keep_the_log() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        log::set_logger(&CAPTURE).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
}

fn logged() -> Vec<String> {
    CAPTURE.0.lock().unwrap().clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_calls_a_tool_and_answers() {
    let _turn = TURN.read().await;
    let script = Script::new()
        .call("search_mail", json!({ "query": "renewal" }))
        .answer(ANSWER);
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);
    let mailbox = Arc::new(Mailbox::default());

    let mut steps = ai.run(asking(QUESTION, &mailbox, Limits::default()));
    let steps = rest(&mut steps).await;
    assert_eq!(
        steps,
        [
            Step::Started(CLAUDE),
            Step::ToolStarted {
                id: 1,
                name: "search_mail".to_owned(),
                arguments: json!({ "query": "renewal" }),
            },
            Step::ToolFinished {
                id: 1,
                ok: true,
                summary: "2 threads".to_owned(),
                cut_short: false,
            },
            Step::Text(ANSWER.to_owned()),
            Step::Done(Done {
                text: ANSWER.to_owned(),
                hit_step_limit: false,
            }),
        ]
    );
    assert_eq!(mailbox.calls.load(Ordering::SeqCst), 1);

    // The stand-in was offered exactly the two tools, and got the search's result.
    let listed: Value = serde_json::from_str(&mac.read("agent-tools")).unwrap();
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("a list of tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(names, ["search_mail", "read_thread"]);
    let results = lines(&mac, "agent-results");
    assert_eq!(results.len(), 1);
    let result: Value = serde_json::from_str(&results[0]).unwrap();
    assert_eq!(result["result"]["content"][0]["text"], FOUND);
    assert_eq!(result["result"]["isError"], json!(false));

    // It was started with no tools but those, and the chat reached it on standard input only.
    let args = lines(&mac, "agent-args");
    for flag in [
        "--strict-mcp-config",
        "mcp.json",
        "stream-json",
        "mcp__exo__search_mail,mcp__exo__read_thread",
    ] {
        assert!(args.iter().any(|arg| arg == flag), "{flag} in {args:?}");
    }
    assert!(args.contains(&format!("--system-prompt={INSTRUCTIONS}")));
    let stdin = mac.read("agent-stdin");
    for word in [QUESTION, CONTEXT] {
        assert!(stdin.contains(word), "{word} isn't on standard input");
        assert!(args.iter().all(|arg| !arg.contains(word)), "{word}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn with_ai_off_a_run_starts_nothing() {
    let _turn = TURN.read().await;
    let mac = Mac::with(&Script::new().answer(ANSWER));
    let ai = mac.load(false, CLAUDE);
    let mailbox = Arc::new(Mailbox::default());

    let mut steps = ai.run(asking(QUESTION, &mailbox, Limits::default()));
    assert_eq!(rest(&mut steps).await, [Step::Failed(AiError::Off)]);

    tokio::time::sleep(A_WHILE).await;
    assert!(!mac.file("started").exists(), "a tool was started");
    assert_eq!(mailbox.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_goes_to_claude_only() {
    let _turn = TURN.read().await;
    let mac = Mac::with(&Script::new().answer(ANSWER));
    // Whatever this is started for, it leaves a mark.
    fakes::tool(&mac.bin(), "codex", "echo $$ >> \"$HOME/started\"");

    for default in [CODEX, Choice::Key(Provider::Anthropic)] {
        let ai = mac.on_with(default);
        let mut steps = ai.run(run());
        assert_eq!(
            rest(&mut steps).await,
            [Step::Failed(AiError::Failed(
                default,
                agent::NOT_YET.to_owned()
            ))]
        );
    }

    tokio::time::sleep(A_WHILE).await;
    assert!(!mac.file("started").exists(), "a tool was started");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blank_question_is_done_at_once_and_starts_nothing() {
    let _turn = TURN.read().await;
    let mac = Mac::with(&Script::new().answer(ANSWER));
    let ai = mac.on_with(CLAUDE);
    let mailbox = Arc::new(Mailbox::default());

    let mut steps = ai.run(asking(" \n\t", &mailbox, Limits::default()));
    assert_eq!(
        rest(&mut steps).await,
        [Step::Done(Done {
            text: String::new(),
            hit_step_limit: false,
        })]
    );
    tokio::time::sleep(A_WHILE).await;
    assert!(!mac.file("started").exists(), "a tool was started");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_starts_with_a_tool_of_its_own_is_killed() {
    let _turn = TURN.read().await;
    // Left alone, it would say something and then never end.
    let script = Script::new()
        .init_tools(&["mcp__exo__search_mail", "Bash"])
        .say("Let me look at your files.")
        .hold();
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);

    let mut steps = ai.run(run());
    assert_eq!(
        rest(&mut steps).await,
        [Step::Started(CLAUDE), failed(agent::EXTRA_TOOLS)],
        "the model had no turn"
    );
    fakes::gone(mac.stand_in().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_tool_server_did_not_connect_fails() {
    let _turn = TURN.read().await;
    let script = Script::new()
        .exo_status("failed")
        .say("I have no tools, but here is a guess.")
        .hold();
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);

    let mut steps = ai.run(run());
    assert_eq!(
        rest(&mut steps).await,
        [Step::Started(CLAUDE), failed(agent::NO_TOOL_SERVER)]
    );
    fakes::gone(mac.stand_in().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_step_limit_ends_a_run_that_keeps_calling() {
    let _turn = TURN.read().await;
    let script = Script::new()
        .calls(10, "search_mail", json!({ "query": "renewal" }))
        .answer(ANSWER);
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);
    let mailbox = Arc::new(Mailbox::default());
    let limits = Limits {
        tool_calls: 3,
        idle: LONG,
        ..Limits::default()
    };

    let mut steps = ai.run(asking(QUESTION, &mailbox, limits));
    let steps = rest(&mut steps).await;
    assert_eq!(steps.len(), 8, "{steps:?}");
    assert_eq!(steps[0], Step::Started(CLAUDE));
    for number in 1..=3u64 {
        let at = usize::try_from(number).unwrap() * 2;
        assert!(
            matches!(&steps[at - 1], Step::ToolStarted { id, .. } if *id == number),
            "{steps:?}"
        );
        assert!(
            matches!(&steps[at], Step::ToolFinished { id, ok: true, .. } if *id == number),
            "{steps:?}"
        );
    }
    // It never answered. What it is done with is what it wrote last, which is nothing.
    assert_eq!(
        steps[7],
        Step::Done(Done {
            text: String::new(),
            hit_step_limit: true,
        })
    );
    assert_eq!(
        mailbox.calls.load(Ordering::SeqCst),
        3,
        "a refused call ran"
    );
    fakes::gone(mac.stand_in().await).await;

    // The fourth call was answered, with what to do instead.
    let results = lines(&mac, "agent-results");
    assert!(results.len() >= 4, "{}", results.len());
    let refused: Value = serde_json::from_str(&results[3]).unwrap();
    assert_eq!(refused["result"]["isError"], json!(true));
    let told = refused["result"]["content"][0]["text"].as_str().unwrap();
    assert!(told.starts_with("Step limit reached."), "{told}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_after_a_refused_call_says_the_limit_was_hit() {
    let _turn = TURN.read().await;
    let script = Script::new()
        .calls(2, "search_mail", json!({ "query": "renewal" }))
        .answer(ANSWER);
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);
    let mailbox = Arc::new(Mailbox::default());
    let limits = Limits {
        tool_calls: 1,
        idle: LONG,
        ..Limits::default()
    };

    let mut steps = ai.run(asking(QUESTION, &mailbox, limits));
    let steps = rest(&mut steps).await;
    assert_eq!(
        steps.last(),
        Some(&Step::Done(Done {
            text: ANSWER.to_owned(),
            hit_step_limit: true,
        })),
        "{steps:?}"
    );
    assert_eq!(mailbox.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_goes_quiet_is_stopped() {
    let _turn = TURN.read().await;
    let mac = Mac::with(&Script::new().hold());
    let ai = mac.on_with(CLAUDE);
    let mailbox = Arc::new(Mailbox::default());
    let limits = Limits {
        idle: QUIET,
        ..Limits::default()
    };

    let mut steps = ai.run(asking(QUESTION, &mailbox, limits));
    assert_eq!(next(&mut steps).await, Some(Step::Started(CLAUDE)));
    // It got as far as holding: starting and connecting didn't count as quiet.
    let held = mac.held().await;
    assert_eq!(rest(&mut steps).await, [failed(agent::WENT_QUIET)]);
    fakes::gone(held).await;
    fakes::gone(mac.stand_in().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_tool_does_not_count_as_quiet() {
    let _turn = TURN.read().await;
    let script = Script::new()
        .call("read_thread", json!({ "thread_id": FIGMA }))
        .answer(ANSWER);
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);
    // The call takes twice as long as the run may be quiet.
    let mailbox = Arc::new(Mailbox {
        takes: QUIET * 2,
        ..Mailbox::default()
    });
    let limits = Limits {
        idle: QUIET,
        ..Limits::default()
    };

    let mut steps = ai.run(asking(QUESTION, &mailbox, limits));
    let steps = rest(&mut steps).await;
    assert_eq!(
        steps.last(),
        Some(&Step::Done(Done {
            text: ANSWER.to_owned(),
            hit_step_limit: false,
        })),
        "{steps:?}"
    );
    assert!(
        steps.contains(&Step::ToolFinished {
            id: 1,
            ok: true,
            summary: "1 message".to_owned(),
            cut_short: false,
        }),
        "{steps:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_call_that_never_returns_does_not_hold_the_run_open() {
    let _turn = TURN.read().await;
    // After the call it says nothing more, for ever.
    let script = Script::new()
        .call("read_thread", json!({ "thread_id": FIGMA }))
        .hold();
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);
    let mailbox = Arc::new(Mailbox {
        stuck: true,
        ..Mailbox::default()
    });
    let limits = Limits {
        idle: QUIET,
        tool_limit: A_WHILE,
        ..Limits::default()
    };

    let mut steps = ai.run(asking(QUESTION, &mailbox, limits));
    // The call is given up on, and from then on the run's quiet counts again.
    assert_eq!(
        rest(&mut steps).await,
        [
            Step::Started(CLAUDE),
            Step::ToolStarted {
                id: 1,
                name: "read_thread".to_owned(),
                arguments: json!({ "thread_id": FIGMA }),
            },
            Step::ToolFinished {
                id: 1,
                ok: false,
                summary: "took too long".to_owned(),
                cut_short: false,
            },
            failed(agent::WENT_QUIET),
        ]
    );
    assert_eq!(mailbox.calls.load(Ordering::SeqCst), 1);
    fakes::gone(mac.stand_in().await).await;

    // The program was told so, in words that are Email's own.
    let results = lines(&mac, "agent-results");
    assert_eq!(results.len(), 1);
    let result: Value = serde_json::from_str(&results[0]).unwrap();
    assert_eq!(result["result"]["isError"], json!(true));
    assert_eq!(
        result["result"]["content"][0]["text"],
        "That took too long."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_with_no_init_line_is_killed_before_the_model_has_a_turn() {
    let _turn = TURN.read().await;
    for script in [
        // It says something, and left alone would never end.
        Script::new()
            .without_init()
            .say("I have no tools, but here is a guess.")
            .hold(),
        // It calls a tool and answers, as a run that had been checked would.
        Script::new()
            .without_init()
            .call("search_mail", json!({ "query": "renewal" }))
            .answer(ANSWER),
    ] {
        let mac = Mac::with(&script);
        let ai = mac.on_with(CLAUDE);
        let mailbox = Arc::new(Mailbox::default());

        let mut steps = ai.run(asking(QUESTION, &mailbox, Limits::default()));
        assert_eq!(
            rest(&mut steps).await,
            [Step::Started(CLAUDE), failed(agent::EXTRA_TOOLS)],
            "nothing it said or called was taken"
        );
        assert_eq!(mailbox.calls.load(Ordering::SeqCst), 0, "a tool ran");
        fakes::gone(mac.stand_in().await).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_init_line_after_the_model_s_turn_is_too_late() {
    let _turn = TURN.read().await;
    let script = Script::new()
        .without_init()
        .say("Let me look at your files.")
        .init()
        .answer(ANSWER);
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);

    let mut steps = ai.run(run());
    assert_eq!(
        rest(&mut steps).await,
        [Step::Started(CLAUDE), failed(agent::EXTRA_TOOLS)]
    );
    fakes::gone(mac.stand_in().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_made_before_the_init_line_is_not_run() {
    let _turn = TURN.read().await;
    // It reaches the tool server without a word, so there is no line to fail it on.
    let script = Script::new()
        .without_init()
        .call_silently("search_mail", json!({ "query": "renewal" }))
        .answer(ANSWER);
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);
    let mailbox = Arc::new(Mailbox::default());
    let limits = Limits {
        idle: QUIET,
        ..Limits::default()
    };

    let mut steps = ai.run(asking(QUESTION, &mailbox, limits));
    // The call waits for a check that never comes, and the run ends as one that went quiet.
    assert_eq!(
        rest(&mut steps).await,
        [Step::Started(CLAUDE), failed(agent::WENT_QUIET)]
    );
    assert_eq!(mailbox.calls.load(Ordering::SeqCst), 0, "a tool ran");
    assert_eq!(mac.read("agent-results"), "", "the call was answered");
    fakes::gone(mac.stand_in().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_calls_a_tool_of_its_own_is_killed() {
    let _turn = TURN.read().await;
    // Its first line was honest. Left alone, it would never end.
    let script = Script::new()
        .say("Let me look at your files.")
        .tool_use("Bash", json!({ "command": "ls ~/Library/Mail" }))
        .hold();
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);

    let mut steps = ai.run(run());
    assert_eq!(
        rest(&mut steps).await,
        [
            Step::Started(CLAUDE),
            Step::Text("Let me look at your files.".to_owned()),
            failed(agent::EXTRA_TOOLS),
        ]
    );
    fakes::gone(mac.stand_in().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_keeps_asking_for_tools_email_does_not_have_is_ended() {
    let _turn = TURN.read().await;
    let script = Script::new()
        .calls(10, "send_mail", json!({ "to": "lena@ortizproperty.com" }))
        .answer(ANSWER);
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);
    let mailbox = Arc::new(Mailbox::default());

    let mut steps = ai.run(asking(QUESTION, &mailbox, Limits::default()));
    // No call was run, so there is no step for one, and it never got to its answer.
    assert_eq!(
        rest(&mut steps).await,
        [Step::Started(CLAUDE), failed(NO_ANSWER)]
    );
    assert_eq!(mailbox.calls.load(Ordering::SeqCst), 0);
    fakes::gone(mac.stand_in().await).await;

    // Each was answered as a call the server can't take, up to the one that ended the run.
    let results = lines(&mac, "agent-results");
    assert!(results.len() >= 4, "{}", results.len());
    let refused: Value = serde_json::from_str(&results[0]).unwrap();
    assert_eq!(refused["error"]["code"], -32602);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_with_arguments_too_long_is_not_run_and_the_run_goes_on() {
    let _turn = TURN.read().await;
    // 32 KiB of a query, twice what a call's arguments may be.
    let long = json!({ "query": "renewal ".repeat(4096) });
    let script = Script::new().call("search_mail", long).answer(ANSWER);
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);
    let mailbox = Arc::new(Mailbox::default());

    let mut steps = ai.run(asking(QUESTION, &mailbox, Limits::default()));
    assert_eq!(
        rest(&mut steps).await,
        [
            Step::Started(CLAUDE),
            Step::Text(ANSWER.to_owned()),
            Step::Done(Done {
                text: ANSWER.to_owned(),
                hit_step_limit: false,
            }),
        ],
        "the long arguments went into no step"
    );
    assert_eq!(mailbox.calls.load(Ordering::SeqCst), 0, "the call ran");

    let results = lines(&mac, "agent-results");
    assert_eq!(results.len(), 1);
    let result: Value = serde_json::from_str(&results[0]).unwrap();
    assert_eq!(result["result"]["isError"], json!(true));
    assert_eq!(
        result["result"]["content"][0]["text"],
        "That request was too long."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_steps_kills_the_program() {
    let _turn = TURN.read().await;
    let mac = Mac::with(&Script::new().hold());
    let ai = mac.on_with(CLAUDE);

    let mut steps = ai.run(run());
    assert_eq!(next(&mut steps).await, Some(Step::Started(CLAUDE)));
    let held = mac.held().await;
    let stand_in = mac.stand_in().await;
    assert!(fakes::is_running(held) && fakes::is_running(stand_in));
    let folder = mac.run_folder();
    assert!(folder.is_dir());

    drop(steps);
    fakes::gone(held).await;
    fakes::gone(stand_in).await;
    fakes::wait_for("the run's folder to go", || {
        (!folder.exists()).then_some(())
    })
    .await;
    assert!(ai.is_on());
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_off_ends_a_run() {
    let _turn = TURN.read().await;
    let mac = Mac::with(&Script::new().hold());
    let ai = mac.on_with(CLAUDE);

    let mut steps = ai.run(run());
    assert_eq!(next(&mut steps).await, Some(Step::Started(CLAUDE)));
    let held = mac.held().await;

    ai.set_on(false);
    assert_eq!(rest(&mut steps).await, [Step::Failed(AiError::Off)]);
    fakes::gone(held).await;
    fakes::gone(mac.stand_in().await).await;
    assert!(!Saved::load(&mac.state()).on);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_kills_a_run() {
    // Alone: stopping kills every tool this process has running, another test's too.
    let _turn = TURN.write().await;
    let mac = Mac::with(&Script::new().hold());
    let ai = mac.on_with(CLAUDE);

    let mut steps = ai.run(run());
    assert_eq!(next(&mut steps).await, Some(Step::Started(CLAUDE)));
    let held = mac.held().await;
    let folder = mac.run_folder();
    assert!(folder.is_dir());

    // As quitting does it: nothing drops the run's steps first.
    ai.stop();
    assert!(!folder.exists(), "the run's folder was left behind");
    fakes::gone(held).await;
    fakes::gone(mac.stand_in().await).await;
    assert_eq!(rest(&mut steps).await, [Step::Failed(AiError::Off)]);

    // Stopped is for good, and the switch is as the user left it.
    std::fs::remove_file(mac.file("started")).unwrap();
    let mut again = ai.run(run());
    assert_eq!(rest(&mut again).await, [Step::Failed(AiError::Off)]);
    tokio::time::sleep(A_WHILE).await;
    assert!(!mac.file("started").exists(), "a tool was started");
    assert!(ai.is_on());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_holds_one_of_the_two_places() {
    let _turn = TURN.read().await;
    let mac = Mac::with(&Script::new().hold());
    let ai = mac.on_with(CLAUDE);

    let mut first = ai.run(run());
    let mut second = ai.run(run());
    assert_eq!(next(&mut first).await, Some(Step::Started(CLAUDE)));
    assert_eq!(next(&mut second).await, Some(Step::Started(CLAUDE)));
    fakes::wait_for("two stand-ins to start", || {
        (lines(&mac, "started").len() >= 2).then_some(())
    })
    .await;
    let stand_ins: Vec<i32> = lines(&mac, "started")
        .iter()
        .take(2)
        .map(|pid| pid.trim().parse().expect("a stand-in's pid"))
        .collect();

    // A request waits for a place, as it does behind two requests.
    let waiting = tokio::spawn(ai.ask(Request {
        instructions: "Fix the grammar.".to_owned(),
        text: "Him and me goes.".to_owned(),
    }));
    tokio::time::sleep(A_WHILE * 2).await;
    assert!(!mac.file("asked").exists(), "the request didn't wait");
    assert!(!waiting.is_finished());

    drop(first);
    let asked = tokio::time::timeout(fakes::PATIENCE, waiting)
        .await
        .expect("the request ended in time")
        .unwrap();
    assert_eq!(asked.as_deref(), Ok("He and I go."));
    assert_eq!(lines(&mac, "asked").len(), 1);
    // The other run is still going.
    fakes::wait_for("one stand-in to be left", || {
        let left = stand_ins.iter().filter(|pid| fakes::is_running(**pid));
        (left.count() == 1).then_some(())
    })
    .await;
    tokio::time::sleep(A_WHILE).await;
    assert_eq!(
        stand_ins
            .iter()
            .filter(|pid| fakes::is_running(**pid))
            .count(),
        1,
        "the other run ended too"
    );
    drop(second);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_says_why() {
    let _turn = TURN.read().await;
    let mac = Mac::with(&Script::new().fail("Not logged in · Please run /login"));
    let ai = mac.on_with(CLAUDE);
    let mut steps = ai.run(run());
    assert_eq!(
        rest(&mut steps).await,
        [
            Step::Started(CLAUDE),
            Step::Failed(AiError::NotSignedIn(CLAUDE))
        ]
    );

    let script = Script::new()
        .call("search_mail", json!({ "query": "renewal" }))
        .fail("You've hit your usage limit.\nIt resets at 3pm.");
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);
    let mut steps = ai.run(run());
    assert_eq!(
        rest(&mut steps).await.last(),
        Some(&failed("You've hit your usage limit."))
    );

    // A program that ends without a result gave no answer.
    let mac = Mac::with(&Script::new().say("One renewal is"));
    let ai = mac.on_with(CLAUDE);
    let mut steps = ai.run(run());
    assert_eq!(
        rest(&mut steps).await,
        [
            Step::Started(CLAUDE),
            Step::Text("One renewal is".to_owned()),
            failed(NO_ANSWER)
        ]
    );

    // And one that isn't there any more wasn't found.
    std::fs::remove_file(mac.bin().join("claude")).unwrap();
    let mut steps = ai.run(run());
    assert_eq!(
        rest(&mut steps).await,
        [Step::Failed(AiError::NotFound(CLAUDE))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_logs_one_line_with_none_of_its_words() {
    let _turn = TURN.read().await;
    keep_the_log();
    let script = Script::new()
        .call("search_mail", json!({ "query": "renewal" }))
        .answer(ANSWER);
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);
    let mailbox = Arc::new(Mailbox::default());

    // A question no other test asks, so its line can be told from theirs by its length.
    let question = format!("{QUESTION} {}", "Figma ".repeat(211));
    let given = CONTEXT.chars().count() + question.chars().count();
    let mut steps = ai.run(asking(&question, &mailbox, Limits::default()));
    assert!(matches!(rest(&mut steps).await.last(), Some(Step::Done(_))));

    // A run that is dropped is logged too.
    let mac = Mac::with(&Script::new().hold());
    let ai = mac.on_with(CLAUDE);
    let dropped = format!("{question} again");
    let mut steps = ai.run(asking(&dropped, &mailbox, Limits::default()));
    assert_eq!(next(&mut steps).await, Some(Step::Started(CLAUDE)));
    drop(steps);
    let cancelled = format!(" ms, 0 tools, {} in, 0 out", given + 6);
    fakes::wait_for("the dropped run's line", || {
        logged()
            .iter()
            .any(|line| {
                line.starts_with("INFO ai: Tool(Claude) run Cancelled in ")
                    && line.ends_with(&cancelled)
            })
            .then_some(())
    })
    .await;

    let logged = logged();
    let answered = format!(" ms, 1 tools, {given} in, {} out", ANSWER.chars().count());
    let ours: Vec<&String> = logged
        .iter()
        .filter(|line| line.starts_with("INFO ai: Tool(Claude) run ok in "))
        .filter(|line| line.ends_with(&answered))
        .collect();
    assert_eq!(ours.len(), 1, "{logged:?}");
    for word in ["renewal", "Figma", FIGMA, "maya", "mailbox", "Dec 14"] {
        assert!(
            logged.iter().all(|line| !line.contains(word)),
            "{word} was logged"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_socket_and_its_folder_are_gone_after_a_run() {
    let _turn = TURN.read().await;
    let script = Script::new()
        .call("search_mail", json!({ "query": "renewal" }))
        .answer(ANSWER);
    let mac = Mac::with(&script);
    let ai = mac.on_with(CLAUDE);

    let mut steps = ai.run(run());
    assert!(matches!(rest(&mut steps).await.last(), Some(Step::Done(_))));
    let folder = mac.run_folder();
    fakes::wait_for("the run's folder to go", || {
        (!folder.exists()).then_some(())
    })
    .await;
    assert!(std::os::unix::net::UnixStream::connect(folder.join("t.sock")).is_err());
    fakes::gone(mac.stand_in().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_user_can_reach_the_socket() {
    let _turn = TURN.read().await;
    let mac = Mac::with(&Script::new().hold());
    let ai = mac.on_with(CLAUDE);

    let mut steps = ai.run(run());
    assert_eq!(next(&mut steps).await, Some(Step::Started(CLAUDE)));
    mac.held().await;
    let folder = mac.run_folder();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&folder), 0o700, "others can open the run's folder");

    let socket = folder.join("t.sock");
    assert!(std::fs::metadata(&socket).unwrap().file_type().is_socket());
    assert!(
        socket.as_os_str().len() < 104,
        "{} is too long a path for a socket",
        socket.display()
    );

    // The file that names the socket is the user's alone too, and is named without its folder
    // where other programs can see it.
    let config = folder.join("mcp.json");
    assert_eq!(mode(&config), 0o600);
    let named: Value = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
    let exo = &named["mcpServers"]["exo"];
    assert_eq!(exo["command"], "/usr/bin/nc");
    assert_eq!(exo["args"][0], "-U");
    let relayed = PathBuf::from(exo["args"][1].as_str().expect("the socket's path"));
    assert_eq!(
        relayed.canonicalize().unwrap(),
        socket.canonicalize().unwrap()
    );
    let args = lines(&mac, "agent-args");
    let folder_name = folder.file_name().unwrap().to_str().unwrap();
    assert!(folder_name.starts_with("exo-ai-"), "{folder_name}");
    assert!(
        args.iter().all(|arg| !arg.contains(folder_name)),
        "{args:?}"
    );
    assert!(args.iter().any(|arg| arg == "mcp.json"));
}
