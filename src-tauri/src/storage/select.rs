//! Reconnect a closed, tagged library in place. Never run schema creation,
//! recovery, a write probe, or a SQLite WAL reader against a preview.
use super::*;

const BUSY: &str = "Database in use or not cleanly closed. Close all instances and recover any journals in the original installation / 数据库被占用或未正常关闭，请退出所有实例，在原安装环境恢复日志";
const FORMAT: &str = "Incompatible library. A complete tagged TimeFold library with the current schema is required / 版本不兼容，需要带标识且结构与当前版本一致的完整 TimeFold 备份库";
const ROOT: &str = "Choose the library root with db.sqlite and cas/.library-id / 请选择包含 db.sqlite 和 cas/.library-id 的完整备份库根目录";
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
    identity: Vec<String>,
    digest: String,
    folders: usize,
    watching: usize,
    versions: i64,
    points: i64,
    notes: i64,
    latest: Option<i64>,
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

fn compatible(conn: &Connection) -> Result<()> {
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

fn closed(root: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Deny write/delete opens while reading the immutable snapshot.
        options.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
    }
    let guard = options
        .open(root.join("db.sqlite"))
        .map_err(|e| AppError::Other(format!("{BUSY}: {e}")))?;
    for sidecar in ["db.sqlite-wal", "db.sqlite-shm", "db.sqlite-journal"] {
        if fs::symlink_metadata(root.join(sidecar))
            .err()
            .map_or(true, |e| e.kind() != std::io::ErrorKind::NotFound)
        {
            return fail(BUSY);
        }
    }
    Ok(guard)
}

// Conflict UI uses stable message keys, without disclosing paths or
// displaying the bilingual diagnostic twice on the startup screen.
pub(super) fn conflict_error(error: AppError) -> String {
    let text = error.to_string();
    let key = if text.starts_with("storage") {
        return text;
    } else if text.starts_with(BUSY) {
        "storageLocked"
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

impl Storage {
    // Only offer the startup escape hatch for an offline active library with
    // an intact journal and receipts. Never bootstrap during recovery.
    pub(super) fn recovery(control: &Path, preferred: &Path) -> Result<Self> {
        let control = paths::directory(control)?;
        let mut storage = Self::read(&control)?.ok_or_else(|| AppError::Other(CHANGED.into()))?;
        storage.preferred = preferred.to_owned();
        storage.for_recovery()
    }

    pub(super) fn for_recovery(self) -> Result<Self> {
        let storage = self;
        storage.receipts_match(false)?;
        if storage.record.phase != Phase::Ready || !storage.offline()? {
            return fail(
                "Restore the original drive and storage records first / 请先恢复原磁盘与存储记录",
            );
        }
        Ok(storage)
    }

    fn offline(&self) -> Result<bool> {
        Ok(!self.record.active.path.join("db.sqlite").try_exists()?)
    }

    fn candidate(&self, root: &Path, source: Option<&Connection>) -> Result<Library> {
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
                    || (generation.is_none() && paths::overlaps(root, &self.preferred))))
        {
            return fail(CONFLICT);
        }
        paths::check_components(&root.join(COPYING))?;
        if root.join(COPYING).try_exists()? {
            return fail("Unfinished migration / 迁移尚未完成");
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
        } else if root != self.default
            && (root.join(LOG).try_exists()? || receipts(root).try_exists()?)
        {
            return fail("Another installation controls this library / 此库含有另一套存储控制记录");
        }
        if let Some(conn) = source {
            self.record.active.check_source()?;
            paths::check_watches(conn, root, paths::LibraryUse::NewDestination)?;
        } else if !resolving && !self.offline()? {
            return fail(CHANGED);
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
            if lib.id == id && lib.path != root && lib.path.try_exists()? {
                return fail(CONFLICT);
            }
        }
        Ok(Library {
            path: root.to_owned(),
            id,
            default: known.is_some_and(|lib| lib.default) || root == self.preferred,
        })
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
            for control in self.protected_controls() {
                paths::check_watch_path(path, &control)?;
            }
            for lib in self.libraries() {
                paths::check_watch_path(path, &lib.path)?;
            }
            if path.exists() {
                ignore::check_watch(path).map_err(AppError::Other)?;
            }
        }
        let folders = db::repo::monitored_folders(conn)?;
        transfer::verify_existing(conn, root)?;
        let count = |sql| conn.query_row(sql, [], |r| r.get::<_, i64>(0));
        Ok(Selection {
            source: if self.resolving() { target.clone() } else { self.record.active.clone() },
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

    fn preview_closed(&self, root: &Path, source: Option<&Connection>) -> Result<Selection> {
        let root = paths::directory(root)?;
        let target = self.candidate(&root, source)?;
        let _guard = closed(&root)?;
        let before = identity(&root)?;
        let mut uri = tauri::Url::from_file_path(root.join("db.sqlite"))
            .map_err(|_| AppError::Other(ROOT.into()))?;
        uri.set_query(Some("immutable=1&mode=ro"));
        let conn = Connection::open_with_flags(
            uri.as_str(),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )?;
        conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
        let plan = self.inspect(&conn, target, source.is_none())?;
        if plan.identity != before || paths::free(&root)? == 0 {
            return fail(CHANGED);
        }
        Ok(plan)
    }

    pub(super) fn preview_selection(
        &self,
        root: &Path,
        source: Option<&Connection>,
    ) -> Result<Selection> {
        if self.resolving() && self.record.phase == Phase::Unresolved && source.is_none() {
            return self.preview_closed(root, None);
        }
        if self.record.phase != Phase::Ready {
            return fail("Pending storage operation / 存储操作尚未完成");
        }
        self.receipts_match(false)?;
        self.preview_closed(root, source).map_err(|e| {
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
        if self.preview_selection(&plan.target.path, source)? != plan {
            return fail(REPLACED);
        }
        if self.resolving() {
            return self.queue_choice(plan);
        }
        self.phase(Phase::Selecting(plan))
    }

    pub(super) fn activate(
        &self,
        plan: &Selection,
        source: Option<&Connection>,
    ) -> Result<Connection> {
        let root = &plan.target.path;
        if self.preview_closed(root, source)? != *plan {
            return fail(REPLACED);
        }
        let mut conn = existing(root)?;
        conn.busy_timeout(std::time::Duration::ZERO)?;
        conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA locking_mode=EXCLUSIVE; PRAGMA synchronous=FULL;")?;
        if conn.is_readonly(rusqlite::DatabaseName::Main)? {
            return fail("Read-only database / 数据库只读");
        }
        // Keep this same exclusive connection through publication and IPC.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Exclusive)
            .map_err(|e| AppError::Other(format!("{BUSY}: {e}")))?;
        if self.inspect(&tx, plan.target.clone(), source.is_none())? != *plan {
            return fail(REPLACED);
        }
        plan.target.check()?;
        probe(&root.join("cas"))?;
        // Activation reuses this verified connection without running startup
        // migrations. Preserve stopped history on the very first open too.
        tx.execute(
            "UPDATE folders SET active=0, paused=0, deleted_at=NULL WHERE deleted_at IS NOT NULL",
            [],
        )?;
        tx.execute("UPDATE folders SET paused=active WHERE paused<>active", [])?;
        tx.commit()?;
        Ok(conn)
    }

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
            self.activate(&plan, source.as_ref())
        })();
        let conn = match verified {
            Ok(conn) => {
                self.commit(plan.target, Phase::Ready)?;
                self.check_receipts()?;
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
