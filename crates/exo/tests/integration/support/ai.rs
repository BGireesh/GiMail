//! AI for the fixture: stand-ins for Claude Code and Codex that a test tells how to answer.
//!
//! The stand-ins are the two shell scripts beside this file, written into the fixture's folder as
//! `claude` and `codex`, which is the only folder the fixture's [`exo_ai::Ai`] looks for tools in.
//! So the app's real code finds, starts, reads and kills them, with the real command lines, and
//! no test starts a tool that is really installed. Each script says at its top what it is given
//! and how it must answer. API keys are kept in memory and the providers are the mock's, whose
//! count of requests [`Fixture::ai_requests`] reads.
//!
//! A run of the agent is played by a third script, `claude-agent`, which is
//! [`mock_servers::agent::CLAUDE_AGENT`]: `claude` becomes it when it is given `--mcp-config`. A
//! test says what it does with [`StandIns::plays`] and reads what it was given with
//! [`StandIns::agent_stdin`], [`StandIns::agent_args`], [`StandIns::agent_tools`] and
//! [`StandIns::agent_results`].

use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use exo_ai::{Choice, Tool};
use mock_servers::agent::{CLAUDE_AGENT, Script};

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
        let stand_ins = stand_ins(
            &self.folder("ai"),
            &self.mock_url(),
            self.runtime.handle().clone(),
            self.harness.ctx.clone(),
            tool,
            ask_limit,
        );
        self.harness.state_mut().set_ai(stand_ins.ai.clone());
        self.settle();
        stand_ins
    }

    /// Gives the app `stand_ins`' AI again, as a relaunch needs: the app that comes back has
    /// none until it is given.
    pub fn with_ai_again(&mut self, stand_ins: &StandIns) {
        self.harness.state_mut().set_ai(stand_ins.ai.clone());
        self.settle();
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

/// AI that is on, with stand-ins for both tools signed in and `tool` the default, for an app
/// that is given it with [`exo::App::set_ai`]. The stand-ins live in `dir`, the providers are
/// `mock`'s, and `ctx` is repainted when the AI's settings change.
pub fn stand_ins(
    dir: &Path,
    mock: &url::Url,
    runtime: tokio::runtime::Handle,
    ctx: egui::Context,
    tool: Tool,
    ask_limit: Duration,
) -> StandIns {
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
    // What `claude` becomes for a run of the agent.
    let agent = bin.join("claude-agent");
    std::fs::write(&agent, format!("#!/bin/sh\n{CLAUDE_AGENT}")).expect("the stand-in is written");
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in may be run");
    let ai = exo_ai::Ai::load(exo_ai::Config {
        state,
        home: home.clone(),
        user: "maya".to_owned(),
        folders: vec![bin],
        keys: Arc::new(exo_ai::MemoryKeys::default()),
        endpoints: exo_ai::Endpoints::mock(mock.as_str()),
        runtime,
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
    StandIns { ai, tool, home }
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

    /// From now on a run of the agent plays `script`.
    pub fn plays(&self, script: &Script) {
        script.write(&self.home);
    }

    /// What the last run of the agent was given on standard input.
    pub fn agent_stdin(&self) -> String {
        std::fs::read_to_string(self.home.join("agent-stdin")).expect("a run reached the stand-in")
    }

    /// The arguments the last run of the agent was started with.
    pub fn agent_args(&self) -> Vec<String> {
        std::fs::read_to_string(self.home.join("agent-args"))
            .expect("a run reached the stand-in")
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The names of the tools the tool server listed for the last run of the agent.
    pub fn agent_tools(&self) -> Vec<String> {
        let listed = std::fs::read_to_string(self.home.join("agent-tools"))
            .expect("the tool server listed its tools");
        let listed: serde_json::Value = serde_json::from_str(listed.trim()).expect("a reply");
        listed["result"]["tools"]
            .as_array()
            .expect("the tools")
            .iter()
            .map(|tool| tool["name"].as_str().expect("a name").to_owned())
            .collect()
    }

    /// What the tool server said to each call the last run of the agent made: the text of each
    /// result, which is JSON, read.
    pub fn agent_results(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.home.join("agent-results"))
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let reply: serde_json::Value = serde_json::from_str(line).expect("a reply");
                let text = reply["result"]["content"][0]["text"]
                    .as_str()
                    .expect("the result's text");
                serde_json::from_str(text).unwrap_or_else(|_| serde_json::json!(text))
            })
            .collect()
    }

    /// What the tool server replied to each call the last run of the agent made, whole and as
    /// it was sent: a result, or the error it answers a call it won't run with. A line that
    /// isn't JSON is given as its text.
    pub fn agent_replies(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.home.join("agent-results"))
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap_or_else(|_| serde_json::json!(line)))
            .collect()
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
