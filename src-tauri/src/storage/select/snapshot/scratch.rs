//! Windows-only, process-local ownership. No discovery, directory traversal,
//! recursive deletion or persisted list of paths to delete at next launch.
use super::*;
use std::{
    io::Seek,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    sync::Mutex,
    time::Duration,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, GetFileInformationByHandle, SetFileInformationByHandle,
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

#[derive(PartialEq)]
struct Identity(u32, u32, u32, u32, u32);

fn identity(file: &fs::File, directory: bool) -> Result<Identity> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
        || (!directory && info.nNumberOfLinks != 1)
    {
        return fail(REPLACED);
    }
    Ok(Identity(
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
        info.ftCreationTime.dwHighDateTime,
        info.ftCreationTime.dwLowDateTime,
    ))
}

// Validate and mark for deletion through the same handle. Deny rename
// while touching each entry and keep the verified parent pinned throughout.
fn open(path: &Path, access: u32) -> Result<fs::File> {
    paths::check_components(path)?;
    Ok(fs::OpenOptions::new()
        .access_mode(access | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?)
}

fn dispose(file: fs::File) -> Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

pub(super) struct Scratch {
    pub(super) dir: PathBuf,
    owned: Option<Owned>,
}

struct Owned {
    id: Identity,
    files: Vec<(PathBuf, Identity)>,
}

impl Owned {
    fn remove(&mut self, dir: &Path) -> Result<()> {
        let handle = open(dir, DELETE)?;
        if identity(&handle, true)? != self.id {
            return fail(REPLACED);
        }
        let mut result = Ok(());
        self.files.retain(|(path, expected)| {
            let removed = (|| {
                let file = open(path, DELETE)?;
                if identity(&file, false)? != *expected {
                    return fail(REPLACED);
                }
                dispose(file)
            })();
            if missing(&removed) {
                return false;
            }
            let retry = matches!(removed, Err(AppError::Io(_)));
            // A blocked file must not strand another removable sidecar.
            if removed.is_err() && (retry || result.is_ok()) {
                result = removed;
            }
            retry
        });
        result?;
        // Windows only accepts an empty directory. Never remove by contents.
        dispose(handle)
    }
}

fn missing(r: &Result<()>) -> bool {
    matches!(r, Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound)
}

impl Scratch {
    pub(super) fn new(parent: &Path) -> Result<Self> {
        // Bound accumulation under persistent sharing violations. Never
        // evict an older ownership record to make room for a new copy.
        let full = || {
            QUEUE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pending
                .len()
                >= 32
        };
        if full() {
            retry_scratch();
        }
        if full() {
            return fail("storageScratchCleanup");
        }
        let dir = tempfile::Builder::new()
            .prefix("TimeFold-check-")
            .tempdir_in(parent)?
            .keep();
        let id = identity(&open(&dir, 0)?, true)?;
        Ok(Self {
            dir,
            owned: Some(Owned { id, files: vec![] }),
        })
    }

    pub(super) fn copy(&mut self, input: &mut fs::File, name: &str) -> Result<Vec<u8>> {
        input.rewind()?;
        let path = self.dir.join(name);
        let mut output = fs::File::create_new(&path)?;
        self.owned
            .as_mut()
            .unwrap()
            .files
            .push((path.clone(), identity(&output, false)?));
        if std::io::copy(input, &mut output)? != input.metadata()?.len() {
            return fail(REPLACED);
        }
        drop(output);
        input.rewind()?;
        let hash = transfer::digest(input)?;
        if transfer::digest(fs::File::open(&path)?)? != hash {
            return fail(REPLACED);
        }
        Ok(hash)
    }

    fn cleanup(&mut self) -> Result<()> {
        let Some(mut owned) = self.owned.take() else {
            return Ok(());
        };
        let result = owned.remove(&self.dir);
        if let Err(error) = &result {
            tracing::error!("Failed to remove private SQLite scratch files: {error}");
            if matches!(error, AppError::Io(_)) && !missing(&result) {
                enqueue(self.dir.clone(), owned, &result);
            }
        }
        result
    }

    pub(super) fn finish<T>(mut self, result: Result<T>) -> Result<T> {
        if self.cleanup().is_err() {
            // Report the first failure even when a later retry can succeed.
            return match result {
                Err(first) => fail(format!("storageScratchCleanup|{first}")),
                Ok(_) => fail("storageScratchCleanup"),
            };
        }
        result
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

struct Pending {
    dir: PathBuf,
    owned: Owned,
    attempts: u8,
}

struct Queue {
    pending: Vec<Pending>,
    running: bool,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    pending: Vec::new(),
    running: false,
});

fn nonempty(result: &Result<()>) -> bool {
    matches!(result, Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty)
}

fn enqueue(dir: PathBuf, owned: Owned, result: &Result<()>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    // A nested WAL check has its own entry. Unknown contents don't grant
    // permission to keep trying to remove their parent indefinitely.
    if nonempty(result) && !queue.pending.iter().any(|j| j.dir.parent() == Some(&dir)) {
        return;
    }
    queue.pending.push(Pending {
        dir,
        owned,
        attempts: 0,
    });
    if queue.running {
        return;
    }
    queue.running = true;
    if let Err(error) = std::thread::Builder::new()
        .name("library-cleanup".into())
        .spawn(|| loop {
            std::thread::sleep(Duration::from_millis(150));
            if !pass(true) {
                break;
            }
        })
    {
        queue.running = false;
        tracing::error!("Deferred cleanup unavailable: {error}");
    }
}

// One worker for the process. Serialize with the final pass so shutdown
// cannot see an empty queue while the worker still has live cleanup jobs.
fn pass(background: bool) -> bool {
    const LIMIT: u8 = 8;
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let parents: Vec<_> = queue
        .pending
        .iter()
        .filter_map(|j| j.dir.parent().map(Path::to_owned))
        .collect();
    queue.pending.retain_mut(|job| {
        if background {
            if job.attempts >= LIMIT {
                return true;
            }
            job.attempts += 1;
        }
        let result = job.owned.remove(&job.dir);
        if result.is_ok() || missing(&result) {
            return false;
        }
        // Never retry a link, a replacement, or a path whose identity was lost.
        matches!(result, Err(AppError::Io(_))) && (!nonempty(&result) || parents.contains(&job.dir))
    });
    if background {
        queue.running = queue.pending.iter().any(|job| job.attempts < LIMIT);
        queue.running
    } else {
        !queue.pending.is_empty()
    }
}

pub(in crate::storage) fn retry_scratch() {
    pass(false);
}

pub(in crate::storage) fn finish_scratch() {
    for delay in [0, 40, 100, 160] {
        if delay != 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        if !pass(false) {
            return;
        }
    }
    tracing::error!("storageScratchCleanup: temporary verification files still in use or inaccessible at shutdown");
}

#[cfg(test)]
#[test]
fn scratch_retries_stop_and_resume_only_for_owned_files() {
    use crate::storage::{commands::close_on_exit, RecoverySession};
    use std::{process::Command, time::Instant};
    use tauri::test::{mock_builder, mock_context, noop_assets};

    // Isolate this process-wide queue from parallel tests, especially
    // simulated app exits which also drain the queue.
    const CHILD: &str = "TIMEFOLD_SCRATCH_RETRY_TEST";
    if std::env::var_os(CHILD).is_none() {
        let run = Command::new(std::env::current_exe().unwrap())
            .args([
                "scratch_retries_stop_and_resume_only_for_owned_files",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(run.success());
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = paths::directory(tmp.path()).unwrap();
    let (storage, conn, _) = Storage::start(&root.join("library")).unwrap();
    let app = mock_builder().build(mock_context(noop_assets())).unwrap();
    let source = root.join("source");
    fs::write(&source, b"fixture").unwrap();
    let scratch = || {
        let mut input = fs::File::open(&source).unwrap();
        let mut scratch = Scratch::new(&root).unwrap();
        scratch.copy(&mut input, "db.sqlite").unwrap();
        scratch.copy(&mut input, "db.sqlite-wal").unwrap();
        let dir = scratch.dir.clone();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(dir.join("db.sqlite"))
            .unwrap();
        let first = "storageWalIndexAbsent|TFW1 w=8272 s=-1 p=4096 i=-1 f=2 c=2 b=0";
        let error = scratch.finish::<()>(fail(first)).unwrap_err();
        assert_eq!(error.to_string(), format!("storageScratchCleanup|{first}"));
        assert!(!dir.join("db.sqlite-wal").exists());
        assert_eq!(fs::read(dir.join("db.sqlite")).unwrap(), b"fixture");
        (dir, lock)
    };
    let (background, released) = scratch();
    let (next, operation) = scratch();
    let (shutdown, exit) = scratch();
    let (persistent, blocked) = scratch();
    let (changed, replace) = scratch();
    let (linked, link) = scratch();
    let (moved, junction) = scratch();
    std::thread::sleep(Duration::from_millis(180));
    drop(released);
    let deadline = Instant::now() + Duration::from_secs(8);
    while QUEUE.lock().unwrap().running {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!background.exists());
    assert_eq!(QUEUE.lock().unwrap().pending.len(), 6);
    println!("background success, six locked jobs dormant after the retry limit");
    drop(replace);
    fs::rename(changed.join("db.sqlite"), changed.join("saved")).unwrap();
    fs::write(changed.join("db.sqlite"), b"replacement").unwrap();
    drop(link);
    fs::hard_link(linked.join("db.sqlite"), root.join("hard")).unwrap();
    drop(junction);
    let original = root.join("original");
    fs::rename(&moved, &original).unwrap();
    let status=Command::new("powershell.exe")
        .args(["-NoProfile","-NonInteractive","-Command","New-Item -ItemType Junction -Path $env:TEST_ALIAS -Target $env:TEST_REAL -ErrorAction Stop | Out-Null"])
        .env("TEST_ALIAS",&moved).env("TEST_REAL",&original).current_dir(&root).status().unwrap();
    assert!(status.success());
    drop(operation);
    // Even an invalid second selection does the pending work.
    assert!(RecoverySession::default()
        .choose(&storage, Some(&conn), &root.join("missing"))
        .is_err());
    assert!(!next.exists());
    assert_eq!(QUEUE.lock().unwrap().pending.len(), 2);
    println!("next selection cleared released database and retired three changed identities");
    let later = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        drop(exit);
    });
    let started = Instant::now();
    close_on_exit(app.handle()).unwrap();
    later.join().unwrap();
    assert!(!shutdown.exists());
    assert!(started.elapsed() < Duration::from_secs(3));
    println!(
        "exit without AppState took {:?}, still locked database retained",
        started.elapsed()
    );
    assert_eq!(fs::read(persistent.join("db.sqlite")).unwrap(), b"fixture");
    drop(blocked);
    close_on_exit(app.handle()).unwrap();
    assert!(!persistent.exists());
    assert!(QUEUE.lock().unwrap().pending.is_empty());
    assert_eq!(fs::read(changed.join("db.sqlite")).unwrap(), b"replacement");
    assert_eq!(fs::read(changed.join("saved")).unwrap(), b"fixture");
    assert_eq!(fs::read(original.join("db.sqlite")).unwrap(), b"fixture");
    assert_eq!(fs::read(linked.join("db.sqlite")).unwrap(), b"fixture");
    assert_eq!(fs::read(source).unwrap(), b"fixture");
}
