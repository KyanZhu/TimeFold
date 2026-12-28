use super::*;
use rusqlite::OptionalExtension;
use std::io::{self, Read};

pub(super) fn known_tables(db: &Connection) -> Result<bool> {
    let reference = Connection::open_in_memory()?;
    db::migrations::run(&reference)?;
    let mut points = true;
    for table in [
        "folders",
        "files",
        "snapshots",
        "cas_refs",
        "app_settings",
        "folder_points",
        "point_objects",
    ] {
        let sql = "SELECT sql FROM sqlite_schema WHERE name=? AND type='table'";
        let expected = reference.query_row(sql, [table], |r| r.get::<_, String>(0))?;
        if db
            .query_row(sql, [table], |r| r.get::<_, String>(0))
            .optional()?
            != Some(expected)
        {
            if matches!(table, "folder_points" | "point_objects") {
                points = false;
            } else {
                return fail(FORMAT);
            }
        }
    }
    Ok(points)
}

#[derive(Default)]
pub(super) struct Blob {
    pub path: PathBuf,
    pub size: u64,
    pub problem: Option<&'static str>,
    duplicate_damage: bool,
    extra_pins: bool,
}

impl Blob {
    pub fn stream(&self) -> Result<Box<dyn Read>> {
        paths::check_components(&self.path)?;
        if !paths::plain(&self.path)?.is_file() {
            return Err(changed());
        }
        let file = snapshot::guard(&self.path)?;
        Ok(if self.path.extension().is_some_and(|s| s == "zst") {
            Box::new(zstd::Decoder::new(file)?)
        } else {
            Box::new(file)
        })
    }

    fn verify(&mut self, root: &Path, hash: &str, size: u64, seal: &mut Sha256) -> Result<()> {
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            self.problem = Some("invalidHash");
            return Ok(());
        }
        let raw = root
            .join("cas")
            .join(&hash[..2])
            .join(&hash[2..4])
            .join(hash);
        let mut good = None;
        let mut damaged = false;
        for path in [raw.with_extension("zst"), raw] {
            paths::check_components(&path)?;
            if !path.try_exists()? {
                continue;
            }
            if !paths::plain(&path)?.is_file() {
                return fail(CONFLICT);
            }
            self.path = path;
            seal.update(paths::identity(&self.path)?);
            seal.update(transfer::digest(fs::File::open(&self.path)?)?);
            let mut actual = Sha256::new();
            let read = self.stream().and_then(|data| {
                Ok(io::copy(
                    &mut data.take(size.saturating_add(1)),
                    &mut actual,
                )?)
            });
            match read {
                Ok(n) if hex::encode(actual.finalize()) == hash => {
                    good = Some((self.path.clone(), n));
                }
                Err(AppError::Io(e)) if matches!(e.raw_os_error(), Some(32 | 33)) => {
                    return Err(e.into())
                }
                _ => damaged = true,
            }
        }
        if let Some((path, n)) = good {
            self.path = path;
            self.size = n;
            self.duplicate_damage = damaged;
        } else {
            self.problem = Some(if damaged { "damaged" } else { "missing" });
        }
        Ok(())
    }
}

fn scan_complete(db: &Connection, folder: &repo::Folder) -> Result<bool> {
    // Replace this isolated adapter with watcher::scan::is_complete at integration.
    let key = format!("file_scan.v1.{}", folder.id);
    let Some(value) = repo::get_setting(db, &key)? else {
        return Ok(false);
    };
    let Ok(data) = serde_json::from_str::<serde_json::Value>(&value) else {
        return Ok(false);
    };
    let total = data["total"].as_u64();
    Ok(
        !matches!(folder.config.trigger, crate::config::BackupTrigger::Manual)
            && data["folder_id"] == folder.id
            && data["created_at"] == folder.created_at
            && data["generation"].as_u64().is_some_and(|v| v > 0)
            && data["status"] == "complete"
            && total.is_some()
            && data["scanned"].as_u64() == total
            && data["succeeded"].as_u64() == total
            && data["skipped"] == 0
            && data["failed"] == 0,
    )
}

pub(super) fn inspect(
    s: &Storage,
    db: &Connection,
    report: &mut Report,
    seal: &mut Sha256,
    points: bool,
) -> Result<BTreeMap<String, Blob>> {
    // Orphan records are never copied. Identify them even when a missing
    // parent prevents assigning the failure to a particular project.
    if report.isolation.is_none() {
        for row in db.prepare("PRAGMA foreign_key_check")?.query_map([], |r| {
            Ok(format!(
                "{} #{} → {}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?
            ))
        })? {
            report.issues.push(row?);
        }
    }
    let mut blobs = BTreeMap::new();
    let extra = if points {
        "UNION ALL SELECT content_hash FROM point_objects"
    } else {
        ""
    };
    let mut refs = db.prepare(&format!(
        "WITH pins AS (SELECT content_hash FROM snapshots {extra})
         SELECT p.content_hash, c.size_bytes, c.ref_count, COUNT(*) FROM pins p
         LEFT JOIN cas_refs c ON c.content_hash=p.content_hash
         WHERE typeof(p.content_hash)='text' GROUP BY p.content_hash ORDER BY p.content_hash"
    ))?;
    let mut rows = refs.query([])?;
    while let Some(row) = rows.next()? {
        let hash: String = row.get(0)?;
        let mut blob = Blob::default();
        blob.verify(&report.source, &hash, row.get(1).unwrap_or_default(), seal)?;
        let pins = row.get::<_, i64>(2).unwrap_or_default();
        let expected = row.get::<_, i64>(3)?;
        blob.extra_pins = points && pins > expected;
        if blob.problem.is_none()
            && (row.get::<_, u64>(1).ok() != Some(blob.size) || pins < expected)
        {
            blob.problem = Some("pins");
        }
        blobs.insert(hash, blob);
    }

    let mut folders = db.prepare("SELECT id,config_json,active,paused FROM folders ORDER BY id")?;
    let mut rows = folders.query([])?;
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        let f = repo::get_folder(db, id)?.ok_or_else(changed)?;
        let mut project = Project {
            id,
            name: f.display_name.clone(),
            path: f.path.clone(),
            archived: !f.active || f.deleted_at.is_some(),
            scan_complete: scan_complete(db, &f)?,
            complete: false,
            versions: vec![],
            points: vec![],
            issues: vec![],
            objects: BTreeSet::new(),
        };
        let path = Path::new(&f.path);
        #[cfg(windows)]
        let local = matches!(path.components().next(), Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_)));
        #[cfg(not(windows))]
        let local = true;
        let unsafe_path = !local
            || !path.is_absolute()
            || path.parent().is_none()
            || path.components().any(|c| match c {
                std::path::Component::ParentDir => true,
                std::path::Component::Normal(name) => {
                    !name.to_str().is_some_and(folder::safe_relative)
                }
                _ => false,
            })
            || paths::check_watch_path(path, &report.source).is_err()
            || report
                .protected
                .iter()
                .any(|p| paths::check_watch_path(path, p).is_err())
            || paths::check_watch_path(path, &receipts(&s.default)).is_err()
            || s.libraries()
                .any(|lib| paths::check_watch_path(path, &lib.path).is_err())
            || s.protected_controls()
                .iter()
                .any(|p| paths::check_watch_path(path, p).is_err())
            || (path.exists() && ignore::check_watch(path).is_err());
        if unsafe_path
            || id <= 0
            || !matches!(row.get::<_, i64>(2), Ok(0 | 1))
            || !matches!(row.get::<_, i64>(3), Ok(0 | 1))
            || serde_json::from_str::<crate::config::FolderConfig>(&row.get::<_, String>(1)?)
                .is_err()
        {
            project.issue("folder", id, f.path);
        } else {
            project.audit(db, &blobs, points)?;
            for h in &project.objects {
                if blobs[h].extra_pins {
                    project.issues.push(Issue {
                        kind: "extraPins",
                        id,
                        detail: h.clone(),
                    });
                }
                if blobs[h].duplicate_damage {
                    project.issues.push(Issue {
                        kind: "duplicate",
                        id,
                        detail: h.clone(),
                    });
                }
            }
        }
        project.complete = report.isolation.is_none()
            && project.available()
            && project.scan_complete
            && project.issues.is_empty();
        report.folders.push(project);
    }
    Ok(blobs)
}

impl Project {
    fn audit(
        &mut self,
        db: &Connection,
        blobs: &BTreeMap<String, Blob>,
        points: bool,
    ) -> Result<()> {
        let mut files = db.prepare(
            "SELECT id,rel_path,current_hash,deleted_at,
             typeof(last_modified)='integer' AND typeof(note) IN ('null','text')
             AND is_binary IN (0,1) AND no_auto_snapshot IN (0,1)
             AND typeof(deleted_at) IN ('integer','null')
             FROM files WHERE folder_id=? ORDER BY id",
        )?;
        let mut rows = files.query([self.id])?;
        let mut versions = db.prepare(
            "SELECT id,content_hash,size_bytes,typeof(source)='text' AND typeof(created_at)='integer'
             AND typeof(delta_bytes)='integer' AND typeof(note) IN ('null','text')
             FROM snapshots WHERE file_id=? ORDER BY id",
        )?;
        while let Some(file) = rows.next()? {
            let file_id = file.get(0)?;
            let path = file.get::<_, String>(1).unwrap_or_default();
            let current = file.get::<_, Option<String>>(2).unwrap_or_default();
            let mut current_saved = false;
            let mut any = false;
            if !folder::safe_relative(&path) || file_id <= 0 || !file.get::<_, bool>(4)? {
                self.issue("file", file_id, path);
                continue;
            }
            let mut versions = versions.query([file_id])?;
            while let Some(row) = versions.next()? {
                let id = row.get(0)?;
                let hash = row.get::<_, String>(1).unwrap_or_default();
                let reason = check(blobs, &hash, row.get(2).ok());
                if id <= 0 || reason.is_some() || !row.get::<_, bool>(3)? {
                    self.issue(reason.unwrap_or("version"), id, format!("{path} · {hash}"));
                    continue;
                }
                any = true;
                current_saved |= current.as_ref() == Some(&hash);
                self.objects.insert(hash);
                self.versions.push(id);
            }
            if !any
                || (current.is_some() && !current_saved && file.get::<_, Option<i64>>(3)?.is_none())
            {
                self.issue("current", file_id, path);
            }
        }

        if !points {
            self.issue("unknownPoints", self.id, "");
            return Ok(());
        }
        let mut points =
            db.prepare("SELECT id FROM folder_points WHERE folder_id=? ORDER BY id")?;
        for id in points.query_map([self.id], |r| r.get::<_, i64>(0))? {
            let id = id?;
            let Ok((complete, entries)) = folder::recovery_manifest(db, self.id, id) else {
                self.issue("manifest", id, "");
                continue;
            };
            let mut failed = false;
            for (hash, size) in &entries {
                if let Some(reason) = check(blobs, hash, Some(*size)) {
                    self.issue("point", id, format!("{reason} · {hash}"));
                    failed = true;
                }
            }
            if id <= 0 {
                self.issue("manifest", id, "");
                continue;
            }
            if failed {
                continue;
            }
            if !complete {
                self.issue("excluded", id, "");
            }
            self.points.push(id);
            self.objects
                .extend(entries.into_iter().map(|(hash, _)| hash));
        }
        if !self.available() {
            self.issue("empty", self.id, "");
        }
        Ok(())
    }
}

fn check(blobs: &BTreeMap<String, Blob>, hash: &str, size: Option<u64>) -> Option<&'static str> {
    let Some(blob) = blobs.get(hash) else {
        return Some("missing");
    };
    blob.problem
        .or_else(|| (Some(blob.size) != size).then_some("size"))
}
