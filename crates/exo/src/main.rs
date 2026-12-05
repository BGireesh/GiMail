//! The Exo desktop app.

use std::sync::Arc;

use anyhow::Context as _;
use exo::desktop::{self, Desktop, Launcher, Opening, Placement, Unclaimed};
use exo::notifications::{self, Notifier};
use exo::sign_in::{self, SignIn};
use exo_auth::{Auth, ClientConfig, MemorySecrets};

/// Where Exo keeps its files: `~/Library/Application Support/Exo` on macOS.
const DIRS: fastframe_dirs::App = fastframe_dirs::App::new("exo", "", "", "Exo");

/// mock-servers takes any OAuth client.
const MOCK_CLIENT_ID: &str = "exo-dev.apps.googleusercontent.com";
const MOCK_CLIENT_SECRET: &str = "GOCSPX-mock-servers";
const MOCK_MICROSOFT_CLIENT_ID: &str = "exo-dev-microsoft";

/// Where real API keys are kept: the login keychain.
#[cfg(target_os = "macos")]
fn key_store() -> Arc<dyn exo_ai::KeyStore> {
    Arc::new(exo_ai::key::KeychainKeys)
}

/// No keychain off macOS, so keys last for the run.
#[cfg(not(target_os = "macos"))]
fn key_store() -> Arc<dyn exo_ai::KeyStore> {
    Arc::new(exo_ai::MemoryKeys::default())
}

/// The user Exo runs as: `USER`, then `LOGNAME`, then `account`, which asks the system. A name
/// that is set and empty counts as not set, so the answer is never empty.
fn user_name(
    named: [Option<String>; 2],
    account: impl FnOnce() -> Option<String>,
) -> Option<String> {
    named
        .into_iter()
        .flatten()
        .find(|name| !name.is_empty())
        .or_else(account)
        .filter(|name| !name.is_empty())
}

/// The name of the account this process runs as, as the system's user database has it.
#[cfg(target_os = "macos")]
fn account_name() -> Option<String> {
    let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut text: [libc::c_char; 1024] = [0; 1024];
    let mut found = std::ptr::null_mut();
    // SAFETY: `record` and `text` are this call's own, and `text` is as long as it says. The
    // call writes the record into them and sets `found` to `record` or to null.
    let failed = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            record.as_mut_ptr(),
            text.as_mut_ptr(),
            text.len(),
            &raw mut found,
        )
    };
    if failed != 0 || found.is_null() {
        return None;
    }
    // SAFETY: the call succeeded and `found` isn't null, so it points at `record`, whose name is
    // a C string inside `text`. Both are alive here.
    let name = unsafe { std::ffi::CStr::from_ptr((*found).pw_name) };
    Some(name.to_str().ok()?.to_owned())
}

/// Off macOS the environment is all there is to ask.
#[cfg(not(target_os = "macos"))]
fn account_name() -> Option<String> {
    None
}

/// The folders AI tools are looked for in. On mock-servers there are none, so a run against the
/// mock never finds, checks or starts a tool that is really installed.
fn tool_folders(mock: bool, home: &std::path::Path) -> Vec<std::path::PathBuf> {
    if mock {
        Vec::new()
    } else {
        exo_ai::find::folders(home)
    }
}

/// The app's one handle on the AI settings kept in `state`, whose checks and tests run on
/// `runtime`. Every change to them asks `ctx` for a frame, so what shows is never stale. On
/// mock-servers (`mock`) its keys die with the run, the providers are the mock's, and no tool is
/// looked for. `None` when the Mac doesn't say where the home folder is or who the user is, and
/// Settings then has no AI.
fn ai_settings(
    state: &std::path::Path,
    mock: Option<&url::Url>,
    runtime: tokio::runtime::Handle,
    ctx: egui::Context,
) -> Option<exo_ai::Ai> {
    let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) else {
        log::warn!("HOME isn't set, so Settings has no AI");
        return None;
    };
    let home = std::path::PathBuf::from(home);
    // A tool needs `USER` to find its own sign-in.
    let named = ["USER", "LOGNAME"].map(|name| std::env::var(name).ok());
    let Some(user) = user_name(named, account_name) else {
        log::warn!("the system doesn't say who the user is, so Settings has no AI");
        return None;
    };
    let keys: Arc<dyn exo_ai::KeyStore> = match mock {
        Some(_) => Arc::new(exo_ai::MemoryKeys::default()),
        None => key_store(),
    };
    let endpoints = match mock {
        Some(origin) => exo_ai::Endpoints::mock(origin.as_str()),
        None => exo_ai::Endpoints::real(),
    };
    Some(exo_ai::Ai::load(exo_ai::Config {
        state: state.to_owned(),
        folders: tool_folders(mock.is_some(), &home),
        home,
        user,
        keys,
        endpoints,
        runtime,
        status_limit: exo_ai::tools::STATUS_LIMIT,
        ask_limit: exo_ai::tools::ASK_LIMIT,
        // The checks and tests end off the main thread, and the page is drawn from what they
        // found.
        changed: Arc::new(move || ctx.request_repaint()),
    }))
}

fn main() -> anyhow::Result<()> {
    // This goes first. An update's helper runs here and exits, and a relaunch's update flags
    // come off.
    let launch = fastframe_update::intercept(&exo::update::CONFIG);
    let arguments: Vec<String> = launch
        .arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    // The helper of an earlier Exo asks a download its version before installing it.
    if arguments
        .get(1)
        .is_some_and(|argument| argument == "--version")
    {
        println!("{}", exo::update::version());
        return Ok(());
    }
    fastframe_titlebar::init();
    exo::format::locale::install(exo::format::locale::Locale::system());
    let assets = exo::assets_dir();
    let dirs = DIRS
        .discover(|_, _| Ok(()))
        .dirs
        .context("finding Exo's folders")?;
    // `EXO_MOCK_SERVERS=http://127.0.0.1:8787/` signs in against a running mock server instead of
    // Google. Its grants and mail die with it, so the account list and the accounts' stores go
    // in a folder that lasts this run only, away from the real ones.
    let mock = std::env::var("EXO_MOCK_SERVERS")
        .ok()
        .map(|origin| origin.parse::<url::Url>())
        .transpose()
        .context("EXO_MOCK_SERVERS isn't a URL")?;
    // One Exo at a time. One on mock-servers runs beside the real one.
    let launcher = Launcher::default();
    let claimed = desktop::claim(
        mock.as_ref().map(url::Url::as_str),
        desktop::launch_url(arguments.iter().cloned()),
        &launcher,
    );
    // The log file starts afresh each run, so only the running Exo on real mail keeps one. A
    // later launch, or one on mock-servers, would start the running Exo's file over.
    exo::logging::init(
        exo::logging::folder()
            .filter(|_| claimed.is_ok() && mock.is_none())
            .as_deref(),
    );
    if let Some(failure) = &launch.failure {
        log::warn!("the update didn't install, so the previous Exo is back: {failure}");
    }
    let _instance = match claimed {
        Ok(guard) => guard,
        Err(Unclaimed::HandedOver) => return Ok(()),
        Err(error) => {
            log::error!("{error}");
            return Ok(());
        }
    };
    // Exo.app run from outside an Applications folder offers to move there, before its window.
    #[cfg(target_os = "macos")]
    if mock.is_none()
        && desktop::applications::offer(&dirs.state) != desktop::applications::Moved::Stay
    {
        return Ok(());
    }
    // Exo updates itself, but not on mock-servers. An update an earlier run downloaded installs now,
    // before anything opens, and the updated Exo opens in this launch's place, with its arguments.
    let updater = mock.is_none().then(exo::update::updater).flatten();
    if let Some(updater) = &updater
        && exo::update::install_kept(updater, arguments.iter().skip(1).cloned().collect())
    {
        return Ok(());
    }
    let mock_state = mock
        .is_some()
        .then(|| std::env::temp_dir().join(format!("exo-mock-servers-{}", std::process::id())));
    if let Some(dir) = &mock_state {
        // A crashed run's, should its process ID come round again.
        let _ = std::fs::remove_dir_all(dir);
    }
    let state = mock_state.clone().unwrap_or_else(|| dirs.state.clone());
    exo::mail_client::listen(launcher.clone());
    desktop::menu::install(launcher.clone());
    // Only an app bundle's notifications show (Exo.app). A bare binary posts none.
    let notifier = notifications::bundle_id().and_then(|id| {
        Notifier::new(&id, launcher.clone())
            .inspect_err(|error| log::warn!("notifications: {error}"))
            .ok()
    });
    let updates = updater.map(|updater| {
        let updates = exo::update::Updates::start(updater, launcher.clone(), notifier.clone());
        launcher.set_updates(updates.clone());
        if launch.error.is_some() {
            updates.restored();
        }
        updates
    });
    // Restarted to install an update, Exo leaves the app in front there. The update waits for
    // word that its window is up.
    let updated = arguments
        .iter()
        .any(|argument| argument == exo::update::UPDATED);
    let receipt = std::rc::Rc::new(std::cell::Cell::new(launch.receipt));
    // The window opens where it was left, minimized when macOS opened Exo at login. That's known
    // only as the window is made, while macOS hands Exo the event it launched it with.
    let placement = Placement::load(&state);
    let options = || {
        let mut options = exo::native_options();
        options.viewport = placement.apply(options.viewport);
        options.window_builder = Some(Box::new(|builder| Opening::launch().apply(builder)));
        options.event_loop_builder = Some(Box::new(move |builder| {
            desktop::menu::without_winit_menu(builder);
            if updated {
                desktop::without_activating(builder);
            }
        }));
        options
    };
    // AI's sign-in checks and tests run on a thread of their own. The accounts' runtime is made
    // with sign-in, inside the app, where this can't reach it.
    let ai_runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("ai")
        .enable_all()
        .build()
        .context("starting the AI runtime")?;
    let ai_handle = ai_runtime.handle().clone();
    let result = fastframe_graphics::Graphics::new("Exo")
        .run_native(options, || {
            let (assets, config, state, mock) = (
                assets.clone(),
                dirs.config.clone(),
                state.clone(),
                mock.clone(),
            );
            let (launcher, placement, notifier, updates, receipt) = (
                launcher.clone(),
                placement.clone(),
                notifier.clone(),
                updates.clone(),
                receipt.clone(),
            );
            let ai_handle = ai_handle.clone();
            Box::new(move |cc| {
                exo::mail_client::ready();
                // Exo.app's first run on real mail makes it the default email app.
                if mock.is_none() {
                    exo::mail_client::claim_on_first_run(&state);
                }
                // `Warn Before Quitting`, which the quit alert and the settings menu share.
                let quit_warning = desktop::QuitWarning::load(&state);
                // The AI settings, which every window and account shares.
                let ai = ai_settings(&state, mock.as_ref(), ai_handle, cc.egui_ctx.clone());
                let zoom = exo::zoom::Zoom::load(&state);
                // The tabs open where the last run left them, kept beside the window's place.
                let tabs = state.clone();
                desktop::confirm_quit(quit_warning.clone());
                // Where attachments download to, for every account.
                exo::downloads::install(&cc.egui_ctx, &state);
                // The record item in the menu bar and ⌃⌥⌘R. A run on mock-servers has
                // neither, so it puts nothing in the menu bar.
                if mock.is_none() {
                    exo::recording::install(&cc.egui_ctx, &state, exo::Clock::system());
                }
                // Find's text, shared with other apps through the macOS find pasteboard.
                exo::find::share_find_text(&cc.egui_ctx, exo::find::Pasteboard::System);
                let stores = state.join("accounts");
                let open: Box<dyn Fn() -> Result<Auth, exo_auth::Error>> = match mock {
                    Some(origin) => Box::new(move || {
                        let client = ClientConfig::new(
                            MOCK_CLIENT_ID,
                            MOCK_CLIENT_SECRET,
                            gmail::Endpoints::mock(&origin),
                        )
                        .with_microsoft(exo_auth::MicrosoftClient::new(
                            MOCK_MICROSOFT_CLIENT_ID,
                            outlook::Endpoints::mock(&origin),
                        ));
                        Auth::open(client, &state, MemorySecrets::default())
                    }),
                    None => Box::new(move || {
                        Auth::open(ClientConfig::load(&config)?, &state, exo_auth::Keychain)
                    }),
                };
                let mut sign_in = SignIn::new(open, &stores, Arc::new(sign_in::system_browser))?;
                sign_in.set_power(exo::power::PowerSource::watch());
                let mut app = exo::App::new(
                    cc,
                    &assets,
                    exo::Start::SignIn(sign_in),
                    exo::Clock::system(),
                )?;
                app.set_desktop(Desktop::new(
                    &cc.egui_ctx,
                    launcher,
                    placement,
                    Opening::launch(),
                ));
                app.set_quit_warning(quit_warning);
                if let Some(ai) = ai {
                    app.set_ai(ai);
                }
                app.set_zoom(zoom);
                app.keep_tabs(&cc.egui_ctx, &tabs);
                if let Some(notifier) = notifier {
                    app.set_notifier(notifier);
                }
                if let Some(updates) = updates {
                    app.set_updates(updates);
                }
                if let Some(receipt) = receipt.take() {
                    app.set_update_receipt(receipt);
                }
                Ok(Box::new(app))
            })
        })
        .map_err(|error| anyhow::anyhow!("{error}"));
    // Quitting on macOS ends the process inside the event loop, which drops the app and never
    // gets here: the app's `Drop` is what stops AI and kills a tool still running
    // (`exo_ai::Ai::stop`). Where the loop does return, what is left of the runtime goes without
    // waiting on the Keychain.
    ai_runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    if let Some(dir) = &mock_state {
        let _ = std::fs::remove_dir_all(dir);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(name: &str) -> Option<String> {
        Some(name.to_owned())
    }

    #[test]
    fn the_user_is_the_first_name_that_isn_t_empty() {
        let unasked = || -> Option<String> { panic!("the environment had the name") };
        assert_eq!(
            user_name([name("maya"), name("root")], unasked),
            name("maya")
        );
        assert_eq!(user_name([None, name("maya")], unasked), name("maya"));
        // Set and empty is not set.
        assert_eq!(user_name([name(""), name("maya")], unasked), name("maya"));
        assert_eq!(
            user_name([name(""), name("")], || name("maya")),
            name("maya")
        );
        assert_eq!(user_name([None, None], || name("maya")), name("maya"));
        // Nobody knows: no user, and never an empty one.
        assert_eq!(user_name([None, None], || None), None);
        assert_eq!(user_name([name(""), None], || name("")), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_system_knows_who_runs_the_tests() {
        let account = account_name().expect("the tests run as some user");
        // Only that it has one: `USER` is whatever started the tests chose to say.
        assert!(!account.is_empty());
    }

    #[test]
    fn on_mock_servers_no_tool_is_looked_for() {
        let home = std::path::Path::new("/Users/maya");
        assert_eq!(tool_folders(true, home), Vec::<std::path::PathBuf>::new());
        assert!(!tool_folders(false, home).is_empty());
    }
}
