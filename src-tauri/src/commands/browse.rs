use super::requests::{Request, Requests};
use serde::Serialize;
use std::fs;
use std::path::{Component, Path, PathBuf};
use tauri::State;

use crate::watcher::ignore::{is_protected, strip_verbatim, IgnoreMatcher};

const SIZE_BUDGET: usize = 40_000;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DirEntryInfo {
    pub name: String,
    pub rel_path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub items: Option<u32>,
    pub ignored: bool,
    pub protected: bool,
}

fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    if rel_path
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("Invalid path".into());
    }
    Ok(root.join(rel_path))
}

fn dir_size(path: &Path, budget: &mut usize, req: &Request) -> Option<u64> {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        req.check().ok()?;
        let entries = fs::read_dir(&dir).ok()?;
        for entry in entries {
            req.check().ok()?;
            let Ok(entry) = entry else { continue };
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            let Ok(meta) = entry.metadata() else { continue };
            if crate::storage::paths::link(&meta) {
                continue;
            }
            if meta.is_dir() {
                if !is_protected(&entry.path()) {
                    stack.push(entry.path());
                }
            } else {
                total += meta.len();
            }
        }
    }
    Some(total)
}

pub fn list_dir(root: &Path, rel: &str, globs: &[String]) -> Result<Vec<DirEntryInfo>, String> {
    list_until(root, rel, globs, &Request::default())
}

fn list_until(
    root: &Path,
    rel: &str,
    globs: &[String],
    req: &Request,
) -> Result<Vec<DirEntryInfo>, String> {
    req.check()?;
    let dir = safe_join(root, rel)?;
    crate::storage::paths::check_components(&dir).map_err(String::from)?;
    // The picker can be opened before add_folder validates the selection.
    let real = strip_verbatim(dir.canonicalize().map_err(|e| e.to_string())?);
    if is_protected(&dir) || is_protected(&real) {
        return Err("Unsafe folder path".into());
    }
    let dir = real;
    let read = fs::read_dir(&dir).map_err(|e| format!("Couldn't read {}: {e}", dir.display()))?;
    let canonical_root = strip_verbatim(root.canonicalize().map_err(|e| e.to_string())?);
    if !dir.starts_with(&canonical_root) {
        return Err("Invalid path".into());
    }
    let matcher = IgnoreMatcher::new(&canonical_root, globs);
    let mut budget = SIZE_BUDGET;
    let mut sorted = std::collections::BTreeMap::new();
    let mut count_budget = SIZE_BUDGET;

    for entry in read {
        req.check()?;
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if crate::storage::paths::link(&meta) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel_path = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let is_dir = meta.is_dir();
        let protected = is_protected(&path);
        let ignored = protected || matcher.is_ignored(&path, is_dir);
        let (size, items) = if protected {
            (None, None)
        } else if is_dir {
            let mut items = None;
            if count_budget > 0 {
                if let Ok(entries) = fs::read_dir(&path) {
                    let mut n = 0;
                    items = Some(0);
                    for _ in entries {
                        req.check()?;
                        if count_budget == 0 {
                            items = None;
                            break;
                        }
                        count_budget -= 1;
                        n += 1;
                        items = Some(n);
                    }
                }
            }
            let size = if ignored {
                None
            } else {
                dir_size(&path, &mut budget, req)
            };
            (size, items)
        } else {
            (Some(meta.len()), None)
        };
        sorted.insert(
            (!is_dir, name.to_lowercase(), sorted.len()),
            DirEntryInfo {
                name,
                rel_path,
                is_dir,
                size,
                items,
                ignored,
                protected,
            },
        );
    }

    let mut out = Vec::with_capacity(sorted.len());
    for row in sorted.into_values() {
        req.check()?;
        out.push(row);
    }
    req.check()?;
    Ok(out)
}

// Bound each WebView message, including very wide directories.
const PAGE: usize = 1024;
fn page(req: &Request) -> Result<Vec<DirEntryInfo>, String> {
    req.check()?;
    let mut rows = req.rows.lock().map_err(|_| "request lock poisoned")?;
    let n = PAGE.min(rows.len());
    Ok(rows.drain(..n).collect())
}

#[tauri::command]
pub(crate) async fn list_directory(
    root: String,
    rel: String,
    globs: Vec<String>,
    token: String,
    state: State<'_, Requests>,
) -> Result<Vec<DirEntryInfo>, String> {
    let req = state.get(&token, true)?;
    tauri::async_runtime::spawn_blocking(move || {
        let _busy = req.result.lock().map_err(|_| "request lock poisoned")?;
        let rows = list_until(Path::new(&root), &rel, &globs, &req)?;
        *req.rows.lock().map_err(|_| "request lock poisoned")? = rows.into();
        page(&req)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn more_directory(
    token: String,
    state: State<'_, Requests>,
) -> Result<Vec<DirEntryInfo>, String> {
    page(state.get(&token, false)?.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        fs::create_dir_all(r.join("src/components")).unwrap();
        fs::create_dir_all(r.join("node_modules/pkg")).unwrap();
        fs::write(r.join("src/main.ts"), "hello").unwrap();
        fs::write(r.join("src/components/A.tsx"), "abc").unwrap();
        fs::write(r.join("node_modules/pkg/index.js"), "x").unwrap();
        fs::write(r.join("README.md"), "readme").unwrap();
        fs::write(r.join("debug.log"), "log").unwrap();
        dir
    }

    #[test]
    fn lists_folders_first_with_sizes_and_rules() {
        let dir = tree();
        let globs = vec!["node_modules/".to_string(), "*.log".to_string()];
        let list = list_dir(dir.path(), "", &globs).unwrap();
        let names: Vec<_> = list.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["node_modules", "src", "debug.log", "README.md"]);

        let src = list.iter().find(|e| e.name == "src").unwrap();
        assert!(src.is_dir && !src.ignored);
        assert_eq!(src.items, Some(2));
        assert_eq!(src.size, Some(8));

        let nm = list.iter().find(|e| e.name == "node_modules").unwrap();
        assert!(nm.ignored);
        assert_eq!(nm.size, None);

        assert!(list.iter().find(|e| e.name == "debug.log").unwrap().ignored);
        assert_eq!(
            list.iter().find(|e| e.name == "README.md").unwrap().size,
            Some(6)
        );
    }

    #[test]
    fn anchored_rules_only_skip_that_exact_path() {
        let dir = tree();
        fs::create_dir_all(dir.path().join("src/src")).unwrap();
        let globs = vec!["/src/components/".to_string(), "/src/main.ts".to_string()];
        let list = list_dir(dir.path(), "src", &globs).unwrap();
        let get = |n: &str| list.iter().find(|e| e.name == n).unwrap().clone();
        assert!(get("components").ignored);
        assert!(get("main.ts").ignored);
        assert!(!get("src").ignored);
        assert_eq!(get("components").rel_path, "src/components");
    }

    #[test]
    fn escaped_rules_match_names_with_wildcard_characters() {
        let dir = tree();
        fs::create_dir_all(dir.path().join("[slug]")).unwrap();
        fs::write(dir.path().join("s"), "x").unwrap();
        fs::write(dir.path().join("{a,b}.txt"), "x").unwrap();
        fs::write(dir.path().join("a.txt"), "x").unwrap();
        let globs = vec!["/\\[slug\\]/".to_string(), "/\\{a,b\\}.txt".to_string()];
        let list = list_dir(dir.path(), "", &globs).unwrap();
        let ignored = |n: &str| list.iter().find(|e| e.name == n).unwrap().ignored;
        assert!(ignored("[slug]"));
        assert!(ignored("{a,b}.txt"));
        assert!(!ignored("s"));
        assert!(!ignored("a.txt"));
    }

    #[test]
    fn negated_rules_bring_a_path_back() {
        let dir = tree();
        let globs = vec!["node_modules/".to_string(), "!/node_modules/".to_string()];
        let list = list_dir(dir.path(), "", &globs).unwrap();
        assert!(
            !list
                .iter()
                .find(|e| e.name == "node_modules")
                .unwrap()
                .ignored
        );
    }

    #[test]
    fn refuses_paths_outside_the_folder() {
        let dir = tree();
        assert!(list_dir(dir.path(), "../", &[]).is_err());
        assert!(list_dir(dir.path(), "/etc", &[]).is_err());
        assert!(list_dir(dir.path(), "src/../..", &[]).is_err());
    }

    #[test]
    fn size_gives_up_on_huge_folders() {
        let dir = tree();
        let mut budget = 1;
        assert_eq!(dir_size(dir.path(), &mut budget, &Request::default()), None);
    }
}
