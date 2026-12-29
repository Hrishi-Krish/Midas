//! Changing the settings from the page. Each test has a folder of its own for Midas, so the repo's config.json is never written.
#![cfg(unix)] // its stand-ins are shell scripts
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
#![expect(
    clippy::needless_pass_by_value,
    reason = "json!(..) is passed straight in"
)]
mod common;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread::spawn;
use std::time::Duration;

use serde_json::{Value, json};

use common::{Scripted, act, ctx, says, until};
use midas::config::Ctx;
use midas::runner::Runner;

struct World {
    d: PathBuf,
    home: PathBuf,
    ctx: Arc<Ctx>,
    r: Arc<Runner>,
    _dir: tempfile::TempDir,
}

/// The built-in settings, with a field that Midas does not know in the middle.
fn written() -> Value {
    let built_in = include_str!("../default-config.json");
    let with = built_in.replacen(
        "\"fix_rounds\"",
        "\"mine\": {\"b\": 1, \"a\": [2]},\n  \"fix_rounds\"",
        1,
    );
    serde_json::from_str(&with).unwrap()
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().canonicalize().unwrap();
        let home = d.join("home");
        fs::create_dir_all(&home).unwrap();
        let mut c = ctx(&d);
        c.home.clone_from(&home);
        let ctx = Arc::new(c);
        let r = Runner::new(ctx.clone(), Scripted::new(&d), false).unwrap();
        let w = World {
            d,
            home,
            ctx,
            r,
            _dir: dir,
        };
        w.write(&written());
        w
    }
    fn config(&self) -> PathBuf {
        self.home.join("config.json")
    }
    fn write(&self, v: &Value) {
        fs::write(self.config(), serde_json::to_string_pretty(v).unwrap()).unwrap();
    }
    fn raw(&self) -> String {
        fs::read_to_string(self.config()).unwrap()
    }
    fn file(&self) -> Value {
        serde_json::from_str(&self.raw()).unwrap()
    }
    fn save(&self, values: Value) -> Option<String> {
        act(&self.r, json!({"action": "settings", "values": values}))
    }
    #[track_caller]
    fn saved(&self, values: Value) {
        assert_eq!(self.save(values), None);
    }
    /// The lines in Lately about settings, without the time.
    fn events(&self) -> Vec<String> {
        let c = self.r.lock();
        c.s.events
            .iter()
            .filter_map(|x| Some(x.get(x.find("Settings changed")?..)?.to_string()))
            .collect()
    }
}

#[test]
fn saves_several_values_and_keeps_every_other_field() {
    let w = World::new();
    w.saved(json!({"fix_rounds": 4, "agent_budget_usd": 20, "reply_minutes": 45}));

    let mut want = written();
    want["reply_minutes"] = json!(45);
    want["agent_budget_usd"] = json!(20);
    want["fix_rounds"] = json!(4);
    // as text, so that the order counts too
    assert_eq!(w.file().to_string(), want.to_string());
    assert!(w.raw().ends_with("}\n"), "{}", w.raw());
    {
        let cfg = w.ctx.cfg();
        assert_eq!(cfg.fix_rounds, 4);
        assert!((cfg.agent_budget_usd - 20.0).abs() < 1e-9);
        assert!((cfg.reply_minutes - 45.0).abs() < 1e-9);
    }
    assert_eq!(
        w.events(),
        [
            "Settings changed by you: Minutes to answer a question, Rounds of fixing, Dollars per agent"
        ]
    );
}

#[test]
fn one_wrong_value_saves_nothing() {
    let w = World::new();
    let before = w.raw();
    let rounds = "\"Rounds of fixing\" must be a whole number from 0 to 10.";
    let dollars = "\"Dollars per agent\" must be a number from 0.5 to 500.";
    let tasks = "\"Tasks from the backlog per run\" must be a whole number from 1 to 999, or empty for no limit.";
    for (key, value, why) in [
        ("fix_rounds", json!(11), rounds),
        ("fix_rounds", json!(2.5), rounds),
        ("fix_rounds", json!(null), rounds),
        ("agent_budget_usd", json!(0.1), dollars),
        ("agent_budget_usd", json!("nan"), dollars),
        ("max_features_per_run", json!("abc"), tasks),
    ] {
        let mut values = json!({"reply_minutes": 45});
        values[key] = value;
        says(w.save(values), why);
    }
    says(w.save(json!([1])), "No settings were sent.");
    assert_eq!(w.raw(), before);
    assert!((w.ctx.cfg().reply_minutes - 30.0).abs() < 1e-9);
    assert!(w.events().is_empty());
}

#[test]
fn fields_that_are_not_on_the_page_and_unchanged_values_write_nothing() {
    let w = World::new();
    let before = w.raw();
    w.saved(json!({"ui_port": 1, "opus": "x"}));
    w.saved(json!({"reply_minutes": 30, "max_features_per_run": null, "pause_at_usage": 90}));
    assert_eq!(w.raw(), before);
    assert!(w.events().is_empty());
}

#[test]
fn no_limit_is_null_and_a_percentage_is_a_share() {
    let w = World::new();
    w.saved(json!({"max_features_per_run": 3, "pause_at_usage": 80}));
    assert_eq!(w.file()["pause_at_usage"], json!(0.8));
    w.saved(json!({"max_features_per_run": null}));
    assert_eq!(w.file()["max_features_per_run"], Value::Null);
    assert_eq!(w.ctx.cfg().max_features_per_run, None);
}

#[test]
fn a_hand_edit_stays_in_the_file_and_is_not_used_yet() {
    let w = World::new();
    let mut edited = written();
    edited["fix_rounds"] = json!(7);
    // outside the range of the page, which does not stop another value from being saved
    edited["reply_minutes"] = json!(0.5);
    w.write(&edited);

    w.saved(json!({"agent_budget_usd": 20}));

    assert_eq!(w.file()["fix_rounds"], json!(7));
    assert_eq!(w.file()["reply_minutes"], json!(0.5));
    assert_eq!(w.ctx.cfg().fix_rounds, 2);
}

#[test]
fn a_file_that_cannot_be_read_or_written_is_left_as_it_was() {
    let w = World::new();
    fs::write(w.config(), "{").unwrap();
    says(
        w.save(json!({"fix_rounds": 4})),
        "Nothing was saved, because config.json cannot be read: ",
    );
    assert_eq!(w.raw(), "{");

    w.write(&written());
    let before = w.raw();
    fs::set_permissions(w.config(), fs::Permissions::from_mode(0o444)).unwrap();
    says(
        w.save(json!({"fix_rounds": 4})),
        "Nothing was saved, because config.json cannot be written: ",
    );
    assert_eq!(w.raw(), before);
    assert_eq!(w.ctx.cfg().fix_rounds, 2);
    assert!(w.events().is_empty());
}

#[test]
fn without_a_file_one_is_made_from_the_built_in_settings() {
    let w = World::new();
    fs::remove_file(w.config()).unwrap();
    w.saved(json!({"fix_rounds": 4}));

    let mut want: Value = serde_json::from_str(include_str!("../default-config.json")).unwrap();
    want["fix_rounds"] = json!(4);
    assert_eq!(w.file(), want);
}

#[test]
fn a_link_stays_a_link() {
    let w = World::new();
    let target = w.d.join("real.json");
    fs::rename(w.config(), &target).unwrap();
    std::os::unix::fs::symlink(&target, w.config()).unwrap();

    w.saved(json!({"fix_rounds": 4}));

    assert!(fs::symlink_metadata(w.config()).unwrap().is_symlink());
    let real: Value = serde_json::from_str(&fs::read_to_string(target).unwrap()).unwrap();
    assert_eq!(real["fix_rounds"], json!(4));
}

#[test]
fn saved_values_are_there_at_the_next_start_and_the_project_is_untouched() {
    let w = World::new();
    let mut named = written();
    named["project"] = json!("/somewhere/else");
    w.write(&named);

    w.saved(json!({"fix_rounds": 4}));

    assert_eq!(w.file()["project"], json!("/somewhere/else"));
    assert_eq!(Ctx::settings(&w.home, None).unwrap().fix_rounds, 4);
}

#[test]
fn a_higher_limit_is_used_without_a_restart() {
    let w = World::new();
    w.saved(json!({"max_features_per_run": 1}));
    let r = w.r.clone();
    let running = spawn(move || r.run());
    let built = || {
        let c = w.r.lock();
        c.s.features
            .values()
            .filter(|f| f.status == "built")
            .count()
    };
    until(&w.r, "the limit", 40, || {
        built() == 1 && w.r.lock().phase.contains("limit of 1")
    });

    w.saved(json!({"max_features_per_run": 2}));

    until(&w.r, "a second task", 40, || built() == 2);
    w.r.shutdown();
    running.join().unwrap();
}

#[test]
fn saving_while_the_page_refreshes_never_blocks() {
    let w = World::new();
    let (done, both) = mpsc::channel();
    let (stop, stopped) = mpsc::channel::<()>();
    let (r, viewed) = (w.r.clone(), done.clone());
    spawn(move || {
        while stopped.try_recv() == Err(mpsc::TryRecvError::Empty) {
            r.view();
        }
        viewed.send(()).unwrap();
    });
    let r = w.r;
    spawn(move || {
        for n in 0..50 {
            let values = json!({"fix_rounds": n % 2, "max_features_per_run": n + 1});
            assert_eq!(
                act(&r, json!({"action": "settings", "values": values})),
                None
            );
        }
        stop.send(()).unwrap();
        done.send(()).unwrap();
    });
    for _ in 0..2 {
        both.recv_timeout(Duration::from_secs(30))
            .expect("saving and refreshing block each other");
    }
}
