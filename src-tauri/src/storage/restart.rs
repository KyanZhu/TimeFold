//! An immediate Tauri relaunch can find the exiting instance's named mutex.
//! Start the same binary without --hidden, but wait before constructing Tauri,
//! its single-instance plugin, WebView or any library connection.
use std::{
    io,
    process::{self, Child, Command},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
    System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
    UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK},
};

const PARENT: &str = "TIMEFOLD_MIGRATION_PARENT";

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

pub(super) fn warn(error: io::Error) {
    // The WebView may be unavailable on either side of the handoff.
    let text = format!(
        "{}\n{}\n{error}\0",
        crate::language::text("zh-CN", "restartFailed"),
        crate::language::text("en", "restartFailed")
    )
    .encode_utf16()
    .collect::<Vec<_>>();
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
