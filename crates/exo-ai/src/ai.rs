//! The `Ai` handle: the switch, the default, the rows of the AI page, and asking.
//!
//! The app holds one [`Ai`] and clones it for every window and account. Every request goes
//! through [`Ai::ask`], whose first step is the switch, and nothing else in Exo starts a tool or
//! calls an AI service. While the switch is off nothing here starts a program or reads the
//! Keychain. A request goes to the default and to nothing else: when the default fails, the
//! request fails.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::{Semaphore, watch};

use crate::api::{self, Endpoints};
use crate::find::{find, is_tool, tool_path};
use crate::key::{KeyError, KeyStore, checked, ending};
use crate::run::{Env, RunError, run};
use crate::tools::{NO_ANSWER, SignIn, ask_program, read_answer, read_status, status_program};
use crate::{AiError, Choice, MAX_TEXT, Provider, Request, Saved, Tool};

/// What [`Ai::test`] sends as the instructions. Nothing in it is the user's.
pub const TEST_INSTRUCTIONS: &str = "Reply with the word OK.";

/// What [`Ai::test`] sends as the text.
pub const TEST_TEXT: &str = "OK";

/// How many requests run at a time. One more waits.
const AT_ONCE: usize = 2;

/// Why [`Ai::set_path`] refuses a path.
const NOT_A_PROGRAM: &str = "That isn't a program Email can run.";

/// The reason shown when the tool's file is there and still couldn't be started.
const NOT_STARTED: &str = "it couldn't be started";

/// The reason shown when the key couldn't be read from the Keychain.
const KEY_UNREAD: &str = "the Keychain couldn't be read";

/// What an [`Ai`] is made from.
pub struct Config {
    /// The app's state folder, where `ai.json` is.
    pub state: PathBuf,
    /// The user's home folder, the tools' `HOME`.
    pub home: PathBuf,
    /// The user's name, the tools' `USER`.
    pub user: String,
    /// The folders searched for tools, in order. The app uses [`crate::find::folders`].
    pub folders: Vec<PathBuf>,
    /// Where API keys are kept.
    pub keys: Arc<dyn KeyStore>,
    /// Where each provider is asked.
    pub endpoints: Endpoints,
    /// Where sign-in checks, [`Ai::test`] and Keychain reads run.
    pub runtime: tokio::runtime::Handle,
    /// How long a sign-in check may take. The app uses [`crate::tools::STATUS_LIMIT`].
    pub status_limit: Duration,
    /// How long a request may take. The app uses [`crate::tools::ASK_LIMIT`].
    pub ask_limit: Duration,
}

/// Leaves the key store out.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("state", &self.state)
            .field("home", &self.home)
            .field("folders", &self.folders)
            .field("endpoints", &self.endpoints)
            .field("status_limit", &self.status_limit)
            .field("ask_limit", &self.ask_limit)
            .finish_non_exhaustive()
    }
}

/// What a row of the AI page says about its tool or key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// The tool says it is signed in.
    SignedIn,
    /// The tool says it isn't signed in.
    NotSignedIn,
    /// The tool isn't in the search folders or where the user pointed.
    NotFound,
    /// The tool is there and its sign-in hasn't been checked, or is being checked.
    Unchecked,
    /// The check crashed, took too long, or said nothing Exo could read.
    CouldNotCheck,
    /// No API key is saved.
    NoKey,
    /// A key is saved for the row's provider.
    Key {
        /// The key's last four characters. Empty for a key too short to show any of.
        ending: String,
    },
}

impl State {
    /// Whether a row in this state can be the default. A row that couldn't be checked can,
    /// because Test and real requests give the real answer.
    pub fn can_be_picked(&self) -> bool {
        matches!(
            self,
            State::SignedIn | State::CouldNotCheck | State::Unchecked | State::Key { .. }
        )
    }
}

/// One row of the AI page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The tool or key the row is for. The [`State::NoKey`] row carries Anthropic's.
    pub choice: Choice,
    /// What the row says.
    pub state: State,
    /// Where the tool was found. `None` for a tool that wasn't, and for a key.
    pub path: Option<PathBuf>,
    /// Whether this row is the default.
    pub chosen: bool,
}

/// How the Test button's last press went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tested {
    /// It hasn't been pressed.
    Never,
    /// A test is running.
    Running,
    /// The default answered.
    Answered {
        /// What answered.
        choice: Choice,
        /// How long it took, rounded up to whole seconds.
        seconds: u64,
    },
    /// The test failed.
    Failed(AiError),
}

/// The one shared handle on the AI settings and on asking. Cheap to clone; every clone is the
/// same settings.
#[derive(Clone)]
pub struct Ai(Arc<Inner>);

struct Inner {
    config: Config,
    client: reqwest::Client,
    shared: Mutex<Shared>,
    /// Counts the times the switch was turned off. Every request and sign-in check listens.
    off: watch::Sender<u64>,
    permits: Semaphore,
    version: AtomicU64,
    save_failed: AtomicBool,
}

/// What every clone sees. Never held over an `await`.
struct Shared {
    saved: Saved,
    tools: BTreeMap<Tool, Seen>,
    /// The ending of each key known to be saved, as last read from the store.
    keys: BTreeMap<Provider, String>,
    /// Goes up when a key is saved or removed here, so an older read of the store is dropped.
    key_edits: u64,
    tested: Tested,
    /// The number of the newest look. An older look's findings are dropped.
    look: u64,
    /// Set by turning on: the look that finishes next picks a default if there is none.
    pick_first: bool,
}

/// What is known about one tool.
struct Seen {
    path: Option<PathBuf>,
    state: State,
}

impl Seen {
    /// A tool at `path` whose sign-in isn't checked, or one that wasn't found.
    fn at(path: Option<PathBuf>) -> Seen {
        let state = if path.is_some() {
            State::Unchecked
        } else {
            State::NotFound
        };
        Seen { path, state }
    }
}

/// Shows the switch and the default. No text and no key is in here to show.
impl std::fmt::Debug for Ai {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (on, default) = {
            let shared = self.shared();
            (shared.saved.on, shared.saved.default)
        };
        f.debug_struct("Ai")
            .field("on", &on)
            .field("default", &default)
            .field("version", &self.version())
            .finish_non_exhaustive()
    }
}

impl Ai {
    /// The handle for the settings saved in `config.state`. It reads `ai.json` and looks for the
    /// tools' files. It starts no program and reads no key.
    ///
    /// # Panics
    /// When the HTTP client can't start.
    pub fn load(config: Config) -> Ai {
        let saved = Saved::load(&config.state);
        let tools = Tool::ALL
            .into_iter()
            .map(|tool| {
                let by_hand = saved.paths.get(&tool).map(PathBuf::as_path);
                (tool, Seen::at(find(tool, by_hand, &config.folders)))
            })
            .collect();
        let (off, _) = watch::channel(0);
        Ai(Arc::new(Inner {
            config,
            client: api::client(),
            shared: Mutex::new(Shared {
                saved,
                tools,
                keys: BTreeMap::new(),
                key_edits: 0,
                tested: Tested::Never,
                look: 0,
                pick_first: false,
            }),
            off,
            permits: Semaphore::new(AT_ONCE),
            version: AtomicU64::new(0),
            save_failed: AtomicBool::new(false),
        }))
    }

    /// Whether the AI switch is on.
    pub fn is_on(&self) -> bool {
        self.shared().saved.on
    }

    /// Turns the switch on or off. Off stops every request and sign-in check in progress. On
    /// looks for the tools, and when that is done picks the first signed-in row as the default
    /// if there is no default.
    pub fn set_on(&self, on: bool) {
        {
            let mut shared = self.shared();
            if shared.saved.on == on {
                return;
            }
            shared.saved.on = on;
            if !on {
                shared.look += 1;
                shared.pick_first = false;
                self.0
                    .off
                    .send_modify(|times| *times = times.wrapping_add(1));
            }
            self.save(&shared);
        }
        self.bump();
        if on {
            self.look(true);
        }
    }

    /// The tool or key every request goes to.
    pub fn default(&self) -> Option<Choice> {
        self.shared().saved.default
    }

    /// Makes `choice` the default. Ignored unless its row can be picked.
    pub fn set_default(&self, choice: Choice) {
        {
            let mut shared = self.shared();
            let can_be_picked = rows_of(&shared)
                .iter()
                .any(|row| row.choice == choice && row.state.can_be_picked());
            if !can_be_picked || shared.saved.default == Some(choice) {
                return;
            }
            shared.saved.default = Some(choice);
            self.save(&shared);
        }
        self.bump();
    }

    /// The rows of the AI page: Claude Code, Codex, then a row per saved key, or one
    /// [`State::NoKey`] row. This reads what is already known and touches nothing.
    pub fn rows(&self) -> Vec<Row> {
        rows_of(&self.shared())
    }

    /// Looks for the tools again and checks their sign-in and the saved keys, in the background.
    /// Does nothing while the switch is off.
    pub fn look_again(&self) {
        self.look(false);
    }

    /// Points `tool` at a program the user chose by hand.
    ///
    /// # Errors
    /// The sentence for the user when `path` isn't a file the user may run, or isn't an absolute
    /// path, which [`find`] would ignore.
    pub fn set_path(&self, tool: Tool, path: &Path) -> Result<(), String> {
        if !path.is_absolute() || !is_tool(path) {
            return Err(NOT_A_PROGRAM.to_owned());
        }
        {
            let mut shared = self.shared();
            shared.saved.paths.insert(tool, path.to_path_buf());
            shared
                .tools
                .insert(tool, Seen::at(Some(path.to_path_buf())));
            self.save(&shared);
        }
        self.bump();
        self.look_again();
        Ok(())
    }

    /// Saves what was typed as `provider`'s key, replacing any earlier one. This writes the
    /// Keychain on the caller's thread, and may block as signing in does. The default is left as
    /// it is.
    ///
    /// # Errors
    /// What [`checked`] refuses, and [`KeyError::Store`] when the Keychain can't be written.
    pub fn save_key(&self, provider: Provider, typed: &str) -> Result<(), KeyError> {
        let key = checked(typed)?;
        self.0.config.keys.set(provider, &key)?;
        {
            let mut shared = self.shared();
            shared.keys.insert(provider, ending(&key));
            shared.key_edits += 1;
        }
        self.bump();
        Ok(())
    }

    /// Removes `provider`'s key, on the caller's thread. If it was the default, nothing is
    /// chosen afterwards. A key the Keychain wouldn't remove stays as it was.
    pub fn remove_key(&self, provider: Provider) {
        if let Err(error) = self.0.config.keys.delete(provider) {
            log::warn!("the {} key wasn't removed: {error}", provider.name());
            return;
        }
        {
            let mut shared = self.shared();
            shared.keys.remove(&provider);
            shared.key_edits += 1;
            if shared.saved.default == Some(Choice::Key(provider)) {
                shared.saved.default = None;
                self.save(&shared);
            }
        }
        self.bump();
    }

    /// Asks the default and returns its whole answer. Text that is empty or all white space is
    /// answered with an empty answer, and nothing is asked.
    ///
    /// Dropping the future cancels the request and kills the tool. So does turning the switch
    /// off, and the future then returns [`AiError::Off`].
    pub fn ask(
        &self,
        request: Request,
    ) -> impl Future<Output = Result<String, AiError>> + Send + 'static + use<> {
        let ai = self.clone();
        async move { ai.asked(request).await.map(|(_, answer)| answer) }
    }

    /// Asks the default to reply with one word, in the background, for [`Ai::tested`] to show.
    /// Does nothing while a test is running.
    pub fn test(&self) {
        {
            let mut shared = self.shared();
            if shared.tested == Tested::Running {
                return;
            }
            shared.tested = Tested::Running;
        }
        self.bump();
        let ai = self.clone();
        self.0.config.runtime.spawn(async move {
            let started = Instant::now();
            let request = Request {
                instructions: TEST_INSTRUCTIONS.to_owned(),
                text: TEST_TEXT.to_owned(),
            };
            let tested = match ai.asked(request).await {
                Ok((choice, _)) => Tested::Answered {
                    choice,
                    seconds: seconds(started.elapsed()),
                },
                Err(error) => Tested::Failed(error),
            };
            ai.shared().tested = tested;
            ai.bump();
        });
    }

    /// How the last test went.
    pub fn tested(&self) -> Tested {
        self.shared().tested.clone()
    }

    /// A number that goes up on every change, for the UI to know when to repaint.
    pub fn version(&self) -> u64 {
        self.0.version.load(Ordering::Relaxed)
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.0.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn bump(&self) {
        self.0.version.fetch_add(1, Ordering::Relaxed);
    }

    /// Writes `ai.json`. Called with the lock held, so the save that ends last is the newest.
    /// A failure is logged once and what is in memory stays in effect.
    fn save(&self, shared: &Shared) {
        let state = &self.0.config.state;
        if let Err(error) = shared.saved.save(state)
            && !self.0.save_failed.swap(true, Ordering::Relaxed)
        {
            log::warn!(
                "the AI settings couldn't be saved in {}: {error}",
                state.display()
            );
        }
    }

    /// The whole environment the tool at `path` is started with. Its `PATH` begins with the
    /// tool's own folders, so it differs from tool to tool.
    fn env(&self, path: &Path) -> Env {
        let config = &self.0.config;
        Env {
            home: config.home.clone(),
            user: config.user.clone(),
            path: tool_path(path, &config.folders),
        }
    }

    /// Runs `change` on what is shared, if look number `look` is still the newest and the switch
    /// is still on.
    fn during<T>(&self, look: u64, change: impl FnOnce(&mut Shared) -> T) -> Option<T> {
        let mut shared = self.shared();
        (shared.saved.on && shared.look == look).then(|| change(&mut shared))
    }

    /// Starts a look in the background, if the switch is on. `pick` asks it to pick a default.
    fn look(&self, pick: bool) {
        let look = {
            let mut shared = self.shared();
            if !shared.saved.on {
                return;
            }
            shared.look += 1;
            shared.pick_first |= pick;
            for seen in shared.tools.values_mut() {
                if seen.path.is_some() {
                    seen.state = State::Unchecked;
                }
            }
            shared.look
        };
        self.bump();
        self.0.config.runtime.spawn(self.clone().looking(look));
    }

    /// Look number `look`: finds each tool, asks each one found whether it is signed in, and
    /// reads which keys are saved. Turning the switch off stops it and kills the checks.
    async fn looking(self, look: u64) {
        // Listening comes before the switch is read, so turning off can't slip between the two.
        let mut off = self.0.off.subscribe();
        let Some(by_hand) = self.during(look, |shared| shared.saved.paths.clone()) else {
            return;
        };
        let found = Tool::ALL.map(|tool| {
            let by_hand = by_hand.get(&tool).map(PathBuf::as_path);
            (tool, find(tool, by_hand, &self.0.config.folders))
        });
        let placed = self.during(look, |shared| {
            for (tool, path) in &found {
                shared.tools.insert(*tool, Seen::at(path.clone()));
            }
        });
        if placed.is_none() {
            return;
        }
        self.bump();

        let [claude, codex] = &found;
        let checks = async {
            tokio::join!(
                self.read_keys(look),
                self.check(look, claude),
                self.check(look, codex),
            );
        };
        tokio::select! {
            biased;
            _ = off.changed() => return,
            () = checks => {}
        }

        let picked = self.during(look, |shared| {
            if !std::mem::take(&mut shared.pick_first) || shared.saved.default.is_some() {
                return false;
            }
            let first = rows_of(shared)
                .into_iter()
                .find(|row| matches!(row.state, State::SignedIn | State::Key { .. }));
            let Some(first) = first else {
                return false;
            };
            shared.saved.default = Some(first.choice);
            self.save(shared);
            true
        });
        if picked == Some(true) {
            self.bump();
        }
    }

    /// Asks one found tool whether it is signed in, and keeps what it says.
    async fn check(&self, look: u64, (tool, path): &(Tool, Option<PathBuf>)) {
        let Some(path) = path else {
            return;
        };
        let program = status_program(*tool, path);
        let state = match run(program, &self.env(path), self.0.config.status_limit).await {
            Ok(output) => match read_status(*tool, &output) {
                SignIn::SignedIn => State::SignedIn,
                SignIn::NotSignedIn => State::NotSignedIn,
                SignIn::Unknown => State::CouldNotCheck,
            },
            Err(_) => State::CouldNotCheck,
        };
        let seen = Seen {
            path: Some(path.clone()),
            state,
        };
        let placed = self.during(look, |shared| {
            shared.tools.insert(*tool, seen);
        });
        if placed.is_some() {
            self.bump();
        }
    }

    /// Reads which keys are saved, off the caller's thread, and keeps their endings.
    async fn read_keys(&self, look: u64) {
        let Some(edits) = self.during(look, |shared| shared.key_edits) else {
            return;
        };
        let keys = Arc::clone(&self.0.config.keys);
        let reading = self.0.config.runtime.spawn_blocking(move || {
            Provider::ALL.map(|provider| {
                (
                    provider,
                    keys.get(provider).map(|key| key.as_deref().map(ending)),
                )
            })
        });
        let Ok(read) = reading.await else {
            return;
        };
        let placed = self.during(look, |shared| {
            // A key saved or removed since the read began is newer than what was read.
            if shared.key_edits != edits {
                return;
            }
            for (provider, key) in read {
                match key {
                    Ok(Some(ending)) => {
                        shared.keys.insert(provider, ending);
                    }
                    Ok(None) => {
                        shared.keys.remove(&provider);
                    }
                    // What was known before stays.
                    Err(error) => {
                        log::warn!("the {} key couldn't be read: {error}", provider.name());
                    }
                }
            }
        });
        if placed.is_some() {
            self.bump();
        }
    }

    /// The one place a request is answered. Its first step is the switch.
    async fn asked(&self, request: Request) -> Result<(Choice, String), AiError> {
        // Listening comes before the switch is read, so turning off can't slip between the two.
        let mut off = self.0.off.subscribe();
        let (choice, model) = {
            let shared = self.shared();
            if !shared.saved.on {
                return Err(AiError::Off);
            }
            let choice = shared.saved.default.ok_or(AiError::NothingChosen)?;
            (choice, shared.saved.models.get(&choice).cloned())
        };
        let text_chars = request.text.chars().count();
        if text_chars > MAX_TEXT {
            return Err(AiError::TooLong);
        }
        if request.text.trim().is_empty() {
            return Ok((choice, String::new()));
        }

        let logged = Logged {
            choice,
            started: Instant::now(),
            text_chars,
            done: false,
        };
        let outcome = tokio::select! {
            biased;
            _ = off.changed() => Err(AiError::Off),
            answer = self.answer(choice, model.as_deref(), &request) => answer,
        };
        logged.end(&outcome);
        outcome.map(|answer| (choice, answer))
    }

    /// Waits for one of the two places, then asks `choice` and nothing else.
    async fn answer(
        &self,
        choice: Choice,
        model: Option<&str>,
        request: &Request,
    ) -> Result<String, AiError> {
        let _permit = self
            .0
            .permits
            .acquire()
            .await
            .map_err(|_| AiError::Cancelled)?;
        match choice {
            Choice::Tool(tool) => {
                // Found afresh: the tool may have gone since it was chosen.
                let by_hand = self.shared().saved.paths.get(&tool).cloned();
                let path = find(tool, by_hand.as_deref(), &self.0.config.folders)
                    .ok_or(AiError::NotFound(choice))?;
                let program = ask_program(tool, &path, request, model)?;
                match run(program, &self.env(&path), self.0.config.ask_limit).await {
                    Ok(output) => read_answer(tool, &output),
                    Err(RunError::TimedOut) => Err(AiError::TimedOut(choice)),
                    // It started. Whatever went wrong after that, it isn't that it wasn't found.
                    Err(RunError::TooMuch | RunError::Wait(_)) => {
                        Err(AiError::Failed(choice, NO_ANSWER.to_owned()))
                    }
                    Err(RunError::Start(_)) if path.exists() => {
                        Err(AiError::Failed(choice, NOT_STARTED.to_owned()))
                    }
                    Err(RunError::Start(_)) => Err(AiError::NotFound(choice)),
                }
            }
            Choice::Key(provider) => {
                let keys = Arc::clone(&self.0.config.keys);
                let reading = self
                    .0
                    .config
                    .runtime
                    .spawn_blocking(move || keys.get(provider));
                let key = match reading.await {
                    Ok(Ok(Some(key))) => key,
                    Ok(Ok(None)) => return Err(AiError::NotFound(choice)),
                    Ok(Err(_)) | Err(_) => {
                        return Err(AiError::Failed(choice, KEY_UNREAD.to_owned()));
                    }
                };
                let asking = api::ask(
                    &self.0.client,
                    &self.0.config.endpoints,
                    provider,
                    &key,
                    model,
                    request,
                );
                tokio::time::timeout(self.0.config.ask_limit, asking)
                    .await
                    .unwrap_or(Err(AiError::TimedOut(choice)))
            }
        }
    }
}

/// The rows, from what is known.
fn rows_of(shared: &Shared) -> Vec<Row> {
    let chosen = |choice: Choice| shared.saved.default == Some(choice);
    let mut rows: Vec<Row> = Tool::ALL
        .into_iter()
        .map(|tool| {
            let choice = Choice::Tool(tool);
            let seen = shared.tools.get(&tool);
            Row {
                choice,
                state: seen.map_or(State::NotFound, |seen| seen.state.clone()),
                path: seen.and_then(|seen| seen.path.clone()),
                chosen: chosen(choice),
            }
        })
        .collect();
    if shared.keys.is_empty() {
        rows.push(Row {
            choice: Choice::Key(Provider::Anthropic),
            state: State::NoKey,
            path: None,
            chosen: false,
        });
    }
    for provider in Provider::ALL {
        if let Some(ending) = shared.keys.get(&provider) {
            let choice = Choice::Key(provider);
            rows.push(Row {
                choice,
                state: State::Key {
                    ending: ending.clone(),
                },
                path: None,
                chosen: chosen(choice),
            });
        }
    }
    rows
}

/// `took` in whole seconds, rounded up, and never none.
fn seconds(took: Duration) -> u64 {
    u64::try_from(took.as_millis().div_ceil(1000))
        .unwrap_or(u64::MAX)
        .max(1)
}

/// The one line logged per request: what was asked, how it ended, how long it took and how long
/// the text and the answer were, in characters. It has no word of the text, the instructions, the
/// answer or a tool's own message in it.
pub fn log_line(
    choice: Choice,
    outcome: &Result<String, AiError>,
    took: Duration,
    text_chars: usize,
) -> String {
    let (ended, answer_chars) = match outcome {
        Ok(answer) => ("ok", answer.chars().count()),
        Err(error) => (variant(error), 0),
    };
    format!(
        "ai: {choice:?} {ended} in {} ms, {text_chars} in, {answer_chars} out",
        took.as_millis()
    )
}

/// The name of `error`'s variant, without what it carries.
fn variant(error: &AiError) -> &'static str {
    match error {
        AiError::Off => "Off",
        AiError::NothingChosen => "NothingChosen",
        AiError::NotFound(_) => "NotFound",
        AiError::NotSignedIn(_) => "NotSignedIn",
        AiError::TimedOut(_) => "TimedOut",
        AiError::TooLong => "TooLong",
        AiError::Cancelled => "Cancelled",
        AiError::Failed(..) => "Failed",
    }
}

/// Logs a request's one line when it ends, or as `Cancelled` when its future is dropped first.
struct Logged {
    choice: Choice,
    started: Instant,
    text_chars: usize,
    done: bool,
}

impl Logged {
    fn end(mut self, outcome: &Result<String, AiError>) {
        self.done = true;
        self.log(outcome);
    }

    fn log(&self, outcome: &Result<String, AiError>) {
        let line = log_line(
            self.choice,
            outcome,
            self.started.elapsed(),
            self.text_chars,
        );
        log::info!("{line}");
    }
}

impl Drop for Logged {
    fn drop(&mut self) {
        if !self.done {
            self.log(&Err(AiError::Cancelled));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_s_seconds_are_rounded_up_and_never_none() {
        assert_eq!(seconds(Duration::ZERO), 1);
        assert_eq!(seconds(Duration::from_millis(40)), 1);
        assert_eq!(seconds(Duration::from_millis(1000)), 1);
        assert_eq!(seconds(Duration::from_millis(1001)), 2);
        assert_eq!(seconds(Duration::from_secs(90)), 90);
    }

    #[test]
    fn only_rows_that_may_work_can_be_picked() {
        let key = State::Key {
            ending: "ab12".to_owned(),
        };
        for state in [State::SignedIn, State::CouldNotCheck, State::Unchecked, key] {
            assert!(state.can_be_picked(), "{state:?}");
        }
        for state in [State::NotSignedIn, State::NotFound, State::NoKey] {
            assert!(!state.can_be_picked(), "{state:?}");
        }
    }

    #[test]
    fn every_error_is_logged_by_its_name_alone() {
        let claude = Choice::Tool(Tool::Claude);
        for (error, name) in [
            (AiError::Off, "Off"),
            (AiError::NothingChosen, "NothingChosen"),
            (AiError::NotFound(claude), "NotFound"),
            (AiError::NotSignedIn(claude), "NotSignedIn"),
            (AiError::TimedOut(claude), "TimedOut"),
            (AiError::TooLong, "TooLong"),
            (AiError::Cancelled, "Cancelled"),
            (AiError::Failed(claude, "dear maya".to_owned()), "Failed"),
        ] {
            let line = log_line(claude, &Err(error), Duration::from_millis(7), 9);
            assert_eq!(
                line,
                format!("ai: Tool(Claude) {name} in 7 ms, 9 in, 0 out")
            );
        }
    }
}
