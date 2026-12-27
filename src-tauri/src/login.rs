//! Windows login entries are per user, not per library. Keep an existing
//! value name so Windows also retains its Task Manager StartupApproved state.
use std::{io, path::Path};
use winreg::{
    enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE},
    RegKey,
};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "TimeFold";
const LEGACY: &str = "ZFileTimeMachine";

fn read(key: &RegKey, name: &str) -> io::Result<Option<String>> {
    match key.get_value(name) {
        Ok(command) => Ok(Some(command)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn entry(
    current: Option<String>,
    legacy: Option<String>,
) -> io::Result<(&'static str, Option<String>)> {
    match (current, legacy) {
        (Some(_), Some(_)) => Err(io::Error::other(
            "Multiple TimeFold login items already exist",
        )),
        (None, Some(old)) => Ok((LEGACY, Some(old))),
        (command, None) => Ok((NAME, command)),
    }
}

fn command(exe: &Path) -> io::Result<String> {
    let path = exe
        .to_str()
        .ok_or_else(|| io::Error::other("Invalid executable path"))?;
    Ok(format!("\"{path}\" --hidden"))
}

// The old plugin wrote unquoted paths, including paths containing spaces.
fn target(old: &str) -> Option<&Path> {
    let path = old.strip_suffix(" --hidden")?;
    let path = path
        .strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(path);
    if path.contains('"') {
        return None;
    }
    let path = Path::new(path);
    path.is_absolute().then_some(path)
}

fn branded(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    name == "timefold.exe"
        || (name.starts_with("timefold-")
            && name.ends_with(".exe")
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c)))
}

fn recognized(path: &Path) -> bool {
    branded(path)
        || path
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("zfiletimemachine.exe"))
}

fn upgrade(old: &str, exe: &Path) -> bool {
    branded(exe) && target(old).is_some_and(|old| old.parent() == exe.parent() && recognized(old))
}

pub fn refresh() -> io::Result<()> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let key = match user.open_subkey_with_flags(RUN, KEY_QUERY_VALUE) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let (name, Some(old)) = entry(read(&key, NAME)?, read(&key, LEGACY)?)? else {
        return Ok(());
    };
    let exe = std::env::current_exe()?;
    let new = command(&exe)?;
    if old != new && upgrade(&old, &exe) {
        let key = user.open_subkey_with_flags(RUN, KEY_QUERY_VALUE | KEY_SET_VALUE)?;
        if read(&key, name)?.as_ref() == Some(&old) {
            key.set_value(name, &new)?;
        }
    }
    Ok(())
}

pub fn set_enabled(enabled: bool) -> io::Result<()> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = user.create_subkey_with_flags(RUN, KEY_QUERY_VALUE | KEY_SET_VALUE)?;
    let (name, old) = entry(read(&key, NAME)?, read(&key, LEGACY)?)?;
    let exe = std::env::current_exe()?;
    if let Some(old) = &old {
        if !target(old).is_some_and(|path| path == exe || recognized(path)) {
            return Err(io::Error::other("Unrecognized TimeFold login command"));
        }
    }
    if enabled {
        key.set_value(name, &command(&exe)?)?;
    } else if old.is_some() {
        key.delete_value(name)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_install_or_upgrade_chooses_only_one_value() {
        assert_eq!(entry(None, None).unwrap(), (NAME, None));
        let old = Some("old".to_owned());
        assert_eq!(entry(None, old.clone()).unwrap(), (LEGACY, old.clone()));
        assert_eq!(entry(old.clone(), None).unwrap(), (NAME, old.clone()));
        assert!(entry(old.clone(), old).is_err());
    }

    #[test]
    fn in_place_upgrade_handles_spaces_and_preserves_hidden_launch() {
        let exe = Path::new(r"C:\Test 目录\TimeFold-v0.3.3-test4.exe");
        assert!(upgrade(r"C:\Test 目录\zfiletimemachine.exe --hidden", exe));
        assert!(upgrade(
            r#""C:\Test 目录\TimeFold-v0.3.3-test3.exe" --hidden"#,
            exe
        ));
        assert_eq!(
            command(exe).unwrap(),
            r#""C:\Test 目录\TimeFold-v0.3.3-test4.exe" --hidden"#
        );
        assert!(!upgrade(r"C:\Other\TimeFold.exe --hidden", exe));
        assert!(!upgrade(r"C:\Test 目录\other.exe --hidden", exe));
        assert!(!upgrade(
            r"C:\Test 目录\TimeFold-v1.exe --other.exe --hidden",
            exe
        ));
        assert!(!upgrade(r"C:\Test 目录\TimeFold.exe", exe));
        assert!(!upgrade(
            r"C:\Test 目录\TimeFold.exe --custom --hidden",
            exe
        ));
    }
}
