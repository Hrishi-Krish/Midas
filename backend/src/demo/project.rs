//! The made-up project of the demo: Lantern, a learning product with a backend, a frontend and a list of tasks.
use std::fmt::Write as _;
use std::fs;
use std::net::TcpListener;
use std::path::Path;

use serde_json::{Value, json};

use crate::config::{DEV, TEST, TRY};
use crate::envs::{answers, git};

/// One task of the requirements list.
#[derive(Clone, Copy, Debug)]
pub struct Made {
    pub id: &'static str,
    pub title: &'static str,
    pub text: &'static str,
    pub tier: &'static str,
    /// The tasks that have to be done first.
    pub waits: &'static [&'static str],
}

const fn made(
    tier: &'static str,
    id: &'static str,
    title: &'static str,
    text: &'static str,
    waits: &'static [&'static str],
) -> Made {
    Made {
        id,
        title,
        text,
        tier,
        waits,
    }
}

const MUST: &str = "Must have";
const SHOULD: &str = "Should have";
const COULD: &str = "Could have";

/// The list, in the order of its priorities.
pub const TASKS: &[Made] = &[
    made(
        MUST,
        "LRN-001",
        "Weekly progress email for managers",
        "Every Monday a manager sees who is on track and who has fallen behind.",
        &[],
    ),
    made(
        MUST,
        "LRN-002",
        "Bulk upload of learners",
        "HR uploads a spreadsheet and gets a clear list of rows that could not be read.",
        &[],
    ),
    made(
        MUST,
        "LRN-003",
        "Search across courses and notes",
        "One search box that finds courses, lessons and a learner's own notes.",
        &[],
    ),
    made(
        MUST,
        "LRN-004",
        "Certificates as PDF",
        "A finished course gives a certificate that can be downloaded and checked.",
        &[],
    ),
    made(
        MUST,
        "LRN-005",
        "Deadline reminders",
        "Learners hear about a deadline in time to do something about it.",
        &[],
    ),
    made(
        SHOULD,
        "LRN-010",
        "Dark theme for the lesson player",
        "Reading at night should not hurt.",
        &[],
    ),
    made(
        SHOULD,
        "LRN-011",
        "Export reports to Excel",
        "The numbers on the dashboard, as a file.",
        &["LRN-001"],
    ),
    made(
        SHOULD,
        "LRN-012",
        "Comments on lessons",
        "Learners ask, authors answer, next to the text.",
        &[],
    ),
    made(
        SHOULD,
        "LRN-013",
        "Duplicate a course",
        "Start a new course from one that works.",
        &[],
    ),
    made(
        SHOULD,
        "LRN-014",
        "Lessons without a connection",
        "A lesson that was opened once can be read on the train.",
        &[],
    ),
    made(
        COULD,
        "LRN-020",
        "Keyboard shortcuts in the editor",
        "Authors keep their hands on the keys.",
        &[],
    ),
    made(
        COULD,
        "LRN-021",
        "Learning streaks",
        "A small nudge to come back tomorrow.",
        &[],
    ),
    made(
        COULD,
        "LRN-022",
        "Suggest the next course",
        "Based on what helped people in the same role.",
        &["LRN-021"],
    ),
    made(
        COULD,
        "LRN-023",
        "A quiz at the end of a lesson",
        "Three questions that show what stayed.",
        &[],
    ),
];

/// The backend repo.
pub const API: &str = "lantern-api";
/// The frontend repo.
pub const WEB: &str = "lantern-web";

/// Who can sign in: email, name and role.
pub const ACCOUNTS: [(&str, &str, &str); 3] = [
    ("admin@example.com", "Demo Admin", "Administrator"),
    ("mona@example.com", "Mona Manager", "Manager"),
    ("lee@example.com", "Lee Learner", "Learner"),
];

/// The services' first ports, and how far the next pairs are from them.
const FIRST_PORTS: (u16, u16) = (8811, 8812);
const APART: u16 = 10;
const PAIRS: u16 = 50;

/// What each repo starts with.
const FILES: [(&str, &[(&str, &str)]); 2] = [
    (
        API,
        &[
            ("app/main.py", include_str!("../../demo/api/main.py")),
            ("app/courses.py", include_str!("../../demo/api/courses.py")),
            (".gitignore", include_str!("../../demo/api/gitignore")),
        ],
    ),
    (
        WEB,
        &[
            ("src/App.tsx", include_str!("../../demo/web/App.tsx")),
            (
                "src/pages/Home.tsx",
                include_str!("../../demo/web/Home.tsx"),
            ),
            (".gitignore", include_str!("../../demo/web/gitignore")),
        ],
    ),
];

fn write(file: &Path, text: &str) -> Result<(), String> {
    let done = file
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::write(file, text));
    done.map_err(|e| format!("{}: {e}", file.display()))
}

fn folder(at: &Path) -> Result<(), String> {
    fs::create_dir_all(at).map_err(|e| format!("{}: {e}", at.display()))
}

fn run(at: &Path, args: &[&str]) -> Result<(), String> {
    git(at, args).map(drop).map_err(|e| e.0)
}

/// Makes `project/`, `remotes/` and `no-hooks/` in a folder that has the mark.
pub fn make(demo: &Path) -> Result<(), String> {
    let (project, remotes, no_hooks) = (
        demo.join("project"),
        demo.join("remotes"),
        demo.join("no-hooks"),
    );
    for at in [&project, &remotes, &no_hooks] {
        folder(at)?;
    }
    for (name, files) in FILES {
        repo(&project.join(name), files, &remotes, name, &no_hooks)?;
    }
    write(&project.join("docs/requirements.md"), &requirements())?;
    write_json(&project.join("midas.json"), &project_file(FIRST_PORTS))
}

/// A repo on `main` with its files committed, and a bare copy of it as `origin`.
fn repo(
    at: &Path,
    files: &[(&str, &str)],
    remotes: &Path,
    name: &str,
    no_hooks: &Path,
) -> Result<(), String> {
    folder(at)?;
    run(at, &["init", "-q", "--template="])?;
    run(at, &["symbolic-ref", "HEAD", "refs/heads/main"])?;
    let hooks = no_hooks.to_string_lossy().into_owned();
    // before the first commit: the user's own signing, hooks and line endings must not get in the way
    for (key, value) in [
        ("user.name", "Demo"),
        ("user.email", "demo@example.com"),
        ("commit.gpgsign", "false"),
        ("push.gpgSign", "false"),
        ("merge.verifySignatures", "false"),
        ("core.autocrlf", "false"),
        ("core.hooksPath", &hooks),
        ("protocol.file.allow", "always"),
    ] {
        run(at, &["config", key, value])?;
    }
    for (file, text) in files {
        write(&at.join(file), text)?;
    }
    run(at, &["add", "-A"])?;
    run(
        at,
        &["commit", "-q", "-m", "chore: start of the demo project"],
    )?;
    let bare = remotes.join(format!("{name}.git"));
    let bare = bare.to_string_lossy().into_owned();
    // `clone -c` writes into the copy's own settings: hooks set for the user would run there on a push
    let hooks = format!("core.hooksPath={hooks}");
    let from = at.to_string_lossy().into_owned();
    run(
        at,
        &[
            "-c",
            "protocol.file.allow=always",
            "clone",
            "-q",
            "--bare",
            "--template=",
            "-c",
            &hooks,
            &from,
            &bare,
        ],
    )?;
    run(at, &["remote", "add", "origin", &bare])?;
    run(at, &["fetch", "-q", "origin"])
}

/// The list in the form that the loop reads.
fn requirements() -> String {
    let mut out = String::from("# Lantern: what to build\n");
    for tier in [MUST, SHOULD, COULD] {
        let all: Vec<&Made> = TASKS.iter().filter(|x| x.tier == tier).collect();
        let _ = writeln!(out, "\n## {tier} ({})\n", all.len());
        for x in all {
            let _ = writeln!(out, "- **{} {}** {}", x.id, x.title, x.text);
        }
    }
    out
}

/// `midas.json`. Every command is Midas itself, so that nothing else has to be installed.
fn project_file((api, web): (u16, u16)) -> Value {
    // the quotes: the program's path can hold spaces
    let part = |what: &str| format!("\"{{program}}\" demo-part {what}");
    let checks =
        |names: [&str; 2]| names.map(|x| json!({"name": x, "run": part(&format!("check {x}"))}));
    json!({
        "name": "Lantern",
        "base": "origin/main",
        "requirements": "docs/requirements.md",
        "repos": [
            {"key": API, "id": "API", "name": "Backend", "checks": checks(["ruff", "pytest"])},
            {"key": WEB, "id": "WEB", "name": "Frontend", "checks": checks(["eslint", "vitest"])},
        ],
        "services": [
            {"id": "api", "name": "Backend", "repo": API, "run": part("serve api {port:api}"), "port": api, "ready": "/health"},
            {"id": "web", "name": "Frontend", "repo": WEB, "run": part("serve web {port:web}"), "port": web},
        ],
        "open": "web",
        "accounts": part("accounts"),
        "sign_in": part("sign-in {port:web}"),
    })
}

fn write_json(file: &Path, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    write(file, &format!("{text}\n"))
}

/// A port that all three copies of a service can have.
fn free(port: u16) -> bool {
    [DEV, TEST, TRY].iter().all(|slot| {
        port.checked_add(slot.shift)
            .is_some_and(|p| TcpListener::bind(("127.0.0.1", p)).is_ok() && !answers(p))
    })
}

/// The first pair of ports that are both free.
fn pair(free: impl Fn(u16) -> bool) -> Option<(u16, u16)> {
    (0..PAIRS)
        .map(|n| (FIRST_PORTS.0 + APART * n, FIRST_PORTS.1 + APART * n))
        .find(|&(api, web)| free(api) && free(web))
}

/// Chooses new ports in `midas.json` if one is taken. Leaves the rest of that file as it is.
pub fn free_ports(demo: &Path) -> Result<(), String> {
    choose_ports(demo, free)
}

fn choose_ports(demo: &Path, free: impl Fn(u16) -> bool) -> Result<(), String> {
    let file = demo.join("project/midas.json");
    let wrong = |why: String| format!("{}: {why}", file.display());
    let raw = fs::read_to_string(&file).map_err(|e| wrong(e.to_string()))?;
    let mut all: Value = serde_json::from_str(&raw).map_err(|e| wrong(e.to_string()))?;
    let Some(services) = all["services"].as_array_mut() else {
        return Err(wrong("it names no services".into()));
    };
    let taken = services
        .iter()
        .filter_map(|s| u16::try_from(s["port"].as_u64()?).ok())
        .any(|p| !free(p));
    if !taken {
        return Ok(());
    }
    let (api, web) =
        pair(free).ok_or("No free ports were found for the demo's services.".to_string())?;
    for s in services {
        match s["id"].as_str() {
            Some("api") => s["port"] = json!(api),
            Some("web") => s["port"] = json!(web),
            _ => {}
        }
    }
    write_json(&file, &all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Project;

    #[test]
    fn what_is_made_is_a_project_that_keeps_its_own_git_settings() {
        let d = tempfile::tempdir().unwrap();
        let demo = d.path().join("a demo folder");
        make(&demo).unwrap();
        let hooks = demo.join("no-hooks").display().to_string();
        for name in [API, WEB] {
            let at = demo.join("project").join(name);
            let get = |at: &Path, key: &str| git(at, &["config", "--local", key]).unwrap();
            for (key, value) in [
                ("user.name", "Demo"),
                ("user.email", "demo@example.com"),
                ("commit.gpgsign", "false"),
                ("push.gpgSign", "false"),
                ("merge.verifySignatures", "false"),
                ("core.autocrlf", "false"),
                ("core.hooksPath", &hooks),
                ("protocol.file.allow", "always"),
            ] {
                assert_eq!(get(&at, key).trim(), value, "{name} {key}");
            }
            let bare = demo.join("remotes").join(format!("{name}.git"));
            let config = fs::read_to_string(bare.join("config")).unwrap();
            // git writes the names of settings in small letters
            assert!(config.to_lowercase().contains("hookspath"), "{config}");
            let head = git(&at, &["rev-parse", "HEAD", "origin/main"]).unwrap();
            let head: Vec<&str> = head.lines().collect();
            assert_eq!(head.first(), head.last(), "{name}");
        }
        let p = Project::load(&demo.join("project"), None).unwrap();
        assert_eq!(
            (&*p.name, p.repos.len(), p.services.len()),
            ("Lantern", 2, 2)
        );
        assert_eq!(p.front().map(|s| &*s.id), Some("web"));
    }

    #[test]
    fn the_list_has_every_task_under_its_tier() {
        let text = requirements();
        let items = text.lines().filter(|x| x.starts_with("- **LRN-")).count();
        assert_eq!((items, TASKS.len()), (14, 14));
        for head in [
            "## Must have (5)",
            "## Should have (5)",
            "## Could have (4)",
        ] {
            assert!(text.contains(head), "{head}:\n{text}");
        }
        for x in TASKS {
            for before in x.waits {
                assert!(TASKS.iter().any(|y| y.id == *before), "{before}");
            }
        }
    }

    #[test]
    fn ports_change_only_if_one_is_taken() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("project/midas.json");
        let mut own = project_file(FIRST_PORTS);
        own["name"] = json!("Changed by hand");
        write_json(&file, &own).unwrap();
        let before = fs::read_to_string(&file).unwrap();

        choose_ports(d.path(), |_| true).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), before);

        choose_ports(d.path(), |p| p != FIRST_PORTS.1).unwrap();
        let after = fs::read_to_string(&file).unwrap();
        assert_eq!(
            after,
            before.replace("8811,", "8821,").replace("8812\n", "8822\n")
        );
        assert!(choose_ports(d.path(), |_| false).is_err());
    }
}
