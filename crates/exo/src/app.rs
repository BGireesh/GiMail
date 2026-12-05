//! What's on screen: the sign-in screen, the signed-out alert, or an account's mail, and
//! switching between accounts.
//!
//! On launch Exo opens every account still signed in: the one used last goes on screen (or the
//! first still signed in, when Google signed that one out), and the others open off screen, where
//! they sync, send and notify all the same. Every grant is read from the Keychain first, so the
//! Keychain's prompts come together. With no account, the sign-in screen shows. Switching puts
//! another account's mail on screen, or, for an account Google signed out, the sign-in screen
//! offering `Sign in as`. Adding an account shows the sign-in screen with a way back. The mail
//! switched away from stays open off screen as it was left, and switching back picks it up.
//!
//! When Google refuses an open account's grant (at launch or later), the account closes and stays
//! listed as signed out. On screen, its mail gives way to "Almost there…", which leads back to the
//! sign-in screen. A grant the Keychain won't hand over leaves its account closed, and "Almost
//! there…" shows when the account would be on screen, without the listing. An account whose store
//! can't be opened shows a teardown saying why (`Sorry!`, [`Unopened`]) in place of its mail, at
//! launch or on switching to it, with the other accounts a ctrl+1…9 away. Clear Cache and Restart
//! makes its store again and opens it. After a sign-in, Exo goes straight to the inbox, because
//! there's no first-run tutorial. Signing out forgets the account and deletes what Exo keeps of it,
//! then opens the next account the way launch does.
//!
//! Each of the window's tabs ([`tabs`]) has a page of its own on an account. The screen is the
//! active tab's page, and showing another tab puts its page up as it was left, or a new page at its
//! route. Switching accounts happens in the tab on screen. The page switched away from stays open
//! off screen as it was left, at most one per account.

use std::path::{Path, PathBuf};

use exo_auth::Tokens;

use crate::{
    Clock, Mail,
    account::{Account, OpenError, Presence},
    accounts::Request,
    chrome,
    desktop::{Desktop, QuitWarning},
    log_in::{self, Back, LogIn},
    notifications::{Click, Notifier},
    profile_pictures::ProfilePictures,
    recovery::{self, Frames},
    sign_in::{MailError, SignIn},
    signed_out::SignedOut,
    tabs::{self, Parked, Route, Tabs},
    teardown::{Choice, Reason, Unopened},
    zoom::Zoom,
};

/// What Exo starts with.
pub enum Start {
    /// This account's mail, signed in by the caller (screenshots and tests on mock-servers).
    Mail(Box<Account>),
    /// Whatever sign-in says: the last used account's mail, or the sign-in screen.
    SignIn(SignIn),
}

/// The screen showing.
pub enum Screen {
    /// The sign-in screen.
    LogIn(LogIn),
    /// "Almost there…", shown when Google signed the account out.
    SignedOut(SignedOut),
    /// "Sorry!", shown when the account's store couldn't be opened.
    Unopened(Unopened),
    /// An account's mail.
    Mail(Box<Mail>),
}

/// Why Exo couldn't start.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    /// A system font Exo draws with is missing.
    #[error(transparent)]
    Assets(#[from] exo_ui::AssetError),
    /// The account list can't be read.
    #[error(transparent)]
    Accounts(#[from] exo_auth::Error),
    /// The first account's grant can't be read.
    #[error(transparent)]
    Mail(#[from] MailError),
}

/// The app: the screen showing, the accounts open off it, and how to sign in.
pub struct App {
    screen: Screen,
    /// `None` when the caller opened the account itself.
    sign_in: Option<SignIn>,
    /// The grants of the accounts sign-in opened, which say when Google refuses one.
    grants: Vec<(String, Tokens)>,
    /// The accounts' pages that no tab holds, at most one per account.
    background: Vec<Away>,
    assets: PathBuf,
    /// What dates are relative to.
    clock: Clock,
    /// The window's life as a Mac app, when Exo runs as one ([`App::set_desktop`]).
    desktop: Option<Desktop>,
    /// Where the accounts post their notifications, when Exo can ([`App::set_notifier`]).
    notifier: Option<Notifier>,
    /// The frames, which survive a panic (`recovery`).
    frames: Frames,
    /// `Warn Before Quitting`, for the settings menu ([`App::set_quit_warning`]).
    quit_warning: Option<QuitWarning>,
    /// The AI settings, for the settings menu ([`App::set_ai`]).
    ai: Option<exo_ai::Ai>,
    /// The accounts' profile photos, for the switchers.
    pictures: ProfilePictures,
    /// The app's zoom ([`App::set_zoom`]).
    zoom: Zoom,
    /// The window's tabs. The screen is the active tab's.
    tabs: Tabs,
    /// Where the tabs are kept ([`App::keep_tabs`]), or `None` for tabs that last the run.
    tabs_file: Option<tabs::File>,
    /// The day See Your Week was on when it was switched away from, for the next account's mail
    /// to open on.
    kept_week: Option<jiff::civil::Date>,
    /// The updater, for the alerts of the mail on screen ([`App::set_updates`]).
    updates: Option<crate::update::Updates>,
    /// What the update that relaunched Exo waits for: word that the window is up.
    receipt: Option<fastframe_update::Receipt>,
}

/// An account's page that no tab holds. Its account syncs, sends and notifies
/// as the one on screen does, at the pace of an account no window shows
/// ([`Presence::OffScreen`]) unless a tab shows it.
enum Away {
    /// Opened at launch, and not on screen since. Its page is made when it first shows.
    Account(Box<Account>),
    /// A page, as it was left: switched away from in its tab, or the last page of its account when
    /// its tab closed.
    Mail(Box<Mail>),
}

impl Away {
    /// `account`, opened off screen, its reminders dated by `clock`.
    fn opened(account: Account, clock: &Clock) -> Self {
        account.set_on_screen(false);
        account.set_presence(Presence::OffScreen);
        account.set_clock(clock.clone());
        Self::Account(Box::new(account))
    }

    /// The account, whether its page has been made yet or not.
    fn account(&self) -> &Account {
        match self {
            Self::Account(account) => account,
            Self::Mail(mail) => mail.account(),
        }
    }

    /// The account, to change.
    fn account_mut(&mut self) -> &mut Account {
        match self {
            Self::Account(account) => account,
            Self::Mail(mail) => mail.account_mut(),
        }
    }

    /// The page: this one, or the first page of an account opened at launch.
    fn into_page(self, ctx: &egui::Context, assets: &Path, clock: &Clock) -> Box<Mail> {
        match self {
            Self::Account(account) => Box::new(Mail::new(ctx, assets, *account, clock.clone())),
            Self::Mail(mail) => mail,
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // First, and it doesn't wait: an AI tool still running is killed and none starts after.
        if let Some(ai) = &self.ai {
            ai.stop();
        }
        // A recording under way is closed into a film that plays, before anything else can hold
        // the quit up.
        crate::recording::shut_down();
        self.flush_open_accounts_for_quit();
    }
}

impl App {
    /// Saves unsaved drafts across every open page and flushes held Undo-Send and Calendar changes
    /// across all open accounts concurrently instead of sequentially.
    fn flush_open_accounts_for_quit(&mut self) {
        if let Screen::Mail(mail) = &mut self.screen {
            mail.save_drafts();
        }
        for page in self.tabs.pages_mut() {
            page.save_drafts();
        }
        for away in &mut self.background {
            if let Away::Mail(page) = away {
                page.save_drafts();
            }
        }
        let flushes: Vec<_> = self
            .handles()
            .filter_map(Account::take_quit_flush)
            .collect();
        if flushes.len() == 1 {
            for flush in flushes {
                flush.run();
            }
        } else if flushes.len() > 1 {
            std::thread::scope(|scope| {
                for flush in flushes {
                    scope.spawn(move || flush.run());
                }
            });
        }
    }

    /// Sets up `cc`'s context to draw Exo, with the images in `assets`, and shows what
    /// `start` says, dated relative to `clock`. Reads the Keychain for every account's grant.
    ///
    /// # Errors
    /// When a system font can't be loaded, the account list can't be read, or the first account's
    /// mail can't be opened.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        assets: &Path,
        start: Start,
        clock: Clock,
    ) -> Result<Self, LaunchError> {
        let ctx = &cc.egui_ctx;
        exo_ui::install(ctx)?;
        let (launch, sign_in, runtime) = match start {
            Start::Mail(account) => {
                let runtime = account.runtime().clone();
                (
                    Launch::screen(Screen::Mail(Box::new(Mail::new(
                        ctx,
                        assets,
                        *account,
                        clock.clone(),
                    )))),
                    None,
                    runtime,
                )
            }
            Start::SignIn(mut sign_in) => {
                let runtime = sign_in.runtime().clone();
                (
                    launch(&mut sign_in, ctx, assets, &clock)?,
                    Some(sign_in),
                    runtime,
                )
            }
        };
        let mut app = Self {
            screen: launch.screen,
            sign_in,
            grants: launch.grants,
            background: launch.background,
            assets: assets.to_owned(),
            clock,
            desktop: None,
            notifier: None,
            frames: Frames::default(),
            quit_warning: None,
            ai: None,
            pictures: ProfilePictures::with_runtime(ctx, runtime),
            zoom: Zoom::default(),
            tabs: Tabs::default(),
            tabs_file: None,
            kept_week: None,
            updates: None,
            receipt: None,
        };
        Zoom::install(ctx);
        app.share_accounts();
        app.refresh_picture();
        Ok(app)
    }

    /// Runs as a Mac app ([`Desktop`]): closing the window hides it while Exo keeps syncing, and
    /// the Dock badge counts the list on screen. Without a desktop, closing the window quits.
    pub fn set_desktop(&mut self, desktop: Desktop) {
        self.desktop = Some(desktop);
    }

    /// Posts the accounts' notifications with `notifier`, for the mail on screen and every account
    /// open off screen. Without a notifier, Exo shows none.
    pub fn set_notifier(&mut self, notifier: Notifier) {
        self.notifier = Some(notifier);
        self.share_notifier();
    }

    /// Shows `warning` (`Warn Before Quitting`, Exo's own) in the settings menu. Without it, the
    /// menu has no such row.
    pub fn set_quit_warning(&mut self, warning: QuitWarning) {
        if let Screen::Mail(mail) = &mut self.screen {
            mail.set_quit_warning(Some(warning.clone()));
        }
        self.quit_warning = Some(warning);
    }

    /// Shows `ai`, the one handle on the AI settings, in the settings menu (`AI`). Without it, the
    /// menu has no such row.
    pub fn set_ai(&mut self, ai: exo_ai::Ai) {
        if let Screen::Mail(mail) = &mut self.screen {
            mail.set_ai(Some(ai.clone()));
        }
        self.ai = Some(ai);
    }

    /// Checks for updates with `updates`, which backs ⌘K's `Check for Updates` and its alerts in
    /// the mail on screen. Without it, ⌘K has no such command.
    pub fn set_updates(&mut self, updates: crate::update::Updates) {
        if let Screen::Mail(mail) = &mut self.screen {
            mail.set_updates(Some(updates.clone()));
        }
        self.updates = Some(updates);
    }

    /// Exo was relaunched to finish installing an update. Once its window has drawn, `receipt`
    /// tells the update's helper, which otherwise puts the previous Exo back.
    pub fn set_update_receipt(&mut self, receipt: fastframe_update::Receipt) {
        self.receipt = Some(receipt);
    }

    /// Zooms as `zoom` has it, which keeps what it's zoomed to. Without it, the zoom lasts the run.
    pub fn set_zoom(&mut self, zoom: Zoom) {
        self.zoom = zoom;
    }

    /// Keeps the window's tabs in `dir`, the state folder, from now on, and puts back those kept
    /// there, with the active one on screen at its route. That's the page launch opened, when it's
    /// on that tab's account. Without this, the tabs last the run.
    pub fn keep_tabs(&mut self, ctx: &egui::Context, dir: &Path) {
        let (file, restored) = tabs::File::load(dir);
        self.tabs_file = Some(file);
        let Some((tabs, active)) = restored else {
            return;
        };
        self.tabs = tabs;
        match active {
            Parked::Route(route) if self.current() == Some(route.account_key()) => {
                if let Some(mail) = self.mail_mut() {
                    mail.go_to_route(&route);
                }
            }
            active => {
                if let Screen::Mail(page) = self.bring(ctx, active) {
                    self.leave(page);
                }
            }
        }
    }

    /// How many tabs the window has.
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    /// Which tab is on screen, from 0.
    pub fn active_tab(&self) -> usize {
        self.tabs.active()
    }

    /// What each tab's pill says, in order.
    pub fn tab_titles(&self) -> Vec<String> {
        self.tabs
            .pills()
            .into_iter()
            .map(|pill| pill.title)
            .collect()
    }

    /// Hands the recorder the open accounts, each once, so a recording started now is named
    /// after the meeting under way in any of them. It's done every frame, hidden or not, since
    /// accounts open, close and reopen in many places, and a source is only a handle on the
    /// account's store.
    fn share_recording_sources(&self) {
        if !crate::recording::installed() {
            return;
        }
        let mut seen: Vec<&str> = Vec::new();
        let sources = self
            .handles()
            .filter(|account| {
                let new = !seen.contains(&account.key());
                seen.push(account.key());
                new
            })
            .map(crate::recording::sources::of)
            .collect();
        crate::recording::set_sources(sources);
    }

    /// Gives every open account the notifier, when there is one.
    fn share_notifier(&self) {
        let Some(notifier) = &self.notifier else {
            return;
        };
        for account in self.handles() {
            account.set_notifier(Some(notifier.clone()));
        }
    }

    /// Every handle on an open account: from the page on screen, from the tabs, and from those off
    /// screen.
    fn handles(&self) -> impl Iterator<Item = &Account> {
        self.mail()
            .map(Mail::account)
            .into_iter()
            .chain(self.tabs.pages().map(Mail::account))
            .chain(self.background.iter().map(Away::account))
    }

    /// A handle on the account keyed `key`, if it's open.
    fn account_of(&self, key: &str) -> Option<&Account> {
        self.handles().find(|account| account.key() == key)
    }

    /// A page on the account keyed `key`: the one on screen, a tab's, or the one off screen.
    fn page_of(&self, key: &str) -> Option<&Mail> {
        let off_screen = self.background.iter().filter_map(|away| match away {
            Away::Mail(page) => Some(&**page),
            Away::Account(_) => None,
        });
        self.mail()
            .into_iter()
            .chain(self.tabs.pages())
            .chain(off_screen)
            .find(|page| page.account().key() == key)
    }

    /// The screen showing.
    pub fn screen(&self) -> &Screen {
        &self.screen
    }

    /// The account's mail, if that's what's showing.
    pub fn mail(&self) -> Option<&Mail> {
        match &self.screen {
            Screen::Mail(mail) => Some(mail),
            Screen::LogIn(_) | Screen::SignedOut(_) | Screen::Unopened(_) => None,
        }
    }

    /// The account's mail, if that's what's showing, to change.
    pub fn mail_mut(&mut self) -> Option<&mut Mail> {
        match &mut self.screen {
            Screen::Mail(mail) => Some(mail),
            Screen::LogIn(_) | Screen::SignedOut(_) | Screen::Unopened(_) => None,
        }
    }

    /// The accounts open off screen: those of the tabs not on screen and of the pages no tab holds,
    /// each once, except the account on screen.
    pub fn off_screen(&self) -> impl Iterator<Item = &Account> {
        let mut seen = self.current().into_iter().collect::<Vec<_>>();
        self.tabs
            .pages()
            .map(Mail::account)
            .chain(self.background.iter().map(Away::account))
            .filter(move |account| {
                let key = account.key();
                let new = !seen.contains(&key);
                seen.push(key);
                new
            })
    }

    /// Whether nothing is in flight on the screen showing, nor in the accounts open off it. For
    /// screenshots and tests.
    pub fn is_idle(&self) -> bool {
        let screen = match &self.screen {
            Screen::Mail(mail) => mail.is_idle(),
            Screen::LogIn(log_in) => log_in.is_idle(),
            Screen::SignedOut(alert) => alert.is_idle(),
            Screen::Unopened(alert) => alert.is_idle(),
        };
        screen && self.off_screen().all(Account::is_idle) && self.pictures.is_idle()
    }

    /// Draws one frame and handles its input.
    pub fn frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        // The shell's zoom keys, before the page sees them.
        self.zoom.frame(&ctx);
        // The shell's tab keys, whatever has the keyboard.
        for command in tabs::keys(&ctx, self.tabs.len() > 1) {
            self.tab_command(&ctx, command);
        }
        // Find's keys before anything else reads the keyboard. Find is off on the sign-in screen.
        crate::find::begin(&ctx, matches!(self.screen, Screen::Mail(_)));
        self.refresh_pills();
        chrome::set_tabs(&ctx, self.tabs.pills(), self.tabs.active());
        // Text the Mac's drag has over the window, and a selection dragged out of it.
        crate::desktop::drag::begin(&ctx);
        self.screen_frame(ui);
        crate::desktop::drag::end(&ctx);
        // Titles the screen drew show as macOS's tooltips.
        crate::desktop::titles::end(&ctx);
        // A film's player that no event's details asked for this frame goes.
        #[cfg(target_os = "macos")]
        crate::recording::macos::player::end(&ctx);
        // What the screen's strip showed and what was clicked in it.
        let (action, shown) = chrome::take(&ctx);
        if let Some(pill) = shown {
            self.tabs.shown(pill);
        }
        match action {
            Some(chrome::Action::Select(index)) => self.activate(&ctx, index),
            Some(chrome::Action::Close(index)) => self.close_tab(&ctx, index),
            Some(chrome::Action::NewTab) => self.new_tab(&ctx),
            Some(chrome::Action::CopyLink(index)) => self.copy_link(&ctx, index),
            None => {}
        }
    }

    /// The screen's part of a frame: what's on screen draws, and what it asks for is done.
    fn screen_frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.desktop.as_mut().is_some_and(Desktop::take_clear_cache) {
            self.clear_cache_and_restart(&ctx);
        }
        if self.desktop.as_mut().is_some_and(Desktop::take_reload) {
            self.reload(&ctx);
        }
        // Edit ▸ `Enable Autocorrect` sets every account, in every tab, to the opposite of the
        // account on screen.
        if self
            .desktop
            .as_mut()
            .is_some_and(Desktop::take_toggle_autocorrect)
            && let Some(on) = self.mail().map(|mail| !mail.autocorrect())
        {
            let off_screen = self
                .background
                .iter_mut()
                .map(Away::account_mut)
                .chain(self.tabs.pages_mut().map(Mail::account_mut));
            for account in off_screen {
                account.update_settings(|settings| settings.typing_assistance.enabled = Some(on));
            }
            if let Some(mail) = self.mail_mut() {
                mail.set_autocorrect(on);
            }
        }
        if let Some(desktop) = &self.desktop {
            desktop.set_autocorrect(self.mail().map(Mail::autocorrect));
        }
        self.close_refused(&ctx);
        // Links that another launch or macOS handed over. A `mailto:` link opens a new message in a
        // new tab, and one of Exo's own opens in the tab for the account it names. They wait while
        // no account's mail shows.
        let links = match (&self.screen, &mut self.desktop) {
            (Screen::Mail(_), Some(desktop)) => desktop.take_links(),
            _ => Vec::new(),
        };
        for url in links {
            match crate::links::parse(&url) {
                Some(link) => self.open_link(&ctx, &link, false),
                // A `mailto:` link opens a new message in a new tab, on the account used last (the
                // active tab's).
                None => {
                    self.new_tab(&ctx);
                    if let Screen::Mail(mail) = &mut self.screen {
                        mail.compose_mailto(&url, false);
                    }
                }
            }
        }
        let clicks = self
            .desktop
            .as_mut()
            .map(Desktop::take_clicks)
            .unwrap_or_default();
        for click in clicks {
            self.clicked(&ctx, click);
        }
        // When the store of the account on screen stops working, a teardown saying why takes the
        // place of its mail. The account's pages close, and the account with them (sending what's
        // held, as quitting does). The tabs that showed it keep their routes.
        if let Screen::Mail(mail) = &self.screen
            && let Some(unusable) = mail.account().unusable()
        {
            let key = mail.account().key().to_owned();
            let alert = Unopened::new(&ctx, &self.clock.now(), key.clone(), unusable.into());
            drop(self.close_pages(&key));
            self.screen = Screen::Unopened(alert);
            self.grants.retain(|(open, _)| *open != key);
        }
        match &mut self.screen {
            Screen::Mail(mail) => {
                if let Some(request) = mail.frame(ui) {
                    self.request(&ctx, request);
                }
            }
            Screen::SignedOut(alert) => {
                if let Some(log_in) = alert.show(ui) {
                    // The alert reloads to `/new`. Nothing was on screen before, but another
                    // account still signed in is somewhere to go back to.
                    let signed_out = alert.key().to_owned();
                    let back = self.back(None, Some(&signed_out));
                    self.screen = Screen::LogIn(log_in.with_back(back));
                }
            }
            Screen::Unopened(alert) => {
                let choice = alert.show(ui);
                let key = alert.email().to_owned();
                match choice {
                    Some(Choice::Reload) => self.switch(&ctx, &key),
                    Some(Choice::ClearCache) => self.clear_cache(&ctx, &key),
                    Some(Choice::Switch(place)) => {
                        if let Some(account) = self.listed().into_iter().nth(place) {
                            self.switch(&ctx, &account.key());
                        }
                    }
                    None => {}
                }
            }
            Screen::LogIn(log_in) => {
                // The sign-in screen only shows when there's sign-in.
                let Some(sign_in) = &mut self.sign_in else {
                    return;
                };
                match log_in.show(ui, sign_in) {
                    Some(log_in::Outcome::SignedIn(email)) => self.signed_in(&ctx, &email),
                    Some(log_in::Outcome::Back(email)) => self.switch(&ctx, &email),
                    None => {}
                }
            }
        }
    }

    /// Carries out what the mail on screen asked for.
    fn request(&mut self, ctx: &egui::Context, request: Request) {
        match request {
            Request::Open(link) => self.open_link(ctx, &link, true),
            _ if self.sign_in.is_none() => log::warn!(
                "switching or signing accounts out needs Exo's sign-in, which this app wasn't started with"
            ),
            Request::SignOut(email) => self.sign_out(ctx, &email),
            Request::CheckSignOut(email) => self.check_sign_out(ctx, &email),
            Request::Switch(email) => {
                self.keep_week();
                self.switch(ctx, &email);
            }
            Request::Add => {
                self.keep_week();
                // Adding an account shows the sign-in screen, with a way back to this one.
                let back = self.current().map(|email| Back::Previous(email.to_owned()));
                let log_in = self.log_in_screen(ctx).with_back(back);
                drop(self.show(Screen::LogIn(log_in)));
            }
            Request::Move { email, to } => self.change_list(|auth| auth.move_account(&email, to)),
            Request::Color { email, color } => {
                self.change_list(|auth| auth.set_color(&email, Some(color.to_owned())))
            }
        }
    }

    /// Resolves a plain address (from an `exo://{email}/...` link or notification) to `(key, email)`,
    /// preferring the account on screen when both a Google and Microsoft account share the address.
    fn resolve_address(&mut self, email: &str) -> (String, String) {
        if let Some(mail) = self.mail()
            && (mail.account().key() == email || mail.account().email().eq_ignore_ascii_case(email))
        {
            return (
                mail.account().key().to_owned(),
                mail.account().email().to_owned(),
            );
        }
        let listed = self.listed();
        if let Some(account) = listed
            .iter()
            .find(|account| account.key() == email)
            .or_else(|| {
                listed
                    .iter()
                    .find(|account| account.email.eq_ignore_ascii_case(email))
            })
        {
            return (account.key(), account.email.clone());
        }
        (email.to_owned(), email.to_owned())
    }

    /// Opens one of Exo's links on the account it names, else on the account on screen. A link that
    /// macOS or another launch handed over opens in that account's tab, else in the tab on screen.
    /// A link clicked in a message (`in_new_tab`) opens in a new tab.
    fn open_link(&mut self, ctx: &egui::Context, link: &crate::links::Link, in_new_tab: bool) {
        match (&link.email, in_new_tab) {
            (Some(email), true) => {
                let (key, display) = self.resolve_address(email);
                self.open_tab(ctx, Parked::Route(Route::home_for(key, display)));
            }
            (None, true) => self.new_tab(ctx),
            (Some(email), false) => {
                let (key, _) = self.resolve_address(email);
                self.tab_for(ctx, &key);
            }
            (None, false) => {}
        }
        if let Screen::Mail(mail) = &mut self.screen {
            mail.open_link(link);
        }
    }

    /// The strip's copy button, which puts the link of tab `index` on the clipboard as `text/plain`
    /// and `text/html`, and has the tab on screen say so. A tab on the sign-in screen or an alert
    /// has no link.
    fn copy_link(&mut self, ctx: &egui::Context, index: usize) {
        let url = if index == self.tabs.active() {
            self.mail().map(Mail::link)
        } else {
            self.tabs.route(index).and_then(|route| {
                let account = self.account_of(route.account_key())?;
                Some(crate::links::url(
                    &route,
                    &account.snapshot().labels,
                    account.settings(),
                ))
            })
        };
        let Some(url) = url else { return };
        crate::clipboard::write(ctx, &url, &url);
        if let Some(mail) = self.mail_mut() {
            mail.link_copied();
        }
    }

    /// Switching accounts with See Your Week up opens the next account's mail on the same week.
    fn keep_week(&mut self) {
        self.kept_week = self.mail().and_then(Mail::calendar_week_to_keep);
    }

    /// The provider refused an open account's grant. Its pages close, and it's listed as signed
    /// out, so switching to it offers to sign it in again. On screen, its mail gives way to
    /// "Almost there…". What it queued stays in its store's outbox for the next sign-in.
    fn close_refused(&mut self, ctx: &egui::Context) {
        let refused: Vec<String> = self
            .grants
            .iter()
            .filter(|(_, tokens)| tokens.needs_sign_in())
            .map(|(key, _)| key.clone())
            .collect();
        if refused.is_empty() {
            return;
        }
        let listed = self.listed();
        for key in refused {
            let (email, provider) = listed
                .iter()
                .find(|account| account.key() == key)
                .map(|account| (account.email.clone(), account.provider))
                .or_else(|| {
                    self.account_of(&key)
                        .map(|account| (account.email().to_owned(), account.provider()))
                })
                .unwrap_or_else(|| (key.clone(), exo_auth::Provider::Google));
            log::warn!("an account was signed out of its provider");
            self.grants.retain(|(open, _)| *open != key);
            drop(self.close_pages(&key));
            if self.current() == Some(key.as_str()) {
                self.screen = Screen::SignedOut(SignedOut::new(
                    ctx,
                    &self.assets.join("images"),
                    &self.clock.now(),
                    key.clone(),
                    email,
                    provider,
                ));
            }
            if let Some(sign_in) = &mut self.sign_in
                && let Err(error) = sign_in.auth().and_then(|auth| auth.mark_signed_out(&key))
            {
                log::error!("listing an account as signed out: {error}");
            }
        }
        self.share_accounts();
    }

    /// Takes every page of the account keyed `key` but the one on screen out of the tabs (which
    /// keep their routes) and off screen, for the account to close.
    fn close_pages(&mut self, key: &str) -> Vec<Away> {
        let mut pages: Vec<Away> = self.tabs.unpage(key).into_iter().map(Away::Mail).collect();
        let (gone, kept) = std::mem::take(&mut self.background)
            .into_iter()
            .partition::<Vec<_>, _>(|away| away.account().key() == key);
        self.background = kept;
        pages.extend(gone);
        pages
    }

    /// Opens what a clicked notification is about, in its account's tab, so another account's
    /// mail switches to it first. Matches exact canonical account key before falling back to
    /// address resolution so dual Google+Microsoft accounts at the same address never cross-route.
    fn clicked(&mut self, ctx: &egui::Context, click: Click) {
        let key = if self.account_of(&click.account).is_some()
            || self
                .listed()
                .iter()
                .any(|account| account.key() == click.account)
        {
            click.account
        } else {
            self.resolve_address(&click.account).0
        };
        self.tab_for(ctx, &key);
        match &mut self.screen {
            Screen::Mail(mail) if mail.account().key() == key => mail.open_notification(click.open),
            _ => log::info!("a notification's account isn't open"),
        }
    }

    /// Shows the account keyed `key` in the tab on screen: its mail, or the sign-in screen
    /// offering it when its provider signed it out, with a way back to the account on screen. The
    /// page it replaces stays open off screen, as it was left.
    fn switch(&mut self, ctx: &egui::Context, key: &str) {
        if let Some(screen) = self.screen_for(ctx, key, true) {
            drop(self.show(screen));
        }
    }

    /// What showing the account keyed `key` puts up: a page of its mail
    /// ([`page_for`](Self::page_for), picking up the one off screen when `pick_up`); the sign-in
    /// screen offering it when its provider signed it out, with a way back to the account on
    /// screen; "Almost there…" when the Keychain won't hand its grant over; or "Sorry!" when its
    /// store can't be opened. `None` when the account isn't on this Mac or can't be opened
    /// otherwise.
    fn screen_for(&mut self, ctx: &egui::Context, key: &str, pick_up: bool) -> Option<Screen> {
        let listed_account = if self.sign_in.is_some() {
            let account = self
                .listed()
                .into_iter()
                .find(|account| account.key() == key)?;
            if account.signed_out {
                let previous = self.current().map(str::to_owned);
                let back = self.back(previous.as_deref(), None);
                return Some(Screen::LogIn(
                    self.log_in_screen(ctx)
                        .with_hint(account.email, account.provider)
                        .with_back(back),
                ));
            }
            Some(account)
        } else {
            None
        };
        match self.page_for(ctx, key, pick_up) {
            Ok(page) => Some(Screen::Mail(page)),
            // As at launch: the Keychain won't hand the grant over.
            Err(MailError::Auth(error @ exo_auth::Error::Secrets(_))) => {
                log::warn!("reading an account's grant: {error}");
                let (email, provider) = listed_account.map_or_else(
                    || (key.to_owned(), exo_auth::Provider::Google),
                    |account| (account.email, account.provider),
                );
                Some(Screen::SignedOut(SignedOut::new(
                    ctx,
                    &self.assets.join("images"),
                    &self.clock.now(),
                    key.to_owned(),
                    email,
                    provider,
                )))
            }
            Err(MailError::Open(error)) => {
                log::error!("opening an account: {error}");
                Some(Screen::Unopened(Unopened::new(
                    ctx,
                    &self.clock.now(),
                    key.to_owned(),
                    Reason::of(&error),
                )))
            }
            Err(error) => {
                log::error!("opening an account: {error}");
                None
            }
        }
    }

    /// Shows a teardown saying why `key`'s store couldn't be opened, in place of its mail.
    /// Returns the screen it replaced, as [`show`](Self::show) does.
    fn unopened(&mut self, ctx: &egui::Context, key: &str, error: &OpenError) -> Option<Screen> {
        log::error!("opening an account: {error}");
        let alert = Unopened::new(ctx, &self.clock.now(), key.to_owned(), Reason::of(error));
        self.show(Screen::Unopened(alert))
    }

    /// Clear Cache and Restart for `key`, whose store couldn't be opened. Its store is made
    /// again, keeping what the provider doesn't have yet, and its attachment previews go. Then its
    /// mail opens, to fill from the provider. Only this account's store is broken, so the others
    /// stay.
    fn clear_cache(&mut self, ctx: &egui::Context, key: &str) {
        let Some(sign_in) = &self.sign_in else { return };
        if let Err(error) = sign_in.clear_cache(key) {
            drop(self.unopened(ctx, key, &OpenError::Store(error)));
            return;
        }
        crate::brands::forget(ctx, key);
        remove_previews(key);
        self.switch(ctx, key);
    }

    /// The Help menu's Clear Cache and Restart, once confirmed. Every account's mail closes
    /// (sending what's held for Undo, as quitting does) and its store is made again, keeping what
    /// Gmail doesn't have yet. Then Exo opens what launch would.
    pub fn clear_cache_and_restart(&mut self, ctx: &egui::Context) {
        if self.sign_in.is_none() {
            return log::warn!(
                "clearing the cache needs Exo's sign-in, which this app wasn't started with"
            );
        }
        self.flush_open_accounts_for_quit();
        let placeholder = Screen::LogIn(self.log_in_screen(ctx));
        drop(std::mem::replace(&mut self.screen, placeholder));
        self.background.clear();
        self.grants.clear();
        // It starts over as a relaunch would, with one tab. The other tabs' pages close.
        self.tabs = Tabs::default();
        let listed = self.listed();
        let Some(sign_in) = &mut self.sign_in else {
            return;
        };
        for account in listed {
            let key = account.key();
            match sign_in.clear_cache(&key) {
                Ok(()) => {
                    crate::brands::forget(ctx, &key);
                    remove_previews(&key);
                }
                Err(error) => log::error!("clearing an account's cache: {error}"),
            }
        }
        match launch(sign_in, ctx, &self.assets, &self.clock) {
            Ok(launch) => {
                (self.screen, self.grants, self.background) =
                    (launch.screen, launch.grants, launch.background)
            }
            Err(error) => log::error!("opening the first account: {error}"),
        }
        self.share_notifier();
        self.settle_on_screen();
    }

    /// View ▸ `Reload`, which starts what's on screen over where it is. The page on screen closes,
    /// saving its drafts, and a new one opens at the list and conversation it showed (the page's
    /// URL). When no other tab has the account, its account closes and opens again from its store
    /// without prematurely flushing Undo-Send or Calendar holds. An alert in the page's place tries
    /// opening the account again. The sign-in screen stays.
    fn reload(&mut self, ctx: &egui::Context) {
        if self.sign_in.is_none() {
            return log::warn!("reloading needs Exo's sign-in, which this app wasn't started with");
        }
        let route = match &self.screen {
            Screen::Mail(mail) => {
                mail.account().set_reload_close(true);
                Route {
                    view: tabs::View::List,
                    ..mail.route()
                }
            }
            Screen::SignedOut(alert) => {
                Route::home_for(alert.key().to_owned(), alert.email().to_owned())
            }
            Screen::Unopened(alert) => {
                let key = alert.email().to_owned();
                let display = self
                    .listed()
                    .into_iter()
                    .find(|account| account.key() == key)
                    .map_or_else(|| key.clone(), |account| account.email);
                Route::home_for(key, display)
            }
            Screen::LogIn(_) => return,
        };
        let placeholder = Screen::LogIn(self.log_in_screen(ctx));
        drop(std::mem::replace(&mut self.screen, placeholder));
        if let Some(account) = self.account_of(route.account_key()) {
            account.set_reload_close(false);
        }
        drop(self.go(ctx, route));
    }

    /// An account just signed in on the sign-in screen. Its mail opens, with a welcome the first
    /// time it opens on this Mac.
    fn signed_in(&mut self, ctx: &egui::Context, key: &str) {
        let first_time = self
            .sign_in
            .as_ref()
            .is_some_and(|sign_in| !sign_in.has_store(key));
        // A new account's notifications start as another account's are on this Mac.
        let notifications_off = self
            .handles()
            .find(|account| account.key() != key)
            .map(|account| account.device_settings().disable_notifications);
        match self.page_for(ctx, key, true) {
            Ok(mut mail) => {
                if first_time {
                    if let Some(off) = notifications_off {
                        mail.account_mut()
                            .update_device_settings(|device| device.disable_notifications = off);
                    }
                    mail.welcome_first_time();
                }
                drop(self.show(Screen::Mail(mail)));
            }
            Err(MailError::Open(error)) => drop(self.unopened(ctx, key, &error)),
            Err(error) => {
                log::error!("opening an account: {error}");
                if let Screen::LogIn(log_in) = &mut self.screen {
                    log_in.fail();
                }
            }
        }
    }

    /// A page on the account keyed `key`: the one off screen when `pick_up` (a tab switching to
    /// the account picks up the page it left there) or when it's an account opened at launch and
    /// not shown yet; else a new page beside one of its pages; else the account, opened now.
    fn page_for(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        pick_up: bool,
    ) -> Result<Box<Mail>, MailError> {
        let off_screen = self.background.iter().position(|away| {
            away.account().key() == key && (pick_up || matches!(away, Away::Account(_)))
        });
        if let Some(index) = off_screen {
            return Ok(self.background.swap_remove(index).into_page(
                ctx,
                &self.assets,
                &self.clock,
            ));
        }
        if let Some(page) = self.page_of(key) {
            return Ok(page.another_page(&self.assets));
        }
        let sign_in = self.sign_in.as_mut().expect("only sign-in opens accounts");
        let (account, tokens) = sign_in.open_mail(key, ctx)?;
        // In place of the grant it had when it was open before (View ▸ Reload).
        self.grants.retain(|(open, _)| open != key);
        self.grants.push((key.to_owned(), tokens));
        Ok(Box::new(Mail::new(
            ctx,
            &self.assets,
            account,
            self.clock.clone(),
        )))
    }

    /// Puts `screen` up. A page it replaces stays open off screen, as it was left, and the account
    /// whose mail it shows becomes the account used last. Returns what it replaced when that wasn't
    /// a page.
    fn show(&mut self, screen: Screen) -> Option<Screen> {
        match self.put(screen) {
            Screen::Mail(page) => {
                self.leave(page);
                None
            }
            screen => Some(screen),
        }
    }

    /// Puts `screen` up and returns what it replaced, a page leaving the screen as it goes (its
    /// drafts saved, and sent to Gmail now).
    fn put(&mut self, screen: Screen) -> Screen {
        let mut previous = std::mem::replace(&mut self.screen, screen);
        if let Screen::Mail(page) = &mut previous {
            page.leave_screen();
        }
        self.settle_on_screen();
        previous
    }

    /// `page`, which no tab holds now, stays open off screen as it was left, in place of the
    /// page of its account there before.
    fn leave(&mut self, page: Box<Mail>) {
        self.background
            .retain(|away| away.account().key() != page.account().key());
        self.background.push(Away::Mail(page));
    }

    /// The page of a tab that closed goes, saving its drafts, unless it's its account's last page.
    /// That page stays open off screen as it was left, so the account keeps syncing and notifying.
    fn closed(&mut self, page: Box<Mail>) {
        let key = page.account().key();
        if self.account_of(key).is_none() {
            self.background.push(Away::Mail(page));
        }
    }

    /// The page on screen (if that's what shows) asks for frames, takes up its account's latest
    /// settings, becomes the account used last, posts its notifications, learns the account list,
    /// `Warn Before Quitting` and the updater, and has its profile photo asked for.
    fn settle_on_screen(&mut self) {
        if let Screen::Mail(mail) = &mut self.screen {
            mail.account_mut().catch_up();
            mail.account().set_on_screen(true);
            mail.set_quit_warning(self.quit_warning.clone());
            mail.set_ai(self.ai.clone());
            mail.set_updates(self.updates.clone());
            if let Some(day) = self.kept_week.take() {
                mail.calendar_keep_week(day);
            }
        }
        if let (Screen::Mail(mail), Some(notifier)) = (&self.screen, &self.notifier) {
            mail.account().set_notifier(Some(notifier.clone()));
        }
        if let (Screen::Mail(mail), Some(sign_in)) = (&self.screen, &mut self.sign_in)
            && let Err(error) = sign_in
                .auth()
                .and_then(|auth| auth.use_account(mail.account().key()))
        {
            log::error!("remembering the account used last: {error}");
        }
        self.share_accounts();
        self.refresh_picture();
    }

    /// Signs `key` out: forgets its grant, stops it
    /// without sending what it holds (the user was asked), and deletes its store and attachment
    /// previews. Signing out of the account on screen shows the next one as launch picks it (open
    /// off screen, or opened now), or the sign-in screen.
    fn sign_out(&mut self, ctx: &egui::Context, key: &str) {
        let Some(sign_in) = &mut self.sign_in else {
            return;
        };
        // Nothing is touched when the grant can't be forgotten, so the account stays signed in.
        if let Err(error) = sign_in.forget(key) {
            log::error!("signing an account out: {error}");
            return;
        }
        if let Ok(auth) = sign_in.auth() {
            self.pictures.forget(auth, key);
        }
        self.grants.retain(|(open, _)| open != key);
        // Its pages close without sending what it holds, and one handle stops it for every page.
        let on_screen = self.current() == Some(key);
        let mut pages = self.close_pages(key);
        let previews = self
            .page_of(key)
            .map(|page| page.preview_cache().to_owned())
            .or_else(|| {
                pages.iter().find_map(|away| match away {
                    Away::Mail(page) => Some(page.preview_cache().to_owned()),
                    Away::Account(_) => None,
                })
            });
        let previews = previews.unwrap_or_else(|| crate::attachment_files::default_cache(key));
        match (self.mail_mut().filter(|_| on_screen), pages.first_mut()) {
            (Some(mail), _) => mail.discard(),
            (None, Some(away)) => away.account_mut().discard(),
            (None, None) => {}
        }
        drop(pages);
        if on_screen {
            // The signed-out account's mail closes here, and its store with it.
            self.screen = Screen::LogIn(self.log_in_screen(ctx));
            if let Some(next) = self
                .sign_in
                .as_mut()
                .and_then(|sign_in| sign_in.auth().ok())
                .and_then(exo_auth::Auth::default_account)
            {
                self.switch(ctx, &next.key());
            }
        }
        crate::brands::forget(ctx, key);
        if let Some(sign_in) = &self.sign_in {
            sign_in.delete_store(key);
        }
        let caches = std::iter::once(previews)
            .chain(crate::account::parts_cache(key))
            .chain(crate::account::photos_cache(key));
        for cache in caches {
            if let Err(error) = std::fs::remove_dir_all(&cache)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log::error!("deleting an account's attachment cache: {error}");
            }
        }
        self.settle_on_screen();
    }

    /// Signs `key`, not the account on screen, out: at once when it has nothing unsent, else
    /// after the mail on screen asks (`One last thing…`). Its store says what it hasn't sent, the
    /// calendar's changes included. A store that can't be opened holds nothing Exo can send, so it
    /// goes without asking. Otherwise, nothing happens when what's unsent can't be counted.
    fn check_sign_out(&mut self, ctx: &egui::Context, key: &str) {
        let Some(sign_in) = &mut self.sign_in else {
            return;
        };
        let unsent = match sign_in.unsent(key) {
            Ok(unsent) => unsent,
            Err(MailError::Open(OpenError::Store(error))) if error.unusable().is_some() => {
                log::warn!("signing an account out without counting what it hasn't sent: {error}");
                exo_store::Unsent::default()
            }
            Err(error) => return log::error!("counting what an account hasn't sent: {error}"),
        };
        let asked = match &mut self.screen {
            Screen::Mail(mail) => mail.confirm_sign_out(key.to_owned(), unsent),
            Screen::LogIn(_) | Screen::SignedOut(_) | Screen::Unopened(_) => false,
        };
        if !asked {
            self.sign_out(ctx, key);
        }
    }

    /// Changes the account list with `change`, and tells the mail on screen.
    fn change_list(&mut self, change: impl FnOnce(&exo_auth::Auth) -> Result<(), exo_auth::Error>) {
        if let Some(sign_in) = &mut self.sign_in
            && let Err(error) = sign_in.auth().and_then(change)
        {
            log::error!("changing the account list: {error}");
        }
        self.share_accounts();
    }

    /// The key of the mail on screen (`email` for Google, `microsoft {email}` for Microsoft).
    fn current(&self) -> Option<&str> {
        self.mail().map(|mail| mail.account().key())
    }

    /// The account list, empty when there's no sign-in or it can't be read.
    fn listed(&mut self) -> Vec<exo_auth::Account> {
        let Some(sign_in) = &mut self.sign_in else {
            return Vec::new();
        };
        sign_in
            .auth()
            .map(|auth| auth.accounts())
            .unwrap_or_default()
    }

    /// Where the sign-in screen's back button leads: to `previous`, the account it was opened from,
    /// else to an account still signed in other than `except`.
    fn back(&mut self, previous: Option<&str>, except: Option<&str>) -> Option<Back> {
        if let Some(previous) = previous {
            return Some(Back::Previous(previous.to_owned()));
        }
        let other = self
            .listed()
            .into_iter()
            .find(|account| !account.signed_out && Some(account.key().as_str()) != except);
        other.map(|account| Back::SignedIn(account.key()))
    }

    /// The sign-in screen, decoding its photo off the UI thread and repainting `ctx` when ready.
    fn log_in_screen(&self, ctx: &egui::Context) -> LogIn {
        LogIn::new(ctx, &self.assets.join("images"), None)
    }

    /// Tells the mail on screen the account list, for its switchers, and shows the accounts'
    /// saved profile photos.
    fn share_accounts(&mut self) {
        if self.sign_in.is_none() {
            return;
        }
        let accounts = self.listed();
        let keys: Vec<String> = accounts.iter().map(exo_auth::Account::key).collect();
        if let Some(auth) = self
            .sign_in
            .as_mut()
            .and_then(|sign_in| sign_in.auth().ok())
        {
            self.pictures.load(auth, keys.iter().map(String::as_str));
        }
        if let Screen::Mail(mail) = &mut self.screen {
            mail.set_accounts(accounts);
        }
    }

    /// Carries out a tab key.
    fn tab_command(&mut self, ctx: &egui::Context, command: tabs::Command) {
        match command {
            tabs::Command::New => self.new_tab(ctx),
            tabs::Command::Close => self.close_tab(ctx, self.tabs.active()),
            tabs::Command::Reopen => {
                if let Some(closed) = self.tabs.take_closed() {
                    self.open_tab(ctx, closed.into());
                }
            }
            tabs::Command::Select(index) => self.activate(ctx, index),
            tabs::Command::Next => self.activate(ctx, self.tabs.next()),
            tabs::Command::Previous => self.activate(ctx, self.tabs.previous()),
        }
    }

    /// Shows tab `to`, if it's another tab. The screen showing goes with the tab that's leaving, as
    /// it was, and `to` comes up as it was left.
    fn activate(&mut self, ctx: &egui::Context, to: usize) {
        let Some((from, target)) = self.tabs.select(to) else {
            return;
        };
        let parked = match self.bring(ctx, target) {
            Screen::Mail(page) => Parked::Page(page),
            screen => Parked::Screen(Box::new(screen)),
        };
        self.tabs.park(from, parked);
        ctx.request_repaint();
    }

    /// Puts `parked` up, returning the screen it replaced.
    fn bring(&mut self, ctx: &egui::Context, parked: Parked) -> Screen {
        match parked {
            Parked::Page(page) => self.put(Screen::Mail(page)),
            Parked::Route(route) => self.go(ctx, route),
            Parked::SignIn => {
                let back = self.back(None, None);
                let log_in = self.log_in_screen(ctx).with_back(back);
                self.put(Screen::LogIn(log_in))
            }
            Parked::Screen(screen) => self.put(*screen),
        }
    }

    /// Puts up a page of `route`'s account at the route, and returns the screen it replaced. The
    /// page is a new one unless the account was opened at launch and not shown yet. An account no
    /// longer signed in on this Mac gives way to the home of the account used last, or to the
    /// sign-in screen when there's none. One that can't be shown gives way to what switching to it
    /// shows.
    fn go(&mut self, ctx: &egui::Context, mut route: Route) -> Screen {
        if let Some(auth) = self
            .sign_in
            .as_mut()
            .and_then(|sign_in| sign_in.auth().ok())
            && !auth
                .accounts()
                .iter()
                .any(|account| account.key() == route.account_key())
        {
            match auth.default_account() {
                Some(account) => route = Route::home_for(account.key(), account.email),
                None => return self.bring(ctx, Parked::SignIn),
            }
        }
        let Some(screen) = self.screen_for(ctx, route.account_key(), false) else {
            return self.bring(ctx, Parked::SignIn);
        };
        let left = self.put(screen);
        if let Screen::Mail(page) = &mut self.screen {
            page.go_to_route(&route);
        }
        left
    }

    /// Opens a new tab (⌘T, `+`), last in the strip and on screen. It shows the active tab's
    /// account at its home, else the home of the account used last, else the sign-in screen.
    fn new_tab(&mut self, ctx: &egui::Context) {
        let target = match self.mail() {
            Some(mail) => Some((
                mail.account().key().to_owned(),
                mail.account().email().to_owned(),
            )),
            None => self
                .sign_in
                .as_mut()
                .and_then(|sign_in| sign_in.auth().ok())
                .and_then(exo_auth::Auth::default_account)
                .map(|account| (account.key(), account.email)),
        };
        self.open_tab(
            ctx,
            target.map_or(Parked::SignIn, |(key, email)| {
                Parked::Route(Route::home_for(key, email))
            }),
        );
    }

    /// Opens a tab at `parked`, last, and shows it. At the limit, the active tab's neighbour closes
    /// first.
    fn open_tab(&mut self, ctx: &egui::Context, parked: Parked) {
        // Until the tab shows, its title is the active tab's title after its `-`.
        let active = &self.tabs.active_pill().title;
        let title = active.split('-').nth(1).unwrap_or(active).to_owned();
        let pill = chrome::Pill {
            title,
            email: parked.email().map(str::to_owned),
            login_screen: matches!(parked, Parked::SignIn),
            account_color: None,
        };
        let (index, evicted) = self.tabs.push(pill, parked);
        if let Some(Parked::Page(page)) = evicted {
            self.closed(page);
        }
        self.activate(ctx, index);
    }

    /// Closes tab `index`. The tab on screen gives way to its right neighbour, else its left one.
    /// The last tab closes the window, which hides and keeps the tab. What closed is what ⌘⇧T opens
    /// again.
    fn close_tab(&mut self, ctx: &egui::Context, index: usize) {
        if index != self.tabs.active() {
            if let Some(Parked::Page(page)) = self.tabs.close(index) {
                self.closed(page);
            }
            ctx.request_repaint();
            return;
        }
        let Some(next) = self.tabs.neighbour() else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        };
        let closed = self.mail().map_or(tabs::Closed::SignIn, |mail| {
            tabs::Closed::Route(mail.route())
        });
        let Some((from, target)) = self.tabs.select(next) else {
            return;
        };
        let left = self.bring(ctx, target);
        self.tabs.close_shown(from, closed);
        // The closed tab's own screen goes, and its page too, unless its account has no other page.
        if let Screen::Mail(page) = left {
            self.closed(page);
        }
        ctx.request_repaint();
    }

    /// Shows the tab for the account keyed `key`: the one on screen if it shows that account, else
    /// the first that does, else a new one on it. An account not on this Mac leaves the tab on
    /// screen as it is.
    fn tab_for(&mut self, ctx: &egui::Context, key: &str) {
        if self.current() == Some(key) {
            return;
        }
        let display = if self.sign_in.is_some() {
            let Some(account) = self
                .listed()
                .into_iter()
                .find(|account| account.key() == key)
            else {
                return;
            };
            account.email
        } else {
            key.to_owned()
        };
        match self.tabs.find(key) {
            Some(index) => self.activate(ctx, index),
            None => self.open_tab(ctx, Parked::Route(Route::home_for(key.to_owned(), display))),
        }
    }

    /// Brings the titles and account colours of the tabs not on screen up to date, from their
    /// accounts' latest counts, as their pages would.
    fn refresh_pills(&mut self) {
        for page in self.tabs.pages_mut() {
            page.account_mut().catch_up();
        }
        let listed = self.listed();
        let several = listed.len() > 1;
        let pills: Vec<(usize, Option<String>, String)> = self
            .tabs
            .parked()
            .filter_map(|(index, parked)| {
                let (account, route) = match parked {
                    Parked::Page(page) => (page.account(), page.route()),
                    Parked::Route(route) => (self.account_of(route.account_key())?, route.clone()),
                    Parked::SignIn | Parked::Screen(_) => return None,
                };
                let who = if several { route.email.as_str() } else { "Exo" };
                let color = crate::accounts::color_name(
                    &route.email,
                    listed
                        .iter()
                        .find(|account| account.key() == route.account_key()),
                )
                .to_owned();
                Some((index, tabs::parked_title(account, &route, who), color))
            })
            .collect();
        for (index, title, color) in pills {
            let Some(pill) = self.tabs.pill_mut(index) else {
                continue;
            };
            if let Some(title) = title {
                pill.title = title;
            }
            pill.login_screen = false;
            pill.account_color = Some(color);
        }
    }

    /// Asks the provider for the profile photo of the account on screen each time its mail starts:
    /// at launch, on switching and after a sign-in.
    fn refresh_picture(&mut self) {
        let (Screen::Mail(mail), Some(sign_in)) = (&self.screen, &mut self.sign_in) else {
            return;
        };
        let key = mail.account().key();
        let loader = mail.account().loader();
        let Some((_, tokens)) = self.grants.iter().find(|(open, _)| open == key) else {
            return;
        };
        if let Ok(auth) = sign_in.auth() {
            self.pictures.refresh(auth, key, tokens.clone(), loader);
        }
    }
}

impl eframe::App for App {
    /// What goes on whatever state the window is in, hidden or minimized too: the window's
    /// closing and coming back, how often each account syncs, and the Dock badge.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.share_recording_sources();
        // Something kept panicking (`recovery`), so the crash dialog shows, then Exo quits.
        if let Some(gave_up) = recovery::gave_up() {
            match &self.desktop {
                Some(desktop) => desktop.crashed_repeatedly(gave_up),
                None => log::error!(
                    "not quitting after repeated panics: Exo isn't running as a Mac app"
                ),
            }
        }
        let mut mail = match &mut self.screen {
            Screen::Mail(mail) => Some(mail),
            Screen::LogIn(_) | Screen::SignedOut(_) | Screen::Unopened(_) => None,
        };
        let last_tab = self.tabs.len() == 1;
        let hidden = self.desktop.as_mut().is_some_and(|desktop| {
            let hid = desktop.logic(ctx, last_tab);
            desktop.set_badge(
                &mail
                    .as_ref()
                    .and_then(|mail| mail.badge())
                    .unwrap_or_default(),
            );
            // Drafts save a second after their last change, on a frame, and a hidden window has no
            // frames, so what was typed just before closing is saved now.
            if let Some(mail) = mail.as_mut().filter(|_| hid) {
                mail.save_drafts();
            }
            desktop.is_hidden()
        });
        let (away, focused) = ctx.input(|input| {
            let minimized = input.viewport().minimized == Some(true);
            (hidden || minimized, input.focused)
        });
        // A film playing in an event's details stops as the window goes: no frame will draw to
        // take its player away.
        #[cfg(target_os = "macos")]
        crate::recording::macos::player::window_away(away);
        let presence = if away {
            Presence::Background
        } else if focused {
            Presence::Focused
        } else {
            Presence::Visible
        };
        if let Some(mail) = mail {
            mail.account().set_presence(presence);
        }
        // The updater's check shows its alerts in the mail on screen, else asks with dialogs.
        if let Some(updates) = &self.updates {
            updates.set_alerts_shown(matches!(self.screen, Screen::Mail(_)) && !hidden);
        }
        // The first frame has drawn, so the update that relaunched Exo stays.
        if ctx.cumulative_frame_nr() > 0
            && let Some(receipt) = self.receipt.take()
        {
            std::thread::spawn(move || {
                if let Err(error) = receipt.acknowledge() {
                    log::warn!("finishing the update: {error:#}");
                }
            });
        }
        // An account that another tab shows syncs as a hidden window's account does, with its tab's
        // page connected to its background. The others sync at the pace of an account no tab shows,
        // whatever the window does.
        for account in self.off_screen() {
            account.set_presence(if self.tabs.shows(account.key()) {
                Presence::Background
            } else {
                Presence::OffScreen
            });
        }
        let on_screen = self.mail().map(Mail::route);
        if let Some(file) = &mut self.tabs_file {
            file.save(&self.tabs, on_screen.as_ref());
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let mut frames = std::mem::take(&mut self.frames);
        frames.draw(&ctx, || self.frame(ui));
        self.frames = frames;
    }

    /// The menu items' keystrokes and macOS's inserted text, for whatever has the keyboard.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if let Some(desktop) = &mut self.desktop {
            desktop.input(ctx, raw_input);
        }
    }
}

/// What launch opens.
struct Launch {
    screen: Screen,
    /// The grants of the accounts it opened.
    grants: Vec<(String, Tokens)>,
    background: Vec<Away>,
}

impl Launch {
    /// `screen`, with no account open off it.
    fn screen(screen: Screen) -> Self {
        Self {
            screen,
            grants: Vec::new(),
            background: Vec::new(),
        }
    }
}

/// What sign-in opens with: every account still signed in, with the default account's mail on
/// screen and the others open off it. Every grant is read before any store opens, the default's
/// first, so the Keychain's prompts (one per account while Exo is signed ad hoc) come together. On
/// screen instead: "Almost there…" when the Keychain withholds the default's grant, "Sorry!" when
/// its store can't be opened, or the sign-in screen when there's no account signed in or no OAuth
/// client to sign in with. Another account whose grant or store can't be had stays closed, to show
/// the same when it's switched to.
fn launch(
    sign_in: &mut SignIn,
    ctx: &egui::Context,
    assets: &Path,
    clock: &Clock,
) -> Result<Launch, LaunchError> {
    // The window stays hidden until the first frame paints (eframe), so waiting for the photo
    // here opens it with the photo already there.
    let log_in_screen = |footer| {
        let mut screen = LogIn::new(ctx, &assets.join("images"), footer);
        screen.wait();
        Launch::screen(Screen::LogIn(screen))
    };
    let auth = match sign_in.auth() {
        Ok(auth) => auth.clone(),
        Err(
            error @ (exo_auth::Error::MissingClient { .. } | exo_auth::Error::InvalidClient { .. }),
        ) => {
            log::warn!("{error}");
            return Ok(log_in_screen(log_in::footer(&error)));
        }
        Err(error) => return Err(error.into()),
    };
    let Some(first) = auth.default_account() else {
        return Ok(log_in_screen(None));
    };
    let first_key = first.key();
    // Every grant before any store, so the Keychain asks for them all at once, without reading
    // any grant twice.
    let first_grant = auth.tokens(&first_key);
    let others: Vec<(String, exo_auth::Tokens)> = auth
        .accounts()
        .into_iter()
        .filter(|account| !account.signed_out && account.key() != first_key)
        .filter_map(|account| {
            let key = account.key();
            match auth.tokens(&key) {
                Ok(tokens) => Some((key, tokens)),
                Err(error) => {
                    log::warn!("reading an account's grant: {error}");
                    None
                }
            }
        })
        .collect();
    let mut grants = Vec::new();
    let screen = match first_grant.map_err(MailError::from).and_then(|tokens| {
        let account = sign_in.open_mail_with_tokens(&first_key, tokens.clone(), ctx)?;
        Ok((account, tokens))
    }) {
        Ok((account, tokens)) => {
            grants.push((first_key, tokens));
            Screen::Mail(Box::new(Mail::new(ctx, assets, account, clock.clone())))
        }
        // The Keychain won't hand over the grant (say, the user clicked Deny). As with a grant
        // refused by its provider, the account signs in again, which writes the Keychain item
        // afresh.
        Err(MailError::Auth(error @ exo_auth::Error::Secrets(_))) => {
            log::warn!("reading an account's grant: {error}");
            Screen::SignedOut(SignedOut::new(
                ctx,
                &assets.join("images"),
                &clock.now(),
                first_key,
                first.email,
                first.provider,
            ))
        }
        // Its store can't be opened, so a teardown says why in place of its mail.
        Err(MailError::Open(error)) => {
            log::error!("opening an account: {error}");
            let reason = Reason::of(&error);
            Screen::Unopened(Unopened::new(ctx, &clock.now(), first_key, reason))
        }
        Err(error) => return Err(error.into()),
    };
    let mut background = Vec::new();
    for (key, tokens) in others {
        match sign_in.open_mail_with_tokens(&key, tokens.clone(), ctx) {
            Ok(account) => {
                background.push(Away::opened(account, clock));
                grants.push((key, tokens));
            }
            Err(error) => log::error!("opening an account: {error}"),
        }
    }
    Ok(Launch {
        screen,
        grants,
        background,
    })
}

/// Deletes `key`'s attachment previews, kept parts and contact photos, which are caches like
/// the mail in its store.
fn remove_previews(key: &str) {
    let previews = crate::attachment_files::default_cache(key);
    let caches = std::iter::once(previews)
        .chain(crate::account::parts_cache(key))
        .chain(crate::account::photos_cache(key));
    for cache in caches {
        if let Err(error) = std::fs::remove_dir_all(&cache)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::error!("deleting an account's attachment cache: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::account::{Account, Credentials};

    #[test]
    fn evicting_twenty_first_tab_keeps_sole_account_in_background() {
        let ctx = egui::Context::default();
        exo_ui::install(&ctx).expect("fonts");
        let root = std::env::temp_dir().join(format!(
            "exo-app-tab-evict-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let endpoints =
            gmail::Endpoints::mock(&"http://127.0.0.1:9/".parse().expect("mock origin"));
        let tokens = Arc::new(gmail::StaticToken("dev".into()));
        let open = |name: &str, email: &str| {
            Account::open(
                &root.join(name),
                Credentials::Gmail {
                    email: email.into(),
                    endpoints: endpoints.clone(),
                    tokens: tokens.clone(),
                },
                ctx.clone(),
            )
            .expect("opens")
        };
        let maya = open("maya", "maya@brightmoor.co");
        let sam = open("sam", "sam@brightmoor.co");
        let assets = crate::assets_dir();
        let clock = Clock::system();
        let maya_page = Box::new(Mail::new(&ctx, &assets, maya, clock.clone()));
        let sam_page = Box::new(Mail::new(&ctx, &assets, sam, clock.clone()));

        let mut app = App {
            screen: Screen::Mail(maya_page),
            sign_in: None,
            grants: Vec::new(),
            background: Vec::new(),
            assets,
            clock,
            desktop: None,
            notifier: None,
            frames: Frames::default(),
            quit_warning: None,
            ai: None,
            pictures: ProfilePictures::new(&ctx),
            zoom: Zoom::default(),
            tabs: Tabs::default(),
            tabs_file: None,
            kept_week: None,
            updates: None,
            receipt: None,
        };
        app.tabs.shown(chrome::Pill {
            title: "Inbox - maya@brightmoor.co".into(),
            email: Some("maya@brightmoor.co".into()),
            ..chrome::Pill::default()
        });
        // Tab 1 is Sam's sole tab, parked with its live Mail page; tabs 2..20 are sign-in tabs.
        let _ = app.tabs.push(
            chrome::Pill {
                title: "Inbox - sam@brightmoor.co".into(),
                email: Some("sam@brightmoor.co".into()),
                ..chrome::Pill::default()
            },
            Parked::Page(sam_page),
        );
        for _ in 2..20 {
            let _ = app.tabs.push(
                chrome::Pill {
                    title: "Exo".into(),
                    login_screen: true,
                    ..chrome::Pill::default()
                },
                Parked::SignIn,
            );
        }
        assert!(app.background.is_empty());
        assert!(app.account_of("sam@brightmoor.co").is_some());

        // With tab 0 active, opening a 21st tab evicts neighbour tab 1 (Sam's sole tab).
        app.open_tab(&ctx, Parked::SignIn);

        assert!(
            !app.tabs.shows("sam@brightmoor.co"),
            "Sam's tab was evicted at the 20-tab limit"
        );
        assert!(
            app.background
                .iter()
                .any(|away| away.account().email() == "sam@brightmoor.co"),
            "Sam's sole page moved to background instead of dropping its Account runtime"
        );

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }
}
