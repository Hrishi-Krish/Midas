#!/usr/bin/env python3
"""Midas: opens the control page as its own window, starting the program first if it is not running.
Building does not begin until you press Start building.    Add it to the app menu: python3 app.py --install"""
import fcntl, os, pwd, shutil, subprocess, sys, time, urllib.request
from pathlib import Path

import envs

HERE = Path(__file__).resolve().parent
NAME = "Midas"
# The files called mimir-dev-menu keep the app's first name, so that a program that is already running is still found.
URL_FILE = Path(os.environ.get("MIMIR_DEV_MENU_URL") or Path(os.environ.get("XDG_RUNTIME_DIR") or HERE) / "mimir-dev-menu.url")


def running():
    """The page's address if the program answers, else None."""
    try:
        url = URL_FILE.read_text().strip()
        base, token = url.split("#")
        urllib.request.urlopen(urllib.request.Request(base + "state", headers={"X-Token": token}), timeout=5).close()
        return url
    except (OSError, ValueError):
        return None


def user_path():
    """Apps opened from the desktop miss what the shell sets up (claude, node, uvx), so ask the shell."""
    try:
        sh = os.environ.get("SHELL") or pwd.getpwuid(os.getuid()).pw_shell
        out = subprocess.run([sh, "-ic", 'printf "\\n@@%s@@\\n" "$PATH"'], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                             stderr=subprocess.DEVNULL, text=True, timeout=15, start_new_session=True).stdout
        return out.split("@@")[1]
    except (OSError, IndexError, subprocess.TimeoutExpired):
        return f"{Path.home()}/.local/bin:{os.environ.get('PATH', '/usr/bin:/bin')}"


def tell(text):
    print(text)
    if shutil.which("notify-send"):
        subprocess.run(["notify-send", NAME, text], check=False)


def install():
    d = Path.home() / ".local/share/applications/midas.desktop"
    d.parent.mkdir(parents=True, exist_ok=True)
    old = d.with_name("mimir-dev-menu.desktop")  # its entry under the first name
    if old.exists() and str(HERE / "app.py") in old.read_text():
        old.unlink()
    d.write_text(f"""[Desktop Entry]
Type=Application
Name={NAME}
Comment=Run Mimir, manage tasks and the agents that build them
Exec=/usr/bin/python3 "{HERE / 'app.py'}"
Icon={HERE / 'midas.png'}
Terminal=false
Categories=Development;
Keywords=mimir;autobuild;agents;
StartupWMClass=chrome-localhost__-Default
""")
    subprocess.run(["update-desktop-database", str(d.parent)], check=False, stderr=subprocess.DEVNULL) if shutil.which("update-desktop-database") else None
    print(f"Added {NAME} to the app menu: {d}")


def main():
    if "--install" in sys.argv:
        return install()
    url = running()
    if not url:
        with open(envs.DATA / ".lock", "a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError:
                return tell("An older copy of the program is still running. Press Stop on its page (or Ctrl+C in its terminal), then open this again.")
        log = HERE / "app.log"
        with open(log, "w") as out:
            subprocess.Popen([sys.executable, str(HERE / "run.py"), "--idle", "--no-open"], cwd=HERE, stdin=subprocess.DEVNULL, stdout=out,
                             stderr=subprocess.STDOUT, start_new_session=True, env={**os.environ, "PATH": user_path()})
        end = time.time() + 20
        while not (url := running()):
            if time.time() > end:
                return tell(f"The program did not start. See {log}")
            time.sleep(0.3)
    if "--no-window" in sys.argv:
        return print(url)
    chrome = shutil.which("google-chrome") or shutil.which("chromium")
    # Its own profile, so it is a separate app and not a tab of your browser.
    cmd = [chrome, f"--app={url}", f"--user-data-dir={Path.home() / '.local/share/mimir-dev-menu'}", "--window-size=1500,950",
           "--no-first-run", "--no-default-browser-check"] if chrome else ["xdg-open", url]
    subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)


if __name__ == "__main__":
    main()
