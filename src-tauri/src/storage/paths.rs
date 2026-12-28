use super::*;
use std::path::Component;

pub(crate) fn link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes junctions and mounted folders, not just symbolic links.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

pub(super) fn plain(path: &Path) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if link(&meta) || !(meta.is_dir() || meta.is_file()) {
        return fail(format!(
            "Links and special files are unsafe / 不支持链接或特殊文件 {}",
            path.display()
        ));
    }
    if meta.is_file() {
        #[cfg(unix)]
        let links = {
            use std::os::unix::fs::MetadataExt;
            meta.nlink()
        };
        #[cfg(windows)]
        let links = file_info(path)?.nNumberOfLinks;
        if links > 1 {
            return fail(format!("Hard link / 硬链接 {}", path.display()));
        }
    }
    Ok(meta)
}

pub(crate) fn check_components(path: &Path) -> Result<()> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return fail("Expected an absolute local path / 请选择绝对本地路径");
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return fail("Invalid drive");
        };
        if !matches!(prefix.kind(), Prefix::Disk(_)) ||
            path.components().any(|c| matches!(c, Component::Normal(s) if s.to_string_lossy().ends_with([' ', '.']) || s.to_string_lossy().contains(':'))) {
            return fail("Local drive required / 请选择本地磁盘");
        }
        let root = path.ancestors().last().unwrap();
        let kind =
            unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(wide(root).as_ptr()) };
        if !matches!(kind, 2 | 3) {
            return fail(format!(
                "Local drive unavailable / 本地磁盘不可用 {}",
                root.display()
            ));
        }
    }
    for p in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(p) {
            Ok(m) if link(&m) => {
                return fail(format!("Link or junction / 链接或联接点 {}", p.display()))
            }
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(super) fn directory(path: &Path) -> Result<PathBuf> {
    check_components(path)?;
    if !plain(path)?.is_dir() {
        return fail("Expected folder / 需要文件夹");
    }
    let real = crate::watcher::ignore::strip_verbatim(path.canonicalize()?);
    check_components(&real)?;
    Ok(real)
}

pub(super) fn overlaps(a: &Path, b: &Path) -> bool {
    fn key(p: &Path) -> PathBuf {
        if cfg!(any(windows, target_os = "macos")) {
            PathBuf::from(p.to_string_lossy().to_lowercase())
        } else {
            p.to_owned()
        }
    }
    let (a, b) = (key(a), key(b));
    a.starts_with(&b) || b.starts_with(&a)
}

pub(super) enum LibraryUse {
    NewDestination,
    Reopen,
}

pub(super) fn check_watches(conn: &Connection, target: &Path, usage: LibraryUse) -> Result<()> {
    // Older versions allowed moving a library into a soft-deleted tree. An
    // archive cannot watch that tree, but it must not prevent reopening the
    // library. Keep the stricter rule for new moves and include paused watches.
    let include_archives = matches!(usage, LibraryUse::NewDestination);
    let mut stmt =
        conn.prepare("SELECT path FROM folders WHERE deleted_at IS NULL AND (active != 0 OR ?1)")?;
    for row in stmt.query_map([include_archives], |r| r.get::<_, String>(0))? {
        check_watch_path(Path::new(&row?), target)?;
    }
    Ok(())
}

pub(super) fn check_watch_path(path: &Path, target: &Path) -> Result<()> {
    let available = watch_drive_available(path).map_err(|error| {
        AppError::Other(format!(
            "Overlaps a watched folder or cannot rule out overlap / 与监控目录重叠或无法排除重叠风险: {error}"
        ))
    })?;
    if overlaps(path, target)
        || (available
            && path
                .canonicalize()
                .is_ok_and(|p| overlaps(&ignore::strip_verbatim(p), target)))
    {
        return fail(format!(
            "Overlaps a watched folder / 与监控目录重叠 {}",
            path.display()
        ));
    }
    Ok(())
}

// A history copied from another PC may refer to a missing drive. Keep the
// lexical overlap check, but never probe UNC, mapped network or linked paths.
pub(crate) fn watch_drive_available(path: &Path) -> Result<bool> {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return fail(CHANGED);
        };
        let Prefix::Disk(letter) = prefix.kind() else {
            return fail(CHANGED);
        };
        if !path.is_absolute()
            || !letter.is_ascii_alphabetic()
            || path.components().any(|c| matches!(c, Component::ParentDir))
        {
            return fail(CHANGED);
        }
        let mask = unsafe { GetLogicalDrives() };
        if mask == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if mask & (1 << (letter.to_ascii_uppercase() - b'A')) == 0 {
            return Ok(false);
        }
        check_components(path)?;
    }
    let _ = path;
    Ok(true)
}

#[cfg(windows)]
fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain([0]).collect()
}

#[cfg(windows)]
fn file_info(
    dir: &Path,
) -> Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::*;
    let handle = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(info)
}

#[cfg(windows)]
pub(crate) fn identity(dir: &Path) -> Result<String> {
    let info = file_info(dir)?;
    Ok(format!(
        "{}-{}-{}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    ))
}

#[cfg(unix)]
pub(crate) fn identity(dir: &Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let m = dir.metadata()?;
    Ok(format!("{}-{}", m.dev(), m.ino()))
}

#[cfg(windows)]
pub(super) fn free(dir: &Path) -> Result<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut n = 0;
    if unsafe {
        GetDiskFreeSpaceExW(
            wide(dir).as_ptr(),
            &mut n,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(n)
}

#[cfg(unix)]
pub(super) fn free(dir: &Path) -> Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())
        .map_err(|e| AppError::Other(e.to_string()))?;
    let mut stat = std::mem::MaybeUninit::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let stat = unsafe { stat.assume_init() };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let mut fs = std::mem::MaybeUninit::uninit();
        if unsafe { libc::statfs(path.as_ptr(), fs.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let fs = unsafe { fs.assume_init() };
        // NFS, SMB, CIFS, SMB2, 9P and FUSE (including SSHFS).
        #[cfg(target_os = "linux")]
        let remote = matches!(
            fs.f_type as u32,
            0x6969 | 0x517b | 0xff534d42 | 0xfe534d42 | 0x01021997 | 0x65735546
        );
        #[cfg(target_os = "macos")]
        let remote = fs.f_flags & libc::MNT_LOCAL as u32 == 0;
        if remote {
            return fail("Local storage required / 请使用本地存储");
        }
    }
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

pub(super) fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    #[cfg(windows)]
    let _ = dir;
    Ok(())
}

// The log has a single writer (single-instance plugin + storage mutex).
// Never replace a committed generation. A torn temporary file is inert.
pub(super) fn publish(temp: &Path, dest: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
        if unsafe {
            MoveFileExW(
                wide(temp).as_ptr(),
                wide(dest).as_ptr(),
                MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    #[cfg(unix)]
    {
        fs::hard_link(temp, dest)?;
        fs::remove_file(temp)?;
        sync_dir(dest.parent().unwrap())?;
    }
    Ok(())
}

// Bind directory names to their original objects across creation on Windows.
// Never recursively remove a failed destination. Its sentinel is permanent.
pub(super) fn pin(dir: &Path) -> Result<fs::File> {
    check_components(dir)?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::*;
        options
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let file = options.open(dir)?;
    let m = file.metadata()?;
    if link(&m) || !m.is_dir() {
        return fail("storageSelectionChanged");
    }
    Ok(file)
}
