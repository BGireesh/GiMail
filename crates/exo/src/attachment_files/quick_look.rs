//! The Quick Look panel, which is the shared `QLPreviewPanel` showing one item (the file) under the
//! title it was given. The app has one panel, so it has one [`QuickLook`], which every account's
//! page previews through: [`preview`] and [`poll`].

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained, runtime::ProtocolObject,
};
use objc2_app_kit::{NSApplication, NSResponder};
use objc2_foundation::{NSInteger, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_quick_look_ui::{QLPreviewItem, QLPreviewPanel, QLPreviewPanelDataSource};

/// Showing a different file waits this long after closing the panel.
const REOPEN_DELAY: Duration = Duration::from_millis(200);

/// What the panel shows.
struct Item {
    url: Retained<NSURL>,
    title: Retained<NSString>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and `PreviewItem` doesn't implement
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "ExoPreviewItem"]
    #[ivars = Item]
    pub(super) struct PreviewItem;

    unsafe impl NSObjectProtocol for PreviewItem {}

    unsafe impl QLPreviewItem for PreviewItem {
        #[unsafe(method_id(previewItemURL))]
        fn preview_item_url(&self) -> Option<Retained<NSURL>> {
            Some(self.ivars().url.clone())
        }

        #[unsafe(method_id(previewItemTitle))]
        fn preview_item_title(&self) -> Option<Retained<NSString>> {
            Some(self.ivars().title.clone())
        }
    }
);

impl PreviewItem {
    fn new(item: Item) -> Retained<Self> {
        let this = Self::alloc().set_ivars(item);
        // SAFETY: `NSObject`'s designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

define_class!(
    // SAFETY: `NSResponder` has no subclassing requirements, and `Controller` doesn't implement
    // `Drop`.
    #[unsafe(super(NSResponder))]
    #[thread_kind = MainThreadOnly]
    #[name = "ExoQuickLookController"]
    #[ivars = RefCell<Option<Retained<PreviewItem>>>]
    pub(super) struct Controller;

    // The `QLPreviewPanelController` methods. The panel picks the first object in the responder
    // chain that accepts control of it, and hands itself over while it's open.
    impl Controller {
        #[unsafe(method(acceptsPreviewPanelControl:))]
        fn accepts_preview_panel_control(&self, _panel: Option<&QLPreviewPanel>) -> bool {
            true
        }

        #[unsafe(method(beginPreviewPanelControl:))]
        fn begin_preview_panel_control(&self, panel: Option<&QLPreviewPanel>) {
            if let Some(panel) = panel {
                // SAFETY: the panel doesn't retain its data source, and the controller is never
                // freed (see `AppKit::install`).
                unsafe { panel.setDataSource(Some(ProtocolObject::from_ref(self))) };
            }
        }

        #[unsafe(method(endPreviewPanelControl:))]
        fn end_preview_panel_control(&self, panel: Option<&QLPreviewPanel>) {
            if let Some(panel) = panel {
                // SAFETY: a panel without a data source shows nothing.
                unsafe { panel.setDataSource(None) };
            }
        }
    }

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl QLPreviewPanelDataSource for Controller {
        #[unsafe(method(numberOfPreviewItemsInPreviewPanel:))]
        fn number_of_preview_items(&self, _panel: Option<&QLPreviewPanel>) -> NSInteger {
            NSInteger::from(self.ivars().borrow().is_some())
        }

        #[unsafe(method_id(previewPanel:previewItemAtIndex:))]
        fn preview_item(&self, _panel: Option<&QLPreviewPanel>, _index: NSInteger) -> Option<Retained<ProtocolObject<dyn QLPreviewItem>>> {
            self.ivars().borrow().clone().map(ProtocolObject::from_retained)
        }
    }
);

impl Controller {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::new(None));
        // SAFETY: `NSResponder`'s designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// What Quick Look needs of the app's window and the panel, which tests stand in for.
pub(super) trait Window {
    /// A controller of the panel that this window holds.
    type Controller: Copy;

    /// Puts a new controller in the window's responder chain, right after the window. There's
    /// none to give while the app has no window.
    fn install(&mut self) -> Option<Self::Controller>;

    /// Has `controller` supply the file at `path` under `title`, or nothing. Returns whether it
    /// has a file to supply.
    fn set_item(&mut self, controller: Self::Controller, item: Option<(&Path, &str)>) -> bool;

    /// Opens the panel, which asks the first controller in the responder chain for its file.
    fn open(&mut self);

    /// Closes the panel, if there is one.
    fn close(&mut self);
}

/// The app's window and the shared `QLPreviewPanel`.
pub(super) struct AppKit(MainThreadMarker);

impl Window for AppKit {
    type Controller = &'static Controller;

    /// winit owns the window and its delegate, so the controller goes in the app window's
    /// responder chain right after the window, where AppKit puts an `NSWindowController`. While
    /// Exo isn't active there's no main window, so the controller goes after Exo's only window,
    /// and the panel opens once Exo is back in front.
    fn install(&mut self) -> Option<Self::Controller> {
        let app = NSApplication::sharedApplication(self.0);
        let Some(window) = app.mainWindow().or_else(|| app.windows().firstObject()) else {
            log::warn!("no window to preview attachments from");
            return None;
        };
        // Leaked, because the responder chain doesn't retain the controller and the controller
        // must outlive the window.
        let controller: &'static Controller = Box::leak(Box::new(Controller::new(self.0)));
        // SAFETY: neither side retains its next responder. The controller is never freed, and
        // whatever followed the window is kept alive by its owner, as it was before.
        unsafe {
            controller.setNextResponder(window.nextResponder().as_deref());
            window.setNextResponder(Some(controller));
        }
        Some(controller)
    }

    fn set_item(&mut self, controller: Self::Controller, item: Option<(&Path, &str)>) -> bool {
        let item = item.and_then(|(path, title)| {
            Some(PreviewItem::new(Item {
                url: NSURL::from_file_path(path)?,
                title: NSString::from_str(title),
            }))
        });
        let supplied = item.is_some();
        controller.ivars().replace(item);
        supplied
    }

    fn open(&mut self) {
        // SAFETY: on the main thread, as the marker proves.
        if let Some(panel) = unsafe { QLPreviewPanel::sharedPreviewPanel(self.0) } {
            panel.makeKeyAndOrderFront(None);
        }
    }

    fn close(&mut self) {
        // Asking for the shared panel when there's none would make one.
        // SAFETY: on the main thread, as the marker proves.
        let panel = unsafe {
            QLPreviewPanel::sharedPreviewPanelExists(self.0)
                .then(|| QLPreviewPanel::sharedPreviewPanel(self.0))
        };
        if let Some(panel) = panel.flatten() {
            panel.close();
        }
    }
}

thread_local! {
    /// The app's Quick Look, on the main thread. Pages don't keep their own: the panel asks only
    /// the first controller after the window for its file, so a second page's controller would
    /// hide the first's, and each page would go by a different idea of what the panel shows.
    static QUICK_LOOK: RefCell<QuickLook> = RefCell::default();
}

/// Previews `path` under `title` in the app's Quick Look. Returns how soon to call [`poll`].
pub(super) fn preview(mtm: MainThreadMarker, path: PathBuf, title: String) -> Option<Duration> {
    QUICK_LOOK.with_borrow_mut(|quick_look| {
        quick_look.preview(&mut AppKit(mtm), path, title, Instant::now())
    })
}

/// Shows the file the app's Quick Look is waiting to, once its pause is over. Returns how long is
/// left of the pause.
pub(super) fn poll(mtm: MainThreadMarker) -> Option<Duration> {
    QUICK_LOOK.with_borrow_mut(|quick_look| quick_look.poll(&mut AppKit(mtm), Instant::now()))
}

/// Quick Look for the app's window, whichever page asks.
struct QuickLook<W: Window = AppKit> {
    /// The panel's controller, in the window's responder chain since the first preview.
    controller: Option<W::Controller>,
    /// The file asked for last, by any page.
    last: Option<PathBuf>,
    /// A different file and its title, shown once the closed panel has had its pause.
    pending: Option<(PathBuf, String, Instant)>,
}

impl<W: Window> Default for QuickLook<W> {
    fn default() -> Self {
        Self {
            controller: None,
            last: None,
            pending: None,
        }
    }
}

impl<W: Window> QuickLook<W> {
    /// Previews `path` under `title`, at once when it's the file asked for last, and otherwise once
    /// the panel has been closed for [`REOPEN_DELAY`]. Returns how soon to call
    /// [`QuickLook::poll`].
    fn preview(
        &mut self,
        window: &mut W,
        path: PathBuf,
        title: String,
        now: Instant,
    ) -> Option<Duration> {
        if self.last.as_ref() == Some(&path) {
            self.pending = None;
            self.show(window, &path, &title);
        } else {
            if let Some(controller) = self.controller {
                window.close();
                window.set_item(controller, None);
            }
            self.pending = Some((path.clone(), title, now + REOPEN_DELAY));
        }
        self.last = Some(path);
        self.poll(window, now)
    }

    /// Shows the pending file once its pause is over. Returns how long is left of the pause.
    fn poll(&mut self, window: &mut W, now: Instant) -> Option<Duration> {
        if let Some((path, title, _)) = self.pending.take_if(|(_, _, due)| *due <= now) {
            self.show(window, &path, &title);
        }
        self.pending.as_ref().map(|(_, _, due)| *due - now)
    }

    /// Opens the panel on `path` under `title`.
    fn show(&mut self, window: &mut W, path: &Path, title: &str) {
        if self.controller.is_none() {
            self.controller = window.install();
        }
        let Some(controller) = self.controller else {
            return;
        };
        if window.set_item(controller, Some((path, title))) {
            window.open();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window and panel that behave as AppKit's do: the panel takes its file from the
    /// controller nearest the window when it opens, and keeps showing that file until it closes.
    #[derive(Default)]
    struct Fake {
        /// Each controller's file, by the order the controllers were installed in.
        items: Vec<Option<PathBuf>>,
        /// The file the open panel shows, when it's open.
        open: Option<Option<PathBuf>>,
    }

    impl Fake {
        /// The file on screen.
        fn shown(&self) -> Option<&Path> {
            self.open.as_ref()?.as_deref()
        }
    }

    impl Window for Fake {
        type Controller = usize;

        fn install(&mut self) -> Option<usize> {
            self.items.push(None);
            Some(self.items.len() - 1)
        }

        fn set_item(&mut self, controller: usize, item: Option<(&Path, &str)>) -> bool {
            self.items[controller] = item.map(|(path, _)| path.to_owned());
            self.items[controller].is_some()
        }

        fn open(&mut self) {
            if self.open.is_none() {
                // The controller installed last is the first after the window.
                self.open = Some(self.items.last().cloned().flatten());
            }
        }

        fn close(&mut self) {
            self.open = None;
        }
    }

    /// Asks for `file`, as any page does, and waits out the pause.
    fn preview(app: &mut QuickLook<Fake>, window: &mut Fake, file: &str, now: &mut Instant) {
        app.preview(window, PathBuf::from(file), file.to_owned(), *now);
        *now += REOPEN_DELAY;
        app.poll(window, *now);
    }

    #[test]
    fn a_file_clicked_on_one_page_shows_after_another_page_previewed_its_own() {
        let mut window = Fake::default();
        // Both pages preview through the app's one Quick Look.
        let mut app = QuickLook::default();
        let mut now = Instant::now();

        preview(&mut app, &mut window, "work/report.pdf", &mut now);
        assert_eq!(window.shown(), Some(Path::new("work/report.pdf")));

        preview(&mut app, &mut window, "personal/statement.pdf", &mut now);
        assert_eq!(window.shown(), Some(Path::new("personal/statement.pdf")));

        preview(&mut app, &mut window, "work/invoice.pdf", &mut now);
        assert_eq!(window.shown(), Some(Path::new("work/invoice.pdf")));

        preview(&mut app, &mut window, "work/report.pdf", &mut now);
        assert_eq!(window.shown(), Some(Path::new("work/report.pdf")));
        assert_eq!(
            window.items.len(),
            1,
            "one controller, however many previews"
        );
    }

    #[test]
    fn a_file_asked_for_during_the_pause_replaces_the_one_waiting() {
        let mut window = Fake::default();
        let mut app = QuickLook::default();
        let mut now = Instant::now();
        preview(&mut app, &mut window, "work/report.pdf", &mut now);

        // One page asks, and another does before the first's file has opened.
        let work = PathBuf::from("work/invoice.pdf");
        let wait = app.preview(&mut window, work, "invoice".to_owned(), now);
        assert_eq!(wait, Some(REOPEN_DELAY));
        assert_eq!(window.shown(), None, "the panel closes for the pause");
        now += REOPEN_DELAY / 2;
        let personal = PathBuf::from("personal/statement.pdf");
        app.preview(&mut window, personal, "statement".to_owned(), now);
        now += REOPEN_DELAY / 2;
        assert!(
            app.poll(&mut window, now).is_some(),
            "the later file has its own pause"
        );
        assert_eq!(window.shown(), None);
        now += REOPEN_DELAY / 2;
        assert_eq!(app.poll(&mut window, now), None);
        assert_eq!(window.shown(), Some(Path::new("personal/statement.pdf")));
    }

    #[test]
    fn the_file_shown_last_reopens_at_once_after_the_panel_was_closed_by_hand() {
        let mut window = Fake::default();
        let mut app = QuickLook::default();
        let mut now = Instant::now();
        preview(&mut app, &mut window, "work/report.pdf", &mut now);

        window.close();
        let again = PathBuf::from("work/report.pdf");
        assert_eq!(
            app.preview(&mut window, again, "report".to_owned(), now),
            None
        );
        assert_eq!(window.shown(), Some(Path::new("work/report.pdf")));
    }
}
