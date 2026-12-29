//! Settings from config.json, and where everything is.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};

use serde::Deserialize;

use crate::process::{Proc, hold};
use crate::project::{Project, Repo};
use crate::state::Feature;
use crate::util::{expand, realpath, short_hash};
use crate::{demo, os};

/// What Midas needs besides its program, for when its folder is not there.
const PAGE: &str = include_str!("../../ui/index.html");
const ICON: &[u8] = include_bytes!("../../ui/midas.png");
const BROWSER: &str = include_str!("../browser.mjs");
pub(crate) const SETTINGS: &str = include_str!("../default-config.json");
const PROMPTS: [(&str, &str); 8] = [
    ("build", include_str!("../prompts/build.md")),
    ("commit", include_str!("../prompts/commit.md")),
    ("explain", include_str!("../prompts/explain.md")),
    ("plan", include_str!("../prompts/plan.md")),
    ("rules", include_str!("../prompts/rules.md")),
    ("spec", include_str!("../prompts/spec.md")),
    ("test", include_str!("../prompts/test.md")),
    ("triage", include_str!("../prompts/triage.md")),
];

#[derive(Clone, Debug, Deserialize)]
pub struct Config {
    /// The project's folder. Without one, the folder Midas is started in.
    #[serde(default, alias = "mimir")]
    pub project: Option<String>,
    /// The project file, if it is not `midas.json` in the project's folder.
    #[serde(default)]
    pub profile: Option<String>,
    /// Where the task list and the tasks' folders are kept. Without one, among the user's application data.
    #[serde(default)]
    pub data: Option<String>,
    pub opus: String,
    pub sonnet: String,
    pub tiers: Vec<String>,
    pub reply_minutes: f64,
    pub test_budget_usd: f64,
    pub test_budget_claude_share: f64,
    pub agent_budget_usd: f64,
    pub fix_rounds: usize,
    pub pause_at_usage: f64,
    pub max_features_per_run: Option<usize>,
    pub local_commits: bool,
    pub min_free_disk_gb: f64,
    pub ui_port: u16,
    #[serde(default = "three")]
    pub max_waiting_approvals: Option<usize>,
    #[serde(default = "ask_budget")]
    pub ask_budget_usd: f64,
    #[serde(default = "ask_agent_budget")]
    pub ask_agent_budget_usd: f64,
    #[serde(default = "draft_model")]
    pub draft_model: String,
    #[serde(default = "draft_budget")]
    pub draft_budget_usd: f64,
    /// After which steps a new task waits for the user. Not a setting; tests change it.
    #[serde(skip, default = "stops")]
    pub stops: Vec<String>,
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "serde needs the type of the field"
)]
fn three() -> Option<usize> {
    Some(3)
}
fn ask_budget() -> f64 {
    1.0
}
fn ask_agent_budget() -> f64 {
    4.0
}
fn draft_model() -> String {
    "claude-haiku-5-5".into()
}
fn draft_budget() -> f64 {
    0.25
}
fn stops() -> Vec<String> {
    vec!["brainstorm".into()]
}

/// One running copy of the project. Its ports are the user's own plus `shift`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub name: &'static str,
    pub shift: u16,
}

/// The user's own services, from their checkout or from a task's folder.
pub const DEV: Slot = Slot {
    name: "dev",
    shift: 0,
};
/// For the agents.
pub const TEST: Slot = Slot {
    name: "test",
    shift: 100,
};
/// For the user, to try a task.
pub const TRY: Slot = Slot {
    name: "try",
    shift: 102,
};

/// Programs that Midas calls by name. Tests put stand-ins here.
#[derive(Clone, Debug)]
pub struct Tools {
    pub claude: String,
    pub open: String,
}

impl Default for Tools {
    fn default() -> Self {
        Tools {
            claude: "claude".into(),
            open: os::OPENER.into(),
        }
    }
}

pub struct Ctx {
    /// Midas's own folder, with config.json, ui/ and backend/.
    pub home: PathBuf,
    /// The project Midas works on.
    pub root: PathBuf,
    pub project: Arc<Project>,
    /// The task list, the report and each task's folder.
    pub data: PathBuf,
    pub features: PathBuf,
    /// This program, for the hook that guards the agents.
    pub program: PathBuf,
    pub url_file: PathBuf,
    /// The page's token, if this is a restart: open windows keep working.
    pub token: Option<String>,
    pub tools: Tools,
    /// This is the made-up project of `midas demo`, with scripted agents.
    pub demo: bool,
    cfg: RwLock<Config>,
    /// Checks in progress, so that Stop and Skip can end them.
    pub running: Mutex<Vec<Arc<Proc>>>,
}

// Without the token: with it anyone can instruct the agents.
impl std::fmt::Debug for Ctx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ctx")
            .field("home", &self.home)
            .field("root", &self.root)
            .field("data", &self.data)
            .finish_non_exhaustive()
    }
}

impl Ctx {
    /// `project`: named by the user just now, so it comes before the one in the settings.
    pub fn load(home: &Path, project: Option<&str>) -> Result<Ctx, String> {
        Ctx::new(home, Ctx::settings(home, project)?)
    }

    /// config.json with the project chosen.
    pub fn settings(home: &Path, project: Option<&str>) -> Result<Config, String> {
        let named = project.map(|x| realpath(&expand(x)));
        // the demo has settings of its own, so config.json is not even read
        let from = named.clone().or_else(|| std::env::current_dir().ok());
        if let Some(demo) = from.and_then(|x| demo::folder(&realpath(&x))) {
            return demo::settings(&demo);
        }
        let file = home.join("config.json");
        let raw = match std::fs::read_to_string(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => SETTINGS.into(),
            x => x.map_err(|e| format!("{}: {e}", file.display()))?,
        };
        let mut cfg: Config =
            serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", file.display()))?;
        let set = cfg.project.as_deref().map(|x| realpath(&expand(x)));
        let here = || project_at(&std::env::current_dir().ok()?, home);
        if let Some(named) = named.or_else(here)
            && set.as_ref() != Some(&named)
        {
            // the file and the folder in the settings belong to the project there
            (cfg.profile, cfg.data) = (None, None);
            cfg.project = Some(named.to_string_lossy().into_owned());
        }
        demo::of(&cfg).map_or(Ok(cfg), |demo| demo::settings(&demo))
    }

    /// [`Ctx::read`], and makes the project's data folder.
    pub fn new(home: &Path, cfg: Config) -> Result<Ctx, String> {
        let ctx = Ctx::read(home, cfg)?;
        std::fs::create_dir_all(&ctx.data).map_err(|e| format!("{}: {e}", ctx.data.display()))?;
        Ok(ctx)
    }

    /// Reads the project that the settings name. Creates nothing.
    pub fn read(home: &Path, cfg: Config) -> Result<Ctx, String> {
        let mut root = match &cfg.project {
            Some(x) => realpath(&expand(x)),
            // not in a repository: perhaps the folder holds some
            None => std::env::current_dir().map_err(|e| e.to_string())?,
        };
        // decided here, where every Ctx is made: real Claude must never run in the demo
        let demo = demo::folder(&realpath(&root));
        let mut cfg = cfg;
        if let Some(demo) = &demo {
            cfg = demo::settings(demo)?;
            root = realpath(&demo.join("project"));
        }
        if !root.is_dir() {
            return Err(format!(
                "There is no folder {}. Set \"project\" in {} to your project's folder, or name one with `midas --project <folder>`.",
                root.display(),
                home.join("config.json").display()
            ));
        }
        let profile = cfg.profile.as_ref().map(|x| home.join(expand(x)));
        let project = Project::load(&root, profile.as_deref())?;
        let data = cfg.data.as_ref().map_or_else(
            || {
                let id = short_hash(&root.to_string_lossy(), 6);
                os::data_dir().join("projects").join(format!(
                    "{}-{id}",
                    project.name.replace(['/', '\\', ' '], "-")
                ))
            },
            |x| realpath(&expand(x)),
        );
        let program = std::env::current_exe().unwrap_or_else(|_| "midas".into());
        let mut tools = Tools::default();
        if demo.is_some() {
            tools.claude = program.to_string_lossy().into_owned();
        }
        Ok(Ctx {
            home: home.to_path_buf(),
            features: data.join("features"),
            program,
            // a MIDAS_URL_FILE that is set belongs to a real project
            url_file: std::env::var_os("MIDAS_URL_FILE")
                .filter(|x| !x.is_empty() && demo.is_none())
                .map_or_else(|| data.join("midas.url"), PathBuf::from),
            root,
            project: Arc::new(project),
            data,
            token: None,
            tools,
            demo: demo.is_some(),
            cfg: RwLock::new(cfg),
            running: Mutex::default(),
        })
    }

    pub fn cfg(&self) -> RwLockReadGuard<'_, Config> {
        self.cfg
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub fn set(&self, change: impl FnOnce(&mut Config)) {
        change(
            &mut self
                .cfg
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
    /// The page, from Midas's folder so that edits show on reload, or else from the program itself.
    pub fn page(&self) -> String {
        std::fs::read_to_string(self.home.join("ui/index.html")).unwrap_or_else(|_| PAGE.into())
    }

    /// The instructions for one kind of agent, with what the project adds to them.
    pub fn prompt(&self, name: &str) -> String {
        let file = format!("prompts/{name}.md");
        let own = std::fs::read_to_string(self.home.join("backend").join(&file));
        let mut text = own.unwrap_or_else(|_| {
            PROMPTS
                .iter()
                .find(|x| x.0 == name)
                .map_or(String::new(), |x| x.1.into())
        });
        if let Ok(more) = std::fs::read_to_string(self.project.dir.join(&file)) {
            text = format!("{}\n\n**For this project**\n\n{more}", text.trim_end());
        }
        text
    }

    /// A file that other programs read, written out if Midas's folder is not there.
    fn file(&self, own: &str, name: &str, raw: &[u8]) -> PathBuf {
        let own = self.home.join(own);
        if own.is_file() {
            return own;
        }
        let at = self.data.join("tools").join(name);
        if std::fs::read(&at).ok().as_deref() != Some(raw) {
            let _ = std::fs::create_dir_all(self.data.join("tools"));
            if let Err(e) = std::fs::write(&at, raw) {
                tracing::warn!(file = %at.display(), error = %e, "a tool was not written");
            }
        }
        at
    }
    /// The browser driver for the testers.
    pub fn browser(&self) -> PathBuf {
        self.file("backend/browser.mjs", "browser.mjs", BROWSER.as_bytes())
    }
    pub fn icon(&self) -> PathBuf {
        self.file("ui/midas.png", "midas.png", ICON)
    }

    /// A repo's folder in the user's own checkout.
    pub fn repo(&self, repo: &Repo) -> PathBuf {
        match repo.path() {
            "." => self.root.clone(),
            x => self.root.join(x),
        }
    }
    /// The same in a copy.
    pub fn repo_in(&self, task: Option<&Feature>, repo: &Repo) -> PathBuf {
        match task.and_then(|f| f.env.as_ref()) {
            Some(env) => env.repo(&repo.key),
            None => self.repo(repo),
        }
    }

    /// Where a copy's files are: a task's folder, or the user's own checkout.
    pub fn place(&self, task: Option<&Feature>) -> PathBuf {
        task.and_then(|f| f.env.as_ref())
            .map_or_else(|| self.root.clone(), |e| PathBuf::from(&e.ws))
    }

    /// A line from the project file as a command that runs in a copy. `task`: its id, or nothing for the user's own checkout.
    pub fn command(&self, line: &str, ws: &Path, task: Option<&str>, slot: Slot) -> Command {
        let mut vals: Vec<(String, String)> = [
            ("root", self.root.to_string_lossy()),
            ("ws", ws.to_string_lossy()),
            ("profile", self.project.dir.to_string_lossy()),
            ("task", task.unwrap_or("").into()),
            ("slot", slot.name.into()),
            ("program", self.program.to_string_lossy()),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into_owned()))
        .collect();
        for s in &self.project.services {
            if let Some(p) = s.port_in(slot) {
                vals.push((format!("port:{}", s.id), p.to_string()));
            }
        }
        let fill = |text: &str| {
            vals.iter().fold(text.to_string(), |x, (k, v)| {
                x.replace(&format!("{{{k}}}"), v)
            })
        };
        let mut c = os::shell(&fill(line));
        c.current_dir(ws).stdin(std::process::Stdio::null());
        for (k, v) in &vals {
            c.env(format!("MIDAS_{}", k.replace(':', "_").to_uppercase()), v);
        }
        if task.is_some() {
            c.envs(self.project.env.iter().map(|(k, v)| (k, fill(v))));
        }
        c
    }

    pub fn state(&self) -> PathBuf {
        self.data.join("state.json")
    }
    pub fn report(&self) -> PathBuf {
        self.data.join("REPORT.md")
    }
    pub fn requirements(&self) -> PathBuf {
        self.root.join(&self.project.requirements)
    }
    pub fn checks_running(&self) -> Vec<Arc<Proc>> {
        hold(&self.running).clone()
    }
}

/// The project that holds a folder. Midas's own folder is not one: that is where it is started from.
fn project_at(at: &Path, home: &Path) -> Option<PathBuf> {
    at.ancestors()
        .find(|p| p.join(crate::project::FILE).is_file() || p.join(".git").exists())
        .map(Path::to_path_buf)
        .filter(|p| p != home)
}

/// Midas's own folder: `MIDAS_HOME`, or the nearest one above the program that holds config.json and the page.
/// A program that was copied somewhere by itself uses the user's application data.
pub fn find_home() -> PathBuf {
    let is_home = |p: &Path| p.join("config.json").is_file() && p.join("ui/index.html").is_file();
    std::env::var_os("MIDAS_HOME")
        .map(|p| realpath(&PathBuf::from(p)))
        .or_else(|| {
            realpath(&std::env::current_exe().ok()?)
                .ancestors()
                .find(|a| is_home(a))
                .map(Path::to_path_buf)
        })
        .unwrap_or_else(os::data_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_a_project_creates_nothing() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("app");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(
            root.join(crate::project::FILE),
            r#"{"base": "origin/main"}"#,
        )
        .unwrap();
        let mut cfg: Config = serde_json::from_str(SETTINGS).unwrap();
        cfg.project = Some(root.display().to_string());
        cfg.data = Some(d.path().join("data").display().to_string());

        let read = Ctx::read(d.path(), cfg.clone()).unwrap();
        assert!(!read.data.exists(), "{}", read.data.display());

        let made = Ctx::new(d.path(), cfg).unwrap();
        assert!(made.data.is_dir(), "{}", made.data.display());
    }

    #[test]
    fn the_folder_you_are_in_says_which_project() {
        let d = tempfile::tempdir().unwrap();
        let (app, midas) = (d.path().join("app"), d.path().join("midas"));
        for x in [
            app.join(".git"),
            app.join("src/deep"),
            midas.join(".git"),
            midas.join("backend"),
        ] {
            std::fs::create_dir_all(x).unwrap();
        }
        assert_eq!(project_at(&app.join("src/deep"), &midas), Some(app));
        assert_eq!(project_at(&midas.join("backend"), &midas), None);
        assert_eq!(project_at(d.path(), &midas), None);
    }
}
