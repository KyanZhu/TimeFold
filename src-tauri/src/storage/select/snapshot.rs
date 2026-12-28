//! Never open a source with sidecars through SQLite, even in read-only mode.
//! On Windows hold deny-write/delete handles until the private view is dropped.
use super::*;
#[cfg(windows)]
mod wal;

pub(super) struct Snapshot {
    pub conn: Connection,
    pub fingerprints: Vec<(String, String, String)>,
    #[cfg(windows)]
    scratch: Option<Scratch>,
    _guards: Vec<fs::File>,
}

pub(super) fn guard(path: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Reject even an existing read-only SQLite user. Allow our own
        // subsequent identity checks and immutable reader, but no writers.
        drop(options.share_mode(0).open(path)?);
        options.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
    }
    Ok(options.open(path)?)
}

fn present(root: &Path, name: &str) -> Result<bool> {
    let path = root.join(name);
    paths::check_components(&path)?;
    if !path.try_exists()? {
        return Ok(false);
    }
    if !paths::plain(&path)?.is_file() {
        return fail(JOURNAL);
    }
    Ok(true)
}

fn sidecars(root: &Path) -> Result<(bool, bool)> {
    if present(root, "db.sqlite-journal")? {
        return fail(ROLLBACK);
    }
    let wal = present(root, "db.sqlite-wal")?;
    let shm = present(root, "db.sqlite-shm")?;
    if shm && !wal {
        return fail(ORPHAN);
    }
    Ok((wal, shm))
}

// For an existing library, before the first SQLite open. Callers must
// serialize startup and pin the library identity across preflight and open.
// The guards end here. This does not authorize activation or check the CAS.
#[cfg(windows)]
pub(in crate::storage) fn check_closed_wal(root: &Path) -> Result<()> {
    let root = paths::directory(root)?;
    let path = root.join("db.sqlite");
    if !paths::plain(&path)?.is_file() {
        return fail(ROOT);
    }
    let db = guard(&path)?;
    let (wal, shm) = sidecars(&root)?;
    if wal {
        let view = isolated(None, &root, db, shm)?;
        view.use_view(|view| {
            view.conn.execute_batch("PRAGMA query_only=ON")?;
            transfer::database_hash(&view.conn)?;
            Ok(())
        })?;
    }
    Ok(())
}

pub(super) fn open(_storage: &Storage, root: &Path) -> Result<Snapshot> {
    reader(_storage, root, false)
}

pub(super) fn reader(_storage: &Storage, root: &Path, diagnosis: bool) -> Result<Snapshot> {
    let db = guard(&root.join("db.sqlite"))?;
    let (wal, shm) = sidecars(root)?;
    if wal {
        #[cfg(windows)]
        return isolated(Some(_storage), root, db, shm);
        // Other platforms lack the Windows deny-write/delete guarantee.
        #[cfg(not(windows))]
        return fail(JOURNAL);
    }
    if !diagnosis && db.metadata()?.permissions().readonly() {
        return fail(ACCESS);
    }
    let mut uri = tauri::Url::from_file_path(root.join("db.sqlite"))
        .map_err(|_| AppError::Other(ROOT.into()))?;
    uri.set_query(Some("immutable=1&mode=ro"));
    let conn = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    Ok(Snapshot {
        conn,
        fingerprints: vec![],
        #[cfg(windows)]
        scratch: None,
        _guards: vec![db],
    })
}

impl Snapshot {
    // Drop statements and the connection before trying to unlink any files.
    // In particular, never destructure (conn, tempdir, ...) into locals:
    // on an early return Rust drops those locals in reverse order.
    pub(super) fn finish<T>(self, result: Result<T>) -> Result<T> {
        self.release(result).map(|(value, _)| value)
    }

    // Keep the source guards through publication even when the private
    // connection and its files must be released before committing.
    pub(super) fn release<T>(self, result: Result<T>) -> Result<(T, Vec<fs::File>)> {
        drop(self.conn);
        #[cfg(windows)]
        let result = match self.scratch {
            Some(scratch) => scratch.finish(result),
            None => result,
        };
        result.map(|value| (value, self._guards))
    }

    pub(super) fn use_view<T>(self, action: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        let result = action(&self);
        self.finish(result)
    }
}

// Never look for old scratch folders. Only remove the files we created
// under this exact directory. SQLite itself owns its transient sidecars.
#[cfg(windows)]
struct Scratch {
    dir: PathBuf,
    id: String,
    files: Vec<(PathBuf, String)>,
    finished: bool,
}

#[cfg(windows)]
impl Scratch {
    fn new(parent: &Path) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("TimeFold-check-")
            .tempdir_in(parent)?
            .keep();
        let id = paths::identity(&dir)?;
        Ok(Self {
            dir,
            id,
            files: vec![],
            finished: false,
        })
    }

    fn copy(&mut self, input: &mut fs::File, name: &str) -> Result<Vec<u8>> {
        use std::io::Seek;
        input.rewind()?;
        let path = self.dir.join(name);
        let mut output = fs::File::create_new(&path)?;
        self.files.push((path.clone(), paths::identity(&path)?));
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

    fn remove(&self) -> Result<()> {
        paths::check_components(&self.dir)?;
        if paths::identity(&self.dir)? != self.id {
            return fail(REPLACED);
        }
        let mut removed = Ok(());
        for (path, id) in &self.files {
            // A locked main database should not strand a removable WAL.
            let remove = || {
                paths::check_components(path)?;
                if path.try_exists()? {
                    if !paths::plain(path)?.is_file() || paths::identity(path)? != *id {
                        return fail(REPLACED);
                    }
                    fs::remove_file(path)?;
                }
                Ok(())
            };
            removed = removed.and(remove());
        }
        removed?;
        fs::remove_dir(&self.dir)?;
        Ok(())
    }

    fn finish<T>(mut self, result: Result<T>) -> Result<T> {
        self.finished = true;
        if let Err(error) = self.remove() {
            tracing::error!("Failed to remove private SQLite scratch files: {error}");
            // Do not allow the evidence fallback to hide a cleanup failure.
            return match result {
                Err(first) => fail(format!("storageScratchCleanup|{first}")),
                Ok(_) => fail("storageScratchCleanup"),
            };
        }
        result
    }
}

#[cfg(windows)]
impl Drop for Scratch {
    fn drop(&mut self) {
        if !self.finished {
            if let Err(error) = self.remove() {
                tracing::error!("Failed to remove private SQLite scratch files: {error}");
            }
        }
    }
}

#[cfg(windows)]
fn isolated(storage: Option<&Storage>, root: &Path, db: fs::File, shm: bool) -> Result<Snapshot> {
    private_copy(storage, root, db, true, shm, |conn, dir, inputs| {
        let (pair, index) = inputs.split_at_mut(2);
        wal::check(conn, dir, pair, index.first_mut().map(|(_, f)| f))
    })
}

// Only the evidence exporter can use this second, independent scratch copy.
// No selection or startup path can receive an unproven snapshot.
#[cfg(windows)]
pub(super) fn evidence(storage: &Storage, root: &Path) -> Result<Snapshot> {
    let db = guard(&root.join("db.sqlite"))?;
    let (wal, shm) = match sidecars(root) {
        Err(AppError::Other(e)) if e == ORPHAN => (false, true),
        Ok((false, _)) => return fail(REPLACED),
        result => result?,
    };
    private_copy(Some(storage), root, db, wal, shm, |conn, _, _| {
        conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA locking_mode=EXCLUSIVE;")?;
        if wal {
            let (busy, frames, copied): (i64, i64, i64) =
                conn.query_row("PRAGMA wal_checkpoint(FULL)", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
            if busy != 0 || frames < 0 || frames != copied {
                return fail(JOURNAL);
            }
        }
        Ok(())
    })
}

#[cfg(windows)]
fn private_copy(
    storage: Option<&Storage>,
    root: &Path,
    db: fs::File,
    wal: bool,
    shm: bool,
    validate: impl FnOnce(&Connection, &Path, &mut [(&str, fs::File)]) -> Result<()>,
) -> Result<Snapshot> {
    let mut inputs = vec![("db.sqlite", db)];
    if wal {
        inputs.push(("db.sqlite-wal", guard(&root.join("db.sqlite-wal"))?));
    }
    if shm {
        inputs.push(("db.sqlite-shm", guard(&root.join("db.sqlite-shm"))?));
    }
    let scratch_root = paths::directory(&std::env::temp_dir())?;
    if scratch_root.starts_with(root)
        || storage.is_some_and(|s| {
            s.libraries().any(|lib| scratch_root.starts_with(&lib.path))
                || s.protected_controls()
                    .iter()
                    .any(|p| scratch_root.starts_with(p))
        })
    {
        return fail(CONFLICT);
    }
    let mut scratch = Scratch::new(&scratch_root)?;
    let build = || -> Result<_> {
        let mut fingerprints = vec![];
        for (name, input) in &mut inputs {
            // SHM is evidence for the commit boundary and consent. Never let
            // SQLite read a pre-existing index in either scratch directory.
            let hash = if *name == "db.sqlite-shm" {
                transfer::digest(input)?
            } else {
                scratch.copy(input, name)?
            };
            fingerprints.push((
                name.to_string(),
                paths::identity(&root.join(*name))?,
                hex::encode(hash),
            ));
        }
        let conn = existing(&scratch.dir)?;
        validate(&conn, &scratch.dir, &mut inputs)?;
        Ok((conn, fingerprints))
    };
    match build() {
        Ok((conn, fingerprints)) => Ok(Snapshot {
            conn,
            fingerprints,
            scratch: Some(scratch),
            _guards: inputs.into_iter().map(|(_, f)| f).collect(),
        }),
        Err(error) => scratch.finish(Err(error)),
    }
}

#[cfg(all(test, windows))]
#[test]
fn scratch_cleanup_reports_sharing_violations_and_preserves_unowned_files() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("db.sqlite");
    fs::write(&source, b"fixture").unwrap();
    let mut input = fs::File::open(&source).unwrap();
    let original = "storageWalIndexAbsent|TFW1 w=4152 s=-1 p=4096 i=-1 f=1 c=1 b=0";
    for blocked in [true, false] {
        let mut scratch = Scratch::new(fixture.path()).unwrap();
        scratch.copy(&mut input, "db.sqlite").unwrap();
        scratch.copy(&mut input, "db.sqlite-wal").unwrap();
        let db = scratch.dir.join("db.sqlite");
        let wal = scratch.dir.join("db.sqlite-wal");
        let other = scratch.dir.join("unrelated");
        fs::write(&other, b"sentinel").unwrap();
        let held = if blocked {
            Some(
                fs::OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .open(&db)
                    .unwrap(),
            )
        } else {
            fs::rename(&db, scratch.dir.join("saved")).unwrap();
            fs::write(&db, b"replacement").unwrap();
            None
        };
        let err = scratch.finish::<()>(fail(original)).unwrap_err();
        assert_eq!(err.to_string(), format!("storageScratchCleanup|{original}"));
        assert!(!wal.exists());
        drop(held);
        assert_eq!(
            fs::read(&db).unwrap(),
            if blocked {
                &b"fixture"[..]
            } else {
                &b"replacement"[..]
            }
        );
        assert_eq!(fs::read(other).unwrap(), b"sentinel");
        assert_eq!(fs::read(&source).unwrap(), b"fixture");
    }
}
