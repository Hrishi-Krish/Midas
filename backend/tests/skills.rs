//! Skills and plugins: editing them, and drafts written by Claude, which stay apart until they are applied.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    clippy::needless_pass_by_value,
    reason = "a test should stop at the first surprise, and json!(..) is passed straight in"
)]
mod common;

use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use tempfile::TempDir;

use common::{Scripted, ctx, says, until};
use midas::runner::Runner;
use midas::skills::{self, Place};

const GOOD: &str =
    "---\nname: notes\ndescription: \"Writes notes. Use it for releases.\"\n---\n\nDo it.\n";

struct Desk {
    d: TempDir,
    r: Arc<Runner>,
}

impl Desk {
    fn new() -> Desk {
        let d = tempfile::tempdir().unwrap();
        let r = Self::open(d.path());
        Desk { d, r }
    }
    fn open(d: &Path) -> Arc<Runner> {
        Runner::new(Arc::new(ctx(d)), Scripted::new(d), true).unwrap()
    }
    fn act(&self, d: Value) -> Option<String> {
        self.r.skill_action(&d)
    }
    fn ok(&self, d: Value) {
        assert_eq!(self.act(d), None);
    }
    /// A path in the project's folder of skills.
    fn at(&self, path: &str) -> std::path::PathBuf {
        self.d.path().join("Mimir/.claude/skills").join(path)
    }
    fn text(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap()
    }
    fn put(&self, path: &str, text: &str) {
        let at = self.at(path);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(at, text).unwrap();
    }
    fn print(&self, path: &str) -> String {
        skills::print(self.text(path).as_bytes())
    }
    /// What Claude writes next.
    fn writes(&self, files: Value) {
        fs::write(self.d.path().join("craft"), files.to_string()).unwrap();
    }
    fn ended(&self) -> Value {
        until(&self.r, "the draft", 15, || {
            self.r.craft()["state"] != "working"
        });
        self.r.craft()
    }
    fn asks(&self) -> Vec<Value> {
        let text = fs::read_to_string(self.d.path().join("asks.log")).unwrap_or_default();
        text.lines()
            .map(|x| serde_json::from_str(x).unwrap())
            .collect()
    }
    fn copies(&self) -> usize {
        fs::read_dir(skills::kept(&self.r.ctx)).map_or(0, Iterator::count)
    }
}

fn write(name: &str, text: &str) -> Value {
    json!({"action": "skill-write", "place": "project", "kind": "skill", "new": true, "name": name, "text": text})
}

#[test]
fn a_new_skill_and_a_new_plugin_have_nothing_wrong() {
    let k = Desk::new();
    let about = "Writes \"notes\": use it for releases, e.g. #3";
    for kind in ["skill", "plugin"] {
        k.ok(json!({"action": "skill-new", "place": "project", "kind": kind, "name": format!("a-{kind}"), "about": about}));
    }
    let v = skills::view(&k.r.ctx, Place::Project);
    for (i, kind) in ["plugin", "skill"].iter().enumerate() {
        let x = &v["items"][i];
        assert_eq!(
            (&x["kind"], &x["about"], &x["bad"]),
            (&json!(kind), &json!(about), &json!([]))
        );
    }
    let again = json!({"action": "skill-new", "place": "project", "kind": "skill", "name": "a-skill", "about": "x"});
    says(k.act(again), "already one");
    says(k.act(json!({"action": "skill-new", "place": "project", "kind": "skill", "name": "../x", "about": "x"})), "small letters");
}

#[test]
fn saving_never_overwrites_what_changed_meanwhile() {
    let k = Desk::new();
    k.put("notes/SKILL.md", GOOD);
    let save = |path: &str, text: &str, print: &str| json!({"action": "skill-save", "place": "project", "name": "notes", "path": path, "text": text, "print": print});
    let print = k.print("notes/SKILL.md");
    k.ok(save("SKILL.md", "mine", &print));
    says(k.act(save("SKILL.md", "late", &print)), "changed on disk");
    says(k.act(save("SKILL.md", "late", "")), "already a file");
    says(
        k.act(save("../other/SKILL.md", "x", "")),
        "inside the folder",
    );
    assert_eq!(k.text("notes/SKILL.md"), "mine");
    k.ok(save("references/a.md", "more", ""));
    assert_eq!(k.text("notes/references/a.md"), "more");
}

#[test]
fn a_file_keeps_its_line_ends() {
    let k = Desk::new();
    k.put("notes/SKILL.md", "a\r\nb\r\n");
    let print = k.print("notes/SKILL.md");
    k.ok(json!({"action": "skill-save", "place": "project", "name": "notes", "path": "SKILL.md", "text": "a\nc\n", "print": print}));
    assert_eq!(k.text("notes/SKILL.md"), "a\r\nc\r\n");
}

#[test]
fn deleting_keeps_a_copy_and_never_follows_a_link() {
    let k = Desk::new();
    k.put("notes/SKILL.md", GOOD);
    let theirs = k.d.path().join("theirs");
    fs::create_dir_all(&theirs).unwrap();
    fs::write(theirs.join("SKILL.md"), GOOD).unwrap();
    std::os::unix::fs::symlink(&theirs, k.at("linked")).unwrap();
    for name in ["notes", "linked"] {
        k.ok(json!({"action": "skill-delete", "place": "project", "name": name}));
        assert!(!k.at(name).exists());
    }
    assert!(theirs.join("SKILL.md").exists());
    assert_eq!(k.copies(), 2);
    says(
        k.act(json!({"action": "skill-delete", "place": "project", "name": "notes"})),
        "no longer there",
    );
}

#[test]
fn a_draft_is_not_used_until_it_is_applied() {
    let k = Desk::new();
    k.writes(json!({"./SKILL.md": GOOD, "./references/a.md": "a"}));
    k.ok(write("notes", "Write release notes"));
    let x = k.ended();
    assert_eq!(
        (&x["state"], &x["bad"]),
        (&json!("done"), &json!([])),
        "{x}"
    );
    assert_eq!(x["files"].as_array().unwrap().len(), 2, "{x}");
    assert!(!k.at("notes").exists());
    says(k.act(write("other", "x")), "already a draft");
    let ask = &k.asks()[0];
    assert!(
        ask["msg"]
            .as_str()
            .unwrap()
            .ends_with("Write release notes\n"),
        "{ask}"
    );
    let args = ask["args"].to_string();
    assert!(
        !args.contains("Bash\",") && args.contains(" guard"),
        "{args}"
    );

    k.ok(json!({"action": "skill-apply", "name": "notes"}));
    assert_eq!(k.text("notes/references/a.md"), "a");
    assert_eq!(k.r.craft(), Value::Null);
}

#[test]
fn a_second_request_goes_on_in_the_same_conversation_and_counts_once() {
    let k = Desk::new();
    k.writes(json!({"./SKILL.md": GOOD}));
    k.ok(write("notes", "Write it"));
    k.ended();
    k.ok(json!({"action": "skill-more", "text": "Shorter"}));
    let x = k.ended();
    let costs: Vec<f64> = x["wishes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["cost"].as_f64().unwrap())
        .collect();
    assert_eq!(costs.len(), 2);
    assert!(
        (costs[0] - 0.3).abs() < 1e-9 && (costs[1] - 0.2).abs() < 1e-9,
        "{costs:?}"
    );
    let asks = k.asks();
    assert_eq!(asks[1]["msg"], "Shorter");
    assert!(asks[1]["args"].to_string().contains("--resume"));
    k.r.count();
    let used = k.r.usage_view();
    let runs: Vec<&Value> = used["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["task"] == "SKILLS")
        .collect();
    let sum: f64 = runs.iter().map(|r| r["cost"].as_f64().unwrap()).sum();
    assert!((sum - 0.5).abs() < 1e-6, "{runs:?}");
}

#[test]
fn a_draft_of_changes_replaces_the_files_and_keeps_the_old_ones() {
    let k = Desk::new();
    k.put("notes/SKILL.md", GOOD);
    k.put("notes/old.md", "old");
    let change =
        json!({"action": "skill-write", "place": "project", "name": "notes", "text": "Improve it"});
    k.writes(json!({"./SKILL.md": GOOD.replace("Do it.", "Do it well.")}));
    k.ok(change);
    let x = k.ended();
    let files = x["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{x}");
    assert_eq!(
        (&files[0]["st"], &files[0]["add"], &files[0]["del"]),
        (&json!("M"), &json!(1), &json!(1))
    );

    k.put("notes/old.md", "edited meanwhile");
    says(
        k.act(json!({"action": "skill-apply", "name": "notes"})),
        "changed on disk",
    );
    k.ok(json!({"action": "skill-apply", "name": "notes", "force": true}));
    assert!(k.text("notes/SKILL.md").contains("Do it well."));
    assert_eq!(k.text("notes/old.md"), "old");
    assert_eq!(k.copies(), 1);
}

#[test]
fn an_unfinished_draft_cannot_be_applied() {
    let k = Desk::new();
    k.ok(write("notes", "Write it"));
    k.ended();
    says(
        k.act(json!({"action": "skill-apply", "name": "notes"})),
        "not a whole skill",
    );
    k.ok(json!({"action": "skill-discard"}));
    assert_eq!(k.r.craft(), Value::Null);
}

#[test]
fn writing_can_be_stopped_and_survives_a_restart() {
    let k = Desk::new();
    k.ok(write("notes", "slow"));
    until(&k.r, "the start", 15, || !k.asks().is_empty());
    says(k.act(json!({"action": "skill-discard"})), "still writing");
    k.ok(json!({"action": "skill-cancel"}));
    let x = k.ended();
    assert_eq!(
        (&x["state"], &x["wishes"][0]["error"]),
        (&json!("failed"), &json!("You stopped it."))
    );

    k.ok(json!({"action": "skill-more", "text": "slow again"}));
    until(&k.r, "the second start", 15, || k.asks().len() == 2);
    k.r.shutdown();
    k.ended();
    let again = Desk::open(k.d.path());
    let x = again.craft();
    assert_eq!(
        (&x["state"], &x["name"]),
        (&json!("failed"), &json!("notes"))
    );
    assert!(
        x["wishes"][1]["error"]
            .as_str()
            .is_some_and(|e| !e.is_empty())
    );
}

#[test]
fn agents_get_the_projects_plugins_that_work() {
    let k = Desk::new();
    k.put("good/.claude-plugin/plugin.json", r#"{"name": "good"}"#);
    k.put("broken/.claude-plugin/plugin.json", "{");
    k.put("notes/SKILL.md", GOOD);
    assert_eq!(
        skills::for_agents(&k.r.ctx),
        [k.r.ctx.root.join(".claude/skills/good")]
    );
}
