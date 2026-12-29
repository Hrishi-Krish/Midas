//! `midas demo`: a made-up project in a folder of its own, where scripted agents stand in for Claude.
//! The folder is known by its mark. Whatever loads settings for a path inside it gets the demo's own.
pub mod agent;
pub mod parts;
pub mod prepare;
pub mod project;
pub mod stories;

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::{Config, Ctx, SETTINGS};
use crate::process::Proc;
use crate::util::{expand, realpath};
use crate::{app, health, os};

/// The file that says Midas made this folder and may delete what is in it.
pub const MARK: &str = ".midas-demo";
/// Written last, so that a half-made demo is not used.
pub const READY: &str = ".ready";
/// What [`READY`] holds. Change it when a demo made before no longer works.
pub const LAYOUT: &str = "1";
/// The page's usual port, beside the 8800 of a real project.
const UI_PORT: u16 = 8801;
/// The longest that the preparation may take.
const PREPARE: Duration = Duration::from_secs(120);
/// The longest that a second start waits for the first.
const OTHER_START: Duration = Duration::from_secs(90);

/// Where the demo is kept: `MIDAS_DEMO`, or `demo` in Midas's data folder.
pub fn home() -> PathBuf {
    let named = std::env::var("MIDAS_DEMO").ok().filter(|x| !x.is_empty());
    realpath(&named.map_or_else(|| os::data_dir().join("demo"), |x| expand(&x)))
}

/// The demo folder that holds this path, or None.
pub fn folder(at: &Path) -> Option<PathBuf> {
    at.ancestors()
        .find(|x| x.join(MARK).is_file())
        .map(Path::to_path_buf)
}

/// The demo folder that the project of these settings is in, or None.
pub fn of(cfg: &Config) -> Option<PathBuf> {
    folder(&realpath(&expand(cfg.project.as_deref()?)))
}

/// The demo's settings: built in, or as its page changed them. The user's config.json plays no part.
pub fn settings(demo: &Path) -> Result<Config, String> {
    let file = demo.join("data/config.json");
    let mut cfg: Config = match fs::read_to_string(&file) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", file.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut cfg: Config = serde_json::from_str(SETTINGS)
                .map_err(|e| format!("The built-in settings: {e}"))?;
            cfg.min_free_disk_gb = 0.0;
            cfg
        }
        Err(e) => return Err(wrong(&file)(e)),
    };
    let inside = |x: &str| Some(demo.join(x).to_string_lossy().into_owned());
    (cfg.project, cfg.data, cfg.profile) = (inside("project"), inside("data"), None);
    cfg.ui_port = UI_PORT;
    Ok(cfg)
}

/// Err if the preparation of this demo never finished, or made another layout.
pub fn ready(demo: &Path) -> Result<(), String> {
    match std::fs::read_to_string(demo.join(READY)) {
        Ok(x) if x.trim() == LAYOUT => Ok(()),
        Ok(_) => Err(
            "This demo was made by another version of Midas. Start over with `midas demo --fresh`."
                .into(),
        ),
        Err(_) => Err("The demo is not finished yet. Run `midas demo`.".into()),
    }
}

/// [`ready`] for the demo that the project is in. Ok for a real project.
pub fn finished(ctx: &Ctx) -> Result<(), String> {
    folder(&ctx.root).map_or(Ok(()), |demo| ready(&demo))
}

/// `midas demo`: makes the demo if there is none, then opens it as `midas` opens a project.
/// `home` is Midas's own folder; `fresh` starts over; without `window` only the address is printed.
///
/// # Errors
/// Why the demo cannot be made or opened, as a sentence for the user.
pub fn open(home_folder: &Path, fresh: bool, window: bool) -> Result<(), String> {
    health::need_git()?;
    let demo = home();
    claim(&demo)?;
    // held until the page runs, so that a second start finds it
    let _lock = lock(&demo)?;
    let running = is_held(&demo.join("data/.lock"));
    if fresh && running {
        return Err("The demo is running. Press Close Midas completely at the bottom of its Services page, then run `midas demo --fresh` again.".into());
    }
    if !running && (fresh || !demo.join(READY).is_file()) {
        end_services(&demo);
        clear(&demo)?;
        prepare_apart(&demo, home_folder)?;
    }
    ready(&demo)?;
    if !running && services_alive(&demo).is_empty() {
        project::free_ports(&demo)?;
    }
    let at = demo.join("project");
    let ctx = Ctx::load(home_folder, Some(&at.to_string_lossy()))?;
    finished(&ctx)?;
    app::open(&ctx, window)
}

fn wrong(at: &Path) -> impl Fn(std::io::Error) -> String {
    move |e| format!("{}: {e}", at.display())
}

/// Puts the mark in the folder, unless it holds something that the demo did not make.
fn claim(demo: &Path) -> Result<(), String> {
    fs::create_dir_all(demo).map_err(wrong(demo))?;
    // listed first: the mark is written before anything else, so whoever sees more sees the mark too
    let empty = fs::read_dir(demo).map_err(wrong(demo))?.next().is_none();
    let mark = demo.join(MARK);
    if mark.is_file() {
        return Ok(());
    }
    if !empty {
        return Err(format!(
            "{} holds something else, so the demo was not put there. Empty it, or name another folder in MIDAS_DEMO.",
            demo.display()
        ));
    }
    fs::write(
        &mark,
        "Midas made this folder and may delete what is in it.\n",
    )
    .map_err(wrong(&mark))
}

fn lock_file(file: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(file)
}

/// The lock of `midas demo` itself. Waits for another start that has it.
fn lock(demo: &Path) -> Result<File, String> {
    let at = demo.join(".lock");
    let file = lock_file(&at).map_err(wrong(&at))?;
    if file.try_lock().is_ok() {
        return Ok(file);
    }
    eprintln!("Another start is preparing the demo. Waiting for it…");
    let end = Instant::now() + OTHER_START;
    while file.try_lock().is_err() {
        if Instant::now() >= end {
            return Err("Another start is still preparing the demo. Try again in a moment.".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(file)
}

/// True if a Midas holds this lock. False if there is no such file.
fn is_held(at: &Path) -> bool {
    OpenOptions::new()
        .append(true)
        .open(at)
        .is_ok_and(|f| f.try_lock().is_err())
}

/// The process numbers of the demo's own services that still run.
fn services_alive(demo: &Path) -> Vec<u32> {
    let Ok(all) = fs::read_dir(demo.join("data/run")) else {
        return vec![];
    };
    all.filter_map(|x| {
        let file = x.ok()?.path();
        if file.extension()? != "pid" {
            return None;
        }
        let raw = fs::read_to_string(file).ok()?;
        let mut lines = raw.lines();
        let pid = lines.next()?.trim().parse().ok()?;
        // only with the time it began: the number may belong to another process by now
        os::alive(pid, Some(lines.next()?)).then_some(pid)
    })
    .collect()
}

fn end_services(demo: &Path) {
    for at_once in [false, true] {
        for pid in services_alive(demo) {
            os::end_group(pid, at_once);
        }
        let end = Instant::now() + Duration::from_secs(8);
        while !services_alive(demo).is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Removes all that is in a demo folder, but not the mark and the lock. The ready mark goes first.
fn clear(demo: &Path) -> Result<(), String> {
    if !demo.join(MARK).is_file() {
        return Err(format!("{} is not a demo folder.", demo.display()));
    }
    let ready = demo.join(READY);
    match fs::remove_file(&ready) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(wrong(&ready)(e)),
        _ => {}
    }
    for entry in fs::read_dir(demo).map_err(wrong(demo))? {
        let entry = entry.map_err(wrong(demo))?;
        if entry.file_name() == MARK || entry.file_name() == ".lock" {
            continue;
        }
        let at = entry.path();
        // the type of a link is not that of what it points to, so nothing outside is removed
        if entry.file_type().map_err(wrong(&at))?.is_dir() {
            fs::remove_dir_all(&at).map_err(wrong(&at))?;
        } else {
            fs::remove_file(&at).map_err(wrong(&at))?;
        }
    }
    Ok(())
}

/// Runs `demo-part prepare`, with what it says in `prepare.log`.
fn prepare_apart(demo: &Path, home_folder: &Path) -> Result<(), String> {
    eprintln!("Preparing the demo. This takes some seconds, and only the first time.");
    let log = demo.join("prepare.log");
    let out = File::create(&log).map_err(wrong(&log))?;
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut c = Command::new(program);
    c.args(["demo-part", "prepare"])
        .current_dir(demo)
        .env("MIDAS_HOME", home_folder)
        // it ends itself when this pipe closes, so it does not outlive this process
        .stdin(Stdio::piped())
        .stdout(out.try_clone().map_err(wrong(&log))?)
        .stderr(out);
    let p = Proc::spawn(c).map_err(|e| format!("The demo could not be prepared: {e}"))?;
    let status = p.wait_for(PREPARE);
    if status.is_some_and(|x| x.success()) {
        return Ok(());
    }
    p.kill();
    let said = fs::read_to_string(&log).unwrap_or_default();
    let last = said.lines().rfind(|x| !x.trim().is_empty());
    Err(format!(
        "The demo could not be prepared: {}\nWhat happened is in {}",
        last.unwrap_or("it took too long."),
        log.display()
    ))
}

/// Waits this long, times `MIDAS_DEMO_SPEED` (0 to 10, default 1). The variable is for tests.
pub fn pause(seconds: f64) {
    let speed = std::env::var("MIDAS_DEMO_SPEED")
        .ok()
        .and_then(|x| x.parse::<f64>().ok())
        .map_or(1.0, |x| x.clamp(0.0, 10.0));
    // not a number: no wait
    if let Ok(time) = Duration::try_from_secs_f64(seconds * speed) {
        std::thread::sleep(time);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::config::{DEV, Tools};

    /// A marked folder with a project of one repo, and a real project beside it.
    fn made(d: &Path) -> (PathBuf, PathBuf) {
        let d = realpath(d);
        let (demo, real) = (d.join("demo"), d.join("real"));
        for x in [
            demo.join("project/lantern-api/.git"),
            demo.join("data/features/LRN-003/lantern-api/.git"),
            real.join(".git"),
        ] {
            fs::create_dir_all(x).unwrap();
        }
        fs::write(demo.join(MARK), "").unwrap();
        fs::write(
            demo.join("project/midas.json"),
            r#"{"base": "origin/main", "repos": [{"key": "lantern-api"}]}"#,
        )
        .unwrap();
        (demo, real)
    }

    fn inside(demo: &Path) -> [PathBuf; 3] {
        [
            demo.join("project"),
            demo.join("project/lantern-api"),
            demo.join("data/features/LRN-003"),
        ]
    }

    #[test]
    fn every_folder_of_a_demo_is_the_demo() {
        let d = tempfile::tempdir().unwrap();
        let (demo, real) = made(d.path());
        for at in inside(&demo) {
            assert_eq!(folder(&at), Some(demo.clone()), "{}", at.display());
        }
        assert_eq!(folder(&real), None);
    }

    #[test]
    fn a_demo_gets_scripted_agents_whatever_the_settings_say() {
        let d = tempfile::tempdir().unwrap();
        let (demo, real) = made(d.path());
        for at in inside(&demo) {
            let mut cfg: Config = serde_json::from_str(SETTINGS).unwrap();
            cfg.project = Some(at.display().to_string());
            cfg.data = Some(real.display().to_string());
            let ctx = Ctx::read(&real, cfg).unwrap();
            assert!(ctx.demo, "{}", at.display());
            assert_eq!(ctx.root, demo.join("project"));
            assert_eq!(ctx.data, demo.join("data"));
            assert_eq!(ctx.url_file, demo.join("data/midas.url"));
            assert_eq!(ctx.tools.claude, ctx.program.to_string_lossy());
            assert_ne!(ctx.tools.claude, Tools::default().claude);
        }
    }

    #[test]
    fn a_real_project_is_no_demo() {
        let d = tempfile::tempdir().unwrap();
        let (_, real) = made(d.path());
        fs::write(real.join("midas.json"), r#"{"base": "trunk"}"#).unwrap();
        let mut cfg: Config = serde_json::from_str(SETTINGS).unwrap();
        cfg.project = Some(real.display().to_string());
        cfg.data = Some(d.path().join("data").display().to_string());
        let ctx = Ctx::read(&real, cfg).unwrap();
        assert!(!ctx.demo);
        assert_eq!(ctx.tools.claude, Tools::default().claude);
        finished(&ctx).unwrap();
    }

    #[test]
    fn a_broken_config_does_not_matter_in_a_demo() {
        let d = tempfile::tempdir().unwrap();
        let (demo, real) = made(d.path());
        fs::write(real.join("config.json"), "{").unwrap();
        for at in inside(&demo) {
            let ctx = Ctx::load(&real, Some(&at.display().to_string())).unwrap();
            assert!(ctx.demo, "{}", at.display());
        }
    }

    #[test]
    fn settings_and_skills_of_the_page_stay_in_the_demo() {
        let d = tempfile::tempdir().unwrap();
        let (demo, real) = made(d.path());
        fs::write(real.join("config.json"), "{ mine").unwrap();
        let project = demo.join("project").display().to_string();
        let ctx = Ctx::load(&real, Some(&project)).unwrap();
        assert!(ctx.personal.starts_with(&demo), "{:?}", ctx.personal);

        ctx.change(&serde_json::json!({"fix_rounds": 4})).unwrap();

        let mine = fs::read_to_string(real.join("config.json")).unwrap();
        assert_eq!(mine, "{ mine");
        let again = Ctx::load(&real, Some(&project)).unwrap();
        assert_eq!(again.cfg().fix_rounds, 4);
        assert!(again.cfg().min_free_disk_gb.abs() < f64::EPSILON);
        assert_eq!(again.data, demo.join("data"));
    }

    #[test]
    fn a_config_that_names_the_demo_gets_its_settings() {
        let d = tempfile::tempdir().unwrap();
        let (demo, real) = made(d.path());
        let mut own: serde_json::Value = serde_json::from_str(SETTINGS).unwrap();
        own["project"] = serde_json::json!(demo.join("project"));
        fs::write(real.join("config.json"), own.to_string()).unwrap();
        // without a repository around it, the folder of the test run does not count
        let cfg = Ctx::settings(&real, Some(&demo.join("project").display().to_string())).unwrap();
        assert_eq!(cfg.ui_port, UI_PORT);
        assert_eq!(of(&cfg), Some(demo));
    }

    #[test]
    fn an_unfinished_or_older_demo_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let (demo, _) = made(d.path());
        let ctx = Ctx::load(&demo, Some(&demo.join("project").display().to_string())).unwrap();
        assert!(finished(&ctx).unwrap_err().contains("not finished"));
        fs::write(demo.join(READY), "0").unwrap();
        assert!(finished(&ctx).unwrap_err().contains("--fresh"));
        fs::write(demo.join(READY), LAYOUT).unwrap();
        finished(&ctx).unwrap();
    }

    #[test]
    fn commands_can_name_the_program() {
        let d = tempfile::tempdir().unwrap();
        let (demo, _) = made(d.path());
        let ctx = Ctx::load(&demo, Some(&demo.join("project").display().to_string())).unwrap();
        let c = ctx.command("\"{program}\" x", &ctx.root, None, DEV);
        let program = ctx.program.to_string_lossy().into_owned();
        assert!(
            c.get_args()
                .any(|a| a.to_string_lossy().contains(&format!("\"{program}\" x")))
        );
        assert!(
            c.get_envs()
                .any(|(k, v)| k == "MIDAS_PROGRAM" && v == Some(ctx.program.as_os_str()))
        );
    }
}
