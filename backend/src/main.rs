use std::fs::OpenOptions;
use std::io::Write;
use std::process::{Command, Stdio, exit};
use std::sync::Arc;
use std::time::{Duration, Instant};

use midas::config::{Ctx, Tools, find_home};
use midas::health::{self, Level};
use midas::os::{self, Quit};
use midas::process::detach;
use midas::project::FILE;
use midas::runner::Runner;
use midas::util::which;
use midas::workspace::Real;
use midas::{app, demo, guard, server};

const HELP: &str = "Midas builds a project's tasks one at a time with Claude agents.

  midas                  open the page as its own window; no agent runs until you press Start building
  midas app --no-window  the same, but only print the page's address
  midas app --install    add Midas to your apps
  midas demo             look around in a made-up project with scripted agents; costs nothing
  midas demo --fresh     the same, from the start again
  midas demo --no-window only print the page's address
  midas run              start building straight away, and open the page in your browser
  midas run --idle       the same, but wait for Start building
  midas run --no-open    do not open the browser
  midas init             write what Midas found out about the project to midas.json, for you to change
  midas check            say what is missing on this computer and how to fix it; changes nothing

  --project <folder>     with any of these: the project to work on
                         Without it: the project whose folder you are in, or else \"project\" in config.json

Settings: config.json     Guide: README.md";

/// With the page's token anyone can instruct the agents, so only a restart of this program gets it.
const TOKEN: &str = "AUTOBUILD_TOKEN";

fn main() {
    let token = std::env::var(TOKEN).ok();
    // SAFETY: no other thread exists yet.
    unsafe { std::env::remove_var(TOKEN) }; // whatever is started from here on must not have it
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |x: &str| args.iter().any(|a| a == x);
    let at = args.iter().position(|a| a == "--project");
    let project = at.and_then(|i| args.get(i + 1)).map(String::as_str);
    let named = || {
        if at.is_some() && project.is_none() {
            return Err("Name the project's folder after --project.".to_string());
        }
        Ok(())
    };
    let load = || named().and_then(|()| load(project));
    let done = match args.first().map(String::as_str) {
        Some("guard") => exit(guard::main()),
        // as Claude is started: in the demo, Midas stands in for it
        Some("-p") => exit(demo::agent::main(&args)),
        Some("demo-part") => exit(demo::parts::main(args.get(1..).unwrap_or_default())),
        _ if has("--help") || has("-h") => {
            println!("{HELP}");
            Ok(())
        }
        Some("demo") => demo::open(&find_home(), has("--fresh"), !has("--no-window")),
        None | Some("--project") => load().and_then(|ctx| app::open(&ctx, true)),
        Some("app") if has("--install") => {
            load().and_then(|ctx| app::install(&ctx, project.is_some()))
        }
        Some("app") => load().and_then(|ctx| app::open(&ctx, !has("--no-window"))),
        Some("run") => load().and_then(|ctx| run(ctx, token, has("--idle"), !has("--no-open"))),
        Some("init") => load().and_then(|ctx| init(&ctx)),
        Some("check") => named().map(|()| exit(check(project))),
        Some(other) => Err(format!("There is no \"{other}\".\n\n{HELP}")),
    };
    if let Err(why) = done {
        eprintln!("{why}");
        exit(1);
    }
}

/// The project to work on. A half-made demo is refused.
fn load(project: Option<&str>) -> Result<Ctx, String> {
    let home = find_home();
    match Ctx::load(&home, project) {
        Ok(ctx) => demo::finished(&ctx).map(|()| ctx),
        // a half-made demo may not have its project yet: say that rather than what is missing
        Err(why) => Ctx::settings(&home, project)
            .ok()
            .and_then(|cfg| demo::of(&cfg))
            .map_or(Ok(()), |demo| demo::ready(&demo))
            .and(Err(why)),
    }
}

/// Prints what is here and what is missing. Returns the exit code: 1 if something has to be fixed.
fn check(project: Option<&str>) -> i32 {
    let rows = health::look(&find_home(), project, &Tools::default());
    let line = |text: &str| text.replace(['\r', '\n'], " ");
    for row in &rows {
        let word = match row.level {
            Level::Fix => "Fix",
            Level::Look => "Look",
            Level::Ok => "OK",
        };
        println!("  {word:<6}{}: {}", line(&row.name), line(&row.detail));
        if !row.fix.is_empty() {
            println!("        {}", line(&row.fix));
        }
    }
    i32::from(rows.iter().any(|x| x.level == Level::Fix))
}

/// Writes the project file, so that the user can change what was found.
fn init(ctx: &Ctx) -> Result<(), String> {
    let file = ctx.root.join(FILE);
    if file.exists() {
        return Err(format!(
            "{} is there already, so nothing was changed.",
            file.display()
        ));
    }
    let text = serde_json::to_string_pretty(&*ctx.project).map_err(|e| e.to_string())?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .and_then(|mut f| writeln!(f, "{text}"))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    println!("Wrote {}", file.display());
    Ok(())
}

/// Tries for some seconds. After a restart the program before this one may still be closing.
fn patiently<T>(restart: bool, mut go: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let end = Instant::now() + Duration::from_secs(if restart { 20 } else { 0 });
    loop {
        match go() {
            Err(_) if Instant::now() < end => std::thread::sleep(Duration::from_millis(200)),
            x => return x,
        }
    }
}

fn run(mut ctx: Ctx, token: Option<String>, idle: bool, open: bool) -> Result<(), String> {
    let restart = token.is_some();
    ctx.token = token;
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let ctx = Arc::new(ctx);
    // one Midas per task list
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(ctx.data.join(".lock"))
        .map_err(|e| e.to_string())?;
    patiently(restart, || {
        lock.try_lock()
            .map_err(|_| "Midas is already running for this project.".into())
    })?;
    let r = Runner::new(ctx.clone(), Real::new(ctx.clone()), idle)?;
    let port = ctx.cfg().ui_port;
    // another project's Midas may have the usual port
    let url = patiently(restart, || server::serve(&r, port)).or_else(|_| server::serve(&r, 0))?;
    // lets Midas find this program
    let mut how = OpenOptions::new();
    how.write(true).create(true).truncate(true);
    let written = os::private(&mut how)
        .open(&ctx.url_file)
        .and_then(|mut f| f.write_all(url.as_bytes()));
    written.map_err(|e| format!("{}: {e}", ctx.url_file.display()))?;
    r.lock().event(if idle {
        "Program opened, building not started"
    } else {
        "Program started"
    });
    println!(
        "\n  Midas\n  Open {url}\n  Ctrl+C stops it; starting it again continues where it left off.\n"
    );
    if open && which(&ctx.tools.open).is_some() {
        let mut c = os::open(&ctx.tools.open, &url);
        c.stdout(Stdio::null()).stderr(Stdio::null());
        let _ = detach(c);
    }
    let quit = os::listen_for_quit();
    let watch = r.clone();
    std::thread::spawn(move || watch.watch());
    let me = r.clone();
    let work = std::thread::spawn(move || me.run());
    // The loop ends when it is told to stop. If it broke, the page stays up so that the reason is visible.
    while !work.is_finished() || !r.lock().stopping {
        if let Some(why) = quit() {
            let mut c = r.lock();
            c.relaunch = false;
            c.event(if why == Quit::Terminal {
                "Stopped by you in the terminal"
            } else {
                "Stopped: the terminal or login session was closed"
            });
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    r.shutdown();
    let end = Instant::now() + Duration::from_secs(30);
    while (!work.is_finished() || r.lock().working()) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    let (relaunch, resume) = {
        let mut c = r.lock();
        c.save();
        c.report();
        (c.relaunch, c.resume)
    };
    if relaunch {
        let idle: &[&str] = if resume { &[] } else { &["--idle"] };
        let done = os::replace(
            Command::new(&ctx.program)
                .arg("run")
                .args(idle)
                .args(["--no-open", "--project"])
                .arg(&ctx.root)
                .env(TOKEN, &r.token)
                .env("MIDAS_HOME", &ctx.home),
        );
        return done.map_err(|e| format!("Midas could not start again: {e}"));
    }
    if std::fs::read_to_string(&ctx.url_file).is_ok_and(|x| x == url) {
        let _ = std::fs::remove_file(&ctx.url_file);
    }
    Ok(())
}
