//! What the findings say about blocked tries and cut-off runs, from logs written here. No AI cost.
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
use std::fs;
use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};

use midas::usage::Usage;

fn add_lines(file: &Path, rows: &[Value]) {
    let mut f = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(file)
        .unwrap();
    for x in rows {
        writeln!(f, "{x}").unwrap();
    }
}

/// The findings on one task whose logs hold these lines: agent name to lines.
fn tips(logs: &[(&str, Vec<Value>)]) -> Vec<Value> {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir(d.path().join("logs")).unwrap();
    for (agent, rows) in logs {
        add_lines(&d.path().join(format!("logs/{agent}.jsonl")), rows);
    }
    let tasks = [("T".to_string(), d.path().to_path_buf(), vec![])];
    Usage::default().refresh(&tasks).unwrap().tips
}

/// The detail and the advice of the finding whose title holds this.
fn finding(tips: &[Value], title: &str) -> Option<(String, String)> {
    let x = tips
        .iter()
        .find(|x| x["title"].as_str().unwrap().contains(title))?;
    let text = |k: &str| x[k].as_str().unwrap().to_string();
    Some((text("detail"), text("tip")))
}

fn mark(step: &str) -> Value {
    json!({"type": "autobuild", "step": step})
}
fn ended(why: &str) -> Value {
    json!({"type": "autobuild", "ended": why})
}
fn init() -> Value {
    json!({"type": "system", "subtype": "init", "session_id": "a"})
}
fn good() -> Value {
    json!({"type": "result", "is_error": false})
}
fn refused() -> Value {
    json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected"}})
}
fn used(id: &str, name: &str, input: &Value) -> Value {
    json!({"type": "assistant", "message": {"id": id, "content": [{"type": "tool_use", "id": id, "name": name, "input": input}]}})
}
fn blocked(id: &str, why: &str) -> Value {
    json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": id, "is_error": true, "content": format!("Blocked by autobuild: {why}")}]}})
}

const GIT: &str = "git state changes are done by the runner only. Leave changes uncommitted.";
const OUTSIDE: &str = "/etc/hosts is outside this feature's folders (/w).";

#[test]
fn blocked_tries_name_each_rule_with_an_example() {
    let found = tips(&[(
        "tester",
        vec![
            init(),
            used("1", "Write", &json!({"file_path": "/etc/hosts"})),
            blocked("1", OUTSIDE),
            used("2", "Bash", &json!({"command": "git commit -m x"})),
            blocked("2", GIT),
            used("3", "Bash", &json!({"command": "git push"})),
            blocked("3", GIT),
            good(),
        ],
    )]);
    let (detail, tip) = finding(&found, "tried 3 things").unwrap();
    assert!(
        detail.ends_with(
            "2 × git commands that change something, such as \"git commit -m x\"; 1 × edits outside the task's folders, such as \"/etc/hosts\"."
        ),
        "{detail}"
    );
    assert!(tip.contains("backend/src/guard.rs"), "{tip}");
}

#[test]
fn a_long_example_is_one_short_line() {
    let long = format!("git push\n\n  {}", "é".repeat(200));
    let found = tips(&[(
        "tester",
        vec![
            init(),
            used("1", "Bash", &json!({"command": long})),
            blocked("1", GIT),
            blocked("unknown", OUTSIDE),
            good(),
        ],
    )]);
    let (detail, _) = finding(&found, "tried 2 things").unwrap();
    let short = format!("such as \"git push {}…\"", "é".repeat(71));
    assert!(detail.contains(&short), "{detail}");
    assert!(
        detail.ends_with("1 × edits outside the task's folders."),
        "{detail}"
    );
}

#[test]
fn each_reason_is_named_and_gets_its_own_advice() {
    for (why, label, by_the_user) in [
        ("stopped", "ended by Stop building", true),
        ("paused", "ended by pausing the task", true),
        ("dropped", "ended by skipping or deleting the task", true),
        ("limit", "ended by Claude's usage limit", false),
        ("budget", "reached the budget", false),
        ("auth", "ended because Claude was signed out", false),
        ("silent", "silent for 45 minutes", false),
        ("error", "ended with an error", false),
        ("push_stopped", "ended by Stop the push", false),
        ("late", "reached its time limit", false),
        ("something new", "reason not recorded", false),
    ] {
        let found = tips(&[("planner", vec![init(), ended(why)])]);
        let (detail, tip) = finding(&found, "cut off").unwrap();
        assert!(detail.contains(label), "{why}: {detail}");
        assert_eq!(tip.contains("Pause building"), by_the_user, "{why}: {tip}");
    }
}

#[test]
fn the_advice_for_runs_the_user_ended_is_given_once() {
    let found = tips(&[(
        "planner",
        vec![
            init(),
            ended("stopped"),
            init(),
            ended("paused"),
            init(),
            ended("paused"),
        ],
    )]);
    let (detail, tip) = finding(&found, "3 agent runs").unwrap();
    assert!(
        detail.starts_with("2 × ended by pausing the task (planner on T); 1 × ended by Stop"),
        "{detail}"
    );
    assert_eq!(tip.matches("Pause building").count(), 1, "{tip}");
}

#[test]
fn an_old_log_says_what_it_can() {
    let found = tips(&[
        ("planner", vec![init(), init(), good()]),
        (
            "tester",
            vec![
                init(),
                json!({"type": "result", "subtype": "error_max_budget_usd", "is_error": true}),
            ],
        ),
        (
            "brainstorm",
            vec![
                init(),
                refused(),
                json!({"type": "result", "is_error": true, "result": "failed"}),
            ],
        ),
    ]);
    let (detail, _) = finding(&found, "3 agent runs").unwrap();
    for part in [
        "reason not recorded (planner on T)",
        "reached the budget (tester on T)",
        "ended by Claude's usage limit (brainstormer on T)",
    ] {
        assert!(detail.contains(part), "{detail}");
    }
}

#[test]
fn a_run_counts_once_it_is_known_to_be_over() {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir(d.path().join("logs")).unwrap();
    let p = d.path().join("logs/planner.jsonl");
    let tasks = [("T".to_string(), d.path().to_path_buf(), vec![])];
    let mut u = Usage::default();
    add_lines(&p, &[mark("plan"), init()]);
    assert!(finding(&u.refresh(&tasks).unwrap().tips, "cut off").is_none());
    add_lines(&p, &[ended("paused")]);
    let (detail, _) = finding(&u.refresh(&tasks).unwrap().tips, "cut off").unwrap();
    assert!(detail.contains("pausing"), "{detail}");
}

#[test]
fn a_reason_stays_with_its_own_run() {
    // The second Claude died before it began, so what ended it says nothing about the first.
    let found = tips(&[(
        "planner",
        vec![
            mark("plan"),
            init(),
            ended("paused"),
            mark("plan"),
            ended("error"),
        ],
    )]);
    let (detail, _) = finding(&found, "1 agent run").unwrap();
    assert_eq!(detail, "1 × ended by pausing the task (planner on T).");
}

#[test]
fn a_run_that_went_well_after_a_refusal_is_not_cut_off() {
    let found = tips(&[("planner", vec![init(), refused(), good()])]);
    assert!(finding(&found, "cut off").is_none());
}
