//! What is counted from the agents' logs, and what the findings say: the time commands took, files opened or
//! searched, blocked tries and cut-off runs. The logs are written here. No AI cost.
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
use std::fs;
use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};

use midas::usage::{Found, Usage};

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

fn broke(id: &str, said: &str) -> Value {
    json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": id, "is_error": true, "content": said}]}})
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

/// A tester's log with `calls` commands, of which the first ones fail as said.
fn failing(calls: usize, failures: &[(&str, &str)]) -> Vec<Value> {
    let mut rows = vec![init()];
    for n in 0..calls {
        let id = n.to_string();
        let (command, said) = failures.get(n).copied().unwrap_or(("ls", ""));
        rows.push(used(&id, "Bash", &json!({"command": command})));
        if !said.is_empty() {
            rows.push(broke(&id, said));
        }
    }
    rows
}

#[test]
fn failed_commands_are_named_by_kind_with_an_example() {
    let gone = "Exit code 1\n(eval):cd:1: no such file or directory: Midas";
    let none = "Exit code 1\n(eval):1: no matches found: *.rs";
    let mut rows = failing(
        20,
        &[
            ("grep x *.rs", none),
            ("cd Midas", gone),
            ("cd Midas && ls", gone),
            ("cd Midas && pwd", gone),
            ("make", "Exit code 2\nboom"),
        ],
    );
    rows.push(used("b", "Bash", &json!({"command": "git push"})));
    rows.push(blocked("b", GIT));
    rows.push(broke("unknown", none));
    rows.push(good());
    let found = tips(&[("tester", rows)]);
    let (detail, _) = finding(&found, "% of the tester's commands failed").unwrap();
    assert_eq!(
        detail,
        "6 of 21, most of them on T. 3 × a folder that is not there, such as \"cd Midas\"; \
         2 × a file pattern without a match, such as \"grep x *.rs\"; 1 × other, such as \"make\"."
    );
    assert!(finding(&found, "tried").is_none(), "one try is no finding");
}

#[test]
fn a_failure_without_its_call_has_no_example_and_a_long_one_is_cut() {
    let long = "x".repeat(100);
    let mut rows = failing(20, &[(long.as_str(), "boom")]);
    rows.push(broke("unknown", "cd: a: No such file or directory"));
    rows.push(good());
    let found = tips(&[("tester", rows)]);
    let (detail, _) = finding(&found, "commands failed").unwrap();
    let cut = format!("1 × other, such as \"{}…\"", "x".repeat(80));
    assert!(detail.contains(&cut), "{detail}");
    assert!(
        detail.ends_with("1 × a folder that is not there."),
        "{detail}"
    );
}

#[test]
fn each_kind_of_failure_is_told_apart() {
    for (said, kind) in [
        (
            "Exit code 1\n(eval):cd:1: no such file or directory: Midas",
            "a folder that is not there",
        ),
        (
            "fatal: cannot change to 'Midas': No such file or directory",
            "a folder that is not there",
        ),
        (
            "(eval):1: no matches found: *.rs",
            "a file pattern without a match",
        ),
        (
            "File content (285.1KB) exceeds maximum allowed size (256KB).",
            "a file too large to read whole",
        ),
        (
            "cat: a.txt: No such file or directory",
            "a file that is not there",
        ),
        ("File does not exist.", "a file that is not there"),
        ("sh: foo: command not found", "a program that is not there"),
        (
            "Command timed out after 2m 0.0s",
            "a command that took too long",
        ),
        (
            "String to replace not found in file.",
            "an edit that did not fit the file",
        ),
        (
            "File has not been read yet. Read it first before writing to it.",
            "an edit that did not fit the file",
        ),
        (
            "Permission to use Bash with command ls has been denied.",
            "a call that was not permitted",
        ),
        (
            "Cancelled: parallel tool call Bash(ls) errored",
            "a call given up because one beside it failed",
        ),
    ] {
        let found = tips(&[("tester", failing(20, &[("a", said), ("b", said)]))]);
        let (detail, _) = finding(&found, "commands failed").unwrap();
        let part = format!("2 × {kind}, such as \"a\".");
        assert!(detail.ends_with(&part), "{said}: {detail}");
    }
}

#[test]
fn words_in_the_middle_of_a_long_output_do_not_name_the_kind() {
    let said = format!("{0}command not found{0}", "x".repeat(600));
    let found = tips(&[("tester", failing(20, &[("a", &said), ("b", &said)]))]);
    let (detail, _) = finding(&found, "commands failed").unwrap();
    assert!(detail.contains("2 × other"), "{detail}");
}

#[test]
fn few_calls_or_few_failures_give_no_finding() {
    let boom = [("a", "boom"); 3];
    for rows in [failing(19, &boom), failing(50, &boom)] {
        let found = tips(&[("tester", rows)]);
        assert!(finding(&found, "commands failed").is_none(), "{found:?}");
    }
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
fn runs_that_could_not_reach_claude_are_nothing_to_improve() {
    let outage = || json!({"type": "result", "is_error": true, "result": "x", "api_error": "connection_failed"});
    let found = tips(&[(
        "planner",
        vec![init(), outage(), init(), ended("unreachable")],
    )]);
    assert!(finding(&found, "cut off").is_none(), "{found:?}");
    let found = tips(&[("planner", vec![init(), outage(), init(), ended("error")])]);
    assert!(finding(&found, "1 agent run").is_some(), "{found:?}");

    let d = tempfile::tempdir().unwrap();
    fs::create_dir(d.path().join("logs")).unwrap();
    add_lines(
        &d.path().join("logs/planner.jsonl"),
        &[init(), outage(), init(), good()],
    );
    let tasks = [("T".to_string(), d.path().to_path_buf(), vec![])];
    let rows = Usage::default().refresh(&tasks).unwrap().runs;
    let rows: Vec<Value> = rows
        .iter()
        .map(|x| serde_json::to_value(x).unwrap())
        .collect();
    assert_eq!(rows[0]["away"], true, "{rows:?}");
    assert_eq!(rows[1].get("away"), None, "{rows:?}");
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

/// The time `secs` after the start, as Claude writes it.
fn time(secs: i64) -> String {
    chrono::DateTime::from_timestamp(1_700_000_000 + secs, 0)
        .unwrap()
        .to_rfc3339()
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
