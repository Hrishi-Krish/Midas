//! `PreToolUse` hook for autobuild agents: keep edits inside the feature's folders and block
//! commands that change git history, the user's running services or databases.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::os::slashes;
use crate::re;
use crate::util::{field, first, realpath};

// Why something is blocked. `check` says these and `rule` recognises them, also in old logs.
const OUTSIDE: &str = "is outside this feature's folders";
const PROTECTED: &str = "is a protected file.";
const GIT: &str = "git state changes are done by the runner only.";
const ADMIN: &str = "system, service and database administration is done by the runner only.";
const SERVICES: &str = "the user's own running services are off limits.";

/// A short name for the rule behind a block, from what the agent was told.
pub fn rule(said: &str) -> &'static str {
    let why = said
        .split_once("Blocked by autobuild: ")
        .map_or(said, |x| x.1);
    [
        (OUTSIDE, "edits outside the task's folders"),
        (PROTECTED, "edits to protected files"),
        (GIT, "git commands that change something"),
        (ADMIN, "administration commands"),
        (SERVICES, "the user's own services"),
    ]
    .iter()
    .find(|x| why.contains(x.0))
    .map_or("another rule", |x| x.1)
}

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
            return Some(format!("{} {OUTSIDE} ({}).", real.display(), ok.join(", ")));
        }
        if re!(r"/(CLAUDE|AGENTS)\.md$|/\.ai-rules\.lock$|/\.gitignore$|/\.claude/")
            .is_match(&slashes(&real.to_string_lossy()))
        {
            return Some(format!("{} {PROTECTED}", real.display()));
        }
    }
    if tool == "Bash" {
        let c = field(i, "command");
        // Commands that only read are taken out before the git check; the other checks see everything.
        // A folder after -C may hold no quote, `$`, backtick, bracket or separator, or a changing
        // command could hide inside it.
        let rest = re!(r#"\bgit(?:[ \t]+-C[ \t]+(?:"[^"'$`\\\n;&|()<>]*"|'[^"'$`\\\n;&|()<>]*'|[^\s"'$`\\;&|()<>]+))*[ \t]+(?:worktree[ \t]+list|stash[ \t]+(?:list|show)|merge-base)([\s;&|()<>"'`]|$)"#)
            .replace_all(&c, "$1");
        if re!(r"\bgit\b[^|;&\n]*\s(add|commit|push|stash|checkout|switch|reset|rebase|merge|pull|cherry-pick|restore|clean|worktree|branch\s+-\w*[dDmM])\b").is_match(&rest) {
            return Some(format!("{GIT} Leave changes uncommitted."));
        }
        if re!(r"(^|[;&|(\s])(sudo|pkill|killall|dropdb|createdb|shutdown|reboot)\s").is_match(&c)
            || re!(r"(?i)\b(drop|create)\s+database\b").is_match(&c)
        {
            return Some(ADMIN.into());
        }
        if off_limits.lines().any(|x| !x.is_empty() && c.contains(x))
            || re!(r"(?i)\bflushall\b").is_match(&c)
        {
            return Some(SERVICES.into());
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
            "git worktree list; git commit -m x",
            "git merge-base $(git commit -m x)",
            "git stash pop",
            "git worktree remove x",
            "git merge x",
            "git -C $(git commit) stash list",
            "git -c x=y stash list",
            "git stash list | xargs git stash drop",
            "git stash list\ngit push",
            r#"sh -c "git -C "a; git commit" stash list""#,
            "git commit -m 'git stash list'",
            "git worktree list; sudo ls",
            "git -C mimir.sh stash list",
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
            "git worktree list",
            "git stash list",
            "git stash show -p",
            "git merge-base HEAD x",
            "git -C repo worktree list",
            r#"git -C "/a/Application Support/x" stash list"#,
            "git diff $(git merge-base HEAD x)",
            "git worktree list --porcelain | head",
        ] {
            assert!(!bash(c), "{c}");
        }
    }

    #[test]
    fn each_reason_has_the_name_of_its_rule() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let named = |tool: &str, input: serde_json::Value| {
            let why = check(
                &json!({"tool_name": tool, "cwd": base, "tool_input": input}),
                base.as_os_str(),
                "mimir.sh",
            )
            .unwrap();
            rule(&format!("hook error: Blocked by autobuild: {why}"))
        };
        for (got, want) in [
            (
                named("Write", json!({"file_path": "/etc/hosts"})),
                "edits outside the task's folders",
            ),
            (
                named("Write", json!({"file_path": "CLAUDE.md"})),
                "edits to protected files",
            ),
            (
                named("Bash", json!({"command": "git push"})),
                "git commands that change something",
            ),
            (
                named("Bash", json!({"command": "sudo ls"})),
                "administration commands",
            ),
            (
                named("Bash", json!({"command": "./mimir.sh stop"})),
                "the user's own services",
            ),
        ] {
            assert_eq!(got, want);
        }
        assert_eq!(rule("Blocked by autobuild: no reason"), "another rule");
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
