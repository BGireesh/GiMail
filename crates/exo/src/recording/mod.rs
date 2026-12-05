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

use std::path::PathBuf;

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
