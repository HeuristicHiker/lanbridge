//! The lanbridge desktop app: one ordinary user process.
//!
//! Nothing here registers a service, a login item or anything else that
//! outlives the process. Closing the window ends the event loop, which shuts
//! the network service down and exits.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use lb_input::permissions::{self, Permission, Permissions};
use lb_net::{Net, Options, Snapshot};
use tauri::{Emitter, Manager, RunEvent, State};

/// The network service, or why it could not start. The window opens either
/// way so a startup failure is shown instead of the app silently not appearing.
struct App(Result<Net, String>);

impl App {
    fn net(&self) -> Result<&Net, String> {
        self.0.as_ref().map_err(Clone::clone)
    }
}

#[tauri::command]
fn get_state(app: State<'_, App>) -> Result<Snapshot, String> {
    Ok(app.net()?.snapshot())
}

#[tauri::command]
fn start_pairing(app: State<'_, App>) -> Result<(), String> {
    app.net()?.start_pairing();
    Ok(())
}

#[tauri::command]
fn cancel_pairing(app: State<'_, App>) -> Result<(), String> {
    app.net()?.cancel_pairing();
    Ok(())
}

#[tauri::command]
async fn pair_with(app: State<'_, App>, target: String, code: String) -> Result<(), String> {
    app.net()?.pair_with(&target, &code).await.map_err(|e| e.to_string())
}

#[tauri::command]
fn unpair(app: State<'_, App>, id: String) -> Result<(), String> {
    app.net()?.unpair(&id);
    Ok(())
}

#[tauri::command]
async fn connect_to(app: State<'_, App>, address: String) -> Result<(), String> {
    app.net()?.connect_to(&address).await.map_err(|e| e.to_string())
}

#[tauri::command]
fn set_role(app: State<'_, App>, id: String, local_controls: bool) -> Result<(), String> {
    app.net()?.set_role(&id, local_controls);
    Ok(())
}

#[tauri::command]
fn permissions() -> Permissions {
    permissions::check()
}

#[tauri::command]
fn request_permission(permission: Permission) {
    permissions::request(permission);
}

#[tauri::command]
fn open_permission_settings(permission: Permission) {
    permissions::open_settings(permission);
}

fn main() {
    let mut builder = tauri::Builder::default();

    // A second launch focuses the running window instead of starting another
    // copy. Skipped when a test instance is pointed at its own settings folder.
    if std::env::var_os("LANBRIDGE_CONFIG_DIR").is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }));
    }

    let app = builder
        .setup(|app| {
            let started = tauri::async_runtime::block_on(Net::start(Options {
                dir: lb_net::default_dir(),
                build: env!("LANBRIDGE_BUILD").into(),
                discovery: true,
            }));
            if let Ok(net) = &started {
                let mut changes = net.subscribe();
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    while changes.changed().await.is_ok() {
                        let snapshot = changes.borrow_and_update().clone();
                        let _ = handle.emit("state", snapshot);
                    }
                });
            }
            app.manage(App(started.map_err(|e| e.to_string())));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            start_pairing,
            cancel_pairing,
            pair_with,
            unpair,
            connect_to,
            set_role,
            permissions,
            request_permission,
            open_permission_settings,
        ])
        .build(tauri::generate_context!())
        .expect("failed to start the app");

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            if let Some(Ok(net)) = handle.try_state::<App>().map(|app| app.0.clone()) {
                tauri::async_runtime::block_on(net.shutdown());
            }
        }
    });
}
