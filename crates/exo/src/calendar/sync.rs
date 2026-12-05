//! The calendar's data off the UI thread: a task on the account's runtime lists the user's
//! calendars, reads the events of the days on screen from the store, fetches those days from
//! Google Calendar or Microsoft Graph, sends the changes made to events, and publishes what it
//! has for the UI to read each frame.
//!
//! Exo has no server for Calendar to push changes through, so it polls. It reads the days on
//! screen every minute while the window is focused and every five minutes otherwise, and the
//! calendar lists every ten, for the mail account and the calendar accounts signed in. A calendar
//! with nothing on those days is read every fifteen minutes instead ([`QUIET`]).
//!
//! Calendars are fetched off the task, a few at a time ([`FETCHES`]), and each answer comes back
//! to it as a request. So the task goes on answering meanwhile: other days show what the store
//! has at once, and a guest's calendar doesn't wait for an account's many calendars.
//!
//! Changes go into the store's calendar queue ([`CalendarChange`]), which shows them on the
//! calendar at once, keeps them across a quit and sends them once the connection allows. New
//! events, edits and deletions are held ten seconds first, so Undo can take one back before anyone
//! hears of it. Undo also takes back a change still waiting for the connection. After a panic the
//! task runs again (`recovery`), and finds its queue as it was.
//!
//! The task also keeps the cache of colleagues' calendars (`settings.calendar.cache`): on the
//! schedule's days and hours, at its frequency, it reads each listed person's events over the
//! next week's weekdays into the store, and it forgets whomever the list drops. It looks at the
//! clock at least every minute, so a Mac that wakes past a refresh refreshes then.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ops::Range,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use exo_store::{
    AccountCalendar, CachedGuest, CalendarCache, CalendarChange, CalendarEvent, CalendarOutcome,
    CalendarRemote, Connection, InviteLinks, Outage, Recurrence, Refusal, RsvpStatus, Store,
    StoredEvent,
};
use futures::{FutureExt, StreamExt};
use jiff::{SignedDuration, Timestamp, civil::Date, tz::TimeZone};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};

use crate::Clock;
use crate::account::{Loader, Presence, Repaint};
use crate::calendar::cache;
use crate::recovery::{self, Restarts};

/// How long fetched days stay fresh before they're fetched again.
const FOCUSED: Duration = Duration::from_secs(60);
const UNFOCUSED: Duration = Duration::from_secs(300);
/// How long the calendar list stays fresh.
const LIST_FRESH: Duration = Duration::from_secs(600);
/// How soon to try again when the calendar provider can't be reached.
const RETRY: Duration = Duration::from_secs(15);
/// How long a change waits for Undo before it's sent.
const HOLD: SignedDuration = SignedDuration::from_secs(10);
/// How often the cache of colleagues' calendars looks at the clock, at most.
const CACHE_CHECK: Duration = Duration::from_secs(60);
/// How many colleagues' calendars a refresh of the cache reads at a time.
const CACHE_READS: usize = 4;
/// How many of my calendars are fetched at a time.
const FETCHES: usize = 4;
/// How long the fetched days of a calendar with nothing on them stay fresh, when that's longer
/// than [`FOCUSED`] or [`UNFOCUSED`] says. An account can sync hundreds of calendars it took over
/// from colleagues, nearly all of them empty.
const QUIET: Duration = Duration::from_secs(900);
/// While calendars come in, the events on screen are read again this often at most.
const READ_EVERY: Duration = Duration::from_millis(250);

/// Days of events, from some calendars, in a time zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    /// The days.
    pub days: Range<Date>,
    /// Calendars whose events show.
    pub shown: Vec<String>,
    /// Calendars whose events are fetched (a superset of `shown`).
    pub synced: Vec<String>,
    /// Where days start and end.
    pub tz: TimeZone,
}

/// What the calendar has, as the task last read it.
#[derive(Clone, Debug, Default)]
pub struct Data {
    /// The calendars of every calendar account read, each once with the account it's read
    /// through, once they're listed (the store's copy, then Google's).
    pub calendars: Option<Vec<AccountCalendar>>,
    /// Calendar accounts just signed in whose list hasn't come yet.
    pub loading_accounts: BTreeSet<String>,
    /// The window `events` hold, once read.
    pub window: Option<Window>,
    /// The shown calendars' events in the window, with the changes still queued for Calendar.
    pub events: Vec<StoredEvent>,
    /// The `.ics` of the last thread asked about that has an invite, by thread.
    pub invite: Option<(String, Vec<u8>)>,
    /// A new window's events are being fetched. What the store has of them shows meanwhile.
    pub loading: bool,
    /// Free/busy as last asked for (my shown calendars, for Find Time): each calendar's busy
    /// spans, or `None` when Calendar won't say, and the time it covers.
    pub busy: BTreeMap<String, Option<Vec<(Timestamp, Timestamp)>>>,
    pub busy_range: Option<(Timestamp, Timestamp)>,
    /// Series' recurrence rules, by `{calendar}/{series}`, as asked for this session.
    pub series: BTreeMap<String, Option<Recurrence>>,
    /// Guests' calendars as last read, by address.
    pub guests: BTreeMap<String, GuestCalendar>,
    /// When each listed colleague's calendar was last cached, for those cached (Calendar
    /// Settings shows it).
    pub cache_synced: BTreeMap<String, Timestamp>,
    /// Listed colleagues whose calendars a refresh of the cache is reading now.
    pub cache_syncing: BTreeSet<String>,
}

/// A guest's calendar as last read.
#[derive(Clone, Debug)]
pub struct GuestCalendar {
    /// The time it was last asked for.
    pub range: (Timestamp, Timestamp),
    /// Being read. What it had before stays meanwhile.
    pub loading: bool,
    pub events: GuestEvents,
}

/// What Calendar said about a guest's calendar.
#[derive(Clone, Debug)]
pub enum GuestEvents {
    /// Nothing yet.
    Pending,
    /// Their events (instances) over the range.
    Shown(Vec<CalendarEvent>),
    /// Calendar won't show them.
    Hidden,
    /// Calendar couldn't be reached. It's asked again once the connection is back.
    Failed,
    /// A cached colleague's events (the cache's window only), shown until Calendar answers: while
    /// the latest loads, or when it couldn't be reached, which counts as [`GuestEvents::Failed`]
    /// otherwise (asked again once the connection is back).
    Stale(Vec<CalendarEvent>),
}

impl GuestEvents {
    /// The events to draw: Calendar's, or a cached copy's.
    pub fn events(&self) -> Option<&[CalendarEvent]> {
        match self {
            GuestEvents::Shown(events) | GuestEvents::Stale(events) => Some(events),
            GuestEvents::Pending | GuestEvents::Hidden | GuestEvents::Failed => None,
        }
    }
}

/// A change Calendar refused, so the calendar went back to how it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// An answer to an event.
    Respond,
    /// Answer `status` to the invite with this UID, from conversation `thread`, refused for
    /// `refusal`. `links` are the invitation mail's for a sender Calendar doesn't know.
    RespondToInvite {
        uid: String,
        thread: Option<String>,
        status: RsvpStatus,
        refusal: Refusal,
        links: Option<InviteLinks>,
    },
    /// A new event, queued under `token`.
    Create {
        token: u64,
        calendar: String,
        event: Box<CalendarEvent>,
    },
    /// An edit.
    Edit,
    /// A deletion.
    Delete,
}

impl Failure {
    /// What it means for the UI that Calendar refused `change`, queued under `token`, for
    /// `refusal`.
    fn of(token: u64, change: CalendarChange, refusal: Refusal) -> Self {
        match change {
            CalendarChange::Create { calendar, event } => Self::Create {
                token,
                calendar,
                event: Box::new(event),
            },
            CalendarChange::Edit { .. } | CalendarChange::Split { .. } => Self::Edit,
            CalendarChange::Delete { .. } | CalendarChange::Truncate { .. } => Self::Delete,
            CalendarChange::Respond { .. } => Self::Respond,
            CalendarChange::RespondToInvite {
                invite,
                thread,
                status,
                links,
                ..
            } => Self::RespondToInvite {
                uid: invite.ical_uid.unwrap_or_default(),
                thread,
                status,
                refusal,
                links,
            },
        }
    }
}

enum Request {
    Show(Window),
    /// Queue `change` under `token`, held for Undo first when `held`.
    Queue {
        token: u64,
        change: Box<CalendarChange>,
        held: bool,
    },
    /// Take back the change queued under this token.
    Undo(u64),
    /// Read these calendars' free/busy over this time.
    Busy(Vec<String>, Timestamp, Timestamp),
    /// Send every queued change now, held ones too, then say so (quitting).
    SendNow(oneshot::Sender<()>),
    /// Read this thread's invite.
    Invite(String),
    /// The calendar accounts read changed, so list them again, with `added` (just signed in)
    /// first.
    Accounts {
        added: Option<String>,
    },
    /// Stop reading calendar account `email` (signed out), forgetting its list when `removed`.
    Forget {
        email: String,
        removed: bool,
    },
    /// Read this series' rule: its calendar and id.
    Series(String, String),
    /// Read these guests' calendars over this time.
    Guests(Vec<String>, Timestamp, Timestamp),
    /// From the task fetching it: a guest's calendar over a time, `None` when it couldn't be
    /// reached.
    GuestLoaded(
        String,
        (Timestamp, Timestamp),
        Option<Option<Vec<CalendarEvent>>>,
    ),
    /// From the task fetching it: `days` of `calendar`, asked of the provider at `started`.
    /// `came` says whether they were fetched, or is `None` when they weren't asked for, because
    /// other days were on screen by its turn.
    Fetched {
        calendar: String,
        days: Range<Date>,
        started: Instant,
        came: Option<bool>,
    },
    /// From a refresh of the cache of colleagues' calendars: one person's answer.
    CacheLoaded(Box<CacheAnswer>),
    /// Refresh this listed colleague's cached calendar now, whatever the schedule says.
    ResyncCache(String),
    /// From the task fetching it: a thread's invite, tagged with its request sequence number.
    InviteLoaded(u64, String, Option<Vec<u8>>),
    /// Panics the task, as a bug would.
    #[cfg(test)]
    Panic,
}

/// What Calendar said about one person in a refresh of the cache, and the window it was asked
/// about.
struct CacheAnswer {
    email: String,
    today: Date,
    tz: TimeZone,
    range: (Timestamp, Timestamp),
    /// Their events, `None` when Calendar won't show them, or why they couldn't be read.
    found: Result<Option<Vec<CalendarEvent>>, String>,
}

/// The changes of this session Undo can take back.
#[derive(Default)]
struct Tokens {
    /// Queued, and not going out right now.
    undoable: HashSet<u64>,
    /// Taken back, and not dropped from the queue yet.
    undone: HashSet<u64>,
}

/// What the UI and the task share, which outlives the task's runs.
struct Shared {
    data: watch::Sender<Arc<Data>>,
    busy: AtomicUsize,
    failures: Mutex<Vec<Failure>>,
    tokens: Mutex<Tokens>,
    /// The window on screen, as last asked for.
    window: Mutex<Option<Window>>,
    /// Series whose rule was asked for (`{calendar}/{series}`).
    series_asked: Mutex<HashSet<String>>,
    /// The time each guest's calendar was last asked for.
    guests_asked: Mutex<BTreeMap<String, (Timestamp, Timestamp)>>,
    /// The cache's settings, `None` until the app says them, and each nudge to look at them and
    /// the clock again.
    cache: watch::Sender<Option<CalendarCache>>,
    /// A nudge of `cache` is counted busy and not taken up by the task yet. While it's set, the
    /// busy count holds one for it, which the task takes over.
    cache_nudged: std::sync::atomic::AtomicBool,
}

impl Shared {
    fn tokens(&self) -> MutexGuard<'_, Tokens> {
        self.tokens.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The UI's handle on the calendar task.
pub struct CalendarSync {
    requests: mpsc::UnboundedSender<Request>,
    data: watch::Receiver<Arc<Data>>,
    shared: Arc<Shared>,
    /// Which calendar accounts the store reads is said here, at once.
    store: Store,
}

impl CalendarSync {
    /// Starts the task on the current runtime, and again after a panic as `restarts` says,
    /// fetching invites with `loader`. `repaint` asks for a frame when data arrives. The cache of
    /// colleagues' calendars goes by `clock`, once [`CalendarSync::set_cache`] says its settings.
    pub(crate) fn start(
        store: Store,
        loader: Loader,
        presence: watch::Receiver<Presence>,
        repaint: Repaint,
        restarts: &Arc<Restarts>,
        clock: Clock,
    ) -> Self {
        let (requests, receiver) = mpsc::unbounded_channel();
        let (sender, data) = watch::channel(Arc::new(Data::default()));
        let (cache, cache_receiver) = watch::channel(None);
        // The first run's opening counts as busy from now.
        let shared = Arc::new(Shared {
            data: sender,
            busy: AtomicUsize::new(1),
            failures: Mutex::default(),
            tokens: Mutex::default(),
            window: Mutex::default(),
            series_asked: Mutex::default(),
            guests_asked: Mutex::default(),
            cache,
            cache_nudged: std::sync::atomic::AtomicBool::new(false),
        });
        let receiver = Arc::new(tokio::sync::Mutex::new(receiver));
        let mut resumed = false;
        let handle = store.clone();
        recovery::spawn(restarts, {
            let (requests, shared) = (requests.clone(), shared.clone());
            let restarts = restarts.clone();
            move || {
                if std::mem::replace(&mut resumed, true) {
                    shared.busy.fetch_add(1, Ordering::SeqCst);
                }
                let task = Task {
                    store: store.clone(),
                    loader: loader.clone(),
                    requests: requests.clone(),
                    presence: presence.clone(),
                    connection: store.connection(),
                    repaint: repaint.clone(),
                    shared: shared.clone(),
                    window: None,
                    fetched: Vec::new(),
                    in_flight: HashSet::new(),
                    fetches: Arc::new(Semaphore::new(FETCHES)),
                    restarts: restarts.clone(),
                    read_due: false,
                    quiet: HashSet::new(),
                    read_at: None,
                    loading: false,
                    first_loads: HashSet::new(),
                    failed_at: HashMap::new(),
                    sent_at: HashMap::new(),
                    listed: None,
                    retry_at: None,
                    invite: LatestInvite::default(),
                    clock: clock.clone(),
                    cache: cache_receiver.clone(),
                    cache_last: None,
                    cache_covered: BTreeSet::new(),
                    cache_reading: 0,
                    cache_in_flight: BTreeSet::new(),
                    cache_check_at: tokio::time::Instant::now() + CACHE_CHECK,
                };
                task.run(receiver.clone(), resumed)
            }
        });
        Self {
            requests,
            data,
            shared,
            store: handle,
        }
    }

    /// Queues `change`, shown on the calendar at once and sent once Undo's hold is over.
    /// Returns its token, for [`CalendarSync::undo`].
    pub fn hold(&self, change: CalendarChange) -> u64 {
        let token = token();
        self.shared.tokens().undoable.insert(token);
        self.post(Request::Queue {
            token,
            change: Box::new(change),
            held: true,
        });
        token
    }

    /// Queues `change` to go at once, shown on the calendar meanwhile, with no Undo.
    pub fn queue(&self, change: CalendarChange) {
        self.post(Request::Queue {
            token: token(),
            change: Box::new(change),
            held: false,
        });
    }

    /// Takes back the change `token`. Returns whether it hadn't gone yet.
    pub fn undo(&self, token: u64) -> bool {
        let mut tokens = self.shared.tokens();
        if !tokens.undoable.remove(&token) {
            return false;
        }
        tokens.undone.insert(token);
        drop(tokens);
        self.post(Request::Undo(token));
        true
    }

    /// How many of this session's changes Undo could still take back: held, or waiting for the
    /// connection.
    pub fn held(&self) -> usize {
        self.shared.tokens().undoable.len()
    }

    /// Sends the queued changes now, held ones too, waiting at most `grace` (Exo is quitting).
    pub async fn send_now(&self, grace: Duration) {
        let (done, wait) = oneshot::channel();
        self.post(Request::SendNow(done));
        let _ = tokio::time::timeout(grace, wait).await;
    }

    /// What the calendar has now.
    pub fn data(&self) -> Arc<Data> {
        self.data.borrow().clone()
    }

    /// Reads (and keeps fresh) `window`'s events from now on.
    pub fn show(&self, window: Window) {
        *self
            .shared
            .window
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(window.clone());
        self.post(Request::Show(window));
    }

    /// Reads `calendars`' free/busy from `from` to `to` into the data.
    pub fn busy(&self, calendars: Vec<String>, from: Timestamp, to: Timestamp) {
        self.post(Request::Busy(calendars, from, to));
    }

    /// Reads `guests`' calendars from `from` to `to` into the data, each unless it was asked for
    /// over that time already.
    pub fn load_guests(&self, guests: &[String], from: Timestamp, to: Timestamp) {
        let mut asked = self
            .shared
            .guests_asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let wanted: Vec<String> = guests
            .iter()
            .filter(|email| {
                !asked
                    .get(*email)
                    .is_some_and(|(start, end)| *start <= from && *end >= to)
            })
            .cloned()
            .collect();
        if wanted.is_empty() {
            return;
        }
        for email in &wanted {
            asked.insert(email.clone(), (from, to));
        }
        drop(asked);
        self.post(Request::Guests(wanted, from, to));
    }

    /// The changes Calendar refused since the last call.
    pub fn failures(&self) -> Vec<Failure> {
        std::mem::take(
            &mut *self
                .shared
                .failures
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Reads series `id`'s rule on `calendar` into the data (`series`), once a session.
    pub fn load_series(&self, calendar: &str, id: &str) {
        let key = format!("{calendar}/{id}");
        if self
            .shared
            .series_asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key)
        {
            self.post(Request::Series(calendar.to_owned(), id.to_owned()));
        }
    }

    /// Reads the invite of thread `id` into the data, if it carries one.
    pub fn load_invite(&self, id: &str) {
        self.post(Request::Invite(id.to_owned()));
    }

    /// Reads calendar account `account_key`'s calendars with `remote` from now on, because it
    /// signed in (`added`), which shows `Loading calendars` until its list comes, or the account
    /// opened.
    pub fn read_account(&self, account_key: &str, remote: CalendarRemote, added: bool) {
        self.store.add_calendar_account(account_key, remote);
        if added {
            self.shared.data.send_modify(|data| {
                Arc::make_mut(data)
                    .loading_accounts
                    .insert(account_key.to_owned());
            });
        }
        self.post(Request::Accounts {
            added: added.then(|| account_key.to_owned()),
        });
    }

    /// Stops reading calendar account `email`, because Google signed it out or it was `removed`.
    /// Removing it forgets its list and the events only it had.
    pub fn forget_account(&self, email: &str, removed: bool) {
        self.post(Request::Forget {
            email: email.to_owned(),
            removed,
        });
    }

    /// Keeps the cache of colleagues' calendars by `cache` from now on: the app's settings, once
    /// at start and whenever they change. Whomever it no longer lists is forgotten at once.
    pub fn set_cache(&self, cache: CalendarCache) {
        self.nudge_cache(|current| *current = Some(cache));
    }

    /// Refreshes `email`'s cached calendar now, outside the schedule too (Calendar Settings'
    /// re-sync). They show as syncing at once, however long the task takes to get to it, until
    /// their answer lands, or the task finds nothing to do (they aren't listed, or Calendar
    /// can't be reached).
    pub fn resync_cache(&self, email: &str) {
        let email = email.to_lowercase();
        self.shared.data.send_modify(|data| {
            Arc::make_mut(data).cache_syncing.insert(email.clone());
        });
        self.post(Request::ResyncCache(email));
    }

    /// Has the cache of colleagues' calendars look at the clock now, for when the minute changed,
    /// maybe by more than the task slept (a Mac asleep).
    pub fn check_cache(&self) {
        self.nudge_cache(|_| {});
    }

    /// Changes the cache's settings by `change` and wakes the task to look at them, counted busy
    /// until it has.
    fn nudge_cache(&self, change: impl FnOnce(&mut Option<CalendarCache>)) {
        // Counted before the task can see the nudge, so it always finds the count to take over.
        if !self.shared.cache_nudged.swap(true, Ordering::SeqCst) {
            self.shared.busy.fetch_add(1, Ordering::SeqCst);
        }
        self.shared.cache.send_modify(change);
    }

    fn post(&self, request: Request) {
        self.shared.busy.fetch_add(1, Ordering::SeqCst);
        if self.requests.send(request).is_err() {
            self.shared.busy.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Nothing is being read or fetched.
    pub fn is_idle(&self) -> bool {
        self.shared.busy.load(Ordering::SeqCst) == 0
    }
}

/// A token for a change. It's random, so this session's tokens never meet one an earlier session
/// queued.
fn token() -> u64 {
    // SQLite's integers are signed.
    getrandom::u64().unwrap_or_else(|_| Timestamp::now().as_nanosecond().unsigned_abs() as u64) >> 1
}

/// Tracks the latest invite request so out-of-order completions are ignored.
#[derive(Default)]
struct LatestInvite {
    seq: u64,
    thread: Option<String>,
}

impl LatestInvite {
    fn start(&mut self, thread: &str) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.thread = Some(thread.to_owned());
        self.seq
    }

    fn matches(&self, seq: u64, thread: &str) -> bool {
        self.seq == seq && self.thread.as_deref() == Some(thread)
    }
}

/// Applies an invite fetch completion if it still matches the latest requested thread/sequence.
fn apply_invite_loaded(
    latest: &LatestInvite,
    sender: &watch::Sender<Arc<Data>>,
    seq: u64,
    thread: String,
    ics: Option<Vec<u8>>,
) -> bool {
    if !latest.matches(seq, &thread) {
        return false;
    }
    let mut data = Data::clone(&sender.borrow());
    data.invite = ics.map(|ics| (thread, ics));
    sender.send_replace(Arc::new(data));
    true
}

struct Task {
    store: Store,
    loader: Loader,
    /// The task's own requests, for invites fetched off the task.
    requests: mpsc::UnboundedSender<Request>,
    presence: watch::Receiver<Presence>,
    /// The connection, whose return sends what's queued.
    connection: watch::Receiver<Connection>,
    repaint: Repaint,
    shared: Arc<Shared>,
    /// The window on screen.
    window: Option<Window>,
    /// Calendar and days fetched, and when.
    fetched: Vec<(String, Range<Date>, Instant)>,
    /// Calendar and days being fetched off the task.
    in_flight: HashSet<(String, Range<Date>)>,
    /// Lets [`FETCHES`] fetches run at a time.
    fetches: Arc<Semaphore>,
    /// Stops the fetches with the account's loops, before its store goes.
    restarts: Arc<Restarts>,
    /// A shown calendar came since the events on screen were last read.
    read_due: bool,
    /// The synced calendars with nothing on the window's days, as last looked ([`QUIET`]).
    quiet: HashSet<String>,
    /// When the events on screen were last read because a calendar came.
    read_at: Option<Instant>,
    /// The window's days are being fetched for the first time ([`Task::first_loads`]).
    loading: bool,
    /// The days whose first fetch is under way, on screen or not.
    first_loads: HashSet<Range<Date>>,
    /// When each calendar's fetch last failed. It isn't asked again for [`RETRY`].
    failed_at: HashMap<String, Instant>,
    /// When a change was last sent to each calendar. A fetch asked before that may have missed
    /// it.
    sent_at: HashMap<String, Instant>,
    /// When the calendar list was last fetched.
    listed: Option<Instant>,
    /// When the next queued change is due, once its hold or its backoff is over.
    retry_at: Option<Timestamp>,
    /// The latest invite request, so stale fetches don't overwrite newer ones.
    invite: LatestInvite,
    /// The app's clock, which the cache's schedule goes by.
    clock: Clock,
    /// The cache's settings, once the app has said them.
    cache: watch::Receiver<Option<CalendarCache>>,
    /// When the cache was last refreshed, once known: at first, the oldest of the listed people's
    /// cached copies (`None` while someone listed has none).
    cache_last: Option<Option<Timestamp>>,
    /// The people `cache_last` covers. Anyone listed since is read at the next look inside the
    /// schedule.
    cache_covered: BTreeSet<String>,
    /// How many answers of the refresh under way haven't been handled yet. No refresh starts
    /// until they have.
    cache_reading: usize,
    /// Whose calendars the cache is reading now.
    cache_in_flight: BTreeSet<String>,
    /// When the cache next looks at the clock unprompted. A deadline, so that the task's other
    /// wakes don't put it off.
    cache_check_at: tokio::time::Instant,
}

/// Counts as busy until dropped.
struct Busy(Arc<Shared>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Task {
    /// Handles requests until the UI's handle is gone. A run after a panic (`resumed`) takes up
    /// the window on screen again; every run sends what's queued.
    async fn run(
        mut self,
        requests: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Request>>>,
        resumed: bool,
    ) {
        let mut requests = requests.lock().await;
        // `start`, or the restart, counted this.
        {
            let _busy = Busy(self.shared.clone());
            match self.store.calendars().await {
                Ok(stored) if !stored.is_empty() => self.publish_calendars(stored),
                Ok(_) => {}
                Err(error) => log::error!("reading calendars: {error}"),
            }
            self.list().await;
            let window = self
                .shared
                .window
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if resumed && let Some(window) = window {
                self.window = Some(window);
                self.read().await;
                self.start_fetch(false);
            }
            self.flush(false).await;
        }
        let mut watching = true;
        let mut cache_watching = true;
        loop {
            let wait = self.next_poll();
            let retry = self.retry_at.map(|at| {
                Duration::try_from(at.duration_since(Timestamp::now())).unwrap_or_default()
            });
            tokio::select! {
                request = requests.recv() => {
                    let Some(request) = request else { return };
                    let _busy = Busy(self.shared.clone());
                    self.handle(request).await;
                }
                () = tokio::time::sleep(retry.unwrap_or_default()), if retry.is_some() => {
                    let _busy = self.busy();
                    self.flush(false).await;
                }
                changed = self.connection.changed(), if watching => match changed {
                    Ok(()) => {
                        let _busy = self.busy();
                        self.retry_guests();
                        self.flush(false).await;
                    }
                    Err(_) => watching = false,
                },
                changed = self.cache.changed(), if cache_watching => {
                    if changed.is_err() {
                        cache_watching = false;
                        continue;
                    }
                    let _busy = self.busy();
                    self.check_cache().await;
                }
                () = tokio::time::sleep_until(self.cache_check_at), if self.cache.borrow().is_some() => {
                    let _busy = self.busy();
                    self.check_cache().await;
                }
                () = tokio::time::sleep(wait) => {
                    let _busy = self.busy();
                    if self.listed.is_none_or(|at| at.elapsed() >= LIST_FRESH) {
                        self.list().await;
                    }
                    if !self.down() {
                        self.start_fetch(true);
                    }
                }
            }
        }
    }

    /// Forgets the cached calendars of people the cache doesn't list (everyone's, with the
    /// cache off), then, unless a refresh is still being read or Calendar can't be reached,
    /// refreshes everyone listed if it's time to, or, inside the schedule, whoever was listed
    /// since the last refresh.
    async fn check_cache(&mut self) {
        self.cache_check_at = tokio::time::Instant::now() + CACHE_CHECK;
        let settings = self.cache.borrow_and_update().clone();
        // The settings are taken up here, whichever wake brought them, so a nudge's busy count is
        // taken over here too. A nudge after this wakes the task again.
        let _nudge = self
            .shared
            .cache_nudged
            .swap(false, Ordering::SeqCst)
            .then(|| Busy(self.shared.clone()));
        let Some(settings) = settings else { return };
        let keep = if settings.enabled {
            settings.people.as_slice()
        } else {
            &[]
        };
        if let Err(error) = self.store.forget_cached_guests(keep).await {
            log::error!("forgetting colleagues' cached calendars: {error}");
        }
        self.note_listed(keep).await;
        if !settings.enabled || settings.people.is_empty() {
            // Switched on again, it starts from what's cached then.
            self.cache_last = None;
            self.cache_covered.clear();
            return;
        }
        // Someone taken off the list and put back is read again, as anyone newly listed is.
        self.cache_covered
            .retain(|email| settings.people.contains(email));
        // The last answer of the refresh being read looks again.
        if self.cache_reading > 0 {
            return;
        }
        let last = match self.cache_last {
            Some(last) => last,
            None => {
                let last = self.oldest_cached(&settings.people).await;
                self.cache_last = Some(last);
                self.cache_covered = settings.people.iter().cloned().collect();
                last
            }
        };
        if self.down() {
            return;
        }
        let now = self.clock.now();
        if cache::due(&settings, &now, last) {
            self.cache_last = Some(Some(now.timestamp()));
            self.cache_covered = settings.people.iter().cloned().collect();
            self.refresh_cache(settings.people.clone(), &now);
            return;
        }
        let added: Vec<String> = settings
            .people
            .iter()
            .filter(|email| !self.cache_covered.contains(*email))
            .cloned()
            .collect();
        if !added.is_empty() && cache::due(&settings, &now, None) {
            self.cache_covered.extend(added.iter().cloned());
            self.refresh_cache(added, &now);
        }
    }

    /// Keeps [`Data::cache_synced`] to `keep`, the people listed: whoever isn't any more is
    /// dropped, and whoever is but isn't there yet is looked up in the store.
    async fn note_listed(&self, keep: &[String]) {
        let (known, stale): (Vec<String>, bool) = {
            let data = self.shared.data.borrow();
            let known = keep
                .iter()
                .filter(|email| data.cache_synced.contains_key(*email))
                .cloned()
                .collect();
            let stale = data.cache_synced.keys().any(|email| !keep.contains(email))
                || data.cache_syncing.iter().any(|email| !keep.contains(email));
            (known, stale)
        };
        let mut found = Vec::new();
        for email in keep.iter().filter(|email| !known.contains(email)) {
            match self.store.cached_guest(email).await {
                Ok(Some(cached)) => found.push((email.clone(), cached.fetched_at)),
                Ok(None) => {}
                Err(error) => log::error!("reading a colleague's cached calendar: {error}"),
            }
        }
        if !stale && found.is_empty() {
            return;
        }
        self.edit(|data| {
            data.cache_synced.retain(|email, _| keep.contains(email));
            data.cache_syncing.retain(|email| keep.contains(email));
            data.cache_synced.extend(found);
        });
    }

    /// Notes that `email`'s calendar was cached at `at`, or is no longer cached (`None`).
    fn note_cached(&self, email: &str, at: Option<Timestamp>) {
        self.edit(|data| match at {
            Some(at) => {
                data.cache_synced.insert(email.to_owned(), at);
            }
            None => {
                data.cache_synced.remove(email);
            }
        });
    }

    /// Changes the data the UI reads, and asks for a frame.
    fn edit(&self, change: impl FnOnce(&mut Data)) {
        self.shared
            .data
            .send_modify(|data| change(Arc::make_mut(data)));
        self.repaint.request();
    }

    /// When the least recently cached of `people` was cached, or `None` when one of them isn't.
    async fn oldest_cached(&self, people: &[String]) -> Option<Timestamp> {
        let mut oldest: Option<Timestamp> = None;
        for email in people {
            match self.store.cached_guest(email).await {
                Ok(Some(cached)) => {
                    oldest = Some(oldest.map_or(cached.fetched_at, |at| at.min(cached.fetched_at)));
                }
                Ok(None) => return None,
                Err(error) => {
                    log::error!("reading a colleague's cached calendar: {error}");
                    return None;
                }
            }
        }
        oldest
    }

    /// Reads `people`'s calendars over the cache's window from `now` off the task, a few at a
    /// time. Each answer comes back as a request ([`Task::cache_answer`]), counted busy until it's
    /// handled, so the task answers others meanwhile.
    fn refresh_cache(&mut self, people: Vec<String>, now: &jiff::Zoned) {
        let (today, tz) = (now.date(), now.time_zone().clone());
        let (from, to) = cache::window_range(today, &tz);
        self.cache_reading += people.len();
        self.shared.busy.fetch_add(people.len(), Ordering::SeqCst);
        self.cache_in_flight.extend(people.iter().cloned());
        self.edit(|data| data.cache_syncing.extend(people.iter().cloned()));
        let (store, requests, shared) = (
            self.store.clone(),
            self.requests.clone(),
            self.shared.clone(),
        );
        tokio::spawn(async move {
            let mut answers = futures::stream::iter(people)
                .map(|email| {
                    let store = store.clone();
                    async move {
                        let found = store.attendee_events(&email, from, to).await;
                        (email, found)
                    }
                })
                .buffer_unordered(CACHE_READS);
            while let Some((email, found)) = answers.next().await {
                let answer = CacheAnswer {
                    email,
                    today,
                    tz: tz.clone(),
                    range: (from, to),
                    found: found.map_err(|error| error.to_string()),
                };
                if requests
                    .send(Request::CacheLoaded(Box::new(answer)))
                    .is_err()
                {
                    shared.busy.fetch_sub(1, Ordering::SeqCst);
                }
            }
        });
    }

    /// Puts a refresh's answer for one person in the cache, unless they were taken off the list
    /// or the cache switched off meanwhile. Google's answer replaces what's cached, and a
    /// calendar Google no longer shows is forgotten. One that couldn't be read stays as it was
    /// until the next refresh.
    async fn cache_answer(&mut self, answer: CacheAnswer) {
        let CacheAnswer {
            email,
            today,
            tz,
            range: (from, to),
            found,
        } = answer;
        self.cache_in_flight.remove(&email);
        self.edit(|data| {
            data.cache_syncing.remove(&email);
        });
        let listed = self
            .cache
            .borrow()
            .as_ref()
            .is_some_and(|cache| cache.enabled && cache.people.contains(&email));
        if !listed {
            return;
        }
        let outcome = match found {
            Ok(Some(events)) => {
                let cached = CachedGuest {
                    fetched_at: self.clock.now().timestamp(),
                    from,
                    to,
                    events: cache::keep_window(events, today, &tz),
                };
                let outcome = self.store.cache_guest(&email, &cached).await;
                if outcome.is_ok() {
                    self.note_cached(&email, Some(cached.fetched_at));
                }
                outcome
            }
            Ok(None) => self.forget_cached(&email).await,
            Err(error) => {
                log::warn!("refreshing a colleague's cached calendar: {error}");
                Ok(())
            }
        };
        if let Err(error) = outcome {
            log::error!("caching a colleague's calendar: {error}");
        }
    }

    /// Forgets `email`'s cached calendar, keeping everyone else's.
    async fn forget_cached(&self, email: &str) -> exo_store::Result<()> {
        self.note_cached(email, None);
        let keep: Vec<String> = self
            .cache
            .borrow()
            .iter()
            .flat_map(|cache| cache.people.iter())
            .filter(|person| !person.eq_ignore_ascii_case(email))
            .cloned()
            .collect();
        self.store.forget_cached_guests(&keep).await
    }

    /// Whether the cache is on and lists `email`.
    fn caches(&self, email: &str) -> bool {
        self.cache.borrow().as_ref().is_some_and(|cache| {
            cache.enabled
                && cache
                    .people
                    .iter()
                    .any(|person| person.eq_ignore_ascii_case(email))
        })
    }

    /// `email`'s cached events, while the cache lists them.
    async fn cached_events(&self, email: &str) -> Option<Vec<CalendarEvent>> {
        if !self.caches(email) {
            return None;
        }
        match self.store.cached_guest(email).await {
            Ok(cached) => cached.map(|cached| cached.events),
            Err(error) => {
                log::error!("reading a colleague's cached calendar: {error}");
                None
            }
        }
    }

    /// Puts what a live read of a listed colleague's calendar over `range` found in the cache, as
    /// a refresh would: their events replace what's cached, and a calendar Google no longer shows
    /// is forgotten. A read that couldn't reach Google leaves the cache as it was, and so does one
    /// that doesn't cover the cache's whole window (Meet a week ahead), which the next refresh
    /// reads instead.
    async fn cache_live(
        &self,
        email: &str,
        range: (Timestamp, Timestamp),
        found: &Option<Option<Vec<CalendarEvent>>>,
    ) {
        if !self.caches(email) {
            return;
        }
        let outcome = match found {
            Some(Some(events)) => {
                let now = self.clock.now();
                let (today, tz) = (now.date(), now.time_zone().clone());
                let (from, to) = cache::window_range(today, &tz);
                if range.0 > from || range.1 < to {
                    return;
                }
                let cached = CachedGuest {
                    fetched_at: now.timestamp(),
                    from,
                    to,
                    events: cache::keep_window(events.clone(), today, &tz),
                };
                let outcome = self.store.cache_guest(email, &cached).await;
                if outcome.is_ok() {
                    self.note_cached(email, Some(cached.fetched_at));
                }
                outcome
            }
            Some(None) => self.forget_cached(email).await,
            None => Ok(()),
        };
        if let Err(error) = outcome {
            log::error!("caching a colleague's calendar: {error}");
        }
    }

    /// Counts the task as busy until the guard drops.
    fn busy(&self) -> Busy {
        self.shared.busy.fetch_add(1, Ordering::SeqCst);
        Busy(self.shared.clone())
    }

    async fn handle(&mut self, request: Request) {
        match request {
            Request::Show(window) => {
                let days = window.days.clone();
                self.window = Some(window);
                let before = self.in_flight.len();
                self.start_fetch(false);
                // Loading while the days are fetched for the first time: started now, or still
                // under way from when they were last on screen.
                if self.in_flight.len() > before {
                    self.first_loads.insert(days.clone());
                }
                self.loading = self.first_loads.contains(&days) && self.fetching();
                // What the store has shows at once, and what's fetched as it comes.
                self.note_quiet().await;
                self.read().await;
                self.set_loading(self.loading);
            }
            Request::Queue {
                token,
                change,
                held,
            } => {
                // Undo took it back before it was queued.
                if !self.shared.tokens().undone.remove(&token) {
                    let hold = held.then(|| Timestamp::now() + HOLD);
                    if let Err(error) = self.store.queue_calendar_change(token, *change, hold).await
                    {
                        log::error!("queueing a calendar change: {error}");
                    }
                    self.read().await;
                }
                self.flush(false).await;
            }
            Request::Undo(token) => {
                if let Err(error) = self.store.unqueue_calendar_change(token).await {
                    log::error!("taking back a calendar change: {error}");
                }
                self.shared.tokens().undone.remove(&token);
                self.read().await;
                self.flush(false).await;
            }
            Request::Busy(calendars, from, to) => {
                match self.store.free_busy(&calendars, from, to).await {
                    Ok(found) => {
                        let mut data = Data::clone(&self.shared.data.borrow());
                        data.busy = found
                            .into_iter()
                            .map(|(id, slots)| {
                                (
                                    id,
                                    slots.map(|slots| {
                                        slots.into_iter().map(|slot| slot.span()).collect()
                                    }),
                                )
                            })
                            .collect();
                        data.busy_range = Some((from, to));
                        self.shared.data.send_replace(Arc::new(data));
                        self.repaint.request();
                    }
                    Err(error) => log::warn!("reading free/busy: {error}"),
                }
            }
            Request::SendNow(done) => {
                self.flush(true).await;
                let _ = done.send(());
            }
            Request::Invite(thread) => {
                let seq = self.invite.start(&thread);
                self.load_invite(seq, thread).await;
            }
            Request::Accounts { added } => {
                if let Some(email) = &added {
                    self.list_account(email).await;
                    self.shared.data.send_modify(|data| {
                        Arc::make_mut(data).loading_accounts.remove(email);
                    });
                }
                self.list().await;
                self.start_fetch(false);
                self.flush(false).await;
            }
            Request::Forget { email, removed } => {
                if let Err(error) = self.store.remove_calendar_account(&email, removed).await {
                    log::error!("forgetting a calendar account's calendars: {error}");
                }
                match self.store.calendars().await {
                    Ok(calendars) => self.publish_calendars(calendars),
                    Err(error) => log::error!("reading calendars: {error}"),
                }
                self.read().await;
            }
            Request::Series(calendar, id) => {
                match self.store.series_recurrence(&calendar, &id).await {
                    Ok(rule) => {
                        let mut data = Data::clone(&self.shared.data.borrow());
                        data.series.insert(format!("{calendar}/{id}"), rule);
                        self.shared.data.send_replace(Arc::new(data));
                        self.repaint.request();
                    }
                    Err(error) => {
                        // Asked again next time the details open.
                        self.shared
                            .series_asked
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .remove(&format!("{calendar}/{id}"));
                        log::warn!("reading a series' rule: {error}");
                    }
                }
            }
            Request::Guests(guests, from, to) => self.load_guests(guests, (from, to)).await,
            Request::GuestLoaded(email, range, found) => {
                self.cache_live(&email, range, &found).await;
                // Google out of reach, a cached colleague's copy stands in, marked stale.
                let cached = match found {
                    None => self.cached_events(&email).await,
                    Some(_) => None,
                };
                let mut data = Data::clone(&self.shared.data.borrow());
                // A later ask's answer stands.
                if data
                    .guests
                    .get(&email)
                    .is_some_and(|calendar| calendar.range == range)
                {
                    let events = match found {
                        Some(Some(events)) => GuestEvents::Shown(events),
                        Some(None) => GuestEvents::Hidden,
                        None => cached.map_or(GuestEvents::Failed, GuestEvents::Stale),
                    };
                    data.guests.insert(
                        email,
                        GuestCalendar {
                            range,
                            loading: false,
                            events,
                        },
                    );
                    self.shared.data.send_replace(Arc::new(data));
                    self.repaint.request();
                }
            }
            Request::Fetched {
                calendar,
                days,
                started,
                came,
            } => self.take_fetched(calendar, days, started, came).await,
            Request::CacheLoaded(answer) => {
                self.cache_reading = self.cache_reading.saturating_sub(1);
                self.cache_answer(*answer).await;
                if self.cache_reading == 0 {
                    // Whoever was listed, or the time that passed, while it was read.
                    self.check_cache().await;
                }
            }
            Request::ResyncCache(email) => {
                if self.cache_in_flight.contains(&email) {
                    // Already being read; its answer ends the syncing.
                } else if self.caches(&email) && !self.down() {
                    let now = self.clock.now();
                    self.refresh_cache(vec![email], &now);
                } else {
                    self.edit(|data| {
                        data.cache_syncing.remove(&email);
                    });
                }
            }
            Request::InviteLoaded(seq, thread, ics) => {
                if apply_invite_loaded(&self.invite, &self.shared.data, seq, thread, ics) {
                    self.repaint.request();
                }
            }
            #[cfg(test)]
            Request::Panic => panic!("a test panic in the calendar's task"),
        }
    }

    /// How long the days on screen stay fresh.
    fn freshness(&self) -> Duration {
        if *self.presence.borrow() == Presence::Focused {
            FOCUSED
        } else {
            UNFOCUSED
        }
    }

    /// How long `calendar`'s days on screen stay fresh.
    fn fresh_for(&self, calendar: &str) -> Duration {
        let fresh = self.freshness();
        if self.quiet.contains(calendar) {
            fresh.max(QUIET)
        } else {
            fresh
        }
    }

    /// When to look at the days on screen again: once the first calendar fetched for them is
    /// no longer fresh.
    fn next_poll(&self) -> Duration {
        let Some(window) = &self.window else {
            return LIST_FRESH;
        };
        let now = Instant::now();
        let mut have = HashSet::new();
        let wait = self
            .fetched
            .iter()
            .filter(|(_, days, _)| covers(days, &window.days))
            .map(|(calendar, _, at)| {
                have.insert(calendar.as_str());
                self.fresh_for(calendar)
                    .saturating_sub(now.saturating_duration_since(*at))
            })
            .min()
            .map_or(RETRY, |wait| wait.max(Duration::from_secs(1)));
        // A calendar whose fetch failed, or never ran, is asked again as soon as a busy one
        // would be, however long the others stay fresh.
        let missing = window.synced.iter().any(|calendar| {
            !have.contains(calendar.as_str())
                && !self
                    .in_flight
                    .contains(&(calendar.clone(), window.days.clone()))
        });
        if missing {
            wait.min(self.freshness())
        } else {
            wait
        }
    }

    /// Finds thread `id`'s invite in the store and fetches its `.ics` off the task. The bytes
    /// come back as a request tagged with `seq`.
    async fn load_invite(&self, seq: u64, id: String) {
        let detail = match self
            .store
            .thread(&exo_store::ThreadId::new(id.clone()))
            .await
        {
            Ok(detail) => detail,
            Err(error) => return log::error!("reading thread {id}: {error}"),
        };
        let attachment = detail
            .as_ref()
            .and_then(|detail| {
                detail
                    .messages
                    .iter()
                    .find_map(crate::thread::invite::attachment)
            })
            .cloned();
        let shared = self.shared.clone();
        shared.busy.fetch_add(1, Ordering::SeqCst);
        let Some(attachment) = attachment else {
            if self
                .requests
                .send(Request::InviteLoaded(seq, id, None))
                .is_err()
            {
                shared.busy.fetch_sub(1, Ordering::SeqCst);
            }
            return;
        };
        let requests = self.requests.clone();
        self.loader.attachment(&attachment, move |bytes| {
            if requests
                .send(Request::InviteLoaded(seq, id, bytes.ok()))
                .is_err()
            {
                shared.busy.fetch_sub(1, Ordering::SeqCst);
            }
        });
    }

    /// Marks `guests`' calendars as loading over `range` and reads each off the task, at once and
    /// side by side. Meanwhile a cached colleague's copy shows (stale), if nothing of theirs is
    /// shown yet. With the connection down, they fail, or show their cached copy (stale).
    async fn load_guests(&self, guests: Vec<String>, range: (Timestamp, Timestamp)) {
        let down = self.down();
        let mut cached = BTreeMap::new();
        let wanted = {
            let data = self.shared.data.borrow();
            guests
                .iter()
                .filter(|email| {
                    down || data
                        .guests
                        .get(*email)
                        .is_none_or(|calendar| matches!(calendar.events, GuestEvents::Pending))
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        if !down {
            // Loading shows at once (Meet's spinner), not after the cache is looked at.
            self.edit(|data| {
                for email in &guests {
                    let events = data
                        .guests
                        .remove(email)
                        .map_or(GuestEvents::Pending, |calendar| calendar.events);
                    data.guests.insert(
                        email.clone(),
                        GuestCalendar {
                            range,
                            loading: true,
                            events,
                        },
                    );
                }
            });
        }
        for email in wanted {
            if let Some(events) = self.cached_events(&email).await {
                cached.insert(email, events);
            }
        }
        let mut data = Data::clone(&self.shared.data.borrow());
        for email in &guests {
            let events = data
                .guests
                .remove(email)
                .map_or(GuestEvents::Pending, |calendar| calendar.events);
            let events = match (events, cached.remove(email)) {
                (_, cached) if down => cached.map_or(GuestEvents::Failed, GuestEvents::Stale),
                (GuestEvents::Pending, Some(cached)) => GuestEvents::Stale(cached),
                (events, _) => events,
            };
            data.guests.insert(
                email.clone(),
                GuestCalendar {
                    range,
                    loading: !down,
                    events,
                },
            );
        }
        self.shared.data.send_replace(Arc::new(data));
        self.repaint.request();
        if down {
            return;
        }
        for email in guests {
            let (store, requests, shared) = (
                self.store.clone(),
                self.requests.clone(),
                self.shared.clone(),
            );
            shared.busy.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let found = match store.attendee_events(&email, range.0, range.1).await {
                    Ok(found) => Some(found),
                    Err(error) => {
                        log::warn!("reading a guest's calendar: {error}");
                        None
                    }
                };
                if requests
                    .send(Request::GuestLoaded(email, range, found))
                    .is_err()
                {
                    shared.busy.fetch_sub(1, Ordering::SeqCst);
                }
            });
        }
    }

    /// Once the connection is back, asks again for guests' calendars that couldn't be read.
    fn retry_guests(&self) {
        if self.down() {
            return;
        }
        let data = self.shared.data.borrow();
        let failed = data.guests.iter().filter(|(_, calendar)| {
            matches!(calendar.events, GuestEvents::Failed | GuestEvents::Stale(_))
        });
        let mut asked = self
            .shared
            .guests_asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let before = asked.len();
        for (email, _) in failed {
            asked.remove(email);
        }
        // The UI asks again on its next frame.
        if asked.len() < before {
            self.repaint.request();
        }
    }

    /// Whether Calendar is out of reach too, because the network or Google's sign-in is down or
    /// nothing of Google's answers. Gmail's own limits and a disabled Gmail don't hold the
    /// calendar.
    fn down(&self) -> bool {
        matches!(
            self.connection.borrow().outage,
            Some(Outage::Offline | Outage::Auth | Outage::Gmail)
        )
    }

    /// Sends each queued change whose turn it is (held ones too when `all`), in turn, unless
    /// the connection is down, whose return sends them. A change Calendar refused says so, and
    /// the calendar shows Calendar's copy again.
    async fn flush(&mut self, all: bool) {
        let mut changed = Vec::new();
        let mut progressed = true;
        while progressed {
            progressed = false;
            if self.down() {
                self.retry_at = None;
                break;
            }
            let (due, next) = match self.store.due_calendar_changes(all).await {
                Ok(found) => found,
                Err(error) => {
                    log::error!("reading the calendar's queue: {error}");
                    break;
                }
            };
            self.retry_at = next;
            for queued in due {
                // Once it's going out, a change can't be taken back. A change taken back since it
                // was read waits for Undo's request, which drops it.
                let undoable = {
                    let mut tokens = self.shared.tokens();
                    if tokens.undone.contains(&queued.token) {
                        continue;
                    }
                    tokens.undoable.remove(&queued.token)
                };
                let calendar = queued.change.calendar().to_owned();
                match self.store.send_calendar_change(&queued).await {
                    Ok(CalendarOutcome::Sent) => changed.push(calendar),
                    Ok(CalendarOutcome::Refused { refusal, .. }) => {
                        self.fail(Failure::of(queued.token, queued.change, refusal));
                        changed.push(calendar);
                    }
                    outcome => {
                        if let Err(error) = outcome {
                            log::error!("sending a calendar change: {error}");
                        }
                        if undoable {
                            self.shared.tokens().undoable.insert(queued.token);
                        }
                        continue;
                    }
                }
                progressed = true;
            }
        }
        if changed.is_empty() {
            return;
        }
        // A series' instances, or what a refusal left, come with a fetch. One asked for before
        // the change went out is fetched again when it comes (`Task::take_fetched`).
        let now = Instant::now();
        for calendar in &changed {
            self.sent_at.insert(calendar.clone(), now);
        }
        self.fetched.retain(|(id, ..)| !changed.contains(id));
        self.fetch_now(&changed).await;
        self.read().await;
    }

    fn fail(&self, failure: Failure) {
        self.shared
            .failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(failure);
        self.repaint.request();
    }

    /// Lists every calendar account's calendars from Google, and publishes them.
    async fn list(&mut self) {
        let mut listed = false;
        for account in self.store.calendar_accounts() {
            listed |= self.list_account(&account).await;
        }
        if listed {
            self.listed = Some(Instant::now());
        }
        match self.store.calendars().await {
            Ok(calendars) => self.publish_calendars(calendars),
            Err(error) => log::error!("reading calendars: {error}"),
        }
    }

    /// Lists `account`'s calendars from Google. Returns whether Google answered.
    async fn list_account(&self, account: &str) -> bool {
        match self.store.sync_calendars(account).await {
            Ok(_) => true,
            Err(error) => {
                log::warn!("listing calendars: {error}");
                false
            }
        }
    }

    fn set_loading(&self, loading: bool) {
        if self.shared.data.borrow().loading == loading {
            return;
        }
        let mut data = Data::clone(&self.shared.data.borrow());
        data.loading = loading;
        self.shared.data.send_replace(Arc::new(data));
        self.repaint.request();
    }

    fn publish_calendars(&self, calendars: Vec<AccountCalendar>) {
        let mut data = Data::clone(&self.shared.data.borrow());
        data.calendars = Some(calendars);
        self.shared.data.send_replace(Arc::new(data));
        self.repaint.request();
    }

    /// Starts fetching the window's days of each synced calendar that hasn't been fetched (or,
    /// when `refresh`, was fetched longer ago than its freshness allows) and isn't being fetched
    /// already. They're fetched off the task, [`FETCHES`] at a time, in order: the accounts' own
    /// calendars first and then the shown ones. Each answer comes back as a request ([`Task::take_fetched`]),
    /// counted busy until it's handled, so the task answers others meanwhile.
    fn start_fetch(&mut self, refresh: bool) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let mut due = due(
            &window,
            &self.fetched,
            &self.in_flight,
            Instant::now(),
            |calendar| refresh.then(|| self.fresh_for(calendar)),
        );
        // One that just failed waits for its retry.
        due.retain(|calendar| {
            !self
                .failed_at
                .get(calendar)
                .is_some_and(|at| at.elapsed() < RETRY)
        });
        if due.is_empty() {
            return;
        }
        let own = self.own_calendars();
        let shown: HashSet<&str> = window.shown.iter().map(String::as_str).collect();
        due.sort_by_key(|calendar| (!own.contains(calendar), !shown.contains(calendar.as_str())));
        // Each says how it went when dropped, so a fetch that's stopped or panics is answered too.
        let mut answers = Vec::with_capacity(due.len());
        for calendar in due {
            self.in_flight
                .insert((calendar.clone(), window.days.clone()));
            self.shared.busy.fetch_add(1, Ordering::SeqCst);
            answers.push(Answer {
                requests: self.requests.clone(),
                shared: self.shared.clone(),
                calendar,
                days: window.days.clone(),
                started: Instant::now(),
                came: Some(false),
            });
        }
        let (store, fetches, tz) = (self.store.clone(), self.fetches.clone(), window.tz);
        // One task takes them in order, so the first ones' turns come first.
        let fetch = futures::stream::iter(answers)
            .map(move |mut answer| {
                let (store, fetches, tz) = (store.clone(), fetches.clone(), tz.clone());
                async move {
                    // Never closed, so its turn always comes.
                    let _turn = fetches.acquire().await;
                    // Days left since aren't asked for. Those on screen have the turn.
                    let left = answer
                        .shared
                        .window
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .as_ref()
                        .is_some_and(|on_screen| on_screen.days != answer.days);
                    if left {
                        answer.set(None);
                        return;
                    }
                    answer.started = Instant::now();
                    // A panic fails this calendar alone, not the ones after it.
                    let fetched = std::panic::AssertUnwindSafe(store.sync_events(
                        &answer.calendar,
                        answer.days.clone(),
                        &tz,
                    ))
                    .catch_unwind()
                    .await;
                    match fetched {
                        Ok(Ok(())) => answer.set(Some(true)),
                        Ok(Err(error)) => log::warn!("fetching a calendar's events: {error}"),
                        Err(_) => log::error!("fetching a calendar's events panicked"),
                    }
                }
            })
            .buffer_unordered(FETCHES)
            .for_each(|()| std::future::ready(()));
        self.restarts
            .spawn_task(&tokio::runtime::Handle::current(), fetch);
    }

    /// The accounts' own (primary) calendars, as last listed.
    fn own_calendars(&self) -> HashSet<String> {
        self.shared
            .data
            .borrow()
            .calendars
            .iter()
            .flatten()
            .filter(|listed| listed.calendar.primary)
            .map(|listed| listed.calendar.id.clone())
            .collect()
    }

    /// Whether any calendar's days on screen are being fetched.
    fn fetching(&self) -> bool {
        self.window
            .as_ref()
            .is_some_and(|window| self.in_flight.iter().any(|(_, days)| *days == window.days))
    }

    /// Takes a fetch's answer ([`Task::start_fetch`]). When it's for the days on screen, the
    /// events are read again: once a shown calendar came, [`READ_EVERY`] at most (a later answer
    /// reads what an earlier one left), and after the last one, which also ends the window's
    /// loading and notes which calendars are quiet.
    async fn take_fetched(
        &mut self,
        calendar: String,
        days: Range<Date>,
        started: Instant,
        came: Option<bool>,
    ) {
        self.in_flight.remove(&(calendar.clone(), days.clone()));
        if !self.in_flight.iter().any(|(_, coming)| *coming == days) {
            self.first_loads.remove(&days);
        }
        match came {
            Some(true) => {
                self.failed_at.remove(&calendar);
            }
            Some(false) => {
                self.failed_at.insert(calendar.clone(), Instant::now());
            }
            None => {}
        }
        let on_screen = self
            .window
            .as_ref()
            .is_some_and(|window| window.days == days);
        let shown = self
            .window
            .as_ref()
            .is_some_and(|window| window.shown.contains(&calendar));
        if came == Some(true) {
            // A change sent since it was asked for may be missing from it, and what it wrote
            // may cover days on screen. So it doesn't count, and the calendar is fetched again.
            let missed = self
                .sent_at
                .get(&calendar)
                .is_some_and(|sent| started < *sent);
            if missed {
                self.fetched.retain(|(id, ..)| id != &calendar);
                self.fetch_now(std::slice::from_ref(&calendar)).await;
                self.read().await;
            } else {
                self.note_fetched(&calendar, &days);
                self.read_due |= on_screen && shown;
            }
        }
        if !on_screen {
            return;
        }
        if came.is_none() {
            // It was passed over for other days just before these came back on screen.
            self.start_fetch(false);
        }
        if !self.fetching() {
            self.loading = false;
            self.note_quiet().await;
        } else if !self.read_due || self.read_at.is_some_and(|at| at.elapsed() < READ_EVERY) {
            // Nothing new to show, or it was read a moment ago: a later answer reads it.
            return;
        }
        self.read().await;
        self.read_due = false;
        self.read_at = self.fetching().then(Instant::now);
        self.set_loading(self.loading);
    }

    /// Records that `calendar`'s `days` were fetched just now.
    fn note_fetched(&mut self, calendar: &str, days: &Range<Date>) {
        self.fetched
            .retain(|(id, had, _)| !(id == calendar && covers(days, had)));
        self.fetched
            .push((calendar.to_owned(), days.clone(), Instant::now()));
    }

    /// Fetches the window's days of those of `calendars` it syncs, in turn, before anything else
    /// is answered: the few a change was just sent to.
    async fn fetch_now(&mut self, calendars: &[String]) {
        let Some(window) = self.window.clone() else {
            return;
        };
        for calendar in calendars {
            if !window.synced.contains(calendar) {
                continue;
            }
            match self
                .store
                .sync_events(calendar, window.days.clone(), &window.tz)
                .await
            {
                Ok(()) => self.note_fetched(calendar, &window.days),
                Err(error) => log::warn!("fetching a calendar's events: {error}"),
            }
        }
    }

    /// Looks which synced calendars have nothing on the window's days, to fetch those less often
    /// ([`QUIET`]).
    async fn note_quiet(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        match self
            .store
            .events(&window.synced, window.days.clone(), &window.tz)
            .await
        {
            Ok(events) => self.quiet = quiet(&window.synced, &events, &self.own_calendars()),
            Err(error) => log::error!("reading events: {error}"),
        }
    }

    /// Reads the window's events and the queued changes made to them from the store, and
    /// publishes them.
    async fn read(&self) {
        let Some(window) = &self.window else { return };
        match self
            .store
            .events(&window.shown, window.days.clone(), &window.tz)
            .await
        {
            Ok(events) => {
                let mut data = Data::clone(&self.shared.data.borrow());
                data.window = Some(window.clone());
                data.events = events;
                data.loading = self.loading;
                self.shared.data.send_replace(Arc::new(data));
                self.repaint.request();
            }
            Err(error) => log::error!("reading events: {error}"),
        }
    }
}

/// A fetch's answer to the task, sent when it's dropped: at the fetch's end, or when the fetch is
/// stopped or panics, so the task never waits for one that's gone.
struct Answer {
    requests: mpsc::UnboundedSender<Request>,
    shared: Arc<Shared>,
    calendar: String,
    days: Range<Date>,
    started: Instant,
    came: Option<bool>,
}

impl Answer {
    /// Says whether the days came (`None`: they weren't asked for).
    fn set(&mut self, came: Option<bool>) {
        self.came = came;
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        let answer = Request::Fetched {
            calendar: std::mem::take(&mut self.calendar),
            days: self.days.clone(),
            started: self.started,
            came: self.came,
        };
        if self.requests.send(answer).is_err() {
            self.shared.busy.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Whether `days` take in all of `within`.
fn covers(days: &Range<Date>, within: &Range<Date>) -> bool {
    days.start <= within.start && days.end >= within.end
}

/// The calendars of `window.synced` to fetch at `now`: those whose days in `window` weren't
/// fetched, or were longer ago than `fresh_for` says for them (`None`: however long ago will do),
/// unless they're being fetched already.
fn due(
    window: &Window,
    fetched: &[(String, Range<Date>, Instant)],
    in_flight: &HashSet<(String, Range<Date>)>,
    now: Instant,
    fresh_for: impl Fn(&str) -> Option<Duration>,
) -> Vec<String> {
    window
        .synced
        .iter()
        .filter(|calendar| {
            if in_flight.contains(&((*calendar).clone(), window.days.clone())) {
                return false;
            }
            let fresh = fresh_for(calendar);
            !fetched.iter().any(|(id, days, at)| {
                id == *calendar
                    && covers(days, &window.days)
                    && fresh.is_none_or(|fresh| now.saturating_duration_since(*at) < fresh)
            })
        })
        .cloned()
        .collect()
}

/// Those of the `synced` calendars with none of `events` (the events on screen), leaving out the
/// accounts' `own` calendars, which are never quiet.
fn quiet(synced: &[String], events: &[StoredEvent], own: &HashSet<String>) -> HashSet<String> {
    let busy: HashSet<&str> = events
        .iter()
        .map(|stored| stored.calendar_id.as_str())
        .collect();
    synced
        .iter()
        .filter(|calendar| !busy.contains(calendar.as_str()) && !own.contains(*calendar))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use exo_store::{Cut, EventTime};

    use super::*;

    const ME: &str = "maya@brightmoor.co";

    /// An account on fresh mock servers, its store in a folder of its own.
    fn account(
        name: &str,
    ) -> (
        tokio::runtime::Runtime,
        mock_servers::MockServer,
        std::path::PathBuf,
        crate::account::Account,
    ) {
        account_on(name, mock_servers::Config::default())
    }

    /// [`account`], on mock servers built from `config`.
    fn account_on(
        name: &str,
        config: mock_servers::Config,
    ) -> (
        tokio::runtime::Runtime,
        mock_servers::MockServer,
        std::path::PathBuf,
        crate::account::Account,
    ) {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let server = runtime
            .block_on(mock_servers::MockServer::start(config))
            .expect("mock starts");
        let tokens = Arc::new(gmail::StaticToken(mock_servers::DEV_ACCESS_TOKEN.into()));
        let dir = std::env::temp_dir().join(format!("exo-calendar-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let credentials = crate::account::Credentials::Gmail {
            email: ME.into(),
            endpoints: server.endpoints(),
            tokens,
        };
        let account = crate::account::Account::open(&dir, credentials, egui::Context::default())
            .expect("opens");
        (runtime, server, dir, account)
    }

    /// Waits until the task is idle and `done` holds, for a few seconds at most.
    fn until(calendar: &CalendarSync, done: impl Fn(&Data) -> bool) -> bool {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(10) {
            if calendar.is_idle() && done(&calendar.data()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn this_and_following_ends_an_all_day_series_on_the_day_before() {
        let (runtime, server, dir, account) = account("truncate-all-day");
        let http = reqwest::Client::new();
        let events_url = server
            .url()
            .join(&format!("/calendar/v3/calendars/{ME}/events"))
            .expect("url");
        let created: serde_json::Value = runtime.block_on(async {
            http.post(events_url)
                .bearer_auth(mock_servers::DEV_ACCESS_TOKEN)
                .json(&serde_json::json!({
                    "summary": "Recycling out",
                    "start": { "date": "2026-11-03" },
                    "end": { "date": "2026-11-04" },
                    "recurrence": ["RRULE:FREQ=WEEKLY"],
                }))
                .send()
                .await
                .expect("inserts")
                .error_for_status()
                .expect("ok")
                .json()
                .await
                .expect("json")
        });
        let series = created["id"].as_str().expect("an id").to_owned();
        // Deleting the third, on the 17th, and the ones after.
        account.calendar().hold(CalendarChange::Truncate {
            calendar: ME.into(),
            series: series.clone(),
            from: Cut::Day(Date::constant(2026, 11, 17)),
            notify: false,
        });
        // Quitting sends what's held.
        drop(account);
        let instances_url = server
            .url()
            .join(&format!(
                "/calendar/v3/calendars/{ME}/events/{series}/instances?timeMax=2027-01-01T00:00:00Z"
            ))
            .expect("url");
        let instances: serde_json::Value = runtime.block_on(async {
            http.get(instances_url)
                .bearer_auth(mock_servers::DEV_ACCESS_TOKEN)
                .send()
                .await
                .expect("instances")
                .error_for_status()
                .expect("ok")
                .json()
                .await
                .expect("json")
        });
        let days: Vec<String> = instances["items"]
            .as_array()
            .expect("items")
            .iter()
            .filter_map(|event| event["start"]["date"].as_str().map(str::to_owned))
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(days, ["2026-11-03", "2026-11-10"]);
    }

    #[test]
    fn the_task_runs_again_after_a_panic_and_keeps_its_window_and_held_changes() {
        let (runtime, server, dir, account) = account("calendar-panic");
        let calendar = account.calendar();
        let tz = TimeZone::get("America/New_York").expect("zone");
        let friday = Date::constant(2026, 11, 20);
        calendar.show(Window {
            days: friday..friday.tomorrow().expect("a day"),
            shown: vec![ME.into()],
            synced: vec![ME.into()],
            tz: tz.clone(),
        });
        let at = |hour: i8| {
            let zoned = friday
                .at(hour, 0, 0, 0)
                .to_zoned(tz.clone())
                .expect("exists");
            EventTime::from_zoned(&zoned, false)
        };
        let lunch = CalendarEvent {
            id: Some("e0lunch0009".into()),
            summary: Some("Lunch".into()),
            start: Some(at(12)),
            end: Some(at(13)),
            ..CalendarEvent::default()
        };
        let token = calendar.hold(CalendarChange::Create {
            calendar: ME.into(),
            event: lunch,
        });
        let has_lunch = |data: &Data| {
            data.events
                .iter()
                .any(|stored| stored.event.summary.as_deref() == Some("Lunch"))
        };
        assert!(until(calendar, has_lunch), "held, it shows");

        calendar.post(Request::Panic);
        // The task that runs again has the window, and Undo still takes the change back.
        assert!(calendar.undo(token));
        assert!(
            until(calendar, |data| !has_lunch(data)),
            "the run after the panic took it back"
        );
        drop(account);
        let events_url = server
            .url()
            .join(&format!("/calendar/v3/calendars/{ME}/events?q=Lunch"))
            .expect("url");
        let found: serde_json::Value = runtime.block_on(async {
            reqwest::Client::new()
                .get(events_url)
                .bearer_auth(mock_servers::DEV_ACCESS_TOKEN)
                .send()
                .await
                .expect("lists")
                .error_for_status()
                .expect("ok")
                .json()
                .await
                .expect("json")
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            found["items"].as_array().is_some_and(Vec::is_empty),
            "Calendar never heard of it"
        );
    }

    #[test]
    fn calendars_are_due_when_not_fetched_or_no_longer_fresh() {
        let day = Date::constant(2026, 11, 16);
        let window = Window {
            days: day..Date::constant(2026, 11, 23),
            shown: vec![ME.into()],
            synced: vec![
                ME.into(),
                "team".into(),
                "quiet".into(),
                "new".into(),
                "coming".into(),
                "elsewhere".into(),
            ],
            tz: TimeZone::UTC,
        };
        let now = Instant::now() + Duration::from_secs(3600);
        let ago = |seconds| now - Duration::from_secs(seconds);
        let fetched = vec![
            (ME.to_owned(), window.days.clone(), ago(120)),
            ("team".to_owned(), window.days.clone(), ago(30)),
            ("quiet".to_owned(), window.days.clone(), ago(120)),
            // Other days than the window's.
            (
                "elsewhere".to_owned(),
                Date::constant(2026, 12, 1)..Date::constant(2026, 12, 8),
                ago(5),
            ),
        ];
        let in_flight = HashSet::from([("coming".to_owned(), window.days.clone())]);
        let fresh = |calendar: &str| Some(if calendar == "quiet" { QUIET } else { FOCUSED });
        assert_eq!(
            due(&window, &fetched, &in_flight, now, fresh),
            [ME, "new", "elsewhere"],
            "a refresh: fetched over a minute ago, never, or on other days"
        );
        assert_eq!(
            due(&window, &fetched, &in_flight, now, |_| None),
            ["new", "elsewhere"],
            "new days: whatever was fetched will do"
        );
        let later = now + QUIET;
        assert_eq!(
            due(&window, &fetched, &HashSet::new(), later, fresh),
            [ME, "team", "quiet", "new", "coming", "elsewhere"],
            "the quiet one's turn comes too"
        );
    }

    #[test]
    fn calendars_with_nothing_on_screen_are_quiet_except_my_own() {
        let stored = |calendar: &str| StoredEvent {
            calendar_id: calendar.into(),
            event: CalendarEvent::default(),
            unsynced: false,
        };
        let synced: Vec<String> = [ME, "team", "transferred-1", "transferred-2"]
            .map(String::from)
            .to_vec();
        let own = HashSet::from([ME.to_owned()]);
        assert_eq!(
            quiet(&synced, &[stored("team"), stored("team")], &own),
            HashSet::from(["transferred-1".to_owned(), "transferred-2".to_owned()]),
        );
        assert_eq!(
            quiet(&synced, &[stored(ME), stored("transferred-2")], &own),
            HashSet::from(["team".to_owned(), "transferred-1".to_owned()]),
        );
    }

    const LENA: &str = "lena@brightmoor.co";
    /// How many `Transferred from …` calendars the busy account has besides its own.
    const TRANSFERRED: usize = 48;
    /// How long each of Google's answers takes for the busy account. One at a time, its
    /// calendars take [`TRANSFERRED`] times this to fetch.
    const LATENCY: Duration = Duration::from_millis(250);

    /// An account that syncs [`TRANSFERRED`] empty calendars besides its own, as one that took
    /// over many colleagues' calendars does, with every answer of Google's [`LATENCY`] late.
    fn busy_account(
        name: &str,
    ) -> (
        tokio::runtime::Runtime,
        mock_servers::MockServer,
        std::path::PathBuf,
        crate::account::Account,
    ) {
        account_on(
            name,
            mock_servers::Config {
                extra_calendars: TRANSFERRED,
                latency: LATENCY,
                ..mock_servers::Config::default()
            },
        )
    }

    /// `days` of the busy account's own calendar, with every calendar of its synced.
    fn busy_window(days: Range<Date>) -> Window {
        let mut synced: Vec<String> = (0..TRANSFERRED)
            .map(|n| format!("transferred-{n}@group.calendar.google.com"))
            .collect();
        synced.push(ME.into());
        Window {
            days,
            shown: vec![ME.into()],
            synced,
            tz: TimeZone::get("America/New_York").expect("zone"),
        }
    }

    /// Waits until `done` holds, idle or not, for `within` at most.
    fn soon(calendar: &CalendarSync, within: Duration, done: impl Fn(&Data) -> bool) -> bool {
        let started = Instant::now();
        while started.elapsed() < within {
            if done(&calendar.data()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// Waits until the task is idle, for as long as the busy account's calendars take one at a
    /// time and more.
    fn idle(calendar: &CalendarSync) -> bool {
        let started = Instant::now();
        while started.elapsed() < LATENCY * (TRANSFERRED as u32) * 3 {
            if calendar.is_idle() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn a_guest_s_calendar_comes_while_my_calendars_are_fetched() {
        let (_runtime, _server, dir, account) = busy_account("calendar-busy-guest");
        let calendar = account.calendar();
        assert!(idle(calendar), "the calendars are listed");
        let monday = Date::constant(2026, 11, 16);
        let window = busy_window(monday..Date::constant(2026, 11, 23));
        let tz = window.tz.clone();
        calendar.show(window);
        // Meanwhile, a guest's calendar is asked for, as Meet does.
        let day = |date: Date| date.to_zoned(tz.clone()).expect("exists").timestamp();
        calendar.load_guests(
            &[LENA.to_owned()],
            day(Date::constant(2026, 11, 17)),
            day(Date::constant(2026, 11, 18)),
        );
        let came = soon(calendar, Duration::from_millis(2500), |data| {
            data.guests.get(LENA).is_some_and(|guest| !guest.loading)
        });
        let loading = calendar.data().loading;
        assert!(idle(calendar));
        drop(account);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(came, "Lena's calendar came");
        assert!(loading, "while my calendars were still being fetched");
    }

    #[test]
    fn days_asked_for_during_a_fetch_show_their_stored_events_at_once() {
        let (_runtime, _server, dir, account) = busy_account("calendar-busy-days");
        let calendar = account.calendar();
        let this_week = busy_window(Date::constant(2026, 11, 16)..Date::constant(2026, 11, 23));
        calendar.show(this_week.clone());
        assert!(idle(calendar), "this week is fetched");
        assert!(
            !calendar.data().events.is_empty(),
            "the fixtures have events this week"
        );
        // Days never fetched, whose fetch takes a while.
        let spring = busy_window(Date::constant(2027, 3, 1)..Date::constant(2027, 3, 8));
        calendar.show(spring.clone());
        assert!(
            soon(calendar, Duration::from_secs(2), |data| {
                data.window.as_ref() == Some(&spring)
            }),
            "spring is on screen"
        );
        // Back to this week while spring is still being fetched.
        calendar.show(this_week.clone());
        let shown = soon(calendar, Duration::from_secs(2), |data| {
            data.window.as_ref() == Some(&this_week) && !data.events.is_empty()
        });
        assert!(idle(calendar));
        drop(account);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            shown,
            "this week's stored events show without waiting for spring"
        );
    }

    #[test]
    fn shown_calendars_show_as_they_come_not_after_the_last_one() {
        const TEAM: &str = "c_8f3b2a1d9e7c4b6a5f01@group.calendar.google.com";
        let (_runtime, _server, dir, account) = busy_account("calendar-busy-shown");
        let calendar = account.calendar();
        assert!(idle(calendar), "the calendars are listed");
        let mut window = busy_window(Date::constant(2026, 11, 16)..Date::constant(2026, 11, 23));
        window.shown.push(TEAM.into());
        window.synced.push(TEAM.into());
        calendar.show(window);
        // Mine and the team's are fetched first and come together, long before the last one.
        let has = |data: &Data, id: &str| data.events.iter().any(|stored| stored.calendar_id == id);
        // However long that takes on a slow machine: `loading` below says it was before the last.
        let both = soon(calendar, Duration::from_secs(10), |data| {
            has(data, ME) && has(data, TEAM)
        });
        let loading = calendar.data().loading;
        assert!(idle(calendar));
        drop(account);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(both, "my events and the team's show");
        assert!(
            loading,
            "while the other calendars were still being fetched"
        );
    }

    #[test]
    fn my_calendars_are_fetched_several_at_a_time() {
        let (_runtime, _server, dir, account) = busy_account("calendar-busy-together");
        let calendar = account.calendar();
        assert!(idle(calendar), "the calendars are listed");
        let window = busy_window(Date::constant(2026, 11, 16)..Date::constant(2026, 11, 23));
        let started = Instant::now();
        calendar.show(window.clone());
        assert!(idle(calendar), "the week is fetched");
        let took = started.elapsed();
        let data = calendar.data();
        drop(account);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(data.window.as_ref(), Some(&window));
        assert!(!data.loading, "nothing is loading once every calendar came");
        // One at a time they take the latency each, at least.
        assert!(
            took < LATENCY * (TRANSFERRED as u32) * 3 / 4,
            "{TRANSFERRED} calendars came in {took:?}"
        );
    }

    #[test]
    fn stale_invite_loaded_does_not_overwrite_latest_thread_or_request() {
        let (sender, receiver) = watch::channel(Arc::new(Data::default()));
        let mut latest = LatestInvite::default();

        let seq_a1 = latest.start("thread-a");
        let seq_b = latest.start("thread-b");

        // thread-b completes first and populates data.invite.
        assert!(apply_invite_loaded(
            &latest,
            &sender,
            seq_b,
            "thread-b".into(),
            Some(b"BEGIN:VCALENDAR-B".to_vec()),
        ));
        assert_eq!(
            receiver.borrow().invite,
            Some(("thread-b".into(), b"BEGIN:VCALENDAR-B".to_vec()))
        );

        // Stale thread-a completion arrives late (both Some and None) and must be ignored.
        assert!(!apply_invite_loaded(
            &latest,
            &sender,
            seq_a1,
            "thread-a".into(),
            Some(b"BEGIN:VCALENDAR-A".to_vec()),
        ));
        assert!(!apply_invite_loaded(
            &latest,
            &sender,
            seq_a1,
            "thread-a".into(),
            None,
        ));
        assert_eq!(
            receiver.borrow().invite,
            Some(("thread-b".into(), b"BEGIN:VCALENDAR-B".to_vec())),
            "stale thread-a response leaves thread-b intact"
        );

        // Switching back to thread-a starts a newer sequence; old seq_a1 is still rejected.
        let seq_a2 = latest.start("thread-a");
        assert!(apply_invite_loaded(
            &latest,
            &sender,
            seq_a2,
            "thread-a".into(),
            Some(b"BEGIN:VCALENDAR-A2".to_vec()),
        ));
        assert!(!apply_invite_loaded(
            &latest,
            &sender,
            seq_a1,
            "thread-a".into(),
            None,
        ));
        assert_eq!(
            receiver.borrow().invite,
            Some(("thread-a".into(), b"BEGIN:VCALENDAR-A2".to_vec())),
            "stale request for same thread does not clobber newer response"
        );
    }
}
