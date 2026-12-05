//! Runs real small programs through `exo_ai::run`, so the code that starts, feeds, limits and
//! kills a tool is what is tested. The programs are the fakes in `fakes`, never a real AI tool.

mod fakes;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use exo_ai::run::{MAX_ANSWER, Output, Program, RunError, run};
use exo_ai::tools::{ask_program, read_answer};
use exo_ai::{AiError, Choice, Request, Tool};

/// A time limit no test here should reach.
const LONG: Duration = Duration::from_secs(120);

/// A program with no arguments.
fn program(path: &Path, stdin: Option<&str>) -> Program {
    Program {
        path: path.to_path_buf(),
        args: Vec::new(),
        stdin: stdin.map(str::to_owned),
    }
}

/// Writes a fake whose commands are `body` into a new home folder and runs it to its end.
async fn ran(body: &str, stdin: Option<&str>) -> Output {
    let home = tempfile::tempdir().unwrap();
    let tool = fakes::tool(home.path(), "tool", body);
    run(program(&tool, stdin), &fakes::env(home.path()), LONG)
        .await
        .unwrap()
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[tokio::test]
async fn the_tool_sees_only_home_user_and_path() {
    // SAFETY: only this test reads or writes the variable, and the programs the other tests
    // start are given an environment built from nothing.
    unsafe { std::env::set_var("EXO_AI_TEST_SECRET", "hunter2") };
    assert!(std::env::vars_os().count() > 3, "the test has more to hide");

    let home = tempfile::tempdir().unwrap();
    let tool = fakes::tool(home.path(), "claude", "env");
    let output = run(program(&tool, None), &fakes::env(home.path()), LONG)
        .await
        .unwrap();
    assert_eq!(output.code, Some(0));

    let printed = text(&output.stdout);
    assert!(
        !printed.contains("EXO_AI_TEST_SECRET") && !printed.contains("hunter2"),
        "{printed}"
    );
    let seen: BTreeMap<&str, &str> = printed
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect();
    assert_eq!(seen.get("HOME").copied(), home.path().to_str());
    assert_eq!(seen.get("USER").copied(), Some("maya"));
    assert_eq!(seen.get("PATH").copied(), Some("/usr/bin:/bin"));

    // The shell that runs the fake adds these itself.
    let allowed = ["HOME", "USER", "PATH", "PWD", "OLDPWD", "SHLVL", "_"];
    let others: Vec<_> = seen
        .keys()
        .filter(|name| !allowed.contains(*name))
        .collect();
    assert!(others.is_empty(), "{others:?}");
}

#[tokio::test]
async fn the_tool_runs_in_a_new_empty_folder() {
    let folder_of = |output: &Output| {
        let printed = text(&output.stdout);
        let mut lines = printed.lines();
        let folder = PathBuf::from(lines.next().unwrap());
        assert_eq!(lines.next().map(str::trim), Some("0"), "{printed}");
        folder.canonicalize().unwrap()
    };

    let first = ran("pwd; ls -A | wc -l", None).await;
    let folder = folder_of(&first);
    assert_eq!(folder, first.dir.path().canonicalize().unwrap());
    assert_ne!(
        folder,
        std::env::current_dir().unwrap().canonicalize().unwrap()
    );
    assert!(folder.starts_with(std::env::temp_dir().canonicalize().unwrap()));

    let second = ran("pwd; ls -A | wc -l", None).await;
    assert_ne!(folder_of(&second), folder);

    // The folder goes when the output does.
    drop(first);
    assert!(!folder.exists());
}

#[tokio::test]
async fn standard_input_reaches_the_tool() {
    let output = ran("cat", Some("-rf\nline two")).await;
    assert_eq!(output.stdout, b"-rf\nline two");

    let awkward = "--auto\0 \u{1b}[0m and é";
    let output = ran("cat", Some(awkward)).await;
    assert_eq!(output.stdout, awkward.as_bytes());

    // With nothing to give, the tool reads an empty input instead of waiting for one.
    let output = ran("cat; echo end", None).await;
    assert_eq!(output.stdout, b"end\n");
    let output = ran("cat; echo end", Some("")).await;
    assert_eq!(output.stdout, b"end\n");
}

#[tokio::test]
async fn a_tool_that_doesn_t_read_its_input_still_ends() {
    let started = Instant::now();
    let unread = "dear maya\n".repeat(200_000);
    let output = ran("echo done", Some(&unread)).await;
    assert_eq!(output.stdout, b"done\n");
    assert!(started.elapsed() < fakes::PATIENCE);
}

#[tokio::test]
async fn what_the_tool_printed_and_how_it_ended_come_back() {
    let output = ran("echo out; echo err >&2; exit 3", None).await;
    assert_eq!(output.code, Some(3));
    assert_eq!(output.stdout, b"out\n");
    assert_eq!(output.stderr, b"err\n");

    let output = ran("echo kept > note.txt; kill -9 $$", None).await;
    assert_eq!(output.code, None);
    let note = std::fs::read_to_string(output.dir.path().join("note.txt")).unwrap();
    assert_eq!(note, "kept\n");
}

#[tokio::test]
async fn a_tool_that_never_exits_is_killed_with_its_children() {
    let home = tempfile::tempdir().unwrap();
    let tool = fakes::tool(home.path(), "codex", fakes::HANGS);
    let started = Instant::now();

    // Long enough for the fake to start its child, even on a busy machine.
    let limit = Duration::from_secs(2);
    let ended = run(program(&tool, None), &fakes::env(home.path()), limit).await;

    assert!(matches!(ended, Err(RunError::TimedOut)), "{ended:?}");
    assert!(started.elapsed() < fakes::PATIENCE);
    let child = fakes::pid_in(&home.path().join("child"))
        .expect("the fake wrote its child's process number before the limit");
    fakes::gone(child).await;
}

#[tokio::test]
async fn dropping_the_run_kills_the_tool() {
    let home = tempfile::tempdir().unwrap();
    let tool = fakes::tool(home.path(), "codex", fakes::HANGS);
    let env = fakes::env(home.path());
    let file = home.path().join("child");

    let mut running = Box::pin(run(program(&tool, None), &env, LONG));
    let child = tokio::select! {
        ended = &mut running => panic!("the fake ended on its own: {ended:?}"),
        child = fakes::wait_for("the fake to start its child", || fakes::pid_in(&file)) => child,
    };
    assert!(fakes::is_running(child));

    drop(running);
    fakes::gone(child).await;
}

#[tokio::test]
async fn children_the_tool_leaves_behind_are_killed_when_it_exits() {
    let home = tempfile::tempdir().unwrap();
    let body = r#"sleep 300 &
echo $! > "$HOME/child"
echo done"#;
    let tool = fakes::tool(home.path(), "opencode", body);
    let started = Instant::now();

    let output = run(program(&tool, None), &fakes::env(home.path()), LONG)
        .await
        .unwrap();

    // The child held the tool's output open. Waiting for it would have taken the whole limit.
    assert!(started.elapsed() < fakes::PATIENCE);
    assert_eq!(output.code, Some(0));
    assert_eq!(output.stdout, b"done\n");
    let child = fakes::pid_in(&home.path().join("child")).unwrap();
    fakes::gone(child).await;
}

#[tokio::test]
async fn more_than_the_limit_of_output_stops_the_tool() {
    for body in ["yes", "yes >&2", "yes & yes >&2"] {
        let home = tempfile::tempdir().unwrap();
        let tool = fakes::tool(home.path(), "tool", body);
        let started = Instant::now();
        let ended = run(program(&tool, None), &fakes::env(home.path()), LONG).await;
        assert!(matches!(ended, Err(RunError::TooMuch)), "{body}: {ended:?}");
        assert!(started.elapsed() < fakes::PATIENCE, "{body}");
    }
}

#[tokio::test]
async fn output_up_to_the_limit_is_kept() {
    let output = ran(&format!("head -c {MAX_ANSWER} /dev/zero"), None).await;
    assert_eq!(output.stdout.len(), MAX_ANSWER);

    // The limit is for both streams together.
    let home = tempfile::tempdir().unwrap();
    let body = format!("head -c {MAX_ANSWER} /dev/zero; echo x >&2");
    let tool = fakes::tool(home.path(), "tool", &body);
    let ended = run(program(&tool, None), &fakes::env(home.path()), LONG).await;
    assert!(matches!(ended, Err(RunError::TooMuch)), "{ended:?}");
}

#[tokio::test]
async fn a_path_with_spaces_or_a_symlink_runs() {
    let root = tempfile::tempdir().unwrap();
    let env = fakes::env(root.path());
    let real = fakes::tool(
        &root.path().join("My Tools/claude 2.1"),
        "claude",
        "echo ran",
    );

    let output = run(program(&real, None), &env, LONG).await.unwrap();
    assert_eq!(output.stdout, b"ran\n");

    // Homebrew's tools are symlinks into its Cellar.
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let link = bin.join("claude");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let output = run(program(&link, None), &env, LONG).await.unwrap();
    assert_eq!(output.stdout, b"ran\n");
}

#[tokio::test]
async fn a_missing_program_is_a_start_error() {
    let home = tempfile::tempdir().unwrap();
    let env = fakes::env(home.path());

    let missing = home.path().join("not here");
    let ended = run(program(&missing, None), &env, LONG).await;
    let Err(RunError::Start(error)) = ended else {
        panic!("{ended:?}");
    };
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);

    // A file the user may not run doesn't start either.
    let plain = home.path().join("notes.txt");
    std::fs::write(&plain, "#!/bin/sh\necho ran\n").unwrap();
    let ended = run(program(&plain, None), &env, LONG).await;
    assert!(matches!(ended, Err(RunError::Start(_))), "{ended:?}");
}

#[tokio::test]
async fn a_fake_claude_answers_end_to_end() {
    let home = tempfile::tempdir().unwrap();
    let tool = fakes::tool(
        &home.path().join("My Tools"),
        "claude",
        fakes::CLAUDE_REPEATS,
    );
    let request = Request {
        instructions: "Fix the grammar.".to_owned(),
        text: "Him and me goes.".to_owned(),
    };

    let asks = ask_program(Tool::Claude, &tool, &request, None).unwrap();
    let output = run(asks, &fakes::env(home.path()), LONG).await.unwrap();

    assert_eq!(
        read_answer(Tool::Claude, &output).as_deref(),
        Ok("Him and me goes.")
    );
    let args = std::fs::read_to_string(home.path().join("args")).unwrap();
    assert!(args.lines().any(|arg| arg == "Fix the grammar."), "{args}");
    assert!(!args.contains("Him and me"), "{args}");
}

#[tokio::test]
async fn a_fake_codex_answers_end_to_end() {
    let home = tempfile::tempdir().unwrap();
    let tool = fakes::tool(home.path(), "codex", fakes::CODEX_ANSWERS);
    let request = Request {
        instructions: "Fix the grammar.".to_owned(),
        text: "-rf\nHim and me goes.".to_owned(),
    };

    let asks = ask_program(Tool::Codex, &tool, &request, None).unwrap();
    let output = run(asks, &fakes::env(home.path()), LONG).await.unwrap();

    assert_eq!(
        read_answer(Tool::Codex, &output).as_deref(),
        Ok("He and I go.")
    );
    let stdin = std::fs::read_to_string(home.path().join("stdin")).unwrap();
    assert!(stdin.starts_with("Fix the grammar.\n"), "{stdin}");
    assert!(
        stdin.contains("<text>\n-rf\nHim and me goes.\n</text>"),
        "{stdin}"
    );
    let args = std::fs::read_to_string(home.path().join("args")).unwrap();
    assert!(
        !args.contains("Him and me") && !args.contains("grammar"),
        "{args}"
    );
}

#[tokio::test]
async fn a_fake_claude_that_isn_t_signed_in_says_so_end_to_end() {
    let home = tempfile::tempdir().unwrap();
    let tool = fakes::tool(home.path(), "claude", fakes::CLAUDE_SIGNED_OUT);
    let request = Request {
        instructions: "Fix the grammar.".to_owned(),
        text: "Him and me goes.".to_owned(),
    };

    let asks = ask_program(Tool::Claude, &tool, &request, None).unwrap();
    let output = run(asks, &fakes::env(home.path()), LONG).await.unwrap();

    assert_eq!(output.code, Some(1));
    assert_eq!(
        read_answer(Tool::Claude, &output),
        Err(AiError::NotSignedIn(Choice::Tool(Tool::Claude)))
    );
}
