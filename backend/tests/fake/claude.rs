//! Stands in for the claude CLI: speaks the same stream format and follows a scripted scenario. Costs nothing.
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    reason = "it only runs in tests, and json!(..) is passed straight in"
)]
use std::fs::{self, OpenOptions};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::exit;

use serde_json::{Value, json};

fn emit(mut d: Value) {
    if d["type"] == "result" {
        d["written_at"] = json!(chrono::Utc::now().to_rfc3339()); // as claude does: it dates the run
    }
    println!("{d}");
}

fn heard() -> String {
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).unwrap();
    serde_json::from_str::<Value>(&line)
        .map(|d| {
            d["message"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .unwrap_or_default()
}

fn note(file: PathBuf, d: Value) {
    let mut f = OpenOptions::new()
        .append(true)
        .create(true)
        .open(file)
        .unwrap();
    f.write_all(format!("{d}\n").as_bytes()).unwrap();
}

fn end() -> ! {
    let _ = std::io::stdin().read_to_end(&mut vec![]); // Midas closes the input when it has seen the result
    exit(0)
}

/// Claude cannot be reached: the file `down-<agent>` holds how the next calls fail, one word each. `none`: no
/// connection. A number: that status. `crash`: no result at all.
fn down(sc: &Path, name: &str) {
    let file = sc.join(format!("down-{name}"));
    let Ok(text) = fs::read_to_string(&file) else {
        return;
    };
    let mut words = text.split_whitespace();
    let Some(how) = words.next() else {
        return;
    };
    let rest: Vec<&str> = words.collect();
    if rest.is_empty() {
        fs::remove_file(&file).unwrap();
    } else {
        fs::write(&file, rest.join(" ")).unwrap();
    }
    if how == "crash" {
        exit(3);
    }
    let (said, error, status) = how.parse::<u16>().map_or_else(
        |_| {
            (
                "API Error: Connection refused (ECONNREFUSED)".to_string(),
                json!("connection_failed"),
                Value::Null,
            )
        },
        |x| {
            (
                format!("API Error: {x} it did not work"),
                Value::Null,
                json!(x),
            )
        },
    );
    emit(
        json!({"type": "assistant", "is_api_error_message": true, "message": {"model": "<synthetic>", "content": [{"type": "text", "text": said}]}}),
    );
    emit(
        json!({"type": "result", "subtype": "success", "is_error": true, "result": said, "api_error": error, "api_error_status": status, "total_cost_usd": 0, "modelUsage": {}}),
    );
    exit(1);
}

/// Settles a merge conflict: the n-th answer writes the files in `settle-n` and says what `settle-say` holds.
fn settle(sc: &Path, args: &str, msg: &str) -> ! {
    let log = sc.join("settles.log");
    let n = fs::read_to_string(&log).map_or(0, |x| x.lines().count()) + 1;
    note(log, json!({"args": args, "msg": msg}));
    down(sc, "settle");
    if fs::remove_file(sc.join("settle-slow")).is_ok() {
        std::thread::sleep(std::time::Duration::from_secs(20));
    }
    if let Ok(text) = fs::read_to_string(sc.join(format!("settle-{n}"))) {
        let files: serde_json::Map<String, Value> = serde_json::from_str(&text).unwrap();
        for (file, text) in files {
            fs::write(file, text.as_str().unwrap()).unwrap();
        }
    }
    let say = fs::read_to_string(sc.join("settle-say")).unwrap_or_else(|_| "Both fit now.".into());
    emit(
        json!({"type": "result", "subtype": "success", "is_error": false, "result": say, "total_cost_usd": 0.1 * n as f64}),
    );
    end();
}

/// The task's own words. The brainstorm gets all lines of them, up to the queue note.
fn requirement(msg: &str) -> Option<&str> {
    let at = if msg.starts_with("**MV2-") {
        0
    } else {
        msg.find("\n**MV2-")? + 1
    };
    let rest = msg.get(at..)?;
    rest.split_once("\nQueue note:")
        .map(|x| x.0)
        .or_else(|| rest.lines().next())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let has = |x: &str| args.iter().any(|a| a == x);
    let after = |x: &str| {
        args.iter()
            .position(|a| a == x)
            .map(|i| args[i + 1].clone())
    };
    let sc = PathBuf::from(std::env::var("FAKE_DIR").unwrap());
    let sid = after("--resume").or_else(|| after("--session-id")).unwrap();
    emit(json!({"type": "system", "subtype": "init", "session_id": sid}));
    let msg = heard();
    // every call in full, so a test can tell what an agent was never told
    note(sc.join("told.log"), json!({"args": args[1..], "msg": msg}));
    if after("--tools").is_some_and(|x| x.contains("Write")) {
        // writes a skill or plugin: the files in `craft`, into the folder it was started in
        note(sc.join("asks.log"), json!({"args": args[1..], "msg": msg}));
        if msg.contains("slow") {
            std::thread::sleep(std::time::Duration::from_secs(20));
        }
        let text = fs::read_to_string(sc.join("craft")).unwrap_or_else(|_| "{}".into());
        let files: serde_json::Map<String, Value> = serde_json::from_str(&text).unwrap();
        for (file, text) in files {
            fs::create_dir_all(Path::new(&file).parent().unwrap()).unwrap();
            fs::write(file, text.as_str().unwrap()).unwrap();
        }
        let cost = if has("--resume") { 0.5 } else { 0.3 }; // the bill of the whole session
        emit(
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "I wrote it.", "total_cost_usd": cost, "modelUsage": {"x": {"inputTokens": 10, "outputTokens": 5}}}),
        );
        end();
    }
    if std::env::current_dir().is_ok_and(|x| x.extension().is_some_and(|x| x == "merge")) {
        settle(&sc, args.join(" ").as_str(), &msg);
    }
    if has("--tools") {
        // a question from the user: read-only, and never the original conversation
        note(sc.join("asks.log"), json!({"args": args[1..], "msg": msg}));
        if msg.contains("slow") {
            std::thread::sleep(std::time::Duration::from_secs(20));
        }
        let cost = if has("--fork-session") { 0.5 } else { 0.02 };
        emit(
            json!({"type": "assistant", "message": {"id": "m1", "usage": {"input_tokens": 10, "output_tokens": 5}, "content": [{"type": "text", "text": "Because **it is safer**."}]}}),
        );
        emit(
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Because **it is safer**.\n\n- `one`\n- two", "total_cost_usd": cost, "duration_ms": 900, "modelUsage": {"x": {"inputTokens": 10, "outputTokens": 5}}}),
        );
        end();
    }
    let mem = sc.join(format!("{sid}.json"));
    let mut st: Value = fs::read_to_string(&mem)
        .ok()
        .and_then(|x| serde_json::from_str(&x).ok())
        .unwrap_or(json!({"n": 0, "cost": 0.0}));
    if st.get("out").is_none() {
        st["out"] = json!(
            msg.split_once("must be to write `")
                .and_then(|x| x.1.split_once('`'))
                .expect("the rules name the result file")
                .0
        );
    }
    let out = PathBuf::from(st["out"].as_str().unwrap());
    let name = out.file_stem().unwrap().to_string_lossy().into_owned();
    let task = out
        .ancestors()
        .nth(2)
        .and_then(Path::file_name)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    st["n"] = json!(st["n"].as_i64().unwrap() + 1);
    let cost = st["cost"].as_f64().unwrap() + 0.1;
    st["cost"] = json!(cost);
    let tail: String = msg
        .chars()
        .skip(msg.chars().count().saturating_sub(400))
        .collect();
    note(
        sc.join("calls.log"),
        json!({"f": task, "name": name, "n": st["n"], "sid": sid, "resume": has("--resume"), "model": after("--model"), "msg": tail,
            "settings": after("--settings"), "mode": after("--permission-mode"), "budget": after("--max-budget-usd"),
            // the task's own words, which come early in a long message
            "line": requirement(&msg)}),
    );
    fs::write(&mem, st.to_string()).unwrap();

    // A flag is a file; it works once.
    let flag = |x: &str| fs::remove_file(sc.join(format!("{x}-{name}"))).is_ok();
    down(&sc, &name);
    if flag("limit") {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        emit(
            json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "resetsAt": now - 58.0, "unifiedWindows": {}}}),
        );
        emit(
            json!({"type": "result", "subtype": "success", "is_error": true, "result": "You've hit your session limit", "total_cost_usd": cost}),
        );
        exit(1);
    }
    if flag("crash") {
        exit(3);
    }
    if flag("budget") {
        emit(
            json!({"type": "result", "subtype": "error_max_budget_usd", "is_error": true, "total_cost_usd": 1.4}),
        );
        exit(1);
    }
    if flag("hang") {
        emit(
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "waiting for a message"}]}}),
        );
        let extra = heard();
        fs::write(sc.join("heard"), extra).unwrap();
    }
    // What an agent writes in the task's copy: file name to text.
    if let Ok(text) = fs::read_to_string(sc.join(format!("edit-{name}-{}", st["n"]))) {
        let files: serde_json::Map<String, Value> = serde_json::from_str(&text).unwrap();
        for (file, text) in files {
            fs::write(file, text.as_str().unwrap()).unwrap();
        }
    }
    let own = fs::read_to_string(sc.join("lanes")).ok();
    let lanes = own.map(|x| serde_json::from_str(&x).unwrap());
    let lanes = lanes.unwrap_or_else(|| json!([[{"lane": "BE-1", "repo": "mimir-backend"}, {"lane": "FE-1", "repo": "mimir-frontend"}]]));
    let mut o =
        json!({"status": "done", "summary": "ok", "decisions": [format!("{name} chose A")]});
    let mut add = |more: Value| {
        o.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
    };
    let kind = if name.starts_with("reviewer-") {
        "reviewer"
    } else {
        name.split("-r").next().unwrap()
    };
    match kind {
        "reviewer" if flag("garbled") => {}
        "reviewer" if flag("must") => add(
            json!({"must": [{"at": "mimir-backend/a.txt:1", "text": "a wrong number"}], "remarks": []}),
        ),
        "reviewer" => {
            add(json!({"must": [], "remarks": [{"at": "a.txt:1", "text": "a remark"}]}));
        }
        "triage" => add(
            json!({"queue": [{"id": "MV2-002", "status": "ready"}, {"id": "MV2-001", "status": "ready", "depends_on": ["MV2-002"]}, {"id": "MV2-003", "status": "ready"}, {"id": "MV2-072", "status": "in_progress"}]}),
        ),
        "ideas" if flag("none") => add(json!({"ideas": []})),
        "ideas" => {
            let new = format!("New idea {}", std::process::id());
            add(json!({"ideas": [
                {"title": new, "text": "Do *it*\nwell", "tier": "Should have"},
                {"title": new.to_uppercase(), "text": "the same again"},
                {"title": "two thing", "text": "it is there already"},
                {"title": ""},
                {"title": format!("{new} b"), "tier": "no such tier"},
                {"title": format!("{new} c")}
            ]}));
        }
        "brainstorm" => add(
            json!({"verdict": if flag("exists") { "already_done" } else { "build" }, "interpretation": "Build X", "features": ["Do X"], "screens": ["Home"], "changes": [{"kind": "new", "what": "A table"}]}),
        ),
        "planner" if flag("nothing") => {
            add(json!({"waves": [], "answer": "use B", "reply": "It already works that way"}));
        }
        "planner" => add(json!({"waves": lanes, "answer": "use B"})),
        "tester" if flag("fail") => add(
            json!({"passed": 2, "failed": 1, "manual": 1, "failures": [{"repo": "mimir-backend", "case": "TC-1", "detail": "boom"}]}),
        ),
        "tester" => add(json!({"passed": 2, "failed": 0, "manual": 1, "failures": []})),
        _ => {}
    }
    let ask = sc.join(format!("ask-{name}"));
    if let Ok(how) = fs::read_to_string(&ask) {
        let how = if how.is_empty() { "recommended" } else { &how };
        o = json!({"status": "question", "summary": "", "questions": [{"question": "A or B?", "options": ["A", "B"], "recommended": "A", "on_timeout": how}]});
        fs::remove_file(ask).unwrap();
    }
    if !flag("nofile") {
        fs::write(&out, o.to_string()).unwrap();
    }
    emit(
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "finished"}]}}),
    );
    emit(
        json!({"type": "result", "subtype": "success", "is_error": false, "result": "ok", "total_cost_usd": cost}),
    );
    end();
}
