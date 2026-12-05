//! Where recordings go and which display is recorded, in `recording.json`.
//!
//! Like the downloads folder, it's one choice for the whole app, kept in the state folder and
//! carried by the app's [`egui::Context`]. The recorder runs with no egui frame, so the context
//! carries a [`Shared`] handle that the recorder keeps a clone of: a change made through either
//! is seen by both.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use egui::{Context, Id};

use crate::downloads::Error;

/// The file in the state folder.
const FILE_NAME: &str = "recording.json";

/// What the file holds, under `folder` and `display`.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    /// The folder chosen for recordings.
    folder: Option<PathBuf>,
    /// The `CGDirectDisplayID` of the display chosen to record.
    display: Option<u32>,
}

/// The choices and where they're kept.
#[derive(Debug, Default)]
struct Inner {
    /// `recording.json`. `None` keeps a change for this run only (screenshots and tests).
    file: Option<PathBuf>,
    /// The folder chosen, or `None` for `~/Movies/Exo Recordings`.
    folder: Option<PathBuf>,
    /// The display chosen, or `None` for the main one.
    display: Option<u32>,
}

impl Inner {
    /// Writes `folder` and `display` to the file, when there is one.
    fn save(&self, folder: Option<&Path>, display: Option<u32>) -> std::io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let saved = Saved {
            folder: folder.map(Path::to_path_buf),
            display,
        };
        let json = serde_json::to_vec_pretty(&saved).expect("the settings always serialize");
        fastframe_file::write(file, json)
    }
}

/// The same settings for code with no egui frame (the recorder). Every clone, and the app's
/// [`egui::Context`], share one copy.
#[derive(Clone, Debug, Default)]
pub(crate) struct Shared {
    /// The one copy.
    inner: Arc<Mutex<Inner>>,
}

impl Shared {
    /// The settings, whatever happened to a thread that held them.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where recordings go now: the folder chosen, or `~/Movies/Exo Recordings`.
    pub(crate) fn folder(&self) -> PathBuf {
        self.lock().folder.clone().unwrap_or_else(default_folder)
    }

    /// The display to record, or `None` for the main one.
    pub(crate) fn display(&self) -> Option<u32> {
        self.lock().display
    }

    /// Makes `display` the one recorded (`None` is the main one), and saves it. A choice that
    /// can't be saved still holds for this run.
    pub(crate) fn choose_display(&self, display: Option<u32>) {
        let mut inner = self.lock();
        if let Err(error) = inner.save(inner.folder.as_deref(), display) {
            log::warn!("saving the display to record: {error}");
        }
        inner.display = display;
    }

    /// Makes `folder` where recordings go, and saves it. See [`choose`].
    fn choose(&self, folder: PathBuf) -> Result<(), Error> {
        let folder = std::path::absolute(&folder).unwrap_or(folder);
        if inside_app(&folder) {
            return Err(Error::InsideApp(folder));
        }
        let mut inner = self.lock();
        inner.save(Some(folder.as_path()), inner.display)?;
        inner.folder = Some(folder);
        Ok(())
    }
}

/// Where the context keeps its [`Shared`].
fn id() -> Id {
    Id::new("exo::recording::settings")
}

/// Reads the settings saved in `state` (the state folder) into `ctx`'s app. A file that can't be
/// read, or a folder inside the app, is `~/Movies/Exo Recordings` and the main display.
pub(crate) fn install(ctx: &Context, state: &Path) {
    let file = state.join(FILE_NAME);
    let saved = match std::fs::read(&file) {
        Ok(bytes) => serde_json::from_slice::<Saved>(&bytes).unwrap_or_else(|error| {
            log::warn!("ignoring {}: {error}", file.display());
            Saved::default()
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Saved::default(),
        Err(error) => {
            log::warn!("reading {}: {error}", file.display());
            Saved::default()
        }
    };
    let shared = Shared {
        inner: Arc::new(Mutex::new(Inner {
            file: Some(file),
            folder: saved.folder.filter(|folder| !inside_app(folder)),
            display: saved.display,
        })),
    };
    ctx.data_mut(|data| data.insert_temp(id(), shared));
}

/// The settings `ctx`'s app carries, for the recorder to keep. Before [`install`] it's a copy
/// that lasts for this run only.
pub(crate) fn shared(ctx: &Context) -> Shared {
    ctx.data_mut(|data| data.get_temp_mut_or_default::<Shared>(id()).clone())
}

/// Where recordings go when no folder is chosen: `~/Movies/Exo Recordings`. It isn't made here.
/// With no home folder it's under `/`, where a recording fails to start rather than land
/// somewhere unexpected.
fn default_folder() -> PathBuf {
    crate::downloads::downloads_folder()
        .map_or_else(
            || PathBuf::from("/Movies"),
            |downloads| downloads.with_file_name("Movies"),
        )
        .join("Exo Recordings")
}

/// Where recordings go now: the folder chosen, or `~/Movies/Exo Recordings`.
pub(crate) fn folder(ctx: &Context) -> PathBuf {
    shared(ctx).folder()
}

/// Makes `folder` where recordings go, and saves it.
///
/// # Errors
/// [`Error::InsideApp`] for a folder inside Exo itself, and [`Error::Save`] when the choice can't
/// be written. Either way nothing changes.
pub(crate) fn choose(ctx: &Context, folder: PathBuf) -> Result<(), Error> {
    shared(ctx).choose(folder)
}

/// Whether `folder` is Exo's app bundle or inside it, since a recording must never be written
/// into the app. The same check as the downloads folder's.
fn inside_app(folder: &Path) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let bundle = exe.ancestors().find(|ancestor| {
        ancestor
            .extension()
            .is_some_and(|extension| extension == "app")
    });
    let install = exe.parent();
    [bundle, install]
        .into_iter()
        .flatten()
        .any(|root| folder.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state folder of `test`'s own.
    fn state(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "exo-recording-settings-{test}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("a temp folder");
        dir
    }

    #[test]
    fn the_folder_defaults_to_movies_exo_recordings() {
        let dir = state("default");
        let ctx = Context::default();
        install(&ctx, &dir);
        let downloads = crate::downloads::downloads_folder().expect("a home folder");
        let home = downloads.parent().expect("Downloads is in the home folder");
        let movies = home.join("Movies").join("Exo Recordings");
        assert_eq!(folder(&ctx), movies);
        assert_eq!(shared(&ctx).folder(), movies, "the recorder's too");
        assert_eq!(shared(&ctx).display(), None, "the main display");
        assert!(
            !dir.join(FILE_NAME).exists(),
            "nothing is written until something is chosen"
        );
        assert_eq!(
            folder(&Context::default()),
            movies,
            "and before the settings are read"
        );
        std::fs::remove_dir_all(dir).expect("cleans up");
    }

    #[test]
    fn a_chosen_folder_is_kept_across_launches() {
        let dir = state("chosen");
        let ctx = Context::default();
        install(&ctx, &dir);
        let recorder = shared(&ctx);
        let desktop = crate::downloads::desktop_folder().expect("a home folder");
        choose(&ctx, desktop.clone()).expect("saves");
        assert_eq!(folder(&ctx), desktop);
        assert_eq!(recorder.folder(), desktop, "the recorder sees it at once");

        recorder.choose_display(Some(7));
        assert_eq!(
            shared(&ctx).display(),
            Some(7),
            "the recorder's choice reaches Settings"
        );
        shared(&ctx).choose_display(Some(9));
        assert_eq!(recorder.display(), Some(9), "and Settings' the recorder");

        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join(FILE_NAME)).expect("written"))
                .expect("JSON");
        assert_eq!(
            json["folder"],
            desktop.to_string_lossy().as_ref(),
            "the folder's key"
        );
        assert_eq!(json["display"], 9, "the display's key");

        let relaunched = Context::default();
        install(&relaunched, &dir);
        assert_eq!(folder(&relaunched), desktop, "read back at the next launch");
        assert_eq!(shared(&relaunched).display(), Some(9));

        shared(&relaunched).choose_display(None);
        let again = Context::default();
        install(&again, &dir);
        assert_eq!(shared(&again).display(), None, "back to the main display");
        assert_eq!(folder(&again), desktop, "and the folder stays");
        std::fs::remove_dir_all(dir).expect("cleans up");
    }

    #[test]
    fn a_folder_inside_the_app_is_refused() {
        let dir = state("inside");
        let ctx = Context::default();
        install(&ctx, &dir);
        let default = folder(&ctx);
        let exe = std::env::current_exe().expect("the test binary");
        let inside = exe.parent().expect("its folder").join("recordings");
        assert!(matches!(
            choose(&ctx, inside.clone()),
            Err(Error::InsideApp(_))
        ));
        assert_eq!(folder(&ctx), default, "nothing changed");
        assert!(!dir.join(FILE_NAME).exists(), "and nothing was saved");

        let saved = Saved {
            folder: Some(inside),
            display: Some(3),
        };
        let json = serde_json::to_vec(&saved).expect("serializes");
        std::fs::write(dir.join(FILE_NAME), json).expect("a hand-edited file");
        let relaunched = Context::default();
        install(&relaunched, &dir);
        assert_eq!(
            folder(&relaunched),
            default,
            "nor is one read from the file"
        );
        assert_eq!(
            shared(&relaunched).display(),
            Some(3),
            "its display still counts"
        );
        std::fs::remove_dir_all(dir).expect("cleans up");
    }
}
