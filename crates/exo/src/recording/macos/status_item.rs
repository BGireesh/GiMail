//! The record item in the menu bar.
//!
//! Idle, it's a grey record glyph. While a recording starts it has `…` beside it, and while one is
//! under way the glyph is red with the time recorded so far. Its menu starts and stops recording,
//! names the meeting being recorded, says why the last start failed, picks the display and shows
//! the recordings in Finder.
//!
//! What the menu lists is worked out by [`entries`], which is plain Rust. The AppKit code only
//! draws it. A timer on the main run loop calls `tick` once a second, in the common modes, so the
//! time keeps counting while a menu is open and while Exo is hidden.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSCellImagePosition, NSColor, NSControlStateValueOff, NSControlStateValueOn,
    NSEventModifierFlags, NSFont, NSImage, NSImageSymbolConfiguration, NSMenu, NSMenuDelegate,
    NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{
    NSArray, NSObject, NSObjectProtocol, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer,
    ns_string,
};

use crate::recording::{Display, Failure};

/// The longest a meeting's title is in the menu, in characters.
const TITLE_LIMIT: usize = 60;
/// The tag of `Open System Settings…` after the screen was refused.
const SCREEN_TAG: isize = 1;
/// The tag of `Open System Settings…` after the microphone was refused.
const MICROPHONE_TAG: isize = 2;

/// What the menu shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Shown {
    /// How long the recording under way has run.
    pub recording: Option<Duration>,
    /// Whether a recording is starting.
    pub starting: bool,
    /// The title of the meeting the recording belongs to, shown as `Recording: <title>`.
    pub event: Option<String>,
    /// Why the last start failed.
    pub problem: Option<Problem>,
    /// The displays that can be recorded.
    pub displays: Vec<Display>,
    /// The display chosen, or the main one.
    pub display: Option<u32>,
}

/// Why the last start failed, as the menu tells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    /// macOS doesn't let Exo record the screen.
    Screen,
    /// macOS doesn't let Exo use the microphone.
    Microphone,
    /// Anything else, in words.
    Other(String),
}

/// What was picked from the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Chosen {
    /// `Start Recording` or `Stop Recording`.
    Toggle,
    /// A display under `Display`, or the main one.
    Display(Option<u32>),
    /// `Show Recordings in Finder`.
    ShowInFinder,
    /// `Open System Settings…`, for the permission that was refused.
    OpenSettings(Problem),
}

/// A line of the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    /// `Start Recording` or `Stop Recording`, which can't be chosen while a recording starts.
    Toggle {
        /// What it says.
        title: &'static str,
        /// Whether it can be chosen.
        enabled: bool,
    },
    /// A line that only says something.
    Note(String),
    /// A refused permission: its message, and `Open System Settings…` under it.
    Settings {
        /// What was refused.
        message: String,
        /// Which permission's pane to open.
        problem: Problem,
    },
    /// `Display ▸`: each display's name, what choosing it records, and whether it's checked.
    Displays(Vec<(String, Option<u32>, bool)>),
    /// `Show Recordings in Finder`.
    Finder,
    /// A separator.
    Separator,
}

/// The menu for `shown`, top to bottom.
fn entries(shown: &Shown) -> Vec<Entry> {
    let recording = shown.recording.is_some();
    let mut entries = vec![Entry::Toggle {
        title: if recording {
            "Stop Recording"
        } else {
            "Start Recording"
        },
        enabled: recording || !shown.starting,
    }];
    if let Some(event) = shown.event.as_deref().filter(|_| recording) {
        entries.push(Entry::Note(format!("Recording: {}", one_line(event))));
    }
    match &shown.problem {
        Some(Problem::Screen) => entries.push(Entry::Settings {
            message: Failure::Screen.message(),
            problem: Problem::Screen,
        }),
        Some(Problem::Microphone) => entries.push(Entry::Settings {
            message: Failure::Microphone.message(),
            problem: Problem::Microphone,
        }),
        Some(Problem::Other(message)) => entries.push(Entry::Note(one_line(message))),
        None => {}
    }
    entries.push(Entry::Separator);
    if shown.displays.len() >= 2 {
        let displays = shown.displays.iter().map(|display| {
            let checked = match shown.display {
                Some(chosen) => chosen == display.id,
                None => display.main,
            };
            (display.name.clone(), Some(display.id), checked)
        });
        entries.push(Entry::Displays(displays.collect()));
    }
    entries.push(Entry::Finder);
    entries
}

/// `text` on one line, cut to [`TITLE_LIMIT`] characters.
fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= TITLE_LIMIT {
        return line;
    }
    let mut cut: String = line.chars().take(TITLE_LIMIT - 1).collect();
    cut.push('…');
    cut
}

/// `12:34`, or `1:02:03` from an hour on.
pub(crate) fn elapsed(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// How the item looks in the menu bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    /// The grey glyph.
    Idle,
    /// The grey glyph with `…`.
    Starting,
    /// The red glyph with the time.
    Recording,
}

impl Look {
    /// The look for `shown`.
    fn of(shown: &Shown) -> Self {
        if shown.recording.is_some() {
            Self::Recording
        } else if shown.starting {
            Self::Starting
        } else {
            Self::Idle
        }
    }
}

/// What the handler tells: the recorder's two closures, which stay on the main thread.
struct Told {
    /// Runs once a second and as the menu opens.
    tick: Box<dyn Fn()>,
    /// Runs when an item is picked.
    chosen: Box<dyn Fn(Chosen)>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and `Handler` doesn't implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ExoRecordItem"]
    #[ivars = Told]
    struct Handler;

    unsafe impl NSObjectProtocol for Handler {}

    impl Handler {
        /// The timer, once a second.
        #[unsafe(method(exoRecordTick:))]
        fn tick(&self, _timer: Option<&AnyObject>) {
            (self.ivars().tick)();
        }

        /// `Start Recording` or `Stop Recording`.
        #[unsafe(method(exoRecordToggle:))]
        fn toggle(&self, _sender: Option<&AnyObject>) {
            (self.ivars().chosen)(Chosen::Toggle);
        }

        /// A display under `Display`, whose item carries the display's id as its tag.
        #[unsafe(method(exoRecordDisplay:))]
        fn display(&self, sender: Option<&AnyObject>) {
            let Some(item) = sender.and_then(AnyObject::downcast_ref::<NSMenuItem>) else {
                return;
            };
            let display = u32::try_from(item.tag()).ok().filter(|id| *id != 0);
            (self.ivars().chosen)(Chosen::Display(display));
        }

        /// `Show Recordings in Finder`.
        #[unsafe(method(exoRecordShowInFinder:))]
        fn show_in_finder(&self, _sender: Option<&AnyObject>) {
            (self.ivars().chosen)(Chosen::ShowInFinder);
        }

        /// `Open System Settings…`, whose item's tag says which permission was refused.
        #[unsafe(method(exoRecordOpenSettings:))]
        fn open_settings(&self, sender: Option<&AnyObject>) {
            let item = sender.and_then(AnyObject::downcast_ref::<NSMenuItem>);
            let problem = match item.map(|item| item.tag()) {
                Some(SCREEN_TAG) => Problem::Screen,
                Some(MICROPHONE_TAG) => Problem::Microphone,
                _ => return,
            };
            (self.ivars().chosen)(Chosen::OpenSettings(problem));
        }
    }

    unsafe impl NSMenuDelegate for Handler {
        /// The menu is about to open, so the recorder says what to show now.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, _menu: &NSMenu) {
            (self.ivars().tick)();
        }
    }
);

/// The record item in the menu bar, there until it's dropped.
pub(crate) struct StatusItem {
    /// Proof of the main thread, which the item never leaves.
    mtm: MainThreadMarker,
    /// The item itself.
    item: Retained<NSStatusItem>,
    /// Its menu.
    menu: Retained<NSMenu>,
    /// The one-second timer.
    timer: Retained<NSTimer>,
    /// The target of the timer and of the menu's items, and the menu's delegate.
    handler: Retained<Handler>,
    /// The look the button has now.
    look: Cell<Option<Look>>,
    /// The entries the menu has now. The menu is rebuilt only when they change, since rebuilding
    /// an open menu every second would lose its highlight and close `Display`.
    entries: RefCell<Vec<Entry>>,
}

impl StatusItem {
    /// Adds the item. `tick` runs on the main thread once a second and whenever the menu is about
    /// to open. `chosen` runs when an item is picked.
    pub(crate) fn install(
        mtm: MainThreadMarker,
        tick: Box<dyn Fn()>,
        chosen: Box<dyn Fn(Chosen)>,
    ) -> Self {
        let this = Handler::alloc(mtm).set_ivars(Told { tick, chosen });
        // SAFETY: `NSObject`'s designated initializer.
        let handler: Retained<Handler> = unsafe { msg_send![super(this), init] };

        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            let size: f64 = NSFont::menuBarFontOfSize(0.0).pointSize();
            // SAFETY: `+[NSFont monospacedDigitSystemFontOfSize:weight:]` takes two `CGFloat`s,
            // which are `f64` on every Mac Exo runs on, and returns a font. The weight is
            // `NSFontWeightRegular`.
            let digits: Retained<NSFont> = unsafe {
                msg_send![NSFont::class(), monospacedDigitSystemFontOfSize: size, weight: 0.0_f64]
            };
            button.setFont(Some(&digits));
        }

        let menu = NSMenu::new(mtm);
        // Each item says whether it can be chosen.
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*handler)));
        item.setMenu(Some(&menu));

        // SAFETY: the handler answers `exoRecordTick:`, which takes the timer. The timer keeps the
        // handler until it's invalidated, when this is dropped.
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                1.0,
                &handler,
                sel!(exoRecordTick:),
                None,
                true,
            )
        };
        timer.setTolerance(0.1);
        // SAFETY: the mode is Foundation's own constant, and this is the main thread, whose run
        // loop it is.
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };

        let this = Self {
            mtm,
            item,
            menu,
            timer,
            handler,
            look: Cell::new(None),
            entries: RefCell::new(Vec::new()),
        };
        this.show(&Shown::default());
        this
    }

    /// Shows `shown` in the menu bar and in the menu.
    pub(crate) fn show(&self, shown: &Shown) {
        let look = Look::of(shown);
        if let Some(button) = self.item.button(self.mtm) {
            if self.look.replace(Some(look)) != Some(look) {
                button.setImage(glyph(look).as_deref());
                button.setImagePosition(match look {
                    Look::Idle => NSCellImagePosition::ImageOnly,
                    Look::Starting | Look::Recording => NSCellImagePosition::ImageLeft,
                });
            }
            let title = match (look, shown.recording) {
                (Look::Recording, Some(time)) => elapsed(time),
                (Look::Starting, _) => "…".to_owned(),
                _ => String::new(),
            };
            button.setTitle(&NSString::from_str(&title));
        }

        let entries = entries(shown);
        if *self.entries.borrow() == entries {
            return;
        }
        self.build(&entries);
        *self.entries.borrow_mut() = entries;
    }

    /// Fills the menu with `entries`.
    fn build(&self, entries: &[Entry]) {
        let mtm = self.mtm;
        let ours: Option<&AnyObject> = Some(&self.handler);
        self.menu.removeAllItems();
        for entry in entries {
            match entry {
                Entry::Toggle { title, enabled } => {
                    let toggle = item(mtm, title, Some(sel!(exoRecordToggle:)), ours);
                    toggle.setKeyEquivalent(ns_string!("r"));
                    toggle.setKeyEquivalentModifierMask(
                        NSEventModifierFlags::Control
                            | NSEventModifierFlags::Option
                            | NSEventModifierFlags::Command,
                    );
                    toggle.setEnabled(*enabled);
                    self.menu.addItem(&toggle);
                }
                Entry::Note(text) => self.menu.addItem(&note(mtm, text)),
                Entry::Settings { message, problem } => {
                    self.menu.addItem(&note(mtm, message));
                    let open = item(
                        mtm,
                        "Open System Settings…",
                        Some(sel!(exoRecordOpenSettings:)),
                        ours,
                    );
                    open.setTag(match problem {
                        Problem::Screen => SCREEN_TAG,
                        Problem::Microphone => MICROPHONE_TAG,
                        Problem::Other(_) => 0,
                    });
                    self.menu.addItem(&open);
                }
                Entry::Displays(displays) => {
                    let submenu = NSMenu::initWithTitle(mtm.alloc(), ns_string!("Display"));
                    submenu.setAutoenablesItems(false);
                    for (name, id, checked) in displays {
                        let display = item(mtm, name, Some(sel!(exoRecordDisplay:)), ours);
                        display.setTag(id.and_then(|id| isize::try_from(id).ok()).unwrap_or(0));
                        display.setState(if *checked {
                            NSControlStateValueOn
                        } else {
                            NSControlStateValueOff
                        });
                        submenu.addItem(&display);
                    }
                    let holder = item(mtm, "Display", None, None);
                    holder.setSubmenu(Some(&submenu));
                    self.menu.addItem(&holder);
                }
                Entry::Finder => self.menu.addItem(&item(
                    mtm,
                    "Show Recordings in Finder",
                    Some(sel!(exoRecordShowInFinder:)),
                    ours,
                )),
                Entry::Separator => self.menu.addItem(&NSMenuItem::separatorItem(mtm)),
            }
        }
    }
}

impl Drop for StatusItem {
    /// Takes the item out of the menu bar and stops the timer, which lets go of the handler.
    fn drop(&mut self) {
        self.timer.invalidate();
        self.menu.setDelegate(None);
        // The items hold the handler without retaining it.
        self.menu.removeAllItems();
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

/// An item titled `title` sending `action` to `target`.
fn item(
    mtm: MainThreadMarker,
    title: &str,
    action: Option<Sel>,
    target: Option<&AnyObject>,
) -> Retained<NSMenuItem> {
    // SAFETY: the actions take the sender, and the target (the handler) outlives its items: the
    // menu is emptied before the handler is let go.
    unsafe {
        let item = NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(title),
            action,
            ns_string!(""),
        );
        item.setTarget(target);
        item
    }
}

/// A line that only says `text`.
fn note(mtm: MainThreadMarker, text: &str) -> Retained<NSMenuItem> {
    let note = item(mtm, text, None, None);
    note.setEnabled(false);
    note
}

/// The glyph for `look`: `record.circle` as a template, which the menu bar colours itself, or
/// `record.circle.fill` in red while recording.
fn glyph(look: Look) -> Option<Retained<NSImage>> {
    if look != Look::Recording {
        let idle = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            ns_string!("record.circle"),
            Some(ns_string!("Record")),
        )?;
        idle.setTemplate(true);
        return Some(idle);
    }
    let filled = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        ns_string!("record.circle.fill"),
        Some(ns_string!("Recording")),
    )?;
    let red = NSImageSymbolConfiguration::configurationWithPaletteColors(
        &NSArray::from_retained_slice(&[NSColor::systemRedColor()]),
    );
    let Some(tinted) = filled.imageWithSymbolConfiguration(&red) else {
        return Some(filled);
    };
    // A template would be drawn in the menu bar's own colour.
    tinted.setTemplate(false);
    Some(tinted)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A display named `name`.
    fn display(id: u32, name: &str, main: bool) -> Display {
        Display {
            id,
            name: name.to_owned(),
            main,
        }
    }

    #[test]
    fn elapsed_time_reads_as_minutes_and_seconds() {
        assert_eq!(elapsed(Duration::ZERO), "0:00");
        assert_eq!(elapsed(Duration::from_secs(754)), "12:34");
        assert_eq!(elapsed(Duration::from_secs(3723)), "1:02:03");
        assert_eq!(elapsed(Duration::from_millis(59_999)), "0:59");
        assert_eq!(elapsed(Duration::from_secs(3600)), "1:00:00");
    }

    #[test]
    fn the_menu_lists_what_applies() {
        let start = Entry::Toggle {
            title: "Start Recording",
            enabled: true,
        };
        let built_in = display(1, "Built-in Retina Display", true);
        let external = display(7, "LG UltraFine", false);

        // Idle, with one display.
        let idle = Shown {
            displays: vec![built_in.clone()],
            ..Shown::default()
        };
        assert_eq!(
            entries(&idle),
            [start.clone(), Entry::Separator, Entry::Finder]
        );

        // Recording, linked to a meeting.
        let linked = Shown {
            recording: Some(Duration::from_secs(754)),
            event: Some("Eng\nReview".to_owned()),
            ..idle.clone()
        };
        assert_eq!(
            entries(&linked),
            [
                Entry::Toggle {
                    title: "Stop Recording",
                    enabled: true,
                },
                Entry::Note("Recording: Eng Review".to_owned()),
                Entry::Separator,
                Entry::Finder,
            ]
        );
        // The meeting is named only once it's being recorded, and a recording that's starting
        // can't be started again.
        let starting = Shown {
            recording: None,
            starting: true,
            ..linked
        };
        assert_eq!(
            entries(&starting),
            [
                Entry::Toggle {
                    title: "Start Recording",
                    enabled: false,
                },
                Entry::Separator,
                Entry::Finder,
            ]
        );

        // A refused microphone, and a refused screen.
        let refused = Shown {
            problem: Some(Problem::Microphone),
            ..idle.clone()
        };
        assert_eq!(
            entries(&refused),
            [
                start.clone(),
                Entry::Settings {
                    message: "Exo isn't allowed to use the microphone".to_owned(),
                    problem: Problem::Microphone,
                },
                Entry::Separator,
                Entry::Finder,
            ]
        );
        let refused = Shown {
            problem: Some(Problem::Screen),
            ..idle.clone()
        };
        assert_eq!(
            entries(&refused)[1],
            Entry::Settings {
                message: "Exo isn't allowed to record the screen".to_owned(),
                problem: Problem::Screen,
            }
        );
        // Any other problem is only said.
        let failed = Shown {
            problem: Some(Problem::Other("no sound from the microphone".to_owned())),
            ..idle
        };
        assert_eq!(
            entries(&failed)[1],
            Entry::Note("no sound from the microphone".to_owned())
        );

        // Two displays: the main one is checked until another is chosen.
        let two = Shown {
            displays: vec![built_in, external],
            ..Shown::default()
        };
        let displays = |built_in: bool, external: bool| {
            Entry::Displays(vec![
                ("Built-in Retina Display".to_owned(), Some(1), built_in),
                ("LG UltraFine".to_owned(), Some(7), external),
            ])
        };
        assert_eq!(
            entries(&two),
            [
                start,
                Entry::Separator,
                displays(true, false),
                Entry::Finder
            ]
        );
        let chosen = Shown {
            display: Some(7),
            ..two.clone()
        };
        assert_eq!(entries(&chosen)[2], displays(false, true));
        // A chosen display that's unplugged checks nothing, since it's still the one asked for.
        let unplugged = Shown {
            display: Some(9),
            ..two
        };
        assert_eq!(entries(&unplugged)[2], displays(false, false));
    }

    #[test]
    fn a_long_title_is_cut_to_one_short_line() {
        let long = "é".repeat(300);
        let line = one_line(&long);
        assert_eq!(line.chars().count(), TITLE_LIMIT);
        assert!(line.ends_with('…'));
        assert_eq!(one_line("  Weekly\r\n sync\t"), "Weekly sync");
    }
}
