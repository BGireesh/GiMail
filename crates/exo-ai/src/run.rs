//! Starting a program, giving it standard input, reading what it prints, and stopping it.
//!
//! A tool is shut in: it runs in a new empty folder, gets three environment variables and none of
//! Exo's own, and is in its own process group, so it and anything it started can be killed
//! together. Nothing here knows which tool it runs; [`crate::tools`] builds the commands.
//!
//! Every group that is running is also on one list for the whole process, so [`kill_all`] can
//! stop them when the app quits without its futures being dropped.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

/// The most a program may print to standard output, in bytes. More fails the run.
pub const MAX_ANSWER: usize = 1 << 20;

/// The longest line [`stream`] passes on, in bytes without its line end. A longer one fails the
/// run.
pub const MAX_LINE: usize = 4 << 20;

/// The most of a program's standard error that is kept, in bytes: its end. What came before is
/// read and thrown away, and never fails the run. Codex repeats the whole request there before
/// anything it has to say, so the end is where a failure's reason is.
pub const MAX_ERROR: usize = 64 * 1024;

/// How long the program's output is still read after the program itself has exited. Something it
/// started and left running somewhere [`run`] can't kill may hold the output open for good.
pub const GRACE: Duration = Duration::from_secs(2);

/// How much is read from a pipe at a time.
const CHUNK: usize = 16 * 1024;

/// How often [`kill_all`] tries to remove a folder.
const REMOVE_TRIES: usize = 5;

/// How long [`kill_all`] waits between two tries.
const REMOVE_PAUSE: Duration = Duration::from_millis(20);

/// The process group of every program running now, with the folder it runs in. A group is put
/// here as its program starts and taken off as its [`Group`] kills it.
static LIVE: Mutex<BTreeMap<libc::pid_t, PathBuf>> = Mutex::new(BTreeMap::new());

/// What [`run`] gives [`run_unless`]: nothing is ever being stopped.
static NEVER: AtomicBool = AtomicBool::new(false);

fn live() -> MutexGuard<'static, BTreeMap<libc::pid_t, PathBuf>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Kills every program [`run`] has running in this process, from any `Ai` and any thread, and
/// removes the folders they ran in as far as that can be done. It returns once the signals are
/// sent and the folders were tried, which for a program that was writing as it was killed takes
/// a few tries and some hundredths of a second. Calling it twice, or with nothing running, does
/// nothing more.
///
/// This is for quitting: the app's futures aren't dropped then, so nothing else would kill the
/// tools. A [`run`] whose program is killed here ends as it does when a signal ends its program.
pub fn kill_all() {
    let killed = {
        // The list stays locked, so no program starts and no group's number is given up
        // meanwhile.
        let mut live = live();
        let killed = std::mem::take(&mut *live);
        for leader in killed.keys() {
            // SAFETY: `killpg` only sends a signal. `leader` leads a group this process started
            // and hasn't finished with, so the signal can't reach Exo or a stranger.
            unsafe { libc::killpg(*leader, libc::SIGKILL) };
        }
        killed
    };
    // Only this user could write there, and a run that still wants it is being stopped.
    for dir in killed.values() {
        remove_folder(dir);
    }
}

/// Removes `dir` and all in it, trying again a few times: a program killed a moment ago may
/// still have been writing there, and a folder that gets a new file while it is emptied can't
/// be removed. What is still there after the last try is left.
fn remove_folder(dir: &Path) {
    for tries_left in (0..REMOVE_TRIES).rev() {
        let gone = match std::fs::remove_dir_all(dir) {
            Ok(()) => true,
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        };
        if gone || tries_left == 0 {
            return;
        }
        std::thread::sleep(REMOVE_PAUSE);
    }
}

/// The whole environment a program is started with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Env {
    /// `HOME`: the user's home folder, where the tools keep their sign-in.
    pub home: PathBuf,
    /// `USER`. Claude Code can't read its sign-in without it.
    pub user: String,
    /// `PATH`, from [`crate::find::tool_path`].
    pub path: OsString,
}

/// A program to run once.
#[derive(Clone, PartialEq, Eq)]
pub struct Program {
    /// The program's file.
    pub path: PathBuf,
    /// Its arguments. Every program on the Mac can see these while it runs.
    pub args: Vec<OsString>,
    /// What to write to its standard input before closing it. `None` gives it an empty one.
    pub stdin: Option<String>,
}

/// Shows the path and how much the rest holds, since the rest can carry a request's words.
impl std::fmt::Debug for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Program")
            .field("path", &self.path)
            .field("args", &format_args!("{} arguments", self.args.len()))
            .field(
                "stdin",
                &format_args!("{} bytes", self.stdin.as_ref().map_or(0, String::len)),
            )
            .finish()
    }
}

/// What a program left behind when it exited.
pub struct Output {
    /// Its exit code. `None` when a signal ended it.
    pub code: Option<i32>,
    /// Everything it printed to standard output.
    pub stdout: Vec<u8>,
    /// What it printed to standard error: all of it, or the last [`MAX_ERROR`] bytes from the
    /// start of a line.
    pub stderr: Vec<u8>,
    /// The folder it ran in, with any file it wrote. Dropping this removes the folder.
    pub dir: tempfile::TempDir,
}

/// Shows how much was printed and none of it, so an answer can't end up in the log.
impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Output")
            .field("code", &self.code)
            .field("stdout", &format_args!("{} bytes", self.stdout.len()))
            .field("stderr", &format_args!("{} bytes", self.stderr.len()))
            .finish_non_exhaustive()
    }
}

/// Why a run has no [`Output`].
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The program, or the folder for it, couldn't be started.
    #[error("the program couldn't be started: {0}")]
    Start(#[source] std::io::Error),
    /// The program was still running at the time limit, and was killed.
    #[error("the program took too long")]
    TimedOut,
    /// The program printed more than [`MAX_ANSWER`] to standard output, and was killed.
    #[error("the program printed too much")]
    TooMuch,
    /// The program started, and how it ended couldn't be learned.
    #[error("the program couldn't be waited for: {0}")]
    Wait(#[source] std::io::Error),
    /// The program wasn't started, because the caller is stopping for good ([`run_unless`]).
    #[error("the program wasn't started, because everything is being stopped")]
    Stopped,
}

/// Runs `program` in a new empty folder only this user can open, with only `env`'s three
/// variables, in its own process group. Dropping the future, a timeout, or too much output kills
/// the group.
///
/// `limit` is how long the program has to exit. Once it has, whatever is left of its group is
/// killed, and what it printed is read for at most [`GRACE`] more: a program it started in a
/// group of its own can keep the output open, and that must not turn a finished answer into a
/// timeout.
pub async fn run(program: Program, env: &Env, limit: Duration) -> Result<Output, RunError> {
    run_unless(program, env, limit, &NEVER).await
}

/// [`run`], unless `stopped` is set by the time the program would start: then nothing is started
/// and the run is [`RunError::Stopped`].
///
/// The flag is read with the list of running programs locked, as [`kill_all`] locks it. So a
/// caller that sets the flag and then calls [`kill_all`] leaves nothing running: a program either
/// started before and was killed, or isn't started.
pub async fn run_unless(
    program: Program,
    env: &Env,
    limit: Duration,
    stopped: &AtomicBool,
) -> Result<Output, RunError> {
    let dir = tempfile::Builder::new()
        .prefix("exo-ai-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(RunError::Start)?;

    let mut command = Command::new(&program.path);
    command
        .args(&program.args)
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", &env.home)
        .env("USER", &env.user)
        .env("PATH", &env.path)
        .stdin(if program.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let (mut child, mut group) = Group::start(&mut command, dir.path(), stopped)?;

    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    // What is read lives out here, so it is still there when the reading is given up on.
    let mut printed = Vec::new();
    let mut complained = Vec::new();

    let status = {
        let feed = async {
            if let (Some(mut pipe), Some(text)) = (stdin, program.stdin.as_deref()) {
                // A program that exits without reading closes the pipe. That isn't a failure.
                let _ = pipe.write_all(text.as_bytes()).await;
                let _ = pipe.shutdown().await;
            }
        };
        let reads = async {
            tokio::try_join!(
                read_answer(stdout, &mut printed),
                read_error(stderr, &mut complained)
            )
            .map(|((), ())| ())
        };
        tokio::pin!(feed, reads);

        // The program is fed and read while it runs, so it never waits on a full pipe.
        let exited = async {
            let mut fed = false;
            let mut read = false;
            loop {
                tokio::select! {
                    status = child.wait() => {
                        break Ok::<_, RunError>((status.map_err(RunError::Wait)?, read));
                    }
                    () = &mut feed, if !fed => fed = true,
                    ended = &mut reads, if !read => {
                        ended?;
                        read = true;
                    }
                }
            }
        };
        let (status, read) = tokio::time::timeout(limit, exited)
            .await
            .map_err(|_| RunError::TimedOut)??;

        // Anything the program left running in its group still holds the pipes open. Kill it
        // now, while the group's number can't have been given to another program.
        group.kill();
        // Past the grace, what was read so far is what the program printed.
        if !read && let Ok(ended) = tokio::time::timeout(GRACE, &mut reads).await {
            ended?;
        }
        status
    };

    Ok(Output {
        code: status.code(),
        stdout: printed,
        stderr: complained,
        dir,
    })
}

/// A new empty folder for one program to run in, as [`run_unless`] makes its own: in the system's
/// temporary folder, named `exo-ai-` and six random characters, and only this user can open it.
/// Dropping what this returns removes the folder and all in it.
pub fn folder() -> Result<tempfile::TempDir, RunError> {
    tempfile::Builder::new()
        .prefix("exo-ai-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(RunError::Start)
}

/// Runs `program` in `dir`, a folder from [`folder`], with only `env`'s three variables, in its
/// own process group, and sends each whole line it prints to standard output to `lines` as it
/// arrives, without its line end. Empty lines are left out, and what it printed last is sent
/// also when no line end follows it. A line over [`MAX_LINE`] is [`RunError::TooMuch`].
///
/// It has no time limit of its own: the caller ends the run by dropping the future, which kills
/// the group, as too long a line does. `stopped` is what it is for [`run_unless`]. The
/// [`Output`]'s `stdout` is empty, since the lines went to `lines`. Every line is sent before
/// this returns.
///
/// Once the program has exited, whatever is left of its group is killed and its output is read
/// for at most [`GRACE`] more, as [`run`] does.
pub async fn stream(
    program: Program,
    env: &Env,
    dir: tempfile::TempDir,
    stopped: &AtomicBool,
    lines: mpsc::Sender<Vec<u8>>,
) -> Result<Output, RunError> {
    let mut command = Command::new(&program.path);
    command
        .args(&program.args)
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", &env.home)
        .env("USER", &env.user)
        .env("PATH", &env.path)
        .stdin(if program.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let (mut child, mut group) = Group::start(&mut command, dir.path(), stopped)?;

    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    // What is read lives out here, so it is still there when the reading is given up on.
    let mut complained = Vec::new();

    let status = {
        let feed = async {
            if let (Some(mut pipe), Some(text)) = (stdin, program.stdin.as_deref()) {
                // A program that exits without reading closes the pipe. That isn't a failure.
                let _ = pipe.write_all(text.as_bytes()).await;
                let _ = pipe.shutdown().await;
            }
        };
        let reads = async {
            tokio::try_join!(
                read_lines(stdout, &lines),
                read_error(stderr, &mut complained)
            )
            .map(|((), ())| ())
        };
        tokio::pin!(feed, reads);

        // The program is fed and read while it runs, so it never waits on a full pipe.
        let mut fed = false;
        let mut read = false;
        let status = loop {
            tokio::select! {
                status = child.wait() => break status.map_err(RunError::Wait)?,
                () = &mut feed, if !fed => fed = true,
                ended = &mut reads, if !read => {
                    ended?;
                    read = true;
                }
            }
        };

        // Anything the program left running in its group still holds the pipes open. Kill it
        // now, while the group's number can't have been given to another program.
        group.kill();
        // Past the grace, what was read so far is what the program printed.
        if !read && let Ok(ended) = tokio::time::timeout(GRACE, &mut reads).await {
            ended?;
        }
        status
    };

    Ok(Output {
        code: status.code(),
        stdout: Vec::new(),
        stderr: complained,
        dir,
    })
}

/// Reads standard output to its end and sends each line with anything on it to `lines`, without
/// its line end. A line over [`MAX_LINE`] stops the read. Nobody listening to `lines` any more
/// doesn't: the output is still read, so the program never waits on a full pipe.
async fn read_lines(
    pipe: Option<impl AsyncRead + Unpin>,
    lines: &mpsc::Sender<Vec<u8>>,
) -> Result<(), RunError> {
    let Some(mut pipe) = pipe else {
        return Ok(());
    };
    let mut chunk = vec![0u8; CHUNK];
    let mut line = Vec::new();
    loop {
        // A pipe that can't be read has nothing more to give.
        let count = pipe.read(&mut chunk).await.unwrap_or(0);
        if count == 0 {
            if !line.is_empty() {
                let _ = lines.send(line).await;
            }
            return Ok(());
        }
        let mut rest = &chunk[..count];
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            if line.len() + end > MAX_LINE {
                return Err(RunError::TooMuch);
            }
            line.extend_from_slice(&rest[..end]);
            let whole = std::mem::take(&mut line);
            if !whole.is_empty() {
                let _ = lines.send(whole).await;
            }
            rest = &rest[end + 1..];
        }
        if line.len() + rest.len() > MAX_LINE {
            return Err(RunError::TooMuch);
        }
        line.extend_from_slice(rest);
    }
}

/// Reads standard output into `all` to its end. More than [`MAX_ANSWER`] stops the read without
/// keeping the part that went over.
async fn read_answer(
    pipe: Option<impl AsyncRead + Unpin>,
    all: &mut Vec<u8>,
) -> Result<(), RunError> {
    let Some(mut pipe) = pipe else {
        return Ok(());
    };
    let mut chunk = vec![0u8; CHUNK];
    loop {
        // A pipe that can't be read has nothing more to give.
        let count = pipe.read(&mut chunk).await.unwrap_or(0);
        if count == 0 {
            return Ok(());
        }
        if all.len() + count > MAX_ANSWER {
            return Err(RunError::TooMuch);
        }
        all.extend_from_slice(&chunk[..count]);
    }
}

/// Reads standard error to its end and keeps the end of it in `kept`: all of it up to
/// [`MAX_ERROR`], and otherwise the last [`MAX_ERROR`] bytes without the line they start part-way
/// through. However much there is, it never fails the run.
async fn read_error(
    pipe: Option<impl AsyncRead + Unpin>,
    kept: &mut Vec<u8>,
) -> Result<(), RunError> {
    let Some(mut pipe) = pipe else {
        return Ok(());
    };
    let mut chunk = vec![0u8; CHUNK];
    let mut cut = false;
    loop {
        // A pipe that can't be read has nothing more to give.
        let count = pipe.read(&mut chunk).await.unwrap_or(0);
        if count == 0 {
            break;
        }
        kept.extend_from_slice(&chunk[..count]);
        // Letting it grow to twice the size before cutting keeps the cutting rare.
        if kept.len() > 2 * MAX_ERROR {
            keep_end(kept);
            cut = true;
        }
    }
    if kept.len() > MAX_ERROR {
        keep_end(kept);
        cut = true;
    }
    if cut {
        // The first line left is the end of a longer one. Half a line could read as something
        // the whole line didn't say, so it goes too.
        let line_end = kept.iter().position(|byte| *byte == b'\n');
        kept.drain(..line_end.map_or(0, |at| at + 1));
    }
    Ok(())
}

/// Drops all but the last [`MAX_ERROR`] bytes of `kept`.
fn keep_end(kept: &mut Vec<u8>) {
    let over = kept.len().saturating_sub(MAX_ERROR);
    kept.drain(..over);
}

/// A running program's process group. Dropping it kills every process in the group, which covers
/// a timeout, too much output and a dropped [`run`]. A process that left the group, by starting a
/// session of its own, is out of its reach. While it lives, the group is on the list [`kill_all`]
/// kills.
struct Group(Option<libc::pid_t>);

impl Group {
    /// Starts `command`, which [`run`] has made the leader of a new group, unless `stopped` is
    /// set, and lists its group with `dir`, the folder it runs in.
    fn start(
        command: &mut Command,
        dir: &Path,
        stopped: &AtomicBool,
    ) -> Result<(Child, Group), RunError> {
        // Locked from the flag's reading to the listing, so `kill_all` sees the program or the
        // program sees the flag.
        let mut live = live();
        if stopped.load(Ordering::SeqCst) {
            return Err(RunError::Stopped);
        }
        let child = command.spawn().map_err(RunError::Start)?;
        let leader = child.id().and_then(|id| libc::pid_t::try_from(id).ok());
        // 0 and 1 would mean Exo's own group and every process.
        let leader = leader.filter(|leader| *leader > 1);
        if let Some(leader) = leader {
            live.insert(leader, dir.to_path_buf());
        }
        Ok((child, Group(leader)))
    }

    /// Kills the group, once, unless [`kill_all`] already has.
    fn kill(&mut self) {
        let Some(leader) = self.0.take() else {
            return;
        };
        let mut live = live();
        if live.remove(&leader).is_some() {
            // SAFETY: `killpg` only sends a signal. `leader` is a child this process started as
            // the leader of its own group, so the signal can't reach Exo.
            unsafe { libc::killpg(leader, libc::SIGKILL) };
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_s_debug_leaves_its_words_out() {
        let program = Program {
            path: PathBuf::from("/opt/homebrew/bin/codex"),
            args: vec!["exec".into(), "dear maya".into()],
            stdin: Some("see you thursday".to_owned()),
        };
        let shown = format!("{program:?}");
        assert!(shown.contains("/opt/homebrew/bin/codex"), "{shown}");
        assert!(
            !shown.contains("maya") && !shown.contains("thursday"),
            "{shown}"
        );
    }

    #[test]
    fn an_output_s_debug_leaves_its_words_out() {
        let output = Output {
            code: Some(1),
            stdout: b"dear maya".to_vec(),
            stderr: b"see you thursday".to_vec(),
            dir: tempfile::tempdir().unwrap(),
        };
        let shown = format!("{output:?}");
        assert!(shown.contains("9 bytes"), "{shown}");
        assert!(
            !shown.contains("maya") && !shown.contains("thursday"),
            "{shown}"
        );
    }

    /// The lines `read_lines` sends of `printed`, and how the read ended.
    async fn lines_of(printed: &[u8]) -> (Vec<Vec<u8>>, Result<(), RunError>) {
        let (sender, mut receiver) = mpsc::channel(4);
        let reading = async {
            let ended = read_lines(Some(printed), &sender).await;
            drop(sender);
            ended
        };
        let listening = async {
            let mut lines = Vec::new();
            while let Some(line) = receiver.recv().await {
                lines.push(line);
            }
            lines
        };
        let (ended, lines) = tokio::join!(reading, listening);
        (lines, ended)
    }

    #[tokio::test]
    async fn each_line_printed_is_sent_whole_and_without_its_end() {
        let printed = b"{\"type\":\"system\"}\n\n{\"type\":\"result\"}\n{\"type\":\"cut";
        let (lines, ended) = lines_of(printed).await;
        assert!(ended.is_ok());
        assert_eq!(
            lines,
            [
                b"{\"type\":\"system\"}".to_vec(),
                b"{\"type\":\"result\"}".to_vec(),
                b"{\"type\":\"cut".to_vec(),
            ]
        );

        // A line longer than one read is still one line.
        let long = vec![b'e'; 5 * CHUNK + 7];
        let mut printed = long.clone();
        printed.extend_from_slice(b"\nYour plan renews Dec 14\n");
        let (lines, ended) = lines_of(&printed).await;
        assert!(ended.is_ok());
        assert_eq!(lines, [long, b"Your plan renews Dec 14".to_vec()]);
    }

    #[tokio::test]
    async fn a_line_over_the_limit_is_too_much() {
        let mut printed = b"Your plan renews Dec 14\n".to_vec();
        printed.extend_from_slice(&vec![b'e'; MAX_LINE]);
        let (lines, ended) = lines_of(&printed).await;
        assert!(ended.is_ok(), "a line of exactly the limit is passed on");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].len(), MAX_LINE);

        printed.push(b'e');
        let (lines, ended) = lines_of(&printed).await;
        assert!(matches!(ended, Err(RunError::TooMuch)), "{ended:?}");
        assert_eq!(lines, [b"Your plan renews Dec 14".to_vec()]);
    }

    /// What `read_error` keeps of `printed`.
    async fn kept_of(printed: &[u8]) -> Vec<u8> {
        let mut kept = Vec::new();
        read_error(Some(printed), &mut kept).await.unwrap();
        kept
    }

    #[tokio::test]
    async fn standard_error_up_to_its_limit_is_kept_whole() {
        assert_eq!(kept_of(b"").await, b"");
        assert_eq!(kept_of(b"no line end").await, b"no line end");
        let most = vec![b'e'; MAX_ERROR];
        assert_eq!(kept_of(&most).await, most);
    }

    #[tokio::test]
    async fn the_end_of_a_long_standard_error_is_kept_from_a_line_s_start() {
        // A banner, a long echo of the request, then the reason: as Codex prints a failure.
        let mut printed = b"OpenAI Codex v0.154.0\nuser\n".to_vec();
        for line in 0..40_000 {
            printed.extend_from_slice(format!("dear maya, line {line}\n").as_bytes());
        }
        printed.extend_from_slice(b"ERROR: usage limit reached\n");
        assert!(printed.len() > 8 * MAX_ERROR);

        let kept = kept_of(&printed).await;
        assert!(kept.len() <= MAX_ERROR, "{}", kept.len());
        assert!(kept.len() > MAX_ERROR - 64, "{}", kept.len());
        assert!(kept.ends_with(b"ERROR: usage limit reached\n"));
        assert!(
            kept.starts_with(b"dear maya, line "),
            "it starts part-way through a line"
        );
        assert!(printed.ends_with(&kept));

        // One byte over is cut too, and one line with no end is kept as it is.
        let mut over = b"first\n".to_vec();
        over.extend_from_slice(&vec![b'e'; MAX_ERROR - 5]);
        assert_eq!(kept_of(&over).await, vec![b'e'; MAX_ERROR - 5]);
        let endless = vec![b'e'; 3 * MAX_ERROR];
        assert_eq!(kept_of(&endless).await, vec![b'e'; MAX_ERROR]);
    }
}
