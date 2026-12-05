//! The `Ai` handle against fake tools, keys kept in memory and `mock-servers`' stand-ins for the
//! providers. No test starts a real AI tool or asks a real service.

mod fakes;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use exo_ai::ai::{Ai, Config, Row, State, TEST_INSTRUCTIONS, TEST_TEXT, Tested, log_line};
use exo_ai::api::{self, Endpoints};
use exo_ai::key::{KeyError, KeyStore, MemoryKeys};
use exo_ai::settings::FILE_NAME;
use exo_ai::tools::NO_ANSWER;
use exo_ai::{AiError, Choice, MAX_TEXT, Provider, Request, Saved, Tool};
use mock_servers::MockServer;

const CLAUDE: Choice = Choice::Tool(Tool::Claude);
const CODEX: Choice = Choice::Tool(Tool::Codex);

/// A time limit no test should reach unless it sets a shorter one.
const LONG: Duration = Duration::from_secs(120);

/// How long a test waits to see that something does not happen.
const A_WHILE: Duration = Duration::from_millis(300);

/// What a fake Claude Code prints when asked whether it is signed in, and it is.
const SIGNED_IN: &str = r#"echo '{"loggedIn":true}'"#;

/// What a fake Claude Code prints when asked whether it is signed in, and it isn't.
const SIGNED_OUT: &str = r#"echo '{"loggedIn":false}'"#;

/// A fake Claude Code's answer to a request.
const ANSWERS: &str = r#"cat > /dev/null
printf '{"is_error":false,"result":"He and I go."}\n'"#;

/// A fake Claude Code that notes its start and end in `$HOME/log` and answers only once
/// `$HOME/go` is there.
const HOLDS: &str = r#"cat > /dev/null
echo start >> "$HOME/log"
while [ ! -e "$HOME/go" ]; do sleep 0.05; done
echo end >> "$HOME/log"
printf '{"is_error":false,"result":"He and I go."}\n'"#;

/// A fake Claude Code that keeps its arguments and standard input, then answers.
const RECORDS: &str = r#"for arg in "$@"; do printf '%s\n' "$arg"; done > "$HOME/args"
cat > "$HOME/stdin"
printf '{"is_error":false,"result":"OK"}\n'"#;

/// A fake's commands: `status` when it is asked about its sign-in, which is when its first
/// argument is `word`, and `ask` otherwise.
fn body(word: &str, status: &str, ask: &str) -> String {
    format!("if [ \"$1\" = {word} ]; then\n{status}\nexit 0\nfi\n{ask}")
}

/// A key store that counts the reads it has done, and can be made slow to read or unable to
/// remove a key.
#[derive(Default)]
struct Keys {
    kept: MemoryKeys,
    reads: AtomicUsize,
    /// While set, a read has what it found and doesn't return it yet, as a Keychain that is
    /// asking the user does.
    hold_reads: AtomicBool,
    /// While set, no key can be removed.
    refuse_delete: AtomicBool,
}

impl KeyStore for Keys {
    fn get(&self, provider: Provider) -> Result<Option<String>, KeyError> {
        let read = self.kept.get(provider);
        // Counted once it is read, so whoever sees the count knows what the read found.
        self.reads.fetch_add(1, Ordering::Relaxed);
        while self.hold_reads.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        read
    }

    fn set(&self, provider: Provider, key: &str) -> Result<(), KeyError> {
        self.kept.set(provider, key)
    }

    fn delete(&self, provider: Provider) -> Result<(), KeyError> {
        if self.refuse_delete.load(Ordering::Relaxed) {
            return Err(KeyError::Store("the keychain is locked".into()));
        }
        self.kept.delete(provider)
    }
}

/// A made-up Mac: a home folder with one search folder in it, a state folder, and a key store.
struct Mac {
    root: tempfile::TempDir,
    keys: Arc<Keys>,
}

impl Mac {
    fn new() -> Mac {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        Mac {
            root,
            keys: Arc::new(Keys::default()),
        }
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    /// The one folder searched for tools.
    fn bin(&self) -> PathBuf {
        self.home().join("bin")
    }

    fn state(&self) -> PathBuf {
        self.root.path().join("state")
    }

    /// A file the fakes write in their home folder.
    fn file(&self, name: &str) -> PathBuf {
        self.home().join(name)
    }

    fn claude(&self, status: &str, ask: &str) -> PathBuf {
        fakes::tool(&self.bin(), "claude", &body("auth", status, ask))
    }

    fn codex(&self, status: &str, ask: &str) -> PathBuf {
        fakes::tool(&self.bin(), "codex", &body("login", status, ask))
    }

    /// Writes `ai.json` as an earlier run would have left it.
    fn saved(&self, saved: &Saved) {
        saved.save(&self.state()).unwrap();
    }

    /// Call inside a test's runtime. The providers are at an address nothing listens on.
    fn config(&self) -> Config {
        Config {
            state: self.state(),
            home: self.home(),
            user: "maya".to_owned(),
            folders: vec![self.bin()],
            keys: self.keys.clone(),
            endpoints: Endpoints::mock("http://127.0.0.1:1"),
            runtime: tokio::runtime::Handle::current(),
            status_limit: LONG,
            ask_limit: LONG,
            changed: Arc::new(|| {}),
        }
    }

    fn load(&self) -> Ai {
        Ai::load(self.config())
    }
}

/// Settings with the switch on and `default` chosen.
fn on_with(default: Choice) -> Saved {
    Saved {
        on: true,
        default: Some(default),
        ..Saved::default()
    }
}

fn request(text: &str) -> Request {
    Request {
        instructions: "Fix the grammar.".to_owned(),
        text: text.to_owned(),
    }
}

fn row(ai: &Ai, choice: Choice) -> Option<Row> {
    ai.rows().into_iter().find(|row| row.choice == choice)
}

fn state(ai: &Ai, choice: Choice) -> Option<State> {
    row(ai, choice).map(|row| row.state)
}

/// The state of `choice`'s row once its sign-in check has ended.
async fn checked(ai: &Ai, choice: Choice) -> State {
    fakes::wait_for("the sign-in check to end", || {
        state(ai, choice).filter(|state| *state != State::Unchecked)
    })
    .await
}

/// How the test ended, once it has.
async fn tested(ai: &Ai) -> Tested {
    fakes::wait_for("the test to end", || {
        Some(ai.tested()).filter(|tested| *tested != Tested::Running)
    })
    .await
}

/// `what`, which must end long before a test gives up.
async fn soon<T>(what: impl Future<Output = T>) -> T {
    tokio::time::timeout(fakes::PATIENCE, what)
        .await
        .expect("it ended in time")
}

/// The lines a fake wrote to `file`. None when the file isn't there.
fn lines(file: &Path) -> Vec<String> {
    let written = std::fs::read_to_string(file).unwrap_or_default();
    written.lines().map(str::to_owned).collect()
}

fn starts(log: &Path) -> usize {
    lines(log).iter().filter(|line| *line == "start").count()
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
async fn with_ai_off_no_tool_is_ever_started() {
    let mac = Mac::new();
    // Whatever these are started for, they leave a mark.
    let marks = "touch \"$HOME/started\"\necho '{\"loggedIn\":true}'";
    // opencode is no longer a tool Email knows. One in the search folders is left alone.
    for name in ["claude", "codex", "opencode"] {
        fakes::tool(&mac.bin(), name, marks);
    }
    let by_hand = fakes::tool(&mac.home().join("My Tools"), "codex nightly", marks);
    mac.keys
        .kept
        .set(Provider::Anthropic, "sk-ant-0123456789ab12")
        .unwrap();
    mac.saved(&Saved {
        on: false,
        default: Some(CLAUDE),
        ..Saved::default()
    });

    let ai = mac.load();
    assert!(!ai.is_on());
    let rows = ai.rows();
    assert_eq!(rows.len(), 3, "{rows:?}");
    for (row, name) in rows.iter().zip(["claude", "codex"]) {
        assert_eq!(row.state, State::Unchecked, "{row:?}");
        assert_eq!(row.path, Some(mac.bin().join(name)));
    }
    assert!(rows[0].chosen);
    assert_eq!(rows[2].state, State::NoKey, "no key is read while off");

    ai.look_again();
    ai.test();
    assert_eq!(soon(ai.ask(request("dear maya"))).await, Err(AiError::Off));
    assert_eq!(tested(&ai).await, Tested::Failed(AiError::Off));
    ai.set_default(CODEX);
    ai.set_path(Tool::Codex, &by_hand).unwrap();
    assert_eq!(
        row(&ai, CODEX).map(|row| (row.state, row.path)),
        Some((State::Unchecked, Some(by_hand)))
    );

    tokio::time::sleep(A_WHILE).await;
    assert!(!mac.file("started").exists(), "a tool was started");
    assert_eq!(mac.keys.reads.load(Ordering::Relaxed), 0);
    assert_eq!(state(&ai, CLAUDE), Some(State::Unchecked));
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_on_picks_the_first_signed_in_tool() {
    let mac = Mac::new();
    mac.claude(SIGNED_OUT, ANSWERS);
    let codex = mac.codex(":", &fakes::codex_answers());
    let ai = mac.load();
    assert_eq!(ai.default(), None);

    ai.set_on(true);
    let picked = fakes::wait_for("a default to be picked", || ai.default()).await;
    assert_eq!(picked, CODEX);

    assert_eq!(state(&ai, CLAUDE), Some(State::NotSignedIn));
    assert_eq!(
        row(&ai, CODEX),
        Some(Row {
            choice: CODEX,
            state: State::SignedIn,
            path: Some(codex),
            by_hand: false,
            chosen: true,
        })
    );
    assert_eq!(ai.rows().len(), 3);
    assert_eq!(ai.rows()[2].state, State::NoKey);
    assert_eq!(Saved::load(&mac.state()), on_with(CODEX));

    // A row that isn't signed in, or isn't there, can't be chosen.
    ai.set_default(CLAUDE);
    ai.set_default(Choice::Key(Provider::Anthropic));
    assert_eq!(ai.default(), Some(CODEX));
    assert_eq!(
        soon(ai.ask(request("Him and me goes."))).await.as_deref(),
        Ok("He and I go.")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_default_already_chosen_is_kept() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, ANSWERS);
    mac.codex(":", &fakes::codex_answers());
    mac.saved(&Saved {
        on: false,
        default: Some(CODEX),
        ..Saved::default()
    });
    let ai = mac.load();

    ai.set_on(true);
    assert_eq!(checked(&ai, CLAUDE).await, State::SignedIn);
    assert_eq!(checked(&ai, CODEX).await, State::SignedIn);
    tokio::time::sleep(A_WHILE).await;

    assert_eq!(ai.default(), Some(CODEX));
    assert_eq!(Saved::load(&mac.state()), on_with(CODEX));
}

#[tokio::test(flavor = "multi_thread")]
async fn ask_goes_to_the_default_and_no_other() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, &format!("touch \"$HOME/started\"\n{ANSWERS}"));
    mac.codex(
        ":",
        &fakes::codex_fails("ERROR: Usage limit reached, resets at 5pm"),
    );
    mac.saved(&on_with(CODEX));
    let ai = mac.load();

    assert_eq!(
        soon(ai.ask(request("dear maya"))).await,
        Err(AiError::Failed(
            CODEX,
            "Usage limit reached, resets at 5pm".to_owned()
        ))
    );
    assert!(!mac.file("started").exists(), "another tool was tried");
    assert_eq!(ai.default(), Some(CODEX));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_codex_s_reason_is_its_own_and_not_the_request_it_repeats() {
    let mac = Mac::new();
    mac.codex(":", &fakes::codex_fails(fakes::CODEX_NO_SUCH_MODEL));
    mac.saved(&Saved {
        models: BTreeMap::from([(CODEX, "no-such-model-xyz".to_owned())]),
        ..on_with(CODEX)
    });
    let ai = mac.load();

    let asked = soon(ai.ask(request("dear maya, 401 quaggas are unauthorized"))).await;
    assert_eq!(
        asked,
        Err(AiError::Failed(CODEX, fakes::NO_SUCH_MODEL.to_owned()))
    );
    let error = asked.unwrap_err();
    let shown = format!("{error} {error:?}");
    for word in [
        "OpenAI Codex",
        "Reading additional",
        "maya",
        "quagga",
        "grammar",
    ] {
        assert!(!shown.contains(word), "{shown}");
    }
    // The model went to the fake as one argument.
    assert!(
        lines(&mac.file("args")).contains(&"--model=no-such-model-xyz".to_owned()),
        "{:?}",
        lines(&mac.file("args"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_finds_the_programs_beside_it_and_beside_what_it_links_to() {
    // As nvm lays a tool out: a folder that isn't searched has the tool and the `node` that runs
    // it, and the search folder has only a link to the tool.
    let mac = Mac::new();
    let versions = mac.home().join("nvm/versions/node/v22/bin");
    fakes::tool(&versions, "exo-ai-test-node", ANSWERS);
    let real = fakes::tool(
        &versions,
        "claude",
        &body(
            "auth",
            SIGNED_IN,
            "printf '%s' \"$PATH\" > \"$HOME/path\"\nexec exo-ai-test-node",
        ),
    );
    std::fs::create_dir_all(mac.bin()).unwrap();
    std::os::unix::fs::symlink(&real, mac.bin().join("claude")).unwrap();
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();

    assert_eq!(
        soon(ai.ask(request("dear maya"))).await.as_deref(),
        Ok("He and I go.")
    );
    let path = std::fs::read_to_string(mac.file("path")).unwrap();
    let folders: Vec<&str> = path.split(':').collect();
    let bin = mac.bin();
    let beside_target = versions.canonicalize().unwrap();
    assert_eq!(
        folders,
        [
            bin.to_str().unwrap(),
            beside_target.to_str().unwrap(),
            // Listed again as the one search folder of this made-up Mac.
            bin.to_str().unwrap(),
            "/usr/bin",
            "/bin",
        ]
    );

    // A tool chosen by hand outside every search folder finds what is beside it, too.
    let mac = Mac::new();
    let tools = mac.home().join("My Tools");
    fakes::tool(&tools, "exo-ai-test-node", ANSWERS);
    let by_hand = fakes::tool(
        &tools,
        "claude nightly",
        &body("auth", SIGNED_IN, "exec exo-ai-test-node"),
    );
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    ai.set_path(Tool::Claude, &by_hand).unwrap();
    assert_eq!(
        soon(ai.ask(request("dear maya"))).await.as_deref(),
        Ok("He and I go.")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_signed_out_since_it_was_chosen_says_so() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, fakes::CLAUDE_SIGNED_OUT);
    mac.codex(":", "touch \"$HOME/started\"");
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();

    assert_eq!(
        soon(ai.ask(request("dear maya"))).await,
        Err(AiError::NotSignedIn(CLAUDE))
    );
    assert!(!mac.file("started").exists(), "another tool was tried");
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_off_stops_a_request_and_kills_its_tool() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, &format!("cat > /dev/null\n{}", fakes::HANGS));
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    let file = mac.file("child");

    // Spawning it also shows the future can move to another thread.
    let asking = tokio::spawn(ai.ask(request("dear maya")));
    let child = fakes::wait_for("the fake to start its child", || fakes::pid_in(&file)).await;
    assert!(fakes::is_running(child));

    ai.set_on(false);
    assert_eq!(soon(asking).await.unwrap(), Err(AiError::Off));
    fakes::gone(child).await;
    assert!(!Saved::load(&mac.state()).on);
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_off_stops_a_sign_in_check() {
    let mac = Mac::new();
    mac.claude(fakes::HANGS, ANSWERS);
    let ai = mac.load();
    let file = mac.file("child");

    ai.set_on(true);
    let child = fakes::wait_for("the fake to start its child", || fakes::pid_in(&file)).await;
    ai.set_on(false);
    fakes::gone(child).await;
    assert_eq!(ai.default(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_ask_kills_its_tool() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, &format!("cat > /dev/null\n{}", fakes::HANGS));
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    let file = mac.file("child");

    let mut asking = Box::pin(ai.ask(request("dear maya")));
    let child = tokio::select! {
        ended = &mut asking => panic!("the fake ended on its own: {ended:?}"),
        child = fakes::wait_for("the fake to start its child", || fakes::pid_in(&file)) => child,
    };
    assert!(fakes::is_running(child));

    drop(asking);
    fakes::gone(child).await;
    assert!(ai.is_on());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_third_request_waits_for_one_of_two() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, HOLDS);
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    let log = mac.file("log");

    let asking: Vec<_> = (0..3)
        .map(|_| tokio::spawn(ai.ask(request("dear maya"))))
        .collect();
    fakes::wait_for("two tools to start", || (starts(&log) >= 2).then_some(())).await;
    tokio::time::sleep(A_WHILE * 2).await;
    assert_eq!(starts(&log), 2, "the third didn't wait");

    std::fs::write(mac.file("go"), "").unwrap();
    for asked in asking {
        assert_eq!(soon(asked).await.unwrap().as_deref(), Ok("He and I go."));
    }

    let mut running = 0;
    let mut most = 0;
    for line in lines(&log) {
        if line == "start" {
            running += 1;
        } else {
            running -= 1;
        }
        most = most.max(running);
    }
    assert_eq!(lines(&log).len(), 6);
    assert_eq!(most, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn too_long_text_and_empty_text_start_nothing() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, &format!("touch \"$HOME/started\"\n{ANSWERS}"));
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();

    let too_long = "a".repeat(MAX_TEXT + 1);
    assert_eq!(
        soon(ai.ask(request(&too_long))).await,
        Err(AiError::TooLong)
    );
    for empty in ["", " \n\t "] {
        assert_eq!(soon(ai.ask(request(empty))).await, Ok(String::new()));
    }
    assert!(!mac.file("started").exists(), "a tool was started");

    // The limit is in characters, not bytes.
    let longest = "é".repeat(MAX_TEXT);
    assert_eq!(
        soon(ai.ask(request(&longest))).await.as_deref(),
        Ok("He and I go.")
    );
    assert!(mac.file("started").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_removed_since_it_was_chosen_is_not_found() {
    let mac = Mac::new();
    let claude = mac.claude(SIGNED_IN, ANSWERS);
    mac.codex(":", "touch \"$HOME/started\"");
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    assert_eq!(
        soon(ai.ask(request("dear maya"))).await.as_deref(),
        Ok("He and I go.")
    );

    std::fs::remove_file(&claude).unwrap();
    assert_eq!(
        soon(ai.ask(request("dear maya"))).await,
        Err(AiError::NotFound(CLAUDE))
    );
    assert!(!mac.file("started").exists(), "another tool was tried");
    assert_eq!(ai.default(), Some(CLAUDE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_that_is_there_and_can_t_be_started_says_so() {
    use std::os::unix::fs::PermissionsExt;

    let mac = Mac::new();
    std::fs::create_dir_all(mac.bin()).unwrap();
    let claude = mac.bin().join("claude");
    // The user may run it, and nothing can: the program named to run it doesn't exist.
    std::fs::write(&claude, "#!/nonexistent/exo-ai-test\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();

    assert_eq!(
        soon(ai.ask(request("dear maya"))).await,
        Err(AiError::Failed(CLAUDE, "it couldn't be started".to_owned()))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_that_takes_too_long_is_killed_and_timed_out() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, &format!("cat > /dev/null\n{}", fakes::HANGS));
    mac.saved(&on_with(CLAUDE));
    let mut config = mac.config();
    // Long enough for the fake to start its child, even on a busy machine.
    config.ask_limit = Duration::from_secs(2);
    let ai = Ai::load(config);

    assert_eq!(
        soon(ai.ask(request("dear maya"))).await,
        Err(AiError::TimedOut(CLAUDE))
    );
    let child = fakes::pid_in(&mac.file("child"))
        .expect("the fake wrote its child's process number before the limit");
    fakes::gone(child).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_that_prints_too_much_gives_no_answer() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, "cat > /dev/null\nyes");
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();

    assert_eq!(
        soon(ai.ask(request("dear maya"))).await,
        Err(AiError::Failed(CLAUDE, NO_ANSWER.to_owned()))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_the_default_s_key_leaves_nothing_chosen() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, "touch \"$HOME/started\"");
    let anthropic = Choice::Key(Provider::Anthropic);
    mac.saved(&on_with(anthropic));
    let ai = mac.load();
    ai.save_key(Provider::Anthropic, "sk-ant-0123456789ab12")
        .unwrap();
    ai.save_key(Provider::Openai, "sk-openai-0123456789cd34")
        .unwrap();
    assert_eq!(ai.default(), Some(anthropic));

    // Another provider's key going leaves the default alone.
    ai.remove_key(Provider::Openai).unwrap();
    assert_eq!(ai.default(), Some(anthropic));

    ai.remove_key(Provider::Anthropic).unwrap();
    assert_eq!(ai.default(), None);
    assert_eq!(mac.keys.kept.get(Provider::Anthropic).unwrap(), None);
    assert_eq!(ai.rows()[2].state, State::NoKey);
    assert_eq!(
        soon(ai.ask(request("dear maya"))).await,
        Err(AiError::NothingChosen)
    );
    assert!(!mac.file("started").exists(), "another tool was tried");
    let saved = Saved::load(&mac.state());
    assert!(saved.on);
    assert_eq!(saved.default, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_key_shows_its_ending_and_can_be_chosen() {
    let mac = Mac::new();
    let ai = mac.load();
    let openai = Choice::Key(Provider::Openai);

    assert!(matches!(
        ai.save_key(Provider::Openai, "sk two"),
        Err(KeyError::NotPlain)
    ));
    assert!(matches!(
        ai.save_key(Provider::Openai, " \n"),
        Err(KeyError::Empty)
    ));
    assert_eq!(ai.rows()[2].state, State::NoKey);
    ai.set_default(openai);
    assert_eq!(ai.default(), None);

    let before = ai.version();
    ai.save_key(Provider::Openai, "  sk-openai-0123456789cd34\n")
        .unwrap();
    assert!(ai.version() > before);
    assert_eq!(
        mac.keys.kept.get(Provider::Openai).unwrap().as_deref(),
        Some("sk-openai-0123456789cd34")
    );
    assert_eq!(
        ai.rows()[2],
        Row {
            choice: openai,
            state: State::Key {
                ending: "cd34".to_owned()
            },
            path: None,
            by_hand: false,
            chosen: false,
        }
    );
    assert_eq!(ai.default(), None, "saving a key chooses nothing");

    ai.set_default(openai);
    assert_eq!(ai.default(), Some(openai));
    // No key is in the file, only which one is the default.
    let file = std::fs::read_to_string(mac.state().join(FILE_NAME)).unwrap();
    assert!(
        file.contains("openai-key") && !file.contains("sk-"),
        "{file}"
    );
    assert!(!format!("{ai:?}").contains("cd34"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_in_the_store_shows_even_when_ai_json_was_never_written() {
    let key_row = |provider, ending: &str| Row {
        choice: Choice::Key(provider),
        state: State::Key {
            ending: ending.to_owned(),
        },
        path: None,
        by_hand: false,
        chosen: false,
    };

    // The key was saved and the app ended before `ai.json` was written.
    let mac = Mac::new();
    mac.keys
        .kept
        .set(Provider::Openai, "sk-openai-0123456789cd34")
        .unwrap();
    assert!(!mac.state().join(FILE_NAME).exists());
    let ai = mac.load();
    ai.set_on(true);
    let shown = fakes::wait_for("the key's row", || row(&ai, Choice::Key(Provider::Openai))).await;
    assert_eq!(shown.state, key_row(Provider::Openai, "cd34").state);
    assert_eq!(ai.rows().len(), 3);

    // The file has a default from before the key was saved. It stays the default.
    let mac = Mac::new();
    mac.claude(SIGNED_IN, ANSWERS);
    mac.saved(&on_with(CLAUDE));
    mac.keys
        .kept
        .set(Provider::Anthropic, "sk-ant-0123456789ab12")
        .unwrap();
    mac.keys
        .kept
        .set(Provider::Openai, "sk-openai-0123456789cd34")
        .unwrap();
    let ai = mac.load();
    ai.look_again();
    fakes::wait_for("both keys' rows", || (ai.rows().len() == 4).then_some(())).await;
    assert_eq!(ai.rows()[2], key_row(Provider::Anthropic, "ab12"));
    assert_eq!(ai.rows()[3], key_row(Provider::Openai, "cd34"));
    assert_eq!(checked(&ai, CLAUDE).await, State::SignedIn);
    tokio::time::sleep(A_WHILE).await;
    assert_eq!(ai.default(), Some(CLAUDE));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_key_path_asks_the_mock_provider() {
    let server = MockServer::start(mock_servers::Config::default())
        .await
        .unwrap();
    let mac = Mac::new();
    mac.claude(SIGNED_IN, "touch \"$HOME/started\"");
    let anthropic = Choice::Key(Provider::Anthropic);
    let openai = Choice::Key(Provider::Openai);
    mac.keys
        .kept
        .set(Provider::Anthropic, "mock-anthropic-key")
        .unwrap();
    mac.keys
        .kept
        .set(Provider::Openai, "wrong-key-0000")
        .unwrap();
    mac.saved(&Saved {
        models: BTreeMap::from([(anthropic, "another-model".to_owned())]),
        ..on_with(anthropic)
    });
    let mut config = mac.config();
    config.endpoints = Endpoints::mock(server.url().as_str());
    let ai = Ai::load(config);

    assert_eq!(
        soon(ai.ask(request("dear maya"))).await.as_deref(),
        Ok("[anthropic] Fix the grammar. | dear maya")
    );
    let url = server.url().join("__mock/ai/requests").unwrap();
    let seen: serde_json::Value = api::client()
        .get(url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(seen["models"], serde_json::json!(["another-model"]));
    assert_eq!(seen["openai"], 0);

    // A key the provider refuses.
    ai.look_again();
    fakes::wait_for("both keys' rows", || (ai.rows().len() == 4).then_some(())).await;
    ai.set_default(openai);
    assert_eq!(ai.default(), Some(openai));
    assert_eq!(
        soon(ai.ask(request("dear maya"))).await,
        Err(AiError::NotSignedIn(openai))
    );

    ai.save_key(Provider::Openai, "mock-openai-key").unwrap();
    assert_eq!(
        soon(ai.ask(request("dear maya"))).await.as_deref(),
        Ok("[openai] Fix the grammar. | dear maya")
    );

    // A key that went from the Keychain behind Email's back.
    mac.keys.kept.delete(Provider::Openai).unwrap();
    assert_eq!(
        soon(ai.ask(request("dear maya"))).await,
        Err(AiError::NotFound(openai))
    );
    assert!(!mac.file("started").exists(), "a tool was tried");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_pressed_twice_runs_once() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, HOLDS);
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    let log = mac.file("log");
    assert_eq!(ai.tested(), Tested::Never);

    ai.test();
    ai.test();
    assert_eq!(ai.tested(), Tested::Running);
    fakes::wait_for("the tool to start", || (starts(&log) >= 1).then_some(())).await;
    ai.test();
    tokio::time::sleep(A_WHILE).await;
    assert_eq!(starts(&log), 1, "a second test ran beside the first");

    std::fs::write(mac.file("go"), "").unwrap();
    let Tested::Answered { choice, seconds } = tested(&ai).await else {
        panic!("{:?}", ai.tested());
    };
    assert_eq!(choice, CLAUDE);
    assert!(seconds >= 1);
    assert_eq!(lines(&log), ["start", "end"]);

    // Once it has ended, Test tests again.
    ai.test();
    fakes::wait_for("the second test to end", || {
        (lines(&log).len() == 4).then_some(())
    })
    .await;
    assert!(matches!(tested(&ai).await, Tested::Answered { .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_sends_nothing_of_the_user_s() {
    // Claude Code gets the two fixed parts apart.
    let mac = Mac::new();
    mac.claude(SIGNED_IN, RECORDS);
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    ai.test();
    assert!(matches!(
        tested(&ai).await,
        Tested::Answered { choice: CLAUDE, .. }
    ));
    assert_eq!(
        std::fs::read_to_string(mac.file("stdin")).unwrap(),
        TEST_TEXT
    );
    let args = lines(&mac.file("args"));
    assert_eq!(
        args.last(),
        Some(&format!("--system-prompt={TEST_INSTRUCTIONS}")),
        "{args:?}"
    );

    // Codex gets them as one message, and nothing else.
    let mac = Mac::new();
    mac.codex(":", &fakes::codex_answers());
    mac.saved(&on_with(CODEX));
    let ai = mac.load();
    ai.test();
    assert!(matches!(
        tested(&ai).await,
        Tested::Answered { choice: CODEX, .. }
    ));
    let stdin = std::fs::read_to_string(mac.file("stdin")).unwrap();
    let (_, inside) = fakes::framed(&stdin, TEST_INSTRUCTIONS);
    assert_eq!(inside, TEST_TEXT);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_test_says_why() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, fakes::CLAUDE_SIGNED_OUT);
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    let before = ai.version();

    ai.test();
    assert_eq!(
        tested(&ai).await,
        Tested::Failed(AiError::NotSignedIn(CLAUDE))
    );
    assert!(ai.version() >= before + 2, "starting and ending both show");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_chosen_path_must_be_a_program() {
    let mac = Mac::new();
    let ai = mac.load();
    assert_eq!(state(&ai, CLAUDE), Some(State::NotFound));
    let refused = Err("That isn't a program Email can run.".to_owned());

    let notes = mac.home().join("notes.txt");
    std::fs::write(&notes, "#!/bin/sh\necho hello\n").unwrap();
    assert_eq!(ai.set_path(Tool::Claude, &notes), refused);
    assert_eq!(ai.set_path(Tool::Claude, &mac.home()), refused);
    assert_eq!(
        ai.set_path(Tool::Claude, &mac.home().join("not here")),
        refused
    );
    // Enough steps up reach the root from wherever the tests run, so this names `/bin/sh`, a
    // program, without being an absolute path.
    let relative = PathBuf::from(format!("{}bin/sh", "../".repeat(64)));
    assert!(relative.is_relative() && relative.exists());
    assert_eq!(ai.set_path(Tool::Claude, &relative), refused);
    assert_eq!(state(&ai, CLAUDE), Some(State::NotFound));
    assert!(!mac.state().join(FILE_NAME).exists());

    // A program, in a folder that isn't searched and has a space in its name.
    let nightly = fakes::tool(
        &mac.home().join("My Tools"),
        "claude nightly",
        &body(
            "auth",
            &format!("touch \"$HOME/started\"\n{SIGNED_IN}"),
            ANSWERS,
        ),
    );
    assert_eq!(ai.set_path(Tool::Claude, &nightly), Ok(()));
    assert_eq!(
        row(&ai, CLAUDE),
        Some(Row {
            choice: CLAUDE,
            state: State::Unchecked,
            path: Some(nightly.clone()),
            by_hand: true,
            chosen: false,
        })
    );
    assert_eq!(
        Saved::load(&mac.state()).paths.get(&Tool::Claude),
        Some(&nightly)
    );
    tokio::time::sleep(A_WHILE).await;
    assert!(!mac.file("started").exists(), "AI is off");

    ai.set_on(true);
    assert_eq!(checked(&ai, CLAUDE).await, State::SignedIn);
    let picked = fakes::wait_for("a default to be picked", || ai.default()).await;
    assert_eq!(picked, CLAUDE);
    assert_eq!(
        soon(ai.ask(request("dear maya"))).await.as_deref(),
        Ok("He and I go.")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_handles_are_one_setting() {
    fn shared_between_threads<T: Clone + Send + Sync + std::fmt::Debug + 'static>() {}
    shared_between_threads::<Ai>();

    let mac = Mac::new();
    mac.claude(SIGNED_IN, ANSWERS);
    mac.codex(":", &fakes::codex_answers());
    let one = mac.load();
    let other = one.clone();
    let before = other.version();

    one.set_on(true);
    assert!(other.is_on());
    assert!(other.version() > before);
    assert_eq!(checked(&other, CODEX).await, State::SignedIn);
    let picked = fakes::wait_for("a default to be picked", || other.default()).await;
    assert_eq!(picked, CLAUDE);

    let before = one.version();
    other.set_default(CODEX);
    assert_eq!(one.default(), Some(CODEX));
    assert!(one.version() > before);
    assert_eq!(one.rows(), other.rows());

    let shown = format!("{one:?}");
    assert!(shown.contains("on: true"), "{shown}");

    // Setting what is already so changes nothing.
    let before = one.version();
    other.set_on(true);
    other.set_default(CODEX);
    assert_eq!(one.version(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_state_folder_that_can_t_be_written_still_turns_on() {
    keep_the_log();
    let mac = Mac::new();
    mac.claude(SIGNED_IN, ANSWERS);
    // Where the state folder should be there is a file.
    std::fs::write(mac.state(), "not a folder").unwrap();
    let ai = mac.load();
    assert!(!ai.is_on());

    ai.set_on(true);
    assert!(ai.is_on());
    let picked = fakes::wait_for("a default to be picked", || ai.default()).await;
    assert_eq!(picked, CLAUDE);
    assert_eq!(
        row(&ai, CLAUDE).map(|row| (row.state, row.chosen)),
        Some((State::SignedIn, true))
    );
    assert_eq!(
        soon(ai.ask(request("dear maya"))).await.as_deref(),
        Ok("He and I go.")
    );

    // Nothing was kept for the next run.
    assert_eq!(std::fs::read(mac.state()).unwrap(), b"not a folder");
    assert!(!mac.load().is_on());

    // Three saves failed by now. One line says so.
    ai.set_on(false);
    assert!(!ai.is_on());
    let state = mac.state().display().to_string();
    let said: Vec<String> = logged()
        .into_iter()
        .filter(|line| line.contains("couldn't be saved") && line.contains(&state))
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("WARN "), "{said:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_status_that_hangs_shows_as_couldn_t_check() {
    let mac = Mac::new();
    mac.claude(fakes::HANGS, ANSWERS);
    let mut config = mac.config();
    // Long enough for the fake to start its child, even on a busy machine.
    config.status_limit = Duration::from_secs(2);
    let ai = Ai::load(config);

    ai.set_on(true);
    assert_eq!(state(&ai, CLAUDE), Some(State::Unchecked));
    assert_eq!(checked(&ai, CLAUDE).await, State::CouldNotCheck);
    let child = fakes::pid_in(&mac.file("child"))
        .expect("the fake wrote its child's process number before the limit");
    fakes::gone(child).await;

    // It isn't picked for the user, and the user can pick it.
    tokio::time::sleep(A_WHILE).await;
    assert_eq!(ai.default(), None);
    ai.set_default(CLAUDE);
    assert_eq!(ai.default(), Some(CLAUDE));
    assert_eq!(
        soon(ai.ask(request("dear maya"))).await.as_deref(),
        Ok("He and I go.")
    );
}

#[test]
fn the_log_line_has_lengths_not_words() {
    let answered = Ok("He and I go.".to_owned());
    assert_eq!(
        log_line(CLAUDE, &answered, Duration::from_millis(2345), 9),
        "ai: Tool(Claude) ok in 2345 ms, 9 in, 12 out"
    );
    let failed = Err(AiError::Failed(
        Choice::Key(Provider::Openai),
        "the service answered 500 for dear maya".to_owned(),
    ));
    let line = log_line(
        Choice::Key(Provider::Openai),
        &failed,
        Duration::from_millis(10),
        9,
    );
    assert_eq!(line, "ai: Key(Openai) Failed in 10 ms, 9 in, 0 out");
    assert!(!line.contains("maya") && !line.contains("500"), "{line}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_logs_one_line_with_none_of_its_words() {
    keep_the_log();
    let mac = Mac::new();
    mac.claude(SIGNED_IN, ANSWERS);
    mac.codex(":", &fakes::codex_fails("ERROR: quagga limit reached"));
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();

    let asked = Request {
        instructions: "Translate into wombat.".to_owned(),
        text: format!("dear maya {}", "quagga ".repeat(617)),
    };
    let chars = asked.text.chars().count();
    assert_eq!(
        soon(ai.ask(asked.clone())).await.as_deref(),
        Ok("He and I go.")
    );
    ai.set_default(CODEX);
    let longer = Request {
        text: format!("{} again", asked.text),
        ..asked
    };
    assert_eq!(
        soon(ai.ask(longer)).await,
        Err(AiError::Failed(CODEX, "quagga limit reached".to_owned()))
    );

    // Only the requests' own lines: every test in this program logs to the same place, and
    // what another test logs about something else is not this test's to judge.
    let logged: Vec<String> = logged()
        .into_iter()
        .filter(|line| line.starts_with("INFO ai: "))
        .collect();
    let lines = |ended: &str, lengths: &str| {
        let start = format!("INFO ai: {ended} in ");
        logged
            .iter()
            .filter(|line| line.starts_with(&start) && line.ends_with(lengths))
            .count()
    };
    assert_eq!(
        lines("Tool(Claude) ok", &format!(" ms, {chars} in, 12 out")),
        1,
        "{logged:?}"
    );
    assert_eq!(
        lines(
            "Tool(Codex) Failed",
            &format!(" ms, {} in, 0 out", chars + 6)
        ),
        1,
        "{logged:?}"
    );
    for word in ["quagga", "wombat", "maya", "He and I"] {
        assert!(
            logged.iter().all(|line| !line.contains(word)),
            "{word} was logged"
        );
    }
}

/// A fake Claude Code's sign-in check that is quick and signed out until `$HOME/slow` is there,
/// and from then on writes its process number to `$HOME/pids` and never ends.
const SLOW_ONCE_TOLD: &str = r#"if [ -e "$HOME/slow" ]; then
echo $$ >> "$HOME/pids"
exec sleep 300
fi
echo '{"loggedIn":false}'"#;

/// The process numbers the fakes wrote to `file`, one a line, as far as whole lines go.
fn pids(file: &Path) -> Vec<i32> {
    let written = std::fs::read_to_string(file).unwrap_or_default();
    let whole = written.rfind('\n').map_or("", |end| &written[..end]);
    whole
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_waited_goes_to_the_default_of_when_it_starts() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, HOLDS);
    mac.codex(":", &fakes::codex_answers());
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    let log = mac.file("log");

    let asking: Vec<_> = (0..3)
        .map(|_| tokio::spawn(ai.ask(request("dear maya"))))
        .collect();
    // Both places are taken, so the third request is waiting and hasn't read the default.
    fakes::wait_for("two tools to start", || (starts(&log) >= 2).then_some(())).await;
    ai.set_default(CODEX);
    assert_eq!(ai.default(), Some(CODEX));

    std::fs::write(mac.file("go"), "").unwrap();
    for asked in asking {
        assert_eq!(soon(asked).await.unwrap().as_deref(), Ok("He and I go."));
    }
    assert_eq!(starts(&log), 2, "the third went to the old default");
    let stdin = std::fs::read_to_string(mac.file("stdin")).expect("Codex was asked");
    assert_eq!(fakes::framed(&stdin, "Fix the grammar.").1, "dear maya");
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_requests_give_their_places_back() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, HOLDS);
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    let log = mac.file("log");

    // Two running and one waiting, all three cancelled.
    let asking: Vec<_> = (0..3)
        .map(|_| tokio::spawn(ai.ask(request("dear maya"))))
        .collect();
    fakes::wait_for("two tools to start", || (starts(&log) >= 2).then_some(())).await;
    for asked in &asking {
        asked.abort();
    }
    for asked in asking {
        assert!(soon(asked).await.unwrap_err().is_cancelled());
    }

    // Both places are free again: two more run side by side.
    let again: Vec<_> = (0..2)
        .map(|_| tokio::spawn(ai.ask(request("dear maya"))))
        .collect();
    fakes::wait_for("two more tools to start", || {
        (starts(&log) >= 4).then_some(())
    })
    .await;
    std::fs::write(mac.file("go"), "").unwrap();
    for asked in again {
        assert_eq!(soon(asked).await.unwrap().as_deref(), Ok("He and I go."));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_off_ends_a_request_that_is_waiting_for_a_place() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, HOLDS);
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    let log = mac.file("log");

    let asking: Vec<_> = (0..3)
        .map(|_| tokio::spawn(ai.ask(request("dear maya"))))
        .collect();
    fakes::wait_for("two tools to start", || (starts(&log) >= 2).then_some(())).await;

    ai.set_on(false);
    for asked in asking {
        assert_eq!(soon(asked).await.unwrap(), Err(AiError::Off));
    }
    std::fs::write(mac.file("go"), "").unwrap();
    tokio::time::sleep(A_WHILE).await;
    assert_eq!(starts(&log), 2, "the waiting request started a tool");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_wait_for_a_place_is_inside_the_one_time_limit() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, HOLDS);
    mac.saved(&on_with(CLAUDE));
    let limit = Duration::from_secs(4);
    let mut config = mac.config();
    config.ask_limit = limit;
    let ai = Ai::load(config);

    // Two run until their time is up, and the third waits for a place all that while.
    let asking: Vec<_> = (0..3)
        .map(|_| {
            let asking = ai.ask(request("dear maya"));
            tokio::spawn(async move { (asking.await, std::time::Instant::now()) })
        })
        .collect();
    let mut ended = Vec::new();
    for asked in asking {
        let (outcome, at) = soon(asked).await.unwrap();
        assert_eq!(outcome, Err(AiError::TimedOut(CLAUDE)));
        ended.push(at);
    }
    // Its time ran out with theirs. Were the wait outside the limit, it would have taken a
    // place then and run for the whole limit again.
    let first = *ended.iter().min().unwrap();
    let last = *ended.iter().max().unwrap();
    assert!(
        last - first < limit / 2,
        "the last ended {:?} after the first",
        last - first
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_waited_while_the_default_went_has_nothing_chosen() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, HOLDS);
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    let log = mac.file("log");
    let openai = Choice::Key(Provider::Openai);

    let running: Vec<_> = (0..2)
        .map(|_| tokio::spawn(ai.ask(request("dear maya"))))
        .collect();
    fakes::wait_for("two tools to start", || (starts(&log) >= 2).then_some(())).await;
    let waiting = tokio::spawn(ai.ask(request("dear maya")));
    // The default becomes a key, and then the key goes: nothing is chosen.
    ai.save_key(Provider::Openai, "sk-openai-0123456789cd34")
        .unwrap();
    ai.set_default(openai);
    ai.remove_key(Provider::Openai).unwrap();
    assert_eq!(ai.default(), None);

    std::fs::write(mac.file("go"), "").unwrap();
    for asked in running {
        assert_eq!(soon(asked).await.unwrap().as_deref(), Ok("He and I go."));
    }
    assert_eq!(soon(waiting).await.unwrap(), Err(AiError::NothingChosen));
    assert_eq!(starts(&log), 2, "the request that waited started a tool");
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_off_or_on_forgets_the_last_test() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, ANSWERS);
    mac.codex(":", &fakes::codex_answers());
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();

    // A test that ended.
    ai.test();
    assert!(matches!(tested(&ai).await, Tested::Answered { .. }));
    ai.set_on(false);
    assert_eq!(ai.tested(), Tested::Never);
    ai.set_on(true);
    assert_eq!(ai.tested(), Tested::Never);

    // So does choosing another default, and only that.
    ai.test();
    assert!(matches!(tested(&ai).await, Tested::Answered { .. }));
    ai.set_default(CLAUDE);
    assert!(
        matches!(ai.tested(), Tested::Answered { .. }),
        "the default didn't change"
    );
    ai.set_default(CODEX);
    assert_eq!(ai.tested(), Tested::Never);

    // And removing the default's key, and only the default's.
    let openai = Choice::Key(Provider::Openai);
    ai.save_key(Provider::Anthropic, "sk-ant-0123456789ab12")
        .unwrap();
    ai.save_key(Provider::Openai, "sk-openai-0123456789cd34")
        .unwrap();
    ai.set_default(openai);
    ai.test();
    // Nothing answers at the made-up Mac's providers.
    assert!(matches!(tested(&ai).await, Tested::Failed(_)));
    ai.remove_key(Provider::Anthropic).unwrap();
    assert!(matches!(ai.tested(), Tested::Failed(_)));
    ai.remove_key(Provider::Openai).unwrap();
    assert_eq!(ai.tested(), Tested::Never);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_cut_short_by_the_switch_shows_nothing_afterwards() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, &format!("cat > /dev/null\n{}", fakes::HANGS));
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    let file = mac.file("child");

    ai.test();
    let child = fakes::wait_for("the fake to start its child", || fakes::pid_in(&file)).await;
    assert_eq!(ai.tested(), Tested::Running);

    ai.set_on(false);
    assert_eq!(ai.tested(), Tested::Never);
    fakes::gone(child).await;
    ai.set_on(true);
    // The test that was cut short ends as `Off` about now. It must not show.
    tokio::time::sleep(A_WHILE).await;
    assert_eq!(ai.tested(), Tested::Never, "not `Failed(Off)`");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_the_keychain_won_t_remove_stays() {
    let mac = Mac::new();
    let openai = Choice::Key(Provider::Openai);
    mac.saved(&on_with(openai));
    let ai = mac.load();
    ai.save_key(Provider::Openai, "sk-openai-0123456789cd34")
        .unwrap();

    mac.keys.refuse_delete.store(true, Ordering::Relaxed);
    let before = ai.version();
    assert!(matches!(
        ai.remove_key(Provider::Openai),
        Err(KeyError::Store(_))
    ));
    assert_eq!(ai.version(), before, "nothing changed");
    assert_eq!(ai.default(), Some(openai));
    assert_eq!(
        state(&ai, openai),
        Some(State::Key {
            ending: "cd34".to_owned()
        })
    );
    assert!(mac.keys.kept.get(Provider::Openai).unwrap().is_some());

    mac.keys.refuse_delete.store(false, Ordering::Relaxed);
    assert!(ai.remove_key(Provider::Openai).is_ok());
    assert_eq!(state(&ai, openai), None);
    assert_eq!(ai.default(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_s_sign_in_is_its_exit_and_then_its_words() {
    // It couldn't run at all: the `node` it is written for isn't there.
    let mac = Mac::new();
    mac.codex(
        "echo 'env: node: No such file or directory' >&2\nexit 127",
        &fakes::codex_answers(),
    );
    let ai = mac.load();
    ai.set_on(true);
    assert_eq!(checked(&ai, CODEX).await, State::CouldNotCheck);
    // It can be picked, since asking it gives the real answer.
    ai.set_default(CODEX);
    assert_eq!(ai.default(), Some(CODEX));

    // It ran, and says it isn't signed in.
    let mac = Mac::new();
    mac.codex("echo 'Not logged in' >&2\nexit 1", &fakes::codex_answers());
    let ai = mac.load();
    ai.set_on(true);
    assert_eq!(checked(&ai, CODEX).await, State::NotSignedIn);
    ai.set_default(CODEX);
    assert_eq!(ai.default(), None);

    // It ran, and is.
    let mac = Mac::new();
    mac.codex(
        "echo 'Logged in using ChatGPT' >&2",
        &fakes::codex_answers(),
    );
    let ai = mac.load();
    ai.set_on(true);
    assert_eq!(checked(&ai, CODEX).await, State::SignedIn);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_change_tells_the_app() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, ANSWERS);
    let told = Arc::new(AtomicU64::new(0));
    let mut config = mac.config();
    let counted = told.clone();
    config.changed = Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let ai = Ai::load(config);
    assert_eq!(told.load(Ordering::SeqCst), 0);

    // On this thread, before the call returns.
    ai.set_on(true);
    let at_once = told.load(Ordering::SeqCst);
    assert!(at_once >= 1);

    // And from the background, where the sign-in check ends with nobody watching.
    assert_eq!(checked(&ai, CLAUDE).await, State::SignedIn);
    fakes::wait_for("the look to end", || (!ai.is_looking()).then_some(())).await;
    fakes::wait_for("the app to hear of every change", || {
        (told.load(Ordering::SeqCst) == ai.version()).then_some(())
    })
    .await;
    assert!(told.load(Ordering::SeqCst) > at_once);

    ai.test();
    assert!(matches!(tested(&ai).await, Tested::Answered { .. }));
    fakes::wait_for("the app to hear the test ended", || {
        (told.load(Ordering::SeqCst) == ai.version()).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_look_ends_the_older_one_and_rows_keep_what_they_said() {
    let mac = Mac::new();
    mac.claude(SLOW_ONCE_TOLD, ANSWERS);
    let ai = mac.load();
    let file = mac.file("pids");
    ai.set_on(true);
    assert_eq!(checked(&ai, CLAUDE).await, State::NotSignedIn);
    fakes::wait_for("the first look to end", || (!ai.is_looking()).then_some(())).await;

    // From here on a check never ends by itself.
    std::fs::write(mac.file("slow"), "").unwrap();
    // While it is checked again, the row says what it said, and so can't be picked.
    let still_signed_out = |ai: &Ai| {
        assert_eq!(state(ai, CLAUDE), Some(State::NotSignedIn));
        ai.set_default(CLAUDE);
        assert_eq!(ai.default(), None, "it was picked while being checked");
    };

    ai.look_again();
    still_signed_out(&ai);
    let first = fakes::wait_for("the look's check to start", || {
        still_signed_out(&ai);
        pids(&file).first().copied()
    })
    .await;
    assert!(ai.is_looking());

    ai.look_again();
    ai.look_again();
    ai.look_again();
    still_signed_out(&ai);
    // The newest look's check is running, and it is the only one.
    fakes::wait_for("only the newest look's check to be left", || {
        still_signed_out(&ai);
        let started = pids(&file);
        let (newest, older) = started.split_last()?;
        let only_the_newest =
            fakes::is_running(*newest) && older.iter().all(|pid| !fakes::is_running(*pid));
        (older.contains(&first) && only_the_newest).then_some(())
    })
    .await;

    ai.set_on(false);
    for pid in pids(&file) {
        fakes::gone(pid).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_chosen_path_can_be_removed() {
    let mac = Mac::new();
    let found = mac.claude(SIGNED_IN, ANSWERS);
    let nightly = fakes::tool(
        &mac.home().join("My Tools"),
        "claude nightly",
        &body("auth", SIGNED_OUT, ANSWERS),
    );
    let ai = mac.load();
    assert_eq!(row(&ai, CLAUDE).map(|row| row.by_hand), Some(false));
    // With no path chosen by hand there is nothing to remove.
    let before = ai.version();
    ai.clear_path(Tool::Claude);
    assert_eq!(ai.version(), before);

    ai.set_path(Tool::Claude, &nightly).unwrap();
    ai.set_on(true);
    assert_eq!(checked(&ai, CLAUDE).await, State::NotSignedIn);
    assert_eq!(
        row(&ai, CLAUDE).map(|row| (row.path, row.by_hand)),
        Some((Some(nightly.clone()), true))
    );
    assert!(!ai.rows()[1].by_hand, "only the tool it was chosen for");

    // It can be changed for another.
    let other = fakes::tool(
        &mac.home().join("Other Tools"),
        "claude",
        &body("auth", SIGNED_OUT, ANSWERS),
    );
    ai.set_path(Tool::Claude, &other).unwrap();
    assert_eq!(
        row(&ai, CLAUDE).map(|row| (row.path, row.by_hand)),
        Some((Some(other), true))
    );

    // And removed: the tool is the one the search finds, checked afresh.
    ai.clear_path(Tool::Claude);
    assert_eq!(
        row(&ai, CLAUDE).map(|row| (row.path, row.by_hand)),
        Some((Some(found), false))
    );
    assert_eq!(checked(&ai, CLAUDE).await, State::SignedIn);
    assert_eq!(Saved::load(&mac.state()).paths.get(&Tool::Claude), None);
    ai.set_default(CLAUDE);
    assert_eq!(
        soon(ai.ask(request("dear maya"))).await.as_deref(),
        Ok("He and I go.")
    );

    // A hand-chosen program that has gone still counts as chosen by hand, so it can be removed.
    ai.set_path(Tool::Claude, &nightly).unwrap();
    std::fs::remove_file(&nightly).unwrap();
    ai.look_again();
    fakes::wait_for("the look to end", || (!ai.is_looking()).then_some(())).await;
    assert_eq!(
        row(&ai, CLAUDE).map(|row| (row.path.is_some(), row.by_hand)),
        Some((true, true))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_on_and_looking_again_at_once_still_picks_a_default() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, ANSWERS);
    let ai = mac.load();

    // As the page does: the switch, and the dialog's own look right behind it.
    ai.set_on(true);
    ai.look_again();
    let picked = fakes::wait_for("a default to be picked", || ai.default()).await;
    assert_eq!(picked, CLAUDE);
    assert_eq!(Saved::load(&mac.state()), on_with(CLAUDE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_saved_during_a_look_stays_shown() {
    let mac = Mac::new();
    let ai = mac.load();
    let anthropic = Choice::Key(Provider::Anthropic);

    // The look reads the Keychain, finds no key, and is kept waiting with that.
    mac.keys.hold_reads.store(true, Ordering::Relaxed);
    ai.set_on(true);
    fakes::wait_for("the look to read the keys", || {
        (mac.keys.reads.load(Ordering::Relaxed) >= 1).then_some(())
    })
    .await;
    // Anthropic's is the key read first, and a read is counted after it is done, so that key
    // is already read as missing.
    assert_eq!(Provider::ALL[0], Provider::Anthropic);
    ai.save_key(Provider::Anthropic, "sk-ant-0123456789ab12")
        .unwrap();
    assert!(ai.is_looking());

    mac.keys.hold_reads.store(false, Ordering::Relaxed);
    fakes::wait_for("the look to end", || (!ai.is_looking()).then_some(())).await;
    assert_eq!(
        state(&ai, anthropic),
        Some(State::Key {
            ending: "ab12".to_owned()
        }),
        "what the look read before the key was saved hid the key"
    );
    assert_eq!(ai.rows().len(), 3);
}

/// Presses Test and waits for the default to answer.
async fn test_answers(ai: &Ai) {
    ai.test();
    assert!(
        matches!(tested(ai).await, Tested::Answered { .. }),
        "{:?}",
        ai.tested()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn replacing_the_default_s_key_or_path_forgets_the_last_test() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, ANSWERS);
    mac.codex(":", &fakes::codex_answers());
    let tools = mac.home().join("My Tools");
    let claude_nightly = fakes::tool(&tools, "claude nightly", &body("auth", SIGNED_IN, ANSWERS));
    let codex_nightly = fakes::tool(
        &tools,
        "codex nightly",
        &body("login", ":", &fakes::codex_answers()),
    );
    mac.saved(&on_with(CLAUDE));
    let ai = mac.load();
    let still_shown = |ai: &Ai, why: &str| {
        assert!(matches!(ai.tested(), Tested::Answered { .. }), "{why}");
    };

    // Another tool's path, and a key that isn't the default, are nothing to the test.
    test_answers(&ai).await;
    ai.set_path(Tool::Codex, &codex_nightly).unwrap();
    still_shown(&ai, "another tool was pointed at a program");
    ai.clear_path(Tool::Codex);
    still_shown(&ai, "another tool's program was forgotten");
    ai.save_key(Provider::Openai, "sk-openai-0123456789cd34")
        .unwrap();
    still_shown(&ai, "a key was saved that isn't the default");
    // Nor is forgetting a program that was never chosen.
    ai.clear_path(Tool::Claude);
    still_shown(&ai, "there was no program to forget");

    // The default pointed at another program: the test was the earlier program's.
    ai.set_path(Tool::Claude, &claude_nightly).unwrap();
    assert_eq!(ai.tested(), Tested::Never);

    // And back at the one the search finds.
    test_answers(&ai).await;
    ai.clear_path(Tool::Claude);
    assert_eq!(ai.tested(), Tested::Never);

    // The default's key replaced, and only the default's.
    let openai = Choice::Key(Provider::Openai);
    ai.set_default(openai);
    assert_eq!(ai.default(), Some(openai));
    ai.test();
    // Nothing answers at the made-up Mac's providers.
    assert!(matches!(tested(&ai).await, Tested::Failed(_)));
    ai.save_key(Provider::Anthropic, "sk-ant-0123456789ab12")
        .unwrap();
    assert!(matches!(ai.tested(), Tested::Failed(_)));
    ai.save_key(Provider::Openai, "sk-openai-0123456789ef56")
        .unwrap();
    assert_eq!(ai.tested(), Tested::Never);
}

#[tokio::test(flavor = "multi_thread")]
async fn forgetting_a_running_test_kills_its_tool_and_frees_its_place() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, HOLDS);
    mac.codex(":", &format!("cat > /dev/null\n{}", fakes::HANGS));
    mac.saved(&on_with(CODEX));
    let ai = mac.load();
    let log = mac.file("log");
    let file = mac.file("child");

    ai.test();
    let child = fakes::wait_for("the fake to start its child", || fakes::pid_in(&file)).await;
    assert!(fakes::is_running(child));
    assert_eq!(ai.tested(), Tested::Running);

    // Another default: the test was Codex's, and it is forgotten while it runs.
    ai.set_default(CLAUDE);
    assert_eq!(ai.tested(), Tested::Never);
    fakes::gone(child).await;
    assert!(ai.is_on());

    // Both places are free: two requests to the new default run side by side.
    let asking: Vec<_> = (0..2)
        .map(|_| tokio::spawn(ai.ask(request("dear maya"))))
        .collect();
    fakes::wait_for("two tools to start", || (starts(&log) >= 2).then_some(())).await;
    std::fs::write(mac.file("go"), "").unwrap();
    for asked in asking {
        assert_eq!(soon(asked).await.unwrap().as_deref(), Ok("He and I go."));
    }
    assert_eq!(ai.tested(), Tested::Never, "the forgotten test showed");
}

// One thread: while the test doesn't wait, nothing else of its runtime runs, so it can let a
// waiting request's time run out before the request hears of it.
#[tokio::test]
async fn a_request_out_of_time_when_its_turn_comes_starts_nothing() {
    let mac = Mac::new();
    mac.claude(SIGNED_IN, HOLDS);
    mac.saved(&on_with(CLAUDE));
    // Long enough for two fakes to start and the third request to wait, even on a busy machine.
    let limit = Duration::from_secs(4);
    let mut config = mac.config();
    config.ask_limit = limit;
    let ai = Ai::load(config);
    let log = mac.file("log");
    let openai = Choice::Key(Provider::Openai);

    let running: Vec<_> = (0..2)
        .map(|_| tokio::spawn(ai.ask(request("dear maya"))))
        .collect();
    fakes::wait_for("two tools to start", || (starts(&log) >= 2).then_some(())).await;
    let waiting = tokio::spawn(ai.ask(request("dear maya")));
    // It is waiting for a place now, and its time is counted from here at the latest.
    tokio::time::sleep(A_WHILE).await;
    // What it would ask once it has a place is a key, so a read of the Keychain is the mark it
    // would leave, and that mark is left before anything can stop it.
    ai.save_key(Provider::Openai, "sk-openai-0123456789cd34")
        .unwrap();
    ai.set_default(openai);
    assert_eq!(ai.default(), Some(openai));

    // Its time runs out with the runtime held, so no timer tells it. Then both places come
    // free, and it gets one with no time left.
    std::thread::sleep(limit + A_WHILE);
    for asked in &running {
        asked.abort();
    }
    for asked in running {
        assert!(soon(asked).await.unwrap_err().is_cancelled());
    }
    assert_eq!(soon(waiting).await.unwrap(), Err(AiError::TimedOut(openai)));

    tokio::time::sleep(A_WHILE).await;
    assert_eq!(
        mac.keys.reads.load(Ordering::Relaxed),
        0,
        "the Keychain was read for a request with no time left"
    );
    assert_eq!(starts(&log), 2, "a tool was started for it");
}
