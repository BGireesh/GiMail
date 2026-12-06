//! Focus-region priority resolution and per-frame command registration on [`Mail`].

use exo_commands::Region;
use exo_store::ListId;

use super::copy_print::copy_rows;
use crate::{
    Mail, accounts, achievements, actionable, agent, attachment_files, backdrop, bulk, calendar,
    commands::{self, Action},
    compose, filter, first_run, google_apps, links, notes, notice, open_links, out_of_office,
    raw_source, rsvp, search, settings, snippets, splits,
    thread::ThreadView,
};

impl Mail {
    /// Resolves which focus region currently owns keyboard input, in strict top-to-bottom overlay
    /// priority order.
    pub(super) fn resolve_region(&self) -> Region {
        if let Some(region) = self.region_over_agent() {
            region
        } else if let Some(region) = self.agent_region() {
            // The Agent view covers the page, so nothing under it has the keyboard.
            region
        } else if let Some(region) = self.calendar_region() {
            region
        } else if self.bulk_dialogs.is_open()
            || self.new_split_dialog_open()
            || self.achievements.dialog().is_some()
        {
            Region::Dialog
        } else if let Some(region) = self.compose.region() {
            region
        } else if let Some(region) = self.notes.region().filter(|_| self.thread.is_some()) {
            region
        } else if self.folders.is_open() {
            Region::LabelSwitcher
        } else if let Some(thread) = &self.thread {
            thread.region()
        } else if self.snippets.folder.viewing().is_some() && self.search.is_none() {
            Region::ReadOnlySnippet
        } else if self
            .search
            .as_ref()
            .is_some_and(search::Search::bar_focused)
        {
            Region::SearchBar
        } else if self.inbox.header_focused() {
            Region::ThreadListHeader
        } else {
            Region::ThreadList
        }
    }

    /// The region of whatever is drawn over the Agent view and has the keyboard, if anything
    /// is: the first run's setup, a picker, an attachment's preview, an alert, a dialog, a
    /// message's source, or the calendar's prompt or settings.
    fn region_over_agent(&self) -> Option<Region> {
        // The pickers' alert first, because signing another account out asks over the Accounts
        // dialog.
        if let Some(region) = self.first_run_region() {
            Some(region)
        } else if let Some(region) = self.pickers.region() {
            Some(region)
        } else if self.previewing() {
            Some(Region::AttachmentPreview)
        } else if self.touch_bar_tip.is_some() || self.notice().is_some() {
            Some(Region::Alert)
        } else if let Some(region) = self.out_of_office.region() {
            Some(region)
        } else if self.settings.dialog_open() {
            Some(self.settings.dialog_region())
        } else if self.raw_source_open_now() {
            Some(Region::ThreadSourceViewer)
        } else {
            // The calendar's prompt and its settings are drawn over the Agent view.
            self.calendar_region_over_agent()
        }
    }

    /// Whether something of the app's is drawn over an event's details and has the keyboard: the
    /// calendar's prompt, the palette, the shortcuts, a dialog, an alert or a dropdown, a
    /// calendar's colours, the first run's setup, an attachment's preview, a message's source or
    /// the folders' drawer. A film's native player would sit on top of it, so the player hides.
    pub(crate) fn calendar_details_covered(&self) -> bool {
        // The palette and the shortcuts as they are now, then whatever else takes the keyboard
        // this frame.
        self.calendar_prompt().is_some()
            || [self.commands.region(), self.resolve_region()]
                .into_iter()
                .any(|region| {
                    region.is_overlay()
                        || matches!(
                            region,
                            Region::AccountSetup
                                | Region::AttachmentPreview
                                | Region::ThreadSourceViewer
                                | Region::CalendarColorPicker
                                | Region::LabelSwitcher
                        )
                })
    }

    /// Registers this frame's commands across settings, navigation, thread/list actions, compose,
    /// snippets, calendar, and overlays. Registration order is significant for tie-breaking.
    pub(super) fn register_commands(&mut self, ctx: &egui::Context, region: Region) {
        self.register_settings_commands(ctx);
        let in_folder =
            self.snippets.folder.is_open() && self.thread.is_none() && self.search.is_none();
        let actionable_count = self.register_mail_and_navigation_commands(region, in_folder);
        self.register_calendar_compose_and_snippet_commands(in_folder, actionable_count);
        self.register_overlay_commands(ctx, in_folder, region);
        // Last, so in the Agent view its keys win.
        let composing = self.compose.focused().is_some();
        // The view's prompt has an alert's keys only while nothing of the app's is over it:
        // an alert that is has the same keys, and Enter must answer one of the two.
        let prompt = self.agent_asking() && self.region_over_agent().is_none();
        let keys = self.agent_keys(composing, prompt);
        agent::register(&mut self.commands, keys);
    }

    fn register_settings_commands(&mut self, ctx: &egui::Context) {
        let outlook = self.account.is_outlook();
        self.commands.set_outlook(outlook);
        let email_notifications = self
            .account
            .settings()
            .email_notifications(self.account.device_settings());
        settings::register(
            &mut self.commands,
            self.account.settings().theme,
            email_notifications,
            ctx.os(),
            outlook,
            Action::Settings,
        );
        settings::register_triage(
            &mut self.commands,
            self.account.settings(),
            Action::Settings,
        );
        self.settings.autocorrect = self.autocorrect();
        settings::register_typing(
            &mut self.commands,
            self.settings.autocorrect,
            self.account.settings().autocomplete(),
            Action::Settings,
        );
        self.commands
            .set_send_and_done(self.account.settings().send_and_done);
    }

    /// Registers core list, thread, RSVP, search, filter, splits, and folder commands.
    /// Returns `(actionable_len, single_non_draft)` needed by downstream compose registration.
    fn register_mail_and_navigation_commands(
        &mut self,
        region: Region,
        in_folder: bool,
    ) -> (usize, bool) {
        // A new message's pane has no conversation to act on.
        let actionable = if self.compose.pane().is_some() || in_folder {
            Vec::new()
        } else {
            actionable(self.thread.as_ref(), &self.inbox)
        };
        let actionable_len = actionable.len();
        let single_non_draft = actionable_len == 1 && !actionable[0].draft_only;
        self.commands.set_multiple_selected(actionable_len > 1);
        let copy = copy_rows(self.thread.as_ref(), &actionable);
        let (sender, own_domains) = if self.compose.pane().is_some() {
            (None, Vec::new())
        } else {
            (self.actionable_sender(), self.own_domains())
        };
        let account_settings = self.account.settings();
        let outlook = self.account.is_outlook();
        commands::register(
            &mut self.commands,
            &commands::Context {
                list: &self.list,
                threads: &actionable,
                labels: &self.snapshot.labels,
                copy,
                home: splits::home(account_settings),
                other: splits::other(account_settings),
                unified: account_settings.unified_inbox,
                sender: sender.as_ref(),
                own_domains: &own_domains,
                exact: self.thread.is_some() || self.inbox.is_exact(),
                outlook,
            },
        );
        if let Some(marks_done) = self.rsvp_rows().filter(|_| self.compose.pane().is_none()) {
            rsvp::register(&mut self.commands, marks_done);
        }
        search::register(
            &mut self.commands,
            self.search.as_ref().filter(|_| self.thread.is_none()),
            true,
        );
        filter::register(
            &mut self.commands,
            self.thread.is_none() && self.compose.pane().is_none(),
            outlook,
        );
        let visible_splits = splits::tabs(account_settings, &self.list, &self.snapshot.counts)
            .iter()
            .filter(|tab| !tab.hidden && matches!(tab.list, ListId::Split(_)))
            .count();
        splits::register(&mut self.commands, account_settings, visible_splits);
        if self.folders.is_open() {
            commands::register_folders(&mut self.commands);
        }
        // A draft's images, under `Block all remote images`, until shown.
        let draft_images = self.account.settings().remote_content_blocking
            == Some(exo_store::RemoteContentBlocking::All)
            && self.compose_can_show_images();
        if let Some(thread) = &self.thread {
            commands::register_thread(
                &mut self.commands,
                &commands::ThreadContext {
                    focus_collapsed: thread.focus_is_collapsed(),
                    new_messages_focused: thread.new_messages_focused(),
                    has_selection: thread.selected_text().is_some()
                        || self.bodies.selected_text().is_some(),
                    // The messages had the keyboard before the palette took it.
                    show_images: draft_images
                        || region == Region::ThreadMessages
                            && thread
                                .focused()
                                .is_some_and(|id| self.bodies.can_show_images(id)),
                },
            );
        } else if draft_images {
            commands::register_show_images(&mut self.commands);
        }
        (actionable_len, single_non_draft)
    }

    fn register_calendar_compose_and_snippet_commands(
        &mut self,
        in_folder: bool,
        (actionable_len, single_non_draft): (usize, bool),
    ) {
        let _ = actionable_len;
        let account_settings = self.account.settings();
        let (day_open, week_open) = (
            self.calendar_day().is_some(),
            self.calendar_week().is_some(),
        );
        let details = self.calendar_details();
        let calendar_state = self.calendar_state();
        calendar::register(
            &mut self.commands,
            day_open,
            week_open,
            account_settings.calendar.show_declined_events,
            self.compose.focused().is_some(),
            details,
            calendar_state,
        );
        let cache_keys = self.calendar_cache_keys();
        calendar::register_cache_keys(&mut self.commands, cache_keys);
        compose::register_shortcuts(
            &mut self.commands,
            &compose::Shortcuts {
                in_thread: self.thread.is_some(),
                focus_collapsed: self
                    .thread
                    .as_ref()
                    .is_some_and(ThreadView::focus_is_collapsed),
                can_reply: self.compose.pane().is_none() && single_non_draft,
                selecting: self.inbox.is_selecting(),
            },
        );
        let team = compose::team_domains(
            self.account.settings(),
            &self.snapshot.aliases,
            self.account.email(),
        );
        self.compose
            .register(&mut self.commands, &self.snapshot.aliases, &team);
        if self.calendar_pane_form() {
            calendar::register_focus_cycle(&mut self.commands);
        }
        if let Some(shown) = &self.pane.shown {
            compose::register_compose_to(&mut self.commands, shown);
        }
        let sender = if self.compose.pane().is_some() {
            None
        } else {
            self.actionable_sender()
        };
        if let Some(sender) = &sender {
            compose::auto_bcc::register_exclude(&mut self.commands, sender);
        }
        if self.compose.pane().is_none() && !in_folder {
            let (threads, exact) = (
                self.actionable_drafts().1,
                self.thread.is_some() || self.inbox.is_exact(),
            );
            compose::discard::register(&mut self.commands, threads, exact);
        }
        // After the list's, so the Snippets folder's keys win there.
        let focused_draft = self.compose.focused();
        snippets::register(
            &mut self.commands,
            &snippets::Context {
                draft_focused: focused_draft.is_some(),
                typing: focused_draft.is_some_and(compose::Open::takes_text),
                snippet: focused_draft.is_some_and(compose::Open::is_snippet),
                message_focused: self
                    .thread
                    .as_ref()
                    .is_some_and(|thread| thread.focused().is_some()),
                folder: in_folder,
                editing: self.compose.pane().is_some(),
                viewing: in_folder
                    && self.compose.pane().is_none()
                    && self.snippets.folder.viewing().is_some(),
                snippets: self.account.settings().snippets.len(),
            },
        );
    }

    fn register_overlay_commands(&mut self, ctx: &egui::Context, in_folder: bool, region: Region) {
        let actionable = if self.compose.pane().is_some() || in_folder {
            Vec::new()
        } else {
            actionable(self.thread.as_ref(), &self.inbox)
        };
        self.pickers.register(&mut self.commands);
        accounts::register(&mut self.commands, ctx.os());
        let notice = self.notice();
        notice::register(&mut self.commands, notice, self.updates.is_some());
        first_run::register(&mut self.commands, &self.first_run);
        google_apps::register(
            &mut self.commands,
            self.thread.as_ref().and_then(google_apps::target),
            self.account.is_outlook(),
        );
        links::register(
            &mut self.commands,
            self.thread.is_some(),
            actionable.len() == 1,
        );
        let action = self
            .thread
            .as_ref()
            .filter(|_| self.compose.pane().is_none())
            .and_then(|thread| thread.conversation_action(&self.bodies));
        open_links::register(&mut self.commands, &actionable, action.as_ref());
        let (source_thread, source_open) = (self.raw_source_thread(), self.raw_source_open_now());
        raw_source::register(&mut self.commands, source_thread.as_deref(), source_open);
        if self.previewing() {
            attachment_files::viewer::register(&mut self.commands);
        }
        bulk::register(&mut self.commands, &self.bulk_dialogs);
        achievements::register(&mut self.commands, self.achievements.dialog().is_some());
        backdrop::register(
            &mut self.commands,
            self.inbox.at_inbox_zero(),
            self.account.settings().reduce_motion,
        );
        self.register_new_split();
        out_of_office::register(&mut self.commands, &self.out_of_office);
        commands::register_notes_folder(
            &mut self.commands,
            self.account.device_settings().notes_folder.is_some(),
        );
        // After the calendar's, whose T goes to today everywhere but in a thread.
        if self.thread.is_some() && self.compose.pane().is_none() {
            commands::register_notes(
                &mut self.commands,
                &commands::NotesContext {
                    editor: self
                        .notes
                        .editing()
                        .filter(|_| region == Region::NoteEditor)
                        .map(notes::Editing::editor),
                    history: self.notes.history_focused() && region == Region::NoteEditor,
                    notes_tab: self.account.device_settings().notes_tab,
                    placement: self.account.settings().notes_placement,
                    backtick: self.account.settings().backtick_as_escape(),
                },
            );
        }
        self.settings
            .register_escape(&mut self.commands, Action::Settings);
    }
}

#[cfg(test)]
mod tests {
    use exo_commands::Region;
    use exo_store::ListId;

    use crate::{
        Clock, Mail, account, agent, assets_dir, calendar, commands::Action, compose, notice,
        search, settings,
    };

    fn test_mail(tag: &str) -> (Mail, std::path::PathBuf) {
        let ctx = egui::Context::default();
        let dir = std::env::temp_dir().join(format!(
            "exo-mail-region-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let endpoints =
            gmail::Endpoints::mock(&"http://127.0.0.1:9/".parse().expect("mock origin"));
        let acct = account::Account::open(
            &dir,
            account::Credentials::Gmail {
                email: "maya@brightmoor.co".into(),
                endpoints,
                tokens: std::sync::Arc::new(gmail::StaticToken("dev".into())),
            },
            ctx.clone(),
        )
        .expect("account opens");
        let mail = Mail::new(&ctx, &assets_dir(), acct, Clock::system());
        (mail, dir)
    }

    #[test]
    fn resolve_region_respects_overlay_priority_order() {
        let (mut mail, dir) = test_mail("priority");
        // Dismiss any first-run state so baseline starts in the thread list.
        mail.welcome = None;
        mail.first_run = crate::first_run::State::default();
        assert_eq!(mail.resolve_region(), Region::ThreadList);

        // Header focus takes precedence over ThreadList.
        mail.inbox.focus_header();
        assert_eq!(mail.resolve_region(), Region::ThreadListHeader);

        // Open thread takes precedence over list header focus.
        mail.open_thread("t1".into());
        assert_eq!(mail.resolve_region(), Region::ThreadMessages);

        // Folder drawer (LabelSwitcher) takes precedence over an open thread.
        mail.run(Action::ToggleFolders, 0.0);
        assert_eq!(mail.resolve_region(), Region::LabelSwitcher);

        // Settings dialog takes precedence over LabelSwitcher.
        mail.run(
            Action::Settings(settings::Action::Open(settings::Dialog::Theme)),
            0.0,
        );
        assert_eq!(mail.resolve_region(), mail.settings.dialog_region());

        // Notice alert takes precedence over a settings dialog.
        mail.notice = Some(notice::Notice::VersionInfo);
        assert_eq!(mail.resolve_region(), Region::Alert);

        // First-run setup takes top priority over notices.
        mail.open_account_setup();
        assert_eq!(mail.resolve_region(), Region::AccountSetup);

        mail.discard();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Gives `mail` AI that is on, with a `claude` in `dir` chosen that says it is signed in,
    /// as `exo-ai`'s stand-ins do, and is never asked anything else: nothing is in the agent's
    /// way.
    fn with_claude_chosen(mail: &mut Mail, dir: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt as _;

        let home = dir.join("agent-home");
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).expect("a folder");
        let claude = bin.join(exo_ai::Tool::Claude.program());
        let signed_in =
            "#!/bin/sh\nif [ \"$1\" = auth ]; then\necho '{\"loggedIn\":true}'\nfi\nexit 0\n";
        std::fs::write(&claude, signed_in).expect("the program is written");
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))
            .expect("the program may be run");
        let ai = exo_ai::Ai::load(exo_ai::Config {
            state: dir.join("agent-state"),
            home,
            user: "maya".to_owned(),
            folders: vec![bin],
            keys: std::sync::Arc::new(exo_ai::MemoryKeys::default()),
            endpoints: exo_ai::Endpoints::mock("http://127.0.0.1:1"),
            runtime: mail.account.runtime().handle().clone(),
            status_limit: std::time::Duration::from_secs(1),
            ask_limit: std::time::Duration::from_secs(1),
            changed: std::sync::Arc::new(|| {}),
        });
        ai.set_default(exo_ai::Choice::Tool(exo_ai::Tool::Claude));
        ai.set_on(true);
        mail.set_ai(Some(ai));
        assert_eq!(mail.agent_gate(), None, "nothing is in the agent's way");
    }

    #[test]
    fn while_the_agent_cannot_run_the_view_has_the_keyboard_and_no_box_does() {
        let (mut mail, dir) = test_mail("agent-gated");
        mail.welcome = None;
        mail.first_run = crate::first_run::State::default();

        // No AI settings on this Mac: the view says so, and has no box. The keyboard is the
        // view's, where `1`, `2` and Escape are bound, and not a box's that isn't drawn.
        mail.run(Action::Agent(agent::Action::Open), 0.0);
        assert!(mail.agent_gate().is_some());
        assert_eq!(mail.resolve_region(), Region::Agent);
        mail.run(Action::Agent(agent::Action::FocusInput), 0.0);
        assert_eq!(mail.resolve_region(), Region::Agent, "there is no box");

        // Once the agent can run, the box has it.
        with_claude_chosen(&mut mail, &dir);
        assert_eq!(mail.resolve_region(), Region::AgentInput);

        mail.discard();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_agent_view_has_the_keyboard_over_the_page_and_under_a_dialog() {
        let (mut mail, dir) = test_mail("agent");
        mail.welcome = None;
        mail.first_run = crate::first_run::State::default();
        with_claude_chosen(&mut mail, &dir);

        // Opening it puts the keyboard in its input box, over a conversation open in Mail.
        mail.open_thread("t1".into());
        assert_eq!(mail.resolve_region(), Region::ThreadMessages);
        mail.run(Action::Agent(agent::Action::Open), 0.0);
        assert!(mail.agent_open());
        assert_eq!(mail.resolve_region(), Region::AgentInput);

        // Escape in the box gives the keyboard to the view, and Enter or `/` takes it back.
        mail.run(Action::Agent(agent::Action::LeaveInput), 0.0);
        assert_eq!(mail.resolve_region(), Region::Agent);
        mail.run(Action::Agent(agent::Action::FocusInput), 0.0);
        assert_eq!(mail.resolve_region(), Region::AgentInput);

        // Closing it leaves the conversation as it was.
        mail.run(Action::Agent(agent::Action::Close), 0.0);
        assert!(!mail.agent_open());
        assert_eq!(mail.resolve_region(), Region::ThreadMessages);

        // The week view opening in its place closes it, and it closes the week view when it
        // opens.
        mail.run(Action::Agent(agent::Action::Open), 0.0);
        mail.run(Action::Calendar(crate::calendar::Action::OpenWeek), 0.0);
        assert!(!mail.agent_open());
        assert_eq!(mail.resolve_region(), Region::SeeYourWeek);
        mail.run(Action::Agent(agent::Action::Open), 0.0);
        assert_eq!(mail.calendar_week(), None);
        assert_eq!(mail.resolve_region(), Region::AgentInput);

        // Calendar Settings is drawn over it and has the keyboard, as it has over the week, and
        // gives the keyboard back to the box.
        mail.run(Action::Calendar(calendar::Action::OpenSettings), 0.0);
        assert!(
            mail.agent_open(),
            "the view is still up under Calendar Settings"
        );
        assert_eq!(mail.resolve_region(), Region::Dialog);
        mail.run(Action::Calendar(calendar::Action::CloseSettings), 0.0);
        assert_eq!(mail.resolve_region(), Region::AgentInput);

        // A settings dialog over it wins, and an alert over that.
        mail.run(
            Action::Settings(settings::Action::Open(settings::Dialog::Theme)),
            0.0,
        );
        assert!(mail.agent_open(), "the view is still up under the dialog");
        assert_eq!(mail.resolve_region(), mail.settings.dialog_region());
        mail.notice = Some(notice::Notice::VersionInfo);
        assert_eq!(mail.resolve_region(), Region::Alert);

        mail.discard();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_calendars_prompt_has_the_keyboard_over_the_agent_view_and_its_form_waits_under_it() {
        let (mut mail, dir) = test_mail("agent-calendar");
        mail.welcome = None;
        mail.first_run = crate::first_run::State::default();
        with_claude_chosen(&mut mail, &dir);

        // A new event's form in the right pane has the keyboard.
        mail.run(Action::Calendar(calendar::Action::Create), 0.0);
        assert_eq!(mail.calendar_form(), Some(true));
        assert_eq!(mail.resolve_region(), Region::CalendarCreate);

        // The view covers the pane, so its box has the keyboard, and the form is kept under it.
        mail.run(Action::Agent(agent::Action::Open), 0.0);
        assert_eq!(mail.resolve_region(), Region::AgentInput);
        assert_eq!(mail.calendar_form(), Some(true));

        // Saved without a title, the event asks for one in an alert over the view, and the
        // alert has the keyboard.
        mail.run(Action::Calendar(calendar::Action::Save), 0.0);
        assert_eq!(mail.calendar_prompt(), Some("Almost there…"));
        assert!(mail.agent_open(), "the view is still up under the alert");
        assert_eq!(mail.resolve_region(), Region::Alert);
        // Its OK gives the keyboard back to the box and closes nothing else.
        mail.run(Action::Calendar(calendar::Action::Prompt(0)), 0.0);
        assert_eq!(mail.calendar_prompt(), None);
        assert!(mail.agent_open());
        assert_eq!(mail.resolve_region(), Region::AgentInput);

        // With the view closed the form is as it was, with the keyboard.
        mail.run(Action::Agent(agent::Action::Close), 0.0);
        assert_eq!(mail.calendar_form(), Some(true));
        assert_eq!(mail.resolve_region(), Region::CalendarCreate);

        mail.discard();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_agent_view_is_busy_while_what_it_shows_is_still_to_read() {
        /// Runs the view's reads, without drawing, until none is due or under way.
        fn read(mail: &mut Mail) {
            let give_up = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while mail.agent_busy() {
                mail.agent_tick();
                mail.drain_ui_tasks();
                assert!(
                    std::time::Instant::now() < give_up,
                    "gave up waiting for the view's reads"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }

        let (mut mail, dir) = test_mail("agent-busy");
        mail.welcome = None;
        mail.first_run = crate::first_run::State::default();
        assert!(!mail.agent_busy(), "the view is closed");

        // While the agent can't run nothing is read, so there is nothing to wait for.
        mail.run(Action::Agent(agent::Action::Open), 0.0);
        assert!(mail.agent_gate().is_some(), "no AI settings on this Mac");
        assert!(!mail.agent_busy(), "nothing is read behind a gate");

        // Claude Code chosen and AI on: the list of chats is to be read.
        with_claude_chosen(&mut mail, &dir);
        assert!(mail.agent_busy(), "the list of chats is still to read");
        read(&mut mail);
        assert!(mail.agent_chats().is_empty(), "maya has no chats yet");

        // A chat shown is read before the view is idle again. The store doesn't have this one,
        // so it ends as a new chat.
        let chat = exo_store::ChatId("4f8a1c2b9d3e7a60".to_owned());
        mail.run(Action::Agent(agent::Action::Show(chat.clone())), 0.0);
        assert!(mail.agent_busy(), "the chat is still to read");
        read(&mut mail);
        assert_eq!(mail.agent_title(), None);

        // With the view closed nothing is read, and a chat left unread isn't waited for.
        mail.run(Action::Agent(agent::Action::Show(chat)), 0.0);
        mail.run(Action::Agent(agent::Action::Close), 0.0);
        assert!(!mail.agent_busy(), "the view is closed again");

        mail.discard();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn going_somewhere_on_the_page_closes_the_agent_view_first() {
        let (mut mail, dir) = test_mail("agent-leaves");
        mail.welcome = None;
        mail.first_run = crate::first_run::State::default();

        // A list, search, a new message, the right pane's day and a new event are all on the
        // page the view covers.
        for action in [
            Action::Go(ListId::Sent),
            Action::Search(search::Action::Toggle),
            Action::Compose(compose::Action::New),
            Action::Calendar(calendar::Action::OpenDay),
            Action::Calendar(calendar::Action::Create),
        ] {
            mail.run(Action::Agent(agent::Action::Open), 0.0);
            assert!(mail.agent_open());
            mail.run(action.clone(), 0.0);
            assert!(!mail.agent_open(), "{action:?}");
        }
        assert_eq!(mail.list, ListId::Sent, "and it went there");
        assert_eq!(mail.calendar_form(), Some(true), "and the form opened");

        // What is drawn over the view, or changes nothing on the page, leaves it up.
        mail.run(Action::Agent(agent::Action::Open), 0.0);
        for action in [
            Action::Calendar(calendar::Action::OpenSettings),
            Action::Calendar(calendar::Action::CloseSettings),
            Action::Calendar(calendar::Action::ToggleWeekends),
            Action::Agent(agent::Action::NewChat),
        ] {
            mail.run(action.clone(), 0.0);
            assert!(mail.agent_open(), "{action:?}");
        }

        mail.discard();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_takes_the_keyboard_over_an_events_details_covers_them() {
        let (mut mail, dir) = test_mail("details-covered");
        mail.welcome = None;
        mail.first_run = crate::first_run::State::default();
        assert!(
            !mail.calendar_details_covered(),
            "the list is under the details"
        );
        // The week view is under them too.
        mail.run(Action::Calendar(crate::calendar::Action::OpenWeek), 0.0);
        assert!(mail.calendar_week().is_some());
        assert!(!mail.calendar_details_covered());

        // The palette is drawn over them, from the moment it opens.
        mail.commands.open_palette(None);
        assert!(mail.calendar_details_covered());
        mail.commands.close_palette();
        assert!(!mail.calendar_details_covered());

        // So is the folders' drawer, over the list beside the day view.
        mail.run(Action::Calendar(crate::calendar::Action::CloseWeek), 0.0);
        mail.run(Action::ToggleFolders, 0.0);
        assert_eq!(mail.resolve_region(), Region::LabelSwitcher);
        assert!(mail.calendar_details_covered());

        // A dialog the palette opened, and an alert over that.
        mail.run(
            Action::Settings(settings::Action::Open(settings::Dialog::Theme)),
            0.0,
        );
        assert!(mail.calendar_details_covered());
        mail.notice = Some(notice::Notice::VersionInfo);
        assert_eq!(mail.resolve_region(), Region::Alert);
        assert!(mail.calendar_details_covered());

        mail.discard();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
