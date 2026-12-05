//! Stopping for good, as the app does when it quits: `Ai::stop` and `run::kill_all`, against fake
//! tools. No test starts a real AI tool.
//!
//! `kill_all` kills every tool this process has running, whoever started it. So these tests are a
//! program of their own, where no other test's tool can be hit, and they run one at a time.

mod fakes;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use exo_ai::ai::{Ai, Config, Tested};
use exo_ai::api::Endpoints;
use exo_ai::key::MemoryKeys;
use exo_ai::run::{Program, kill_all, run};
use exo_ai::{AiError, Choice, Request, Saved, Tool};

const CLAUDE: Choice = Choice::Tool(Tool::Claude);

/// A time limit no test here should reach.
const LONG: Duration = Duration::from_secs(120);

/// One test at a time: each kills whatever any of them has running.
async fn one_at_a_time() -> tokio::sync::MutexGuard<'static, ()> {
    static TURN: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    TURN.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

/// A fake Claude Code that is signed in, and asked anything notes that it started in
/// `$HOME/started`, the folder it runs in in `$HOME/folder`, and then never ends.
fn hangs() -> String {
    format!(
        "if [ \"$1\" = auth ]; then\necho '{{\"loggedIn\":true}}'\nexit 0\nfi\n\
         cat > /dev/null\ntouch \"$HOME/started\"\npwd > \"$HOME/folder\"\n{}",
        fakes::HANGS
    )
}

/// A fake that notes the folder it runs in in `$HOME/folder` and its child in `$HOME/child`, as
/// the others do, and then writes files into that folder, over and over, until it is killed.
const WRITES: &str = r#"pwd > "$HOME/folder"
sleep 300 &
echo $! > "$HOME/child"
n=0
while :; do
n=$(( (n + 1) % 200 ))
echo written > "file-$n"
done"#;

/// A made-up Mac's folders: the home folder, its one search folder, and the state folder.
struct Mac(tempfile::TempDir);

impl Mac {
    fn new() -> Mac {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        Mac(root)
    }

    fn home(&self) -> PathBuf {
        self.0.path().join("home")
    }

    fn state(&self) -> PathBuf {
        self.0.path().join("state")
    }

    /// Call inside a test's runtime.
    fn load(&self) -> Ai {
        Ai::load(Config {
            state: self.state(),
            home: self.home(),
            user: "maya".to_owned(),
            folders: vec![self.home().join("bin")],
            keys: Arc::new(MemoryKeys::default()),
            endpoints: Endpoints::mock("http://127.0.0.1:1"),
            runtime: tokio::runtime::Handle::current(),
            status_limit: LONG,
            ask_limit: LONG,
            changed: Arc::new(|| {}),
        })
    }
}

fn request() -> Request {
    Request {
        instructions: "Fix the grammar.".to_owned(),
        text: "dear maya".to_owned(),
    }
}

/// Waits until process `pid` is gone without letting the test's runtime run, so nothing that
/// happens there, such as a future being dropped, can be what ended it.
fn gone_with_the_runtime_held(pid: i32) {
    let give_up = Instant::now() + fakes::PATIENCE;
    while fakes::is_running(pid) {
        assert!(Instant::now() < give_up, "process {pid} is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The folder a fake wrote to `file` as the one it runs in.
fn folder_in(file: &Path) -> Option<PathBuf> {
    let written = std::fs::read_to_string(file).ok()?;
    Some(PathBuf::from(written.strip_suffix('\n')?))
}

// One thread: while the test doesn't wait, nothing else of its runtime runs.
#[tokio::test]
async fn stopping_kills_a_running_tool_and_leaves_the_switch_alone() {
    let _turn = one_at_a_time().await;
    let mac = Mac::new();
    fakes::tool(&mac.home().join("bin"), "claude", &hangs());
    Saved {
        on: true,
        default: Some(CLAUDE),
        ..Saved::default()
    }
    .save(&mac.state())
    .unwrap();
    let ai = mac.load();
    let child_file = mac.home().join("child");
    let folder_file = mac.home().join("folder");

    let asking = tokio::spawn(ai.ask(request()));
    let child = fakes::wait_for("the fake to start its child", || fakes::pid_in(&child_file)).await;
    let folder = folder_in(&folder_file).expect("the fake wrote where it runs");
    assert!(fakes::is_running(child));
    assert!(folder.is_dir());

    // As quitting does it: on this thread, and nothing gets to drop the request afterwards.
    ai.stop();
    gone_with_the_runtime_held(child);
    assert!(!folder.exists(), "the tool's folder was left behind");
    // Twice is fine, and so is the same with nothing running.
    ai.stop();
    ai.clone().stop();
    kill_all();

    let asked = tokio::time::timeout(fakes::PATIENCE, asking)
        .await
        .expect("the request ended")
        .unwrap();
    assert_eq!(asked, Err(AiError::Off));

    // The switch is as the user left it, here and for the next run.
    assert!(ai.is_on());
    assert_eq!(ai.default(), Some(CLAUDE));
    assert!(Saved::load(&mac.state()).on);
    let next_run = mac.load();
    assert!(next_run.is_on());
    assert_eq!(next_run.default(), Some(CLAUDE));

    // Stopped is for good: nothing more is started through this handle or a clone of it.
    std::fs::remove_file(mac.home().join("started")).unwrap();
    let before = ai.version();
    assert_eq!(ai.ask(request()).await, Err(AiError::Off));
    ai.clone().test();
    assert_eq!(ai.tested(), Tested::Never);
    ai.look_again();
    assert!(!ai.is_looking());
    assert_eq!(ai.version(), before);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!mac.home().join("started").exists(), "a tool was started");
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_ends_a_sign_in_check_and_a_request_that_is_waiting() {
    let _turn = one_at_a_time().await;
    let mac = Mac::new();
    // Its sign-in check never ends either.
    let body = format!(
        "if [ \"$1\" = auth ]; then\necho $$ > \"$HOME/check\"\nexec sleep 300\nfi\n\
         cat > /dev/null\necho start >> \"$HOME/log\"\n{}",
        fakes::HANGS
    );
    fakes::tool(&mac.home().join("bin"), "claude", &body);
    Saved {
        on: true,
        default: Some(CLAUDE),
        ..Saved::default()
    }
    .save(&mac.state())
    .unwrap();
    let ai = mac.load();
    let log = mac.home().join("log");
    let check_file = mac.home().join("check");

    ai.look_again();
    let check = fakes::wait_for("the sign-in check to start", || fakes::pid_in(&check_file)).await;
    let asking: Vec<_> = (0..3).map(|_| tokio::spawn(ai.ask(request()))).collect();
    let started = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .count()
    };
    fakes::wait_for("two tools to start", || (started() >= 2).then_some(())).await;

    ai.stop();
    fakes::gone(check).await;
    for asked in asking {
        let asked = tokio::time::timeout(fakes::PATIENCE, asked)
            .await
            .expect("the request ended")
            .unwrap();
        assert_eq!(asked, Err(AiError::Off));
    }
    assert!(!ai.is_looking());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(started(), 2, "the request that waited started a tool");
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_all_kills_every_running_tool() {
    let _turn = one_at_a_time().await;
    // With nothing running it does nothing, however often.
    kill_all();
    kill_all();

    let homes = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    // One only waits. The other is in the middle of writing a file whenever it is killed.
    let bodies = [
        format!("pwd > \"$HOME/folder\"\n{}", fakes::HANGS),
        WRITES.to_owned(),
    ];
    let running: Vec<_> = homes
        .iter()
        .zip(&bodies)
        .map(|(home, body)| {
            let tool = fakes::tool(home.path(), "tool", body);
            let program = Program {
                path: tool,
                args: Vec::new(),
                stdin: None,
            };
            let env = fakes::env(home.path());
            tokio::spawn(async move { run(program, &env, LONG).await })
        })
        .collect();
    let mut children = Vec::new();
    let mut folders = Vec::new();
    for home in &homes {
        let file = home.path().join("child");
        children
            .push(fakes::wait_for("the fake to start its child", || fakes::pid_in(&file)).await);
        folders.push(folder_in(&home.path().join("folder")).expect("the fake wrote where it runs"));
    }
    for (child, folder) in children.iter().zip(&folders) {
        assert!(fakes::is_running(*child));
        assert!(folder.is_dir());
    }

    let writing = &folders[1];
    fakes::wait_for("the fake to write in its folder", || {
        std::fs::read_dir(writing)
            .is_ok_and(|mut files| files.next().is_some())
            .then_some(())
    })
    .await;

    kill_all();
    // The folders went before it returned, the one that was being written in too.
    for folder in &folders {
        assert!(!folder.exists(), "{}", folder.display());
    }
    kill_all();
    for child in children {
        fakes::gone(child).await;
    }
    // Each run ends as a run does whose tool a signal ended.
    for run in running {
        let ended = tokio::time::timeout(fakes::PATIENCE, run)
            .await
            .expect("the run ended")
            .unwrap();
        let output = ended.expect("the tool had started");
        assert_eq!(output.code, None);
    }

    // What starts afterwards is none of an earlier call's business.
    let home = tempfile::tempdir().unwrap();
    let tool = fakes::tool(home.path(), "tool", "echo hello");
    let program = Program {
        path: tool,
        args: Vec::new(),
        stdin: None,
    };
    let output = run(program, &fakes::env(home.path()), LONG).await.unwrap();
    assert_eq!(output.stdout, b"hello\n");
}
