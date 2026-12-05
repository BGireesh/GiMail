//! Finding the tools on this Mac. A Mac app doesn't get the shell's `PATH`, so Exo looks in a
//! fixed list of folders. Looking only reads the file system: it starts no tool.

use std::ffi::{CString, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::Tool;

/// The folders searched whatever the home folder is, in order.
const SYSTEM_FOLDERS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

/// The folders searched inside the home folder, in order, after [`SYSTEM_FOLDERS`].
const HOME_FOLDERS: [&str; 5] = [
    ".local/bin",
    ".claude/local",
    ".codex/bin",
    ".bun/bin",
    ".npm-global/bin",
];

/// What every tool's `PATH` ends with, so the tool can find the system's own programs.
const SYSTEM_PATH: &str = "/usr/bin:/bin";

/// The folders Exo looks for tools in, in order, for the user whose home folder is `home`.
pub fn folders(home: &Path) -> Vec<PathBuf> {
    let system = SYSTEM_FOLDERS.into_iter().map(PathBuf::from);
    let in_home = HOME_FOLDERS.into_iter().map(|folder| home.join(folder));
    system.chain(in_home).collect()
}

/// Whether `path` is a regular file this user may execute, which is all Exo checks before calling
/// it a tool. A symlink counts as the file it leads to. An execute bit that is only for other
/// users doesn't count: the system is asked whether this user may run the file.
pub fn is_tool(path: &Path) -> bool {
    if !std::fs::metadata(path).is_ok_and(|file| file.is_file()) {
        return false;
    }
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a NUL-terminated string that outlives the call, and `access` only reads it.
    unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
}

/// Where `tool` is: `by_hand`, the path the user pointed at, while that is still a tool, and
/// otherwise the first of `folders` that has it. A symlink is returned as it is, not followed.
/// A `by_hand` path that isn't absolute is ignored: what it names would depend on the folder Exo
/// happens to run in.
pub fn find(tool: Tool, by_hand: Option<&Path>, folders: &[PathBuf]) -> Option<PathBuf> {
    let by_hand = by_hand
        .filter(|path| path.is_absolute())
        .map(Path::to_path_buf);
    let searched = folders.iter().map(|folder| folder.join(tool.program()));
    by_hand
        .into_iter()
        .chain(searched)
        .find(|path| is_tool(path))
}

/// The most links followed from a tool to the file it leads to.
const MAX_HOPS: usize = 16;

/// The `PATH` the program at `tool` is started with: the folder `tool` is in, the folder of each
/// file it leads to through symlinks, one link at a time, then `folders`, then `/usr/bin:/bin`.
///
/// The tool's own folders come first because a tool installed by nvm, volta or asdf is a script
/// run by a `node` that sits beside it, in a folder Exo doesn't search, and the link in a search
/// folder may reach it through another link. A folder is left out when it isn't absolute or has
/// a `:` in its name, which a `PATH` can't hold.
pub fn tool_path(tool: &Path, folders: &[PathBuf]) -> OsString {
    let mut own: Vec<PathBuf> = Vec::new();
    let mut add = |folder: PathBuf| {
        let fits = folder.is_absolute() && !folder.as_os_str().as_bytes().contains(&b':');
        if fits && !own.contains(&folder) {
            own.push(folder);
        }
    };
    if let Some(beside) = tool.parent() {
        add(beside.to_path_buf());
    }
    // Each link on the way, in order. A folder a link names is added as the system resolves it.
    let mut at = tool.to_path_buf();
    for _ in 0..MAX_HOPS {
        let Ok(target) = std::fs::read_link(&at) else {
            break;
        };
        // A link's target is read from the folder the link is in.
        at = match at.parent() {
            Some(folder) => folder.join(&target),
            None => target,
        };
        if let Some(folder) = at.parent() {
            add(folder
                .canonicalize()
                .unwrap_or_else(|_| folder.to_path_buf()));
        }
    }
    // Where it all leads, however many links that took.
    let target = std::fs::canonicalize(tool).ok();
    if let Some(folder) = target.as_deref().and_then(Path::parent) {
        add(folder.to_path_buf());
    }

    let mut path = OsString::new();
    for folder in own.iter().chain(folders) {
        path.push(folder);
        path.push(":");
    }
    path.push(SYSTEM_PATH);
    path
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// Writes a small script named `name` into `folder` with the Unix `mode`.
    fn script(folder: &Path, name: &str, mode: u32) -> PathBuf {
        std::fs::create_dir_all(folder).unwrap();
        let path = folder.join(name);
        std::fs::write(&path, "#!/bin/sh\necho hello\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn the_first_folder_with_the_tool_wins() {
        let root = tempfile::tempdir().unwrap();
        let folders = [
            root.path().join("empty"),
            root.path().join("second"),
            root.path().join("third"),
        ];
        std::fs::create_dir_all(&folders[0]).unwrap();
        let second = script(&folders[1], "codex", 0o755);
        script(&folders[2], "codex", 0o755);
        script(&folders[2], "claude", 0o755);

        assert_eq!(find(Tool::Codex, None, &folders), Some(second));
        assert_eq!(
            find(Tool::Claude, None, &folders),
            Some(folders[2].join("claude"))
        );
    }

    #[test]
    fn opencode_is_not_looked_for() {
        let root = tempfile::tempdir().unwrap();
        let folders = [root.path().join("bin")];
        script(&folders[0], "opencode", 0o755);

        for tool in Tool::ALL {
            assert_eq!(find(tool, None, &folders), None, "{tool:?}");
        }
    }

    #[test]
    fn a_path_chosen_by_hand_comes_first() {
        let root = tempfile::tempdir().unwrap();
        let folders = [root.path().join("bin")];
        script(&folders[0], "claude", 0o755);
        let by_hand = script(&root.path().join("My Tools"), "claude-nightly", 0o755);

        assert_eq!(find(Tool::Claude, Some(&by_hand), &folders), Some(by_hand));
    }

    #[test]
    fn a_file_that_can_t_be_run_isn_t_a_tool() {
        let root = tempfile::tempdir().unwrap();
        let folders = [root.path().join("bin")];
        let plain = script(&folders[0], "codex", 0o644);

        assert!(!is_tool(&plain));
        assert_eq!(find(Tool::Codex, None, &folders), None);
    }

    #[test]
    fn a_file_only_others_may_run_isn_t_a_tool() {
        // SAFETY: `geteuid` only reads this process's user.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root may run a file whoever its execute bits are for");
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let folders = [root.path().join("bin")];
        // The user owns it, and only its group and everyone else may run it.
        let others = script(&folders[0], "codex", 0o611);

        assert!(!is_tool(&others));
        assert_eq!(find(Tool::Codex, None, &folders), None);
        assert_eq!(find(Tool::Codex, Some(&others), &[]), None);

        std::fs::set_permissions(&others, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(is_tool(&others));
    }

    #[test]
    fn a_by_hand_path_that_isn_t_absolute_is_ignored() {
        // Enough steps up reach the root from whatever folder the tests run in, so this names
        // `/bin/sh`, a program, without being an absolute path.
        let relative = PathBuf::from(format!("{}bin/sh", "../".repeat(64)));
        assert!(relative.is_relative());
        assert!(
            is_tool(&relative),
            "the test needs a relative path to a program"
        );

        assert_eq!(find(Tool::Claude, Some(&relative), &[]), None);
        assert_eq!(
            find(Tool::Claude, Some(Path::new("/bin/sh")), &[]),
            Some(PathBuf::from("/bin/sh"))
        );
    }

    #[test]
    fn a_file_that_can_t_be_run_doesn_t_hide_one_that_can() {
        let root = tempfile::tempdir().unwrap();
        let folders = [root.path().join("first"), root.path().join("second")];
        script(&folders[0], "codex", 0o644);
        let runs = script(&folders[1], "codex", 0o700);

        assert_eq!(find(Tool::Codex, None, &folders), Some(runs));
    }

    #[test]
    fn a_folder_named_like_the_tool_isn_t_a_tool() {
        let root = tempfile::tempdir().unwrap();
        let folders = [root.path().join("bin")];
        let folder = folders[0].join("codex");
        std::fs::create_dir_all(&folder).unwrap();

        assert!(!is_tool(&folder));
        assert_eq!(find(Tool::Codex, None, &folders), None);
        assert_eq!(find(Tool::Codex, Some(&folder), &folders), None);
    }

    #[test]
    fn a_symlink_to_the_tool_is_the_tool() {
        let root = tempfile::tempdir().unwrap();
        let real = script(&root.path().join("Cellar/claude/2.1"), "claude", 0o755);
        let folders = [root.path().join("bin")];
        std::fs::create_dir_all(&folders[0]).unwrap();
        let link = folders[0].join("claude");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(is_tool(&link));
        assert_eq!(find(Tool::Claude, None, &folders), Some(link.clone()));

        std::fs::remove_file(&real).unwrap();
        assert!(!is_tool(&link), "a symlink to nothing isn't a tool");
        assert_eq!(find(Tool::Claude, None, &folders), None);
    }

    #[test]
    fn a_by_hand_path_that_went_away_falls_back_to_the_search() {
        let root = tempfile::tempdir().unwrap();
        let folders = [root.path().join("bin")];
        let found = script(&folders[0], "codex", 0o755);
        let by_hand = script(&root.path().join("elsewhere"), "codex", 0o755);
        std::fs::remove_file(&by_hand).unwrap();

        assert_eq!(find(Tool::Codex, Some(&by_hand), &folders), Some(found));
    }

    #[test]
    fn the_search_folders_are_the_seven_in_order() {
        let expected: Vec<PathBuf> = [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/Users/maya/.local/bin",
            "/Users/maya/.claude/local",
            "/Users/maya/.codex/bin",
            "/Users/maya/.bun/bin",
            "/Users/maya/.npm-global/bin",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(folders(Path::new("/Users/maya")), expected);
        assert!(
            expected
                .iter()
                .all(|folder| !folder.ends_with(".opencode/bin"))
        );
    }

    #[test]
    fn a_tool_s_path_is_its_own_folders_then_the_folders_then_the_system_s() {
        let folders = [
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/Users/maya/.local/bin"),
        ];
        // A tool that isn't there has no target to follow.
        let missing = Path::new("/nowhere/exo-ai-test/bin/claude");
        assert_eq!(
            tool_path(missing, &folders),
            OsString::from(
                "/nowhere/exo-ai-test/bin:/opt/homebrew/bin:/Users/maya/.local/bin:/usr/bin:/bin"
            )
        );
        assert_eq!(
            tool_path(missing, &[]),
            OsString::from("/nowhere/exo-ai-test/bin:/usr/bin:/bin")
        );
    }

    #[test]
    fn a_linked_tool_s_path_has_the_folder_of_what_it_leads_to() {
        // As nvm lays a tool out: the search folder has a link to a script that sits beside the
        // `node` that runs it.
        let root = tempfile::tempdir().unwrap();
        let versions = root.path().join("nvm/versions/node/v22/bin");
        let real = script(&versions, "claude", 0o755);
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let link = bin.join("claude");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let searched = [PathBuf::from("/opt/homebrew/bin")];

        let target_folder = versions.canonicalize().unwrap();
        let mut expected = OsString::new();
        for folder in [bin.as_path(), target_folder.as_path()] {
            expected.push(folder);
            expected.push(":");
        }
        expected.push("/opt/homebrew/bin:/usr/bin:/bin");
        assert_eq!(tool_path(&link, &searched), expected);

        // A folder that is both is there once.
        let direct = target_folder.join("claude");
        let path = tool_path(&direct, &[]);
        let path = path.to_str().unwrap();
        assert_eq!(path.matches("v22/bin").count(), 1, "{path}");
    }

    #[test]
    fn a_tool_reached_through_two_links_has_every_folder_on_the_way() {
        // The search folder links to a link in a second folder, which links to the script: the
        // `node` that runs it may sit in either.
        let root = tempfile::tempdir().unwrap();
        let real = script(
            &root.path().join("lib/node_modules/claude/bin"),
            "cli",
            0o755,
        );
        let shims = root.path().join("volta/shims");
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&shims).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(&real, shims.join("claude")).unwrap();
        // A link whose target is written from its own folder.
        std::os::unix::fs::symlink("../volta/shims/claude", bin.join("claude")).unwrap();

        let mut expected = OsString::new();
        for folder in [
            bin.clone(),
            shims.canonicalize().unwrap(),
            real.parent().unwrap().canonicalize().unwrap(),
        ] {
            expected.push(folder);
            expected.push(":");
        }
        expected.push("/usr/bin:/bin");
        assert_eq!(tool_path(&bin.join("claude"), &[]), expected);
    }

    #[test]
    fn a_link_that_leads_to_itself_ends() {
        let root = tempfile::tempdir().unwrap();
        let link = root.path().join("claude");
        std::os::unix::fs::symlink(&link, &link).unwrap();

        let mut expected = OsString::from(root.path());
        // The link names its own folder, which the system resolves.
        let resolved = root.path().canonicalize().unwrap();
        if resolved != root.path() {
            expected.push(":");
            expected.push(resolved);
        }
        expected.push(":/usr/bin:/bin");
        assert_eq!(tool_path(&link, &[]), expected);
    }

    #[test]
    fn a_folder_a_path_can_t_hold_is_left_out() {
        let root = tempfile::tempdir().unwrap();
        let odd = script(&root.path().join("my:tools"), "claude", 0o755);
        assert_eq!(tool_path(&odd, &[]), OsString::from("/usr/bin:/bin"));
        assert_eq!(
            tool_path(Path::new("bin/claude"), &[]),
            OsString::from("/usr/bin:/bin")
        );
    }
}
