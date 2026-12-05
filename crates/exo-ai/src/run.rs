//! Starting a program, giving it standard input, reading what it prints, and stopping it.
//!
//! A tool is shut in: it runs in a new empty folder, gets three environment variables and none of
//! Exo's own, and is in its own process group, so it and anything it started can be killed
//! together. Nothing here knows which tool it runs; [`crate::tools`] builds the commands.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

/// The most a program may print, standard output and standard error together, in bytes.
pub const MAX_ANSWER: usize = 1 << 20;

/// How much is read from a pipe at a time.
const CHUNK: usize = 16 * 1024;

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
    /// Everything it printed to standard error.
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
    /// The program printed more than [`MAX_ANSWER`], and was killed.
    #[error("the program printed too much")]
    TooMuch,
}

/// Runs `program` in a new empty folder with only `env`'s three variables, in its own process group.
/// Dropping the future, a timeout, or too much output kills the group.
pub async fn run(program: Program, env: &Env, limit: Duration) -> Result<Output, RunError> {
    let dir = tempfile::Builder::new()
        .prefix("exo-ai-")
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
    let mut child = command.spawn().map_err(RunError::Start)?;
    let mut group = Group::of(&child);

    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let printed = AtomicUsize::new(0);

    let work = async {
        let feed = async {
            if let (Some(mut pipe), Some(text)) = (stdin, program.stdin.as_deref()) {
                // A program that exits without reading closes the pipe. That isn't a failure.
                let _ = pipe.write_all(text.as_bytes()).await;
                let _ = pipe.shutdown().await;
            }
            Ok::<(), RunError>(())
        };
        let exit = async {
            let status = child.wait().await.map_err(RunError::Start)?;
            // Anything the program left running still holds the pipes open. Kill it now, while
            // the group's number can't have been given to another program.
            group.kill();
            Ok::<_, RunError>(status)
        };
        tokio::try_join!(feed, exit, read(stdout, &printed), read(stderr, &printed))
    };
    let ((), status, stdout, stderr) = tokio::time::timeout(limit, work)
        .await
        .map_err(|_| RunError::TimedOut)??;

    Ok(Output {
        code: status.code(),
        stdout,
        stderr,
        dir,
    })
}

/// Reads `pipe` to its end. `printed` counts what both pipes have read, and going over
/// [`MAX_ANSWER`] stops the read without keeping the part that went over.
async fn read(
    pipe: Option<impl AsyncRead + Unpin>,
    printed: &AtomicUsize,
) -> Result<Vec<u8>, RunError> {
    let mut all = Vec::new();
    let Some(mut pipe) = pipe else {
        return Ok(all);
    };
    let mut chunk = vec![0u8; CHUNK];
    loop {
        // A pipe that can't be read has nothing more to give.
        let count = pipe.read(&mut chunk).await.unwrap_or(0);
        if count == 0 {
            return Ok(all);
        }
        if printed.fetch_add(count, Ordering::Relaxed) + count > MAX_ANSWER {
            return Err(RunError::TooMuch);
        }
        all.extend_from_slice(&chunk[..count]);
    }
}

/// A running program's process group. Dropping it kills every process in the group, which covers
/// a timeout, too much output and a dropped [`run`].
struct Group(Option<libc::pid_t>);

impl Group {
    /// The group `child` leads: [`run`] starts every program as the leader of a new one.
    fn of(child: &Child) -> Group {
        let leader = child.id().and_then(|id| libc::pid_t::try_from(id).ok());
        // 0 and 1 would mean Exo's own group and every process.
        Group(leader.filter(|leader| *leader > 1))
    }

    /// Kills the group, once.
    fn kill(&mut self) {
        if let Some(leader) = self.0.take() {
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
            path: PathBuf::from("/opt/homebrew/bin/opencode"),
            args: vec!["run".into(), "dear maya".into()],
            stdin: Some("see you thursday".to_owned()),
        };
        let shown = format!("{program:?}");
        assert!(shown.contains("/opt/homebrew/bin/opencode"), "{shown}");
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
}
