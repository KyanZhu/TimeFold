//! The default data directory is the stable control location. Each committed
//! record is immutable. Only the latest record names the writable library.
use crate::{db, watcher::ignore, AppError};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

mod commands;
pub(crate) mod paths;
mod transfer;
pub use commands::*;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, AppError>;
const LOG: &str = ".storage-v1";
const MARKER: &str = "cas/.library-id";
const KEY: &str = "storage_library_id";
const NONEMPTY: &str = "Choose an empty folder / 请选择空目录";
const CHANGED: &str = "Storage changed or unavailable / 存储已变化或不可用";

fn fail<T>(msg: impl Into<String>) -> Result<T> {
    Err(AppError::Other(msg.into()))
}
fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = fs::File::create_new(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

fn probe(dir: &Path) -> Result<()> {
    let path = dir.join(format!(".write-check-{}", new_id()));
    let mut f = fs::File::create_new(&path)?;
    let result = f.write_all(b"storage").and_then(|_| f.sync_all());
    drop(f);
    fs::remove_file(path)?;
    result?;
    Ok(())
}

fn existing(path: &Path) -> Result<Connection> {
    for name in [
        "db.sqlite",
        "db.sqlite-wal",
        "db.sqlite-shm",
        "db.sqlite-journal",
        "activity.log",
    ] {
        let file = path.join(name);
        paths::check_components(&file)?;
        if file.try_exists()? && !paths::plain(&file)?.is_file() {
            return fail(CHANGED);
        }
    }
    Ok(Connection::open_with_flags(
        path.join("db.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?)
}

fn tag(conn: &Connection, path: &Path, id: &str) -> Result<()> {
    write_new(&path.join(MARKER), id.as_bytes())?;
    paths::sync_dir(&path.join("cas"))?;
    db::repo::set_setting(conn, KEY, id)?;
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(crate) struct Library {
    pub path: PathBuf,
    id: String,
    default: bool,
}

impl Library {
    pub(crate) fn check(&self) -> Result<()> {
        let marker = self.path.join(MARKER);
        paths::check_components(&marker)?;
        if !paths::plain(&marker)?.is_file()
            || !paths::plain(&self.path.join("db.sqlite"))?.is_file()
            || fs::read_to_string(marker)? != self.id
        {
            return fail(CHANGED);
        }
        Ok(())
    }

    fn open(&self) -> Result<Connection> {
        self.check()?;
        if paths::free(&self.path)? == 0 {
            return fail("Disk full / 磁盘已满");
        }
        let conn = existing(&self.path)?;
        if db::repo::get_setting(&conn, KEY)?.as_deref() != Some(&self.id) {
            return fail(CHANGED);
        }
        // Never reconstruct missing history tables in a configured library.
        conn.prepare("SELECT 1 FROM folders,files,snapshots,cas_refs,folder_points,point_objects,folder_point_notes LIMIT 0")?;
        db::migrations::run(&conn)?;
        if conn.is_readonly(rusqlite::DatabaseName::Main)? {
            return fail("Read-only database / 数据库只读");
        }
        // Fail early on a read-only or full destination before allowing scans.
        probe(&self.path.join("cas"))?;
        Ok(conn)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    source: PathBuf,
    source_id: String,
    target: PathBuf,
    default: bool,
    id: String,
    directory_id: String,
    bytes: u64,
    free: u64,
}

impl Plan {
    fn library(&self) -> Library {
        Library {
            path: self.target.clone(),
            default: self.default,
            id: self.id.clone(),
        }
    }
    fn check(&self, storage: &Storage, conn: &Connection) -> Result<(u64, u64)> {
        let active = &storage.record.active;
        if active.path != self.source
            || active.id != self.source_id
            || storage.history.iter().any(|lib| lib.id == self.id)
            || Uuid::parse_str(&self.id)
                .map(|id| id.to_string())
                .ok()
                .as_ref()
                != Some(&self.id)
        {
            return fail(CHANGED);
        }
        active.check()?;
        let dir = if self.default {
            if active.default
                || self.target != storage.default.join(format!("library-{}", self.id))
                || self.target.try_exists()?
            {
                return fail(CHANGED);
            }
            &storage.default
        } else {
            if self.target.parent().is_none()
                || paths::directory(&self.target)? != self.target
                || paths::overlaps(&storage.default, &self.target)
                || storage
                    .history
                    .iter()
                    .any(|library| paths::overlaps(&library.path, &self.target))
                || paths::overlaps(&receipts(&storage.default), &self.target)
                || ignore::is_protected(&self.target)
                || !ignore::protected_prefixes_in(&self.target).is_empty()
            {
                return fail("Overlaps protected storage / 与受保护的存储路径重叠");
            }
            if fs::read_dir(&self.target)?.next().is_some() {
                return fail(NONEMPTY);
            }
            &self.target
        };
        if paths::identity(dir)? != self.directory_id {
            return fail(CHANGED);
        }
        paths::check_watches(conn, &self.target)?;
        let bytes = transfer::estimate(&self.source, conn)?;
        let free = paths::free(dir)?;
        capacity(bytes, free)?;
        Ok((bytes, free))
    }
}

fn capacity(bytes: u64, free: u64) -> Result<()> {
    if free < bytes.saturating_add(16 * 1024 * 1024) {
        return fail(format!("Insufficient space, plus 16 MiB reserve / 空间不足，另需预留 16 MiB ({bytes} B / {free} B)"));
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
enum Phase {
    Preparing { fresh: bool },
    Ready,
    Queued(Plan),
    Copying(Plan),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
struct Record {
    active: Library,
    phase: Phase,
}

pub struct Storage {
    default: PathBuf,
    seq: usize,
    history: Vec<Library>,
    record: Record,
}

// A separate high-water mark detects a missing default directory or a
// restored, older log. Receipts never select a library or trigger a copy.
fn receipts(default: &Path) -> PathBuf {
    let mut name = default.as_os_str().to_os_string();
    name.push(".storage-activations");
    name.into()
}

impl Storage {
    fn check_receipts(&self) -> Result<()> {
        let dir = receipts(&self.default);
        paths::check_components(&dir)?;
        fs::create_dir_all(&dir)?;
        paths::sync_dir(dir.parent().unwrap())?;
        let mut count = 0;
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|s| s == "tmp") {
                continue;
            }
            paths::plain(&path)?;
            count += 1;
        }
        if count > self.history.len() || count + 1 < self.history.len() {
            return fail(CHANGED);
        }
        for (i, library) in self.history.iter().enumerate() {
            let path = dir.join(format!("{i:012}.json"));
            if i < count {
                if &serde_json::from_slice::<Library>(&fs::read(path)?)? != library {
                    return fail(CHANGED);
                }
            } else {
                let temp = dir.join(format!("{}.tmp", new_id()));
                write_new(&temp, &serde_json::to_vec(library)?)?;
                paths::publish(&temp, &path)?;
            }
        }
        Ok(())
    }

    fn read(default: &Path) -> Result<Option<Self>> {
        let log = default.join(LOG);
        paths::check_components(&log)?;
        if !log.try_exists()? {
            return Ok(None);
        }
        let mut entries = Vec::new();
        for entry in fs::read_dir(&log)? {
            let path = entry?.path();
            if path.extension().is_some_and(|s| s == "tmp") {
                continue;
            }
            paths::plain(&path)?;
            entries.push(path);
        }
        entries.sort();
        let mut history = vec![];
        let mut record = None;
        for (seq, path) in entries.iter().enumerate() {
            if path != &log.join(format!("{seq:012}.json")) {
                return fail("Incomplete storage log / 存储记录不完整");
            }
            let next: Record = serde_json::from_slice(&fs::read(path)?)?;
            if history.last() != Some(&next.active) {
                if history.is_empty() && (next.active.path != default || !next.active.default) {
                    return fail(CHANGED);
                }
                if history
                    .iter()
                    .any(|lib: &Library| lib.path == next.active.path || lib.id == next.active.id)
                {
                    return fail(CHANGED);
                }
                if let Some(Record {
                    phase: Phase::Copying(plan),
                    ..
                }) = &record
                {
                    if plan.library() != next.active {
                        return fail(CHANGED);
                    }
                } else if !history.is_empty() {
                    return fail(CHANGED);
                }
                history.push(next.active.clone());
            }
            record = Some(next);
        }
        Ok(record.map(|record| Self {
            default: default.into(),
            seq: entries.len(),
            history,
            record,
        }))
    }

    fn commit(&mut self, active: Library, phase: Phase) -> Result<()> {
        let log = self.default.join(LOG);
        paths::directory(&log)?;
        let temp = log.join(format!("{}.tmp", new_id()));
        let record = Record { active, phase };
        write_new(&temp, &serde_json::to_vec_pretty(&record)?)?;
        paths::publish(&temp, &log.join(format!("{:012}.json", self.seq)))?;
        self.seq += 1;
        if self.history.last() != Some(&record.active) {
            self.history.push(record.active.clone());
        }
        self.record = record;
        Ok(())
    }

    fn phase(&mut self, phase: Phase) -> Result<()> {
        self.commit(self.record.active.clone(), phase)
    }

    fn bootstrap(default: PathBuf) -> Result<Self> {
        let db_path = default.join("db.sqlite");
        let cas = default.join("cas");
        paths::check_components(&cas)?;
        paths::check_components(&db_path)?;
        paths::check_components(&default.join(MARKER))?;
        if default.join(MARKER).try_exists()? {
            return fail("Missing storage log / 存储记录丢失");
        }
        let fresh = !db_path.try_exists()?;
        if fresh {
            for entry in fs::read_dir(&default)? {
                if entry?.file_name() != LOG {
                    return fail("Missing database / 缺少数据库");
                }
            }
        }
        if !fresh {
            let conn = existing(&default)?;
            conn.prepare("SELECT 1 FROM folders,files,snapshots,cas_refs,app_settings LIMIT 0")?;
            if !paths::plain(&cas)?.is_dir() || db::repo::get_setting(&conn, KEY)?.is_some() {
                return fail(CHANGED);
            }
        }
        let active = Library {
            path: default.clone(),
            default: true,
            id: new_id(),
        };
        fs::create_dir_all(default.join(LOG))?;
        paths::sync_dir(&default)?;
        let mut storage = Self {
            default,
            seq: 0,
            history: vec![],
            record: Record {
                active,
                phase: Phase::Ready,
            },
        };
        storage.phase(Phase::Preparing { fresh })?;
        Ok(storage)
    }

    fn finish_setup(&mut self, fresh: bool) -> Result<()> {
        if self.seq != 1 || self.record.active.path != self.default {
            return fail(CHANGED);
        }
        let db_path = self.default.join("db.sqlite");
        let cas = self.default.join("cas");
        paths::check_components(&self.default.join(MARKER))?;
        if fresh {
            if !db_path.try_exists()? {
                fs::File::create_new(&db_path)?;
            }
            fs::create_dir_all(&cas)?;
        } else if !paths::plain(&cas)?.is_dir() {
            return fail(CHANGED);
        }
        let conn = existing(&self.default)?;
        if !fresh {
            conn.prepare("SELECT 1 FROM folders,files,snapshots,cas_refs,app_settings LIMIT 0")?;
        }
        db::migrations::run(&conn)?;
        let id = &self.record.active.id;
        let marker = self.default.join(MARKER);
        if !marker.try_exists()? {
            write_new(&marker, id.as_bytes())?;
            paths::sync_dir(&cas)?;
        }
        self.record.active.check()?;
        if db::repo::get_setting(&conn, KEY)?.is_some_and(|v| v != *id) {
            return fail(CHANGED);
        }
        db::repo::set_setting(&conn, KEY, id)?;
        self.phase(Phase::Ready)
    }

    fn plan(&self, conn: &Connection, chosen: Option<PathBuf>) -> Result<Plan> {
        let id = new_id();
        let (target, default, directory_id) = if let Some(path) = chosen {
            let real = paths::directory(&path)?;
            let identity = paths::identity(&real)?;
            (real, false, identity)
        } else {
            (
                self.default.join(format!("library-{id}")),
                true,
                paths::identity(&self.default)?,
            )
        };
        let mut plan = Plan {
            source: self.record.active.path.clone(),
            source_id: self.record.active.id.clone(),
            id,
            target,
            default,
            directory_id,
            bytes: 0,
            free: 0,
        };
        (plan.bytes, plan.free) = plan.check(self, conn)?;
        Ok(plan)
    }

    fn queue(&mut self, conn: &Connection, plan: Plan) -> Result<()> {
        if self.record.phase != Phase::Ready {
            return fail(CHANGED);
        }
        plan.check(self, conn)?;
        probe(if plan.default {
            &self.default
        } else {
            &plan.target
        })?;
        self.phase(Phase::Queued(plan))
    }

    // Only during startup, before AppState, scans, cleanup, or any IPC writer.
    // Once copying begins, a crash must not retry into a partial directory.
    fn resume(&mut self, mut conn: Connection) -> Result<(Connection, Option<Notice>)> {
        let plan = match self.record.phase.clone() {
            Phase::Preparing { .. } => return fail(CHANGED),
            Phase::Ready => return Ok((conn, None)),
            Phase::Copying(plan) => {
                self.phase(Phase::Ready)?;
                return Ok((
                    conn,
                    Some(Notice::new(plan, Some("Interrupted / 迁移中断".into()))),
                ));
            }
            Phase::Queued(plan) => plan,
        };
        self.phase(Phase::Copying(plan.clone()))?;
        let lock = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let result = plan
            .check(self, &lock)
            .and_then(|_| transfer::transfer(&self.record.active, &plan));
        match result {
            Ok(dest) => {
                // Last fallible action. If publication is ambiguous, abort
                // startup. Only reading the log again can decide the winner.
                self.commit(plan.library(), Phase::Ready)?;
                Ok((dest, Some(Notice::new(plan, None))))
            }
            Err(error) => {
                drop(lock);
                self.record.active.check()?;
                self.phase(Phase::Ready)?;
                Ok((conn, Some(Notice::new(plan, Some(error.to_string())))))
            }
        }
    }

    pub(crate) fn start(default: &Path) -> Result<(Self, Connection, Option<Notice>)> {
        paths::check_components(default)?;
        let pin = receipts(default);
        paths::check_components(&pin)?;
        if pin.try_exists()? && !default.join(LOG).try_exists()? {
            return fail("Missing storage log / 存储记录丢失");
        }
        fs::create_dir_all(default)?;
        let default = paths::directory(default)?;
        let mut storage = match Self::read(&default)? {
            Some(storage) => storage,
            None if pin.try_exists()? => return fail(CHANGED),
            None => Self::bootstrap(default)?,
        };
        if let Phase::Preparing { fresh } = storage.record.phase {
            if pin.try_exists()? {
                return fail(CHANGED);
            }
            storage.finish_setup(fresh)?;
        }
        storage.check_receipts()?;
        let active = &storage.record.active;
        let conn = active
            .open()
            .map_err(|e| AppError::Other(format!("{} — {e}", active.path.display())))?;
        if active.path != storage.default {
            paths::check_watches(&conn, &active.path)?;
        }
        let (conn, notice) = storage.resume(conn)?;
        if notice.is_some() {
            storage.check_receipts()?;
        }
        Ok((storage, conn, notice))
    }
}
