//! macOS's permission to record the screen and use the microphone.
//!
//! Recording the screen is also what lets Exo record the computer's audio. macOS asks for each
//! permission once. After a refusal only System Settings can grant it, so each has a pane to open.
//! A screen permission granted there while Exo runs is found by trying to record again.

use std::{
    cell::Cell,
    sync::atomic::{AtomicBool, Ordering},
};

use block2::RcBlock;
use objc2::{MainThreadMarker, runtime::Bool};
use objc2_app_kit::NSWorkspace;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_foundation::{NSString, NSURL};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    /// Whether Exo may record the screen, without asking.
    fn CGPreflightScreenCaptureAccess() -> bool;
    /// Asks to record the screen, which shows macOS's prompt the first time. Returns whether Exo
    /// may.
    fn CGRequestScreenCaptureAccess() -> bool;
}

/// The Screen & System Audio Recording pane of System Settings.
const SCREEN_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
/// The Microphone pane of System Settings.
const MICROPHONE_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";

/// Whether Exo has asked to record the screen since it launched.
static ASKED_FOR_SCREEN: AtomicBool = AtomicBool::new(false);

/// Whether a recording of the screen and the computer's audio is worth trying. It is when macOS
/// says Exo may. The first time macOS says it may not, macOS is asked, which shows its prompt if
/// it never has, and the answer is that request's.
///
/// After that first time the answer is always yes: macOS's own answer stays what it was when Exo
/// launched, even once the permission is granted in System Settings, so it can't be trusted to
/// refuse. ScreenCaptureKit is left to decide, and it refuses with an error that `capture` reports
/// as the screen's permission.
pub(crate) fn screen() -> bool {
    // SAFETY: takes no arguments and only reads Exo's permission.
    if unsafe { CGPreflightScreenCaptureAccess() } || ASKED_FOR_SCREEN.swap(true, Ordering::Relaxed)
    {
        return true;
    }
    // SAFETY: takes no arguments. At most it shows macOS's prompt.
    unsafe { CGRequestScreenCaptureAccess() }
}

/// Tells `then` whether Exo may use the microphone, asking with macOS's prompt if it never has.
/// `then` is called at once when the answer is known, and otherwise on a thread of macOS's once
/// the prompt is answered.
pub(crate) fn microphone(then: impl FnOnce(bool) + Send + 'static) {
    // SAFETY: an AVFoundation constant, which is only read.
    let Some(audio) = (unsafe { AVMediaTypeAudio }) else {
        then(false);
        return;
    };
    // SAFETY: `audio` is a media type the microphone's permission is kept for.
    let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) };
    if status == AVAuthorizationStatus::Authorized {
        then(true);
    } else if status == AVAuthorizationStatus::NotDetermined {
        // The block may be called more than once as far as its type goes, and `then` only once.
        let then = Cell::new(Some(then));
        let answered = RcBlock::new(move |granted: Bool| {
            if let Some(then) = then.take() {
                then(granted.as_bool());
            }
        });
        // SAFETY: `audio` is a media type, and AVFoundation copies the block, which owns all it
        // captures.
        unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &answered) };
    } else {
        then(false);
    }
}

/// Opens System Settings where recording the screen and the computer's audio is allowed.
pub(crate) fn open_screen_settings() {
    open(SCREEN_SETTINGS);
}

/// Opens System Settings where using the microphone is allowed.
pub(crate) fn open_microphone_settings() {
    open(MICROPHONE_SETTINGS);
}

/// Opens a pane of System Settings by its URL.
fn open(pane: &str) {
    let Some(_mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(url) = NSURL::URLWithString(&NSString::from_str(pane)) else {
        return;
    };
    if !NSWorkspace::sharedWorkspace().openURL(&url) {
        log::warn!("couldn't open System Settings at {pane}");
    }
}
