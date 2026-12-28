//! Self-contained libraries launch through whole. Keep the v1 controller
//! parser for verified upgrades. Its bootstrap and resume paths are test fixtures.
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

mod choice;
use choice::{choice_dir, Origins};
mod commands;
mod defaults;
pub(crate) mod paths;
#[cfg(windows)]
pub(crate) mod restart;
mod select;
mod transfer;
pub mod trash;
mod whole;
pub(crate) use select::recover::Session as RecoverySession;
pub use select::Selection;
#[cfg(test)]
mod select_tests;
pub use commands::*;
#[cfg(all(test, windows))]
mod restart_tests;
#[cfg(test)]
mod return_tests;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, AppError>;
const LOG: &str = ".storage-v1";
const COPYING: &str = ".storage-copying";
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

    fn check_source(&self) -> Result<()> {
        self.check().map_err(|e| {
            AppError::Other(format!(
                "Verify source database and marker / 核对源库及标识 {} / {}: {e}",
                self.path.join("db.sqlite").display(),
                self.path.join(MARKER).display()
            ))
        })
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
            || storage.libraries().any(|lib| lib.id == self.id)
            || Uuid::parse_str(&self.id)
                .map(|id| id.to_string())
                .ok()
                .as_ref()
                != Some(&self.id)
        {
            return fail(CHANGED);
        }
        active.check_source()?;
        let dir = if self.default {
            // A pre-upgrade queued plan must keep its exact approved target.
            let legacy = storage.preferred != storage.default
                && matches!(&storage.record.phase, Phase::Copying(plan) if plan == self)
                && self.target == storage.default.join(format!("library-{}", self.id));
            if legacy {
                if active.default
                    || self.target.try_exists()?
                    || paths::identity(&storage.default)? != self.directory_id
                {
                    return fail(CHANGED);
                }
                storage.default.clone()
            } else {
                let (target, dir, identity) = storage.destination(&self.id)?;
                if target != self.target || identity != self.directory_id {
                    return fail(CHANGED);
                }
                dir
            }
        } else {
            if self.target.parent().is_none()
                || paths::directory(&self.target)? != self.target
                || paths::overlaps(&storage.default, &self.target)
                || storage
                    .protected_controls()
                    .iter()
                    .any(|p| paths::overlaps(p, &self.target))
                || storage
                    .libraries()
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
            if paths::identity(&self.target)? != self.directory_id {
                return fail(CHANGED);
            }
            self.target.clone()
        };
        paths::check_watches(conn, &self.target, paths::LibraryUse::NewDestination)?;
        let bytes = transfer::estimate(&self.source, conn).map_err(|e| {
            AppError::Other(format!(
                "Inventory / 读取源库 {}: {e}",
                self.source.display()
            ))
        })?;
        let free = paths::free(&dir).map_err(|e| {
            AppError::Other(format!("Free space / 检查可用空间 {}: {e}", dir.display()))
        })?;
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
    Unresolved,
    Selecting(Selection),
    Queued(Plan),
    Copying(Plan),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
struct Record {
    active: Library,
    phase: Phase,
    // Preserve soft-deleted history after a reconnect, also across migrations.
    #[serde(default)]
    preserve_history: bool,
}

pub struct Storage {
    whole: Option<whole::Local>,
    default: PathBuf,
    preferred: PathBuf,
    // Path hint only. Consult its journal only on explicit selection.
    legacy: Option<PathBuf>,
    seq: usize,
    history: Vec<Library>,
    // Derived only from the last successful selection, never from a path
    // recorded by the external installation.
    controller: Option<String>,
    origins: Option<Box<Origins>>,
    incomplete: Vec<String>,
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
    // Run before SQLite can recover or remove a sidecar, before migrations,
    // activation receipt repair, registration of AppState or any watches.
    #[cfg(windows)]
    fn check_before_open(root: &Path) -> Result<()> {
        paths::check_components(root)?;
        let db = root.join("db.sqlite");
        paths::check_components(&db)?;
        let identity = (paths::identity(root)?, paths::identity(&db)?);
        select::check_closed_wal(root)
            .map_err(|error| AppError::Other(select::conflict_error(error)))?;
        if identity != (paths::identity(root)?, paths::identity(&db)?) {
            return fail("storageSelectionChanged");
        }
        Ok(())
    }

    #[cfg(test)]
    fn check_receipts(&self) -> Result<()> {
        self.receipts_match(true)
    }

    fn receipts_match(&self, repair: bool) -> Result<()> {
        if self.whole.is_some() {
            return self.local_records();
        }
        let dir = receipts(&self.default);
        paths::check_components(&dir)?;
        if repair {
            fs::create_dir_all(&dir)?;
            paths::sync_dir(dir.parent().unwrap())?;
        }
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
            if i < count || !repair {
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
        Self::read_log(default, false)
    }

    fn read_log(default: &Path, choice: bool) -> Result<Option<Self>> {
        Self::parse_log(default, choice, default)
    }

    // Only the read-only inspector may compare a relocated journal
    // against its recorded origin. Never use that origin for filesystem I/O.
    fn parse_log(default: &Path, choice: bool, recorded_root: &Path) -> Result<Option<Self>> {
        let mut origins = None;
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
        let mut controller = None;
        let mut record: Option<Record> = None;
        let mut incomplete = vec![];
        for (seq, path) in entries.iter().enumerate() {
            if path != &log.join(format!("{seq:012}.json")) {
                return fail("Incomplete storage log / 存储记录不完整");
            }
            let next: Record = serde_json::from_slice(&fs::read(path)?)?;
            if choice && history.is_empty() {
                // Attempts are not activations. Only a verified target
                // following its exact confirmed request can start history.
                match (&next.phase, record.as_ref().map(|r| &r.phase)) {
                    (Phase::Selecting(plan), None | Some(Phase::Unresolved))
                        if plan.conflict.is_some()
                            && plan.recovery
                            && plan.target == next.active =>
                    {
                        origins = plan.conflict.clone();
                        record = Some(next);
                        continue;
                    }
                    (Phase::Unresolved, Some(Phase::Selecting(_))) => {
                        record = Some(next);
                        continue;
                    }
                    (Phase::Ready, Some(Phase::Selecting(plan)))
                        if plan.activation() == &next.active && next.preserve_history =>
                    {
                        ()
                    }
                    _ => return fail(CHANGED),
                }
            } else if matches!(next.phase, Phase::Unresolved)
                || matches!(&next.phase, Phase::Selecting(plan) if plan.conflict.is_some())
            {
                return fail(CHANGED);
            }
            if let Some(Record {
                phase: Phase::Copying(plan),
                active,
                ..
            }) = &record
            {
                if active == &next.active {
                    incomplete.push(plan.id.clone());
                }
            }
            if history.last() != Some(&next.active) {
                if !choice
                    && history.is_empty()
                    && (next.active.path != recorded_root || !next.active.default)
                {
                    return fail(CHANGED);
                }
                let valid = match &record {
                    Some(Record {
                        phase: Phase::Selecting(plan),
                        active,
                        ..
                    }) => {
                        plan.source == *active
                            && plan.activation() == &next.active
                            && next.phase == Phase::Ready
                            && next.preserve_history
                    }
                    Some(Record {
                        phase: Phase::Copying(plan),
                        ..
                    }) => {
                        plan.library() == next.active
                            && !history.iter().any(|lib: &Library| {
                                lib.path == next.active.path || lib.id == next.active.id
                            })
                    }
                    None => true,
                    Some(_) => false,
                };
                if !valid {
                    return fail(CHANGED);
                }
                controller = match record.as_ref().map(|r| &r.phase) {
                    Some(Phase::Selecting(plan)) => plan.controller_pin(),
                    _ => None,
                };
                history.push(next.active.clone());
            }
            record = Some(next);
        }
        Ok(record.map(|record| Self {
            whole: None,
            default: default.into(),
            preferred: default.into(),
            legacy: None,
            seq: entries.len(),
            history,
            controller,
            origins,
            incomplete,
            record,
        }))
    }

    fn checked_log(&self) -> Result<PathBuf> {
        let log = self.default.join(LOG);
        paths::directory(&log).map_err(|e| {
            AppError::Other(format!(
                "Locate activation log. Restore access to the original folder and retry / 定位存储记录失败，请恢复原目录访问权限后重试 {}: {e}",
                log.display()
            ))
        })
    }

    fn commit(&mut self, active: Library, phase: Phase) -> Result<()> {
        let log = self.checked_log()?;
        let temp = log.join(format!("{}.tmp", new_id()));
        let preserve_history = self.record.preserve_history
            || (self.record.active != active && matches!(self.record.phase, Phase::Selecting(_)));
        let record = Record {
            active,
            phase,
            preserve_history,
        };
        write_new(&temp, &serde_json::to_vec_pretty(&record)?)?;
        paths::publish(&temp, &log.join(format!("{:012}.json", self.seq)))?;
        self.seq += 1;
        if let Phase::Copying(plan) = &self.record.phase {
            if record.active == self.record.active {
                self.incomplete.push(plan.id.clone());
            }
        }
        if (!self.resolving() || record.phase == Phase::Ready)
            && self.history.last() != Some(&record.active)
        {
            self.controller = match &self.record.phase {
                Phase::Selecting(plan) => plan.controller_pin(),
                _ => None,
            };
            self.history.push(record.active.clone());
        }
        self.record = record;
        Ok(())
    }

    fn phase(&mut self, phase: Phase) -> Result<()> {
        self.commit(self.record.active.clone(), phase)
    }

    #[cfg(test)]
    fn bootstrap(default: PathBuf) -> Result<Self> {
        let db_path = default.join("db.sqlite");
        let cas = default.join("cas");
        paths::check_components(&cas)?;
        paths::check_components(&db_path)?;
        paths::check_components(&default.join(MARKER))?;
        paths::check_components(&default.join(COPYING))?;
        if default.join(COPYING).try_exists()? {
            return fail("Unfinished migration / 迁移尚未完成");
        }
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
            #[cfg(windows)]
            Self::check_before_open(&default)?;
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
            whole: None,
            preferred: default.clone(),
            legacy: None,
            default,
            seq: 0,
            history: vec![],
            controller: None,
            origins: None,
            incomplete: vec![],
            record: Record {
                active,
                phase: Phase::Ready,
                preserve_history: false,
            },
        };
        storage.phase(Phase::Preparing { fresh })?;
        Ok(storage)
    }

    #[cfg(test)]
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
        self.record.active.check_source()?;
        if self.whole.is_some() {
            self.local_ready(conn)?;
        } else {
            self.checked_log()?;
        }
        let id = new_id();
        let (target, default, directory_id) = if let Some(path) = chosen {
            let real = paths::directory(&path).map_err(|e| {
                AppError::Other(format!(
                    "Open selected folder / 打开所选目录 {}: {e}",
                    path.display()
                ))
            })?;
            let identity = paths::identity(&real).map_err(|e| {
                AppError::Other(format!(
                    "Identify selected folder / 识别所选目录 {}: {e}",
                    real.display()
                ))
            })?;
            (real, false, identity)
        } else {
            let (target, _, identity) = self.destination(&id).map_err(|e| {
                AppError::Other(format!(
                    "Default destination / 准备默认位置 {}: {e}",
                    self.preferred.display()
                ))
            })?;
            (target, true, identity)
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
        (plan.bytes, plan.free) = plan.check(self, conn).map_err(|e| {
            AppError::Other(format!(
                "Check migration / 检查迁移 {} → {}: {e}",
                plan.source.display(),
                plan.target.display()
            ))
        })?;
        Ok(plan)
    }

    fn queue(&mut self, conn: &Connection, plan: Plan) -> Result<()> {
        if self.record.phase != Phase::Ready {
            return fail(CHANGED);
        }
        if self.whole.is_some() {
            self.local_ready(conn)?;
        }
        plan.check(self, conn)?;
        let writable = if plan.default {
            self.destination(&plan.id)?.1
        } else {
            plan.target.clone()
        };
        probe(&writable).map_err(|e| {
            AppError::Other(format!(
                "Write check / 检查写入权限 {}: {e}",
                writable.display()
            ))
        })?;
        if self.whole.is_some() {
            return self.request(conn, Phase::Queued(plan));
        }
        self.phase(Phase::Queued(plan))
    }

    // Only during startup, before AppState, scans, cleanup, or any IPC writer.
    // Once copying begins, a crash must not retry into a partial directory.
    #[cfg(test)]
    fn resume(&mut self, mut conn: Connection) -> Result<(Connection, Option<Notice>)> {
        let plan = match self.record.phase.clone() {
            Phase::Preparing { .. } | Phase::Unresolved | Phase::Selecting(_) => {
                return fail(CHANGED)
            }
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
                // If publication or finalization is ambiguous, abort
                // startup. Only reading the log again can decide the winner.
                self.commit(plan.library(), Phase::Ready)?;
                transfer::finish_copy(&self.record.active)?;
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

    #[cfg(test)]
    pub(crate) fn start(default: &Path) -> Result<(Self, Connection, Option<Notice>)> {
        Self::start_at(default, default)
    }

    #[cfg(test)]
    fn start_at(default: &Path, preferred: &Path) -> Result<(Self, Connection, Option<Notice>)> {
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
        storage.preferred = preferred.to_path_buf();
        if let Phase::Preparing { fresh } = storage.record.phase {
            if pin.try_exists()? {
                return fail(CHANGED);
            }
            #[cfg(windows)]
            if storage.default.join("db.sqlite").try_exists()? {
                Self::check_before_open(&storage.default)?;
            } else {
                for name in [
                    "db.sqlite-wal",
                    "db.sqlite-shm",
                    "db.sqlite-journal",
                    MARKER,
                ] {
                    if storage.default.join(name).try_exists()? {
                        return fail("storageRecordsInvalid");
                    }
                }
            }
            storage.finish_setup(fresh)?;
        }
        Self::open_recorded(storage)
    }

    #[cfg(test)]
    fn open_recorded(mut storage: Self) -> Result<(Self, Connection, Option<Notice>)> {
        storage.check_external_controller()?;
        // Startup selections intentionally do not open the failed source.
        // Their destination still goes through activate() and revalidation.
        #[cfg(windows)]
        if !matches!(&storage.record.phase, Phase::Selecting(plan) if plan.recovery) {
            let active = &storage.record.active;
            active.check_source()?;
            Self::check_before_open(&active.path)?;
        }
        storage.check_receipts()?;
        if let Phase::Selecting(plan) = storage.record.phase.clone() {
            return storage.resume_selection(plan);
        }
        let active = &storage.record.active;
        let conn = active
            .open()
            .map_err(|e| AppError::Other(format!("{} — {e}", active.path.display())))?;
        // The journal may have been published just before an interrupted
        // migration exited. Only its committed destination can finish the copy.
        if storage.history.len() > 1 || storage.origins.is_some() {
            transfer::finish_copy(active)?;
        }
        if active.path != storage.default {
            paths::check_watches(&conn, &active.path, paths::LibraryUse::Reopen)?;
        }
        let (conn, notice) = storage.resume(conn)?;
        if notice.is_some() {
            storage.check_receipts()?;
        }
        Ok((storage, conn, notice))
    }
}
