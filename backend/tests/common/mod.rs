//! What the tests share: a made-up project in a folder of its own, and a scripted outside world.
#![expect(
    dead_code,
    clippy::needless_pass_by_value,
    reason = "each test file uses a part of this, and json!(..) is passed straight in"
)]
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use serde_json::{Value, json};

use midas::config::{Config, Ctx, Slot};
use midas::envs::{self, Failures, Files, Services, StartError};
use midas::process::{EnvError, Res};
use midas::runner::Runner;
use midas::state::Env;
use midas::workspace::Workspace;

pub const BACKEND: &str = "mimir-backend";
pub const FRONTEND: &str = "mimir-frontend";
pub const REPOS: [&str; 2] = [BACKEND, FRONTEND];

/// A project with two repos and services of its own, as its project file says.
pub const PROJECT: &str = r#"{"name": "Mimir", "base": "origin/development", "requirements": "docs/mimir-v2-requirements.md",
  "repos": [{"key": "mimir-backend", "id": "BE", "name": "Backend"}, {"key": "mimir-frontend", "id": "FE", "name": "Frontend"}],
  "off_limits": ["mimir.sh"]}"#;

pub const REQUIREMENTS: &str = "# Reqs
## Must have (4)
- **MV2-001 One thing: more** does one
- **MV2-002 Two thing** does two
- **MV2-003 Three thing** does three
- **MV2-072 Assign by prompt** under way
## Should have (2)
- **MV2-010 Ten** ten
- **MV2-011 Eleven** eleven
";

pub fn home() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

pub fn script(file: &Path, text: &str) -> String {
    fs::write(file, text).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
    file.display().to_string()
}

/// Settings and folders for one test: the project in `root`, everything else beside it.
pub fn ctx(d: &Path) -> Ctx {
    let root = d.join("Mimir");
    for repo in REPOS {
        fs::create_dir_all(root.join(repo).join(".git")).unwrap();
    }
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs/mimir-v2-requirements.md"), REQUIREMENTS).unwrap();
    fs::write(root.join("midas.json"), PROJECT).unwrap();
    let mut cfg: Value =
        serde_json::from_str(&fs::read_to_string(home().join("config.json")).unwrap()).unwrap();
    (cfg["project"], cfg["data"], cfg["min_free_disk_gb"]) =
        (json!(root), json!(d.join("data")), json!(0));
    cfg.as_object_mut().unwrap().remove("profile");
    let mut cfg: Config = serde_json::from_value(cfg).unwrap();
    cfg.stops = vec![]; // approval has its own tests
    let mut ctx = Ctx::new(&home(), cfg).unwrap();
    ctx.tools.claude = script(
        &d.join("claude"),
        &format!(
            "#!/bin/sh\nFAKE_DIR='{}' exec '{}' \"$@\"\n",
            d.display(),
            env!("CARGO_BIN_EXE_fake-claude")
        ),
    );
    ctx.url_file = d.join("url");
    ctx.personal = d.join("personal"); // never the real one
    ctx
}

/// Services that are always fine.
struct Quiet;
impl Services for Quiet {
    fn places(&self) -> Vec<(String, String)> {
        vec![("Page".into(), "http://localhost:1".into())]
    }
    fn front(&self) -> Option<u16> {
        Some(1)
    }
    fn stop(&self) {}
}

/// An outside world that does what the test says.
pub struct Scripted {
    pub d: PathBuf,
    pub alerts: Mutex<Vec<String>>,
    /// Results of the next checks. None left: they pass.
    pub bad: Mutex<Vec<Failures>>,
    /// Runs before each check.
    pub before_checks: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Runs at the start of each removal of the dependencies.
    pub before_slim: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// "removed" or "copied", each time that really happens to the folder `deps` of a task.
    /// Only with the file `own-deps` is there anything to remove or copy.
    pub deps: Mutex<Vec<&'static str>>,
    /// Runs before services are started; its error is the start's.
    pub before_stack: Mutex<Option<BeforeStack>>,
    /// How the next starts of the services end; `None` is a start that works. None left: they all work.
    pub starts: Mutex<Vec<Option<StartError>>>,
}

pub type BeforeStack = Box<dyn FnMut() -> Res<()> + Send>;

impl Scripted {
    pub fn new(d: &Path) -> Arc<Scripted> {
        Arc::new(Scripted {
            d: d.into(),
            alerts: Mutex::default(),
            bad: Mutex::default(),
            before_checks: Mutex::new(None),
            before_slim: Mutex::new(None),
            deps: Mutex::default(),
            before_stack: Mutex::new(None),
            starts: Mutex::default(),
        })
    }
    fn copy(ws: &Path) -> Res<()> {
        fs::create_dir_all(ws.join("deps"))?;
        fs::write(ws.join("deps/x"), "x")?;
        Ok(())
    }
    pub fn fail(&self, name: &str, line: &str) {
        self.bad
            .lock()
            .unwrap()
            .push([(name.to_string(), vec![line.to_string()])].into());
    }
    pub fn alerts(&self) -> Vec<String> {
        self.alerts.lock().unwrap().clone()
    }
}

impl Workspace for Scripted {
    fn new_work_item(&self, slug: &str) -> Res<String> {
        let w = self.d.join("work").join(slug);
        fs::create_dir_all(&w)?;
        Ok(format!("{}\n", w.display()))
    }
    fn create(&self, fid: &str, slug: &str, _: Option<&str>) -> Res<Env> {
        let ws = self.d.join(fid);
        fs::create_dir_all(&ws)?;
        if self.d.join("own-deps").exists() {
            Self::copy(&ws)?;
        }
        let bases: IndexMap<String, String> = REPOS
            .iter()
            .map(|r| (r.to_string(), "c0".to_string()))
            .collect();
        Ok(Env {
            ws: ws.display().to_string(),
            branch: format!("feat/{slug}"),
            from: IndexMap::default(),
            bases,
            start: None,
        })
    }
    fn adopt(&self, _: &mut Env) -> Res<()> {
        Ok(())
    }
    fn assert_untouched(&self, _: &Env) -> Res<()> {
        Ok(())
    }
    fn changed(&self, env: &Env, _: bool) -> Res<Files> {
        if Path::new(&env.ws).join("broken").exists() {
            return Err(EnvError("git cannot read it".into()));
        }
        Ok(REPOS
            .iter()
            .map(|r| (r.to_string(), vec!["x".to_string()]))
            .collect())
    }
    fn discard(&self, _: &Env) -> Res<bool> {
        Ok(true)
    }
    fn slim(&self, env: &Env) {
        if let Some(f) = self.before_slim.lock().unwrap().as_mut() {
            f();
        }
        let deps = Path::new(&env.ws).join("deps");
        if self.d.join("own-deps").exists() && deps.exists() {
            fs::remove_dir_all(deps).unwrap();
            self.deps.lock().unwrap().push("removed");
        }
    }
    fn lacks(&self, env: &Env) -> bool {
        self.d.join("own-deps").exists() && !Path::new(&env.ws).join("deps").exists()
    }
    fn restore(&self, env: &Env) -> Res<()> {
        if !self.lacks(env) {
            return Ok(());
        }
        if self.d.join("no-space").exists() {
            return Err(EnvError("No space left on device.".into()));
        }
        Self::copy(Path::new(&env.ws))?;
        self.deps.lock().unwrap().push("copied");
        Ok(())
    }
    fn commit(&self, _: &mut Env, _: &str) -> Res<()> {
        Ok(())
    }
    fn checks(&self, _: &Env, _: &(dyn Fn() -> bool + Sync)) -> Res<Failures> {
        if let Some(f) = self.before_checks.lock().unwrap().as_mut() {
            f();
        }
        let mut bad = self.bad.lock().unwrap();
        Ok(if bad.is_empty() {
            Failures::new()
        } else {
            bad.remove(0)
        })
    }
    fn ready(&self, _: &Env) -> Res<()> {
        if self.d.join("not-installed").exists() {
            Err(EnvError("redis-cli is not installed.".into()))
        } else {
            Ok(())
        }
    }
    fn stack(&self, _: &Env, _: Slot) -> Result<Arc<dyn Services>, StartError> {
        // `hold`: a stand-in that panicked once stays usable
        if let Some(f) = midas::process::hold(&self.before_stack).as_mut() {
            f()?;
        }
        let mut starts = self.starts.lock().unwrap();
        if !starts.is_empty()
            && let Some(e) = starts.remove(0)
        {
            return Err(e);
        }
        Ok(Arc::new(Quiet))
    }
    fn ai_spend(&self, _: &Env) -> Res<f64> {
        Ok(0.0)
    }
    fn notify(&self, text: &str) {
        self.alerts.lock().unwrap().push(text.into());
    }
}

/// Runs git in a folder, for a test that sets up or looks at a repository.
pub fn git(d: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout).unwrap()
}

/// Real git, but no database, no services and no desktop.
pub struct OnlyGit(pub Arc<Scripted>);
impl Workspace for OnlyGit {
    fn new_work_item(&self, slug: &str) -> Res<String> {
        self.0.new_work_item(slug)
    }
    fn create(&self, fid: &str, slug: &str, base: Option<&str>) -> Res<Env> {
        self.0.create(fid, slug, base)
    }
    fn adopt(&self, env: &mut Env) -> Res<()> {
        envs::adopt(env)
    }
    fn assert_untouched(&self, env: &Env) -> Res<()> {
        envs::assert_untouched(env)
    }
    fn changed(&self, env: &Env, whole: bool) -> Res<Files> {
        envs::changed(env, whole)
    }
    fn discard(&self, env: &Env) -> Res<bool> {
        self.0.discard(env)
    }
    fn slim(&self, env: &Env) {
        self.0.slim(env);
    }
    fn lacks(&self, env: &Env) -> bool {
        self.0.lacks(env)
    }
    fn restore(&self, env: &Env) -> Res<()> {
        self.0.restore(env)
    }
    fn commit(&self, env: &mut Env, message: &str) -> Res<()> {
        envs::commit(env, message)
    }
    fn checks(&self, env: &Env, c: &(dyn Fn() -> bool + Sync)) -> Res<Failures> {
        self.0.checks(env, c)
    }
    fn ready(&self, _: &Env) -> Res<()> {
        Ok(())
    }
    fn stack(&self, env: &Env, slot: Slot) -> Result<Arc<dyn Services>, StartError> {
        self.0.stack(env, slot)
    }
    fn ai_spend(&self, env: &Env) -> Res<f64> {
        self.0.ai_spend(env)
    }
    fn notify(&self, text: &str) {
        self.0.notify(text);
    }
}

/// Wait until something is true.
pub fn until(r: &Runner, what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let c = r.lock();
    panic!(
        "timed out waiting for {what}: {} {:?} {:#?}",
        c.phase,
        c.s.paused,
        c.s.events.iter().rev().take(6).collect::<Vec<_>>()
    );
}

pub fn act(r: &Arc<Runner>, d: Value) -> Option<String> {
    r.action(&d).unwrap()
}

#[track_caller]
pub fn says(why: Option<String>, part: &str) {
    assert!(
        why.as_deref().is_some_and(|x| x.contains(part)),
        "{why:?} does not say \"{part}\""
    );
}

pub fn kinds(needs: &Value) -> Vec<(String, bool)> {
    needs
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["kind"].as_str().unwrap().into(), x["now"] == true))
        .collect()
}
