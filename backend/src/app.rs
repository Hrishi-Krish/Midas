//! Opens the control page as its own window, starting the program first if it is not running.
//! Building does not begin until you press Start building.
use std::fs::{self, File, OpenOptions};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::config::Ctx;
use crate::envs::http;
use crate::os;
use crate::process::{Proc, detach};
use crate::util::{now, tail};

const NAME: &str = "Midas";

/// The page's address if the program answers.
fn running(ctx: &Ctx) -> Option<String> {
    let url = fs::read_to_string(&ctx.url_file).ok()?.trim().to_string();
    let (base, token) = url.split_once('#')?;
    http(Duration::from_secs(5))
        .get(format!("{base}state"))
        .header("X-Token", token)
        .call()
        .ok()?;
    Some(url)
}

fn tell(ctx: &Ctx, text: &str) {
    println!("{text}");
    os::notify(NAME, text, &ctx.icon(), None);
}

/// Add it to the system's list of apps. `project`: open it on this one, whatever the settings say.
pub fn install(ctx: &Ctx, project: bool) -> Result<(), String> {
    let mut args = vec!["app".to_string()];
    if project {
        args.extend(["--project".into(), ctx.root.to_string_lossy().into_owned()]);
    }
    let at = os::install(NAME, &ctx.program, &args, &ctx.icon()).map_err(|e| e.to_string())?;
    println!("Added {NAME} to your apps: {}", at.display());
    Ok(())
}

/// Start the program in the background. Returns the page's address, or why there is none.
fn launch(ctx: &Ctx) -> Result<String, String> {
    let lock = OpenOptions::new()
        .append(true)
        .create(true)
        .open(ctx.data.join(".lock"))
        .map_err(|e| e.to_string())?;
    if lock.try_lock().is_err() {
        return Err("An older copy of the program is still running. Press Stop on its page (or Ctrl+C in its terminal), then open this again.".into());
    }
    drop(lock);
    let log = ctx.data.join("app.log");
    let out = File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    let mut c = Command::new(&ctx.program);
    c.args(["run", "--idle", "--no-open", "--project"])
        .arg(&ctx.root)
        .current_dir(&ctx.data)
        .env("PATH", os::user_path())
        .env("MIDAS_HOME", &ctx.home);
    c.stdin(Stdio::null())
        .stdout(out.try_clone().map_err(|e| e.to_string())?)
        .stderr(out);
    let p = Proc::spawn(c).map_err(|e| e.to_string())?;
    let end = now() + 20.0;
    loop {
        if let Some(url) = running(ctx) {
            return Ok(url);
        }
        if now() > end || p.poll().is_some() {
            let said = fs::read_to_string(&log).unwrap_or_default();
            return Err(format!(
                "The program did not start. See {}\n{}",
                log.display(),
                tail(said.trim(), 300)
            ));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

pub fn open(ctx: &Ctx, window: bool) -> Result<(), String> {
    let url = match running(ctx).map_or_else(|| launch(ctx), Ok) {
        Ok(url) => url,
        Err(why) => {
            tell(ctx, &why);
            return Ok(());
        }
    };
    if !window {
        println!("{url}");
        return Ok(());
    }
    let mut c = if let Some(chrome) = os::chrome() {
        let mut c = Command::new(chrome);
        // Its own profile, so it is a separate app and not a tab of your browser.
        c.args([
            format!("--app={url}"),
            format!(
                "--user-data-dir={}",
                os::data_dir().join("window").display()
            ),
            "--window-size=1500,950".into(),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
        ]);
        c
    } else {
        os::open(&ctx.tools.open, &url)
    };
    c.stdout(Stdio::null()).stderr(Stdio::null());
    detach(c)
        .map(drop)
        .map_err(|e| format!("No browser could be opened ({e}). Open {url}"))
}
