#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use socs::{ipc::{self, Command}, library, settings::Settings};
use std::sync::{Mutex, mpsc::{self, Receiver}};
use tauri::{Manager, State, WindowEvent, ipc::Response, menu::{Menu, MenuItem}, tray::TrayIconBuilder};

#[cfg(target_os = "linux")]
mod launcher;

#[derive(Default)]
struct Player(Mutex<Option<(u64, Receiver<Result<Vec<u8>, String>>)>>);

async fn worker<T: Send + 'static>(
    operation: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(operation).await.map_err(|error| error.to_string())?
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
async fn recorder(command: Command) -> Result<serde_json::Value, String> {
    worker(move || {
        if matches!(&command, Command::Start | Command::UpdateSettings(_)) {
            ipc::launch()?;
        }
        ipc::request(command)
    }).await
}

#[tauri::command]
async fn initial_settings() -> Result<Settings, String> { worker(Settings::load).await }

#[tauri::command]
async fn launch_engine(_app: tauri::AppHandle) -> Result<(), String> {
    worker(move || {
        #[cfg(target_os = "linux")]
        let migration = (|| launcher::migrate(&_app.path().data_dir()?, &std::env::current_exe()?))();
        ipc::launch()?;
        #[cfg(target_os = "linux")]
        migration?;
        Ok(())
    }).await
}

#[tauri::command]
async fn launcher_installed(app: tauri::AppHandle) -> Result<Option<bool>, String> {
    #[cfg(target_os = "linux")]
    return worker(move || Ok(Some(launcher::installed(&app.path().data_dir()?)?))).await;
    #[cfg(not(target_os = "linux"))]
    {
        let _ = app;
        Ok(None)
    }
}

#[tauri::command]
async fn set_launcher_installed(app: tauri::AppHandle, enabled: bool) -> Result<bool, String> {
    #[cfg(target_os = "linux")]
    return worker(move || {
        let installed = launcher::set_installed(&app.path().data_dir()?, &std::env::current_exe()?, enabled)?;
        if installed {
            let _ = ipc::request(Command::RetryShortcut);
        }
        Ok(installed)
    }).await;
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (app, enabled);
        Err("Application menu shortcuts are available on Linux".into())
    }
}

#[tauri::command]
async fn clips() -> Result<Vec<library::Clip>, String> {
    worker(|| library::clips(&Settings::load()?.clips)).await
}

#[tauri::command]
async fn thumbnail(name: String) -> Result<Response, String> {
    worker(move || {
        let path = library::resolve(&Settings::load()?.clips, &name)?;
        Ok(Response::new(library::thumbnail(&path)?))
    }).await
}

#[tauri::command]
fn play(name: String, start_ms: u32, width: u32, id: u64, player: State<'_, Player>) -> Result<(), String> {
    let source = Settings::load().and_then(|settings| library::resolve(&settings.clips, &name))
        .map_err(|error| format!("{error:#}"))?;
    let (sender, receiver) = mpsc::sync_channel(5);
    *player.0.lock().unwrap() = Some((id, receiver));
    std::thread::spawn(move || {
        if let Err(error) = library::decode(&source, start_ms, width, true,
            |sample| sender.send(Ok(sample.to_bytes())).is_ok())
        {
            let _ = sender.send(Err(format!("{error:#}")));
        }
    });
    Ok(())
}

#[tauri::command]
fn next_sample(id: u64, player: State<'_, Player>) -> Result<Response, String> {
    let mut active = player.0.lock().unwrap();
    let Some((current, receiver)) = &*active else { return Ok(Response::new(vec![0u8])); };
    if *current != id { return Ok(Response::new(vec![0u8])); }
    match receiver.try_recv() {
        Ok(sample) => sample.map(Response::new),
        Err(mpsc::TryRecvError::Empty) => Ok(Response::new(Vec::<u8>::new())),
        Err(mpsc::TryRecvError::Disconnected) => {
            *active = None;
            Ok(Response::new(vec![0u8]))
        }
    }
}

#[tauri::command]
fn close_player(id: Option<u64>, player: State<'_, Player>) {
    let mut active = player.0.lock().unwrap();
    if id.is_none() || active.as_ref().is_some_and(|(current, _)| Some(*current) == id) { *active = None; }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Player::default())
        .invoke_handler(tauri::generate_handler![recorder, initial_settings, launch_engine, clips,
            thumbnail, play, next_sample, close_player, launcher_installed, set_launcher_installed])
        .setup(|app| {
            let open = MenuItem::with_id(app, "open", "Open SOCS", true, None::<&str>)?;
            let save = MenuItem::with_id(app, "save", "Save Replay", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit SOCS", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &save, &quit])?;
            let tray = TrayIconBuilder::new().menu(&menu).tooltip("SOCS")
                .icon(tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                    "save" => {
                        let app = app.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            let result = ipc::request(Command::Save);
                            let _ = tauri::Emitter::emit(&app, "tray-save", result.map_err(|error| error.to_string()));
                        });
                    }
                    "quit" => {
                        let app = app.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            let _ = ipc::request(Command::Quit);
                            app.exit(0);
                        });
                    }
                    _ => {}
                }).build(app)?;
            app.manage(tray);
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                close_player(None, window.state());
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("SOCS desktop could not start");
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_build_embeds_the_compiled_frontend() {
        let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        #[cfg(target_os = "linux")]
        assert_eq!(context.config().identifier, socs::LINUX_APP_ID);
        assert!(context.config().build.dev_url.is_none());
        let index = context.assets().get(&"/index.html".into()).expect("embedded index.html");
        let html = std::str::from_utf8(index.as_ref()).expect("UTF-8 index.html");
        let (_, script) = html.split_once("src=\"/assets/").expect("compiled frontend script");
        let (filename, _) = script.split_once('"').expect("script path");
        assert!(context.assets().get(&format!("/assets/{filename}").into()).is_some());
    }
}
