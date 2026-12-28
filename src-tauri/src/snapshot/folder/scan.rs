use super::*;
use crate::snapshot::{binary, hasher};
use crate::watcher::{
    ignore::{self, IgnoreMatcher},
    supervisor::size_skip_reason,
};
use std::fs;

// Apply the same restrictions on every platform so a restored path cannot
// become an alias, alternate data stream or device name on Windows.
pub(super) fn safe_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))
        })
}

pub(crate) fn plain(path: &Path) -> Result<fs::Metadata, AppError> {
    let meta = path.symlink_metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(error("Unsafe folder path"));
        }
    }
    if meta.is_symlink() || !(meta.is_dir() || meta.is_file()) {
        return Err(error("Unsafe folder path"));
    }
    Ok(meta)
}

pub(super) fn directory(path: &Path) -> Result<(), AppError> {
    if !path.is_absolute()
        || path.parent().is_none()
        || path.components().any(|c| match c {
            std::path::Component::Normal(n) => !n.to_str().is_some_and(safe_name),
            std::path::Component::ParentDir | std::path::Component::CurDir => true,
            _ => false,
        })
    {
        return Err(error("Unsafe folder path"));
    }
    #[cfg(windows)]
    if !matches!(path.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)))
    {
        return Err(error("Unsafe folder path"));
    }
    for p in path.ancestors() {
        if !plain(p)?.is_dir() {
            return Err(error("Unsafe folder path"));
        }
    }
    if ignore::is_protected(path)
        || ignore::is_protected(&ignore::strip_verbatim(path.canonicalize()?))
    {
        return Err(error("Unsafe folder path"));
    }
    Ok(())
}

pub(super) fn scan(
    root: &Path,
    policy: Option<(&Connection, &repo::Folder, bool)>,
) -> Result<Tree, AppError> {
    scan_until(root, policy, &|| false)
}

pub(super) fn scan_until(
    root: &Path,
    policy: Option<(&Connection, &repo::Folder, bool)>,
    cancelled: &impl Fn() -> bool,
) -> Result<Tree, AppError> {
    directory(root)?;
    let ignore = policy
        .map(|(_, f, _)| IgnoreMatcher::checked(root, &f.config.ignore_globs))
        .transpose()?;
    let mut tree = Tree::default();
    let mut pending = vec![(root.to_owned(), String::new(), 0u32)];
    while let Some((dir, prefix, depth)) = pending.pop() {
        directory(&dir)?;
        for item in fs::read_dir(&dir)? {
            if cancelled() { return Err(error("Folder scan stopped")); }
            let item = item?;
            let path = item.path();
            let name = item.file_name();
            let name = name.to_str().ok_or_else(|| error("Unsafe folder path"))?;
            let rel = format!("{prefix}{name}");
            let is_dir = item.file_type()?.is_dir();
            if let Some((db, f, automatic)) = policy {
                if ignore.as_ref().unwrap().is_ignored(&path, is_dir)
                    || crate::util::fs::is_temp_file(&path)
                    || f.config.max_depth.is_some_and(|d| depth >= d)
                    || (automatic
                        && (repo::path_paused(db, f.id, &rel, is_dir)?
                            || (!is_dir
                                && repo::get_file_by_path(db, f.id, &rel)?
                                    .is_some_and(|v| v.no_auto_snapshot))))
                {
                    tree.excluded += 1;
                    continue;
                }
            }
            if !safe_name(name) {
                return Err(error("Unsafe folder path"));
            }
            let meta = plain(&path)?;
            let entry = if meta.is_dir() {
                pending.push((path, format!("{rel}/"), depth + 1));
                Entry {
                    hash: None,
                    size: 0,
                }
            } else {
                if let Some((_, f, _)) = policy {
                    if size_skip_reason(&f.config, binary::is_binary_file(&path)?, meta.len())
                        .is_some()
                    {
                        tree.oversized += 1;
                        continue;
                    }
                }
                let hash = hasher::hash_file(&path)?;
                let after = plain(&path)?;
                if meta.len() != after.len() || meta.modified()? != after.modified()? {
                    return Err(error("Folder changed during operation"));
                }
                Entry {
                    hash: Some(hash),
                    size: meta.len(),
                }
            };
            if tree.entries.insert(rel, entry).is_some() {
                return Err(error("Folder changed during operation"));
            }
        }
    }
    tree.validate()?;
    Ok(tree)
}
