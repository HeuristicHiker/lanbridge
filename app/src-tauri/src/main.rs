//! The lanbridge desktop app: one ordinary user process.
//!
//! Nothing here registers a service, a login item or anything else that
//! outlives the process. Closing the window ends the event loop, which shuts
//! the network service down and exits.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use lb_input::permissions::{self, Permission};
use lb_core::{update, Core};
use lb_net::{InstanceLock, Net, Snapshot};
use lb_proto::Edge;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};

/// The running core, or why it could not start. The window opens either way
/// so a startup failure is shown instead of the app silently not appearing.
struct App(Result<Core, String>);

impl App {
    fn net(&self) -> Result<&Net, String> {
        self.0.as_ref().map(Core::net).map_err(Clone::clone)
    }
}

/// The single-instance lock, held for as long as the app runs. It is here
/// rather than in `main` so that an update can let go of it early, for the
/// new copy to take.
struct Lock(std::sync::Mutex<Option<InstanceLock>>);

/// Set when this copy found another already running from the same settings
/// folder. It then starts nothing of its own and only asks the user which
/// of the two to keep.
struct Second(Option<std::path::PathBuf>);

/// The core writes its own JSON; this only re-reads it into the form the
/// window bridge takes.
fn to_value(snapshot: &Snapshot) -> Value {
    serde_json::from_str(&snapshot.to_json()).unwrap_or(Value::Null)
}

#[tauri::command]
fn get_state(app: State<'_, App>) -> Result<Value, String> {
    Ok(to_value(&app.net()?.snapshot()))
}

/// What kind of launch this is, asked by the window before anything else.
#[tauri::command]
fn startup(second: State<'_, Second>) -> Value {
    json!({ "alreadyRunning": second.0.is_some() })
}

/// The user chose the copy that was already running: bring it forward and
/// close this one.
#[tauri::command]
fn use_running(handle: AppHandle, second: State<'_, Second>) {
    if let Some(dir) = &second.0 {
        lb_net::activate_running(dir);
    }
    handle.exit(0);
}

/// The user chose this copy: ask the other to quit, wait until it has, and
/// start afresh.
#[tauri::command]
async fn replace_running(handle: AppHandle, second: State<'_, Second>) -> Result<(), String> {
    let Some(dir) = second.0.clone() else { return Ok(()) };
    tauri::async_runtime::spawn_blocking(move || {
        lb_net::quit_running(&dir);
        // It has gone once the lock it held can be taken. The lock taken
        // here is let go again at once, for the fresh start below.
        for _ in 0..40 {
            if matches!(InstanceLock::acquire(&dir), Ok(Some(_))) {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        Err("The other copy did not close. Close it yourself, then open LanBridge again.".to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe)
        .spawn()
        .map_err(|e| format!("The other copy has closed, but this one could not restart ({e}). Open LanBridge again."))?;
    handle.exit(0);
    Ok(())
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

/// Pairing and connecting wait on the network, so they run off the UI thread.
async fn off_ui_thread<T: Send + 'static>(work: impl FnOnce() -> Result<T, lb_net::NetError> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pair_with(app: State<'_, App>, target: String, code: String) -> Result<(), String> {
    let net = app.net()?.clone();
    off_ui_thread(move || net.pair_with(&target, &code)).await
}

#[tauri::command]
async fn connect_to(app: State<'_, App>, address: String) -> Result<(), String> {
    let net = app.net()?.clone();
    off_ui_thread(move || net.connect_to(&address)).await
}

/// Unpairs both machines at once. Each still remembers the other.
#[tauri::command]
fn unpair(app: State<'_, App>, id: String) -> Result<(), String> {
    app.net()?.unpair(&id);
    Ok(())
}

/// Pairs again with a remembered device, with no code.
#[tauri::command]
fn pair_again(app: State<'_, App>, id: String) -> Result<(), String> {
    app.net()?.pair_again(&id);
    Ok(())
}

/// Deletes a remembered device's key.
#[tauri::command]
fn forget(app: State<'_, App>, id: String) -> Result<(), String> {
    app.net()?.forget(&id);
    Ok(())
}

#[tauri::command]
fn set_role(app: State<'_, App>, id: String, local_controls: bool) -> Result<(), String> {
    app.net()?.set_role(&id, local_controls);
    Ok(())
}

#[tauri::command]
fn set_layout(app: State<'_, App>, id: String, peer_edge: String) -> Result<(), String> {
    let edge = Edge::parse(&peer_edge).ok_or("unknown edge")?;
    app.net()?.set_layout(&id, edge);
    Ok(())
}

#[tauri::command]
fn set_check_updates(app: State<'_, App>, on: bool) -> Result<(), String> {
    app.net()?.set_check_updates(on);
    Ok(())
}

/// Asks the project's release which build it holds. This, `download_update`
/// and `install_update` are the only things in the app that use the internet.
#[tauri::command]
async fn check_update() -> Result<Value, String> {
    let info = tauri::async_runtime::spawn_blocking(|| update::check(env!("LANBRIDGE_BUILD")))
        .await
        .map_err(|e| e.to_string())??;
    Ok(json!({ "current": info.current, "latest": info.latest, "available": info.available }))
}

/// Saves the newest build to the Downloads folder. It is not opened or run.
#[tauri::command]
async fn download_update() -> Result<String, String> {
    let path = tauri::async_runtime::spawn_blocking(update::download).await.map_err(|e| e.to_string())??;
    Ok(path.to_string_lossy().into_owned())
}

/// Replaces this copy of the app with the newest build, opens that, and
/// quits. If anything fails before the swap, this copy carries on untouched.
///
/// Once the new build is in place, every device is unpaired before this
/// copy closes: both machines are told, so the new copy starts with nothing
/// connected and nothing can take the keyboard and mouse until the user
/// pairs again. The devices stay remembered, so that is one click.
#[tauri::command]
async fn install_update(handle: AppHandle) -> Result<(), String> {
    let installed = tauri::async_runtime::spawn_blocking(update::install).await.map_err(|e| e.to_string())??;
    // The new copy needs this one's network port and single-instance lock,
    // so both are given up before it is opened.
    let closing = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(app) = closing.try_state::<App>() {
            if let Ok(core) = &app.0 {
                core.net().unpair_all();
                core.shutdown();
            }
        }
        if let Some(lock) = closing.try_state::<Lock>() {
            lock.0.lock().unwrap().take();
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    installed.relaunch()?;
    handle.exit(0);
    Ok(())
}

#[tauri::command]
fn show_download(path: String) {
    update::reveal(std::path::Path::new(&path));
}

#[tauri::command]
fn permissions() -> Value {
    let p = permissions::check();
    json!({ "required": p.required, "accessibility": p.accessibility, "inputMonitoring": p.input_monitoring })
}

/// Whether the app is running as administrator: true or false on Windows,
/// null elsewhere.
#[tauri::command]
fn privileges() -> Value {
    json!({ "elevated": permissions::elevated() })
}

/// Whether Windows is drawing no pointer on this machine because it has no
/// mouse. Always false on a Mac.
#[tauri::command]
fn pointer() -> Value {
    json!({ "notDrawn": lb_input::pointer_not_drawn() })
}

#[tauri::command]
fn request_permission(permission: String) {
    if let Some(permission) = Permission::from_name(&permission) {
        permissions::request(permission);
    }
}

#[tauri::command]
fn open_permission_settings(permission: String) {
    if let Some(permission) = Permission::from_name(&permission) {
        permissions::open_settings(permission);
    }
}

fn show_window(handle: &AppHandle) {
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn main() {
    let dir = lb_net::default_dir();

    // One copy per settings folder. A second launch starts nothing of its
    // own: its window says another copy is running and asks which to keep.
    // If the lock cannot even be tried, carry on: the window will report
    // whatever is wrong with the folder.
    let (lock, second) = match InstanceLock::acquire(&dir) {
        Ok(Some(lock)) => (Some(lock), None),
        Ok(None) => (None, Some(dir.clone())),
        Err(_) => (None, None),
    };

    // If this copy was just put in place by an update, the previous one is
    // still beside it. It is deleted once it has finished closing.
    std::thread::spawn(update::clean_up_after_install);

    let app = tauri::Builder::default()
        .setup(move |app| {
            app.manage(Lock(std::sync::Mutex::new(lock)));
            if second.is_some() {
                app.manage(Second(second));
                app.manage(App(Err("Another copy of LanBridge is already running.".into())));
                return Ok(());
            }
            app.manage(Second(None));
            let handle = app.handle().clone();
            let started = Core::start(
                dir,
                env!("LANBRIDGE_BUILD").into(),
                Some(Box::new(move || show_window(&handle))),
            );
            if let Ok(core) = &started {
                // A later launch may ask this copy to make way for it.
                // Quitting then runs the same way as closing the window.
                let handle = app.handle().clone();
                core.net().on_quit_request(Box::new(move || handle.exit(0)));
                let changes = core.net().subscribe();
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    for snapshot in changes {
                        let _ = handle.emit("state", to_value(&snapshot));
                    }
                });
            }
            app.manage(App(started.map_err(|e| e.to_string())));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            startup,
            use_running,
            replace_running,
            get_state,
            start_pairing,
            cancel_pairing,
            pair_with,
            unpair,
            pair_again,
            forget,
            connect_to,
            set_role,
            set_layout,
            set_check_updates,
            check_update,
            download_update,
            install_update,
            show_download,
            permissions,
            privileges,
            pointer,
            request_permission,
            open_permission_settings,
        ])
        .build(tauri::generate_context!())
        .expect("failed to start the app");

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            // First, without waiting on anything: whatever else happens,
            // the keyboard and mouse are this machine's again.
            lb_input::emergency_release();
            // Then a limit on the orderly shutdown below. Quitting must
            // leave no process behind, even if something in it is stuck.
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_secs(3));
                std::process::exit(0);
            });
            if let Some(app) = handle.try_state::<App>() {
                if let Ok(core) = &app.0 {
                    // Quitting unpairs, on both machines: the other one is
                    // told, so it stops trying to reach this one, and the
                    // next time the app opens nothing connects until
                    // someone chooses Pair. The devices stay remembered.
                    core.net().unpair_all();
                    // Hands back any captured input and removes every hook
                    // before the process ends.
                    core.shutdown();
                }
            }
        }
    });
}
