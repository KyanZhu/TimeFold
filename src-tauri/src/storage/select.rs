//! Reconnect a closed library. Only an explicitly approved independent
//! copy may be activated when the original has a WAL.
use super::*;
pub(crate) mod recover;
mod snapshot;
#[cfg(windows)]
pub(super) use snapshot::{check_closed_wal, finish_scratch};

const BUSY: &str = "Database in use. Quit other instances from the tray and retry / 数据库被占用，请从托盘退出其他实例后重试";
const ACCESS: &str =
    "Check file and directory permissions and retry / 请检查文件和目录的访问权限后重试";
const JOURNAL: &str = "Cannot verify the complete WAL. Preserve all files and recover a consistent backup before retrying / 无法验证完整的 WAL，请保留全部文件，恢复一致的备份后重试";
const ORPHAN: &str = "SHM without WAL. Keep all files and restore a matching backup before retrying / 仅有 SHM，缺少 WAL，请保留全部文件，恢复匹配的备份后重试";
const INVALID: &str = "SQLite verification failed. Preserve the files and restore a complete backup before retrying / SQLite 校验失败，请保留全部文件并恢复完整备份后重试";
const ROLLBACK: &str = "Rollback journal present. Preserve all files and recover in the original environment before retrying / 存在回滚日志，请保留全部文件并在原环境恢复后重试";
const SPACE: &str = "Not enough space for a verified copy. Free space and retry / 没有足够空间创建校验副本，请释放空间后重试";
const FORMAT: &str = "Incompatible library. A complete tagged TimeFold library with the current schema is required / 版本不兼容，需要带标识且结构与当前版本一致的完整 TimeFold 备份库";
const ROOT: &str = "Choose the library root with db.sqlite and cas/.library-id / 请选择包含 db.sqlite 和 cas/.library-id 的完整备份库根目录";
const FOREIGN: &str = "Another installation controls this library / 此库含有另一套存储控制记录";
const CONFLICT: &str = "Conflicting library path or identity / 备份库路径或标识冲突";
const REPLACED: &str =
    "Library changed since preview. Check it again / 预览后备份库已变化，请重新检查";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub(super) source: Library,
    pub(super) target: Library,
    pub(super) recovery: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) conflict: Option<Box<Origins>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wal: Option<Box<WalCopy>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    controller: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocked_source: Option<String>,
    identity: Vec<String>,
    digest: String,
    folders: usize,
    watching: usize,
    versions: i64,
    points: i64,
    notes: i64,
    latest: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
struct WalCopy {
    copy: Library,
    parent: String,
    files: Vec<(String, String, String)>,
    bytes: u64,
}

impl Selection {
    pub(super) fn controller_pin(&self) -> Option<String> {
        if self.wal.is_some() {
            None
        } else {
            self.controller.clone()
        }
    }

    pub(super) fn activation(&self) -> &Library {
        self.wal.as_ref().map_or(&self.target, |w| &w.copy)
    }
}

fn identity(root: &Path) -> Result<Vec<String>> {
    ["", "db.sqlite", "cas", MARKER]
        .iter()
        .map(|name| paths::identity(&root.join(name)))
        .collect()
}

fn schema(conn: &Connection) -> Result<Vec<String>> {
    let mut statement =
        conn.prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY type, name")?;
    let rows = statement.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn compatible(conn: &Connection) -> Result<()> {
    // No reliable version tag in legacy databases. Compare the full DDL,
    // including triggers, to an isolated build of this release's schema.
    let reference = Connection::open_in_memory()?;
    db::migrations::run(&reference)?;
    if conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? != 0
        || conn.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))? != 0
        || schema(conn)? != schema(&reference)?
    {
        return fail(FORMAT);
    }
    Ok(())
}

fn classify(error: AppError) -> AppError {
    use rusqlite::ErrorCode::*;
    let message = match &error {
        #[cfg(windows)]
        AppError::Io(e) if matches!(e.raw_os_error(), Some(32 | 33)) => BUSY,
        #[cfg(windows)]
        AppError::Io(e) if matches!(e.raw_os_error(), Some(39 | 112)) => SPACE,
        AppError::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied => ACCESS,
        AppError::Database(e) => match e.sqlite_error_code() {
            Some(DatabaseBusy | DatabaseLocked) => BUSY,
            Some(PermissionDenied | ReadOnly) => ACCESS,
            Some(DiskFull) => SPACE,
            Some(DatabaseCorrupt | NotADatabase) => INVALID,
            _ => return error,
        },
        _ => return error,
    };
    AppError::Other(format!("{message}: {error}"))
}

// Keep detailed diagnostics (including WAL counters) for unclassified errors.
pub(super) fn selection_error(error: AppError) -> AppError {
    let error = classify(error);
    let text = error.to_string();
    let key = if text.ends_with(ROOT) {
        "storageChooseRoot"
    } else if text.ends_with(CONFLICT) {
        "storageOverlap"
    } else if text.ends_with(REPLACED) || text.ends_with(CHANGED) {
        "storageSelectionChanged"
    } else if text.ends_with(FOREIGN) {
        "storageForeignControl"
    } else if text.contains(BUSY) {
        "storageLocked"
    } else if text.contains(ACCESS) {
        "storageAccessDenied"
    } else {
        return error;
    };
    AppError::Other(key.into())
}

// Conflict UI uses stable message keys, without disclosing paths or
// displaying the bilingual diagnostic twice on the startup screen.
pub(super) fn conflict_error(error: AppError) -> String {
    let error = classify(error);
    let text = error.to_string();
    let key = if text.starts_with("storage") {
        return text;
    } else if text.starts_with(BUSY) {
        "storageLocked"
    } else if text.starts_with(ACCESS) {
        "storageAccessDenied"
    } else if text.starts_with(SPACE) {
        "storageCopySpace"
    } else if text.starts_with(JOURNAL) {
        "storageWalUnverified"
    } else if text.starts_with(ORPHAN) {
        "storageWalMissing"
    } else if text.starts_with(INVALID) || text.starts_with("SQLite integrity") {
        "storageDatabaseInvalid"
    } else if text.starts_with(ROLLBACK) {
        "storageRollbackJournal"
    } else if text.starts_with("Unfinished migration") {
        "storageOperationPending"
    } else if text.starts_with("Overlaps")
        || text.starts_with("Storage and watched")
        || text.starts_with(CONFLICT)
        || text.starts_with("Link")
        || text.starts_with("Hard link")
    {
        "storageOverlap"
    } else if text.starts_with(FORMAT) {
        "storageIncompatible"
    } else if text.starts_with(ROOT)
        || text.starts_with("Local drive unavailable")
        || matches!(error, AppError::Io(ref e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        "storageRootMissing"
    } else if text.starts_with(REPLACED) || text.starts_with(CHANGED) {
        "storageSelectionChanged"
    } else {
        "storageVerificationFailed"
    };
    key.into()
}

fn closed_installation(root: &Path) -> Result<(Library, Vec<u8>)> {
    // A separate choice journal supersedes the default controller. Do
    // not infer which library won or follow its paths on another machine.
    let choice = choice_dir(root);
    for path in [&choice, &receipts(&choice)] {
        paths::check_components(path)?;
        if path.try_exists()? {
            return fail("storageForeignControl");
        }
    }
    recover::foreign_source(root, &mut Vec::new()).map_err(|e| match classify(e) {
        AppError::Other(s)
            if s.starts_with(BUSY) || s.starts_with(ACCESS) || s.starts_with("storage") =>
        {
            AppError::Other(s)
        }
        _ => AppError::Other("storageRecordsInvalid".into()),
    })
}

impl Storage {
    pub(super) fn check_binding(&self) -> Result<()> {
        // Check a private WAL view before any SQLite write, including the
        // checkpoint normally performed when closing the last connection.
        #[cfg(windows)]
        snapshot::retry_scratch();
        let lib = &self.record.active;
        let before = identity(&lib.path)?;
        snapshot::reader(self, &lib.path, true)
            .and_then(|view| {
                view.use_view(|view| {
                    let db = &view.conn;
                    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
                    compatible(db)?;
                    if !view.fingerprints.is_empty() {
                        transfer::database_hash(db)?;
                    }
                    whole::verify(db, lib, true)
                })
            })
            .map_err(|e| AppError::Other(conflict_error(e)))?;
        if identity(&lib.path)? != before {
            return fail("storageSelectionChanged");
        }
        Ok(())
    }

    pub(super) fn check_external_controller(&self) -> Result<()> {
        if let Some(expected) = &self.controller {
            let path = &self.record.active.path;
            // A detached drive or renamed installation must not strand the
            // picker. Its absence never authorizes opening the old path.
            if !paths::watch_drive_available(path)? || !path.try_exists()? {
                return Ok(());
            }
            let (lib, seal) = closed_installation(path)?;
            if lib.id != self.record.active.id || &hex::encode(seal) != expected {
                return fail("storageRecordsInvalid");
            }
        }
        Ok(())
    }

    pub(super) fn for_recovery(self) -> Result<Self> {
        let storage = self;
        storage.receipts_match(false)?;
        if storage.record.phase != Phase::Ready {
            return fail("storageOperationPending");
        }
        if !storage.offline()? {
            return fail("storageOriginalPresent");
        }
        Ok(storage)
    }

    fn offline(&self) -> Result<bool> {
        if self.whole.is_some() && self.record.active.id.is_empty() {
            return Ok(true);
        }
        Ok(!paths::watch_drive_available(&self.record.active.path)?
            || !self.record.active.path.join("db.sqlite").try_exists()?)
    }

    fn candidate(&self, root: &Path, source: Option<&Connection>) -> Result<Library> {
        self.checked_candidate(root, source).map(|(lib, _)| lib)
    }

    fn checked_candidate(
        &self,
        root: &Path,
        source: Option<&Connection>,
    ) -> Result<(Library, Option<String>)> {
        let mut controller = None;
        let whole_target = whole::present(root)?;
        let known = self.libraries().find(|lib| lib.path == root);
        let generation = self.original_generation(root);
        let resolving = self.resolving();
        if root.parent().is_none()
            || (!resolving && paths::overlaps(root, &self.record.active.path))
            || self
                .protected_controls()
                .iter()
                .any(|p| (p != root || generation.is_none()) && paths::overlaps(root, p))
            || paths::overlaps(root, &receipts(&self.default))
            || self
                .libraries()
                .any(|lib| lib.path != root && paths::overlaps(&lib.path, root))
            || ((resolving || known.is_none())
                && (ignore::is_protected(root)
                    || !ignore::protected_prefixes_in(root).is_empty()
                    || (generation.is_none()
                        && (self.whole.is_none() || root != self.preferred)
                        && paths::overlaps(root, &self.preferred))))
        {
            return fail(CONFLICT);
        }
        paths::check_components(&root.join(COPYING))?;
        if root.join(COPYING).try_exists()? {
            return fail("Unfinished migration / 迁移尚未完成");
        }
        if !whole_target {
            paths::check_components(&root.join(LOG))?;
            paths::check_components(&receipts(root))?;
        }
        if let Some(seq) = generation.filter(|n| *n > 0) {
            let saved = Self::read(root)?.ok_or_else(|| AppError::Other(CHANGED.into()))?;
            saved.receipts_match(false)?;
            if saved.seq != seq
                || saved.record.phase != Phase::Ready
                || known != saved.history.first()
            {
                return fail(CONFLICT);
            }
        } else if !whole_target
            && root != self.default
            && (root.join(LOG).try_exists()? || receipts(root).try_exists()?)
        {
            // Only a complete, closed default installation still pointing at
            // this database is eligible. Its recorded paths are never followed.
            let (local, seal) = closed_installation(root)?;
            controller = Some((local.id, hex::encode(seal)));
        }
        if let Some(conn) = source {
            self.record.active.check_source()?;
            paths::check_watches(conn, root, paths::LibraryUse::NewDestination)?;
        }
        for name in ["db.sqlite", MARKER] {
            let path = root.join(name);
            paths::check_components(&path)?;
            if !path.try_exists()? || !paths::plain(&path)?.is_file() {
                return fail(if name == MARKER && resolving {
                    "storageMarkerMissing"
                } else {
                    ROOT
                });
            }
        }
        let id = fs::read_to_string(root.join(MARKER))?;
        if Uuid::parse_str(&id).map(|v| v.to_string()).ok().as_ref() != Some(&id) {
            return fail(FORMAT);
        }
        if self.incomplete.contains(&id)
            || self
                .origins
                .as_ref()
                .is_some_and(|o| o.incomplete.contains(&id))
        {
            return fail("Unfinished migration / 迁移尚未完成");
        }
        if self.libraries().any(|lib| lib.path == root && lib.id != id) {
            return fail(CONFLICT);
        }
        for lib in self.libraries() {
            if lib.id == id
                && lib.path != root
                && paths::watch_drive_available(&lib.path)?
                && lib.path.try_exists()?
            {
                return fail(CONFLICT);
            }
        }
        if controller.as_ref().is_some_and(|(pin, _)| pin != &id) {
            return fail(CHANGED);
        }
        Ok((
            Library {
                path: root.to_owned(),
                id,
                default: known.is_some_and(|lib| lib.default) || root == self.preferred,
            },
            controller.map(|(_, seal)| seal),
        ))
    }

    fn inspect(&self, conn: &Connection, target: Library, recovery: bool) -> Result<Selection> {
        let root = &target.path;
        compatible(conn)?;
        if db::repo::get_setting(conn, KEY)?.as_ref() != Some(&target.id) {
            return fail(
                "Database and content store identities differ / 数据库与备份内容标识不一致",
            );
        }
        let digest = hex::encode(transfer::database_hash(conn)?);
        for row in conn
            .prepare("SELECT config_json, path FROM folders")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        {
            let (config, path) = row?;
            serde_json::from_str::<crate::config::FolderConfig>(&config)
                .map_err(|_| AppError::Other(FORMAT.into()))?;
            // A stopped path can still be a restore target. Include legacy
            // soft deletions even before activation converts them to archives.
            let path = Path::new(&path);
            if !path.is_absolute()
                || path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return fail(CONFLICT);
            }
            paths::check_watch_path(path, root)?;
            paths::check_watch_path(path, &receipts(&self.default))?;
            paths::check_watch_path(path, &receipts(root))?;
            for control in self.protected_controls() {
                paths::check_watch_path(path, &control)?;
            }
            for lib in self.libraries() {
                paths::check_watch_path(path, &lib.path)?;
            }
            if paths::watch_drive_available(path)? && path.exists() {
                ignore::check_watch(path).map_err(AppError::Other)?;
            }
        }
        // Object hashes alone cannot establish that the saved versions are
        // safe to export or that their recorded lengths match their pins.
        for path in conn
            .prepare("SELECT rel_path FROM files")?
            .query_map([], |r| r.get::<_, String>(0))?
        {
            if !crate::snapshot::folder::safe_relative(&path?) {
                return fail(INVALID);
            }
        }
        if conn
            .prepare(
                "SELECT 1 FROM snapshots s JOIN cas_refs c USING(content_hash)
             WHERE s.size_bytes<>c.size_bytes OR s.size_bytes<0
                OR typeof(s.size_bytes)<>'integer' OR typeof(s.note) NOT IN ('null','text')
                OR typeof(s.created_at)<>'integer' OR typeof(s.source)<>'text'",
            )?
            .exists([])?
        {
            return fail(INVALID);
        }
        let folders = db::repo::monitored_folders(conn)?;
        transfer::verify_existing(conn, root)?;
        let count = |sql| conn.query_row(sql, [], |r| r.get::<_, i64>(0));
        Ok(Selection {
            wal: None,
            controller: None,
            blocked_source: None,
            source: if self.resolving() { target.clone() } else if self.record.active.id.is_empty() {
                Library{path:self.whole.as_ref().and_then(|l|l.remembered.clone()).unwrap_or_else(||self.preferred.clone()),..self.record.active.clone()}
            } else { self.record.active.clone() },
            conflict: self.origins.as_ref().filter(|_| self.resolving()).cloned(),
            recovery,
            identity: identity(root)?,
            digest,
            target,
            folders: folders.len(),
            watching: folders.iter().filter(|f| !f.paused).count(),
            versions: count("SELECT count(*) FROM snapshots")?,
            points: count("SELECT count(*) FROM folder_points")?,
            notes: count("SELECT (SELECT count(*) FROM snapshots WHERE note IS NOT NULL)
                + (SELECT count(*) FROM files WHERE note IS NOT NULL)
                + (SELECT count(*) FROM folder_point_notes)")?,
            latest: conn.query_row("SELECT max(created_at) FROM (SELECT created_at FROM snapshots UNION ALL SELECT created_at FROM folder_points)", [], |r| r.get(0))?,
        })
    }

    fn preview_closed(
        &self,
        root: &Path,
        source: Option<&Connection>,
        approved: Option<&WalCopy>,
    ) -> Result<(Selection, snapshot::Snapshot)> {
        let root = paths::directory(root)?;
        let (target, controller) = self.checked_candidate(&root, source)?;
        let (watches, blocked_source) = self.source_watches(source, &root)?;
        if controller.is_some() {
            if let Some(db) = source {
                paths::check_watches(db, &receipts(&root), paths::LibraryUse::NewDestination)?;
            }
            for path in &watches {
                paths::check_watch_path(path, &receipts(&root))?;
            }
        }
        let before = identity(&root)?;
        let view = snapshot::open(self, &root)?;
        let conn = &view.conn;
        conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
        compatible(conn)?;
        if whole::present(&root)? {
            whole::verify(conn, &target, false)?;
        } else {
            whole::no_binding(conn)?;
            if self.whole.is_some() && controller.is_none() {
                return fail("storageRecordsMissing");
            }
        }
        if self.whole.is_some() && controller.is_some() && view.fingerprints.is_empty() {
            capacity(transfer::estimate(&root, conn)?, paths::free(&root)?)
                .map_err(|_| AppError::Other(SPACE.into()))?;
        }
        let mut plan = self.inspect(conn, target, source.is_none())?;
        plan.controller = controller;
        plan.blocked_source = blocked_source;
        if !view.fingerprints.is_empty() {
            let id = approved.map_or_else(new_id, |w| w.copy.id.clone());
            if Uuid::parse_str(&id).map(|v| v.to_string()).ok().as_ref() != Some(&id)
                || plan.target.id == id
                || self.libraries().any(|lib| lib.id == id)
            {
                return fail(CONFLICT);
            }
            let path = root.with_file_name(format!("TimeFold-recovered-{id}"));
            paths::check_components(&path)?;
            if path.try_exists()?
                || paths::overlaps(&path, &self.preferred)
                || paths::overlaps(&path, &self.default)
                || paths::overlaps(&path, &receipts(&self.default))
                || self
                    .protected_controls()
                    .iter()
                    .any(|p| paths::overlaps(p, &path))
                || self
                    .libraries()
                    .any(|lib| paths::overlaps(&lib.path, &path))
                || ignore::is_protected(&path)
                || !ignore::protected_prefixes_in(&path).is_empty()
            {
                return fail(CONFLICT);
            }
            if let Some(active) = source {
                paths::check_watches(active, &path, paths::LibraryUse::NewDestination)?;
            }
            for row in conn
                .prepare("SELECT path FROM folders")?
                .query_map([], |r| r.get::<_, String>(0))?
            {
                paths::check_watch_path(Path::new(&row?), &path)?;
            }
            for watch in &watches {
                paths::check_watch_path(watch, &path)?;
            }
            let bytes = transfer::estimate(&root, conn)?;
            let parent = root.parent().ok_or_else(|| AppError::Other(ROOT.into()))?;
            if capacity(bytes, paths::free(parent)?).is_err() {
                return fail(SPACE);
            }
            plan.wal = Some(Box::new(WalCopy {
                copy: Library {
                    path,
                    id,
                    default: false,
                },
                parent: paths::identity(parent)?,
                files: view.fingerprints.clone(),
                bytes,
            }));
        }
        if plan.identity != before || paths::free(&root)? == 0 {
            return fail(CHANGED);
        }
        Ok((plan, view))
    }

    pub(super) fn preview_selection(
        &self,
        root: &Path,
        source: Option<&Connection>,
    ) -> Result<Selection> {
        if let Some(choice) = self.manual_choice(root, source)? {
            let plan = choice.preview(root, None, None)?;
            if let Some(db) = source {
                paths::check_watches(
                    db,
                    &plan.activation().path,
                    paths::LibraryUse::NewDestination,
                )?;
            }
            return Ok(plan);
        }
        self.preview(root, source, None)
    }

    fn preview(
        &self,
        root: &Path,
        source: Option<&Connection>,
        approved: Option<&WalCopy>,
    ) -> Result<Selection> {
        let read = || {
            self.preview_closed(root, source, approved)
                .and_then(|(plan, view)| view.finish(Ok(plan)))
                .map_err(classify)
        };
        if self.resolving() && self.record.phase == Phase::Unresolved && source.is_none() {
            return read();
        }
        if self.record.phase != Phase::Ready {
            return fail("Pending storage operation / 存储操作尚未完成");
        }
        self.receipts_match(false)?;
        read().map_err(|e| {
            if matches!(&e, AppError::Other(s) if s.starts_with("storage")) {
                return e;
            }
            AppError::Other(format!(
                "Cannot verify library / 无法校验备份库 {}: {e}",
                root.display()
            ))
        })
    }

    pub(super) fn queue_selection(
        &mut self,
        plan: Selection,
        source: Option<&Connection>,
    ) -> Result<()> {
        if let Some(mut choice) = self.manual_choice(&plan.target.path, source)? {
            if let Some(db) = source {
                paths::check_watches(
                    db,
                    &plan.activation().path,
                    paths::LibraryUse::NewDestination,
                )?;
            }
            return choice.queue_selection(plan, None);
        }
        self.ready_for_review()?;
        self.check_external_controller()?;
        if self.preview(&plan.target.path, source, plan.wal.as_deref())? != plan {
            return fail(REPLACED);
        }
        if self.resolving() {
            return self.queue_choice(plan);
        }
        if self.whole.is_some() {
            if let Some(db) = source {
                return self.request(db, Phase::Selecting(plan));
            }
            let conn = self.activate(&plan, None)?;
            if plan.wal.is_some() {
                whole::finish(plan.activation())?;
            }
            self.publish_local(plan.activation(), &conn)?;
            return Ok(());
        }
        self.phase(Phase::Selecting(plan))
    }

    pub(super) fn activate(
        &self,
        plan: &Selection,
        source: Option<&Connection>,
    ) -> Result<Connection> {
        let (mut expected, view) =
            self.preview_closed(&plan.target.path, source, plan.wal.as_deref())?;
        if expected != *plan {
            return fail(REPLACED);
        }
        let root = &plan.activation().path;
        // These pins describe the input, not a potential WAL copy. They
        // were just compared above and are checked again before the write.
        expected.controller = None;
        expected.blocked_source = None;
        let _source_guards;
        let _root;
        let mut conn = if let Some(wal) = expected.wal.take() {
            // Only here, after confirmation and startup revalidation, may
            // the new sibling be created. Never open the original for write.
            fs::create_dir(root)?;
            _root = paths::pin(root)?;
            let copied = transfer::copy_verified(&plan.target.path, root, &view.conn);
            let ((db, _), guards) = view.release(copied)?;
            _source_guards = guards;
            write_new(&root.join(COPYING), wal.copy.id.as_bytes())?;
            write_new(&root.join(MARKER), wal.copy.id.as_bytes())?;
            expected.identity = identity(root)?;
            expected.target.path = root.clone();
            expected.target.default = false;
            if self.resolving() {
                expected.source = expected.target.clone();
            }
            db
        } else {
            _root = paths::pin(root)?;
            view.finish(Ok(()))?;
            existing(root)?
        };
        conn.busy_timeout(std::time::Duration::ZERO)?;
        conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA locking_mode=EXCLUSIVE; PRAGMA synchronous=FULL;")?;
        if conn.is_readonly(rusqlite::DatabaseName::Main)? {
            return fail(ACCESS);
        }
        // Keep this same exclusive connection through publication and IPC.
        if self.whole.is_some() && plan.wal.is_none() && !whole::present(root)? {
            conn.execute_batch("BEGIN EXCLUSIVE; COMMIT;")?;
            if self.inspect(&conn, expected.target.clone(), source.is_none())? != expected {
                return fail(REPLACED);
            }
            let (_, now) = closed_installation(root)?;
            if Some(hex::encode(now)) != plan.controller {
                return fail(REPLACED);
            }
            whole::create(&conn, &expected.target, "upgrade", None)?;
            expected.digest = hex::encode(transfer::database_hash(&conn)?);
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Exclusive)?;
        if self.inspect(&tx, expected.target.clone(), source.is_none())? != expected {
            return fail(REPLACED);
        }
        plan.target.check()?;
        if let Some(seal) = &plan.controller {
            let (_, now) = closed_installation(&plan.target.path)?;
            if &hex::encode(now) != seal {
                return fail(REPLACED);
            }
        }
        if let Some(wal) = &plan.wal {
            wal.copy.check()?;
            db::repo::set_setting(&tx, KEY, &wal.copy.id)?;
            if db::repo::get_setting(&tx, KEY)?.as_ref() != Some(&wal.copy.id) {
                return fail(CHANGED);
            }
        }
        if self.whole.is_some() && plan.wal.is_none() {
            whole::verify(&tx, plan.activation(), false)?;
            whole::bind(&tx, plan.activation())?;
        }
        probe(&root.join("cas"))?;
        // Activation reuses this verified connection without running startup
        // migrations. Preserve stopped history on the very first open too.
        tx.execute(
            "UPDATE folders SET active=0, paused=0, deleted_at=NULL WHERE deleted_at IS NOT NULL",
            [],
        )?;
        tx.execute("UPDATE folders SET paused=active WHERE paused<>active", [])?;
        tx.commit()?;
        if self.whole.is_some() && plan.wal.is_some() {
            let prior = whole::present(&plan.target.path)?.then_some(&plan.target);
            whole::create(&conn, plan.activation(), "wal-copy", prior)?;
        }
        Ok(conn)
    }

    #[cfg(test)]
    pub(super) fn publish_selection(&mut self, plan: &Selection) -> Result<()> {
        self.commit(plan.activation().clone(), Phase::Ready)?;
        if plan.wal.is_some() {
            transfer::finish_copy(plan.activation())?;
        }
        self.check_receipts()
    }

    #[cfg(test)]
    pub(super) fn resume_selection(
        mut self,
        plan: Selection,
    ) -> Result<(Self, Connection, Option<Notice>)> {
        let source = if plan.recovery {
            None
        } else {
            match self.record.active.open() {
                Ok(c) => Some(c),
                Err(e) => {
                    self.phase(Phase::Ready)?;
                    return fail(format!(
                        "Switch cancelled / 切换已取消 {}: {e}",
                        plan.source.path.display()
                    ));
                }
            }
        };
        let mut notice = Notice::selection(&plan);
        // Pin current watch paths while validating and publishing. No worker
        // threads or IPC writers exist yet in this process.
        let verified = (|| {
            if let Some(conn) = &source {
                conn.execute_batch("BEGIN IMMEDIATE")?;
            }
            self.activate(&plan, source.as_ref()).map_err(classify)
        })();
        let conn = match verified {
            Ok(conn) => {
                self.publish_selection(&plan)?;
                conn
            }
            Err(error) => {
                self.phase(Phase::Ready)?;
                let Some(conn) = source else {
                    return fail(format!("Switch failed, original location retained / 切换失败，原位置已保留 {} → {}: {error}",
                        plan.source.path.display(), plan.target.path.display()));
                };
                if !conn.is_autocommit() {
                    conn.execute_batch("ROLLBACK")?;
                }
                notice.error = Some(error.to_string());
                conn
            }
        };
        Ok((self, conn, Some(notice)))
    }
}
