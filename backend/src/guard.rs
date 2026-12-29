//! `PreToolUse` hook for autobuild agents: keep edits inside the feature's folders and block
//! commands that change git history, the user's running services or databases.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::os::slashes;
use crate::re;
use crate::util::{field, first, realpath};

// The command patterns. Every word here must also be in `prompts/rules.md`; a test compares them.
const GIT: &str = r"\bgit\b[^|;&\n]*\s(add|commit|push|stash|checkout|switch|reset|rebase|merge|pull|cherry-pick|restore|clean|worktree|branch\s+-\w*[dDmM])\b";
const SYSTEM: &str = r"(^|[;&|(\s])(sudo|pkill|killall|dropdb|createdb|shutdown|reboot)\s";
const DATABASE: &str = r"(?i)\b(drop|create)\s+database\b";
const FLUSH: &str = r"(?i)\bflushall\b";

/// Ends the messages for commands that their text alone gets blocked.
const TEXT_ALONE: &str = "The text of a command alone is enough to be blocked, even if it only \
    reads or quotes such words. Read and search text with the Read and Grep tools, and write it with \
    the Write tool. Do not try to run the command another way.";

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
        if re!(GIT).is_match(&c) {
            return Some(format!(
                "git state changes are done by the runner only. Leave changes uncommitted. {TEXT_ALONE}"
            ));
        }
        if re!(SYSTEM).is_match(&c) || re!(DATABASE).is_match(&c) {
            return Some(format!(
                "system, service and database administration is done by the runner only. {TEXT_ALONE}"
            ));
        }
        if off_limits.lines().any(|x| !x.is_empty() && c.contains(x)) || re!(FLUSH).is_match(&c) {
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

    fn why(c: &str) -> Option<String> {
        check(
            &json!({"tool_name": "Bash", "tool_input": {"command": c}}),
            OsStr::new("/w"),
            "mimir.sh\nstack.py",
        )
    }

    fn bash(c: &str) -> bool {
        why(c).is_some()
    }

    #[test]
    fn harmless_texts_stay_blocked() {
        for c in [
            "git merge-base HEAD x",
            "git worktree list",
            "git stash list",
            "grep -rn 'git commit' backend",
            "grep -rnE 'pkill |sudo ' backend",
            "grep -rn 'create database' .",
            "cat > plan.md <<'E'\nThe user runs git push later.\nE",
        ] {
            assert!(bash(c), "{c}");
        }
        // The rules recommend these instead.
        for c in [
            "git diff --merge-base origin/dev",
            "grep -rn commit backend",
        ] {
            assert!(!bash(c), "{c}");
        }
    }

    #[test]
    fn the_messages_say_what_to_use() {
        for c in [
            "git merge-base HEAD x",
            "sudo ls",
            "psql -c 'drop database x'",
        ] {
            let text = why(c).unwrap();
            for part in ["text of a command alone", "Read", "Grep", "Write"] {
                assert!(text.contains(part), "{c}: {part} is not in {text}");
            }
        }
    }

    /// The alternatives in the last group of a pattern.
    fn words(pattern: &str) -> impl Iterator<Item = &str> {
        let (_, last) = pattern.rsplit_once('(').unwrap();
        last.split_once(')').unwrap().0.split('|')
    }

    #[test]
    fn the_rules_name_every_blocked_word() {
        let rules = include_str!("../prompts/rules.md");
        let git = words(GIT).flat_map(|w| {
            if w.starts_with("branch") {
                vec!["branch -d", "branch -D", "branch -m"]
            } else {
                vec![w]
            }
        });
        let blocked = git
            .map(|w| (w.to_string(), format!("git {w} x")))
            .chain(words(SYSTEM).map(|w| (w.to_string(), format!("{w} x"))))
            .chain(words(DATABASE).map(|w| (format!("{w} database"), format!("{w} database x"))))
            .chain([("flushall".to_string(), "flushall x".to_string())]);
        for (word, command) in blocked {
            assert!(
                rules.contains(&format!("`{word}`")),
                "`{word}` is not in prompts/rules.md"
            );
            assert!(bash(&command), "{command}");
        }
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
