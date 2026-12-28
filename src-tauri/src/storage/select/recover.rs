//! Explicit recovery never queues a switch. Re-open and recheck the complete
//! input for each step. The renderer only holds an opaque one-use ticket.
use super::*;
use crate::{db::repo, snapshot::folder};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

mod audit;
mod output;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Report {
    token: String,
    source: PathBuf,
    isolation: Option<String>,
    issues: Vec<String>,
    folders: Vec<Project>,
    #[serde(skip)]
    seal: Vec<u8>,
    #[serde(skip)]
    protected: Vec<PathBuf>,
    #[serde(skip)]
    watches: Vec<PathBuf>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Project {
    id: i64,
    name: String,
    path: String,
    archived: bool,
    scan_complete: bool,
    complete: bool,
    versions: Vec<i64>,
    points: Vec<i64>,
    issues: Vec<Issue>,
    #[serde(skip)]
    objects: BTreeSet<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
struct Issue {
    kind: &'static str,
    id: i64,
    detail: String,
}

impl Project {
    fn issue(&mut self, kind: &'static str, id: i64, detail: impl Into<String>) {
        self.issues.push(Issue {
            kind,
            id,
            detail: detail.into(),
        });
    }

    fn available(&self) -> bool {
        !self.versions.is_empty() || !self.points.is_empty()
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Destination {
    token: String,
    library: Library,
    ids: BTreeSet<i64>,
    bytes: u64,
    free: u64,
    #[serde(skip)]
    parent: String,
}

struct Review {
    view: snapshot::Snapshot,
    report: Report,
    blobs: BTreeMap<String, audit::Blob>,
}

#[derive(Default)]
pub(crate) struct Session {
    report: Option<Report>,
    plan: Option<Destination>,
    selection: Option<Selection>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Outcome {
    selection: Option<Selection>,
    switch_error: Option<String>,
}

fn changed() -> AppError {
    AppError::Other("storageSelectionChanged".into())
}

// Selection and diagnosis share the same one-level resolver. A partial library at the chosen
// level must never silently select a different tree.
fn diagnostic_root(chosen: &Path) -> Result<PathBuf> {
    let root = paths::directory(chosen)?;
    let index = root.join("history-unknown.json");
    paths::check_components(&index)?;
    if index.try_exists()? {
        return fail("storageEvidenceOnly");
    }
    for path in [
        root.join("db.sqlite"),
        root.join("db.sqlite-wal"),
        root.join("db.sqlite-shm"),
        root.join("db.sqlite-journal"),
        root.join("cas"),
        root.join(LOG),
        root.join(COPYING),
        receipts(&root),
    ] {
        paths::check_components(&path)?;
        if path.try_exists()? {
            return Ok(root);
        }
    }
    let data = root.join("data");
    paths::check_components(&data)?;
    if data.try_exists()? {
        let data = paths::directory(&data)?;
        for path in [data.join("db.sqlite"), data.join(MARKER)] {
            paths::check_components(&path)?;
            if !path.try_exists()? || !paths::plain(&path)?.is_file() {
                return fail(ROOT);
            }
        }
        return Ok(data);
    }
    // An export parent can contain unrelated files. Inspect only the
    // generated child name and its index, never recursively search for a DB.
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("TimeFold-evidence-")
        {
            let index = entry.path().join("history-unknown.json");
            paths::check_components(&index)?;
            if index.try_exists()? {
                return fail("storageEvidenceOnly");
            }
        }
    }
    fail(ROOT)
}

// Keep the journal and receipts local to the selected directory. A path in
// an old installation's record is data, never a request to open that path.
// Neither the parsed Storage nor its activation state escapes this function.
pub(super) fn foreign_source(
    root: &Path,
    protected: &mut Vec<PathBuf>,
) -> Result<(Library, Vec<u8>)> {
    let log = root.join(LOG);
    let pins = receipts(root);
    let mut seal = Sha256::new();
    let mut guards = vec![];
    for dir in [&log, &pins] {
        paths::check_components(dir)?;
        if !dir.try_exists()? {
            return fail("storageRecordsInvalid");
        }
        paths::directory(dir)?;
        seal.update(paths::identity(dir)?);
        let mut files = fs::read_dir(dir)?
            .map(|entry| entry.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        files.sort();
        for file in files {
            if file.extension().is_some_and(|s| s == "tmp") {
                continue;
            }
            if !paths::plain(&file)?.is_file() {
                return fail(CONFLICT);
            }
            let guard = snapshot::guard(&file)?;
            seal.update(paths::identity(&file)?);
            seal.update(transfer::digest(&guard)?);
            guards.push(guard);
        }
    }
    let first = log.join("000000000000.json");
    paths::check_components(&first)?;
    let first: Record = serde_json::from_slice(&fs::read(first)?)?;
    let origin = &first.active.path;
    if !matches!(first.phase, Phase::Preparing { .. })
        || !origin.is_absolute()
        || !first.active.default
        || origin
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return fail("storageRecordsInvalid");
    }
    let other = Storage::parse_log(root, false, origin)?.ok_or_else(changed)?;
    if other.history.first() != Some(&first.active) || other.record.phase != Phase::Ready {
        return fail("storageOperationPending");
    }
    if other.record.active != first.active {
        return fail("storageRecordsInvalid");
    }
    other.receipts_match(false)?;
    protected.push(pins);
    protected.extend(other.history.iter().map(|l| l.path.clone()));
    let local = Library {
        path: root.to_owned(),
        ..first.active
    };
    local.check_source()?;
    Ok((local, seal.finalize().to_vec()))
}

impl Storage {
    // Read the controller and receipts without bootstrapping, repairing, or
    // opening the active DB. The caller must protect every recorded watch.
    pub(crate) fn diagnosis_context(legacy: &Path, local: &Path) -> Result<Self> {
        let (control, preferred) = Self::locations(local)?;
        let mut s = if control == choice_dir(&preferred) {
            match Self::read_choice(legacy, &preferred)? {
                Some(s) if !s.resolving() => s,
                _ => return Self::choice_preview(legacy, &preferred),
            }
        } else {
            Self::read(&control)?.ok_or_else(changed)?
        };
        s.preferred = preferred;
        s.legacy = Some(legacy.into());
        s.ready_for_review()?;
        Ok(s)
    }

    pub(in crate::storage) fn ready_for_review(&self) -> Result<()> {
        if self.whole.is_some() && self.record.phase == Phase::Ready {
            return self.local_records();
        }
        if self.resolving() && self.record.phase == Phase::Unresolved {
            return Ok(());
        }
        if self.record.phase != Phase::Ready {
            return fail("storageOperationPending");
        }
        self.receipts_match(false)?;
        let current = Self::read_log(&self.default, self.origins.is_some())?.ok_or_else(changed)?;
        if current.record != self.record
            || current.seq != self.seq
            || current.history != self.history
            || current.controller != self.controller
            || current.origins != self.origins
            || current.incomplete != self.incomplete
        {
            return Err(changed());
        }
        Ok(())
    }

    // A failed startup can still have a database. Read its paths only from a
    // guarded view; an unproven view must never become the selected database.
    pub(super) fn source_watches(
        &self,
        active: Option<&Connection>,
        root: &Path,
    ) -> Result<(Vec<PathBuf>, Option<String>)> {
        let mut watches = vec![];
        let mut stamp = None;
        if active.is_none()
            && !self.resolving()
            && root != self.record.active.path
            && !self.offline()?
        {
            // The chosen library can differ from the failed startup source.
            // Protect even paused and archived paths in that source. Never
            // infer their locations from the candidate's watch list.
            let current = &self.record.active;
            current.check_source()?;
            let watch_view = match snapshot::reader(self, &current.path, true) {
                #[cfg(windows)]
                Err(AppError::Other(e)) if e.starts_with("storageWal") || e == ORPHAN => {
                    snapshot::evidence(self, &current.path)?
                }
                result => result?,
            };
            watch_view.use_view(|watch_view| {
                let db = &watch_view.conn;
                db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN;")?;
                compatible(db)?;
                if repo::get_setting(db, KEY)?.as_ref() != Some(&current.id) {
                    return fail(CONFLICT);
                }
                let mut proof = Sha256::new();
                proof.update(serde_json::to_vec(&(
                    current,
                    identity(&current.path)?,
                    &watch_view.fingerprints,
                ))?);
                proof.update(transfer::digest(fs::File::open(
                    current.path.join("db.sqlite"),
                )?)?);
                stamp = Some(hex::encode(proof.finalize()));
                for path in db
                    .prepare("SELECT path FROM folders ORDER BY id")?
                    .query_map([], |r| r.get::<_, String>(0))?
                {
                    let path = PathBuf::from(path?);
                    paths::check_watch_path(&path, root)?;
                    watches.push(path);
                }
                Ok(())
            })?;
        }
        Ok((watches, stamp))
    }

    fn review(&self, active: Option<&Connection>, root: &Path, token: String) -> Result<Review> {
        self.ready_for_review()?;
        let root = paths::directory(root)?;
        paths::check_components(&root.join(COPYING))?;
        if !whole::present(&root)? {
            paths::check_components(&root.join(LOG))?;
            paths::check_components(&receipts(&root))?;
        }
        let mut protected = vec![];
        let mut controller = None;
        let (watches, _) = self.source_watches(active, &root)?;
        let source = if !self.resolving() && root == self.record.active.path {
            if active.is_some() {
                return fail(BUSY);
            }
            self.record.active.check_source()?;
            if root.join(COPYING).try_exists()? {
                return fail("storageOperationPending");
            }
            self.record.active.clone()
        } else if !whole::present(&root)?
            && root.join(LOG).try_exists()?
            && root != self.default
            && self.original_generation(&root).is_none()
        {
            // Never update or follow the locations named in a foreign journal.
            if self
                .libraries()
                .any(|lib| paths::overlaps(&lib.path, &root))
                || paths::overlaps(&root, &self.preferred)
                || paths::overlaps(&root, &receipts(&self.default))
                || self
                    .protected_controls()
                    .iter()
                    .any(|p| paths::overlaps(p, &root))
                || ignore::is_protected(&root)
                || !ignore::protected_prefixes_in(&root).is_empty()
                || root.join(COPYING).try_exists()?
            {
                return fail(CONFLICT);
            }
            if let Some(db) = active {
                self.record.active.check_source()?;
                paths::check_watches(db, &root, paths::LibraryUse::NewDestination)?;
            }
            let (local, digest) =
                foreign_source(&root, &mut protected).map_err(|error| match error {
                    AppError::Json(_) => AppError::Other("storageRecordsInvalid".into()),
                    AppError::Other(ref s) if s == CHANGED => {
                        AppError::Other("storageRecordsInvalid".into())
                    }
                    _ => error,
                })?;
            if self.libraries().any(|l| l.id == local.id)
                || self.incomplete.contains(&local.id)
                || self
                    .origins
                    .as_ref()
                    .is_some_and(|o| o.incomplete.contains(&local.id))
            {
                return fail(CONFLICT);
            }
            controller = Some(digest);
            local
        } else {
            // The alternate controller here is only a read-only set of
            // protections. It never writes a choice or queues the source.
            if let Some(choice) = self.manual_choice(&root, active)? {
                choice.candidate(&root, None)?
            } else if self.whole.is_none()
                && active.is_none()
                && self.origins.is_none()
                && !self.offline()?
            {
                let legacy = self.legacy.as_ref().ok_or_else(changed)?;
                let choice = Self::choice_preview(legacy, &self.preferred)?;
                if !choice.resolving() {
                    return Err(changed());
                }
                choice.candidate(&root, None)?
            } else {
                self.candidate(&root, active)?
            }
        };
        if Uuid::parse_str(&source.id)
            .map(|id| id.to_string())
            .ok()
            .as_ref()
            != Some(&source.id)
        {
            return fail(FORMAT);
        }
        let before = identity(&root)?;
        let (view, mut isolation) = match snapshot::reader(self, &root, true) {
            Ok(view) => (view, None),
            #[cfg(windows)]
            Err(AppError::Other(reason)) if reason.starts_with("storageWal") => {
                (snapshot::evidence(self, &root)?, Some(reason))
            }
            #[cfg(windows)]
            Err(AppError::Other(reason)) if reason == ORPHAN => (
                snapshot::evidence(self, &root)?,
                Some("storageWalMissing".into()),
            ),
            Err(e) => return Err(e),
        };
        let db = &view.conn;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN;")?;
        let mut points = true;
        if compatible(db).is_err() {
            // Only parse known, real core tables. Unknown DDL is never run
            // or copied. Even an index-only difference forbids a new library.
            points = audit::known_tables(db)?;
            isolation.get_or_insert_with(|| "storageIncompatible".into());
        }
        if repo::get_setting(db, KEY)?.as_ref() != Some(&source.id) {
            return fail(CONFLICT);
        }
        if db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? != "ok" {
            return fail(INVALID);
        }
        if whole::present(&root)? {
            whole::verify(db, &source, false)?;
        } else {
            whole::no_binding(db)?;
        }
        let mut seal = Sha256::new();
        seal.update(serde_json::to_vec(&(
            &self.record,
            self.seq,
            &self.origins,
            &controller,
            &source,
            &before,
            &view.fingerprints,
        ))?);
        seal.update(transfer::digest(fs::File::open(root.join("db.sqlite"))?)?);
        let mut report = Report {
            token,
            source: root.clone(),
            isolation,
            folders: vec![],
            issues: vec![],
            seal: vec![],
            protected,
            watches,
        };
        let blobs = audit::inspect(self, db, &mut report, &mut seal, points)?;
        source.check()?;
        if before != identity(&root)? {
            return Err(changed());
        }
        report.seal = seal.finalize().to_vec();
        Ok(Review {
            report,
            view,
            blobs,
        })
    }

    fn check_destination(
        &self,
        active: Option<&Connection>,
        report: &Report,
        path: &Path,
    ) -> Result<()> {
        paths::check_components(path)?;
        if path.try_exists()?
            || paths::overlaps(path, &report.source)
            || report
                .protected
                .iter()
                .any(|p| paths::check_watch_path(p, path).is_err())
            || report
                .watches
                .iter()
                .any(|p| paths::check_watch_path(p, path).is_err())
            || paths::overlaps(path, &self.preferred)
            || paths::overlaps(path, &self.default)
            || paths::overlaps(path, &receipts(&self.default))
            || paths::overlaps(path, &choice_dir(&self.preferred))
            || paths::overlaps(path, &receipts(&choice_dir(&self.preferred)))
            || self
                .legacy
                .as_ref()
                .is_some_and(|p| paths::overlaps(p, path) || paths::overlaps(&receipts(p), path))
            || self.libraries().any(|lib| paths::overlaps(path, &lib.path))
            || self
                .protected_controls()
                .iter()
                .any(|p| paths::overlaps(path, p))
            || ignore::is_protected(path)
            || !ignore::protected_prefixes_in(path).is_empty()
        {
            return fail(CONFLICT);
        }
        for parent in path.ancestors().skip(1) {
            if parent.join("db.sqlite").try_exists()?
                || parent.join(MARKER).try_exists()?
                || parent.join(LOG).try_exists()?
                || parent.join(COPYING).try_exists()?
            {
                return fail(CONFLICT);
            }
        }
        for project in &report.folders {
            paths::check_watch_path(Path::new(&project.path), path)?;
        }
        if let Some(db) = active {
            paths::check_watches(db, path, paths::LibraryUse::NewDestination)?;
        }
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Preview {
    Switch(Box<Selection>),
    Recover(Report),
}

impl Session {
    pub(crate) fn choose(
        &mut self,
        s: &Storage,
        active: Option<&Connection>,
        chosen: &Path,
    ) -> Result<Preview> {
        #[cfg(windows)]
        snapshot::retry_scratch();
        *self = Self::default();
        let root = diagnostic_root(chosen)?;
        s.ready_for_review()?;
        s.check_external_controller()?;
        if active.is_some() && root == s.record.active.path {
            return fail("storageOriginalPresent");
        }
        match s.preview_selection(&root, active) {
            Ok(plan) => Ok(Preview::Switch(Box::new(plan))),
            Err(first) => {
                let first = selection_error(first);
                if first.to_string().starts_with("storageScratchCleanup")
                    || matches!(
                        first.to_string().as_str(),
                        "storageLocked"
                            | "storageAccessDenied"
                            | "storageForeignControl"
                            | "storageRecordsMissing"
                            | "storageRecordsInvalid"
                            | "storageOperationPending"
                    )
                {
                    return Err(first);
                }
                let original = active.is_none() && !s.resolving() && root == s.record.active.path;
                // Recheck the very same root. A failed safety check alone is not
                // evidence of damage and must never turn into an offer to copy.
                let report = match s.review(active, &root, new_id()) {
                    Ok(review) => review.view.finish(Ok(review.report))?,
                    Err(e) if original || e.to_string().starts_with("storageScratchCleanup") => {
                        return Err(e)
                    }
                    Err(_) => return Err(first),
                };
                if report.isolation.is_none()
                    && report.issues.is_empty()
                    && !report.folders.iter().any(|f| {
                        f.issues
                            .iter()
                            .any(|i| !matches!(i.kind, "empty" | "excluded"))
                    })
                {
                    if original {
                        return fail("storageOriginalPresent");
                    }
                    return Err(first);
                }
                self.report = Some(report.clone());
                Ok(Preview::Recover(report))
            }
        }
    }

    pub(crate) fn diagnose(
        &mut self,
        s: &Storage,
        active: Option<&Connection>,
        chosen: Option<PathBuf>,
    ) -> Result<Report> {
        *self = Self::default();
        let root = chosen.as_deref().map(diagnostic_root).transpose()?;
        let review = s.review(
            active,
            root.as_deref().unwrap_or(&s.record.active.path),
            new_id(),
        )?;
        let report = review.view.finish(Ok(review.report))?;
        self.report = Some(report.clone());
        Ok(report)
    }

    pub(crate) fn prepare(
        &mut self,
        s: &Storage,
        active: Option<&Connection>,
        token: String,
        parent: PathBuf,
        ids: BTreeSet<i64>,
    ) -> Result<Destination> {
        self.plan = None;
        let report = self
            .report
            .as_ref()
            .filter(|r| r.token == token)
            .ok_or_else(changed)?;
        let review = s.review(active, &report.source, token)?;
        if &review.report != report
            || ids.is_empty()
            || ids
                .iter()
                .any(|id| !report.folders.iter().any(|f| f.id == *id && f.available()))
        {
            return Err(changed());
        }
        let id = new_id();
        let parent = paths::directory(&parent)?;
        let kind = if report.isolation.is_some() {
            "evidence"
        } else {
            "recovered"
        };
        let path = parent.join(format!("TimeFold-{kind}-{id}"));
        s.check_destination(active, report, &path)?;
        let estimate = review.estimate(&ids);
        let bytes = review.view.finish(estimate)?;
        let plan = Destination {
            token: new_id(),
            library: Library {
                path,
                id,
                default: false,
            },
            ids,
            bytes,
            free: paths::free(&parent)?,
            parent: paths::identity(&parent)?,
        };
        self.plan = Some(plan.clone());
        Ok(plan)
    }

    pub(crate) fn cancel(&mut self, token: &str) {
        if self.report.as_ref().is_some_and(|r| r.token == token) {
            *self = Self::default();
        }
    }

    pub(crate) fn execute(
        &mut self,
        s: &Storage,
        active: Option<&Connection>,
        token: &str,
    ) -> Result<Outcome> {
        let plan = self
            .plan
            .take()
            .filter(|p| p.token == token)
            .ok_or_else(changed)?;
        let report = self.report.take().ok_or_else(changed)?;
        let review = s.review(active, &report.source, report.token.clone())?;
        if review.report != report {
            return Err(changed());
        }
        s.check_destination(active, &report, &plan.library.path)?;
        let Some(expected) = review.write(s, active, &plan)? else {
            return Ok(Outcome {
                selection: None,
                switch_error: None,
            });
        };
        // A separate confirmation is required even for a fully verified copy.
        // On startup with the original present, bind that confirmation to
        // both journals via the normal independent choice protocol.
        let path = &plan.library.path;
        let preview = || {
            if s.whole.is_none() && active.is_none() && s.origins.is_none() && !s.offline()? {
                let legacy = s.legacy.as_ref().ok_or_else(changed)?;
                Storage::choice_preview(legacy, &s.preferred)?.preview_selection(path, None)
            } else {
                s.preview_selection(path, active)
            }
        };
        let selection = match preview() {
            Ok(plan)
                if plan.digest == expected.digest
                    && plan.identity == expected.identity
                    && plan.target == expected.target
                    && plan.wal.is_none() =>
            {
                plan
            }
            Ok(_) => return Err(changed()),
            Err(error) => {
                return Ok(Outcome {
                    selection: None,
                    switch_error: Some(conflict_error(error)),
                })
            }
        };
        self.selection = Some(selection.clone());
        Ok(Outcome {
            selection: Some(selection),
            switch_error: None,
        })
    }

    pub(crate) fn approved_choice(&self, plan: &Selection) -> bool {
        plan.conflict.is_some() && self.selection.as_ref() == Some(plan)
    }

    pub(crate) fn queue_choice(
        &mut self,
        legacy: &Path,
        preferred: &Path,
        plan: Selection,
    ) -> Result<()> {
        if !self.approved_choice(&plan) {
            return Err(changed());
        }
        self.selection = None;
        Storage::choice_preview(legacy, preferred)?.queue_selection(plan, None)
    }
}
