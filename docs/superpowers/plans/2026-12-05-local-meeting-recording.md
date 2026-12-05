# Local Meeting Recording Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Record a whole display with the computer's audio and the microphone from a menu bar item or `⌃⌥⌘R`, as a small HEVC `.mov` named after the meeting, and play it from that meeting's details in the calendar.

**Architecture:** A `recording` module in the `exo` crate. Pure parts (file naming, picking the event, the list of recordings, the folder setting) are plain Rust with unit tests. Native parts sit in `recording/macos/`: a ScreenCaptureKit stream encoded by an `AVAssetWriter`, an `NSStatusItem` with a one-second timer, a Carbon hot key, and an `AVPlayerView` laid over the event popup. One app-wide `Recorder` on the main thread ties them together and is driven by AppKit callbacks, never by egui frames, because Exo's window is usually hidden while a meeting is recorded.

**Tech Stack:** Rust, egui/eframe, `objc2` 0.6 with `objc2-screen-capture-kit`, `objc2-av-foundation`, `objc2-av-kit`, `objc2-core-media`, `objc2-core-video` (all 0.3), Carbon's `RegisterEventHotKey` through a small `extern "C"` block.

**Spec:** `docs/superpowers/specs/2026-11-24-zoom-links-and-local-recording-design.md`, goal 2 "Local recording" (copy it from the branch `gireesh/zoom-links-and-local-recording`, commit `bcc1a9b`, in Task 0). Goal 1 (Zoom links) is task 001 and is not built here.

## Global Constraints

- No builds, clippy or tests on the laptop. Everything compiles and runs on a Revyl cloud Mac; the lead runs it between waves. Implementers write code and tests and do not run cargo.
- Work only in the worktree `/Users/gireeshb/Desktop/Exo-local-recording`, branch `gireesh/local-recording`. Never touch `/Users/gireeshb/Desktop/Exo`.
- No `Co-Authored-By`, "Generated with", or any Claude/Anthropic attribution in commits.
- Commit style: `feat: …`, `fix: …`, `test: …`, a sentence describing the behaviour.
- CI denies warnings: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`. Every item has a doc comment, as the rest of the crate does.
- Every native entry point starts with `let Some(mtm) = MainThreadMarker::new() else { return … };` and all AppKit code is under `#[cfg(target_os = "macos")]`. Tests drive the UI off the main thread, so native code never runs in them.
- Recording needs macOS 15 or later. Below 15 there is no menu bar item, no hot key and no `Recordings folder` row.
- Video: HEVC, hardware encoder, 30 fps, display pixel size capped at 2560 px wide (aspect kept), average 2 Mb/s. Audio: AAC 128 kb/s. Container: `.mov`. Target about 1 GB an hour.
- Default folder `~/Movies/Exo Recordings/`, created when first needed.
- Names: `YYYY-MM-DD HH.MM <event title>.mov` when linked, `YYYY-MM-DD HH.MM Recording.mov` when not; a taken name gets ` 2`, ` 3`… before `.mov`.
- An event counts when it is on the user's own calendars, they organise it or are invited and haven't declined, it is not all-day, and it is happening now or starts within the next 10 minutes. Preference: has a meeting link, then accepted, then closest to its start.
- Starting must fail loudly. Nothing records without both the computer's audio and the microphone.
- Recordings and their links to events are app-wide local state in Exo's state folder (JSON, like `downloads.json`), so they outlive Clear Cache and sign-out. The spec expected a kept store table; the store is per account and is deleted on sign-out, so a state file is used.

## Review Focus

1. The display is unplugged, or the Mac sleeps, mid-recording: the recording ends with a playable file and the menu returns to idle.
2. Microphone permission is granted but screen permission is refused (or the reverse): nothing records, the menu names the refused permission and offers its System Settings pane.
3. The event's title has `/`, `:`, a newline, or is 300 characters long: the file name is valid and under 200 bytes.
4. Two events overlap at the start time, or none does: the pick follows the preference order; with none the file is `… Recording.mov` and nothing is linked.
5. `⌃⌥⌘R` pressed twice quickly, or pressed while a start is still asking for permission: one recording, never two, and the second press stops it or is ignored while starting.
6. The recordings folder was deleted or is on an unmounted disk at start: starting fails with a message naming the folder; no silent fallback.
7. The event popup scrolls, closes, or its `…` menu opens while the player shows: the native player follows the section, is clipped to the popup's body, and goes away with the popup.

Each has a test in the task that owns the code (1 and 7 are checked by hand on a real Mac; they are in Task 8's checklist).

## File Structure

```
crates/exo/src/recording/
  mod.rs            shared types; the app-wide Recorder (Task 0 types, Task 6 logic)
  naming.rs         file names (Task 1)
  pick.rs           which event a recording belongs to (Task 1)
  library.rs        recordings.json: the list of recordings and their events (Task 2)
  settings.rs       recording.json: folder and display (Task 2)
  macos/mod.rs
  macos/capture.rs      ScreenCaptureKit → AVAssetWriter engine (Task 3)
  macos/permissions.rs  screen and microphone permission, System Settings panes (Task 3)
  macos/status_item.rs  the menu bar item and its timer (Task 4)
  macos/hotkey.rs       ⌃⌥⌘R, system-wide (Task 4)
  macos/player.rs       AVPlayerView over the egui window (Task 5)
crates/exo/src/calendar/details.rs   Row::Recording (Task 7)
crates/exo/src/calendar/options.rs   Recordings folder row (Task 7)
crates/exo/src/app.rs, main.rs       wiring (Task 6)
fastlane/Fastfile                    usage description, entitlements (Task 6)
```

## Waves

- **Wave 0** (lead): Task 0.
- **Wave 1** (parallel, disjoint files): Tasks 1, 2, 3, 4, 5.
- **Wave 2** (parallel, disjoint files): Tasks 6 and 7.
- **Wave 3** (lead): Task 8.

---

### Task 0: Dependencies and shared types (lead)

**Files:** `Cargo.toml`, `crates/exo/Cargo.toml`, `crates/exo/src/lib.rs`, `crates/exo/src/recording/mod.rs`, `crates/exo/src/recording/macos/mod.rs`, the spec copied into `docs/superpowers/specs/`.

**Produces** (in `recording/mod.rs`, all `pub(crate)`):

```rust
/// How a recording is encoded.
pub(crate) struct Encoding { pub max_width: u32, pub fps: u32, pub video_bitrate: u32, pub audio_bitrate: u32 }
impl Default for Encoding { /* 2560, 30, 2_000_000, 128_000 */ }

/// A display that can be recorded. `id` is its CGDirectDisplayID.
pub(crate) struct Display { pub id: u32, pub name: String, pub main: bool }

/// What to record and where.
pub(crate) struct Start { pub path: PathBuf, pub display: Option<u32>, pub encoding: Encoding }

/// Why a recording didn't start.
pub(crate) enum Failure { Screen, Microphone, NoDisplay, Folder(PathBuf), Other(String) }
impl Failure { pub(crate) fn message(&self) -> String }   // copy for the menu

/// What the engine reports, in order.
pub(crate) enum EngineEvent { Started, Failed(Failure), Ended { error: Option<String> } }

/// The thing that records. The real one is `macos::capture::Capture`; tests use `tests::Fake`.
pub(crate) trait Engine {
    fn displays(&self) -> Vec<Display>;
    fn start(&mut self, start: Start);          // answers later with Started or Failed
    fn stop(&mut self);                         // answers later with Ended
    fn poll(&mut self) -> Vec<EngineEvent>;     // main thread, drains what has happened
}

/// Whether this Mac can record (macOS 15+).
pub(crate) fn supported() -> bool;
```

- [ ] Add the five `objc2-*` crates to the workspace and to `crates/exo` (macOS target only) with the features Tasks 3–5 name; add `NSStatusItem`, `NSStatusBar`, `NSStatusBarButton`, `NSTimer`, `NSProcessInfo`, `NSView`, `NSRunningApplication` features where missing.
- [ ] Write `recording/mod.rs` with the types above, `mod` lines for every file in File Structure (each file created with its module doc comment only), and `supported()` from `NSProcessInfo::operatingSystemVersion`.
- [ ] Commit: `feat: recording's shared types and its macOS frameworks`.

### Task 1: File names and picking the event

**Files:** `crates/exo/src/recording/naming.rs`, `crates/exo/src/recording/pick.rs` (tests inline, `#[cfg(test)] mod tests`).

**Produces:**

```rust
// naming.rs
/// `2026-11-17 09.00 Eng Review.mov`, or `… Recording.mov` without a title.
pub(crate) fn file_name(started: &jiff::Zoned, title: Option<&str>) -> String;
/// `name` in `folder`, or `name 2`, `name 3`… when `taken` says the path exists.
pub(crate) fn available(folder: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf;

// pick.rs
pub(crate) struct Candidate {
    pub account: String, pub key: String, pub title: String,
    pub start: jiff::Timestamp, pub end: jiff::Timestamp,
    pub all_day: bool, pub organizer: bool,
    pub rsvp: Option<Rsvp>,          // None: not invited
    pub has_link: bool,
}
pub(crate) enum Rsvp { Accepted, Tentative, NeedsAction, Declined }
/// The index of the event a recording started at `now` belongs to.
pub(crate) fn pick(candidates: &[Candidate], now: jiff::Timestamp) -> Option<usize>;
```

- [ ] Tests first, `naming`: `a_recording_is_named_after_its_start_and_event` (`2026-11-17 09.00 Eng Review.mov`), `an_unlinked_recording_is_called_recording`, `a_title_is_cleaned_for_a_file_name` (`Q4: plan/review\nnotes` → `Q4 plan review notes`; leading dots and surrounding spaces dropped; an empty result falls back to `Recording`), `a_long_title_is_cut_to_fit` (300 `é`s → whole name ≤ 200 bytes, cut on a char boundary), `a_taken_name_gets_a_number` (`X.mov` taken → `X 2.mov`; `X.mov` and `X 2.mov` taken → `X 3.mov`).
- [ ] Tests first, `pick`: one per rule: happening now counts; starts in 10 min counts, in 11 doesn't; ended a minute ago doesn't; all-day never; declined never; not invited and not organiser never; organiser with no attendees counts; with a link beats without; accepted beats tentative; then closest start; no candidates → `None`.
- [ ] Implement both; commit `feat: a recording's file name and the event it belongs to`.

### Task 2: The recordings list and the folder setting

**Files:** `crates/exo/src/recording/library.rs`, `crates/exo/src/recording/settings.rs` (tests inline, with `tempfile`).

Pattern to copy: `crates/exo/src/downloads.rs` (`install`, `choose`, the value kept in `ctx.data` temp, `fastframe_file::write`).

**Produces:**

```rust
// library.rs: <state>/recordings.json
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub(crate) struct Entry {
    pub path: PathBuf, pub started: jiff::Timestamp,
    pub event: Option<Linked>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub(crate) struct Linked { pub account: String, pub key: String, pub title: String }
#[derive(Clone)]
pub(crate) struct Library { /* Arc<Mutex<…>> over the file */ }
impl Library {
    pub(crate) fn load(state: &Path) -> Self;                 // a missing or unreadable file is an empty list
    pub(crate) fn add(&self, entry: Entry);                   // writes the file
    pub(crate) fn of(&self, account: &str, key: &str) -> Vec<Entry>;   // oldest first
    pub(crate) fn relocate(&self, old: &Path, new: PathBuf);  // Locate…
}

// settings.rs: <state>/recording.json
pub(crate) fn install(ctx: &egui::Context, state: &Path);
pub(crate) fn folder(ctx: &egui::Context) -> PathBuf;         // chosen, else ~/Movies/Exo Recordings
pub(crate) fn choose(ctx: &egui::Context, folder: PathBuf) -> Result<(), crate::downloads::Error>;  // refuses a folder inside the app
pub(crate) fn display(ctx: &egui::Context) -> Option<u32>;
pub(crate) fn choose_display(ctx: &egui::Context, display: Option<u32>);
/// The same values for code with no egui frame (the Recorder): read from the file's shared copy.
#[derive(Clone)] pub(crate) struct Shared { /* Arc<Mutex<…>> */ }
pub(crate) fn shared(ctx: &egui::Context) -> Shared;
impl Shared { pub(crate) fn folder(&self) -> PathBuf; pub(crate) fn display(&self) -> Option<u32>; pub(crate) fn choose_display(&self, display: Option<u32>); }
```

- [ ] Tests first: `recordings_are_listed_for_their_event_oldest_first`, `the_list_survives_a_reload`, `a_broken_file_is_an_empty_list_and_is_not_overwritten_until_something_is_added`, `a_recording_found_again_keeps_its_event`, `the_folder_defaults_to_movies_exo_recordings`, `a_chosen_folder_is_kept_across_launches`, `a_folder_inside_the_app_is_refused`.
- [ ] Implement; commit `feat: the list of recordings and where they're kept`.

### Task 3: The capture engine

**Files:** `crates/exo/src/recording/macos/capture.rs`, `crates/exo/src/recording/macos/permissions.rs`.

Binding sources to read (public crates, unpacked for reference): `…/scratchpad/crates-src/objc2-screen-capture-kit-0.3.2`, `objc2-av-foundation-0.3.2`, `objc2-core-media-0.3.2`, `objc2-core-video-0.3.2`.

**Consumes:** `Engine`, `Start`, `Encoding`, `Display`, `Failure`, `EngineEvent` from Task 0.

**Produces:**

```rust
// capture.rs
pub(crate) struct Capture { /* … */ }
impl Capture { pub(crate) fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self }   // `wake` is called after every event is queued
impl Engine for Capture { … }

// permissions.rs
pub(crate) fn screen() -> bool;            // CGPreflightScreenCaptureAccess, asking once with CGRequestScreenCaptureAccess
pub(crate) fn microphone(then: impl FnOnce(bool) + Send + 'static);   // AVCaptureDevice authorizationStatus / requestAccess
pub(crate) fn open_screen_settings();      // x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture
pub(crate) fn open_microphone_settings();  // …?Privacy_Microphone
```

Decisions:

- `start`: check the folder exists or can be created (`Failure::Folder`), then screen permission (`Failure::Screen`), then microphone (`Failure::Microphone`), then `SCShareableContent` for the display (`Failure::NoDisplay`).
- `SCStreamConfiguration`: width/height = the display's pixel size scaled so width ≤ `max_width`, both even; `minimumFrameInterval` 1/`fps`; `capturesAudio`, `captureMicrophone`, `excludesCurrentProcessAudio` all true; `showsCursor` true; pixel format 420v; queue depth 6.
- Three stream outputs (screen, audio, microphone) on one serial dispatch queue; the writer is touched only on that queue.
- `AVAssetWriter` for QuickTime movie with `movieFragmentInterval` of 10 s, so a crash loses at most the last fragment. Inputs, all `expectsMediaDataInRealTime`: video (HEVC, the size above, `AVVideoAverageBitRateKey` = `video_bitrate`, `AVVideoExpectedSourceFrameRateKey` = `fps`, max key-frame interval 300 frames) and **two AAC audio tracks** (computer, 2 channels; microphone, 1 channel; 48 kHz; `audio_bitrate` each). Both tracks enabled, so QuickTime and `AVPlayer` play them together. *(Checked by ear in Task 8; if only one is heard, they are mixed into one track instead.)*
- The session starts at the first complete video frame's time. Screen buffers whose `SCStreamFrameInfo` status isn't complete are skipped. Audio before the session start is dropped.
- A watchdog: 5 s after `Started`, if the computer-audio output or the microphone output has delivered nothing, stop and report `Ended { error: Some("no sound from the computer" | "no sound from the microphone") }`.
- `stop`, the stream's `didStopWithError`, and the display going away all go through one `finish`, which marks inputs finished, calls `finishWriting`, then queues `Ended`. `finish` is idempotent.
- `Drop` for `Capture` stops and waits up to 5 s for `finishWriting` (Exo quitting).

- [ ] Unit tests (pure helpers only): `the_frame_is_scaled_to_2560_wide_and_even` (3456×2234 → 2560×1654; 1920×1080 unchanged; 5120×2880 → 2560×1440), `a_missing_folder_is_created`, `a_folder_that_cant_be_made_fails_naming_it`.
- [ ] Implement; commit `feat: a display, the computer's audio and the microphone are recorded to an HEVC movie`.

### Task 4: The menu bar item and the hot key

**Files:** `crates/exo/src/recording/macos/status_item.rs`, `crates/exo/src/recording/macos/hotkey.rs`.

Pattern to copy: `crates/exo/src/desktop/menu.rs` (`define_class!` handler kept in a `thread_local!`, `fn item(...)`, `validateMenuItem:`).

**Produces:**

```rust
// status_item.rs
/// What the menu shows.
pub(crate) struct Shown {
    pub recording: Option<Duration>,        // elapsed, when recording
    pub starting: bool,
    pub event: Option<String>,              // "Recording: <title>"
    pub problem: Option<Problem>,           // why the last start failed
    pub displays: Vec<Display>, pub display: Option<u32>,
}
pub(crate) enum Problem { Screen, Microphone, Other(String) }
pub(crate) enum Chosen { Toggle, Display(Option<u32>), ShowInFinder, OpenSettings(Problem) }
pub(crate) struct StatusItem { /* … */ }
impl StatusItem {
    /// Adds the item. `tick` runs on the main thread once a second and whenever the menu is about to open; `chosen` when an item is picked.
    pub(crate) fn install(mtm: MainThreadMarker, tick: Box<dyn Fn()>, chosen: Box<dyn Fn(Chosen)>) -> Self;
    pub(crate) fn show(&self, shown: &Shown);
}
/// `12:34`, or `1:02:03` from an hour on.
pub(crate) fn elapsed(time: Duration) -> String;

// hotkey.rs
/// Registers ⌃⌥⌘R system-wide; `pressed` runs on the main thread. `None` when macOS refuses (the keys are taken).
pub(crate) fn register(mtm: MainThreadMarker, pressed: Box<dyn Fn()>) -> Option<HotKey>;
pub(crate) struct HotKey { /* unregisters on drop */ }
```

Decisions:

- Idle: the SF Symbol `record.circle` as a template image, no title. Recording: `record.circle.fill` tinted red with the title `elapsed(time)` in monospaced digits. Starting: the idle glyph with title `…`.
- Menu, top to bottom: `Start Recording` / `Stop Recording` (key equivalent shown as ⌃⌥⌘R); `Recording: <title>` (disabled, only when linked); a problem line with `Open System Settings…` (only after a refused permission) or the plain message; `Display ▸` (only with two or more displays; a check on the chosen one); `Show Recordings in Finder`.
- The timer is an `NSTimer` on the main run loop in common modes, so it runs while a menu is open and while Exo is hidden.
- Hot key: Carbon `RegisterEventHotKey` (key code 15, `cmdKey | optionKey | controlKey`) with `InstallEventHandler` on the application target, declared in an `extern "C"` block linked to `Carbon.framework`.

- [ ] Unit tests: `elapsed_time_reads_as_minutes_and_seconds` (0 → `0:00`, 754 s → `12:34`, 3723 s → `1:02:03`), and `the_menu_lists_what_applies` on a pure `fn entries(shown: &Shown) -> Vec<Entry>` that the AppKit code renders (idle one display; recording linked; refused microphone; two displays).
- [ ] Implement; commit `feat: a record item in the menu bar and ⌃⌥⌘R from any app`.

### Task 5: The embedded player

**Files:** `crates/exo/src/recording/macos/player.rs`.

Patterns to copy: finding winit's view and converting egui points (`crates/exo/src/desktop/titles.rs:84-97`), flipped y (`crates/exo/src/desktop/drag/macos.rs:552-560`), the per-frame `end` hook (`titles::end`).

**Produces:**

```rust
/// Shows `file` in a native player over `rect` (egui points), cut off outside `clip`, for this frame. Call every frame it should show.
pub(crate) fn show(ctx: &egui::Context, file: &Path, rect: egui::Rect, clip: egui::Rect);
/// Hides the player for this frame without losing its place in the film (a menu or alert is over the popup).
pub(crate) fn cover(ctx: &egui::Context);
/// Call at the end of every frame: removes a player nothing showed this frame.
pub(crate) fn end(ctx: &egui::Context);
/// The film's width over its height, once known (16:9 until then). Reads the file's first video track.
pub(crate) fn aspect(file: &Path) -> f32;
```

Decisions:

- One player at a time, in a `thread_local!`. An `AVPlayerView` (inline controls style) inside a plain container `NSView` whose frame is `rect ∩ clip` and which clips its subviews; the player view's frame inside it is offset so the film stays in place as the section scrolls.
- The container is a subview of winit's content view, above it. A different `file` replaces the player's item; the same file keeps playing across frames.
- Removing pauses first. `end` with nothing shown removes the container.
- `aspect` is cached per path.

- [ ] Unit test (pure): `the_player_is_cut_to_the_popups_body` on `fn frames(rect, clip, zoom, view_height, flipped) -> Option<(Container, Inner)>` (fully visible; half scrolled off the top; entirely outside → `None`; zoom 1.25).
- [ ] Implement; commit `feat: a film plays in a native player laid over the window`.

### Task 6: The recorder and its wiring

**Files:** `crates/exo/src/recording/mod.rs`, `crates/exo/src/app.rs`, `crates/exo/src/main.rs`, `fastlane/Fastfile`, `fastlane/Exo.entitlements` (new).

**Consumes:** everything from Tasks 0–4.

**Produces:**

```rust
/// Where a recording's event comes from: one per signed-in account, refreshed by `App` each frame.
pub(crate) struct Source { pub account: String, pub events: Arc<dyn Fn(jiff::Timestamp) -> Vec<pick::Candidate> + Send + Sync> }

pub(crate) struct Recorder<E: Engine> { /* state: Idle | Starting | Recording | Stopping */ }
impl<E: Engine> Recorder<E> {
    pub(crate) fn new(engine: E, library: Library, settings: settings::Shared, clock: Clock) -> Self;
    pub(crate) fn set_sources(&mut self, sources: Vec<Source>);
    pub(crate) fn toggle(&mut self);                 // menu item and hot key
    pub(crate) fn tick(&mut self) -> status_item::Shown;   // drains the engine, returns what to show
    pub(crate) fn choose_display(&mut self, display: Option<u32>);
    pub(crate) fn recording(&self) -> bool;
    pub(crate) fn shut_down(&mut self);              // Exo is quitting: stop and wait for the file
}
/// Installs the app's recorder (status item, hot key) on the main thread. Does nothing below macOS 15 or off the main thread.
pub(crate) fn install(ctx: &egui::Context, state: &Path, clock: Clock);
/// Hands the recorder this frame's accounts.
pub(crate) fn set_sources(sources: Vec<Source>);
pub(crate) fn shut_down();
pub(crate) fn library(ctx: &egui::Context) -> Option<Library>;
```

Decisions:

- `toggle` in `Idle`: read the clock, gather candidates from every source, `pick`, build the path with `naming`, call `engine.start`, go to `Starting`. In `Starting` or `Stopping`: ignored. In `Recording`: `engine.stop`, go to `Stopping`.
- `Started` → `Recording` and `library.add(entry)` at once, so a crash still leaves the film linked. `Failed(f)` → `Idle` with the problem shown until the next start. `Ended { error }` → `Idle`; an error is shown as the problem.
- A source's `events` reads that account's own calendars (`own_calendars`, `crates/exo/src/calendar/sync.rs:1714`) for today from the store (`Store::events`, cached, through `block_on_runtime`) and maps `CalendarEvent` to `Candidate` (`is_me_organizer`, `my_rsvp`, `EventTime::is_all_day`, `video_uri_of`/`conference`); the key is the UI event's `unique_key`.
- `App` calls `recording::set_sources` when its accounts change, and `recording::shut_down()` from its quit path (`desktop::confirm_quit` / `impl Drop for App`).
- `Fastfile`: `NSMicrophoneUsageDescription` = `Exo records your microphone when you record a meeting, so your side of the call is in the recording.`; the `release` lane signs with `Exo.entitlements` holding `com.apple.security.device.audio-input`.

- [ ] Tests first, on `Recorder<Fake>` with a fixed clock (`tests::Fake` records calls and replays queued events): `a_recording_is_named_after_the_meeting_under_way_and_linked_to_it`, `with_no_meeting_it_is_called_recording_and_linked_to_nothing`, `a_second_press_while_starting_is_ignored`, `a_press_while_recording_stops_it`, `a_refused_microphone_shows_in_the_menu_and_nothing_is_listed`, `a_recording_that_ends_by_itself_returns_to_idle_with_its_reason`, `a_taken_name_gets_a_number`, `the_chosen_display_is_the_one_recorded`.
- [ ] Implement; commit `feat: recording starts and stops from the menu bar, named after the meeting under way`.

### Task 7: Calendar Settings row and the event's Recording section

**Files:** `crates/exo/src/calendar/options.rs`, `crates/exo/src/calendar/editing.rs`, `crates/exo/src/calendar/details.rs`, `crates/exo/src/calendar/views.rs`, `crates/exo/src/calendar/mod.rs` (test accessors), `crates/exo/tests/integration/calendar.rs`, `crates/exo/tests/integration/support/mod.rs`.

**Consumes:** `recording::settings::{folder, choose}`, `recording::library::{Library, Entry}`, `recording::macos::player::{show, cover, end, aspect}`, `recording::supported()`, `crate::downloads::pick`, `crate::compose::picker` (file picker).

Decisions:

- Options: a `Recordings folder` row under Meeting Links: the folder's path (home shown as `~`, middle-elided to fit) and a `Choose…` link, as "Manage notification settings" is drawn. `body_height()` and `links_top()` grow by the row. Hidden when `!recording::supported()`. New `OptionsAction::ChooseRecordingsFolder`, handled in `calendar_show_options` with `downloads::pick` then `settings::choose`; a refusal is a toast.
- Details: `Row::Recording { entries: Vec<Shown>, selected: usize }` after the conference row, only when the library has entries for the event. Its height: a 20 px title line, the player at the popup's content width × the film's aspect, a 24 px line with `Show in Finder`, and, with more than one, a line per recording (`HH:MM`, the selected one marked). A missing file shows `Recording not found` and `Locate…` in place of the player.
- The player is shown through `player::show(ctx, file, rect, viewport)`; while the popup's `…` menu, copy tooltip or an alert is up, `player::cover`. `player::end(ctx)` is called beside `titles::end(&ctx)` in `App::frame`.
- New `DetailsAction::{RevealRecording(PathBuf), LocateRecording(PathBuf), SelectRecording(usize)}`.
- Test accessors on `Mail`: `calendar_details_recordings() -> Vec<String>` (file names shown), `calendar_options_recordings_folder() -> Option<String>`; the fixture gets `add_recording(key, path)`.

- [ ] Tests first (integration, `calendar.rs`): `an_event_with_a_recording_shows_it_in_its_details`, `an_event_without_one_has_no_recording_section`, `a_recording_whose_file_is_gone_says_so_and_offers_to_locate_it`, `two_recordings_of_one_event_are_listed_in_order`, `calendar_settings_show_the_recordings_folder` (default `~/Movies/Exo Recordings`), and that existing options tests still click the right rows (use row accessors, not pixels).
- [ ] Implement; commit `feat: a meeting's recording plays from its details, and Calendar Settings choose where recordings go`.

### Task 8: Integrate, verify, tune (lead)

- [ ] Revyl: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`; fix what they find (the native code has only been read, not compiled, until here).
- [ ] Screenshots on Revyl with `shot`: Calendar Settings with the row; an event's details with a Recording section (file missing, since Revyl can't record).
- [ ] Adversarial review of the whole diff by a fresh agent; fix what it finds.
- [ ] Build `Email.app` on Revyl, hand it to Gireesh. He records one minute of a real call; the lead reads the file with `ffprobe`/`mdls`/`afinfo` only (codec, size, bitrate, two audio tracks, duration) and tunes `Encoding` until an hour comes to about 1 GB with small text legible (his judgement). Final numbers go in the task log.
- [ ] By hand on his Mac: both voices in Exo's player and in QuickTime; refuse each permission once; unplug a second display mid-recording if he has one; quit Exo mid-recording and play the file; scroll and close the popup while playing; `⌃⌥⌘R` from Zoom.
- [ ] PR with a demo (a screen capture of the menu bar item and the event's player, no real meeting content).
