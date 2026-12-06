//! The chats list: the account's chats down the view's left, newest first.
//!
//! A click on a row shows its chat. The row under the pointer, and the row of the chat that
//! shows, has a `…` whose menu is `Rename` and `Delete`. The menu opens under the `…`, or over
//! it where it would pass the list's foot ([`menu_top`]). `Rename` edits the title in the row:
//! Enter keeps it, and Escape leaves it as it was. Only the rows in view are drawn, however
//! many chats there are.

use egui::{CursorIcon, Key, Rect, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};
use exo_store::{Chat, ChatId};
use exo_ui::{Family, Font, TextStyle};

/// The list's width.
pub(super) const WIDTH: f32 = 220.0;
/// The list's header: 12px/16px semibold, as the week view's sidebar headers are.
const HEADER: TextStyle = TextStyle::new(Font::new(Family::Sans, 600), 12.0, 16.0);
/// A row's title: 12px/16px, as the week view's calendar rows are.
const ROW: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 12.0, 16.0);
/// From one row's top to the next's.
const PITCH: f32 = 28.0;
/// The header's height, with the room above it.
const HEAD: f32 = 44.0;
/// Between the list's edge and a row's box.
const INSET: f32 = 8.0;
/// Between a row's box and its title.
const PADDING: f32 = 8.0;
/// The `…`'s box.
const MORE: f32 = 16.0;
/// The menu's rows.
const MENU: [&str; 2] = ["Rename", "Delete"];
/// The names the menu's rows have among the view's buttons.
const MENU_NAMES: [&str; 2] = ["chat-rename", "chat-delete"];
/// The menu's width at least.
const MENU_WIDTH: f32 = 120.0;
/// A menu row's height, and the room above the first (`exo_ui::Menu`'s).
const MENU_ROW: f32 = 32.0;
const MENU_PADDING: f32 = 11.0;
/// Between the `…` and its menu.
const MENU_GAP: f32 = 4.0;
/// The most characters a title has.
const MAX_TITLE: usize = 80;
/// The list's header.
const TITLE: &str = "Chats";
/// What the list says when there are no chats.
const EMPTY: &str = "No chats yet";

/// A title being edited in its row.
pub(super) struct Renaming {
    /// The chat.
    pub(super) chat: ChatId,
    /// The title as it is typed.
    pub(super) title: String,
    /// Whether the field has yet to be given the keyboard.
    fresh: bool,
}

/// Shows which chat it is and how long the title is, and none of its words.
impl std::fmt::Debug for Renaming {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renaming")
            .field("title", &self.title.chars().count())
            .finish_non_exhaustive()
    }
}

/// What the list keeps between frames.
#[derive(Default)]
pub(super) struct State {
    /// How far the rows are scrolled.
    scroll: f32,
    /// The rows' scrollbar.
    scrollbar: exo_ui::Scrollbar,
    /// The chat whose menu is open, and the menu's highlighted row.
    menu: Option<(ChatId, usize)>,
    /// The title being edited, if one is.
    pub(super) renaming: Option<Renaming>,
}

impl State {
    /// Starts editing `chat`'s title, which is `title` now, in its row.
    pub(super) fn rename(&mut self, chat: ChatId, title: &str) {
        self.menu = None;
        self.renaming = Some(Renaming {
            chat,
            title: title.to_owned(),
            fresh: true,
        });
    }

    /// Whether a chat's menu is open: a press on it is a press in the list, wherever it is
    /// drawn.
    pub(super) fn menu_open(&self) -> bool {
        self.menu.is_some()
    }

    /// Takes in that the list isn't drawn: its menu closes, and a title being edited is left
    /// as it was, since a field that isn't drawn would keep the keyboard with nothing to show
    /// for it.
    pub(super) fn hidden(&mut self) {
        self.menu = None;
        self.renaming = None;
    }
}

/// What the user did in the list this frame.
pub(super) enum Did {
    /// Clicked a chat's row.
    Show(ChatId),
    /// Picked `Rename` for a chat.
    Rename(ChatId),
    /// Picked `Delete` for a chat.
    Delete(ChatId),
    /// Pressed Enter in a title being edited: the chat, and its new title.
    Renamed(ChatId, String),
}

/// What is kept of a title as it was typed: trimmed, on one line, and at most [`MAX_TITLE`]
/// characters. `None` when nothing is left.
pub(super) fn titled(typed: &str) -> Option<String> {
    let line: Vec<&str> = typed.split_whitespace().collect();
    let title: String = line.join(" ").chars().take(MAX_TITLE).collect();
    let title = title.trim_end();
    (!title.is_empty()).then(|| title.to_owned())
}

/// Where the top of a menu `height` tall goes for a `…` between `above` and `below`, in a list
/// that ends at `foot`: under the `…`, or over it when the menu would pass the foot there.
pub(super) fn menu_top(above: f32, below: f32, height: f32, foot: f32) -> f32 {
    if below + MENU_GAP + height > foot {
        above - MENU_GAP - height
    } else {
        below + MENU_GAP
    }
}

/// Draws the list over `rect`: `chats`, newest first, with the row of the chat that `shown`
/// names marked. Each thing that takes a click is added to `buttons` by its name: `chat-N`,
/// `chat-menu-N`, `chat-rename`, `chat-delete`.
pub(super) fn show(
    ui: &mut Ui,
    state: &mut State,
    rect: Rect,
    chats: &[Chat],
    shown: Option<&ChatId>,
    buttons: &mut Vec<(String, Rect)>,
) -> Vec<Did> {
    let ctx = ui.ctx().clone();
    let palette = exo_ui::palette(&ctx);
    let mut did = Vec::new();
    ui.painter()
        .rect_filled(rect, 0.0, palette.background_base_accent);
    ui.painter().vline(
        rect.right() - 0.5,
        rect.top()..=rect.bottom(),
        Stroke::new(1.0, palette.border_base_subdued),
    );
    HEADER.paint_line(
        ui.painter(),
        pos2(rect.left() + INSET + PADDING, rect.top() + 20.0),
        TITLE,
        palette.ink(0.8, 0.8),
        None,
    );
    let viewport = Rect::from_min_max(pos2(rect.left(), rect.top() + HEAD), rect.max);
    if chats.is_empty() {
        ROW.paint_line(
            ui.painter(),
            pos2(rect.left() + INSET + PADDING, viewport.top() + 6.0),
            EMPTY,
            palette.text_base_subdued,
            None,
        );
        state.scroll = 0.0;
        state.menu = None;
        return did;
    }

    let content = chats.len() as f32 * PITCH + INSET;
    let most = (content - viewport.height()).max(0.0);
    if ui.rect_contains_pointer(viewport) {
        state.scroll -= ui.input(|input| input.smooth_scroll_delta.y);
    }
    state.scroll = state.scroll.clamp(0.0, most);
    // A chat that was deleted takes its menu and its edit with it.
    let listed = |chat: &ChatId| chats.iter().any(|listed| &listed.id == chat);
    if state.menu.as_ref().is_some_and(|(chat, _)| !listed(chat)) {
        state.menu = None;
    }
    if state
        .renaming
        .as_ref()
        .is_some_and(|renaming| !listed(&renaming.chat))
    {
        state.renaming = None;
    }

    let mut rows = ui.new_child(UiBuilder::new().max_rect(viewport));
    rows.set_clip_rect(viewport.intersect(ui.clip_rect()));
    let ui = &mut rows;
    let first = (state.scroll / PITCH).floor().max(0.0) as usize;
    let last = (((state.scroll + viewport.height()) / PITCH).ceil() as usize).min(chats.len());
    let enter = ui.input(|input| input.key_pressed(Key::Enter));
    let escape = ui.input(|input| input.key_pressed(Key::Escape));
    // The open menu's row, and whether the pointer is on its `…`.
    let mut menu_at: Option<(Rect, bool)> = None;
    for (index, chat) in chats.iter().enumerate().take(last).skip(first) {
        let top = viewport.top() + index as f32 * PITCH - state.scroll;
        let row = Rect::from_min_size(
            pos2(rect.left() + INSET, top),
            vec2(rect.width() - 2.0 * INSET, PITCH),
        );
        let title_at = pos2(row.left() + PADDING, row.top() + 6.0);
        let is_shown = shown == Some(&chat.id);
        let menu_open = state
            .menu
            .as_ref()
            .is_some_and(|(open, _)| open == &chat.id);

        if state
            .renaming
            .as_ref()
            .is_some_and(|renaming| renaming.chat == chat.id)
        {
            ui.painter()
                .rect_filled(exo_ui::pixel_snap(row), 6.0, palette.fill_active_default);
            let line =
                Rect::from_min_size(title_at, vec2(row.width() - 2.0 * PADDING, ROW.line_height));
            let id = exo_ui::id(&ctx, "agent-chat-rename");
            let mut ended = None;
            if let Some(renaming) = state.renaming.as_mut() {
                if std::mem::take(&mut renaming.fresh) {
                    ctx.memory_mut(|memory| memory.request_focus(id));
                }
                let response = exo_ui::text_field(
                    ui,
                    id,
                    &mut renaming.title,
                    line,
                    &ROW,
                    palette.text_base_default,
                    palette.text_selection_default,
                );
                if renaming.title.chars().count() > MAX_TITLE {
                    renaming.title = renaming.title.chars().take(MAX_TITLE).collect();
                }
                if escape {
                    ended = Some(false);
                } else if enter || response.lost_focus() {
                    ended = Some(true);
                }
            }
            if let Some(kept) = ended
                && let Some(renaming) = state.renaming.take()
                && kept
                && let Some(title) = titled(&renaming.title)
                && title != chat.title
            {
                did.push(Did::Renamed(renaming.chat, title));
            }
            continue;
        }

        let hit = ui
            .interact(
                row,
                exo_ui::id(&ctx, ("agent-chat", chat.id.0.as_str())),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        let more = Rect::from_center_size(
            pos2(row.right() - PADDING - MORE / 2.0, row.center().y),
            Vec2::splat(MORE),
        );
        let has_more = is_shown || menu_open || ui.rect_contains_pointer(row);
        let fill = if is_shown {
            Some(palette.background_brand_subdued)
        } else if hit.hovered() || menu_open {
            Some(palette.fill_hover_default)
        } else {
            None
        };
        if let Some(fill) = fill {
            ui.painter().rect_filled(exo_ui::pixel_snap(row), 6.0, fill);
        }
        let room = row.width() - 2.0 * PADDING - if has_more { MORE + 4.0 } else { 0.0 };
        ROW.paint_line(
            ui.painter(),
            title_at,
            &chat.title,
            palette.text_base_default,
            Some(room.max(0.0)),
        );
        buttons.push((format!("chat-{index}"), row.intersect(viewport)));
        let mut on_more = false;
        if has_more {
            let reach = ui
                .interact(
                    more.expand(4.0),
                    exo_ui::id(&ctx, ("agent-chat-more", chat.id.0.as_str())),
                    Sense::click(),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            let ink = if reach.hovered() {
                palette.ink(0.5, 0.5)
            } else {
                palette.ink(0.3, 0.3)
            };
            let icon = "legacy/DEPRECATED_ellipses";
            exo_ui::paint_icon(ui, icon, exo_ui::icon_rect(&ctx, icon, more), ink);
            buttons.push((format!("chat-menu-{index}"), more));
            on_more = reach.hovered();
            if reach.clicked() {
                state.menu = if menu_open {
                    None
                } else {
                    Some((chat.id.clone(), 0))
                };
            } else if hit.clicked() {
                did.push(Did::Show(chat.id.clone()));
            }
        } else if hit.clicked() {
            did.push(Did::Show(chat.id.clone()));
        }
        if state
            .menu
            .as_ref()
            .is_some_and(|(open, _)| open == &chat.id)
        {
            menu_at = Some((more, on_more));
        }
    }
    state.scrollbar.show(
        ui,
        exo_ui::id(&ctx, "agent-chats-scroll"),
        viewport,
        state.scroll,
        content,
    );

    match (state.menu.clone(), menu_at) {
        (Some((chat, highlighted)), Some((more, on_more))) => {
            let list = exo_ui::Menu {
                items: &MENU,
                highlighted,
            };
            let size = list.size(&ctx);
            let width = size.x.max(MENU_WIDTH);
            let top = menu_top(more.top(), more.bottom(), size.y, rect.bottom());
            let menu = list.show_at_least(
                ui,
                exo_ui::id(&ctx, "agent-chat-menu"),
                pos2(more.right() - width, top),
                MENU_WIDTH,
            );
            for (index, name) in MENU_NAMES.into_iter().enumerate() {
                let row = Rect::from_min_size(
                    pos2(
                        menu.rect.left(),
                        menu.rect.top() + MENU_PADDING + index as f32 * MENU_ROW,
                    ),
                    vec2(menu.rect.width(), MENU_ROW),
                );
                buttons.push((name.to_owned(), row));
            }
            if let Some(picked) = menu.clicked {
                state.menu = None;
                did.push(if picked == 0 {
                    Did::Rename(chat)
                } else {
                    Did::Delete(chat)
                });
            } else if let Some(hovered) = menu.hovered {
                state.menu = Some((chat, hovered));
            } else if menu.outside_released(ui, on_more) {
                state.menu = None;
            }
        }
        // Its row has scrolled out of view.
        (Some(_), None) => state.menu = None,
        (None, _) => {}
    }
    did
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_kept_on_one_line_and_cut() {
        assert_eq!(
            titled("  Renewals \n and  leases "),
            Some("Renewals and leases".to_owned())
        );
        assert_eq!(titled(" \n\t "), None);
        assert_eq!(titled(""), None);
        let long = "Lena Ortiz's lease renewal for 14 Calloway Street ".repeat(4);
        let kept = titled(&long).expect("a title");
        assert_eq!(kept.chars().count(), 80);
        assert!(long.starts_with(&kept));
    }

    #[test]
    fn a_menu_goes_over_its_row_where_it_would_pass_the_foot() {
        // The menu's two rows and its padding.
        let height = 2.0 * MENU_ROW + 2.0 * MENU_PADDING;
        // Room under the `…`: the menu hangs from it.
        assert_eq!(menu_top(100.0, 116.0, height, 800.0), 120.0);
        assert_eq!(menu_top(100.0, 116.0, height, 120.0 + height), 120.0);
        // A pixel short, it stands on the `…` and ends above it.
        let top = menu_top(100.0, 116.0, height, 119.0 + height);
        assert_eq!(top, 96.0 - height);
        assert!(top + height <= 100.0);
        // The last row of a list that fills a short window.
        let top = menu_top(184.0, 200.0, height, 210.0);
        assert!(top + height <= 184.0, "{top}");
    }

    #[test]
    fn a_list_that_is_not_drawn_keeps_no_menu_and_no_edit() {
        let mut state = State::default();
        let chat = ChatId("4f8a1c2b9d3e7a60".to_owned());
        state.rename(chat.clone(), "Lena's lease renewal");
        state.menu = Some((chat, 1));
        state.hidden();
        assert!(state.menu.is_none() && state.renaming.is_none());
    }

    #[test]
    fn a_title_being_edited_is_not_shown_by_debug() {
        let mut state = State::default();
        state.rename(
            ChatId("4f8a1c2b9d3e7a60".to_owned()),
            "Lena's lease renewal",
        );
        let shown = format!("{:?}", state.renaming);
        assert!(
            !shown.contains("Lena") && !shown.contains("lease"),
            "{shown}"
        );
        assert!(shown.contains("20"), "{shown}");
    }
}
