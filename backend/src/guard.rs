//! `PreToolUse` hook for autobuild agents: keep edits inside the feature's folders and block
//! commands that change git history, the user's running services or databases.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::os::slashes;
use crate::re;
use crate::util::{field, first, realpath};

/// Why this is not allowed, or None.
pub fn check(d: &Value, writable: &OsStr, off_limits: &str) -> Option<String> {
    let (tool, i) = (field(d, "tool_name"), &d["tool_input"]);
    let path = first(i, &["file_path", "notebook_path"]);
    if ["Edit", "Write", "MultiEdit", "NotebookEdit"].contains(&tool.as_str()) && !path.is_empty() {
        let ok: Vec<PathBuf> = std::env::split_paths(writable)
            .map(|p| realpath(&p))
            .collect();
        let at = Some(field(d, "cwd"))
            .filter(|x| !x.is_empty())
            .unwrap_or_else(|| ".".into());
        let real = realpath(&Path::new(&at).join(path));
        if !ok.iter().any(|p| real.starts_with(p)) {
            let ok: Vec<String> = ok.iter().map(|p| p.display().to_string()).collect();
            return Some(format!(
                "{} is outside this feature's folders ({}).",
                real.display(),
                ok.join(", ")
            ));
        }
        if re!(r"/(CLAUDE|AGENTS)\.md$|/\.ai-rules\.lock$|/\.gitignore$|/\.claude/")
            .is_match(&slashes(&real.to_string_lossy()))
        {
            return Some(format!("{} is a protected file.", real.display()));
        }
    }
    if tool == "Bash" {
        let c = field(i, "command");
        if re!(r"\bgit\b[^|;&\n]*\s(add|commit|push|stash|checkout|switch|reset|rebase|merge|pull|cherry-pick|restore|clean|worktree|branch\s+-\w*[dDmM])\b").is_match(&c) {
            return Some("git state changes are done by the runner only. Leave changes uncommitted.".into());
        }
        if re!(r"(^|[;&|(\s])(sudo|pkill|killall|dropdb|createdb|shutdown|reboot)\s").is_match(&c)
            || re!(r"(?i)\b(drop|create)\s+database\b").is_match(&c)
        {
            return Some(
                "system, service and database administration is done by the runner only.".into(),
            );
        }
        if off_limits.lines().any(|x| !x.is_empty() && c.contains(x))
            || re!(r"(?i)\bflushall\b").is_match(&c)
        {
            return Some("the user's own running services are off limits.".into());
        }
    }
    None
}

/// Reads the tool call from stdin. Exit code 2 tells Claude Code to block it.
pub fn main() -> i32 {
    let (Ok(d), Ok(writable)) = (
        serde_json::from_reader::<_, Value>(std::io::stdin()),
        std::env::var_os("AUTOBUILD_WRITABLE").ok_or(()),
    ) else {
        eprintln!("The guard could not read the tool call or AUTOBUILD_WRITABLE.");
        return 1;
    };
    let off_limits = std::env::var("AUTOBUILD_OFF_LIMITS").unwrap_or_default();
    match check(&d, &writable, &off_limits) {
        Some(why) => {
            eprintln!("Blocked by autobuild: {why}");
            2
        }
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash(c: &str) -> bool {
        check(
            &json!({"tool_name": "Bash", "tool_input": {"command": c}}),
            OsStr::new("/w"),
            "mimir.sh\nstack.py",
        )
        .is_some()
    }

    #[test]
    fn commands() {
        for c in [
            "git commit -m x",
            "cd a && git -C b push",
            "git branch -D x",
            "git stash",
            "sudo ls",
            "psql -c 'DROP  database x'",
            "./mimir.sh stop",
            "python stack.py down",
            "redis-cli FLUSHALL",
            "ls;pkill node",
            "git worktree add x",
        ] {
            assert!(bash(c), "{c}");
        }
        for c in [
            "git status",
            "git diff --merge-base origin/development",
            "git log | grep push",
            "git branch -a --no-merged x",
            "npm test",
            "echo sudoku",
        ] {
            assert!(!bash(c), "{c}");
        }
    }

    #[test]
    fn edits_stay_in_the_task() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        std::fs::create_dir_all(base.join("ws")).unwrap();
        std::fs::create_dir_all(base.join("ws2")).unwrap();
        crate::os::link(&base.join("ws2"), &base.join("ws/link")).unwrap();
        let ok = |p: &str| {
            check(&json!({"tool_name": "Write", "cwd": base.join("ws"), "tool_input": {"file_path": p}}), base.join("ws").as_os_str(), "").is_none()
        };
        assert!(ok("app/new/file.py") && ok(base.join("ws/a.py").to_str().unwrap()));
        for p in [
            "../x.py",
            "/etc/hosts",
            "link/x.py",
            "CLAUDE.md",
            "a/.claude/x",
            ".gitignore",
        ] {
            assert!(!ok(p), "{p}");
        }
        assert!(
            !ok(base.join("ws2/a.py").to_str().unwrap()),
            "a folder whose name only starts the same"
        );
    }
}
