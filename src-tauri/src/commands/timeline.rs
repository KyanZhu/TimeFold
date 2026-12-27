use crate::{
    snapshot::folder::{self, Preview, Request, Timeline},
    store::cas::CasStore,
    AppError, AppState,
};
use rusqlite::Connection;
use tauri::State;

async fn run<T: Send + 'static>(
    state: State<'_, AppState>,
    operation: impl FnOnce(&Connection, &CasStore) -> Result<T, AppError> + Send + 'static,
) -> Result<T, String> {
    let db = state.db_arc();
    let cas = state.cas.clone();
    tokio::task::spawn_blocking(move || {
        let conn = db.lock().map_err(|_| "db lock poisoned")?;
        cas.check_library().map_err(String::from)?;
        operation(&conn, &cas).map_err(String::from)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn folder_timeline(
    folder_id: i64,
    state: State<'_, AppState>,
) -> Result<Timeline, String> {
    run(state, move |db, cas| folder::timeline(db, cas, folder_id)).await
}

#[tauri::command]
pub async fn capture_folder(
    folder_id: i64,
    note: Option<String>,
    state: State<'_, AppState>,
) -> Result<Option<i64>, String> {
    let stop = {
        let mut supervisor = state.supervisor.lock().map_err(|_| "supervisor lock poisoned")?;
        let db = state.db.lock().map_err(|_| "db lock poisoned")?;
        super::folders::monitored_folder(&db, folder_id)?;
        supervisor.manual_token(folder_id)
    };
    run(state, move |db, cas| {
        // run holds DB through capture and retention, just like remove_folder
        // holds it while invalidating this exact registration.
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(AppError::Other("Folder changed during operation".into()));
        }
        folder::capture_manual(db, cas, folder_id, note.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn set_folder_point_note(
    folder_id: i64,
    point_id: i64,
    note: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    run(state, move |db, _| {
        folder::set_note(db, folder_id, point_id, note.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn preview_folder(
    request: Request,
    state: State<'_, AppState>,
) -> Result<Preview, String> {
    run(state, move |db, cas| folder::preview(db, cas, &request)).await
}

#[tauri::command]
pub async fn restore_folder(
    request: Request,
    token: String,
    confirm_in_place: bool,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    run(state, move |db, cas| {
        folder::restore(db, cas, &request, &token, confirm_in_place)
    })
    .await
}

#[tauri::command]
pub async fn folder_history_diff(
    folder_id: i64,
    scope: String,
    id: i64,
    path: String,
    state: State<'_, AppState>,
) -> Result<crate::diff::DiffResult, String> {
    run(state, move |db, cas| {
        folder::history_diff(db, cas, folder_id, &scope, id, &path)
    })
    .await
}
