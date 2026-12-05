//! A film played in a native player laid over the window.
//!
//! The app has one player: an `AVPlayerView` with its inline controls, inside a plain container
//! view that sits on the view egui draws in. The container covers the part of the film's box that
//! is in sight and cuts off the rest, so the player scrolls under the edges of whatever holds it.
//! egui asks for it every frame ([`show`], or [`cover`] while something is drawn over it), and
//! [`end`] takes away a player no frame asked for. A window that's closed or in the Dock draws no
//! frames, so [`window_away`] takes the player away then.
//!
//! A click on the player gives it the keyboard. Whenever it hides or goes, the keyboard goes back
//! to the view egui draws in, or the app's keys would reach nothing.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained, runtime::AnyClass};
use objc2_app_kit::{NSApplication, NSResponder, NSView};
use objc2_av_foundation::{AVMediaTypeVideo, AVPlayer, AVPlayerItem, AVURLAsset};
use objc2_av_kit::{AVPlayerView, AVPlayerViewControlsStyle};
use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSSize, NSURL};

/// The class of the view that egui draws in (winit's view). The same name as
/// `desktop::macos::WINIT_VIEW`, which only `desktop` can see.
const WINIT_VIEW: &std::ffi::CStr = c"WinitView";

/// A film's width over its height until its file says otherwise.
const UNKNOWN_ASPECT: f32 = 16.0 / 9.0;

/// A file that had no video track to measure is read again after this long (it may still be
/// being written).
const MEASURE_AGAIN: Duration = Duration::from_secs(2);

/// The container's frame: the part of the film's box that is in sight, in the points of the view
/// egui draws in.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Container {
    /// The left edge.
    x: f64,
    /// The edge nearest the view's origin: the top in a flipped view, the bottom otherwise.
    y: f64,
    /// How wide the part in sight is.
    width: f64,
    /// How tall the part in sight is.
    height: f64,
}

/// The player view's frame inside the container, in the container's points. The container isn't
/// flipped, so `y` runs up from its bottom edge. The frame is the whole film, wherever the
/// container was cut, so `x` and `y` are zero or less.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Inner {
    /// The film's left edge from the container's left edge.
    x: f64,
    /// The film's bottom edge from the container's bottom edge.
    y: f64,
    /// How wide the whole film is.
    width: f64,
    /// How tall the whole film is.
    height: f64,
}

/// Where the container and the player go for a film in `rect`, cut off outside `clip` (both in
/// egui's points, each `zoom` of the view's). The view is `view_height` points tall and counts y
/// from its top when `flipped`, from its bottom otherwise. `None` when none of the film is in
/// sight.
fn frames(
    rect: egui::Rect,
    clip: egui::Rect,
    zoom: f32,
    view_height: f64,
    flipped: bool,
) -> Option<(Container, Inner)> {
    let seen = rect.intersect(clip);
    if !(seen.width() > 0.0 && seen.height() > 0.0) {
        return None;
    }
    let zoom = f64::from(zoom);
    let scaled = |value: f32| f64::from(value) * zoom;
    let y = if flipped {
        scaled(seen.min.y)
    } else {
        view_height - scaled(seen.max.y)
    };
    let container = Container {
        x: scaled(seen.min.x),
        y,
        width: scaled(seen.width()),
        height: scaled(seen.height()),
    };
    let inner = Inner {
        x: scaled(rect.min.x) - scaled(seen.min.x),
        y: scaled(seen.max.y) - scaled(rect.max.y),
        width: scaled(rect.width()),
        height: scaled(rect.height()),
    };
    Some((container, inner))
}

/// The player on the window.
struct Player {
    /// The view egui draws in, which the container is on.
    parent: Retained<NSView>,
    /// The view that cuts the player off outside the part in sight.
    container: Retained<NSView>,
    /// The player's view, inside the container.
    view: Retained<AVPlayerView>,
    /// What plays the film.
    player: Retained<AVPlayer>,
    /// The film it has.
    file: PathBuf,
    /// Where the container and the player's view were last put.
    placed: Option<(Container, Inner)>,
    /// Whether this frame asked for the player ([`show`] or [`cover`]).
    shown: bool,
}

impl Player {
    /// A paused player for `file` on `parent`, not yet placed. `None` when the file's path can't
    /// be a URL.
    fn new(mtm: MainThreadMarker, parent: &Retained<NSView>, file: &Path) -> Option<Self> {
        let url = NSURL::from_file_path(file)?;
        let nowhere = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
        let container = NSView::initWithFrame(NSView::alloc(mtm), nowhere);
        container.setClipsToBounds(true);
        // SAFETY: `initWithFrame:` is the view's designated initializer, the player is made on
        // the main thread (`mtm`), and the view keeps the player it is given.
        let (view, player) = unsafe {
            let view = AVPlayerView::initWithFrame(AVPlayerView::alloc(mtm), nowhere);
            view.setControlsStyle(AVPlayerViewControlsStyle::Inline);
            let player = AVPlayer::playerWithURL(&url, mtm);
            view.setPlayer(Some(&player));
            (view, player)
        };
        container.addSubview(&view);
        parent.addSubview(&container);
        Some(Self {
            parent: parent.clone(),
            container,
            view,
            player,
            file: file.to_path_buf(),
            placed: None,
            shown: false,
        })
    }

    /// Changes the film to `file`, paused at its start. `false` when the file's path can't be a
    /// URL, which leaves the old film.
    fn change(&mut self, mtm: MainThreadMarker, file: &Path) -> bool {
        let Some(url) = NSURL::from_file_path(file) else {
            return false;
        };
        // SAFETY: on the main thread (`mtm`); the item is new, so it is in no other player.
        unsafe {
            self.player.pause();
            let item = AVPlayerItem::playerItemWithURL(&url, mtm);
            self.player.replaceCurrentItemWithPlayerItem(Some(&item));
        }
        self.file = file.to_path_buf();
        true
    }

    /// Puts the container and the player's view at `frames`, if they aren't there already.
    fn place(&mut self, frames: (Container, Inner)) {
        if self.placed == Some(frames) {
            return;
        }
        let (container, inner) = frames;
        self.container.setFrame(NSRect::new(
            NSPoint::new(container.x, container.y),
            NSSize::new(container.width, container.height),
        ));
        self.view.setFrame(NSRect::new(
            NSPoint::new(inner.x, inner.y),
            NSSize::new(inner.width, inner.height),
        ));
        self.placed = Some(frames);
    }

    /// Gives the keyboard back to the view egui draws in, when the player's view or one inside it
    /// has it (a click on the player takes it). Call before the player hides or goes: AppKit
    /// hands the keyboard of a view that left to the window itself, where the app's keys are
    /// lost.
    fn yield_keyboard(&self) {
        let Some(window) = self.container.window() else {
            return;
        };
        let Some(responder) = window.firstResponder() else {
            return;
        };
        let Some(holder) = responder.downcast_ref::<NSView>() else {
            return;
        };
        if holder.isDescendantOf(&self.container) {
            let parent: &NSResponder = &self.parent;
            if !window.makeFirstResponder(Some(parent)) {
                log::warn!("the film's player kept the keyboard");
            }
        }
    }

    /// Hides the player where it is, its film kept at its place.
    fn hide(&self) {
        self.yield_keyboard();
        self.container.setHidden(true);
    }

    /// Stops the film and takes the player off the window.
    fn remove(self) {
        // SAFETY: the player was made on the main thread, where its only owner (`PLAYER`) is.
        unsafe { self.player.pause() };
        self.yield_keyboard();
        self.container.removeFromSuperview();
    }
}

/// What [`aspect`] found in a file.
#[derive(Clone, Copy)]
struct Measured {
    /// The film's width over its height, or `None` when the file had no video track to measure.
    ratio: Option<f32>,
    /// When the file was read.
    read: Instant,
}

thread_local! {
    /// The one player, while a frame has asked for it.
    static PLAYER: RefCell<Option<Player>> = const { RefCell::new(None) };
    /// The shapes of the films [`aspect`] has read.
    static ASPECTS: RefCell<HashMap<PathBuf, Measured>> = RefCell::default();
    /// Whether the window is out of sight, as [`window_away`] was last told.
    static AWAY: Cell<bool> = const { Cell::new(false) };
}

/// The view egui draws in, whichever window is key (a Quick Look panel, say).
fn content_view(mtm: MainThreadMarker) -> Option<Retained<NSView>> {
    let class = AnyClass::get(WINIT_VIEW)?;
    NSApplication::sharedApplication(mtm)
        .windows()
        .iter()
        .filter_map(|window| window.contentView())
        .find(|view| view.isKindOfClass(class))
}

/// Shows `file` in a native player over `rect` (egui points), cut off outside `clip`, for this
/// frame. Call every frame it should show.
pub(crate) fn show(ctx: &egui::Context, file: &Path, rect: egui::Rect, clip: egui::Rect) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // The frame in which the window goes still draws: it gets no player back.
    if AWAY.get() {
        return;
    }
    let Some(parent) = content_view(mtm) else {
        return;
    };
    let place = frames(
        rect,
        clip,
        ctx.zoom_factor(),
        parent.frame().size.height,
        parent.isFlipped(),
    );
    PLAYER.with_borrow_mut(|slot| {
        let Some(place) = place else {
            // Scrolled out of sight: hidden, and kept so the film goes on from where it was.
            if let Some(player) = slot {
                player.hide();
                player.shown = true;
            }
            return;
        };
        if slot.as_ref().is_some_and(|old| old.parent != parent)
            && let Some(old) = slot.take()
        {
            old.remove();
        }
        if slot.is_none() {
            *slot = Player::new(mtm, &parent, file);
        }
        let Some(player) = slot else {
            return;
        };
        if player.file != file && !player.change(mtm, file) {
            return;
        }
        player.place(place);
        player.container.setHidden(false);
        player.shown = true;
    });
}

/// Hides the player for this frame without losing its place in the film (a menu or alert is over
/// the popup).
pub(crate) fn cover(_ctx: &egui::Context) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    PLAYER.with_borrow_mut(|slot| {
        if let Some(player) = slot {
            player.hide();
            player.shown = true;
        }
    });
}

/// Says whether the window is out of sight: closed, or in the Dock. No frame is drawn then, so
/// [`end`] wouldn't run and a film would play on unseen. While it's away the film stops, its
/// player goes, and [`show`] makes none. Back in sight, the next frame's [`show`] makes a new
/// player, paused at the film's start.
pub(crate) fn window_away(away: bool) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    AWAY.set(away);
    if away {
        PLAYER.with_borrow_mut(|slot| {
            if let Some(player) = slot.take() {
                player.remove();
            }
        });
    }
}

/// Call at the end of every frame: removes a player nothing showed this frame.
pub(crate) fn end(_ctx: &egui::Context) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    PLAYER.with_borrow_mut(|slot| {
        let shown = slot
            .as_mut()
            .is_some_and(|player| std::mem::take(&mut player.shown));
        if !shown && let Some(player) = slot.take() {
            player.remove();
        }
    });
}

/// The film's width over its height, once known (16:9 until then). Reads the file's first video
/// track.
pub(crate) fn aspect(file: &Path) -> f32 {
    if MainThreadMarker::new().is_none() {
        return UNKNOWN_ASPECT;
    }
    ASPECTS.with_borrow_mut(|aspects| {
        let known = aspects
            .get(file)
            .copied()
            .filter(|known| known.ratio.is_some() || known.read.elapsed() < MEASURE_AGAIN);
        let measured = known.unwrap_or_else(|| {
            let measured = Measured {
                ratio: measure(file),
                read: Instant::now(),
            };
            aspects.insert(file.to_path_buf(), measured);
            measured
        });
        measured.ratio.unwrap_or(UNKNOWN_ASPECT)
    })
}

/// The width over the height of `file`'s first video track, read from the file now. `None` when
/// it has none, or its size is no size.
fn measure(file: &Path) -> Option<f32> {
    let url = NSURL::from_file_path(file)?;
    // SAFETY: `AVMediaTypeVideo` is a constant of AVFoundation's, set before any code of ours
    // runs, and no options are passed. The asset is used on this thread only.
    let size = unsafe {
        let video = AVMediaTypeVideo?;
        let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
        #[expect(
            deprecated,
            reason = "the replacement answers later, and a local file is quick"
        )]
        let tracks = asset.tracksWithMediaType(video);
        let track = tracks.firstObject()?;
        track.naturalSize()
    };
    let ratio = (size.width / size.height) as f32;
    (ratio.is_finite() && ratio > 0.0).then_some(ratio)
}

#[cfg(test)]
mod tests {
    use egui::{Rect, pos2};

    use super::{Container, Inner, frames};

    /// A 320 by 180 film, 100 points in and 200 down.
    fn film() -> Rect {
        Rect::from_min_max(pos2(100.0, 200.0), pos2(420.0, 380.0))
    }

    /// A popup body from `top` to `bottom`, as wide as an 800 point window.
    fn body(top: f32, bottom: f32) -> Rect {
        Rect::from_min_max(pos2(0.0, top), pos2(800.0, bottom))
    }

    #[test]
    fn the_player_is_cut_to_the_popups_body() {
        let whole = Inner {
            x: 0.0,
            y: 0.0,
            width: 320.0,
            height: 180.0,
        };

        // Fully visible: the container is the film's box, and the player fills it.
        let flipped = Container {
            x: 100.0,
            y: 200.0,
            width: 320.0,
            height: 180.0,
        };
        assert_eq!(
            frames(film(), body(0.0, 600.0), 1.0, 600.0, true),
            Some((flipped, whole))
        );
        // A view that counts from its bottom: 600 - 380.
        assert_eq!(
            frames(film(), body(0.0, 600.0), 1.0, 600.0, false),
            Some((
                Container {
                    y: 220.0,
                    ..flipped
                },
                whole
            ))
        );

        // Half scrolled off the top: the bottom half is in sight, and the player still sits on
        // the container's bottom edge, its top half above the container.
        let lower = Container {
            x: 100.0,
            y: 290.0,
            width: 320.0,
            height: 90.0,
        };
        assert_eq!(
            frames(film(), body(290.0, 600.0), 1.0, 600.0, true),
            Some((lower, whole))
        );
        assert_eq!(
            frames(film(), body(290.0, 600.0), 1.0, 600.0, false),
            Some((Container { y: 220.0, ..lower }, whole))
        );

        // Half scrolled off the bottom: the player hangs 90 points below the container.
        let upper = Container {
            x: 100.0,
            y: 200.0,
            width: 320.0,
            height: 90.0,
        };
        let hanging = Inner { y: -90.0, ..whole };
        assert_eq!(
            frames(film(), body(0.0, 290.0), 1.0, 600.0, true),
            Some((upper, hanging))
        );
        assert_eq!(
            frames(film(), body(0.0, 290.0), 1.0, 600.0, false),
            Some((Container { y: 310.0, ..upper }, hanging))
        );

        // Cut on the left: the player starts 80 points left of the container.
        let right = Rect::from_min_max(pos2(180.0, 0.0), pos2(800.0, 600.0));
        assert_eq!(
            frames(film(), right, 1.0, 600.0, true),
            Some((
                Container {
                    x: 180.0,
                    y: 200.0,
                    width: 240.0,
                    height: 180.0,
                },
                Inner { x: -80.0, ..whole }
            ))
        );

        // Entirely outside, or only touching the body's edge: no player.
        assert_eq!(frames(film(), body(400.0, 600.0), 1.0, 600.0, true), None);
        assert_eq!(frames(film(), body(380.0, 600.0), 1.0, 600.0, true), None);
        assert_eq!(frames(film(), body(0.0, 200.0), 1.0, 600.0, false), None);

        // Zoom 1.25: every egui point is 1.25 of the view's, whose height is 750.
        let zoomed = Container {
            x: 125.0,
            y: 250.0,
            width: 400.0,
            height: 225.0,
        };
        let zoomed_whole = Inner {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 225.0,
        };
        assert_eq!(
            frames(film(), body(0.0, 600.0), 1.25, 750.0, true),
            Some((zoomed, zoomed_whole))
        );
        assert_eq!(
            frames(film(), body(0.0, 600.0), 1.25, 750.0, false),
            Some((Container { y: 275.0, ..zoomed }, zoomed_whole))
        );
        // Half off the top at that zoom: 290 * 1.25 = 362.5, and 112.5 points are in sight.
        assert_eq!(
            frames(film(), body(290.0, 600.0), 1.25, 750.0, true),
            Some((
                Container {
                    x: 125.0,
                    y: 362.5,
                    width: 400.0,
                    height: 112.5,
                },
                zoomed_whole
            ))
        );
    }
}
