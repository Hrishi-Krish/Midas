//! The window: its look, what may be shown in it, and how it finds the page.
use tauri::webview::{DownloadEvent, NewWindowResponse, PageLoadEvent};
use tauri::{
    AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

use crate::program;

const MAIN: &str = "main";

/// Tells the page that it is inside the app, before any of it is drawn.
const SHELL: &str = if cfg!(target_os = "macos") {
    "document.documentElement.dataset.shell='mac'"
} else {
    "document.documentElement.dataset.shell='app'"
};

/// The page that is shown until Midas answers, and when it does not.
fn is_start_page(url: &Url) -> bool {
    url.scheme() == "tauri" || url.host_str() == Some("tauri.localhost")
}

/// Everything else belongs in the user's own browser.
fn stays_here(url: &Url) -> bool {
    is_start_page(url) || program::is_page(url) || matches!(url.scheme(), "about" | "blob")
}

fn open_outside(url: &Url) {
    // Only web pages: another kind of link could start a program.
    if matches!(url.scheme(), "http" | "https")
        && let Err(e) = open::that_detached(url.as_str())
    {
        eprintln!("The browser could not be opened: {e}");
    }
}

/// The page's title starts with how many things need the user: "(3) Midas".
fn waiting(title: &str) -> Option<i64> {
    let (count, _) = title.strip_prefix('(')?.split_once(')')?;
    count.parse().ok()
}

/// In fullscreen the window's buttons are gone, so the page need not leave room for them.
fn tell_fullscreen(window: &WebviewWindow) {
    let full = window.is_fullscreen().unwrap_or_default();
    run(
        window,
        &format!("document.documentElement.toggleAttribute('data-full',{full})"),
    );
}

fn run(window: &WebviewWindow, script: &str) {
    if let Err(e) = window.eval(script) {
        eprintln!("The page could not be told something: {e}");
    }
}

/// Runs a line of script in the page, if the window is there.
pub fn tell(app: &AppHandle, script: &str) {
    if let Some(window) = app.get_webview_window(MAIN) {
        run(&window, script);
    }
}

pub fn open(app: &AppHandle) -> tauri::Result<()> {
    let window = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::default())
        .title("Midas")
        .inner_size(1500.0, 950.0)
        // narrower than this, the sidebar is too small for the window's buttons
        .min_inner_size(980.0, 620.0)
        .initialization_script(SHELL)
        .on_navigation(|url| {
            let here = stays_here(url);
            if !here {
                open_outside(url);
            }
            here
        })
        .on_new_window(|url, _| {
            open_outside(&url);
            NewWindowResponse::Deny
        })
        .on_download(|webview, event| {
            if let DownloadEvent::Requested { destination, .. } = event
                && let (Ok(folder), Some(name)) =
                    (webview.path().download_dir(), destination.file_name())
            {
                *destination = folder.join(name);
            }
            true
        })
        .on_document_title_changed(|window, title| {
            // The number on the Dock icon. Not every system has one.
            let _ = window.set_badge_count(waiting(&title));
        })
        .on_page_load(|window, page| {
            if page.event() == PageLoadEvent::Finished {
                tell_fullscreen(&window);
            }
        });
    #[cfg(target_os = "macos")]
    let window = {
        use tauri::utils::config::WindowEffectsConfig;
        use tauri::window::{Effect, EffectState};
        window
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .traffic_light_position(tauri::LogicalPosition::new(18.0, 22.0))
            .transparent(true)
            .effects(WindowEffectsConfig {
                effects: vec![Effect::Sidebar],
                state: Some(EffectState::FollowsWindowActiveState),
                radius: None,
                color: None,
            })
    };
    let window = window.build()?;
    let me = window.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Resized(_)) {
            tell_fullscreen(&me);
        }
    });
    Ok(())
}

/// Called by the start page: brings up Midas's page, or says why it cannot.
#[tauri::command(async)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri hands a command its window by value"
)]
pub fn connect(window: WebviewWindow) -> Result<(), String> {
    let url = program::start()?;
    window.navigate(url).map_err(|e| e.to_string())
}

/// Loads the page again, and starts Midas again if it was closed.
pub fn reload(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN) else {
        return;
    };
    std::thread::spawn(move || {
        let done = match program::start() {
            // going to the address it is at already would do nothing
            Ok(url) if window.url().is_ok_and(|at| at == url) => window.reload(),
            Ok(url) => window.navigate(url),
            // the start page tries once more, and shows what is wrong
            Err(_) => Url::parse("tauri://localhost")
                .map_err(tauri::Error::InvalidUrl)
                .and_then(|url| window.navigate(url)),
        };
        if let Err(e) = done {
            eprintln!("The page could not be loaded again: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stays(url: &str) -> bool {
        Url::parse(url).is_ok_and(|url| stays_here(&url))
    }

    #[test]
    fn the_page_and_the_start_page_stay_in_the_window() {
        assert!(stays("http://localhost:8800/#key"));
        assert!(stays("tauri://localhost/index.html"));
    }

    #[test]
    fn other_sites_leave_the_window() {
        assert!(!stays("https://github.com/x/y/pull/1"));
        assert!(!stays("http://localhost.example.com/"));
        assert!(!stays("file:///etc/passwd"));
    }

    #[test]
    fn reads_the_number_from_the_title() {
        assert_eq!(waiting("(12) Midas"), Some(12));
        assert_eq!(waiting("Midas"), None);
        assert_eq!(waiting("(x) Midas"), None);
    }
}
