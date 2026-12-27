//! An explicit, verified resolution outranks the two original journals.
//! The default *destination* can change independently of that control directory.
use super::*;

const CONFLICT: &str = "Conflicting backup locations. Keep both copies and check the storage records / 备份位置冲突，请保留两份数据并核对存储记录";
const STAGE: &str = "The current library contains the default path. First use Migrate database to migrate to a separate empty folder outside TimeFold. After verification, move back to default. Keep the original folder / 当前库包含默认路径。请先用“迁移数据库”迁移到 TimeFold 以外的独立空文件夹，校验完成后再点“迁回默认位置”。请保留原目录";

fn occupied(path: &Path) -> Result<bool> {
    paths::check_components(path)?;
    Ok(path.try_exists()? && fs::read_dir(path)?.next().transpose()?.is_some())
}

impl Storage {
    pub(super) fn discover(
        legacy: &Path,
        local: &Path,
    ) -> Result<(Self, Connection, Option<Notice>)> {
        let (control, preferred) = Self::locations(legacy, local)?;
        if control == choice_dir(&preferred) {
            return Self::start_choice(legacy, &preferred);
        }
        Self::start_at(&control, &preferred).map_err(|e| {
            AppError::Other(format!(
                "Open storage / 打开存储记录 {}: {e}",
                control.display()
            ))
        })
    }

    pub(super) fn startup_selection(legacy: &Path, local: &Path) -> Result<Self> {
        let (control, preferred) = Self::locations(legacy, local)?;
        if control == choice_dir(&preferred) {
            return Self::choice_preview(legacy, &preferred);
        }
        Self::recovery(&control, &preferred)
    }

    pub(super) fn locations(legacy: &Path, local: &Path) -> Result<(PathBuf, PathBuf)> {
        // Match the spelling used by canonicalized, previously selected
        // libraries, even when only the parent exists (e.g. timeFOLD).
        let resolve = |path: PathBuf| -> Result<PathBuf> {
            paths::check_components(&path)?;
            if path.try_exists()? {
                paths::directory(&path)
            } else {
                Ok(path)
            }
        };
        let root = resolve(local.join("TimeFold"))?;
        let preferred = resolve(root.join("data"))?;
        // Never bootstrap in the resolution journal or fall back from a
        // missing/corrupt decision to an older installation.
        let choice = choice_dir(&preferred);
        paths::check_components(&choice)?;
        paths::check_components(&receipts(&choice))?;
        if choice.try_exists()? || receipts(&choice).try_exists()? {
            return Ok((choice, preferred));
        }
        let old = occupied(legacy)? || receipts(legacy).try_exists()?;
        let new_log = preferred.join(LOG);
        paths::check_components(&new_log)?;
        let new = new_log.try_exists()? || receipts(&preferred).try_exists()?;
        if old && new {
            return Ok((choice, preferred));
        }
        // Never bootstrap over an orphaned custom library or a second legacy
        // database. A committed legacy pointer may legitimately name either.
        // A directory alone (including one containing only temporary files)
        // is not evidence that a control record was ever published.
        let control = if old { legacy } else { &preferred };
        let log = control.join(LOG);
        paths::check_components(&log)?;
        let published = log.join("000000000000.json").try_exists()?;
        if old
            && (preferred.join("db.sqlite").try_exists()? || preferred.join(MARKER).try_exists()?)
        {
            // A legacy journal may already own the new location, e.g.
            // after a verified move back to default.
            let owned = Self::read(legacy)?.is_some_and(|s| {
                s.history.iter().any(|lib| lib.path == preferred) ||
                matches!(s.record.phase, Phase::Queued(ref plan) | Phase::Copying(ref plan) if plan.target == preferred)
            });
            if !owned {
                return Ok((choice, preferred));
            }
        }
        if !published
            && (root.join("db.sqlite").try_exists()?
                || root.join(MARKER).try_exists()?
                || (old && occupied(&preferred)?))
        {
            return fail("storageRecordsInvalid");
        }
        Ok((control.to_owned(), preferred))
    }

    pub(super) fn at_default(&self) -> bool {
        let active = &self.record.active;
        active.path == self.preferred
            || (active.default && active.path.parent() == Some(&self.preferred))
    }

    // Preview is read-only. Pin the nearest existing parent when even the
    // TimeFold directory is absent; re-evaluate the exact same pin at startup.
    pub(super) fn destination(&self, id: &str) -> Result<(PathBuf, PathBuf, String)> {
        let root = &self.preferred;
        if self.at_default() {
            return fail(CHANGED);
        }
        if paths::overlaps(&self.record.active.path, root) {
            return fail(format!("{STAGE}: {}", root.display()));
        }
        paths::check_components(root)?;
        if let Some(parent) = root.parent() {
            if self.preferred != self.default
                && (parent.join("db.sqlite").try_exists()? || parent.join(MARKER).try_exists()?)
                && !self.libraries().any(|lib| lib.path == parent)
            {
                return fail(format!("{CONFLICT}: {}", parent.display()));
            }
        }
        let retained = self.libraries().find(|lib| lib.path == *root);
        let target = if let Some(lib) = retained {
            // A previous verified default is never overwritten or merged.
            lib.check()?;
            root.join(format!("library-{id}"))
        } else {
            root.clone()
        };
        // Only a previously retained TimeFold parent can enclose a clean
        // default. It must no longer be the source of this migration.
        for lib in self.libraries() {
            if paths::overlaps(&lib.path, &target) && lib.path != *root {
                if Some(lib.path.as_path()) != root.parent() || lib.path == self.record.active.path
                {
                    return fail(format!("{CONFLICT}: {}", lib.path.display()));
                }
                lib.check()?;
            }
        }
        if target.try_exists()? {
            if retained.is_some() || occupied(&target)? {
                return fail(format!("{NONEMPTY}: {}", target.display()));
            }
            let identity = paths::identity(&target)?;
            return Ok((target.clone(), target, format!("empty:{identity}")));
        }
        let mut dir = target
            .parent()
            .ok_or_else(|| AppError::Other(CHANGED.into()))?;
        while !dir.try_exists()? {
            dir = dir
                .parent()
                .ok_or_else(|| AppError::Other(CHANGED.into()))?;
        }
        let real = paths::directory(dir)?;
        if real != dir {
            return fail(CHANGED);
        }
        let identity = paths::identity(dir)?;
        Ok((target, real, identity))
    }
}
