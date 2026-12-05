//! Recording a meeting on this Mac: one whole display with the computer's audio and the
//! microphone, as a small HEVC movie in the recordings folder, named after the meeting under way
//! and played later from that meeting's details.
//!
//! The pure parts ([`naming`], [`pick`], [`library`], [`settings`]) are plain Rust. What talks to
//! macOS is in [`macos`]. One app-wide recorder on the main thread ties them together. It's
//! driven by AppKit (the menu bar item, the hot key, a timer) and never by egui's frames, since
//! Exo's window is usually hidden while a meeting is recorded.

pub(crate) mod library;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
pub(crate) mod naming;
pub(crate) mod pick;
pub(crate) mod settings;
pub(crate) mod sources;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;

use self::library::Library;
use crate::Clock;

/// How a recording is encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Encoding {
    /// The widest the film is, in pixels. A wider display is scaled down, its shape kept.
    pub max_width: u32,
    /// Frames a second.
    pub fps: u32,
    /// The video's average bits a second.
    pub video_bitrate: u32,
    /// Each audio track's bits a second.
    pub audio_bitrate: u32,
}

impl Default for Encoding {
    fn default() -> Self {
        Self {
            max_width: 2560,
            fps: 30,
            video_bitrate: 2_000_000,
            audio_bitrate: 128_000,
        }
    }
}

/// A display that can be recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Display {
    /// Its `CGDirectDisplayID`.
    pub id: u32,
    /// Its name, as System Settings shows it.
    pub name: String,
    /// Whether it's the main display.
    pub main: bool,
}

/// What to record and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Start {
    /// The movie to write.
    pub path: PathBuf,
    /// The display to record, or the main one.
    pub display: Option<u32>,
    /// How to encode it.
    pub encoding: Encoding,
}

/// Why a recording didn't start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// macOS doesn't let Exo record the screen and the computer's audio.
    Screen,
    /// macOS doesn't let Exo use the microphone.
    Microphone,
    /// The display to record isn't there.
    NoDisplay,
    /// The recordings folder isn't there and can't be made.
    Folder(PathBuf),
    /// Anything else, in macOS's words.
    Other(String),
}

impl Failure {
    /// What the menu says.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Screen => "Exo isn't allowed to record the screen".to_owned(),
            Self::Microphone => "Exo isn't allowed to use the microphone".to_owned(),
            Self::NoDisplay => "The display to record isn't connected".to_owned(),
            Self::Folder(folder) => format!("Can't save to {}", folder.display()),
            Self::Other(message) => message.clone(),
        }
    }
}

/// What the engine reports, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EngineEvent {
    /// The recording asked for is under way.
    Started,
    /// It didn't start.
    Failed(Failure),
    /// It's over and its movie is closed. An error says why it ended by itself.
    Ended {
        /// Why it ended, when nobody stopped it.
        error: Option<String>,
    },
}

/// The thing that records. The real one is [`macos::capture::Capture`], and tests use a fake.
pub(crate) trait Engine {
    /// The displays that can be recorded now.
    fn displays(&self) -> Vec<Display>;
    /// Starts recording. [`EngineEvent::Started`] or [`EngineEvent::Failed`] follows.
    fn start(&mut self, start: Start);
    /// Stops recording. [`EngineEvent::Ended`] follows.
    fn stop(&mut self);
    /// What has happened since the last call, on the main thread.
    fn poll(&mut self) -> Vec<EngineEvent>;
}

/// Whether this Mac can record: ScreenCaptureKit captures the microphone from macOS 15.
#[cfg(target_os = "macos")]
pub(crate) fn supported() -> bool {
    objc2_foundation::NSProcessInfo::processInfo()
        .operatingSystemVersion()
        .majorVersion
        >= 15
}

/// Recording is for macOS.
#[cfg(not(target_os = "macos"))]
pub(crate) fn supported() -> bool {
    false
}

/// Reads an account's events around a moment, for [`Source`].
pub(crate) type Events = Arc<dyn Fn(Timestamp) -> Vec<pick::Candidate> + Send + Sync>;

/// Where a recording's event comes from: one per signed-in account, refreshed by `App` each
/// frame.
#[derive(Clone)]
pub(crate) struct Source {
    /// The account, by its key.
    pub account: String,
    /// The events on the account's own calendars around a moment.
    pub events: Events,
}

/// Why the last recording didn't start or ended by itself, as the menu tells it. It's
/// `macos::status_item::Problem` for every platform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    /// macOS doesn't let Exo record the screen.
    Screen,
    /// macOS doesn't let Exo use the microphone.
    Microphone,
    /// Anything else, in words.
    Other(String),
}

impl Problem {
    /// How the menu tells `failure`: a refused permission by name, since each has a pane of
    /// System Settings to offer, and anything else in its own words.
    fn of(failure: &Failure) -> Self {
        match failure {
            Failure::Screen => Self::Screen,
            Failure::Microphone => Self::Microphone,
            Failure::NoDisplay | Failure::Folder(_) | Failure::Other(_) => {
                Self::Other(failure.message())
            }
        }
    }
}

/// What the recorder has to show. It's `macos::status_item::Shown` for every platform, and the
/// menu bar item is given it as that.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct View {
    /// How long the recording under way has run.
    pub recording: Option<Duration>,
    /// Whether a recording is starting, or one is being closed. Either way the next press is
    /// ignored, so the menu offers neither starting nor stopping.
    pub starting: bool,
    /// The title of the meeting the recording belongs to.
    pub event: Option<String>,
    /// Why the last recording didn't start, or ended by itself.
    pub problem: Option<Problem>,
    /// The displays that can be recorded.
    pub displays: Vec<Display>,
    /// The display chosen, or the main one.
    pub display: Option<u32>,
}

/// What an event with no title is called in the menu, as the calendar calls it.
const NO_TITLE: &str = "(No title)";

/// Where the recorder is.
#[derive(Debug)]
enum State {
    /// Nothing is recorded.
    Idle,
    /// The engine was asked to record this and hasn't answered.
    Starting(library::Entry),
    /// This is being recorded.
    Recording(library::Entry),
    /// The engine was asked to stop and hasn't said the movie is closed.
    Stopping,
}

/// The app's recorder: it starts and stops the engine, names each recording after the meeting
/// under way and lists it. It never waits: what the engine did is taken in by [`Recorder::tick`].
pub(crate) struct Recorder<E: Engine> {
    /// What records.
    engine: E,
    /// The list a recording is added to once it's under way.
    library: Library,
    /// Where recordings go and which display is recorded.
    settings: settings::Shared,
    /// What time it is.
    clock: Clock,
    /// Each signed-in account's events.
    sources: Vec<Source>,
    /// Where it is.
    state: State,
    /// Why the last recording didn't start or ended by itself, until the next one starts.
    problem: Option<Problem>,
}

impl<E: Engine> Recorder<E> {
    /// A recorder that records with `engine` into `settings`' folder, lists its recordings in
    /// `library` and dates them by `clock`.
    pub(crate) fn new(
        engine: E,
        library: Library,
        settings: settings::Shared,
        clock: Clock,
    ) -> Self {
        Self {
            engine,
            library,
            settings,
            clock,
            sources: Vec::new(),
            state: State::Idle,
            problem: None,
        }
    }

    /// The signed-in accounts' events, from now on.
    pub(crate) fn set_sources(&mut self, sources: Vec<Source>) {
        self.sources = sources;
    }

    /// The menu's `Start Recording` / `Stop Recording`, and the hot key. Idle, it starts a
    /// recording named after the meeting under way. Recording, it stops it. While one is
    /// starting or being closed, it's ignored.
    pub(crate) fn toggle(&mut self) {
        match self.state {
            State::Idle => self.start(),
            State::Recording(_) => {
                self.engine.stop();
                self.state = State::Stopping;
            }
            State::Starting(_) | State::Stopping => {}
        }
    }

    /// Asks the engine for a recording that starts now, of the display chosen, in the recordings
    /// folder, under a name nothing there has.
    fn start(&mut self) {
        let now = self.clock.now();
        let started = now.timestamp();
        let mut candidates: Vec<pick::Candidate> = self
            .sources
            .iter()
            .flat_map(|source| {
                // An event is its source's account's, whatever the source says of it.
                (source.events)(started).into_iter().map(|mut candidate| {
                    candidate.account.clone_from(&source.account);
                    candidate
                })
            })
            .collect();
        let event = pick::pick(&candidates, started).map(|index| {
            let picked = candidates.swap_remove(index);
            library::Linked {
                account: picked.account,
                key: picked.key,
                title: picked.title,
            }
        });
        let name = naming::file_name(&now, event.as_ref().map(|event| event.title.as_str()));
        let path = naming::available(&self.settings.folder(), &name, |path| path.exists());
        self.problem = None;
        self.engine.start(Start {
            path: path.clone(),
            display: self.settings.display(),
            encoding: Encoding::default(),
        });
        self.state = State::Starting(library::Entry {
            path,
            started,
            event,
        });
    }

    /// Takes in what the engine did since the last call, and returns what to show. The menu bar
    /// item's timer calls it once a second, and the engine's wake after each thing it reports.
    pub(crate) fn tick(&mut self) -> View {
        for event in self.engine.poll() {
            self.take(event);
        }
        self.view()
    }

    /// Takes in one thing the engine did.
    fn take(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Started => match std::mem::replace(&mut self.state, State::Idle) {
                State::Starting(entry) => {
                    // Listed at once, so a crash still leaves the film linked to its event.
                    self.library.add(entry.clone());
                    self.state = State::Recording(entry);
                }
                state => {
                    log::warn!("a recording started that wasn't asked for");
                    self.state = state;
                }
            },
            EngineEvent::Failed(failure) => {
                self.state = State::Idle;
                self.problem = Some(Problem::of(&failure));
            }
            EngineEvent::Ended { error } => {
                self.state = State::Idle;
                if let Some(error) = error {
                    self.problem = Some(Problem::Other(error));
                }
            }
        }
    }

    /// What to show now.
    fn view(&self) -> View {
        let entry = match &self.state {
            State::Starting(entry) | State::Recording(entry) => Some(entry),
            State::Idle | State::Stopping => None,
        };
        let recording = match &self.state {
            State::Recording(entry) => {
                let run = self.clock.now().timestamp().duration_since(entry.started);
                Some(Duration::try_from(run).unwrap_or_default())
            }
            State::Idle | State::Starting(_) | State::Stopping => None,
        };
        View {
            recording,
            starting: matches!(self.state, State::Starting(_) | State::Stopping),
            event: entry.and_then(|entry| entry.event.as_ref()).map(|event| {
                if event.title.is_empty() {
                    NO_TITLE.to_owned()
                } else {
                    event.title.clone()
                }
            }),
            problem: self.problem.clone(),
            displays: self.engine.displays(),
            display: self.settings.display(),
        }
    }

    /// Makes `display` the one recorded from the next recording on (`None` is the main one).
    pub(crate) fn choose_display(&mut self, display: Option<u32>) {
        self.settings.choose_display(display);
    }

    /// Whether a recording is under way.
    pub(crate) fn recording(&self) -> bool {
        matches!(self.state, State::Recording(_))
    }

    /// Exo is quitting: what the engine did is taken in, so a recording that just started is
    /// listed, and a recording starting or under way is stopped. The engine closes the movie as
    /// it's dropped (`Capture` waits for that), which is what the caller does next.
    pub(crate) fn shut_down(&mut self) {
        drop(self.tick());
        if matches!(self.state, State::Starting(_) | State::Recording(_)) {
            self.engine.stop();
            self.state = State::Stopping;
        }
    }
}

/// Where the app's [`egui::Context`] keeps the list of recordings.
fn library_id() -> egui::Id {
    egui::Id::new("exo::recording::library")
}

/// Reads the list of recordings saved in `state` (the state folder) into `ctx`'s app, and returns
/// it. [`install`] does this, and tests do it alone, since they have no menu bar.
pub(crate) fn install_library(ctx: &egui::Context, state: &Path) -> Library {
    let library = Library::load(state);
    ctx.data_mut(|data| data.insert_temp(library_id(), library.clone()));
    library
}

/// The app's list of recordings, where recording is installed.
pub(crate) fn library(ctx: &egui::Context) -> Option<Library> {
    ctx.data(|data| data.get_temp::<Library>(library_id()))
}

/// Installs the app's recorder on the main thread: the record item in the menu bar, ⌃⌥⌘R, the
/// recordings folder's setting and the list of recordings, both read from `state` (the state
/// folder). Recordings are dated by `clock`. Does nothing below macOS 15, off the main thread, or
/// a second time.
#[cfg(target_os = "macos")]
pub fn install(ctx: &egui::Context, state: &Path, clock: Clock) {
    native::install(ctx, state, clock);
}

/// Recording is for macOS.
#[cfg(not(target_os = "macos"))]
pub fn install(_ctx: &egui::Context, _state: &Path, _clock: Clock) {}

/// Whether the app's recorder is installed on this thread, so there's someone to hand the
/// accounts to.
pub(crate) fn installed() -> bool {
    #[cfg(target_os = "macos")]
    {
        native::installed()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Hands the recorder this frame's accounts.
pub(crate) fn set_sources(sources: Vec<Source>) {
    #[cfg(target_os = "macos")]
    native::set_sources(sources);
    #[cfg(not(target_os = "macos"))]
    drop(sources);
}

/// Exo is quitting: a recording under way is stopped and its movie closed, which is waited for,
/// and the menu bar item and the hot key go. Does nothing when recording isn't installed on this
/// thread.
pub(crate) fn shut_down() {
    #[cfg(target_os = "macos")]
    native::shut_down();
}

/// The app's one recorder with its menu bar item and hot key, on the main thread.
#[cfg(target_os = "macos")]
mod native {
    use std::cell::{Cell, RefCell};
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::Arc;

    use dispatch2::DispatchQueue;
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSArray, NSURL};

    use super::macos::capture::Capture;
    use super::macos::hotkey::{self, HotKey};
    use super::macos::permissions;
    use super::macos::status_item::{self, Chosen, Shown, StatusItem};
    use super::{Problem, Recorder, Source, View, settings};
    use crate::Clock;

    /// What [`install`] made.
    struct Installed {
        /// The recorder. It's borrowed only for the length of one call, and a call that finds it
        /// borrowed (a menu's callback run inside another) is skipped.
        recorder: RefCell<Recorder<Capture>>,
        /// The record item in the menu bar.
        item: StatusItem,
        /// ⌃⌥⌘R, registered for as long as this is kept. `None` when macOS refused the keys.
        _hot_key: Option<HotKey>,
        /// Where recordings go, for `Show Recordings in Finder`.
        settings: settings::Shared,
        /// The app's context, which is asked for a frame when a recording starts or ends, so an
        /// event's details on screen show its new recording.
        ctx: egui::Context,
        /// Whether the menu bar item is being told what to show. Rebuilding its menu may ask for
        /// a tick, which is skipped.
        showing: Cell<bool>,
    }

    thread_local! {
        /// The app's recorder, on the main thread only.
        static APP: RefCell<Option<Rc<Installed>>> = const { RefCell::new(None) };
    }

    /// The recorder installed on this thread. The slot isn't held while it's used.
    fn current() -> Option<Rc<Installed>> {
        APP.try_with(|app| app.try_borrow().ok().and_then(|app| app.clone()))
            .ok()
            .flatten()
    }

    impl From<Problem> for status_item::Problem {
        fn from(problem: Problem) -> Self {
            match problem {
                Problem::Screen => Self::Screen,
                Problem::Microphone => Self::Microphone,
                Problem::Other(message) => Self::Other(message),
            }
        }
    }

    impl From<View> for Shown {
        fn from(view: View) -> Self {
            Self {
                recording: view.recording,
                starting: view.starting,
                event: view.event,
                problem: view.problem.map(Into::into),
                displays: view.displays,
                display: view.display,
            }
        }
    }

    /// See [`super::install`].
    pub(super) fn install(ctx: &egui::Context, state: &Path, clock: Clock) {
        if !super::supported() || installed() {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        settings::install(ctx, state);
        let library = super::install_library(ctx, state);
        let settings = settings::shared(ctx);
        // The engine reports from threads of its own, and the recorder lives on this one.
        let wake: Arc<dyn Fn() + Send + Sync> =
            Arc::new(|| DispatchQueue::main().exec_async(refresh));
        let recorder = Recorder::new(Capture::new(wake), library, settings.clone(), clock);
        let item = StatusItem::install(mtm, Box::new(refresh), Box::new(chosen));
        let hot_key = hotkey::register(mtm, Box::new(|| chosen(Chosen::Toggle)));
        let installed = Rc::new(Installed {
            recorder: RefCell::new(recorder),
            item,
            _hot_key: hot_key,
            settings,
            ctx: ctx.clone(),
            showing: Cell::new(false),
        });
        APP.with(|app| *app.borrow_mut() = Some(installed));
        refresh();
    }

    /// See [`super::installed`].
    pub(super) fn installed() -> bool {
        current().is_some()
    }

    /// See [`super::set_sources`].
    pub(super) fn set_sources(sources: Vec<Source>) {
        let Some(app) = current() else {
            return;
        };
        if let Ok(mut recorder) = app.recorder.try_borrow_mut() {
            recorder.set_sources(sources);
        }
    }

    /// See [`super::shut_down`].
    pub(super) fn shut_down() {
        let taken = APP
            .try_with(|app| app.try_borrow_mut().ok().and_then(|mut app| app.take()))
            .ok()
            .flatten();
        let Some(app) = taken else {
            return;
        };
        if let Ok(mut recorder) = app.recorder.try_borrow_mut() {
            recorder.shut_down();
        }
        // The last handle, so the engine is dropped here, and waits for its movie to be closed.
        drop(app);
    }

    /// Takes in what the engine did and shows where the recorder is. The menu bar item's timer
    /// runs it once a second and as its menu opens, and the engine's wake after each event.
    fn refresh() {
        let Some(app) = current() else {
            return;
        };
        if app.showing.replace(true) {
            return;
        }
        let ticked = app.recorder.try_borrow_mut().ok().map(|mut recorder| {
            let was = recorder.recording();
            let view = recorder.tick();
            (view, was != recorder.recording())
        });
        if let Some((view, changed)) = ticked {
            app.item.show(&Shown::from(view));
            if changed {
                app.ctx.request_repaint();
            }
        }
        app.showing.set(false);
    }

    /// Does what was picked from the menu, or the hot key's press.
    fn chosen(chosen: Chosen) {
        let Some(app) = current() else {
            return;
        };
        match chosen {
            Chosen::Toggle => {
                if let Ok(mut recorder) = app.recorder.try_borrow_mut() {
                    recorder.toggle();
                }
            }
            Chosen::Display(display) => {
                if let Ok(mut recorder) = app.recorder.try_borrow_mut() {
                    recorder.choose_display(display);
                }
            }
            Chosen::ShowInFinder => reveal(&app.settings.folder()),
            Chosen::OpenSettings(status_item::Problem::Screen) => {
                permissions::open_screen_settings();
            }
            Chosen::OpenSettings(status_item::Problem::Microphone) => {
                permissions::open_microphone_settings();
            }
            Chosen::OpenSettings(status_item::Problem::Other(_)) => {}
        }
        drop(app);
        refresh();
    }

    /// Shows the recordings folder in Finder, made first if it isn't there yet.
    fn reveal(folder: &Path) {
        if let Err(error) = std::fs::create_dir_all(folder) {
            log::warn!("making {}: {error}", folder.display());
            return;
        }
        let Some(url) = NSURL::from_directory_path(folder) else {
            return;
        };
        NSWorkspace::sharedWorkspace()
            .activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use jiff::Zoned;

    use super::*;

    /// What a test's recorder asked its engine to do, and what the engine has yet to report.
    #[derive(Default)]
    struct Script {
        /// Each `start`, in order.
        starts: Vec<Start>,
        /// How many times `stop` was called.
        stops: usize,
        /// What the next `poll` reports.
        events: Vec<EngineEvent>,
        /// The displays it lists.
        displays: Vec<Display>,
    }

    /// An engine that records nothing: it notes what it's asked and reports what the test queued.
    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<Script>>);

    impl Fake {
        /// Queues `event` for the next `poll`.
        fn report(&self, event: EngineEvent) {
            self.0.borrow_mut().events.push(event);
        }

        /// Each `start` so far.
        fn starts(&self) -> Vec<Start> {
            self.0.borrow().starts.clone()
        }

        /// How many times `stop` was called.
        fn stops(&self) -> usize {
            self.0.borrow().stops
        }
    }

    impl Engine for Fake {
        fn displays(&self) -> Vec<Display> {
            self.0.borrow().displays.clone()
        }

        fn start(&mut self, start: Start) {
            self.0.borrow_mut().starts.push(start);
        }

        fn stop(&mut self) {
            self.0.borrow_mut().stops += 1;
        }

        fn poll(&mut self) -> Vec<EngineEvent> {
            std::mem::take(&mut self.0.borrow_mut().events)
        }
    }

    /// The account in these tests.
    const ACCOUNT: &str = "me@example.com";

    /// A recorder on a fake engine, at nine on 17 November 2026, with its own folders.
    struct Fixture {
        /// The test's scratch folder, removed by [`Fixture::clean_up`].
        dir: PathBuf,
        /// Where its recordings go.
        folder: PathBuf,
        /// Its engine.
        engine: Fake,
        /// Its list of recordings.
        library: Library,
        /// The recorder.
        recorder: Recorder<Fake>,
    }

    impl Fixture {
        /// A recorder of `test`'s own.
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "exo-recorder-{test}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let folder = dir.join("Exo Recordings");
            std::fs::create_dir_all(&folder).expect("a temp folder");
            let ctx = egui::Context::default();
            settings::choose(&ctx, folder.clone()).expect("a folder outside the app");
            let engine = Fake::default();
            let library = Library::load(&dir);
            let recorder = Recorder::new(
                engine.clone(),
                library.clone(),
                settings::shared(&ctx),
                Clock::fixed(now()),
            );
            Self {
                dir,
                folder,
                engine,
                library,
                recorder,
            }
        }

        /// What `recordings.json` holds, or `None` when nothing was listed.
        fn listed(&self) -> Option<serde_json::Value> {
            let bytes = std::fs::read(self.dir.join("recordings.json")).ok()?;
            Some(serde_json::from_slice(&bytes).expect("JSON"))
        }

        /// Removes the test's folders.
        fn clean_up(self) {
            std::fs::remove_dir_all(self.dir).expect("cleans up");
        }
    }

    /// When the recordings in these tests start.
    fn now() -> Zoned {
        "2026-11-17T09:00:00[UTC]".parse().expect("a time")
    }

    /// A time on the morning of 17 November 2026, UTC.
    fn at(time: &str) -> Timestamp {
        format!("2026-11-17T{time}:00Z").parse().expect("a time")
    }

    /// An accepted meeting with a link, from nine to ten.
    fn meeting(key: &str, title: &str) -> pick::Candidate {
        pick::Candidate {
            account: ACCOUNT.to_owned(),
            key: key.to_owned(),
            title: title.to_owned(),
            start: at("09:00"),
            end: at("10:00"),
            all_day: false,
            organizer: false,
            rsvp: Some(pick::Rsvp::Accepted),
            has_link: true,
        }
    }

    /// The account's calendar holding `events`.
    fn source(events: Vec<pick::Candidate>) -> Source {
        Source {
            account: ACCOUNT.to_owned(),
            events: Arc::new(move |_| events.clone()),
        }
    }

    #[test]
    fn a_recording_is_named_after_the_meeting_under_way_and_linked_to_it() {
        let mut fixture = Fixture::new("linked");
        let mut later = meeting("event-2", "Lunch");
        later.start = at("12:00");
        later.end = at("13:00");
        fixture
            .recorder
            .set_sources(vec![source(vec![later, meeting("event-1", "Eng Review")])]);
        fixture.recorder.toggle();
        let path = fixture.folder.join("2026-11-17 09.00 Eng Review.mov");
        assert_eq!(
            fixture.engine.starts(),
            vec![Start {
                path: path.clone(),
                display: None,
                encoding: Encoding::default(),
            }]
        );
        let view = fixture.recorder.tick();
        assert!(
            view.starting && view.recording.is_none(),
            "starting until the engine says"
        );
        assert!(!fixture.recorder.recording());
        assert!(
            fixture.library.of(ACCOUNT, "event-1").is_empty(),
            "not listed before it starts"
        );

        fixture.engine.report(EngineEvent::Started);
        let view = fixture.recorder.tick();
        assert!(fixture.recorder.recording());
        assert_eq!(view.recording, Some(Duration::ZERO));
        assert!(!view.starting);
        assert_eq!(view.event.as_deref(), Some("Eng Review"));
        assert_eq!(
            fixture.library.of(ACCOUNT, "event-1"),
            vec![library::Entry {
                path,
                started: at("09:00"),
                event: Some(library::Linked {
                    account: ACCOUNT.to_owned(),
                    key: "event-1".to_owned(),
                    title: "Eng Review".to_owned(),
                }),
            }],
            "listed as soon as it's under way"
        );
        assert!(fixture.library.of(ACCOUNT, "event-2").is_empty());
        fixture.clean_up();
    }

    #[test]
    fn with_no_meeting_it_is_called_recording_and_linked_to_nothing() {
        let mut fixture = Fixture::new("unlinked");
        let mut over = meeting("event-1", "Standup");
        over.start = at("08:00");
        over.end = at("08:30");
        fixture.recorder.set_sources(vec![source(vec![over])]);
        fixture.recorder.toggle();
        let path = fixture.folder.join("2026-11-17 09.00 Recording.mov");
        assert_eq!(fixture.engine.starts()[0].path, path);
        fixture.engine.report(EngineEvent::Started);
        let view = fixture.recorder.tick();
        assert_eq!(view.event, None);
        assert!(view.recording.is_some());
        let listed = fixture.listed().expect("listed");
        assert_eq!(listed["recordings"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            listed["recordings"][0]["path"],
            path.to_string_lossy().as_ref()
        );
        assert!(
            listed["recordings"][0]["event"].is_null(),
            "linked to nothing"
        );
        assert!(fixture.library.of(ACCOUNT, "event-1").is_empty());
        fixture.clean_up();
    }

    #[test]
    fn a_second_press_while_starting_is_ignored() {
        let mut fixture = Fixture::new("second-press");
        fixture.recorder.toggle();
        fixture.recorder.toggle();
        assert_eq!(fixture.engine.starts().len(), 1, "one recording, never two");
        assert_eq!(fixture.engine.stops(), 0, "and the start isn't stopped");
        assert!(fixture.recorder.tick().starting);

        // The same goes while one is being closed.
        fixture.engine.report(EngineEvent::Started);
        drop(fixture.recorder.tick());
        fixture.recorder.toggle();
        fixture.recorder.toggle();
        assert_eq!(fixture.engine.stops(), 1);
        assert_eq!(fixture.engine.starts().len(), 1);
        fixture.clean_up();
    }

    #[test]
    fn a_press_while_recording_stops_it() {
        let mut fixture = Fixture::new("stops");
        fixture.recorder.toggle();
        fixture.engine.report(EngineEvent::Started);
        drop(fixture.recorder.tick());
        fixture.recorder.toggle();
        assert_eq!(fixture.engine.stops(), 1);
        assert!(!fixture.recorder.recording());
        let view = fixture.recorder.tick();
        assert!(
            view.starting,
            "nothing can be pressed while the movie is closed"
        );
        assert_eq!(view.recording, None);

        fixture.engine.report(EngineEvent::Ended { error: None });
        assert_eq!(
            fixture.recorder.tick(),
            View::default(),
            "idle again, with nothing to say"
        );
        fixture.recorder.toggle();
        assert_eq!(
            fixture.engine.starts().len(),
            2,
            "and the next press records again"
        );
        fixture.clean_up();
    }

    #[test]
    fn a_refused_microphone_shows_in_the_menu_and_nothing_is_listed() {
        let mut fixture = Fixture::new("refused");
        fixture
            .recorder
            .set_sources(vec![source(vec![meeting("event-1", "Eng Review")])]);
        fixture.recorder.toggle();
        fixture
            .engine
            .report(EngineEvent::Failed(Failure::Microphone));
        let view = fixture.recorder.tick();
        assert_eq!(view.problem, Some(Problem::Microphone));
        assert!(!view.starting && view.recording.is_none() && view.event.is_none());
        assert!(!fixture.recorder.recording());
        assert!(fixture.library.of(ACCOUNT, "event-1").is_empty());
        assert_eq!(fixture.listed(), None, "nothing is listed");

        // The screen's refusal is named too, and anything else is told in words.
        fixture.recorder.toggle();
        assert_eq!(
            fixture.recorder.tick().problem,
            None,
            "gone once the next one starts"
        );
        fixture.engine.report(EngineEvent::Failed(Failure::Screen));
        assert_eq!(fixture.recorder.tick().problem, Some(Problem::Screen));
        fixture.recorder.toggle();
        let folder = Failure::Folder(fixture.folder.clone());
        fixture.engine.report(EngineEvent::Failed(folder.clone()));
        assert_eq!(
            fixture.recorder.tick().problem,
            Some(Problem::Other(folder.message())),
            "a folder that can't be used is named"
        );
        assert_eq!(fixture.engine.starts().len(), 3);
        fixture.clean_up();
    }

    #[test]
    fn a_recording_that_ends_by_itself_returns_to_idle_with_its_reason() {
        let mut fixture = Fixture::new("ends");
        fixture
            .recorder
            .set_sources(vec![source(vec![meeting("event-1", "Eng Review")])]);
        fixture.recorder.toggle();
        fixture.engine.report(EngineEvent::Started);
        drop(fixture.recorder.tick());
        fixture.engine.report(EngineEvent::Ended {
            error: Some("no sound from the microphone".to_owned()),
        });
        let view = fixture.recorder.tick();
        assert!(!fixture.recorder.recording());
        assert!(!view.starting && view.recording.is_none() && view.event.is_none());
        assert_eq!(
            view.problem,
            Some(Problem::Other("no sound from the microphone".to_owned()))
        );
        assert_eq!(fixture.engine.stops(), 0, "nobody stopped it");
        assert_eq!(
            fixture.library.of(ACCOUNT, "event-1").len(),
            1,
            "what was recorded stays listed"
        );
        fixture.clean_up();
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let mut fixture = Fixture::new("taken");
        let taken = fixture.folder.join("2026-11-17 09.00 Recording.mov");
        std::fs::write(&taken, b"an earlier recording").expect("a file");
        fixture.recorder.toggle();
        assert_eq!(
            fixture.engine.starts()[0].path,
            fixture.folder.join("2026-11-17 09.00 Recording 2.mov")
        );
        assert_eq!(
            std::fs::read(&taken).expect("still there"),
            b"an earlier recording",
            "the earlier one is left alone"
        );
        fixture.clean_up();
    }

    #[test]
    fn the_chosen_display_is_the_one_recorded() {
        let mut fixture = Fixture::new("display");
        let displays = vec![
            Display {
                id: 1,
                name: "Built-in Retina Display".to_owned(),
                main: true,
            },
            Display {
                id: 7,
                name: "Studio Display".to_owned(),
                main: false,
            },
        ];
        fixture.engine.0.borrow_mut().displays.clone_from(&displays);
        let view = fixture.recorder.tick();
        assert_eq!((view.displays, view.display), (displays, None));

        fixture.recorder.choose_display(Some(7));
        assert_eq!(fixture.recorder.tick().display, Some(7));
        fixture.recorder.toggle();
        assert_eq!(fixture.engine.starts()[0].display, Some(7));
        fixture.clean_up();
    }
}
