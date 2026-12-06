//! A Mac the app runs on with accounts signed in at the mock's Google, for the tests that need
//! more than one account or the sign-in screens: the device, a scripted browser, and keys, clicks
//! and waits on the bare harness.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use egui::{Event, Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use exo::{
    App, Start,
    sign_in::{Browser, SignIn},
};
use exo_auth::{Auth, ClientConfig, MemorySecrets, SecretStore};
use url::Url;

/// The mock's account.
pub const EMAIL: &str = "maya@brightmoor.co";
/// Another account on the mock's mailbox.
pub const BEA: &str = "bea@example.com";
pub const CTRL: Modifiers = Modifiers::CTRL;
pub const CLIENT_ID: &str = "exo-test.apps.googleusercontent.com";
pub const CLIENT_SECRET: &str = "GOCSPX-test";
/// A 60 fps frame.
pub const FRAME: f64 = 1.0 / 60.0;

/// A Mac Exo runs on: a mock server, a state folder and the Keychain (in memory).
pub struct Device {
    pub runtime: tokio::runtime::Runtime,
    pub server: mock_servers::MockServer,
    pub dir: PathBuf,
    pub secrets: Arc<MemorySecrets>,
}

impl Drop for Device {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Device {
    /// A fresh device. `name` keeps concurrent tests' folders apart.
    pub fn new(name: &str) -> Self {
        Self::on(name, mock_servers::Config::default())
    }

    /// A fresh device whose Google account has a profile photo of its own.
    pub fn with_photo(name: &str) -> Self {
        Self::on(
            name,
            mock_servers::Config {
                photo: true,
                ..mock_servers::Config::default()
            },
        )
    }

    /// A fresh device on a mock made from `config`.
    pub fn on(name: &str, config: mock_servers::Config) -> Self {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let server = runtime
            .block_on(mock_servers::MockServer::start(config))
            .expect("mock starts");
        let dir = std::env::temp_dir().join(format!("exo-sign-in-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Self {
            runtime,
            server,
            dir,
            secrets: Arc::default(),
        }
    }

    pub fn client(&self) -> ClientConfig {
        ClientConfig::new(CLIENT_ID, CLIENT_SECRET, self.server.endpoints())
    }

    pub fn auth(&self) -> Auth {
        Auth::open(self.client(), &self.dir, self.secrets.clone()).expect("account list")
    }

    /// Signs the mock's account in behind Exo's back, as an earlier run would have.
    pub fn sign_in(&self) {
        self.sign_in_as(None);
    }

    /// Signs in the account Google offers for `hint` (the mock's own without one, and any other
    /// address shares its mailbox), behind Exo's back.
    pub fn sign_in_as(&self, hint: Option<&str>) {
        let auth = self.auth();
        self.runtime
            .block_on(auth.sign_in(hint, |url| approving()(url)))
            .expect("signs in");
    }

    /// Where Exo keeps the accounts' stores.
    pub fn stores(&self) -> PathBuf {
        self.dir.join("stores")
    }

    /// The files of `email`'s store.
    pub fn store_files(&self, email: &str) -> Vec<String> {
        let names = std::fs::read_dir(self.stores()).map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        });
        names
            .unwrap_or_else(|_| Vec::new())
            .into_iter()
            .filter(|name: &String| name.starts_with(&format!("{email}.")))
            .collect()
    }

    /// Fails Gmail's POSTs (triage, drafts) with 503s from now on.
    pub fn fail_writes(&self) {
        self.fault(serde_json::json!({ "method": "POST", "path": "/gmail/v1/users/me/", "status": 503, "times": 100_000 }));
    }

    /// Arms a mock server fault (`/__mock/faults`).
    pub fn fault(&self, fault: serde_json::Value) {
        let url = self.server.url().join("/__mock/faults").unwrap();
        self.runtime
            .block_on(async { reqwest::Client::new().post(url).json(&fault).send().await })
            .expect("fault armed");
    }

    /// Where Exo keeps `email`'s profile photo.
    pub fn photo_file(&self, email: &str) -> PathBuf {
        self.dir.join("profile-pictures").join(email)
    }

    /// Whether Google still honors `grant`.
    pub fn honors(&self, grant: &str) -> bool {
        let oauth = gmail::oauth::OAuthClient::new(
            self.server.endpoints().oauth,
            CLIENT_ID,
            Some(CLIENT_SECRET.into()),
        );
        self.runtime.block_on(oauth.refresh(grant)).is_ok()
    }

    /// Revokes the stored grant at the mock, as the user would from their Google account.
    pub fn revoke_at_google(&self) {
        let grant = self.secrets.get(EMAIL).unwrap().expect("a grant");
        let oauth = gmail::oauth::OAuthClient::new(
            self.server.endpoints().oauth,
            CLIENT_ID,
            Some(CLIENT_SECRET.into()),
        );
        self.runtime
            .block_on(oauth.revoke(&grant))
            .expect("revoked");
    }

    /// Launches Exo, showing consent in `browser`.
    pub fn launch(&self, browser: Browser) -> Harness<'static, App> {
        let (client, dir, secrets) = (self.client(), self.dir.clone(), self.secrets.clone());
        let open = move || Auth::open(client.clone(), &dir, secrets.clone());
        self.launch_with(
            SignIn::new(open, &self.dir.join("stores"), browser).expect("sign-in runtime"),
        )
    }

    pub fn launch_with(&self, sign_in: SignIn) -> Harness<'static, App> {
        self.launch_at(
            sign_in,
            exo::Clock::fixed(mock_servers::Config::default().now),
        )
    }

    /// Launches Exo, dated by `clock`.
    pub fn launch_at(&self, sign_in: SignIn, clock: exo::Clock) -> Harness<'static, App> {
        let assets = exo::assets_dir();
        let mut harness = Harness::builder()
            .with_size([1280.0, 800.0])
            .with_os(egui::os::OperatingSystem::Mac)
            .with_step_dt(FRAME as f32)
            .build_eframe(move |cc| {
                App::new(cc, &assets, Start::SignIn(sign_in), clock).expect("launches")
            });
        harness.run_steps(2);
        harness
    }
}

/// A browser that approves: it loads the consent URL, which the mock answers with a redirect to
/// Exo's loopback listener.
pub fn approving() -> Browser {
    browser(Clone::clone)
}

/// A browser that loads what `visit` makes of the consent URL.
pub fn browser(visit: impl Fn(&Url) -> Url + Send + Sync + 'static) -> Browser {
    Arc::new(move |url| {
        let target = visit(url);
        tokio::spawn(async move {
            let _ = reqwest::get(target).await;
        });
        Ok(())
    })
}

/// Runs frames until `done` holds, without letting egui's virtual clock race ahead of wall time
/// while waiting on background sign-in or sync work under parallel test load.
pub fn run_until(harness: &mut Harness<'_, App>, what: &str, done: impl Fn(&App) -> bool) {
    let started = Instant::now();
    let mut last_tick = started;
    while !done(harness.state()) {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "timed out waiting for {what}; {}",
            state_of(harness.state())
        );
        if last_tick.elapsed() < Duration::from_secs_f64(FRAME) {
            let now = harness.ctx.input(|i| i.time);
            harness.input_mut().time = Some(now);
            harness.run_steps(1);
            harness.input_mut().time = None;
        } else {
            last_tick = Instant::now();
            harness.run_steps(1);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What the app shows, for a wait that timed out.
pub fn state_of(app: &App) -> String {
    let Some(mail) = app.mail() else {
        return "no mail screen".to_owned();
    };
    format!(
        "alert {:?}, prompt {:?}, add calendar {:?}, answer {:?}, toast {:?}, hint {:?}, \
         thread open {}, invite focused {:?}, can focus invite {:?}, thread region {:?}, \
         focused message {:?}",
        mail.alert(),
        mail.calendar_prompt(),
        mail.calendar_add_calendar(),
        mail.invite_answer(),
        mail.toast_text(),
        mail.hint_text(),
        mail.thread().is_some(),
        mail.thread().map(exo::thread::ThreadView::invite_focused),
        mail.thread().map(exo::thread::ThreadView::can_focus_invite),
        mail.thread().map(exo::thread::ThreadView::region),
        mail.thread().and_then(exo::thread::ThreadView::focused),
    )
}

pub fn press(harness: &mut Harness<'_, App>, key: Key) {
    press_with(harness, key, Modifiers::NONE);
}

pub fn press_with(harness: &mut Harness<'_, App>, key: Key, modifiers: Modifiers) {
    let event = |pressed| Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    };
    harness.input_mut().events.push(event(true));
    harness.run_steps(1);
    harness.input_mut().events.push(event(false));
    harness.run_steps(1);
}

pub fn click(harness: &mut Harness<'_, App>, at: Pos2) {
    for to in [at - vec2(5.0, 0.0), at] {
        harness.input_mut().events.push(Event::PointerMoved(to));
        harness.run_steps(1);
    }
    for pressed in [true, false] {
        harness.input_mut().events.push(Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        harness.run_steps(1);
    }
}

pub fn type_text(harness: &mut Harness<'_, App>, text: &str) {
    for ch in text.chars() {
        harness.input_mut().events.push(Event::Text(ch.to_string()));
        harness.run_steps(1);
    }
}

/// Runs frames until nothing is in flight.
pub fn settle(harness: &mut Harness<'_, App>) {
    run_until(harness, "quiet", App::is_idle);
    harness.run_steps(5);
}
