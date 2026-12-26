//! Finds the `midas` program, starts it if needed, and learns the address of its page.
use std::path::PathBuf;
use std::process::Command;

use tauri::Url;

/// Names another `midas` to use, for working on this app without bundling it.
const OTHER: &str = "MIDAS_PROGRAM";

/// Tells `midas` which folder has its settings.
const HOME: &str = "MIDAS_HOME";

/// The one inside the app, beside this program.
fn midas() -> Result<PathBuf, String> {
    if let Some(other) = std::env::var_os(OTHER) {
        return Ok(other.into());
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let file = me.with_file_name(format!("midas{}", std::env::consts::EXE_SUFFIX));
    if file.is_file() {
        Ok(file)
    } else {
        Err(format!(
            "The midas program is missing from the app. It should be at {}.",
            file.display()
        ))
    }
}

/// Where Midas keeps the user's settings. Without this it would take those of a source folder that the app is in.
fn home() -> Option<PathBuf> {
    if let Some(set) = std::env::var_os(HOME) {
        return Some(set.into());
    }
    if cfg!(target_os = "macos") {
        std::env::home_dir().map(|x| x.join("Library/Application Support/Midas"))
    } else {
        None
    }
}

/// The page's address in what `midas app --no-window` printed.
fn address(said: &str) -> Option<Url> {
    said.lines()
        .filter_map(|line| Url::parse(line.trim()).ok())
        .find(|url| is_page(url) && url.fragment().is_some_and(|key| !key.is_empty()))
}

/// Whether this address is served by a program on this computer, as Midas's page is.
pub fn is_page(url: &Url) -> bool {
    url.scheme() == "http" && url.host_str() == Some("localhost")
}

/// Starts Midas unless it is running. Takes some seconds at worst, so never call it on the main thread.
pub fn start() -> Result<Url, String> {
    let mut midas = Command::new(midas()?);
    if let Some(home) = home() {
        midas.env(HOME, home);
    }
    let out = midas
        .args(["app", "--no-window"])
        // an app has no folder of its own to be in, so the project comes from the settings
        .current_dir(if cfg!(windows) { "C:\\" } else { "/" })
        .output()
        .map_err(|e| format!("The midas program could not be started: {e}"))?;
    let said = String::from_utf8_lossy(&out.stdout);
    address(&said).ok_or_else(|| {
        let why = format!("{said}\n{}", String::from_utf8_lossy(&out.stderr));
        match why.trim() {
            "" => "Midas did not start, and did not say why.".into(),
            why => why.into(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_address_among_other_lines() {
        let url = address("Added something\nhttp://localhost:8800/#key\n");
        assert_eq!(
            url.map(String::from).as_deref(),
            Some("http://localhost:8800/#key")
        );
    }

    #[test]
    fn an_address_without_its_key_is_of_no_use() {
        assert_eq!(
            address("http://localhost:8800/\nhttp://localhost:8800/#"),
            None
        );
    }

    #[test]
    fn an_address_elsewhere_is_never_the_page() {
        for line in [
            "http://localhost.example.com/#key",
            "https://example.com/#key",
            "http://localhost@example.com/#key",
        ] {
            assert_eq!(address(line), None, "{line}");
        }
    }

    #[test]
    fn an_error_has_no_address() {
        assert_eq!(address("The program did not start. See /tmp/app.log"), None);
    }
}
