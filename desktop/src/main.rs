//! Midas as an app. The agents and the page belong to the `midas` program, which goes on when this window closes.
mod menu;
mod program;
mod window;

fn main() -> tauri::Result<()> {
    tauri::Builder::default()
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .invoke_handler(tauri::generate_handler![window::connect])
        .menu(menu::build)
        .on_menu_event(|app, event| menu::chosen(app, event.id().as_ref()))
        .setup(|app| Ok(window::open(app.handle())?))
        .run(tauri::generate_context!())
}
