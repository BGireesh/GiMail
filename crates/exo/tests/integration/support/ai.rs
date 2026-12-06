//! AI for the fixture: stand-ins for Claude Code and Codex that a test tells how to answer.
//!
//! The stand-ins are the two shell scripts beside this file, written into the fixture's folder as
//! `claude` and `codex`, which is the only folder the fixture's [`exo_ai::Ai`] looks for tools in.
//! So the app's real code finds, starts, reads and kills them, with the real command lines, and
//! no test starts a tool that is really installed. Each script says at its top what it is given
//! and how it must answer. API keys are kept in memory and the providers are the mock's, whose
//! count of requests [`Fixture::ai_requests`] reads.

use std::{
    os::unix::fs::PermissionsExt as _,
    path::PathBuf,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use exo_ai::{Choice, Tool};

use super::Fixture;

/// The stand-in for Claude Code.
const CLAUDE: &str = include_str!("claude.sh");
/// The stand-in for Codex.
const CODEX: &str = include_str!("codex.sh");

/// How long a wait here lasts before it panics. Far longer than anything takes, for a busy
/// machine.
const PATIENCE: Duration = Duration::from_secs(30);

/// The fixture's AI: its settings, and the stand-in that is the default.
pub struct StandIns {
    ai: exo_ai::Ai,
    tool: Tool,
    /// The stand-ins' home folder, where they leave what they were asked and read how to answer.
    home: PathBuf,
}

impl Fixture {
    /// Gives the app AI that is on, with stand-ins for both tools signed in and `tool` the
    /// default. Until told otherwise, a stand-in answers with the text it was given.
    pub fn with_ai(&mut self, tool: Tool) -> StandIns {
        self.with_ai_limit(tool, exo_ai::tools::ASK_LIMIT)
    }

    /// [`Fixture::with_ai`], with a request given up on after `ask_limit`.
    pub fn with_ai_limit(&mut self, tool: Tool, ask_limit: Duration) -> StandIns {
        let dir = self.folder("ai");
        let (bin, home, state) = (dir.join("bin"), dir.join("home"), dir.join("state"));
        for folder in [&bin, &home, &state] {
            std::fs::create_dir_all(folder).expect("a folder");
        }
        for (stood_in, script) in [(Tool::Claude, CLAUDE), (Tool::Codex, CODEX)] {
            let path = bin.join(stood_in.program());
            std::fs::write(&path, script).expect("the stand-in is written");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("the stand-in may be run");
        }
        let ctx = self.harness.ctx.clone();
        let ai = exo_ai::Ai::load(exo_ai::Config {
            state,
            home: home.clone(),
            user: "maya".to_owned(),
            folders: vec![bin],
            keys: Arc::new(exo_ai::MemoryKeys::default()),
            endpoints: exo_ai::Endpoints::mock(self.mock_url().as_str()),
            runtime: self.runtime.handle().clone(),
            status_limit: exo_ai::tools::STATUS_LIMIT,
            ask_limit,
            changed: Arc::new(move || ctx.request_repaint()),
        });
        // Chosen before the switch, so turning on picks nothing itself.
        ai.set_default(Choice::Tool(tool));
        ai.set_on(true);
        // Turning on asks each stand-in whether it is signed in.
        let started = Instant::now();
        while ai.is_looking() {
            assert!(
                started.elapsed() < PATIENCE,
                "the stand-ins' sign-in checks never ended"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(ai.default(), Some(Choice::Tool(tool)));
        self.harness.state_mut().set_ai(ai.clone());
        self.settle();
        StandIns { ai, tool, home }
    }

    /// How many requests the mock's AI providers have had (`/__mock/ai/requests`), refused ones
    /// and redirects included.
    pub fn ai_requests(&self) -> u64 {
        let url = self
            .server
            .url()
            .join("/__mock/ai/requests")
            .expect("a URL");
        let seen: serde_json::Value = self
            .block_on(async { reqwest::get(url).await?.json().await })
            .expect("the mock answers");
        ["anthropic", "openai", "redirect"]
            .into_iter()
            .map(|counted| seen[counted].as_u64().expect("a count"))
            .sum()
    }
}

impl StandIns {
    /// The AI settings the app was given.
    pub fn ai(&self) -> &exo_ai::Ai {
        &self.ai
    }

    /// From now on the default answers every request with `answer`.
    pub fn answers(&self, answer: &str) {
        let written = match self.tool {
            // Claude Code prints one line of JSON.
            Tool::Claude => {
                format!(
                    "{}\n",
                    serde_json::json!({ "is_error": false, "result": answer })
                )
            }
            // Codex writes its answer to a file as it is.
            Tool::Codex => answer.to_owned(),
        };
        self.answer_with(Some(("answer", &written)));
    }

    /// From now on the default answers every request with the text it was given, word for word.
    pub fn repeats(&self) {
        self.answer_with(None);
    }

    /// From now on the default answers with the text it was given, with `to` in place of each
    /// `from`. Both are plain words.
    pub fn rewords(&self, from: &str, to: &str) {
        let plain = |words: &str| words.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ');
        assert!(plain(from) && plain(to), "plain words only");
        self.answer_with(Some(("sed", &format!("s/{from}/{to}/g\n"))));
    }

    /// From now on the default fails every request the way the real tool does, saying `said`.
    pub fn fails(&self, said: &str) {
        let written = match self.tool {
            Tool::Claude => {
                format!(
                    "{}\n",
                    serde_json::json!({ "is_error": true, "result": said })
                )
            }
            Tool::Codex => format!("ERROR: {said}\n"),
        };
        self.answer_with(Some(("fail", &written)));
    }

    /// Leaves only `file` of the files that say how to answer, or none of them.
    fn answer_with(&self, file: Option<(&str, &str)>) {
        for name in ["answer", "sed", "fail"] {
            let _ = std::fs::remove_file(self.home.join(name));
        }
        if let Some((name, written)) = file {
            std::fs::write(self.home.join(name), written).expect("the stand-in's file is written");
        }
    }

    /// From now on a request waits, before it answers as it was told, until
    /// [`StandIns::release`].
    pub fn hold(&self) {
        std::fs::write(self.home.join("hold"), "").expect("the stand-in's file is written");
    }

    /// Lets the request held now answer, and holds no later one.
    pub fn release(&self) {
        let _ = std::fs::remove_file(self.home.join("hold"));
        let started = Instant::now();
        let waiting = loop {
            if let Some(waiting) = self.held() {
                break waiting;
            }
            assert!(started.elapsed() < PATIENCE, "no request is held");
            std::thread::sleep(Duration::from_millis(10));
        };
        // The stand-in waits for this `sleep`, and goes on when it ends.
        let ended = Command::new("kill")
            .arg(waiting.to_string())
            .status()
            .expect("`kill` runs");
        assert!(ended.success(), "the held request was still there");
    }

    /// The process a held request waits for, once the stand-in has written all of its number.
    fn held(&self) -> Option<u32> {
        let written = std::fs::read_to_string(self.home.join("child")).ok()?;
        // The line's end is written last, so a number without one may be half a number.
        written.strip_suffix('\n')?.trim().parse().ok()
    }

    /// Whether a request is held: the stand-in was started, has read what it was given, and is
    /// waiting.
    pub fn is_held(&self) -> bool {
        self.held().is_some_and(is_running)
    }

    /// Waits until the request that was held is no longer running: the app killed it. The
    /// process looked for is the one the stand-in started and waits for, which dies with it and
    /// which the system clears away at once.
    pub fn wait_until_stopped(&self) {
        let Some(waiting) = self.held() else {
            return;
        };
        let started = Instant::now();
        while is_running(waiting) {
            assert!(
                started.elapsed() < PATIENCE,
                "the stand-in is still running"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// How many requests have started a stand-in. Sign-in checks aren't counted.
    pub fn started(&self) -> usize {
        std::fs::read_to_string(self.home.join("started"))
            .map(|started| started.lines().count())
            .unwrap_or_default()
    }

    /// The text the last request gave the stand-in, as it arrived.
    pub fn text(&self) -> String {
        std::fs::read_to_string(self.home.join("text")).expect("a request reached the stand-in")
    }

    /// The instructions the last request gave the stand-in, without blank space at their ends.
    pub fn instructions(&self) -> String {
        std::fs::read_to_string(self.home.join("instructions"))
            .expect("a request reached the stand-in")
            .trim()
            .to_owned()
    }
}

/// Whether process `pid` is still there (`kill -0` sends nothing and only asks).
fn is_running(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
