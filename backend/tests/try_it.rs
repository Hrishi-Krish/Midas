//! Try it: one start at a time, and the reason when it fails.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};

use serde_json::{Value, json};

use common::{Scripted, act, says, until};
use midas::process::{EnvError, hold};
use midas::project::Service;
use midas::runner::Runner;
use midas::state::{Env, Feature};

const A: &str = "ADD-001";
const B: &str = "ADD-002";

/// A runner with two built tasks and a project that has a service.
fn two_built(d: &std::path::Path) -> (Arc<Runner>, Arc<Scripted>) {
    let mut ctx = common::ctx(d);
    let web: Service =
        serde_json::from_value(json!({"id": "web", "name": "Web", "run": "true"})).unwrap();
    Arc::make_mut(&mut ctx.project).services = vec![web];
    let ws = Scripted::new(d);
    let r = Runner::new(Arc::new(ctx), ws.clone(), true).unwrap();
    for id in [A, B] {
        let mut f = Feature::new(id, "T", "", "a line", &[]);
        f.status = "built".into();
        f.steps.insert("spec".into(), json!({}));
        f.env = Some(Env {
            ws: d.join(id).display().to_string(),
            branch: "b".into(),
            from: indexmap::IndexMap::default(),
            bases: indexmap::IndexMap::default(),
            start: None,
        });
        r.lock().s.features.insert(id.into(), f);
        r.lock().s.order.push(id.into());
    }
    (r, ws)
}

/// Makes each start wait until it is told how it ends. Gives the count of starts.
fn held(ws: &Scripted) -> (Sender<Result<(), &'static str>>, Arc<AtomicUsize>) {
    let (tell, told) = channel::<Result<(), &'static str>>();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    *hold(&ws.before_stack) = Some(Box::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        told.recv()
            .unwrap_or(Ok(()))
            .map_err(|e| EnvError(e.into()))
    }));
    (tell, calls)
}

fn try_it(r: &Arc<Runner>, id: &str) -> Option<String> {
    act(r, json!({"action": "try", "feature": id}))
}

fn over(r: &Runner) {
    until(r, "the start to end", 10, || {
        r.view()["starting"] == Value::Null
    });
}

fn failed(r: &Runner, id: &str) -> Value {
    let view = r.view();
    let all = view["features"].as_array().unwrap();
    all.iter().find(|f| f["id"] == id).unwrap()["try_failed"].clone()
}

fn events(r: &Runner, part: &str) -> Vec<String> {
    let view = r.view();
    let all = view["events"].as_array().unwrap();
    all.iter()
        .map(ToString::to_string)
        .filter(|e| e.contains(part))
        .collect()
}

#[test]
fn a_second_start_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (r, ws) = two_built(dir.path());
    let (tell, calls) = held(&ws);
    assert_eq!(try_it(&r, A), None);
    says(try_it(&r, A), "starting already");
    says(try_it(&r, B), "ADD-001 is starting now");
    assert_eq!(r.view()["starting"], A);
    tell.send(Ok(())).unwrap();
    over(&r);
    assert_eq!(r.view()["try"], A);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(events(&r, "starting it for you").len(), 1);
}

#[test]
fn a_failure_is_shown_on_its_task_until_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let (r, ws) = two_built(dir.path());
    let (tell, _) = held(&ws);
    assert_eq!(try_it(&r, A), None);
    tell.send(Err("Web ended by itself.\nIts last lines:\nboom"))
        .unwrap();
    over(&r);
    assert_eq!(
        failed(&r, A)["text"],
        "Web ended by itself.\nIts last lines:\nboom"
    );
    assert_eq!(failed(&r, B), Value::Null);
    let said = events(&r, "could not start");
    assert!(
        said.len() == 1 && said[0].contains("(Web ended by itself)") && !said[0].contains("boom"),
        "{said:?}"
    );
    assert_eq!(try_it(&r, A), None);
    assert_eq!(failed(&r, A), Value::Null);
    tell.send(Ok(())).unwrap();
    over(&r);
    assert_eq!(failed(&r, A), Value::Null);
    assert_eq!(r.view()["try"], A);
}

#[test]
fn a_panic_does_not_leave_it_starting() {
    let dir = tempfile::tempdir().unwrap();
    let (r, ws) = two_built(dir.path());
    *hold(&ws.before_stack) = Some(Box::new(|| panic!("made by the test")));
    assert_eq!(try_it(&r, A), None);
    over(&r);
    says(
        failed(&r, A)["text"].as_str().map(String::from),
        "stopped in the middle",
    );
    *hold(&ws.before_stack) = None;
    assert_eq!(try_it(&r, A), None);
    over(&r);
    assert_eq!(r.view()["try"], A);
}

#[test]
fn a_new_round_forgets_the_failure() {
    let dir = tempfile::tempdir().unwrap();
    let (r, ws) = two_built(dir.path());
    let (tell, _) = held(&ws);
    let revise = || {
        act(
            &r,
            json!({"action": "revise", "feature": A, "text": "more"}),
        )
    };
    assert_eq!(try_it(&r, A), None);
    tell.send(Err("Web ended.")).unwrap();
    over(&r);
    assert_ne!(failed(&r, A), Value::Null);
    assert_eq!(revise(), None);
    assert_eq!(failed(&r, A), Value::Null);
    // one that fails after the new round began
    r.lock().s.features[A].status = "built".into();
    assert_eq!(try_it(&r, A), None);
    assert_eq!(revise(), None);
    tell.send(Err("Web ended.")).unwrap();
    over(&r);
    assert_eq!(failed(&r, A), Value::Null);
}
