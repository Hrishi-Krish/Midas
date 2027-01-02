//! Settings from config.json, and where everything is.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::process::{Proc, hold};
use crate::project::{Project, Repo};
use crate::skills;
use crate::state::Feature;
use crate::util::{expand, realpath, round, short_hash, whole};
use crate::{demo, os};

/// What Midas needs besides its program, for when its folder is not there.
const PAGE: &str = include_str!("../../ui/index.html");
const ICON: &[u8] = include_bytes!("../../ui/midas.png");
const BROWSER: &str = include_str!("../browser.mjs");
pub(crate) const SETTINGS: &str = include_str!("../default-config.json");
const PROMPTS: [(&str, &str); 12] = [
    ("build", include_str!("../prompts/build.md")),
    ("commit", include_str!("../prompts/commit.md")),
    ("explain", include_str!("../prompts/explain.md")),
    ("ideas", include_str!("../prompts/ideas.md")),
    ("plan", include_str!("../prompts/plan.md")),
    ("rules", include_str!("../prompts/rules.md")),
    ("skill", include_str!("../prompts/skill.md")),
    ("spec", include_str!("../prompts/spec.md")),
    ("test", include_str!("../prompts/test.md")),
    ("triage", include_str!("../prompts/triage.md")),
    ("review", include_str!("../prompts/review.md")),
    ("settle", include_str!("../prompts/settle.md")),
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
    /// For each request to write or change a skill or plugin.
    #[serde(default = "skill_budget")]
    pub skill_budget_usd: f64,
    /// Limit for one review before a merge.
    #[serde(default = "review_budget")]
    pub review_budget_usd: f64,
    /// Limit for settling one conflict with the target branch.
    #[serde(default = "settle_budget")]
    pub settle_budget_usd: f64,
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
fn skill_budget() -> f64 {
    3.0
}
fn review_budget() -> f64 {
    3.0
}
fn settle_budget() -> f64 {
    5.0
}
fn stops() -> Vec<String> {
    vec!["brainstorm".into()]
}

/// A setting that the page can change.
struct Setting {
    key: &'static str,
    group: &'static str,
    name: &'static str,
    hint: &'static str,
    /// The range, in the unit of the page.
    min: f64,
    max: f64,
    whole: bool,
    /// May be empty, which is no limit.
    blank: bool,
    /// A share in the settings, a percentage on the page.
    percent: bool,
    /// The value as it is in the settings; None is no limit.
    read: fn(&Config) -> Option<f64>,
    /// Takes over this one field.
    copy: fn(&mut Config, &Config),
}

/// A count as the page's number. All counts here are far below the limit of `u32`.
fn number(n: usize) -> f64 {
    u32::try_from(n).map_or(f64::from(u32::MAX), f64::from)
}

impl Setting {
    /// The value in the unit of the page.
    fn shown(&self, cfg: &Config) -> Option<f64> {
        let x = (self.read)(cfg)?;
        Some(if self.percent { round(x * 100.0, 2) } else { x })
    }

    /// Whether what the page sent is what is in use. Text never is.
    fn same(&self, sent: &Value, cfg: &Config) -> bool {
        match self.shown(cfg) {
            None => sent.is_null(),
            Some(now) => sent.as_f64().is_some_and(|x| (x - now).abs() < 1e-9),
        }
    }

    /// What the file gets for a value from the page, if it is allowed.
    fn parse(&self, sent: &Value) -> Result<Value, String> {
        if sent.is_null() && self.blank {
            return Ok(Value::Null);
        }
        sent.as_f64()
            .filter(|x| (self.min..=self.max).contains(x))
            .filter(|x| !self.whole || x.fract().abs() < f64::EPSILON)
            .map(|x| {
                let x = if self.percent { x / 100.0 } else { x };
                if x.fract().abs() < f64::EPSILON {
                    json!(whole(x))
                } else {
                    json!(x)
                }
            })
            .ok_or_else(|| {
                format!(
                    "\"{}\" must be a {} from {} to {}{}.",
                    self.name,
                    if self.whole { "whole number" } else { "number" },
                    self.min,
                    self.max,
                    if self.blank {
                        ", or empty for no limit"
                    } else {
                        ""
                    }
                )
            })
    }
}

/// The settings on the page, in its order.
const CHANGEABLE: [Setting; 11] = [
    Setting {
        key: "reply_minutes",
        group: "You",
        name: "Minutes to answer a question",
        hint: "Then the recommendation is used, or the task is set aside. A question that is already open keeps its time.",
        min: 1.0,
        max: 1440.0,
        whole: true,
        blank: false,
        percent: false,
        read: |c| Some(c.reply_minutes),
        copy: |to, from| to.reply_minutes = from.reply_minutes,
    },
    Setting {
        key: "max_waiting_approvals",
        group: "You",
        name: "Summaries that may wait for you",
        hint: "When this many wait for your OK, no more tasks are brainstormed. 0 or empty is no limit.",
        min: 0.0,
        max: 50.0,
        whole: true,
        blank: true,
        percent: false,
        read: |c| c.max_waiting_approvals.map(number),
        copy: |to, from| to.max_waiting_approvals = from.max_waiting_approvals,
    },
    Setting {
        key: "max_features_per_run",
        group: "Building",
        name: "Tasks from the backlog per run",
        hint: "What Midas takes from the backlog by itself. Tasks you queue or start are not counted. Empty is no limit.",
        min: 1.0,
        max: 999.0,
        whole: true,
        blank: true,
        percent: false,
        read: |c| c.max_features_per_run.map(number),
        copy: |to, from| to.max_features_per_run = from.max_features_per_run,
    },
    Setting {
        key: "fix_rounds",
        group: "Building",
        name: "Rounds of fixing",
        hint: "How often failed checks and tests go back to the builder.",
        min: 0.0,
        max: 10.0,
        whole: true,
        blank: false,
        percent: false,
        read: |c| Some(number(c.fix_rounds)),
        copy: |to, from| to.fix_rounds = from.fix_rounds,
    },
    Setting {
        key: "min_free_disk_gb",
        group: "Building",
        name: "Free disk space to keep, in GB",
        hint: "Building pauses before a new task when less is free.",
        min: 0.0,
        max: 10000.0,
        whole: false,
        blank: false,
        percent: false,
        read: |c| Some(c.min_free_disk_gb),
        copy: |to, from| to.min_free_disk_gb = from.min_free_disk_gb,
    },
    Setting {
        key: "agent_budget_usd",
        group: "Spending",
        name: "Dollars per agent",
        hint: "The most one agent may spend. An agent that is running keeps the budget it started with.",
        min: 0.5,
        max: 500.0,
        whole: false,
        blank: false,
        percent: false,
        read: |c| Some(c.agent_budget_usd),
        copy: |to, from| to.agent_budget_usd = from.agent_budget_usd,
    },
    Setting {
        key: "test_budget_usd",
        group: "Spending",
        name: "Dollars for testing a task",
        hint: "For the whole task, including later rounds of changes.",
        min: 0.2,
        max: 200.0,
        whole: false,
        blank: false,
        percent: false,
        read: |c| Some(c.test_budget_usd),
        copy: |to, from| to.test_budget_usd = from.test_budget_usd,
    },
    Setting {
        key: "ask_budget_usd",
        group: "Spending",
        name: "Dollars per question to the reader",
        hint: "The reader looks the answer up in the documents and the code.",
        min: 0.05,
        max: 50.0,
        whole: false,
        blank: false,
        percent: false,
        read: |c| Some(c.ask_budget_usd),
        copy: |to, from| to.ask_budget_usd = from.ask_budget_usd,
    },
    Setting {
        key: "ask_agent_budget_usd",
        group: "Spending",
        name: "Dollars per question to an agent itself",
        hint: "It reads everything it did again, so it costs more than the reader.",
        min: 0.1,
        max: 50.0,
        whole: false,
        blank: false,
        percent: false,
        read: |c| Some(c.ask_agent_budget_usd),
        copy: |to, from| to.ask_agent_budget_usd = from.ask_agent_budget_usd,
    },
    Setting {
        key: "draft_budget_usd",
        group: "Spending",
        name: "Dollars per drafted commit message",
        hint: "For one draft of the messages of a commit.",
        min: 0.05,
        max: 5.0,
        whole: false,
        blank: false,
        percent: false,
        read: |c| Some(c.draft_budget_usd),
        copy: |to, from| to.draft_budget_usd = from.draft_budget_usd,
    },
    Setting {
        key: "pause_at_usage",
        group: "Spending",
        name: "Wait when Claude usage reaches, in %",
        hint: "Midas waits for the reset, then carries on.",
        min: 10.0,
        max: 100.0,
        whole: false,
        blank: false,
        percent: true,
        read: |c| Some(c.pause_at_usage),
        copy: |to, from| to.pause_at_usage = from.pause_at_usage,
    },
];

/// The text of config.json, or the built-in settings if there is no such file.
fn raw_settings(file: &Path) -> std::io::Result<String> {
    match std::fs::read_to_string(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SETTINGS.into()),
        x => x,
    }
}

/// Replaces the file in one step, so that it is never half written. A link stays, and its target is changed.
fn write_settings(file: &Path, fields: &Map<String, Value>) -> std::io::Result<()> {
    let file = realpath(file);
    let old = match std::fs::metadata(&file) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if old.is_some() {
        // a rename would replace a write-protected file without a word
        std::fs::OpenOptions::new().write(true).open(&file)?;
    }
    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut new = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut new, fields)?;
    new.write_all(b"\n")?;
    if let Some(old) = old {
        new.as_file().set_permissions(old.permissions())?;
    }
    new.persist(&file)?;
    Ok(())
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
    /// The user's own skills, for all their projects.
    pub personal: PathBuf,
    /// This program, for the hook that guards the agents.
    pub program: PathBuf,
    pub url_file: PathBuf,
    /// The page's token, if this is a restart: open windows keep working.
    pub token: Option<String>,
    pub tools: Tools,
    /// This is the made-up project of `midas demo`, with scripted agents.
    pub demo: bool,
    /// Waits after an error take this part of their time. 1, except in tests.
    pub pace: f64,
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
        let raw = raw_settings(&file).map_err(|e| format!("{}: {e}", file.display()))?;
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
            // the demo leaves the user's own skills alone
            personal: if demo.is_some() {
                data.join("personal-skills")
            } else {
                skills::personal_dir()
            },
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
            pace: 1.0,
            cfg: RwLock::new(cfg),
            running: Mutex::default(),
        })
    }

    /// The running settings.
    ///
    /// Whoever needs both this and the runner's main lock takes the main lock first: an action
    /// holds it while it writes the settings. So never wait for the main lock while holding this.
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
    /// Where the page's settings are kept. The demo has a file of its own, so that the user's stays as it is.
    fn settings_file(&self) -> PathBuf {
        let folder = if self.demo { &self.data } else { &self.home };
        folder.join("config.json")
    }

    /// The settings that the page can change: what is in use, and the built-in value.
    pub fn settings_view(&self) -> Value {
        let usual = serde_json::from_str::<Config>(SETTINGS).ok();
        let cfg = self.cfg().clone();
        let rows: Vec<Value> = CHANGEABLE
            .iter()
            .map(|s| {
                json!({"key": s.key, "group": s.group, "name": s.name, "hint": s.hint,
                    "min": s.min, "max": s.max, "whole": s.whole, "blank": s.blank,
                    "value": s.shown(&cfg), "usual": usual.as_ref().and_then(|c| s.shown(c))})
            })
            .collect();
        json!({"file": self.settings_file(), "settings": rows})
    }

    /// Saves the settings that the page changed, to config.json and for the next step.
    /// Returns the names of what changed. Fields that are not on the page are ignored.
    ///
    /// # Errors
    ///
    /// A sentence for the user, if a value is not allowed or the file cannot be read or written.
    /// Nothing is saved or used then.
    pub fn change(&self, values: &Value) -> Result<Vec<&'static str>, String> {
        let Some(values) = values.as_object() else {
            return Err("No settings were sent.".into());
        };
        let changed = CHANGEABLE
            .iter()
            .filter_map(|s| Some((s, values.get(s.key)?)))
            .filter(|(s, sent)| !s.same(sent, &self.cfg()))
            .map(|(s, sent)| Ok((s, s.parse(sent)?)))
            .collect::<Result<Vec<_>, String>>()?;
        if changed.is_empty() {
            return Ok(vec![]);
        }
        // the file as it is, not the running settings: a project named for this run stays out of it
        let file = self.settings_file();
        let unread = |e: &dyn std::fmt::Display| {
            format!(
                "Nothing was saved, because config.json cannot be read: {}: {e}",
                file.display()
            )
        };
        let raw = raw_settings(&file).map_err(|e| unread(&e))?;
        let mut fields: Map<String, Value> = serde_json::from_str(&raw).map_err(|e| unread(&e))?;
        if self.demo {
            // the demo begins without this limit, which the built-in text does not say
            let free = self.cfg().min_free_disk_gb;
            fields.insert("min_free_disk_gb".into(), json!(free));
        }
        for (s, value) in &changed {
            fields.insert(s.key.into(), value.clone());
        }
        let saved = Config::deserialize(Value::Object(fields.clone())).map_err(|e| unread(&e))?;
        write_settings(&file, &fields).map_err(|e| {
            format!(
                "Nothing was saved, because config.json cannot be written: {}: {e}",
                file.display()
            )
        })?;
        self.set(|c| {
            for (s, _) in &changed {
                (s.copy)(c, &saved);
            }
        });
        Ok(changed.iter().map(|(s, _)| s.name).collect())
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
    /// Where a new `state.json` is written before it takes the old one's place.
    pub fn state_tmp(&self) -> PathBuf {
        self.data.join("state.tmp")
    }
    /// The spare copy of `state.json`.
    pub fn state_spare(&self) -> PathBuf {
        self.data.join("state.spare.json")
    }
    /// Where a new spare copy is written before it takes the old one's place.
    pub fn state_spare_tmp(&self) -> PathBuf {
        self.data.join("state.spare.tmp")
    }
    /// A name for a damaged `state.json` that is set aside. `n` counts from 1, for a name that is taken.
    pub fn state_damaged(&self, n: usize) -> PathBuf {
        let time = chrono::Local::now().format("%Y-%m-%d-%H%M%S");
        let more = if n > 1 {
            format!("-{n}")
        } else {
            String::new()
        };
        self.data.join(format!("state.damaged-{time}{more}.json"))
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
    fn every_built_in_value_is_allowed() {
        let usual: Config = serde_json::from_str(SETTINGS).unwrap();
        for s in &CHANGEABLE {
            let value = json!(s.shown(&usual));
            assert!(s.parse(&value).is_ok(), "{}: {value}", s.key);
        }
    }

    #[test]
    fn a_percentage_is_written_as_a_share_and_shown_again() {
        let s = CHANGEABLE
            .iter()
            .find(|s| s.key == "pause_at_usage")
            .unwrap();
        let written = s.parse(&json!(57)).unwrap();
        assert_eq!(written.to_string(), "0.57");

        let mut cfg: Config = serde_json::from_str(SETTINGS).unwrap();
        cfg.pause_at_usage = written.as_f64().unwrap();
        assert_eq!(json!(s.shown(&cfg)).to_string(), "57.0");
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
