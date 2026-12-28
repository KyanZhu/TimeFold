use super::*;
use crate::{config, store::cas::CasStore, watcher::supervisor, AppState};
use std::sync::{Arc, OnceLock};
use tauri::{AppHandle, Manager, State};

#[derive(Serialize, Clone)]
pub struct Notice {
    selection: bool,
    source: PathBuf,
    target: PathBuf,
    pub(super) error: Option<String>,
}
impl Notice {
    pub(super) fn selection(plan: &Selection) -> Self {
        Self {
            selection: true,
            source: plan.source.path.clone(),
            target: plan.activation().path.clone(),
            error: None,
        }
    }
    pub(super) fn new(plan: Plan, error: Option<String>) -> Self {
        Self {
            selection: false,
            source: plan.source,
            target: plan.target,
            error,
        }
    }
}
type Response<T> = std::result::Result<T, String>;
#[derive(Default)]
pub struct Startup(OnceLock<Response<Option<Notice>>>);

#[tauri::command]
pub async fn storage_ready(state: State<'_, Startup>) -> Response<Option<Notice>> {
    loop {
        if let Some(result) = state.0.get() {
            return result.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

#[tauri::command]
pub fn storage_quit(app: AppHandle) {
    app.exit(0)
}

#[derive(Serialize)]
pub struct Location {
    path: PathBuf,
    default: bool,
}

#[derive(Serialize)]
pub struct StoragePaths {
    preferred: PathBuf,
}

// Requested from the restricted startup view. An unavailable installation is irrelevant
// to startup. The read-only error view needs no database or filesystem I/O.
#[tauri::command]
pub fn storage_paths() -> Response<StoragePaths> {
    let (_, local) = storage_roots()?;
    Ok(StoragePaths {
        preferred: local.join("TimeFold").join("data"),
    })
}

#[tauri::command]
pub fn storage_location(storage: State<Mutex<Storage>>) -> Response<Location> {
    let s = storage.lock().map_err(|_| CHANGED)?;
    s.record.active.check_source()?;
    Ok(Location {
        path: s.record.active.path.clone(),
        default: s.at_default(),
    })
}

// Resolve the active library again at click time. The UI cannot supply an
// arbitrary path, and a disconnected or substituted drive fails closed.
#[tauri::command]
pub fn open_storage_location(storage: State<Mutex<Storage>>) -> Response<()> {
    let path = storage_location(storage)?.path;
    open_directory(&path)
}

#[cfg(windows)]
fn open_directory(path: &Path) -> Response<()> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

    let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: wide is NUL terminated and remains alive throughout the call.
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            windows_sys::w!("open"),
            wide.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if result <= 32 {
        return Err(format!("ShellExecuteW ({result})"));
    }
    Ok(())
}

#[cfg(not(windows))]
fn open_directory(path: &Path) -> Response<()> {
    let command = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let status = std::process::Command::new(command)
        .arg(path)
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("{command} ({status})"));
    }
    Ok(())
}

#[tauri::command]
pub async fn preview_storage(app: AppHandle, chosen: Option<PathBuf>) -> Response<Plan> {
    tauri::async_runtime::spawn_blocking(move || {
        let storage = app.state::<Mutex<Storage>>();
        let s = storage.lock().map_err(|_| CHANGED)?;
        let state = app.state::<AppState>();
        let conn = state.db.lock().map_err(|_| CHANGED)?;
        s.plan(&conn, chosen).map_err(String::from)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn migrate_storage(app: AppHandle, plan: Plan) -> Response<()> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let storage = handle.state::<Mutex<Storage>>();
        let mut s = storage.lock().map_err(|_| CHANGED)?;
        let state = handle.state::<AppState>();
        let conn = state.db.lock().map_err(|_| CHANGED)?;
        s.queue(&conn, plan).map_err(String::from)
    })
    .await
    .map_err(|e| e.to_string())??;
    restart_app(app);
    Ok(())
}

fn selection_storage<T>(
    app: &AppHandle,
    action: impl FnOnce(&mut Storage, Option<&Connection>) -> Result<T>,
) -> Response<T> {
    if let Some(state) = app.try_state::<AppState>() {
        let storage = app.state::<Mutex<Storage>>();
        let mut storage = storage.lock().map_err(|_| CHANGED)?;
        let conn = state.db.lock().map_err(|_| CHANGED)?;
        return action(&mut storage, Some(&conn)).map_err(String::from);
    }
    if !matches!(app.state::<Startup>().0.get(), Some(Err(_))) {
        return Err(CHANGED.to_owned());
    }
    let (legacy, local) = storage_roots()?;
    let mut storage = Storage::library_context(&legacy, &local)?;
    if storage.resolving() {
        return action(&mut storage, None).map_err(select::conflict_error);
    }
    action(&mut storage, None).map_err(String::from)
}

#[tauri::command]
pub(crate) async fn preview_library(app: AppHandle, chosen: PathBuf) -> Response<select::recover::Preview> {
    recovery_action(app, move |r, s, c| r.choose(s, c, &chosen)).await
}

#[tauri::command]
pub async fn select_library(app: AppHandle, plan: Selection) -> Response<()> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let session = handle.state::<Mutex<RecoverySession>>();
        let mut session = session.try_lock().map_err(|_| "storageLocked")?;
        if session.approved_choice(&plan)
            && handle.try_state::<AppState>().is_none()
            && matches!(handle.state::<Startup>().0.get(), Some(Err(_)))
        {
            let (legacy, local) = storage_roots()?;
            let (_, preferred) = Storage::locations(&local)?;
            return session
                .queue_choice(&legacy, &preferred, plan)
                .map_err(select::conflict_error);
        }
        selection_storage(&handle, |s, c| s.queue_selection(plan, c))
    })
    .await
    .map_err(|e| e.to_string())??;
    restart_app(app);
    Ok(())
}

async fn recovery_action<T: Send + 'static>(
    app: AppHandle,
    action: impl FnOnce(&mut RecoverySession, &Storage, Option<&Connection>) -> Result<T>
        + Send
        + 'static,
) -> Response<T> {
    tauri::async_runtime::spawn_blocking(move || {
        let session = app.state::<Mutex<RecoverySession>>();
        let mut session = session.try_lock().map_err(|_| "storageLocked")?;
        if app.try_state::<AppState>().is_some() {
            return selection_storage(&app, |s, c| action(&mut session, s, c).map_err(select::selection_error));
        }
        if !matches!(app.state::<Startup>().0.get(), Some(Err(_))) {
            return Err(CHANGED.to_owned());
        }
        let (legacy, local) = storage_roots()?;
        let s = Storage::library_context(&legacy, &local)?;
        action(&mut session, &s, None).map_err(select::selection_error).map_err(String::from)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn diagnose_library(
    app: AppHandle,
    chosen: Option<PathBuf>,
) -> Response<select::recover::Report> {
    recovery_action(app, move |r, s, c| r.diagnose(s, c, chosen)).await
}

#[tauri::command]
pub(crate) async fn preview_recovery(
    app: AppHandle,
    token: String,
    parent: PathBuf,
    ids: std::collections::BTreeSet<i64>,
) -> Response<select::recover::Destination> {
    recovery_action(app, move |r, s, c| r.prepare(s, c, token, parent, ids)).await
}

#[tauri::command]
pub(crate) async fn recover_library(
    app: AppHandle,
    token: String,
) -> Response<select::recover::Outcome> {
    recovery_action(app, move |r, s, c| r.execute(s, c, &token)).await
}

#[tauri::command]
pub(crate) fn cancel_recovery(
    session: State<Mutex<RecoverySession>>,
    token: String,
) -> Response<()> {
    session
        .try_lock()
        .map_err(|_| "storageLocked")?
        .cancel(&token);
    Ok(())
}

// The app and its workers retain Arc clones until process::exit. Stop
// admissions before waiting for the current writer, then explicitly close
// the only disk connection. Never commit or roll back someone else's work.
#[cfg(windows)]
pub(super) fn try_close<R: tauri::Runtime>(app: &AppHandle<R>) -> Response<()> {
    if app.try_state::<Startup>().is_some_and(|s| s.0.get().is_none()) {
        return Err("Starting the library".into());
    }
    // Recovery may still be writing a separate destination on the startup
    // failure screen, before an AppState exists.
    let session = app.try_state::<Mutex<RecoverySession>>();
    let _idle = session.as_ref().map(|s| s.try_lock()).transpose().map_err(|_| "Recovery busy")?;
    let Some(state) = app.try_state::<AppState>() else { return Ok(()); };
    if !crate::commands::requests::cancel_open(app, true) {
        return Err("Finishing folder requests".into());
    }
    let mut supervisor = state.supervisor.try_lock().map_err(|_| "Watcher busy")?;
    supervisor.shutdown()?;
    let mut db = state.db.try_lock().map_err(|_| "Database busy")?;
    if !db.is_autocommit() {
        return Err("Transaction in progress".into());
    }
    let empty = Connection::open_in_memory().map_err(|e| e.to_string())?;
    let disk = std::mem::replace(&mut *db, empty);
    if let Err((open, e)) = disk.close() {
        *db = open;
        return Err(e.to_string());
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn close_on_exit<R: tauri::Runtime>(app: &AppHandle<R>) -> Response<()> {
    let closed = close_with_timeout(app, std::time::Duration::from_secs(10));
    // The failed-startup window may have no AppState at all.
    select::finish_scratch();
    closed
}

#[cfg(windows)]
fn close_with_timeout<R: tauri::Runtime>(
    app: &AppHandle<R>, timeout: std::time::Duration,
) -> Response<()> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + timeout;
    loop {
        match try_close(app) {
            Ok(()) => return Ok(()),
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

#[cfg(windows)]
fn prepare_restart<R: tauri::Runtime>(app: &AppHandle<R>) {
    // Freeze new requests now. Pending adds still need their registration
    // to persist a pause in the old database before try_close drains it.
    crate::commands::requests::cancel_open(app, true);
    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(supervisor) = state.supervisor.try_lock() {
            supervisor.signal_stop();
        }
    }
}

fn restart_app(app: AppHandle) {
    // Queue is durable. Only startup may consume it, even after a crash.
    #[cfg(not(windows))]
    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(mut supervisor) = state.supervisor.lock() {
            supervisor.stop_all();
        }
    }
    #[cfg(windows)]
    {
        prepare_restart(&app);
        if let Err(e) = std::env::current_exe()
            .and_then(|path| restart::spawn(&mut std::process::Command::new(path)))
        {
            restart::warn(e);
        }
        app.exit(0);
    }
    #[cfg(not(windows))]
    app.request_restart();
}

pub fn launch(app: AppHandle) {
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| initialize(&app)))
            .unwrap_or_else(|_| Err(CHANGED.to_string()));
        if !matches!(result, Ok(None)) {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.show();
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
        }
        let _ = app.state::<Startup>().0.set(result);
    });
}

fn storage_roots() -> Response<(PathBuf, PathBuf)> {
    // Read the original application identity for compatibility only.
    let legacy = directories::ProjectDirs::from("com", "zfiletimemachine", "ZFileTimeMachine")
        .ok_or(CHANGED)?;
    let base = directories::BaseDirs::new().ok_or(CHANGED)?;
    Ok((legacy.data_local_dir().into(), base.data_local_dir().into()))
}

fn initialize(app: &AppHandle) -> Response<Option<Notice>> {
    let (legacy, local) = storage_roots()?;
    let (storage, conn, notice) = Storage::launch_library(&legacy, &local).map_err(String::from)?;
    let library = start_monitoring(app, storage, conn, notice.as_ref())?;
    let app = app.clone();
    std::thread::spawn(move || {
        use tauri_plugin_dialog::DialogExt;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            if let Err(e) = library.check() {
                if let Ok(mut sup) = app.state::<AppState>().supervisor.lock() {
                    sup.stop_all();
                }
                let message=format!(
                    "Storage unavailable. Reconnect the drive and reopen the app.\n存储不可用。请重新连接磁盘并重新打开应用。\n{}\n{e}",
                    library.path.display()
                );
                app.dialog().message(message).blocking_show();
                app.exit(1);
                break;
            }
        }
    });
    Ok(notice)
}

pub(super) fn start_monitoring<R: tauri::Runtime>(
    app: &AppHandle<R>,
    storage: Storage,
    conn: Connection,
    notice: Option<&Notice>,
) -> Response<Library> {
    if storage.whole.is_none() {
        ignore::protect_path(&receipts(&storage.default));
    }
    for path in storage.protected_controls() {
        ignore::protect_path(&path);
    }
    for lib in storage.libraries() {
        if storage.whole.is_some() {
            ignore::protect_literal(&lib.path);
            ignore::protect_literal(&receipts(&lib.path));
        } else {
            ignore::protect_path(&lib.path);
            ignore::protect_path(&receipts(&lib.path));
        }
    }
    let library = storage.record.active.clone();
    let data_dir = library.path.clone();
    let close_to_tray = db::repo::get_setting(&conn, "global_settings")?
        .and_then(|j| serde_json::from_str::<config::GlobalSettings>(&j).ok())
        .map(|s| s.close_to_tray)
        .unwrap_or(true);
    let cas = Arc::new(CasStore::managed(library.clone()));
    let folders = db::repo::monitored_folders(&conn)?;
    // Check legacy watches too, before any purge or watcher can touch a
    // protected library, including retained sources and activation records.
    for folder in &folders {
        let path = Path::new(&folder.path);
        if (!storage.record.preserve_history || paths::watch_drive_available(path)?) && path.exists() {
            ignore::check_watch(path)?;
        }
    }
    if !storage.record.preserve_history && !notice.is_some_and(|n| n.selection) {
        for folder in &folders {
            supervisor::purge_protected_files(&conn, &cas, folder.id, Path::new(&folder.path));
        }
    }
    // Validate before spawning workers. A previous watch may hold the
    // connection for a long directory capture as soon as it starts.
    let mut ready = Vec::new();
    for folder in folders {
        if folder.paused { continue; }
        // Never reconcile with the list mapper's fallback filters.
        let json: String = conn.query_row(
            "SELECT config_json FROM folders WHERE id=?", [folder.id], |r| r.get(0),
        ).map_err(AppError::from)?;
        if Path::new(&folder.path).is_dir() && serde_json::from_str::<config::FolderConfig>(&json).is_ok() {
            ready.push(folder);
        } else {
            crate::watcher::scan::unavailable(&conn, folder.id, app)?;
        }
    }
    let db = Arc::new(Mutex::new(conn));
    app.manage(Mutex::new(storage));
    app.manage(crate::commands::requests::Requests::default());
    app.manage(AppState {
        db: db.clone(),
        cas: cas.clone(),
        activity_log_path: data_dir.join("activity.log"),
        data_dir,
        supervisor: Mutex::new(supervisor::Supervisor::new()),
        close_to_tray: Arc::new(Mutex::new(close_to_tray)),
    });
    let state = app.state::<AppState>();
    let mut supervisor = state.supervisor.lock().map_err(|_| CHANGED)?;
    for folder in ready {
        supervisor.start_folder(
            folder.id,
            PathBuf::from(folder.path),
            folder.config,
            db.clone(),
            cas.clone(),
            app.clone(),
        );
    }
    Ok(library)
}

#[cfg(test)]
mod unmonitor_tests;
