//! Fake AI tools for tests: small `#!/bin/sh` scripts written into a temporary folder, so the
//! real starting and killing code runs. No test starts the real `claude`, `codex` or `opencode`.

// Each test file uses its own part of these helpers.
#![allow(dead_code)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use exo_ai::run::Env;

/// How long [`wait_for`] waits. Far longer than anything here takes, for a busy machine.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// A fake that never exits on its own. It starts a child, writes the child's process number to
/// `$HOME/child`, and waits for it.
pub const HANGS: &str = r#"sleep 300 &
echo $! > "$HOME/child"
wait"#;

/// A fake Claude Code that answers with its standard input. It writes its arguments to
/// `$HOME/args`, one a line, and prints warnings before the JSON. The text it is given must be
/// plain enough to sit inside a JSON string.
pub const CLAUDE_REPEATS: &str = r#"for arg in "$@"; do printf '%s\n' "$arg"; done > "$HOME/args"
text=$(cat)
echo "warning: a new version is out" >&2
echo "a warning before the answer"
printf '{"is_error":false,"result":" %s "}\n' "$text""#;

/// A fake Claude Code that isn't signed in, as the real one says it.
pub const CLAUDE_SIGNED_OUT: &str = r#"cat > /dev/null
printf '{"is_error":true,"result":"Not logged in · Please run /login"}\n'
exit 1"#;

/// A fake Codex that answers `He and I go.` in the file it is told to write. It writes its
/// arguments to `$HOME/args`, one a line, and its standard input to `$HOME/stdin`.
pub const CODEX_ANSWERS: &str = r#"for arg in "$@"; do printf '%s\n' "$arg"; done > "$HOME/args"
cat > "$HOME/stdin"
echo "OpenAI Codex (fake)" >&2
printf ' He and I go. \n' > answer.txt"#;

/// Writes a fake tool: a shell script named `name` in `dir`, which the user may run, whose
/// commands are `body`. Returns its path.
pub fn tool(dir: &Path, name: &str, body: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// The environment a fake is started with: `home` as its home folder, a made-up user, and a
/// `PATH` of only the system's own folders.
pub fn env(home: &Path) -> Env {
    Env {
        home: home.to_path_buf(),
        user: "maya".to_owned(),
        path: exo_ai::find::tool_path(&[]),
    }
}

/// Looks every few milliseconds until `look` finds something, and panics after [`PATIENCE`].
pub async fn wait_for<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let give_up = Instant::now() + PATIENCE;
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(Instant::now() < give_up, "gave up waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The process number a fake wrote to `file`, once all of it is there.
pub fn pid_in(file: &Path) -> Option<i32> {
    let written = std::fs::read_to_string(file).ok()?;
    // The line's end is written last, so a number without one may be half a number.
    written.strip_suffix('\n')?.trim().parse().ok()
}

/// Whether process `pid` is still there. A killed process counts until the system has cleared
/// it away, so wait for this with [`wait_for`] instead of asking once.
pub fn is_running(pid: i32) -> bool {
    // SAFETY: signal 0 sends nothing. It only asks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Waits until process `pid` is gone.
pub async fn gone(pid: i32) {
    wait_for("the process to be gone", || {
        (!is_running(pid)).then_some(())
    })
    .await;
}
