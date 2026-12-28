//! An immediate Tauri relaunch can find the exiting instance's named mutex.
//! Start the same binary without --hidden, but wait before constructing Tauri,
//! its single-instance plugin, WebView or any library connection.
use std::{
    io,
    process::{self, Child, Command},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::Threading::{
        CreateMutexW, OpenProcess, ReleaseMutex, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    },
    UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK},
};

const PARENT: &str = "TIMEFOLD_MIGRATION_PARENT";

// HANDLE is !Send: only the thread that acquired a mutex may release it.
pub(super) struct Guard(HANDLE);

impl Guard {
    fn acquire(name: String) -> io::Result<Self> {
        let name: Vec<_> = name.encode_utf16().chain([0]).collect();
        // SAFETY: NUL-terminated name, default security, non-inheritable handle.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // A forwarded secondary exits inside the plugin without running Drop.
        let error = match unsafe { WaitForSingleObject(handle, 60_000) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => return Ok(Self(handle)),
            WAIT_TIMEOUT => {
                io::Error::other("Another TimeFold instance is still starting or exiting")
            }
            _ => io::Error::last_os_error(),
        };
        unsafe { CloseHandle(handle) };
        Err(error)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: this thread owns the mutex and the handle is unique.
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

pub(super) fn build<R: tauri::Runtime>(
    builder: tauri::Builder<R>,
    context: tauri::Context<R>,
) -> tauri::Result<(tauri::App<R>, Guard, Guard)> {
    let id = &context.config().identifier;
    let owner = format!("{id}-owner");
    // The plugin can let a duplicate through between creating its mutex and
    // creating the window that receives activation messages. Serialize setup.
    let startup = Guard::acquire(format!("{id}-startup"))?;
    let app = builder.build(context)?;
    // Normally the plugin has already forwarded a second launch and exited.
    // At shutdown it releases its mutex before the old process closes its DB.
    let owner = Guard::acquire(owner)?;
    Ok((app, startup, owner))
}

pub(crate) fn run<R: tauri::Runtime>(builder: tauri::Builder<R>, context: tauri::Context<R>) {
    run_with_exit(builder, context, |app, code| app.exit(code))
}

// MockRuntime can close its last window, but has no request_exit. Inject
// only the final handoff so process tests exercise the real deferred close.
pub(super) fn run_with_exit<R: tauri::Runtime>(
    builder: tauri::Builder<R>,
    context: tauri::Context<R>,
    exit: fn(&tauri::AppHandle<R>, i32),
) {
    match build(builder, context) {
        Ok((app, startup, _owner)) => {
            let mut startup = Some(startup);
            use std::sync::{
                atomic::{AtomicBool, Ordering},
                Arc,
            };
            let closing = Arc::new(AtomicBool::new(false));
            let closed = Arc::new(AtomicBool::new(false));
            app.run(move |handle, event| {
                if matches!(event, tauri::RunEvent::Ready) {
                    startup.take();
                } else if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
                    if closed.load(Ordering::Acquire) { return; }
                    api.prevent_exit();
                    if closing.swap(true, Ordering::AcqRel) { return; }
                    let (app, closing, closed) = (handle.clone(), closing.clone(), closed.clone());
                    std::thread::spawn(move || {
                        match super::commands::close_on_exit(&app) {
                            Ok(()) => {
                                closed.store(true, Ordering::Release);
                                exit(&app, code.unwrap_or(0));
                            }
                            Err(e) => {
                                tracing::error!("Database shutdown deferred: {e}");
                                closing.store(false, Ordering::Release);
                                message(&format!(
                                    "TimeFold 暂时无法安全退出。监控可能已停止，请稍后从托盘再次退出。\nTimeFold could not close safely. Watching may have stopped. Try Quit again from the tray.\n{e}"
                                ));
                            }
                        }
                    });
                } else if matches!(event, tauri::RunEvent::Exit) && !closed.load(Ordering::Acquire) {
                    // A forced platform exit can bypass ExitRequested.
                    if let Err(e) = super::commands::close_on_exit(handle) {
                        tracing::error!("Database still open at forced exit: {e}");
                    }
                }
            });
        }
        Err(e) => message(&format!(
            "TimeFold 启动失败，请重新打开程序。\nTimeFold could not start. Reopen the app.\n{e}"
        )),
    }
}

pub(super) fn spawn(command: &mut Command) -> io::Result<Child> {
    command.env(PARENT, process::id().to_string()).spawn()
}

pub(super) fn wait_for_exit() -> io::Result<()> {
    let Some(value) = std::env::var_os(PARENT) else {
        return Ok(());
    };
    // This is a one-shot handoff, never a request to initiate migration.
    std::env::remove_var(PARENT);
    let pid = value
        .to_string_lossy()
        .parse::<u32>()
        .map_err(io::Error::other)?;
    // SAFETY: synchronize-only handle, used locally and closed exactly once.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        let err = io::Error::last_os_error();
        // The parent can already have exited before we were scheduled.
        return if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            Ok(())
        } else {
            Err(err)
        };
    }
    let status = unsafe { WaitForSingleObject(handle, 60_000) };
    unsafe { CloseHandle(handle) };
    if status != WAIT_OBJECT_0 {
        return Err(io::Error::other("TimeFold shutdown did not finish"));
    }
    Ok(())
}

pub(super) fn warning_text(error: &io::Error) -> String {
    format!(
        "{}\n{}\n{error}",
        crate::language::text("zh-CN", "restartFailed"),
        crate::language::text("en", "restartFailed")
    )
}

pub(super) fn warn(error: io::Error) {
    // The WebView may be unavailable on either side of the handoff.
    message(&warning_text(&error));
}

fn message(text: &str) {
    let text: Vec<_> = text.encode_utf16().chain([0]).collect();
    // SAFETY: both UTF-16 strings remain terminated and valid for this call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            windows_sys::w!("TimeFold"),
            MB_OK | MB_ICONWARNING,
        );
    }
}

pub(crate) fn ready() -> bool {
    if let Err(e) = wait_for_exit() {
        warn(e);
        return false;
    }
    true
}
