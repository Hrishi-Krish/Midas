//! What is counted from the agents' logs: the time commands took, and files opened or searched.
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
use std::fs;

use midas::usage::{Found, Usage};
use serde_json::{Value, json};

/// The time `secs` after the start, as Claude writes it.
fn time(secs: i64) -> String {
    chrono::DateTime::from_timestamp(1_700_000_000 + secs, 0)
        .unwrap()
        .to_rfc3339()
}

fn init() -> Value {
    json!({"type": "system", "subtype": "init", "session_id": "a"})
}

fn call(secs: i64, id: &str, name: &str, input: &Value) -> Value {
    json!({"type": "assistant", "timestamp": time(secs), "message": {"id": id, "content": [{"type": "tool_use", "id": id, "name": name, "input": input}]}})
}

fn run(secs: i64, id: &str, command: &str) -> Value {
    call(secs, id, "Bash", &json!({"command": command}))
}

fn back(secs: i64, id: &str, failed: bool) -> Value {
    json!({"type": "user", "timestamp": time(secs), "message": {"content": [{"type": "tool_result", "tool_use_id": id, "is_error": failed, "content": ""}]}})
}

fn said(secs: i64) -> Value {
    json!({"type": "assistant", "timestamp": time(secs), "message": {"id": format!("said{secs}"), "content": []}})
}

fn read(rows: &[Value]) -> Found {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir(d.path().join("logs")).unwrap();
    let lines: Vec<String> = rows.iter().map(Value::to_string).collect();
    fs::write(d.path().join("logs/tester.jsonl"), lines.join("\n") + "\n").unwrap();
    let tasks = [("T".to_string(), d.path().to_path_buf(), vec![])];
    Usage::default().refresh(&tasks).unwrap()
}

fn tip<'a>(found: &'a Found, title: &str) -> Option<&'a str> {
    let has = |x: &&Value| x["title"].as_str().unwrap().contains(title);
    found
        .tips
        .iter()
        .find(has)
        .map(|x| x["detail"].as_str().unwrap())
}

#[test]
fn either_kind_of_time_gives_a_start_and_a_length() {
    for field in ["timestamp", "written_at"] {
        let at = |secs| json!({"type": "assistant", field: time(secs), "message": {"content": []}});
        let found = read(&[init(), at(10), at(70), at(40)]);
        assert_eq!(found.runs[0].at, Some(1_700_000_010.0), "{field}");
        assert_eq!(found.runs[0].ms, 60_000, "{field}"); // the latest, not the last
    }
}

#[test]
fn commands_side_by_side_count_once_and_gaps_not_at_all() {
    let found = read(&[
        init(),
        run(0, "1", "a"),
        run(10, "2", "b"),
        run(20, "1", "a"), // logged twice
        back(60, "1", false),
        back(90, "2", true),
        run(200, "3", "c"),
        back(230, "3", false),
        said(300),
    ]);
    assert_eq!(found.runs[0].wait, 120_000);
    assert_eq!(found.runs[0].slowest, Some(("b".into(), 80_000)));
}

#[test]
fn a_command_without_a_result_counts_up_to_the_last_line() {
    let found = read(&[
        init(),
        said(0),
        run(10, "1", "a"),
        said(40),
        init(),
        said(1000),
        said(1010),
    ]);
    let waits: Vec<i64> = found.runs.iter().map(|x| x.wait).collect();
    assert_eq!(waits, [30_000, 0]);
}

#[test]
fn a_long_wait_names_the_slowest_command() {
    let of = |command: i64, all: i64| {
        read(&[
            init(),
            said(0),
            run(0, "1", "cargo test"),
            back(command, "1", false),
            said(all),
        ])
    };
    let found = of(7 * 60, 10 * 60);
    assert_eq!(
        tip(&found, "waiting for its own commands"),
        Some("10 min in all, for 1 commands. The slowest took 7 min: cargo test")
    );
    for (command, all) in [(5, 6), (7, 20)] {
        let found = of(command * 60, all * 60);
        assert_eq!(tip(&found, "waiting for"), None, "{command} of {all}");
    }
}

#[test]
fn a_log_without_times_gives_no_waiting_finding() {
    let found = read(&[
        init(),
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "1", "name": "Bash", "input": {"command": "a"}}]}}),
        json!({"type": "result", "duration_ms": 1_200_000, "duration_api_ms": 1000}),
    ]);
    assert_eq!((found.runs[0].wait, &found.runs[0].slowest), (0, &None));
    assert_eq!(tip(&found, "waiting for"), None);
}

#[test]
fn a_long_command_is_shown_cut_on_one_line() {
    let command = format!("echo one\n  echo {}", "x".repeat(100));
    let found = read(&[
        init(),
        run(0, "1", &command),
        back(8 * 60, "1", false),
        said(9 * 60),
    ]);
    let detail = tip(&found, "waiting for").unwrap();
    let shown = format!(": echo one echo {}…", "x".repeat(66));
    assert!(detail.ends_with(&shown), "{detail}");
}

#[test]
fn the_time_of_a_helper_agent_does_not_count() {
    let found = read(&[
        init(),
        call(0, "1", "Agent", &json!({"prompt": "look"})),
        back(8 * 60, "1", false),
        said(9 * 60),
    ]);
    assert_eq!(found.runs[0].wait, 0);
}

const OPENED: &str = "opened the same files";

/// A log that makes each of these calls, one after another.
fn calls(all: &[(&str, Value)]) -> Found {
    let mut rows = vec![init()];
    for (i, (name, input)) in (0..).zip(all) {
        rows.push(call(i, &i.to_string(), name, input));
    }
    read(&rows)
}

fn bash(command: &str) -> (&'static str, Value) {
    ("Bash", json!({"command": command}))
}

#[test]
fn a_file_read_five_times_is_found() {
    let reads: Vec<_> = (0..5)
        .map(|i| {
            (
                "Read",
                json!({"file_path": "/w/features/A-1/repo/ui/index.html", "offset": i}),
            )
        })
        .collect();
    let found = calls(&reads);
    assert!(
        tip(&found, OPENED)
            .unwrap()
            .contains("ui/index.html 5 times")
    );
    let seds: Vec<_> = (0..5)
        .map(|i| bash(&format!("sed -n {i},9p ui/index.html")))
        .collect();
    assert!(
        tip(&calls(&seds), OPENED)
            .unwrap()
            .contains("ui/index.html 5 times")
    );
}

#[test]
fn searching_a_file_does_not_open_it() {
    let searches: Vec<_> = (0..5)
        .map(|i| bash(&format!(r#"grep -n "a|b{i}" ui/index.html | head"#)))
        .collect();
    assert_eq!(tip(&calls(&searches), OPENED), None);
}

#[test]
fn searches_are_counted_apart() {
    let mut all: Vec<_> = (0..5)
        .map(|i| bash(&format!("sed -n {i},9p ui/index.html")))
        .collect();
    all.extend((0..3).map(|i| bash(&format!("rg word{i} ui/index.html"))));
    all.push(("Grep", json!({"pattern": "x", "path": "ui/index.html"})));
    let found = calls(&all);
    let detail = tip(&found, OPENED).unwrap();
    assert!(
        detail.contains("ui/index.html 5 times")
            && detail.contains("4 searches in files, counted apart"),
        "{detail}"
    );
}

#[test]
fn a_file_searched_and_opened_by_one_command_counts_as_opened() {
    let all: Vec<_> = (0..5)
        .map(|i| {
            bash(&format!(
                "grep -n x{i} ui/index.html; sed -n 1,5p ui/index.html"
            ))
        })
        .collect();
    let found = calls(&all);
    let detail = tip(&found, OPENED).unwrap();
    assert!(
        detail.contains("ui/index.html 5 times") && !detail.contains("searches"),
        "{detail}"
    );
}

#[test]
fn exact_repeats_are_still_found() {
    let all = vec![bash("echo hi"); 4];
    let found = calls(&all);
    assert!(
        tip(&found, OPENED)
            .unwrap()
            .contains("3 commands were exact repeats")
    );
}
