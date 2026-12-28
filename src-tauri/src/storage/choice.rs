//! Two installations may each have a perfectly valid journal. Keep both
//! immutable, including their receipts. A separate TimeFold journal starts
//! only when the user confirms a read-only preview. Never bootstrap it.
use super::*;

#[cfg(test)]
const CONFLICT: &str = "storageConflict";
const RECORDS: &str = "storageRecordsInvalid";
const PENDING: &str = "storageOperationPending";

pub(super) fn choice_dir(preferred: &Path) -> PathBuf {
    preferred.with_file_name(".storage-choice")
}

// Persist the roots that must stay protected even after the other drive
// goes offline. They are never used as fallback activation pointers.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(super) struct Origins {
    controls: [PathBuf; 2],
    generations: [usize; 2],
    retained: Vec<Library>,
    pub(super) incomplete: Vec<String>,
}

impl Storage {
    // Settings can explicitly reconnect the other installation, including
    // its own control records. Bind the preview to both generations and use
    // the existing independent journal instead of editing either original.
    pub(super) fn manual_choice(
        &self,
        chosen: &Path,
        source: Option<&Connection>,
    ) -> Result<Option<Self>> {
        let Some(legacy) = &self.legacy else {
            return Ok(None);
        };
        if chosen.components().count() != legacy.components().count()
            || !paths::overlaps(chosen, legacy)
        {
            return Ok(None);
        }
        if self.record.phase != Phase::Ready
            || paths::directory(chosen)? != paths::directory(legacy)?
        {
            return fail(CHANGED);
        }
        self.receipts_match(false)?;
        if let Some(db) = source {
            self.record.active.check_source()?;
            paths::check_watches(db, chosen, paths::LibraryUse::NewDestination)?;
        } else if self.record.active.path.join("db.sqlite").try_exists()? {
            return fail(CHANGED);
        }
        let pending = Self::choice_preview(legacy, &self.preferred)?;
        if !pending.resolving() || pending.original_generation(&self.default) != Some(self.seq) {
            return fail(CHANGED);
        }
        Ok(Some(pending))
    }

    pub(super) fn resolving(&self) -> bool {
        self.origins.is_some() && self.history.is_empty()
    }

    pub(super) fn libraries(&self) -> impl Iterator<Item = &Library> {
        self.history
            .iter()
            .chain(self.origins.iter().flat_map(|o| &o.retained))
    }

    pub(super) fn protected_controls(&self) -> Vec<PathBuf> {
        if let Some(local) = &self.whole {
            return vec![local.preference.clone()];
        }
        let Some(origins) = &self.origins else {
            return Vec::new();
        };
        let mut paths = vec![self.default.clone(), receipts(&self.default)];
        for root in &origins.controls {
            paths.extend([root.clone(), receipts(root)]);
        }
        paths
    }

    pub(super) fn original_generation(&self, path: &Path) -> Option<usize> {
        let origins = self.origins.as_ref()?;
        let i = origins.controls.iter().position(|p| p == path)?;
        origins.generations.get(i).copied()
    }

    // Display paths only as optional hints. Never use them as a selection.
    #[cfg(test)]
    fn conflict(legacy: &Path, preferred: &Path, reason: &str) -> AppError {
        let mut hints = vec![];
        for control in [preferred, legacy] {
            if let Ok(Some(s)) = Self::read(control) {
                if s.record.active.path != control {
                    hints.push(s.record.active.path);
                }
            }
            hints.push(control.to_owned());
        }
        let mut message = format!("{CONFLICT}:{reason}");
        for path in hints {
            message.push('\n');
            message.push_str(&path.to_string_lossy());
        }
        AppError::Other(message)
    }

    pub(super) fn read_choice(legacy: &Path, preferred: &Path) -> Result<Option<Self>> {
        let dir = choice_dir(preferred);
        paths::check_components(&dir)?;
        let mut storage = Self::read_log(&dir, true)?;
        if storage.as_ref().map_or(true, Self::resolving) && receipts(&dir).try_exists()? {
            return fail(RECORDS);
        }
        if let Some(s) = &mut storage {
            let origins = s
                .origins
                .as_ref()
                .ok_or_else(|| AppError::Other(RECORDS.into()))?;
            if origins.controls[0] != legacy || origins.controls[1] != preferred {
                return fail(RECORDS);
            }
            s.preferred = preferred.to_owned();
        }
        Ok(storage)
    }

    fn unresolved(legacy: &Path, preferred: &Path, seq: usize) -> Result<Self> {
        let default = choice_dir(preferred);
        let mut origins = Origins {
            controls: [legacy.into(), preferred.into()],
            generations: [0; 2],
            retained: vec![],
            incomplete: vec![],
        };
        for (index, root) in origins.controls.iter().enumerate() {
            paths::check_components(&receipts(root))?;
            let saved = Self::read(root).map_err(|_| AppError::Other(RECORDS.into()))?;
            if let Some(s) = saved {
                if s.record.phase != Phase::Ready {
                    return fail(PENDING);
                }
                s.receipts_match(false)
                    .map_err(|_| AppError::Other(RECORDS.into()))?;
                origins.generations[index] = s.seq;
                origins.retained.extend(s.history);
                origins.incomplete.extend(s.incomplete);
            } else if receipts(root).try_exists()? {
                return fail(RECORDS);
            }
        }
        // Never install a controller inside an existing library.
        let parent = preferred
            .parent()
            .ok_or_else(|| AppError::Other(CHANGED.into()))?;
        if parent.join("db.sqlite").try_exists()?
            || parent.join(MARKER).try_exists()?
            || origins.retained.iter().any(|lib| {
                paths::overlaps(&lib.path, &default)
                    || paths::overlaps(&lib.path, &receipts(&default))
            })
        {
            return fail("storageOverlap");
        }
        // No library is active. The placeholder is never opened or published.
        let active = Library {
            path: PathBuf::new(),
            id: String::new(),
            default: false,
        };
        Ok(Self {
            whole: None,
            default,
            preferred: preferred.into(),
            legacy: None,
            seq,
            origins: Some(Box::new(origins)),
            history: vec![],
            controller: None,
            incomplete: vec![],
            record: Record {
                active,
                phase: Phase::Unresolved,
                preserve_history: true,
            },
        })
    }

    pub(super) fn choice_preview(legacy: &Path, preferred: &Path) -> Result<Self> {
        match Self::read_choice(legacy, preferred)? {
            Some(s) if !s.resolving() => s.for_recovery(),
            Some(s) if s.record.phase == Phase::Unresolved => {
                Self::unresolved(legacy, preferred, s.seq)
            }
            Some(_) => fail(PENDING),
            None => Self::unresolved(legacy, preferred, 0),
        }
    }

    pub(super) fn queue_choice(&mut self, plan: Selection) -> Result<()> {
        if !self.resolving() || self.record.phase != Phase::Unresolved {
            return fail(CHANGED);
        }
        let log = self.default.join(LOG);
        paths::check_components(&log)?;
        fs::create_dir_all(&log)?;
        paths::sync_dir(&self.default)?;
        paths::sync_dir(self.default.parent().unwrap())?;
        self.commit(plan.target.clone(), Phase::Selecting(plan))
    }

    #[cfg(test)]
    pub(super) fn start_choice(
        legacy: &Path,
        preferred: &Path,
    ) -> Result<(Self, Connection, Option<Notice>)> {
        let Some(mut pending) = Self::read_choice(legacy, preferred)? else {
            return Err(Self::conflict(legacy, preferred, ""));
        };
        if !pending.resolving() {
            return Self::open_recorded(pending);
        }
        let Phase::Selecting(plan) = pending.record.phase.clone() else {
            return Err(Self::conflict(legacy, preferred, ""));
        };
        let result = Self::unresolved(legacy, preferred, pending.seq)
            .and_then(|current| current.activate(&plan, None));
        let conn = match result {
            Ok(conn) => conn,
            Err(error) => {
                // A failed attempt cannot silently retry on a subsequent boot.
                pending.phase(Phase::Unresolved)?;
                return Err(Self::conflict(
                    legacy,
                    preferred,
                    &select::conflict_error(error),
                ));
            }
        };
        let notice = Notice::selection(&plan);
        pending.publish_selection(&plan)?;
        Ok((pending, conn, Some(notice)))
    }
}
