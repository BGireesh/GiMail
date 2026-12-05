//! Control-Option-Command-R from any app.
//!
//! The keys are a Carbon hot key, which macOS still sends to an app that isn't in front and which
//! needs no permission. Carbon tells the app's event target on the main run loop, so the press
//! reaches the recorder on the main thread. No crate here binds Carbon, so the few items needed
//! are declared below.

use std::ffi::c_void;
use std::ptr;

use objc2::MainThreadMarker;

/// Carbon's result code, zero for no error.
type OsStatus = i32;
/// Where Carbon sends events: an `EventTargetRef`.
type EventTarget = *mut c_void;
/// An installed handler: an `EventHandlerRef`.
type EventHandler = *mut c_void;
/// The chain of handlers an event is going through: an `EventHandlerCallRef`.
type EventHandlerCall = *mut c_void;
/// An event: an `EventRef`.
type Event = *mut c_void;
/// A registered hot key: an `EventHotKeyRef`.
type EventHotKey = *mut c_void;
/// A handler's function: an `EventHandlerUPP`, which is a plain function pointer on macOS.
type EventHandlerProc = unsafe extern "C" fn(EventHandlerCall, Event, *mut c_void) -> OsStatus;

/// The kind of event a handler is for: Carbon's `EventTypeSpec`. Carbon packs its structs to two
/// bytes, which changes nothing for two `u32`s.
#[repr(C)]
struct EventTypeSpec {
    /// The event's class, a four-character code.
    class: u32,
    /// Its kind within the class.
    kind: u32,
}

/// What names a hot key: Carbon's `EventHotKeyID`.
#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyId {
    /// The app's four-character code.
    signature: u32,
    /// The hot key's number within the app.
    id: u32,
}

/// `kEventClassKeyboard`, `'keyb'`.
const KEYBOARD_CLASS: u32 = u32::from_be_bytes(*b"keyb");
/// `kEventHotKeyPressed`.
const HOT_KEY_PRESSED: u32 = 5;
/// `kEventParamDirectObject`, `'----'`: the hot key's id, in a hot key's event.
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
/// `typeEventHotKeyID`, `'hkid'`.
const HOT_KEY_ID_TYPE: u32 = u32::from_be_bytes(*b"hkid");
/// `cmdKey`.
const COMMAND: u32 = 0x0100;
/// `optionKey`.
const OPTION: u32 = 0x0800;
/// `controlKey`.
const CONTROL: u32 = 0x1000;
/// The virtual key code of R, `kVK_ANSI_R`.
const KEY_R: u32 = 15;
/// `eventNotHandledErr`, which lets Carbon offer the event to the next handler.
const NOT_HANDLED: OsStatus = -9874;
/// The hot key's name: Exo's record key.
const ID: EventHotKeyId = EventHotKeyId {
    signature: u32::from_be_bytes(*b"ExoR"),
    id: 1,
};

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    /// The target of events sent to the app.
    fn GetApplicationEventTarget() -> EventTarget;
    /// Has `handler` called with `user_data` for the `count` kinds of event at `kinds`.
    fn InstallEventHandler(
        target: EventTarget,
        handler: EventHandlerProc,
        count: usize,
        kinds: *const EventTypeSpec,
        user_data: *mut c_void,
        installed: *mut EventHandler,
    ) -> OsStatus;
    /// Takes an installed handler away.
    fn RemoveEventHandler(handler: EventHandler) -> OsStatus;
    /// Reads the parameter `name` of `event`, of type `kind`, into the `size` bytes at `data`.
    fn GetEventParameter(
        event: Event,
        name: u32,
        kind: u32,
        actual_kind: *mut u32,
        size: usize,
        actual_size: *mut usize,
        data: *mut c_void,
    ) -> OsStatus;
    /// Has `target` told when the key `code` is pressed with `modifiers` held, in any app.
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: EventHotKeyId,
        target: EventTarget,
        options: u32,
        registered: *mut EventHotKey,
    ) -> OsStatus;
    /// Gives a registered hot key up.
    fn UnregisterEventHotKey(hot_key: EventHotKey) -> OsStatus;
}

/// ⌃⌥⌘R, registered until it's dropped.
pub(crate) struct HotKey {
    /// The registered keys, or null before they're registered.
    hot_key: EventHotKey,
    /// The installed handler, or null before it's installed.
    handler: EventHandler,
    /// What a press runs, boxed so Carbon has a thin pointer that stays put. It's from
    /// `Box::into_raw`, and freed when this is dropped.
    pressed: *mut Box<dyn Fn()>,
}

/// Registers ⌃⌥⌘R system-wide. `pressed` runs on the main thread. `None` when macOS refuses (the
/// keys are taken).
pub(crate) fn register(_mtm: MainThreadMarker, pressed: Box<dyn Fn()>) -> Option<HotKey> {
    // Dropping this on the way out undoes whatever was done.
    let mut key = HotKey {
        hot_key: ptr::null_mut(),
        handler: ptr::null_mut(),
        pressed: Box::into_raw(Box::new(pressed)),
    };
    let kind = EventTypeSpec {
        class: KEYBOARD_CLASS,
        kind: HOT_KEY_PRESSED,
    };
    // SAFETY: `on_press` has a Carbon handler's signature. `kind` is one `EventTypeSpec`, which
    // Carbon copies. The user data is the boxed closure, which outlives the handler: `HotKey`
    // removes the handler before it frees the closure. The last argument is a place for the
    // handler's reference.
    let status = unsafe {
        InstallEventHandler(
            GetApplicationEventTarget(),
            on_press,
            1,
            &raw const kind,
            key.pressed.cast(),
            &raw mut key.handler,
        )
    };
    if status != 0 {
        log::warn!("the record hot key's handler wasn't installed: {status}");
        return None;
    }
    // SAFETY: the target is the app's own, and the last argument is a place for the hot key's
    // reference.
    let status = unsafe {
        RegisterEventHotKey(
            KEY_R,
            COMMAND | OPTION | CONTROL,
            ID,
            GetApplicationEventTarget(),
            0,
            &raw mut key.hot_key,
        )
    };
    if status != 0 {
        log::warn!("⌃⌥⌘R wasn't registered: {status}");
        return None;
    }
    Some(key)
}

impl Drop for HotKey {
    /// Gives the keys up and removes the handler, and only then frees what a press runs.
    fn drop(&mut self) {
        // SAFETY: each reference is null or the one Carbon gave, used here once. With the handler
        // removed nothing calls the closure, which is the box `register` leaked, freed here once.
        unsafe {
            if !self.hot_key.is_null() {
                UnregisterEventHotKey(self.hot_key);
            }
            if !self.handler.is_null() {
                RemoveEventHandler(self.handler);
            }
            drop(Box::from_raw(self.pressed));
        }
    }
}

/// Carbon's handler for a pressed hot key: runs the closure in `user_data` when the key is Exo's
/// record key and this is the main thread.
unsafe extern "C" fn on_press(
    _call: EventHandlerCall,
    event: Event,
    user_data: *mut c_void,
) -> OsStatus {
    if MainThreadMarker::new().is_none() || event.is_null() || user_data.is_null() {
        return NOT_HANDLED;
    }
    let mut id = EventHotKeyId {
        signature: 0,
        id: 0,
    };
    // SAFETY: `event` is the event Carbon is handing over, and `id` has room for the
    // `EventHotKeyID` asked for.
    let status = unsafe {
        GetEventParameter(
            event,
            DIRECT_OBJECT,
            HOT_KEY_ID_TYPE,
            ptr::null_mut(),
            size_of::<EventHotKeyId>(),
            ptr::null_mut(),
            (&raw mut id).cast(),
        )
    };
    if status != 0 || id.signature != ID.signature || id.id != ID.id {
        return NOT_HANDLED;
    }
    // SAFETY: the user data is the closure `register` boxed, which `HotKey` frees only after this
    // handler is removed, and this is the main thread, where it was made.
    let pressed = unsafe { &*user_data.cast::<Box<dyn Fn()>>() };
    pressed();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keys_are_control_option_command_r() {
        assert_eq!(COMMAND | OPTION | CONTROL, 0x1900);
        assert_eq!(KEY_R, 15);
        assert_eq!(KEYBOARD_CLASS, 0x6B65_7962, "'keyb'");
        assert_eq!(HOT_KEY_ID_TYPE, 0x686B_6964, "'hkid'");
        assert_eq!(size_of::<EventHotKeyId>(), 8);
        assert_eq!(size_of::<EventTypeSpec>(), 8);
    }
}
