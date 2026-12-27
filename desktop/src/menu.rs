//! The menu bar. The page's own functions do the work, so a menu item and its button never differ.
use tauri::menu::{Menu, MenuItem, SubmenuBuilder};
use tauri::{AppHandle, Wry};

use crate::window;

/// Name, shortcut, and what to run in the page.
type Item = (&'static str, &'static str, &'static str);

const APPEARANCE: Item = ("Appearance…", "CmdOrCtrl+,", "looks()");
const FILE: [Item; 2] = [
    ("Add a Task…", "CmdOrCtrl+N", "S&&addTask()"),
    (
        "Find a Task",
        "CmdOrCtrl+F",
        "tab('tasks');$('find').focus()",
    ),
];
const PAGES: [Item; 8] = [
    ("Dashboard", "CmdOrCtrl+1", "tab('dash')"),
    ("Tasks", "CmdOrCtrl+2", "tab('tasks')"),
    ("Usage", "CmdOrCtrl+3", "tab('usage')"),
    ("Services", "CmdOrCtrl+4", "tab('services')"),
    ("Events", "CmdOrCtrl+5", "tab('events')"),
    ("Help", "CmdOrCtrl+6", "tab('help')"),
    ("Settings", "CmdOrCtrl+7", "tab('settings')"),
    ("Skills", "CmdOrCtrl+8", "tab('skills')"),
];
const RELOAD: &str = "reload";

/// An item's id is the script it runs.
fn item(app: &AppHandle, (name, keys, script): Item) -> tauri::Result<MenuItem<Wry>> {
    MenuItem::with_id(app, script, name, true, Some(keys))
}

pub fn build(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let midas = SubmenuBuilder::new(app, "Midas")
        .about(None)
        .separator()
        .item(&item(app, APPEARANCE)?)
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .quit()
        .build()?;
    let mut file = SubmenuBuilder::new(app, "File");
    for x in FILE {
        file = file.item(&item(app, x)?);
    }
    let file = file.separator().close_window().build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;
    let mut view = SubmenuBuilder::new(app, "View");
    for x in PAGES {
        view = view.item(&item(app, x)?);
    }
    let view = view
        .separator()
        .item(&item(app, ("Reload", "CmdOrCtrl+R", RELOAD))?)
        .separator()
        .fullscreen()
        .build()?;
    let windows = SubmenuBuilder::new(app, "Window")
        .minimize()
        .maximize()
        .build()?;
    Menu::with_items(app, &[&midas, &file, &edit, &view, &windows])
}

pub fn chosen(app: &AppHandle, id: &str) {
    if id == RELOAD {
        window::reload(app);
    } else if FILE
        .iter()
        .chain(&PAGES)
        .chain([&APPEARANCE])
        .any(|x| x.2 == id)
    {
        // the start page has none of these functions, and an open dialog comes first
        window::tell(
            app,
            &format!("if(typeof tab==='function'&&!$('dlg').open){{{id}}}"),
        );
    }
}
