//! The `Ai` handle: the switch, the default, the rows of the AI page, and asking.
//!
//! The app holds one [`Ai`] and clones it for every window and account. Every request goes
//! through [`Ai::ask`], whose first step is the switch, and nothing else in Exo starts a tool or
//! calls an AI service. While the switch is off nothing here starts a program or reads the
//! Keychain. A request goes to the default and to nothing else: when the default fails, the
//! request fails.
//!
//! The agent's runs go through [`Ai::run`], which is the same in all of that: the switch first,
//! one of the same two places, the default and nothing else. It is also the only thing that
//! opens a run's tool server.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::{Semaphore, mpsc, watch};

use crate::agent::program::{self, EXO_TOOLS, MCP_FILE};
use crate::agent::server::{self, Called, Server};
use crate::agent::stream::{self, Line};
use crate::agent::{self, Done, Step, Steps};
use crate::api::{self, Endpoints};
use crate::find::{find, is_tool, tool_path};
use crate::key::{KeyError, KeyStore, checked, ending};
use crate::run::{self, Env, MAX_ANSWER, RunError, run_unless};
use crate::tools::{
    NO_ANSWER, SignIn, ask_program, failure, first_line, read_answer, read_status, status_program,
};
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

/// How many lines a run's program has printed that [`Ai::run`] hasn't read yet, at most. The
/// program's output isn't read further while that many wait.
const LINES_AHEAD: usize = 64;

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
    /// How long a request may take, from when it is asked: its wait for one of the two places,
    /// the Keychain read and the tool or service. The app uses [`crate::tools::ASK_LIMIT`].
    pub ask_limit: Duration,
    /// Called each time [`Ai::version`] goes up, from whichever thread changed something and
    /// with nothing locked. The app wakes its window here, since the tools answer in the
    /// background.
    pub changed: Arc<dyn Fn() + Send + Sync>,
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
    /// The tool is there and its sign-in has never been checked. A row that has been checked
    /// keeps what it said while it is checked again.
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
    /// Whether the user pointed at this tool's program by hand ([`Ai::set_path`]), which
    /// [`Ai::clear_path`] undoes. It stays so when that program has gone and `path` is one the
    /// search found.
    pub by_hand: bool,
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
    /// Counts the times the switch was turned off, and [`Ai::stop`]. Every request and sign-in
    /// check listens.
    off: watch::Sender<u64>,
    /// The number of the newest look. An older look listens, and ends when it isn't the newest.
    newest: watch::Sender<u64>,
    /// `Shared::test_run` as it is now. A running test listens, and ends when the number has
    /// gone past its own: its tool is killed and its place is free again.
    newest_test: watch::Sender<u64>,
    permits: Semaphore,
    version: AtomicU64,
    save_failed: AtomicBool,
    /// Set for good by [`Ai::stop`].
    stopped: AtomicBool,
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
    /// Goes up when a test starts and when `tested` is reset, so a test that is running at a
    /// reset is ended and doesn't show.
    test_run: u64,
    /// The number of the newest look. An older look's findings are dropped.
    look: u64,
    /// Whether the newest look is still running.
    looking: bool,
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
        let (newest, _) = watch::channel(0);
        let (newest_test, _) = watch::channel(0);
        Ai(Arc::new(Inner {
            config,
            client: api::client(),
            shared: Mutex::new(Shared {
                saved,
                tools,
                keys: BTreeMap::new(),
                key_edits: 0,
                tested: Tested::Never,
                test_run: 0,
                look: 0,
                looking: false,
                pick_first: false,
            }),
            off,
            newest,
            newest_test,
            permits: Semaphore::new(AT_ONCE),
            version: AtomicU64::new(0),
            save_failed: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }))
    }

    /// Whether the AI switch is on.
    pub fn is_on(&self) -> bool {
        self.shared().saved.on
    }

    /// Turns the switch on or off. Off stops every request and sign-in check in progress. On
    /// looks for the tools, and when that is done picks the first signed-in row as the default
    /// if there is no default. Either way, how the last test went is forgotten, and a test still
    /// running is ended.
    pub fn set_on(&self, on: bool) {
        {
            let mut shared = self.shared();
            if shared.saved.on == on {
                return;
            }
            shared.saved.on = on;
            self.forget_test(&mut shared);
            if !on {
                self.cancel(&mut shared);
            }
            self.save(&shared);
        }
        self.bump();
        if on {
            self.look(true);
        }
    }

    /// Stops this handle and every clone of it for good, for when the app quits: every request
    /// and sign-in check in progress is cancelled as turning the switch off cancels it, every
    /// later [`Ai::ask`] is [`AiError::Off`], and [`Ai::test`] and [`Ai::look_again`] do
    /// nothing. The switch itself is left as it is, in memory and in `ai.json`.
    ///
    /// Then every tool still running is killed with [`run::kill_all`], before this returns. That
    /// doesn't wait for a future to be dropped, which quitting never does. It kills the tools of
    /// every `Ai` in the process, and the app has one. Calling this again does the same and
    /// harms nothing.
    pub fn stop(&self) {
        self.0.stopped.store(true, Ordering::SeqCst);
        {
            let mut shared = self.shared();
            self.cancel(&mut shared);
        }
        run::kill_all();
    }

    /// Whether [`Ai::stop`] was called.
    fn is_stopped(&self) -> bool {
        self.0.stopped.load(Ordering::SeqCst)
    }

    /// Ends every request and look in progress. Called with the lock held.
    fn cancel(&self, shared: &mut Shared) {
        shared.look += 1;
        shared.looking = false;
        shared.pick_first = false;
        self.0
            .off
            .send_modify(|times| *times = times.wrapping_add(1));
    }

    /// Forgets how the last test went. One still running is ended as turning the switch off
    /// would end it, its tool killed and its place given back, and no other request is touched.
    /// Called with the lock held.
    fn forget_test(&self, shared: &mut Shared) {
        shared.tested = Tested::Never;
        shared.test_run += 1;
        // Sent with the lock held, so the numbers go out in order. A running test ends here.
        self.0.newest_test.send_replace(shared.test_run);
    }

    /// The tool or key every request goes to.
    pub fn default(&self) -> Option<Choice> {
        self.shared().saved.default
    }

    /// Makes `choice` the default. Ignored unless its row can be picked. How the last test went
    /// is forgotten, and a test still running is ended: it was another row's.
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
            self.forget_test(&mut shared);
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
    /// A look still running is ended, with the programs it started. Does nothing while the
    /// switch is off.
    pub fn look_again(&self) {
        self.look(false);
    }

    /// Whether a look is running: the tools' sign-in or the saved keys are being checked.
    pub fn is_looking(&self) -> bool {
        self.shared().looking
    }

    /// Points `tool` at a program the user chose by hand. If `tool` is the default, how the last
    /// test went is forgotten: it was another program's.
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
            if shared.saved.default == Some(Choice::Tool(tool)) {
                self.forget_test(&mut shared);
            }
            self.save(&shared);
        }
        self.bump();
        self.look_again();
        Ok(())
    }

    /// Forgets the program the user pointed `tool` at by hand, so the tool is the one the search
    /// finds, and looks again. If `tool` is the default, how the last test went is forgotten.
    /// Does nothing for a tool with no such path.
    pub fn clear_path(&self, tool: Tool) {
        let found = find(tool, None, &self.0.config.folders);
        {
            let mut shared = self.shared();
            if shared.saved.paths.remove(&tool).is_none() {
                return;
            }
            shared.tools.insert(tool, Seen::at(found));
            if shared.saved.default == Some(Choice::Tool(tool)) {
                self.forget_test(&mut shared);
            }
            self.save(&shared);
        }
        self.bump();
        self.look_again();
    }

    /// Saves what was typed as `provider`'s key, replacing any earlier one. This writes the
    /// Keychain on the caller's thread, and may block as signing in does. The default is left as
    /// it is. If it is this key, how the last test went is forgotten: it was the earlier key's.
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
            if shared.saved.default == Some(Choice::Key(provider)) {
                self.forget_test(&mut shared);
            }
        }
        self.bump();
        Ok(())
    }

    /// Removes `provider`'s key, on the caller's thread, which may block as signing in does. If
    /// it was the default, nothing is chosen afterwards and how the last test went is forgotten.
    ///
    /// # Errors
    /// [`KeyError::Store`] when the Keychain wouldn't remove it. The key then stays as it was,
    /// and so do its row and the default.
    pub fn remove_key(&self, provider: Provider) -> Result<(), KeyError> {
        self.0.config.keys.delete(provider)?;
        {
            let mut shared = self.shared();
            shared.keys.remove(&provider);
            shared.key_edits += 1;
            if shared.saved.default == Some(Choice::Key(provider)) {
                shared.saved.default = None;
                self.forget_test(&mut shared);
                self.save(&shared);
            }
        }
        self.bump();
        Ok(())
    }

    /// Asks the default and returns its whole answer. Text that is empty or all white space is
    /// answered with an empty answer, and nothing is asked.
    ///
    /// Two requests run at a time and one more waits. The default is read when the request
    /// starts, not when it is asked, so one that waited goes to what is the default by then. The
    /// time a request gets ([`Config::ask_limit`]) counts from when it is asked, and one whose
    /// time is up when its turn comes starts nothing.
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
        if self.is_stopped() {
            return;
        }
        let test_run = {
            let mut shared = self.shared();
            if shared.tested == Tested::Running {
                return;
            }
            shared.tested = Tested::Running;
            shared.test_run += 1;
            self.0.newest_test.send_replace(shared.test_run);
            shared.test_run
        };
        self.bump();
        let ai = self.clone();
        self.0.config.runtime.spawn(async move {
            let started = Instant::now();
            let request = Request {
                instructions: TEST_INSTRUCTIONS.to_owned(),
                text: TEST_TEXT.to_owned(),
            };
            // Whatever the number is by now, it is seen: a test forgotten already ends at once.
            let mut newest = ai.0.newest_test.subscribe();
            // Leaving here drops the request, and a dropped request kills its tool and gives
            // its place back. A forgotten test has nothing to show.
            let asked = tokio::select! {
                biased;
                () = newer_than(&mut newest, test_run) => return,
                asked = ai.asked(request) => asked,
            };
            let tested = match asked {
                Ok((choice, _)) => Tested::Answered {
                    choice,
                    seconds: seconds(started.elapsed()),
                },
                Err(error) => Tested::Failed(error),
            };
            // A test forgotten just as it ended doesn't show either.
            let shown = {
                let mut shared = ai.shared();
                let newest = shared.test_run == test_run;
                if newest {
                    shared.tested = tested;
                }
                newest
            };
            if shown {
                ai.bump();
            }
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

    /// Counts a change and tells the app of it. Never called with the lock held.
    fn bump(&self) {
        self.0.version.fetch_add(1, Ordering::Relaxed);
        // Once stopped, the app is quitting and has no window to wake.
        if !self.is_stopped() {
            (self.0.config.changed)();
        }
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
    /// A row keeps what it says until the look has its answer, so a row that isn't signed in
    /// can't be picked meanwhile.
    fn look(&self, pick: bool) {
        if self.is_stopped() {
            return;
        }
        let look = {
            let mut shared = self.shared();
            if !shared.saved.on {
                return;
            }
            shared.look += 1;
            shared.looking = true;
            shared.pick_first |= pick;
            // Sent with the lock held, so the numbers go out in order. An older look ends here.
            self.0.newest.send_replace(shared.look);
            shared.look
        };
        self.bump();
        self.0.config.runtime.spawn(self.clone().looking(look));
    }

    /// Look number `look`, from start to end, whichever way it ends.
    async fn looking(self, look: u64) {
        self.looked(look).await;
        let ended = self.during(look, |shared| shared.looking = false);
        if ended.is_some() {
            self.bump();
        }
    }

    /// Look number `look`: finds each tool, asks each one found whether it is signed in, and
    /// reads which keys are saved. Turning the switch off, or a newer look, stops it and kills
    /// the checks.
    async fn looked(&self, look: u64) {
        // Listening comes before the switch is read, so turning off can't slip between the two.
        let mut off = self.0.off.subscribe();
        let mut newest = self.0.newest.subscribe();
        let Some(by_hand) = self.during(look, |shared| shared.saved.paths.clone()) else {
            return;
        };
        let found = Tool::ALL.map(|tool| {
            let by_hand = by_hand.get(&tool).map(PathBuf::as_path);
            (tool, find(tool, by_hand, &self.0.config.folders))
        });
        let placed = self.during(look, |shared| {
            for (tool, path) in &found {
                // A tool that is where it was keeps what it said until its check ends.
                let moved = shared.tools.get(tool).is_none_or(|seen| seen.path != *path);
                if moved {
                    shared.tools.insert(*tool, Seen::at(path.clone()));
                }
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
        // Leaving here drops the checks, and a dropped check kills its program.
        tokio::select! {
            biased;
            _ = off.changed() => return,
            () = newer_than(&mut newest, look) => return,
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
            self.forget_test(shared);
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
        let limit = self.0.config.status_limit;
        let state = match run_unless(program, &self.env(path), limit, &self.0.stopped).await {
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
        if self.is_stopped() || !self.is_on() {
            return Err(AiError::Off);
        }
        let text_chars = request.text.chars().count();
        if text_chars > MAX_TEXT {
            return Err(AiError::TooLong);
        }
        if request.text.trim().is_empty() {
            let choice = self.default().ok_or(AiError::NothingChosen)?;
            return Ok((choice, String::new()));
        }

        let logged = Logged {
            chosen: Mutex::new(None),
            started: Instant::now(),
            text_chars,
            done: false,
        };
        let outcome = tokio::select! {
            biased;
            _ = off.changed() => Err(AiError::Off),
            answer = self.answer(&request, &logged.chosen) => answer,
        };
        let choice = logged.choice();
        logged.end(&outcome);
        match (outcome, choice) {
            (Ok(answer), Some(choice)) => Ok((choice, answer)),
            // An answer always has the choice that gave it.
            (Ok(_), None) => Err(AiError::NothingChosen),
            (Err(error), _) => Err(error),
        }
    }

    /// Waits for one of the two places, reads the default, and asks it and nothing else, all
    /// within the one time a request gets. `chosen` is told the default once it is read.
    async fn answer(
        &self,
        request: &Request,
        chosen: &Mutex<Option<Choice>>,
    ) -> Result<String, AiError> {
        let deadline = tokio::time::Instant::now() + self.0.config.ask_limit;
        let work = async {
            let _permit = self
                .0
                .permits
                .acquire()
                .await
                .map_err(|_| AiError::Cancelled)?;
            // Read now and not when asked: a request that waited goes to today's default.
            let (choice, model) = self.chosen_now()?;
            *chosen.lock().unwrap_or_else(PoisonError::into_inner) = Some(choice);
            // Its time ran out as it got its place: nothing is built or started, and no key is
            // read.
            if deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .is_zero()
            {
                return Err(AiError::TimedOut(choice));
            }
            self.ask_choice(choice, model.as_deref(), request, deadline)
                .await
        };
        match tokio::time::timeout_at(deadline, work).await {
            Ok(outcome) => outcome,
            Err(_) => {
                // Still waiting for a place: it would have gone to what is the default now.
                let known = *chosen.lock().unwrap_or_else(PoisonError::into_inner);
                match known.or_else(|| self.default()) {
                    Some(choice) => Err(AiError::TimedOut(choice)),
                    None => Err(AiError::NothingChosen),
                }
            }
        }
    }

    /// The default and the model saved for it, as they are now.
    fn chosen_now(&self) -> Result<(Choice, Option<String>), AiError> {
        let shared = self.shared();
        if !shared.saved.on {
            return Err(AiError::Off);
        }
        let choice = shared.saved.default.ok_or(AiError::NothingChosen)?;
        Ok((choice, shared.saved.models.get(&choice).cloned()))
    }

    /// Asks `choice` and nothing else, until `deadline`.
    async fn ask_choice(
        &self,
        choice: Choice,
        model: Option<&str>,
        request: &Request,
        deadline: tokio::time::Instant,
    ) -> Result<String, AiError> {
        match choice {
            Choice::Tool(tool) => {
                // Found afresh: the tool may have gone since it was chosen.
                let by_hand = self.shared().saved.paths.get(&tool).cloned();
                let path = find(tool, by_hand.as_deref(), &self.0.config.folders)
                    .ok_or(AiError::NotFound(choice))?;
                let program = ask_program(tool, &path, request, model)?;
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                match run_unless(program, &self.env(&path), left, &self.0.stopped).await {
                    Ok(output) => read_answer(tool, &output),
                    Err(RunError::TimedOut) => Err(AiError::TimedOut(choice)),
                    Err(RunError::Stopped) => Err(AiError::Off),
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
                // The caller's limit covers this, with the Keychain read above.
                api::ask(
                    &self.0.client,
                    &self.0.config.endpoints,
                    provider,
                    &key,
                    model,
                    request,
                )
                .await
            }
        }
    }
}

impl Ai {
    /// Starts a run of the agent on the default: Claude Code with no tools of its own and one
    /// tool server, the run's ([`agent::Run::tools`]). What it does comes back a step at a time,
    /// ending with one [`Step::Done`] or one [`Step::Failed`].
    ///
    /// A run goes the way a request does ([`Ai::ask`]). Its first step is the switch, and with
    /// the switch off nothing is started. It takes one of the two places requests run in, and
    /// keeps it to its end. The default is read when the run has its place. A default that
    /// can't run the agent ([`agent::runs`]) fails the run, and nothing else is tried. A last
    /// turn that is empty or all white space is done at once, with an empty answer.
    ///
    /// A run has no time limit as a whole. It is stopped when nothing comes from it for
    /// [`agent::Limits::idle`], not counting the time its tool calls take, which is at most
    /// [`agent::Limits::tool_limit`] a call, and it is told to answer once it has made
    /// [`agent::Limits::tool_calls`] calls.
    ///
    /// Nothing is taken from the program before its first line has shown that it started with
    /// Email's tools and no others and reached Email's tool server: no text, no answer, and no
    /// tool call is run. A program that says or calls anything before that, or ever calls a
    /// tool that isn't Email's, is killed, and the run fails with [`agent::EXTRA_TOOLS`]. A run
    /// that writes more than [`MAX_ANSWER`] fails as a request that printed too much does.
    ///
    /// Dropping what this returns stops the run and kills the program. So does turning the
    /// switch off, and [`Ai::stop`], and the run then ends as [`AiError::Off`]. The run's task is
    /// on [`Config::runtime`].
    pub fn run(&self, run: agent::Run) -> Steps {
        let (steps, receiver) = mpsc::unbounded_channel();
        let ai = self.clone();
        let task = self
            .0
            .config
            .runtime
            .spawn(async move { ai.ran(run, steps).await });
        Steps::new(receiver, task.abort_handle())
    }

    /// One run from the switch to its last step, which is the one thing always sent.
    async fn ran(&self, asked: agent::Run, steps: mpsc::UnboundedSender<Step>) {
        // Listening comes before the switch is read, so turning off can't slip between the two.
        let mut off = self.0.off.subscribe();
        if self.is_stopped() || !self.is_on() {
            let _ = steps.send(Step::Failed(AiError::Off));
            return;
        }
        let question = asked.messages.last().map_or("", |last| last.text.as_str());
        if question.trim().is_empty() {
            let ended = match self.default() {
                Some(_) => Step::Done(Done {
                    text: String::new(),
                    hit_step_limit: false,
                }),
                None => Step::Failed(AiError::NothingChosen),
            };
            let _ = steps.send(ended);
            return;
        }

        let logged = RunLogged::start(&asked);
        // Leaving the second branch drops the run, and a dropped run kills its program.
        let ended = tokio::select! {
            biased;
            _ = off.changed() => Err(AiError::Off),
            ended = self.running(&asked, &steps, &logged) => ended,
        };
        logged.end(&ended);
        let _ = steps.send(match ended {
            Ok(done) => Step::Done(done),
            Err(error) => Step::Failed(error),
        });
    }

    /// Waits for one of the two places, reads the default, starts the tool server and the
    /// program, and follows the run to its end. Every step but the last is sent to `steps`.
    async fn running(
        &self,
        asked: &agent::Run,
        steps: &mpsc::UnboundedSender<Step>,
        logged: &RunLogged,
    ) -> Result<Done, AiError> {
        let _permit = self
            .0
            .permits
            .acquire()
            .await
            .map_err(|_| AiError::Cancelled)?;
        // Read now and not when asked, as a request's is.
        let (choice, model) = self.chosen_now()?;
        logged.chose(choice);
        let tool = match choice {
            Choice::Tool(tool) if agent::runs(choice) => tool,
            _ => return Err(AiError::Failed(choice, agent::NOT_YET.to_owned())),
        };
        // Found afresh: the tool may have gone since it was chosen.
        let by_hand = self.shared().saved.paths.get(&tool).cloned();
        let path = find(tool, by_hand.as_deref(), &self.0.config.folders)
            .ok_or(AiError::NotFound(choice))?;
        let program = program::claude(&path, asked, model.as_deref())?;

        let not_started = || AiError::Failed(choice, NOT_STARTED.to_owned());
        let dir = run::folder().map_err(|_| not_started())?;
        let (called, mut calls) = mpsc::unbounded_channel();
        // The tool server runs no call until this says the program passed its check.
        let (checked, passed) = watch::channel(false);
        // A folder too deep for a socket ends the run here, before any program is started.
        let server = Server::start(
            dir.path(),
            Arc::clone(&asked.tools),
            asked.limits,
            called,
            passed,
        )
        .map_err(|_| AiError::Failed(choice, agent::NO_TOOL_SERVER.to_owned()))?;
        write_private(&dir.path().join(MCP_FILE), &server::config(server.socket()))
            .map_err(|_| not_started())?;
        let _ = steps.send(Step::Started(choice));

        let (printed, mut lines) = mpsc::channel(LINES_AHEAD);
        let env = self.env(&path);
        let program = run::stream(program, &env, dir, &self.0.stopped, printed);
        let idle = tokio::time::sleep(asked.limits.idle);
        tokio::pin!(program, idle);
        let mut progress = Progress {
            choice,
            steps,
            logged,
            text: String::new(),
            written: 0,
            under_way: 0,
            refused: 0,
            unusable: 0,
            checked,
        };
        // Leaving this function drops the program's future, which kills the program, and the
        // server, which closes the socket.
        let output = loop {
            let ended = tokio::select! {
                biased;
                // A call's report comes first: it was made before anything printed after it.
                Some(call) = calls.recv() => progress.called(call),
                Some(line) = lines.recv() => progress.printed(&line),
                output = &mut program => break output,
                // The time a tool call takes inside Email isn't the program's quiet, and the
                // tool server ends a call that takes too long.
                () = &mut idle, if progress.under_way == 0 => {
                    Some(Err(AiError::Failed(choice, agent::WENT_QUIET.to_owned())))
                }
            };
            if let Some(ended) = ended {
                return ended;
            }
            idle.as_mut()
                .reset(tokio::time::Instant::now() + asked.limits.idle);
        };

        // The program has ended. What it was told and what it printed last may still wait.
        while let Ok(call) = calls.try_recv() {
            if let Some(ended) = progress.called(call) {
                return ended;
            }
        }
        while let Some(line) = lines.recv().await {
            if let Some(ended) = progress.printed(&line) {
                return ended;
            }
        }
        match output {
            // It ended without a result. Standard error is all there is to go by.
            Ok(output) => {
                let why = first_line(&String::from_utf8_lossy(&output.stderr));
                Err(failure(choice, why, None))
            }
            Err(RunError::Stopped) => Err(AiError::Off),
            // It started. Whatever went wrong after that, it isn't that it wasn't found.
            Err(RunError::TooMuch | RunError::Wait(_) | RunError::TimedOut) => {
                Err(AiError::Failed(choice, NO_ANSWER.to_owned()))
            }
            Err(RunError::Start(_)) if path.exists() => Err(not_started()),
            Err(RunError::Start(_)) => Err(AiError::NotFound(choice)),
        }
    }
}

/// What a run has done so far, and what each thing it does next means for it.
struct Progress<'r> {
    /// What the run is on.
    choice: Choice,
    /// Where its steps go.
    steps: &'r mpsc::UnboundedSender<Step>,
    /// The run's line in the log, which counts its tool calls.
    logged: &'r RunLogged,
    /// The newest text the program wrote.
    text: String,
    /// How much text the program has written in all, in bytes.
    written: usize,
    /// How many tool calls have started and not ended.
    under_way: usize,
    /// How many tool calls were refused because the run had made all it may.
    refused: usize,
    /// How many tool calls weren't run because they named no tool of Email's or were too long.
    unusable: usize,
    /// Whether the program's first line showed that it started with Email's tools and no
    /// others and reached Email's tool server. Until it holds `true`, nothing the program says
    /// is taken and the tool server runs no call.
    checked: watch::Sender<bool>,
}

impl Progress<'_> {
    /// Whether the program has passed the check of what it started with.
    fn is_checked(&self) -> bool {
        *self.checked.borrow()
    }

    /// The run's end for a reason of the run's own, `why`.
    fn failed(&self, why: &str) -> Option<Result<Done, AiError>> {
        Some(Err(AiError::Failed(self.choice, why.to_owned())))
    }

    /// Whether as many calls weren't run as end a run, and how it then ends. A run that went
    /// on calling after it was told to stop is done with what it wrote last. One that only
    /// asked for what the tool server couldn't take gave no answer.
    fn turned_away(&mut self) -> Option<Result<Done, AiError>> {
        if self.refused + self.unusable < agent::REFUSALS_BEFORE_END {
            return None;
        }
        if self.refused == 0 {
            return self.failed(NO_ANSWER);
        }
        Some(Ok(Done {
            text: std::mem::take(&mut self.text),
            hit_step_limit: true,
        }))
    }

    /// Takes what the tool server says of a call. `Some` when that ends the run: too many of
    /// its calls weren't run, or a call was run for a program that hadn't passed its check,
    /// which the tool server doesn't do.
    fn called(&mut self, call: Called) -> Option<Result<Done, AiError>> {
        match call {
            Called::Started {
                id,
                name,
                arguments,
            } => {
                if !self.is_checked() {
                    return self.failed(agent::EXTRA_TOOLS);
                }
                self.under_way += 1;
                self.logged.tools.fetch_add(1, Ordering::Relaxed);
                let _ = self.steps.send(Step::ToolStarted {
                    id,
                    name,
                    arguments,
                });
            }
            Called::Finished {
                id,
                ok,
                summary,
                cut_short,
            } => {
                self.under_way = self.under_way.saturating_sub(1);
                let _ = self.steps.send(Step::ToolFinished {
                    id,
                    ok,
                    summary,
                    cut_short,
                });
            }
            Called::Refused => {
                self.refused += 1;
                return self.turned_away();
            }
            Called::Unusable => {
                self.unusable += 1;
                return self.turned_away();
            }
            // Getting ready is progress, and nothing more.
            Called::Alive => {}
        }
        None
    }

    /// Takes a line the program printed. `Some` when that ends the run: its result; a first
    /// line that says the program has a tool that isn't Email's or didn't reach Email's; a
    /// turn, a tool's result or an answer before a first line that passed; a call of a tool
    /// that isn't Email's, at any time; or more text than a run may write.
    fn printed(&mut self, line: &[u8]) -> Option<Result<Done, AiError>> {
        match stream::claude(line) {
            Line::Init {
                tools,
                exo_connected,
            } => {
                if tools.iter().any(|tool| !tool.starts_with(EXO_TOOLS)) {
                    return self.failed(agent::EXTRA_TOOLS);
                }
                if !exo_connected {
                    return self.failed(agent::NO_TOOL_SERVER);
                }
                self.checked.send_replace(true);
                None
            }
            Line::Turn { text, calls } => {
                let own = calls.iter().any(|tool| !tool.starts_with(EXO_TOOLS));
                if own || !self.is_checked() {
                    return self.failed(agent::EXTRA_TOOLS);
                }
                // A turn with no text, such as a tool call, changes nothing.
                let text = text?;
                self.written = self.written.saturating_add(text.len());
                if self.written > MAX_ANSWER {
                    return self.failed(NO_ANSWER);
                }
                self.text.clone_from(&text);
                let _ = self.steps.send(Step::Text(text));
                None
            }
            Line::Returned if !self.is_checked() => self.failed(agent::EXTRA_TOOLS),
            Line::Result(Ok(_)) if !self.is_checked() => self.failed(agent::EXTRA_TOOLS),
            Line::Result(Ok(text)) if text.len() > MAX_ANSWER => self.failed(NO_ANSWER),
            Line::Result(Ok(text)) => Some(Ok(Done {
                text,
                hit_step_limit: self.refused > 0,
            })),
            // A program that couldn't start a run says why here, checked or not. It is a
            // failure either way, and nothing of the model's is taken from it.
            Line::Result(Err(error)) => Some(Err(error)),
            Line::Returned | Line::Other => None,
        }
    }
}

/// Writes `text` to a new file at `path` that only this user can read.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())
}

/// Ends once the number in `newest` is past `number`: a look newer than look `number` has
/// started, or test `number` was forgotten.
async fn newer_than(newest: &mut watch::Receiver<u64>, number: u64) {
    loop {
        let seen = *newest.borrow_and_update();
        if seen > number {
            return;
        }
        if newest.changed().await.is_err() {
            // The handle is gone, and its looks and tests with it.
            std::future::pending::<()>().await;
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
                by_hand: shared.saved.paths.contains_key(&tool),
                chosen: chosen(choice),
            }
        })
        .collect();
    if shared.keys.is_empty() {
        rows.push(Row {
            choice: Choice::Key(Provider::Anthropic),
            state: State::NoKey,
            path: None,
            by_hand: false,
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
                by_hand: false,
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
    line(Some(choice), outcome, took, text_chars)
}

/// [`log_line`], also for a request that ended before it had a place and so before the default
/// was read: that one is logged as `Unchosen`.
fn line(
    choice: Option<Choice>,
    outcome: &Result<String, AiError>,
    took: Duration,
    text_chars: usize,
) -> String {
    let asked = choice.map_or_else(|| "Unchosen".to_owned(), |choice| format!("{choice:?}"));
    let (ended, answer_chars) = match outcome {
        Ok(answer) => ("ok", answer.chars().count()),
        Err(error) => (variant(error), 0),
    };
    format!(
        "ai: {asked} {ended} in {} ms, {text_chars} in, {answer_chars} out",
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

/// The one line logged per run of the agent: what it ran on, how it ended (`ok` or the error's
/// name), how long it took, how many tool calls it made, and how long the chat it was given and
/// its answer were, in characters. It has no word of the chat, the answer, a tool's arguments or
/// result, or the program's own message in it.
///
/// `ai: Tool(Claude) run ok in 5230 ms, 4 tools, 812 in, 640 out`
pub fn run_log_line(
    choice: Option<Choice>,
    ended: &str,
    took: Duration,
    tools: usize,
    text_chars: usize,
    answer_chars: usize,
) -> String {
    let asked = choice.map_or_else(|| "Unchosen".to_owned(), |choice| format!("{choice:?}"));
    format!(
        "ai: {asked} run {ended} in {} ms, {tools} tools, {text_chars} in, {answer_chars} out",
        took.as_millis()
    )
}

/// Logs a run's one line when it ends, or as `Cancelled` when it is dropped first, which is
/// what dropping its [`Steps`] does.
struct RunLogged {
    /// What the run is on, once it has its place and has read the default.
    chosen: Mutex<Option<Choice>>,
    /// How many tool calls it has started.
    tools: AtomicUsize,
    started: Instant,
    /// How long what it was given is: the context and every turn.
    text_chars: usize,
    done: bool,
}

impl RunLogged {
    /// The line for `asked`, which starts now.
    fn start(asked: &agent::Run) -> RunLogged {
        let turns = asked.messages.iter().map(|turn| turn.text.chars().count());
        RunLogged {
            chosen: Mutex::new(None),
            tools: AtomicUsize::new(0),
            started: Instant::now(),
            text_chars: asked.context.chars().count() + turns.sum::<usize>(),
            done: false,
        }
    }

    /// Notes what the run is on.
    fn chose(&self, choice: Choice) {
        *self.chosen.lock().unwrap_or_else(PoisonError::into_inner) = Some(choice);
    }

    fn end(mut self, ended: &Result<Done, AiError>) {
        self.done = true;
        self.log(ended);
    }

    fn log(&self, ended: &Result<Done, AiError>) {
        let (word, answer_chars) = match ended {
            Ok(done) => ("ok", done.text.chars().count()),
            Err(error) => (variant(error), 0),
        };
        let choice = *self.chosen.lock().unwrap_or_else(PoisonError::into_inner);
        let line = run_log_line(
            choice,
            word,
            self.started.elapsed(),
            self.tools.load(Ordering::Relaxed),
            self.text_chars,
            answer_chars,
        );
        log::info!("{line}");
    }
}

impl Drop for RunLogged {
    fn drop(&mut self) {
        if !self.done {
            self.log(&Err(AiError::Cancelled));
        }
    }
}

/// Logs a request's one line when it ends, or as `Cancelled` when its future is dropped first.
struct Logged {
    /// What was asked, once the request has its place and has read the default.
    chosen: Mutex<Option<Choice>>,
    started: Instant,
    text_chars: usize,
    done: bool,
}

impl Logged {
    fn end(mut self, outcome: &Result<String, AiError>) {
        self.done = true;
        self.log(outcome);
    }

    fn choice(&self) -> Option<Choice> {
        *self.chosen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn log(&self, outcome: &Result<String, AiError>) {
        let line = line(
            self.choice(),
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
    use serde_json::json;

    use super::*;

    const CLAUDE: Choice = Choice::Tool(Tool::Claude);

    /// The first line of a program that started with Email's two tools and reached its server.
    const INIT: &[u8] = br#"{"type":"system","subtype":"init","tools":["mcp__exo__search_mail","mcp__exo__read_thread"],"mcp_servers":[{"name":"exo","status":"connected"}]}"#;

    /// A run's line in the log, which logs nothing when it is dropped.
    fn unlogged() -> RunLogged {
        RunLogged {
            chosen: Mutex::new(None),
            tools: AtomicUsize::new(0),
            started: Instant::now(),
            text_chars: 0,
            done: true,
        }
    }

    /// A run whose program has printed nothing yet, and what its tool server is told of the
    /// check.
    fn starting<'r>(
        steps: &'r mpsc::UnboundedSender<Step>,
        logged: &'r RunLogged,
    ) -> (Progress<'r>, watch::Receiver<bool>) {
        let (checked, passed) = watch::channel(false);
        let progress = Progress {
            choice: CLAUDE,
            steps,
            logged,
            text: String::new(),
            written: 0,
            under_way: 0,
            refused: 0,
            unusable: 0,
            checked,
        };
        (progress, passed)
    }

    /// A line of the assistant's turn with `content`.
    fn turn(content: &serde_json::Value) -> Vec<u8> {
        json!({ "type": "assistant", "message": { "role": "assistant", "content": content } })
            .to_string()
            .into_bytes()
    }

    /// The line the assistant writes `text` with.
    fn said(text: &str) -> Vec<u8> {
        turn(&json!([{ "type": "text", "text": text }]))
    }

    /// The line the assistant calls the tool the program names `name` with.
    fn used(name: &str) -> Vec<u8> {
        turn(&json!([{
            "type": "tool_use",
            "id": "toolu_01No62vYnW3CZJeBH2ri4z38",
            "name": name,
            "input": { "query": "renewal" },
        }]))
    }

    /// The line a run that answers `text` ends with.
    fn answered(text: &str) -> Vec<u8> {
        json!({ "type": "result", "subtype": "success", "is_error": false, "result": text })
            .to_string()
            .into_bytes()
    }

    /// How a run ends when it fails for `why`.
    fn fails(why: &str) -> Option<Result<Done, AiError>> {
        Some(Err(AiError::Failed(CLAUDE, why.to_owned())))
    }

    #[test]
    fn nothing_is_taken_before_a_first_line_that_passed() {
        let returned = br#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_01No62vYnW3CZJeBH2ri4z38","type":"tool_result","content":[{"type":"text","text":"Your plan renews Dec 14"}]}]}}"#;
        let early = [
            said("One renewal is waiting"),
            used("mcp__exo__search_mail"),
            returned.to_vec(),
            answered("One renewal is waiting: [[thread:18c2a91f0b3d77e4]]"),
        ];
        for (number, line) in early.iter().enumerate() {
            let (steps, mut sent) = mpsc::unbounded_channel();
            let logged = unlogged();
            let (mut progress, passed) = starting(&steps, &logged);
            // What isn't the program's turn or its answer changes nothing.
            assert_eq!(progress.printed(b"a warning before the first line"), None);
            assert_eq!(
                progress.printed(line),
                fails(agent::EXTRA_TOOLS),
                "line {number}"
            );
            assert!(!*passed.borrow(), "line {number} passed for a check");
            assert!(sent.try_recv().is_err(), "line {number} became a step");
        }

        let (steps, mut sent) = mpsc::unbounded_channel();
        let logged = unlogged();
        let (mut progress, passed) = starting(&steps, &logged);
        // A call can't start before the check, since the tool server waits for it. One that
        // is reported all the same ends the run.
        let started = Called::Started {
            id: 1,
            name: "search_mail".to_owned(),
            arguments: json!({ "query": "renewal" }),
        };
        assert_eq!(progress.called(started), fails(agent::EXTRA_TOOLS));
        assert_eq!(logged.tools.load(Ordering::Relaxed), 0);
        assert!(sent.try_recv().is_err());

        // A first line that doesn't pass is no check either.
        let own = br#"{"type":"system","subtype":"init","tools":["mcp__exo__search_mail","Bash"],"mcp_servers":[{"name":"exo","status":"connected"}]}"#;
        assert_eq!(progress.printed(own), fails(agent::EXTRA_TOOLS));
        let unreached = br#"{"type":"system","subtype":"init","tools":["mcp__exo__search_mail"],"mcp_servers":[{"name":"exo","status":"failed"}]}"#;
        assert_eq!(progress.printed(unreached), fails(agent::NO_TOOL_SERVER));
        assert!(!*passed.borrow());

        // A program that couldn't start a run says why, and that is still why it failed.
        let signed_out =
            r#"{"type":"result","is_error":true,"result":"Not logged in · Please run /login"}"#;
        assert_eq!(
            progress.printed(signed_out.as_bytes()),
            Some(Err(AiError::NotSignedIn(CLAUDE)))
        );

        // After a first line that passes, the tool server is told and the turns are taken.
        assert_eq!(progress.printed(INIT), None);
        assert!(*passed.borrow());
        assert_eq!(progress.printed(&early[0]), None);
        assert_eq!(progress.printed(&early[1]), None);
        assert_eq!(progress.printed(&early[2]), None);
        assert_eq!(
            sent.try_recv().ok(),
            Some(Step::Text("One renewal is waiting".to_owned()))
        );
        assert!(
            sent.try_recv().is_err(),
            "a tool call or its result is a step"
        );
        assert_eq!(
            progress.printed(&early[3]),
            Some(Ok(Done {
                text: "One renewal is waiting: [[thread:18c2a91f0b3d77e4]]".to_owned(),
                hit_step_limit: false,
            }))
        );
    }

    #[test]
    fn a_call_of_a_tool_that_is_not_email_s_ends_a_run_at_any_time() {
        for name in [
            "Bash",
            "mcp__github__search_code",
            "exo__search_mail",
            "null",
        ] {
            let (steps, mut sent) = mpsc::unbounded_channel();
            let logged = unlogged();
            let (mut progress, _passed) = starting(&steps, &logged);
            assert_eq!(progress.printed(INIT), None);
            assert_eq!(progress.printed(&used("mcp__exo__read_thread")), None);
            assert_eq!(
                progress.printed(&used(name)),
                fails(agent::EXTRA_TOOLS),
                "{name}"
            );
            assert!(sent.try_recv().is_err());
        }

        // What it wrote in the same line isn't taken either.
        let (steps, mut sent) = mpsc::unbounded_channel();
        let logged = unlogged();
        let (mut progress, _passed) = starting(&steps, &logged);
        assert_eq!(progress.printed(INIT), None);
        let both = turn(&json!([
            { "type": "text", "text": "Let me look at your files." },
            { "type": "tool_use", "name": "Bash", "input": { "command": "ls ~/Library/Mail" } },
        ]));
        assert_eq!(progress.printed(&both), fails(agent::EXTRA_TOOLS));
        assert!(sent.try_recv().is_err());
    }

    #[test]
    fn a_run_that_writes_more_than_an_answer_may_be_fails() {
        let (steps, mut sent) = mpsc::unbounded_channel();
        let logged = unlogged();
        let (mut progress, _passed) = starting(&steps, &logged);
        assert_eq!(progress.printed(INIT), None);
        // Two texts that are each within the limit, and together over it.
        let long = said(&"renewal ".repeat(MAX_ANSWER / 8 * 6 / 10));
        assert_eq!(progress.printed(&long), None);
        assert!(matches!(sent.try_recv(), Ok(Step::Text(_))));
        assert_eq!(progress.printed(&long), fails(NO_ANSWER));
        assert!(
            sent.try_recv().is_err(),
            "the text over the limit was a step"
        );

        // An answer alone may be as long as a single request's, and no longer.
        let (mut progress, _passed) = starting(&steps, &logged);
        assert_eq!(progress.printed(INIT), None);
        assert_eq!(
            progress.printed(&answered(&"r".repeat(MAX_ANSWER + 1))),
            fails(NO_ANSWER)
        );
        let whole = progress.printed(&answered(&"r".repeat(MAX_ANSWER)));
        assert!(
            matches!(&whole, Some(Ok(done)) if done.text.len() == MAX_ANSWER),
            "{whole:?}"
        );
    }

    #[test]
    fn calls_that_were_not_run_end_a_run_that_keeps_making_them() {
        // Only calls the tool server couldn't take: the run never got anywhere.
        let (steps, _sent) = mpsc::unbounded_channel();
        let logged = unlogged();
        let (mut progress, _passed) = starting(&steps, &logged);
        assert_eq!(progress.printed(INIT), None);
        for _ in 1..agent::REFUSALS_BEFORE_END {
            assert_eq!(progress.called(Called::Unusable), None);
            // Getting ready never ends a run.
            assert_eq!(progress.called(Called::Alive), None);
        }
        assert_eq!(progress.called(Called::Unusable), fails(NO_ANSWER));

        // With a call refused at the limit among them, it is done with what it wrote last.
        let (mut progress, _passed) = starting(&steps, &logged);
        assert_eq!(progress.printed(INIT), None);
        assert_eq!(progress.printed(&said("One renewal is waiting")), None);
        assert_eq!(progress.called(Called::Refused), None);
        for _ in 2..agent::REFUSALS_BEFORE_END {
            assert_eq!(progress.called(Called::Unusable), None);
        }
        assert_eq!(
            progress.called(Called::Unusable),
            Some(Ok(Done {
                text: "One renewal is waiting".to_owned(),
                hit_step_limit: true,
            }))
        );

        // One call that wasn't taken doesn't make an answer one that hit the limit.
        let (mut progress, _passed) = starting(&steps, &logged);
        assert_eq!(progress.printed(INIT), None);
        assert_eq!(progress.called(Called::Unusable), None);
        assert_eq!(
            progress.printed(&answered("Nothing is waiting.")),
            Some(Ok(Done {
                text: "Nothing is waiting.".to_owned(),
                hit_step_limit: false,
            }))
        );
    }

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

    #[test]
    fn a_run_s_log_line_has_counts_not_words() {
        let claude = Choice::Tool(Tool::Claude);
        assert_eq!(
            run_log_line(Some(claude), "ok", Duration::from_millis(5230), 4, 812, 640),
            "ai: Tool(Claude) run ok in 5230 ms, 4 tools, 812 in, 640 out"
        );
        let failed = AiError::Failed(claude, "the lease renewal from Lena".to_owned());
        assert_eq!(
            run_log_line(None, variant(&failed), Duration::from_millis(7), 0, 48, 0),
            "ai: Unchosen run Failed in 7 ms, 0 tools, 48 in, 0 out"
        );
    }

    #[test]
    fn a_request_that_ended_before_it_had_a_place_is_logged_without_a_tool() {
        let ended = line(None, &Err(AiError::Off), Duration::from_millis(7), 9);
        assert_eq!(ended, "ai: Unchosen Off in 7 ms, 9 in, 0 out");
    }
}
