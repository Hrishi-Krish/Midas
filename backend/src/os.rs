//! Everything that differs between macOS, Linux and Windows. No other module asks which system it runs on.
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::process::{Res, capture};
use crate::util::{home, which};

#[cfg(unix)]
pub use unix::{
    awake, booted, end_group, free_disk, group, link, listen_for_quit, may_run, private, replace,
    started,
};
#[cfg(windows)]
pub use windows::{
    awake, booted, end_group, free_disk, group, link, listen_for_quit, may_run, private, replace,
    started,
};

const MAC: bool = cfg!(target_os = "macos");
const WINDOWS: bool = cfg!(windows);

/// Why the system wants the program to end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quit {
    /// Ctrl+C in the terminal.
    Terminal,
    /// The terminal or the login session was closed.
    Session,
}

/// Runs a line of text the way the user's terminal would.
pub fn shell(line: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        c.args(["/D", "/S", "/C"]).raw_arg(format!("\"{line}\""));
        c
    }
    #[cfg(unix)]
    {
        let mut c = Command::new("sh");
        c.args(["-c", line]);
        c
    }
}

/// A program by its name. Windows only finds .exe files by itself, and tools such as npm and claude can be .cmd files.
pub fn program(name: &str) -> PathBuf {
    if WINDOWS {
        which(name).unwrap_or_else(|| name.into())
    } else {
        name.into()
    }
}

/// The endings a program's file may have.
pub fn endings() -> Vec<String> {
    let mut all = vec![String::new()];
    if WINDOWS {
        let known = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT".into());
        all.extend(known.split(';').map(str::to_lowercase));
    }
    all
}

/// Where a Python virtual environment keeps its programs.
pub const VENV: &str = if WINDOWS { "Scripts" } else { "bin" };

/// How a system calls Python 3, and a program in the current folder.
pub const PYTHON: &str = if WINDOWS { "python" } else { "python3" };
pub const HERE: &str = if WINDOWS { ".\\" } else { "./" };

/// How Claude's permission rules write an absolute path: `/a/b`, and `/c/a/b` for `C:\a\b`.
/// What a rule would read as a pattern is escaped, so that it means the name itself.
pub fn rule_path(path: &Path) -> String {
    let text = slashes(&path.to_string_lossy());
    let text = match text.split_once(":/") {
        Some((drive, rest)) if WINDOWS => format!("/{}/{rest}", drive.to_lowercase()),
        _ => text,
    };
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '[' | ']' | '*' | '?' | '!') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A path's text with forward slashes, so that one pattern fits every system.
pub fn slashes(text: &str) -> String {
    if WINDOWS {
        text.replace('\\', "/")
    } else {
        text.into()
    }
}

fn folder(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|x| !x.is_empty())
        .map(PathBuf::from)
}

/// Where Midas keeps its own things for this user.
pub fn data_dir() -> PathBuf {
    if MAC {
        home().join("Library/Application Support/Midas")
    } else if WINDOWS {
        folder("LOCALAPPDATA")
            .unwrap_or_else(|| home().join("AppData/Local"))
            .join("Midas")
    } else {
        folder("XDG_DATA_HOME")
            .unwrap_or_else(|| home().join(".local/share"))
            .join("midas")
    }
}

/// What to do when a program is not there.
pub fn how_to_install(program: &str) -> String {
    let other = || format!("Install {program}, or take it out of \"needs\" in the project file.");
    let pick = |mac: &str, linux: &str, windows: &str| {
        String::from(if MAC {
            mac
        } else if WINDOWS {
            windows
        } else {
            linux
        })
    };
    match program {
        "claude" => {
            "Install Claude Code from https://claude.com/claude-code, then run `claude auth login`."
                .into()
        }
        "git" => pick(
            "Run `xcode-select --install`.",
            "Run `sudo apt install git`, or use your system's package manager.",
            "Install it from https://git-scm.com.",
        ),
        "node" => pick(
            "Run `brew install node`.",
            "Install it from https://nodejs.org.",
            "Install it from https://nodejs.org.",
        ),
        "psql" => pick(
            "Run `brew install postgresql`.",
            "Run `sudo apt install postgresql`, or use your system's package manager.",
            "Install it from https://www.postgresql.org/download.",
        ),
        "redis-cli" => pick(
            "Run `brew install redis`.",
            "Run `sudo apt install redis`, or use your system's package manager.",
            &other(),
        ),
        "uvx" => pick(
            "Run `brew install uv`.",
            "Install uv from https://docs.astral.sh/uv.",
            "Install uv from https://docs.astral.sh/uv.",
        ),
        _ => other(),
    }
}

/// The program that opens an address in the user's browser.
pub const OPENER: &str = if MAC {
    "open"
} else if WINDOWS {
    "rundll32"
} else {
    "xdg-open"
};

pub fn open(opener: &str, address: &str) -> Command {
    let mut c = Command::new(program(opener));
    if WINDOWS && opener == OPENER {
        c.arg("url.dll,FileProtocolHandler");
    }
    c.arg(address);
    c
}

/// A browser that can show a page as a window of its own.
pub fn chrome() -> Option<PathBuf> {
    let on_path = [
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
        "brave-browser",
        "microsoft-edge",
    ];
    let mut known = vec![];
    if MAC {
        for dir in [PathBuf::from("/Applications"), home().join("Applications")] {
            for app in [
                "Google Chrome",
                "Chromium",
                "Brave Browser",
                "Microsoft Edge",
            ] {
                known.push(dir.join(format!("{app}.app/Contents/MacOS/{app}")));
            }
        }
    } else if WINDOWS {
        for dir in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
            .iter()
            .filter_map(|x| folder(x))
        {
            known.push(dir.join("Google/Chrome/Application/chrome.exe"));
            known.push(dir.join("Microsoft/Edge/Application/msedge.exe"));
        }
    }
    on_path
        .iter()
        .find_map(|x| which(x))
        .or_else(|| known.into_iter().find(|x| x.is_file()))
}

/// Opens a folder in a code editor, if one is found.
pub fn editor(at: &Path) -> Option<Command> {
    let mut c = if let Some(found) = ["code", "cursor", "zed", "subl"]
        .iter()
        .find_map(|x| which(x))
    {
        Command::new(found)
    } else if MAC && Path::new("/Applications/Visual Studio Code.app").exists() {
        let mut c = Command::new("open");
        c.args(["-a", "Visual Studio Code"]);
        c
    } else {
        return None;
    };
    c.arg(at);
    Some(c)
}

/// Opens a terminal in a folder, if one is found.
pub fn terminal(at: &Path) -> Option<Command> {
    if MAC {
        let mut c = Command::new("open");
        c.args(["-a", "Terminal"]).arg(at);
        return Some(c);
    }
    if WINDOWS {
        let mut c = match which("wt") {
            Some(wt) => {
                let mut c = Command::new(wt);
                c.arg("-d").arg(at);
                c
            }
            None => shell("start cmd"),
        };
        c.current_dir(at);
        return Some(c);
    }
    let found = ["gnome-terminal", "konsole", "x-terminal-emulator", "xterm"]
        .iter()
        .find_map(|x| which(x))?;
    let mut c = Command::new(found);
    c.current_dir(at);
    Some(c)
}

/// The words are passed as values and never as part of the script, so nothing in them is run.
const TOAST: &str = "$n=[Windows.UI.Notifications.ToastNotificationManager,Windows.UI.Notifications,ContentType=WindowsRuntime];\
$x=$n::GetTemplateContent('ToastText02');$t=$x.GetElementsByTagName('text');\
[void]$t.Item(0).AppendChild($x.CreateTextNode($env:MIDAS_TITLE));[void]$t.Item(1).AppendChild($x.CreateTextNode($env:MIDAS_TEXT));\
$n::CreateToastNotifier('{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe').Show([Windows.UI.Notifications.ToastNotification]::new($x))";

/// A desktop alert. `last` is what this returned before; where the system can, the new alert replaces that one.
pub fn notify(title: &str, text: &str, icon: &Path, last: Option<&str>) -> Option<String> {
    let mut c;
    if MAC {
        c = Command::new("osascript");
        for line in [
            "on run argv",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "end run",
        ] {
            c.args(["-e", line]);
        }
        c.args([title, text]);
    } else if WINDOWS {
        c = Command::new("powershell");
        c.args(["-NoProfile", "-Command", TOAST])
            .env("MIDAS_TITLE", title)
            .env("MIDAS_TEXT", text);
    } else {
        c = Command::new(which("notify-send")?);
        c.args(["-p", "-a", "Midas", "-i"]).arg(icon);
        if let Some(id) = last {
            c.args(["-r", id]);
        }
        c.args([title, text]);
    }
    let said = capture(c, None, false, Duration::from_secs(10)).ok()?.out;
    Some(said.trim())
        .filter(|x| !x.is_empty())
        .or(last)
        .map(String::from)
}

/// Apps opened from the desktop miss what the shell sets up (claude, node, uvx), so ask the shell.
pub fn user_path() -> std::ffi::OsString {
    let own = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    if WINDOWS {
        return own;
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let mut c = Command::new(shell);
    c.args(["-ic", r#"printf "\n@@%s@@\n" "$PATH""#])
        .stderr(Stdio::null());
    capture(c, None, false, Duration::from_secs(15))
        .ok()
        .and_then(|o| o.out.split("@@").nth(1).map(Into::into))
        .unwrap_or_else(|| {
            let mut all = home().join(".local/bin").into_os_string();
            all.push(":");
            all.push(own);
            all
        })
}

/// Adds Midas to the system's list of apps. Returns where.
pub fn install(name: &str, program: &Path, args: &[String], icon: &Path) -> io::Result<PathBuf> {
    if MAC {
        install_mac(name, program, args, icon)
    } else if WINDOWS {
        install_windows(name, program, args)
    } else {
        install_linux(name, program, args, icon)
    }
}

fn install_mac(name: &str, program: &Path, args: &[String], icon: &Path) -> io::Result<PathBuf> {
    let app = home().join(format!("Applications/{name}.app"));
    let inside = app.join("Contents");
    fs::create_dir_all(inside.join("MacOS"))?;
    fs::create_dir_all(inside.join("Resources"))?;
    // Without its picture the app works too.
    let _ = Command::new("sips")
        .args(["-s", "format", "icns"])
        .arg(icon)
        .arg("--out")
        .arg(inside.join("Resources/midas.icns"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    fs::write(
        inside.join("Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>{name}</string><key>CFBundleIdentifier</key><string>local.midas</string>
<key>CFBundleExecutable</key><string>midas</string><key>CFBundleIconFile</key><string>midas</string><key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>
"#
        ),
    )?;
    let words: Vec<String> = std::iter::once(program.to_string_lossy().into_owned())
        .chain(args.iter().cloned())
        .map(|x| crate::util::quoted(&x))
        .collect();
    let run = inside.join("MacOS/midas");
    fs::write(&run, format!("#!/bin/sh\nexec {}\n", words.join(" ")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&run, fs::Permissions::from_mode(0o755))?;
    }
    Ok(app)
}

fn install_linux(name: &str, program: &Path, args: &[String], icon: &Path) -> io::Result<PathBuf> {
    let dir = folder("XDG_DATA_HOME")
        .unwrap_or_else(|| home().join(".local/share"))
        .join("applications");
    fs::create_dir_all(&dir)?;
    let words: Vec<String> = std::iter::once(program.to_string_lossy().into_owned())
        .chain(args.iter().cloned())
        .map(|x| {
            let x = x
                .replace('\\', r"\\\\")
                .replace('"', r#"\\""#)
                .replace('$', r"\\$")
                .replace('`', r"\\`")
                .replace('%', "%%");
            format!("\"{x}\"")
        })
        .collect();
    let file = dir.join("midas.desktop");
    fs::write(
        &file,
        format!(
            "[Desktop Entry]\nType=Application\nName={name}\nComment=Manage tasks and the agents that build them\nExec={}\nIcon={}\nTerminal=false\nCategories=Development;\nKeywords=agents;tasks;\nStartupWMClass=chrome-localhost__-Default\n",
            words.join(" "),
            icon.display()
        ),
    )?;
    if which("update-desktop-database").is_some() {
        let _ = Command::new("update-desktop-database")
            .arg(&dir)
            .stderr(Stdio::null())
            .status();
    }
    Ok(file)
}

fn install_windows(name: &str, program: &Path, args: &[String]) -> io::Result<PathBuf> {
    let dir = folder("APPDATA")
        .unwrap_or_else(|| home().join("AppData/Roaming"))
        .join("Microsoft/Windows/Start Menu/Programs");
    fs::create_dir_all(&dir)?;
    let file = dir.join(format!("{name}.lnk"));
    let line: Vec<String> = args.iter().map(|x| format!("\"{x}\"")).collect();
    let made = Command::new("powershell")
        .args(["-NoProfile", "-Command", "$s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:MIDAS_LINK);$s.TargetPath=$env:MIDAS_PROGRAM;$s.Arguments=$env:MIDAS_ARGS;$s.WindowStyle=7;$s.Save()"])
        .env("MIDAS_LINK", &file)
        .env("MIDAS_PROGRAM", program)
        .env("MIDAS_ARGS", line.join(" "))
        .status()?;
    if made.success() {
        Ok(file)
    } else {
        Err(io::Error::other("PowerShell could not make the shortcut."))
    }
}

/// What a system answers when a disk cannot confirm a write, as some network and USB disks do.
#[cfg(unix)]
const CANNOT_CONFIRM: [i32; 5] = [
    libc::ENOTSUP,
    libc::EOPNOTSUPP,
    libc::ENOTTY,
    libc::EINVAL,
    libc::ENOSYS,
];
#[cfg(windows)]
const CANNOT_CONFIRM: [i32; 2] = [1, 50]; // ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED

/// Waits until the file's content is on the disk. A disk that cannot confirm it is no error.
///
/// # Errors
/// Anything else the disk answers.
pub fn on_disk(file: &fs::File) -> io::Result<()> {
    match file.sync_all() {
        Err(e) if !cannot_confirm(&e) => Err(e),
        _ => Ok(()),
    }
}

/// By number: Rust has no usable kind for most of these.
fn cannot_confirm(e: &io::Error) -> bool {
    e.raw_os_error()
        .is_some_and(|n| CANNOT_CONFIRM.contains(&n))
}

/// Copies a folder with its links, permissions and times.
pub fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for x in fs::read_dir(from)? {
        let x = x?;
        let (kind, at) = (x.file_type()?, to.join(x.file_name()));
        if kind.is_symlink() {
            let target = fs::read_link(x.path())?;
            if link(&target, &at).is_err() {
                // Windows allows links only to some users
                if x.path().is_dir() {
                    copy_tree(&x.path(), &at)?;
                } else {
                    fs::copy(x.path(), &at)?;
                }
            }
        } else if kind.is_dir() {
            copy_tree(&x.path(), &at)?;
        } else {
            fs::copy(x.path(), &at)?;
            // Python compiles again what has a new time. Files that cannot be written keep the new one.
            if let (Ok(made), Ok(file)) = (
                x.metadata().and_then(|m| m.modified()),
                OpenOptions::new().append(true).open(&at),
            ) {
                let _ = file.set_modified(made);
            }
        }
    }
    Ok(())
}

/// Whether a process that was noted down with `started` is still the same one, and running.
pub fn alive(pid: u32, since: Option<&str>) -> bool {
    started(pid).is_some_and(|now| since.is_none_or(|x| x == now))
}

/// The ends of what a program printed, for a caller that needs only that.
pub fn said(cmd: Command, limit: Duration) -> Res<String> {
    Ok(capture(cmd, None, false, limit)?.out.trim().to_string())
}

#[cfg(unix)]
mod unix {
    use std::fs::OpenOptions;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::time::{Duration, Instant, SystemTime};

    use super::Quit;

    /// The signal that asked the program to end.
    static SIGNAL: AtomicI32 = AtomicI32::new(0);

    extern "C" fn leave(signal: libc::c_int) {
        SIGNAL.store(signal, Ordering::SeqCst);
    }

    /// From now on a request to end is only noted. The returned function says whether there was one.
    pub fn listen_for_quit() -> fn() -> Option<Quit> {
        for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: the handler only stores a number.
            unsafe { libc::signal(s, leave as *const () as libc::sighandler_t) };
        }
        || match SIGNAL.load(Ordering::SeqCst) {
            0 => None,
            libc::SIGINT => Some(Quit::Terminal),
            _ => Some(Quit::Session),
        }
    }

    /// The command gets a session of its own, so that it can be ended with everything it starts.
    pub fn group(cmd: &mut Command) {
        // SAFETY: setsid is async-signal-safe and touches no memory of ours.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    /// Ends a process started with `group` and what it started: politely, or at once.
    pub fn end_group(pid: u32, now: bool) {
        let signal = if now { libc::SIGKILL } else { libc::SIGTERM };
        if pid > 1 {
            // SAFETY: only sends a signal. The caller knows that the process is its own.
            unsafe { libc::killpg(pid.cast_signed(), signal) };
        }
    }

    /// When a running process began, as text. A number that was given to another process since has another time.
    pub fn started(pid: u32) -> Option<String> {
        // SAFETY: signal 0 only asks whether the process is there.
        if pid == 0 || unsafe { libc::kill(pid.cast_signed(), 0) } != 0 {
            return None;
        }
        let mut c = Command::new("ps");
        c.args(["-o", "lstart=", "-p", &pid.to_string()])
            .env("LC_ALL", "C");
        super::said(c, Duration::from_secs(5))
            .ok()
            .filter(|x| !x.is_empty())
    }

    /// Only the user can read files opened with this.
    pub fn private(how: &mut OpenOptions) -> &mut OpenOptions {
        how.mode(0o600)
    }

    pub fn link(to: &Path, at: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(to, at)
    }

    pub fn may_run(file: &Path) -> bool {
        file.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }

    /// Runs the command in place of this program. Returns only if that fails.
    pub fn replace(cmd: &mut Command) -> io::Result<()> {
        Err(cmd.exec())
    }

    /// Seconds on a clock that stands still while the computer sleeps. Only differences mean something.
    pub fn awake() -> f64 {
        // `Instant` does not count time asleep on macOS and Linux.
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        START.elapsed().as_secs_f64()
    }

    /// When the computer last started, if the system says so.
    #[cfg(target_os = "macos")]
    pub fn booted() -> Option<SystemTime> {
        // SAFETY: a timeval is plain numbers. The call writes at most `size` bytes into it, and it is
        // only read when the call says that it did.
        let secs = unsafe {
            let mut at: libc::timeval = std::mem::zeroed();
            let mut size = size_of::<libc::timeval>();
            let done = libc::sysctlbyname(
                c"kern.boottime".as_ptr(),
                (&raw mut at).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            ) == 0;
            (done && at.tv_sec > 0).then_some(at.tv_sec)
        }?;
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(secs).ok()?))
    }

    /// When the computer last started, if the system says so.
    #[cfg(not(target_os = "macos"))]
    pub fn booted() -> Option<SystemTime> {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let secs = stat.lines().find_map(|l| l.strip_prefix("btime "))?;
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs.trim().parse().ok()?))
    }

    /// These sizes are 32 bits wide on macOS and 64 on Linux.
    fn size(n: impl Into<u64>) -> u64 {
        n.into()
    }

    pub fn free_disk(dir: &Path) -> Option<u64> {
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: statvfs fills the zeroed struct, and is only read when it says that it did.
        unsafe {
            let mut s: libc::statvfs = std::mem::zeroed();
            (libc::statvfs(path.as_ptr(), &raw mut s) == 0)
                .then(|| size(s.f_bavail).saturating_mul(size(s.f_frsize)))
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::fs::OpenOptions;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, SystemTime};

    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, WAIT_TIMEOUT};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, GetProcessTimes, OpenProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    use windows_sys::Win32::System::WindowsProgramming::{
        QueryInterruptTime, QueryUnbiasedInterruptTime,
    };
    use windows_sys::core::BOOL;

    use super::Quit;

    /// 0: nothing yet. Otherwise the event's number plus one.
    static EVENT: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn leave(event: u32) -> BOOL {
        EVENT.store(event + 1, Ordering::SeqCst);
        if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
            // Windows ends the program when this returns, so leave time to save.
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
        1
    }

    /// From now on a request to end is only noted. The returned function says whether there was one.
    pub fn listen_for_quit() -> fn() -> Option<Quit> {
        // SAFETY: the handler only stores a number and sleeps, on a thread that Windows makes for it.
        unsafe { SetConsoleCtrlHandler(Some(leave), 1) };
        || match EVENT.load(Ordering::SeqCst).checked_sub(1) {
            None => None,
            Some(CTRL_C_EVENT | CTRL_BREAK_EVENT) => Some(Quit::Terminal),
            Some(_) => Some(Quit::Session),
        }
    }

    /// The command gets a group of its own and no window.
    pub fn group(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }

    /// Ends a process and what it started. Programs without a window cannot be asked politely here.
    pub fn end_group(pid: u32, _now: bool) {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    /// When a running process began, as text. A number that was given to another process since has another time.
    pub fn started(pid: u32) -> Option<String> {
        // SAFETY: the handle is checked, used only here and closed. The times are plain numbers that the call fills in.
        unsafe {
            let p = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            );
            if p.is_null() {
                return None;
            }
            let mut t: [FILETIME; 4] = std::mem::zeroed();
            let [made, ended, kernel, user] = &mut t;
            let ok = GetProcessTimes(p, made, ended, kernel, user) != 0
                && WaitForSingleObject(p, 0) == WAIT_TIMEOUT;
            CloseHandle(p);
            ok.then(|| format!("{}-{}", t[0].dwHighDateTime, t[0].dwLowDateTime))
        }
    }

    /// A user's own folders are closed to other users on Windows, so there is nothing to add.
    pub fn private(how: &mut OpenOptions) -> &mut OpenOptions {
        how
    }

    pub fn link(to: &Path, at: &Path) -> io::Result<()> {
        let whole = at.parent().map_or_else(|| to.to_path_buf(), |p| p.join(to));
        if whole.is_dir() {
            std::os::windows::fs::symlink_dir(to, at)
        } else {
            std::os::windows::fs::symlink_file(to, at)
        }
    }

    pub fn may_run(file: &Path) -> bool {
        file.is_file()
    }

    /// Windows cannot put one program in another's place, so the new one starts beside it and this one ends.
    pub fn replace(cmd: &mut Command) -> io::Result<()> {
        cmd.spawn().map(drop)
    }

    /// Seconds on a clock that stands still while the computer sleeps. Only differences mean something.
    pub fn awake() -> f64 {
        let mut t = 0u64;
        // SAFETY: the call only writes one number, to a place that is ours.
        unsafe { QueryUnbiasedInterruptTime(&raw mut t) };
        t as f64 / 1e7 // it counts in units of 100 ns
    }

    /// When the computer last started, if the system says so.
    pub fn booted() -> Option<SystemTime> {
        let mut t = 0u64;
        // SAFETY: the call only writes one number, to a place that is ours.
        unsafe { QueryInterruptTime(&raw mut t) };
        // Units of 100 ns since the start, time asleep included.
        SystemTime::now().checked_sub(Duration::from_micros(t / 10))
    }

    pub fn free_disk(dir: &Path) -> Option<u64> {
        let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0;
        // SAFETY: the path ends with a zero, and the call writes one number.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                path.as_ptr(),
                &raw mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    #[test]
    fn a_process_is_known_by_its_number_and_its_start() {
        let me = std::process::id();
        let since = started(me).unwrap();
        assert!(alive(me, Some(&since)) && alive(me, None));
        assert!(
            !alive(me, Some("another time")),
            "the number was given out again"
        );
        assert!(started(0).is_none());
    }

    #[test]
    fn a_rule_means_the_names_it_is_given() {
        let rule = |x: &str| rule_path(Path::new(x));
        assert_eq!(rule("/a/app/[id]/.env.local"), r"/a/app/\[id\]/.env.local");
        assert_eq!(rule("/a/*?!"), r"/a/\*\?\!");
        assert_eq!(rule("/a b/(c)/.env"), "/a b/(c)/.env");
        #[cfg(unix)]
        assert_eq!(rule(r"/a\b"), r"/a\\b");
    }

    #[test]
    fn an_unknown_program_is_named() {
        assert_eq!(
            how_to_install("shellcheck"),
            "Install shellcheck, or take it out of \"needs\" in the project file."
        );
    }

    #[test]
    fn a_copied_folder_keeps_links_and_times() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        fs::create_dir_all(a.join("in")).unwrap();
        fs::write(a.join("in/x"), "1").unwrap();
        link(Path::new("in/x"), &a.join("l")).unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let file = OpenOptions::new()
            .append(true)
            .open(a.join("in/x"))
            .unwrap();
        file.set_modified(old).unwrap();
        copy_tree(&a, &b).unwrap();
        assert_eq!(fs::read_link(b.join("l")).unwrap(), Path::new("in/x"));
        assert_eq!(
            fs::metadata(b.join("in/x")).unwrap().modified().unwrap(),
            old
        );
    }

    #[test]
    fn the_clock_for_time_awake_moves_on() {
        let before = awake();
        std::thread::sleep(Duration::from_millis(200));
        let passed = awake() - before;
        assert!((0.19..5.0).contains(&passed), "{passed} seconds");
    }

    #[test]
    fn the_last_start_of_the_computer_is_known() {
        let (first, second) = (booted().unwrap(), booted().unwrap());
        assert!(first < SystemTime::now());
        let apart = second
            .duration_since(first)
            .unwrap_or_else(|e| e.duration());
        assert!(apart < Duration::from_secs(5), "{apart:?}");
    }

    #[test]
    fn the_disk_and_the_shell_answer() {
        assert!(free_disk(&std::env::temp_dir()).is_some_and(|x| x > 0));
        assert_eq!(
            said(shell("echo a b"), Duration::from_secs(9)).unwrap(),
            "a b"
        );
        assert!(which("git").is_some() && which("no-such-program").is_none());
    }

    #[test]
    fn a_file_is_waited_for_until_it_is_on_the_disk() {
        use std::io::Write;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"x").unwrap();
        on_disk(&file).unwrap();
    }

    #[test]
    fn a_disk_that_cannot_confirm_is_no_error() {
        for n in CANNOT_CONFIRM {
            assert!(cannot_confirm(&io::Error::from_raw_os_error(n)), "{n}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_disk_fault_and_a_full_disk_stay_errors() {
        for n in [libc::EIO, libc::ENOSPC] {
            assert!(!cannot_confirm(&io::Error::from_raw_os_error(n)), "{n}");
        }
    }
}
