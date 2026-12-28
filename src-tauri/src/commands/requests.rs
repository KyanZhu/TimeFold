//! Reserve before dispatch so cancellation also covers work still queued
//! by IPC. The result belongs to this watch generation until JS accepts it.
use super::{browse::DirEntryInfo, folders::change_pause};
use crate::db::repo::Folder;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

#[derive(Default)]
pub(crate) struct Request {
    stop: AtomicBool,
    claimed: AtomicBool,
    pub(super) result: Mutex<Option<(i64, Arc<AtomicBool>)>>,
    pub(super) rows: Mutex<VecDeque<DirEntryInfo>>,
}

impl Request {
    pub(super) fn check(&self) -> Result<(), String> {
        if self.stop.load(Ordering::Acquire) {
            Err("Folder request cancelled".into())
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
struct Registry {
    closing: bool,
    open: HashMap<String, Arc<Request>>,
    live: Vec<Weak<Request>>,
}

#[derive(Default)]
pub(crate) struct Requests(Mutex<Registry>);

impl Requests {
    #[cfg(test)]
    pub(crate) fn in_flight(&self, token: &str) -> bool {
        self.get(token, false)
            .is_ok_and(|r| r.result.try_lock().is_err())
    }

    pub(super) fn get(&self, token: &str, claim: bool) -> Result<Arc<Request>, String> {
        let reg = self.0.lock().map_err(|_| "request lock poisoned")?;
        let req = reg.open.get(token).ok_or("Folder request expired")?;
        if claim && req.claimed.swap(true, Ordering::AcqRel) {
            return Err("Folder request already used".into());
        }
        Ok(req.clone())
    }
}

impl Registry {
    fn lease(&mut self) -> Result<Arc<Request>, String> {
        if self.closing {
            return Err("TimeFold is closing".into());
        }
        let req = Arc::new(Request::default());
        self.live.retain(|job| job.strong_count() > 0);
        self.live.push(Arc::downgrade(&req));
        Ok(req)
    }
}

// Pin the library across the interval between a pause IPC being queued
// and its blocking worker actually acquiring the supervisor.
pub(super) fn pause_lease<R: Runtime>(app: &AppHandle<R>) -> Result<Arc<Request>, String> {
    app.state::<Requests>()
        .0
        .lock()
        .map_err(|_| "request lock poisoned")?
        .lease()
}

#[tauri::command]
pub(crate) fn begin_folder_request(state: State<Requests>) -> Result<String, String> {
    let mut reg = state.0.lock().map_err(|_| "request lock poisoned")?;
    let id = uuid::Uuid::new_v4().to_string();
    let req = reg.lease()?;
    reg.open.insert(id.clone(), req);
    Ok(id)
}

fn settle<R: Runtime>(req: Arc<Request>, app: &AppHandle<R>) -> Result<Option<Folder>, String> {
    // The operation holds its own mutex from entry through commit and
    // registration. Never hold the registry lock while waiting for it.
    let outcome = req
        .result
        .lock()
        .map_err(|_| "request lock poisoned")?
        .take();
    if let Some((id, generation)) = outcome {
        return change_pause(
            id,
            true,
            app,
            Some(&generation),
            std::thread::current().id(),
        )
        .map(Some);
    }
    Ok(None)
}

#[tauri::command]
pub(crate) async fn end_folder_request<R: Runtime>(
    token: String,
    cancel: bool,
    app: AppHandle<R>,
    state: State<'_, Requests>,
) -> Result<Option<Folder>, String> {
    let req = state
        .0
        .lock()
        .map_err(|_| "request lock poisoned")?
        .open
        .remove(&token);
    let Some(req) = req else {
        return Err("Folder request expired".into());
    };
    if !cancel {
        return Ok(None);
    }
    req.stop.store(true, Ordering::Release);
    tokio::task::spawn_blocking(move || settle(req, &app))
        .await
        .map_err(|e| e.to_string())?
}

// Called on both close-to-tray and Quit. Never wait on the window thread.
// Shutdown retries until both the original jobs and racing pauses finish.
pub(crate) fn cancel_open<R: Runtime>(app: &AppHandle<R>, closing: bool) -> bool {
    let Some(state) = app.try_state::<Requests>() else {
        return true;
    };
    let Ok(mut reg) = state.0.lock() else {
        return false;
    };
    reg.closing |= closing;
    let jobs = std::mem::take(&mut reg.open);
    for req in jobs.values() {
        req.stop.store(true, Ordering::Release);
    }
    let idle = reg.live.iter().all(|job| job.strong_count() == 0);
    drop(reg);
    if !jobs.is_empty() {
        let app = app.clone();
        std::thread::spawn(move || {
            for (_, req) in jobs {
                if let Err(e) = settle(req, &app) {
                    tracing::error!("Failed to cancel pending folder: {e}");
                    let _ = app.emit("folder:cancel-error", e);
                }
            }
        });
    }
    idle
}
