//! Fake AI tools for tests: small `#!/bin/sh` scripts written into a temporary folder, so the
//! real starting and killing code runs. No test starts the real `claude` or `codex`. What the
//! fakes print is what the real tools were seen to print on 2026-12-05 (Claude Code 2.1.337,
//! Codex 0.154.0).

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

/// What a fake Codex does first, as the real one does: it writes its arguments to `$HOME/args`,
/// one a line, and its standard input to `$HOME/stdin`, then prints its banner and the request
/// it was given to standard error.
const CODEX_STARTS: &str = r#"for arg in "$@"; do printf '%s\n' "$arg"; done > "$HOME/args"
cat > "$HOME/stdin"
cat >&2 <<'BANNER'
Reading additional input from stdin...
OpenAI Codex v0.154.0
--------
workdir: /private/tmp/x
model: gpt-6-astra
provider: openai
approval: never
sandbox: read-only
reasoning effort: none
reasoning summaries: none
session id: 01a24703-6dbc-7b60-9067-c90b764977a3
--------
user
BANNER
cat "$HOME/stdin" >&2
echo >&2"#;

/// What the real Codex prints to standard error, twice, when asked for a model it doesn't have.
pub const CODEX_NO_SUCH_MODEL: &str = r#"warning: Model metadata for `no-such-model-xyz` not found. Defaulting to fallback metadata; this can degrade performance and cause issues.
ERROR: {"type":"error","status":400,"error":{"type":"invalid_request_error","message":"The 'no-such-model-xyz' model is not supported when using Codex with a ChatGPT account.","code":"model_not_found","param":null},"sequence_number":2}
ERROR: {"type":"error","status":400,"error":{"type":"invalid_request_error","message":"The 'no-such-model-xyz' model is not supported when using Codex with a ChatGPT account.","code":"model_not_found","param":null},"sequence_number":2}"#;

/// The reason in [`CODEX_NO_SUCH_MODEL`].
pub const NO_SUCH_MODEL: &str =
    "The 'no-such-model-xyz' model is not supported when using Codex with a ChatGPT account.";

/// A fake Codex that answers `He and I go.` in the file it is told to write, after its banner
/// and the request, and with its closing lines after them. It writes its arguments to
/// `$HOME/args`, one a line, and its standard input to `$HOME/stdin`.
pub fn codex_answers() -> String {
    format!(
        "{CODEX_STARTS}\nprintf 'codex\\nHe and I go.\\ntokens used\\n4,156\\n' >&2\n\
         printf ' He and I go. \\n' > answer.txt"
    )
}

/// A fake Codex that fails as the real one does: after its banner and the request it prints
/// `said` to standard error, writes no answer and exits 1. `said` is one or more whole lines,
/// such as `ERROR: usage limit reached`, none of them the word `SAID`.
pub fn codex_fails(said: &str) -> String {
    format!("{CODEX_STARTS}\ncat >&2 <<'SAID'\n{said}\nSAID\nexit 1")
}

/// The text inside the frame of a message for a tool with no system prompt, such as Codex was
/// given on standard input, and the frame's tag. Panics unless the message is the instructions
/// (whose first line is `instructions`), then the text between a pair of tags that are `text-`
/// and 8 lower-case hex digits, the closing one ending the message.
pub fn framed<'m>(message: &'m str, instructions: &str) -> (&'m str, &'m str) {
    assert!(
        message.starts_with(&format!("{instructions}\n\n")),
        "{message}"
    );
    let (rest, close) = message.rsplit_once('\n').expect("more than one line");
    let tag = close
        .strip_prefix("</")
        .and_then(|close| close.strip_suffix('>'))
        .unwrap_or_else(|| panic!("no closing tag ends {message:?}"));
    let hex = tag.strip_prefix("text-").expect("the tag starts `text-`");
    assert!(
        hex.len() == 8 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "{tag}"
    );
    let (_, inside) = rest
        .split_once(&format!("<{tag}>\n"))
        .expect("the opening tag is on a line of its own");
    (tag, inside)
}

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
        path: "/usr/bin:/bin".into(),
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
