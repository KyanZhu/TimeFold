use crate::config::GlobalSettings;
use crate::db::repo;
use crate::AppState;
use rusqlite::Connection;
use tauri::State;

const SETTINGS_KEY: &str = "global_settings";

#[tauri::command(async)]
pub fn get_global_settings(state: State<AppState>) -> Result<GlobalSettings, String> {
    let conn = state.db.lock().map_err(|_| "db lock poisoned")?;
    load(&conn)
}

fn load(conn: &Connection) -> Result<GlobalSettings, String> {
    match repo::get_setting(conn, SETTINGS_KEY).map_err(|e| e.to_string())? {
        Some(json) => serde_json::from_str(&json).map_err(|e| e.to_string()),
        None => Ok(GlobalSettings::default()),
    }
}

fn save(
    conn: &mut Connection,
    settings: &GlobalSettings,
    set_login: impl FnOnce(bool) -> Result<(), String>,
) -> Result<(), String> {
    let json = serde_json::to_string(settings).map_err(|e| e.to_string())?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let previous = load(&tx)?;
    repo::set_setting(&tx, SETTINGS_KEY, &json).map_err(|e| e.to_string())?;
    // Saving an unrelated preference must not re-enable a disabled login item.
    if previous.start_on_boot != settings.start_on_boot {
        set_login(settings.start_on_boot)?;
    }
    tx.commit().map_err(|e| e.to_string())
}

#[tauri::command(async)]
pub fn update_global_settings(
    settings: GlobalSettings,
    state: State<AppState>,
    _app: tauri::AppHandle,
) -> Result<GlobalSettings, String> {
    {
        let mut conn = state.db.lock().map_err(|_| "db lock poisoned")?;
        save(&mut conn, &settings, |enabled| {
            #[cfg(windows)]
            {
                crate::login::set_enabled(enabled).map_err(|e| e.to_string())
            }
            #[cfg(not(windows))]
            {
                use tauri_plugin_autostart::ManagerExt;
                let mgr = _app.autolaunch();
                if enabled { mgr.enable() } else { mgr.disable() }.map_err(|e| e.to_string())
            }
        })?;
    }

    if let Ok(mut flag) = state.close_to_tray.lock() {
        *flag = settings.close_to_tray;
    }

    Ok(settings)
}

#[test]
fn login_changes_only_on_explicit_toggle_and_errors_roll_back() {
    let mut conn = Connection::open_in_memory().unwrap();
    crate::db::migrations::run(&conn).unwrap();
    let mut settings = GlobalSettings::default();
    save(&mut conn, &settings, |_| panic!("unexpected login update")).unwrap();
    settings.start_on_boot = true;
    save(&mut conn, &settings, |enabled| {
        assert!(enabled);
        Ok(())
    })
    .unwrap();
    settings.close_to_tray = false;
    save(&mut conn, &settings, |_| panic!("unexpected login update")).unwrap();
    settings.start_on_boot = false;
    assert!(save(&mut conn, &settings, |_| Err("denied".into())).is_err());
    assert!(load(&conn).unwrap().start_on_boot);
    save(&mut conn, &settings, |enabled| {
        assert!(!enabled);
        Ok(())
    })
    .unwrap();
    assert!(!load(&conn).unwrap().start_on_boot);
}
