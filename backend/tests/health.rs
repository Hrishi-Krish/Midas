//! `midas check` as a user runs it, on made-up computers: what it says, what it keeps quiet and what it leaves alone.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

use common::script;
use midas::util::which;

const SIGNED_IN: &str =
    r#"echo '{"loggedIn": true, "email": "me@example.com", "orgName": "Some Org"}'"#;
const HANGS: &str = "#!/bin/sh\nexec /bin/sleep 30\n";

/// A computer in a folder: a signed-in Claude, the real git and a project with one commit.
struct Computer {
    d: TempDir,
}

impl Computer {
    fn new() -> Computer {
        let c = Computer {
            d: tempfile::tempdir().unwrap(),
        };
        for x in ["bin", "home", "midas", "app"] {
            fs::create_dir(c.at(x)).unwrap();
        }
        std::os::unix::fs::symlink(which("git").unwrap(), c.at("bin/git")).unwrap();
        c.claude(SIGNED_IN);
        c.git(&["init", "-q", "-b", "trunk"]);
        c.git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        c.project(&json!({"base": "trunk"}));
        c.settings(0);
        c
    }

    fn at(&self, x: &str) -> PathBuf {
        self.d.path().canonicalize().unwrap().join(x)
    }

    /// `status`: what `claude auth status` does.
    fn claude(&self, status: &str) {
        let text = format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.0 (Claude Code)'; else {status}; fi\n"
        );
        script(&self.at("bin/claude"), &text);
    }

    fn git(&self, args: &[&str]) {
        let done = Command::new("git")
            .arg("-C")
            .arg(self.at("app"))
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{args:?}: {done:?}");
    }

    fn project(&self, file: &Value) {
        fs::write(self.at("app/midas.json"), file.to_string()).unwrap();
    }

    fn settings(&self, min_free_disk_gb: u32) {
        let mut cfg: Value = serde_json::from_str(include_str!("../default-config.json")).unwrap();
        cfg["project"] = json!(self.at("app"));
        cfg["min_free_disk_gb"] = json!(min_free_disk_gb);
        fs::write(self.at("midas/config.json"), cfg.to_string()).unwrap();
    }

    /// Runs `midas` with nothing of this computer's own. Returns the exit code and everything it printed.
    fn midas(&self, args: &[&str]) -> (i32, String) {
        let done = Command::new(env!("CARGO_BIN_EXE_midas"))
            .args(args)
            .current_dir(self.at("midas"))
            .env_clear()
            .env("HOME", self.at("home"))
            .env("XDG_DATA_HOME", self.at("home/data"))
            .env("MIDAS_HOME", self.at("midas"))
            .env("PATH", self.at("bin"))
            .output()
            .unwrap();
        let said = [done.stdout, done.stderr].concat();
        (
            done.status.code().unwrap(),
            String::from_utf8(said).unwrap(),
        )
    }

    fn check(&self) -> (i32, String) {
        self.midas(&["check"])
    }
}

/// The row of that name, with what to do about it.
fn row(out: &str, name: &str) -> String {
    let start = format!("{name}: ");
    let mut lines = out
        .lines()
        .skip_while(|x| !x.get(8..).is_some_and(|x| x.starts_with(&start)));
    let first = lines
        .next()
        .unwrap_or_else(|| panic!("no {name} in:\n{out}"));
    let fix = lines.next().filter(|x| x.starts_with("        "));
    format!("{first}\n{}", fix.unwrap_or_default())
}

#[track_caller]
fn has(out: &str, name: &str, parts: &[&str]) {
    let row = row(out, name);
    for part in parts {
        assert!(row.contains(part), "{name} does not say \"{part}\":\n{out}");
    }
}

/// Every file and folder under one.
fn all(at: &Path) -> Vec<PathBuf> {
    let mut found = vec![];
    for x in fs::read_dir(at).unwrap() {
        let x = x.unwrap();
        found.push(x.path());
        if x.file_type().unwrap().is_dir() {
            found.extend(all(&x.path()));
        }
    }
    found.sort();
    found
}

#[test]
fn all_is_well_and_nothing_is_changed() {
    let c = Computer::new();
    let before = all(c.d.path());
    let (code, out) = c.check();
    assert_eq!(code, 0, "{out}");
    has(
        &out,
        "Claude Code",
        &["OK", "2.1.0 (Claude Code), signed in."],
    );
    has(&out, "git", &["OK", "git version"]);
    has(&out, "Disk space", &["OK"]);
    has(&out, "Project", &["OK", "app, "]);
    has(&out, "Base branch: App", &["OK", "trunk"]);
    assert_eq!(out.lines().count(), 5, "{out}");
    assert!(
        !out.contains("example.com") && !out.contains("Some Org"),
        "{out}"
    );
    assert_eq!(all(c.d.path()), before);
}

#[test]
fn a_demo_needs_no_claude_and_starts_none() {
    let c = Computer::new();
    let mark = c.at("claude-was-started");
    script(
        &c.at("bin/claude"),
        &format!("#!/bin/sh\n: > '{}'\n", mark.display()),
    );
    fs::create_dir_all(c.at("demo/project")).unwrap();
    fs::write(c.at("demo/.midas-demo"), "").unwrap();
    fs::rename(c.at("app"), c.at("demo/project/app")).unwrap();
    let file = json!({"base": "trunk", "repos": [{"key": "app"}]});
    fs::write(c.at("demo/project/midas.json"), file.to_string()).unwrap();
    let project = c.at("demo/project/app").display().to_string();
    let (code, out) = c.midas(&["check", "--project", &project]);
    assert_eq!(code, 0, "{out}");
    has(&out, "Agents", &["OK", "Claude Code is not needed"]);
    assert!(!out.contains("Claude Code:"), "{out}");
    assert!(!mark.exists(), "claude was started");
}

#[test]
fn a_signed_out_claude_is_named_without_its_account() {
    let c = Computer::new();
    c.claude(r#"echo '{"loggedIn": false, "email": "me@example.com"}'; exit 1"#);
    let (code, out) = c.check();
    assert_eq!(code, 1, "{out}");
    has(
        &out,
        "Claude Code",
        &["Fix", "signed out", "claude auth login"],
    );
    assert!(!out.contains("example.com"), "{out}");

    c.claude("echo '{}'");
    let (code, out) = c.check();
    assert_eq!(code, 0, "{out}");
    has(&out, "Claude Code", &["Look", "could not be read"]);
}

#[test]
fn a_missing_claude_or_git_leaves_the_other_rows() {
    let c = Computer::new();
    c.project(&json!({"base": "trunk", "needs": ["no-such-program"]}));
    fs::remove_file(c.at("bin/claude")).unwrap();
    let (code, out) = c.check();
    assert_eq!(code, 1, "{out}");
    has(
        &out,
        "Claude Code",
        &["Fix", "Not found.", "claude auth login"],
    );
    has(&out, "git", &["OK"]);
    has(&out, "no-such-program", &["Fix"]);

    c.claude(SIGNED_IN);
    fs::remove_file(c.at("bin/git")).unwrap();
    let (code, out) = c.check();
    assert_eq!(code, 1, "{out}");
    has(&out, "git", &["Fix", "Not found."]);
    has(&out, "Claude Code", &["OK"]);
    has(&out, "no-such-program", &["Fix"]);
    has(&out, "Base branch: App", &["Look", "git was not found"]);
}

#[test]
fn a_program_that_hangs_is_reported_and_not_waited_for() {
    let c = Computer::new();
    for (program, name) in [("claude", "Claude Code"), ("git", "git")] {
        fs::remove_file(c.at("bin").join(program)).unwrap();
        script(&c.at("bin").join(program), HANGS);
        let start = Instant::now();
        let (code, out) = c.check();
        assert!(start.elapsed() < Duration::from_secs(10), "{out}");
        assert_eq!(code, 1, "{out}");
        has(&out, name, &["Fix", "does not answer"]);
    }
}

#[test]
fn a_broken_project_or_config_is_told_with_the_rest() {
    let c = Computer::new();
    let told = |why: &str| {
        let (code, out) = c.check();
        assert_eq!(code, 1, "{out}");
        has(&out, "Claude Code", &["OK"]);
        has(&out, "git", &["OK"]);
        assert!(out.contains(why), "{why}:\n{out}");
    };
    fs::remove_dir_all(c.at("app/.git")).unwrap();
    told("no git repository");
    fs::remove_dir_all(c.at("app")).unwrap();
    told("There is no folder");
    fs::write(c.at("midas/config.json"), "{").unwrap();
    told("Correct config.json");
}

#[test]
fn less_free_disk_than_needed_shows_both_figures() {
    let c = Computer::new();
    c.settings(1_000_000);
    let (code, out) = c.check();
    assert_eq!(code, 1, "{out}");
    has(
        &out,
        "Disk space",
        &[
            "Fix",
            "GB free, 1000000 GB needed.",
            "lower \"Free disk space to keep\" in Settings",
        ],
    );
}

#[test]
fn a_missing_base_branch_says_how_to_get_one() {
    let c = Computer::new();
    c.project(&json!({"base": "origin/nope"}));
    let (code, out) = c.check();
    assert_eq!(code, 1, "{out}");
    has(
        &out,
        "Base branch: App",
        &[
            "Fix",
            "app has no branch origin/nope.",
            "git fetch origin nope",
        ],
    );

    // a repository that has no commit yet
    fs::remove_dir_all(c.at("app/.git")).unwrap();
    c.git(&["init", "-q", "-b", "trunk"]);
    c.project(&json!({"base": "trunk"}));
    let (_, out) = c.check();
    has(&out, "Base branch: App", &["Fix", "first commit"]);
}

#[test]
fn what_is_wrong_comes_first_and_says_what_to_do() {
    let c = Computer::new();
    c.project(&json!({"base": "origin/nope", "needs": ["no-such-program"]}));
    let (_, out) = c.check();
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("  Fix "), "{out}");
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("  Fix ") {
            let next = lines.get(i + 1);
            assert!(next.is_some_and(|x| x.starts_with("        ")), "{out}");
        }
    }
}

#[test]
fn the_command_is_listed_and_wants_a_folder_after_project() {
    let c = Computer::new();
    let (code, out) = c.midas(&["--help"]);
    assert!(code == 0 && out.contains("midas check"), "{out}");

    let (code, out) = c.midas(&["check", "--project"]);
    assert!(code == 1 && out.contains("after --project"), "{out}");
}
