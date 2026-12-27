use crate::{db::repo, AppState};
use rusqlite::Connection;
use serde_json::Value;
use std::sync::OnceLock;
use tauri::{menu::MenuItem, State, Wry};

// A separate preference lets older versions continue to save global_settings
// without dropping the language or changing login / close-to-tray behavior.
const KEY: &str = "language";

pub struct TrayLabels {
    pub show: MenuItem<Wry>,
    pub quit: MenuItem<Wry>,
}

fn supported(value: &str) -> bool {
    matches!(value, "system" | "en" | "zh-CN")
}

pub fn read(conn: &Connection) -> Result<String, String> {
    Ok(repo::get_setting(conn, KEY)?
        .filter(|s| supported(s))
        .unwrap_or_else(|| "system".to_owned()))
}

fn preference(conn: &Connection, value: Option<String>) -> Result<String, String> {
    match value {
        None => read(conn),
        Some(s) if supported(&s) => {
            repo::set_setting(conn, KEY, &s)?;
            Ok(s)
        }
        Some(_) => Err("Invalid language preference".into()),
    }
}

pub fn text(language: &str, key: &'static str) -> &'static str {
    static EN: OnceLock<Value> = OnceLock::new();
    static ZH: OnceLock<Value> = OnceLock::new();
    let english =
        EN.get_or_init(|| serde_json::from_str(include_str!("../../src/locales/en.json")).unwrap());
    let messages = match language {
        "zh-CN" => ZH.get_or_init(|| {
            serde_json::from_str(include_str!("../../src/locales/zh-CN.json")).unwrap()
        }),
        _ => english,
    };
    messages[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .or_else(|| english[key].as_str())
        .unwrap_or(key)
}

#[tauri::command]
pub fn sync_language(
    preference: Option<String>,
    system_locale: String,
    state: State<AppState>,
    tray: State<TrayLabels>,
) -> Result<String, String> {
    let choice = {
        let conn = state.db.lock().map_err(|_| "db lock poisoned")?;
        self::preference(&conn, preference)?
    };
    let locale = if choice == "system" {
        &system_locale
    } else {
        &choice
    };
    // A platform menu failure must not hide an already persisted preference
    // from the webview. Try both labels and retain the platform diagnostics.
    for (item, key) in [(&tray.show, "trayOpen"), (&tray.quit, "trayQuit")] {
        if let Err(error) = item.set_text(text(locale, key)) {
            tracing::warn!("Failed to update {key}: {error}");
        }
    }
    Ok(choice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_settings_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("settings.sqlite");
        let conn = Connection::open(&db).unwrap();
        crate::db::migrations::run(&conn).unwrap();
        let legacy = r#"{"global_size_cap_mb":123,"log_level":"info","close_to_tray":false}"#;
        repo::set_setting(&conn, "global_settings", legacy).unwrap();
        assert_eq!(read(&conn).unwrap(), "system");
        preference(&conn, Some("zh-CN".into())).unwrap();
        drop(conn);
        let conn = Connection::open(&db).unwrap();
        assert_eq!(preference(&conn, None).unwrap(), "zh-CN");
        assert!(preference(&conn, Some("unknown".into())).is_err());
        assert_eq!(read(&conn).unwrap(), "zh-CN");
        assert_eq!(preference(&conn, Some("en".into())).unwrap(), "en");
        repo::set_setting(&conn, KEY, "unknown").unwrap();
        assert_eq!(read(&conn).unwrap(), "system");
        assert_eq!(
            repo::get_setting(&conn, "global_settings")
                .unwrap()
                .unwrap(),
            legacy
        );
    }

    #[test]
    fn tray_labels_and_fallback() {
        assert_eq!(text("en", "trayOpen"), "Open ZFileTimeMachine");
        assert_eq!(text("zh-CN", "trayQuit"), "退出 ZFileTimeMachine");
        assert_eq!(text("unsupported", "trayQuit"), text("en", "trayQuit"));
        assert_eq!(text("en", "unknown"), "unknown");
    }
}
