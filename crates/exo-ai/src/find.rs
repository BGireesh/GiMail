//! Finding the tools on this Mac. A Mac app doesn't get the shell's `PATH`, so Exo looks in a
//! fixed list of folders. Looking only reads the file system: it starts no tool.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::Tool;

/// The folders searched whatever the home folder is, in order.
const SYSTEM_FOLDERS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

/// The folders searched inside the home folder, in order, after [`SYSTEM_FOLDERS`].
const HOME_FOLDERS: [&str; 6] = [
    ".local/bin",
    ".claude/local",
    ".codex/bin",
    ".opencode/bin",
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

/// Whether `path` is a file with an execute bit, which is all Exo checks before calling it a
/// tool. A symlink counts as the file it leads to.
pub fn is_tool(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
}

/// Where `tool` is: `by_hand`, the path the user pointed at, while that is still a tool, and
/// otherwise the first of `folders` that has it. A symlink is returned as it is, not followed.
pub fn find(tool: Tool, by_hand: Option<&Path>, folders: &[PathBuf]) -> Option<PathBuf> {
    let by_hand = by_hand.map(Path::to_path_buf);
    let searched = folders.iter().map(|folder| folder.join(tool.program()));
    by_hand
        .into_iter()
        .chain(searched)
        .find(|path| is_tool(path))
}

/// The `PATH` a tool is started with: `folders`, then `/usr/bin:/bin`.
pub fn tool_path(folders: &[PathBuf]) -> OsString {
    let mut path = OsString::new();
    for folder in folders {
        path.push(folder);
        path.push(":");
    }
    path.push(SYSTEM_PATH);
    path
}

#[cfg(test)]
mod tests {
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
        assert_eq!(find(Tool::Opencode, None, &folders), None);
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
        let folder = folders[0].join("opencode");
        std::fs::create_dir_all(&folder).unwrap();

        assert!(!is_tool(&folder));
        assert_eq!(find(Tool::Opencode, None, &folders), None);
        assert_eq!(find(Tool::Opencode, Some(&folder), &folders), None);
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
    fn the_search_folders_are_the_eight_in_order() {
        let expected: Vec<PathBuf> = [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/Users/maya/.local/bin",
            "/Users/maya/.claude/local",
            "/Users/maya/.codex/bin",
            "/Users/maya/.opencode/bin",
            "/Users/maya/.bun/bin",
            "/Users/maya/.npm-global/bin",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(folders(Path::new("/Users/maya")), expected);
    }

    #[test]
    fn a_tool_s_path_is_the_folders_then_the_system_s() {
        let folders = [
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/Users/maya/.local/bin"),
        ];
        assert_eq!(
            tool_path(&folders),
            OsString::from("/opt/homebrew/bin:/Users/maya/.local/bin:/usr/bin:/bin")
        );
        assert_eq!(tool_path(&[]), OsString::from("/usr/bin:/bin"));
    }
}
