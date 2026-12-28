use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use rusqlite::Connection;
use tauri::{Emitter, Manager};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

pub mod commands;
pub mod config;
pub mod db;
pub mod diff;
pub mod error;
pub mod events;
mod language;
#[cfg(windows)]
mod login;
pub mod rename;
pub mod snapshot;
mod storage;
pub mod store;
pub mod util;
pub mod watcher;

pub use error::AppError;


pub struct AppState {
    pub db: Arc<Mutex<Connection>>,
    pub cas: Arc<store::cas::CasStore>,
    pub data_dir: PathBuf,
    pub activity_log_path: PathBuf,
    pub supervisor: Mutex<watcher::supervisor::Supervisor>,

    pub close_to_tray: Arc<Mutex<bool>>,
}

impl AppState {
    pub fn db_arc(&self) -> Arc<Mutex<Connection>> {
        Arc::clone(&self.db)
    }
}

pub fn run() {
    #[cfg(windows)]
    if !storage::restart::ready() {
        return;
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "timefold_lib=info".into()),
        )
        .init();

    let builder = tauri::Builder::default()
        .manage(storage::Startup::default())
        .manage(Mutex::new(storage::RecoverySession::default()))
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if args.iter().any(|a| a == "--hidden") {
                return;
            }
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.show();
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
        }))
        .register_asynchronous_uri_scheme_protocol("zftm-snapshot", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let path = request.uri().path().to_string();
            std::thread::spawn(move || {
                let state = app.try_state::<AppState>();
                responder.respond(commands::snapshots::snapshot_image_response(state.as_deref(), &path));
            });
        })
        .plugin(tauri_plugin_dialog::init());
    // The plugin derives both the file and the display name from this key.
    #[cfg(not(windows))]
    let builder = {
        #[cfg(target_os = "macos")]
        let legacy = "Library/LaunchAgents/ZFileTimeMachine.plist";
        #[cfg(not(target_os = "macos"))]
        let legacy = ".config/autostart/ZFileTimeMachine.desktop";
        let name = match directories::BaseDirs::new()
            .and_then(|dirs| dirs.home_dir().join(legacy).try_exists().ok())
        {
            Some(false) => "TimeFold",
            _ => "ZFileTimeMachine",
        };
        builder.plugin(tauri_plugin_autostart::Builder::new()
            .app_name(name)
            .arg("--hidden")
            .build())
    };
    let builder = builder
        .setup(|app| {
            {
                let paths = app.path();
                for dir in [
                    paths.app_data_dir(),
                    paths.app_local_data_dir(),
                    paths.app_cache_dir(),
                    paths.app_config_dir(),
                    paths.app_log_dir(),
                ]
                .into_iter()
                .flatten()
                {
                    watcher::ignore::protect_path(&dir);
                }
                #[cfg(target_os = "macos")]
                if let Ok(home) = paths.home_dir() {
                    watcher::ignore::protect_path(&home.join("Library").join("WebKit").join(&app.config().identifier));
                }
            }

            let language = "en";
            let show_i = MenuItem::with_id(app, "show", language::text(language, "trayOpen"), true, None::<&str>)?;
            let sep    = PredefinedMenuItem::separator(app)?;
            let quit_i = MenuItem::with_id(app, "quit", language::text(language, "trayQuit"), true, None::<&str>)?;
            let menu   = Menu::with_items(app, &[&show_i, &sep, &quit_i])?;

            app.manage(language::TrayLabels { show: show_i, quit: quit_i });

            let mut tray_builder = TrayIconBuilder::new()
                .menu(&menu)
                .show_menu_on_left_click(false)
                .tooltip("TimeFold")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => {
                        if let Some(win) = app.get_webview_window("main") {
                            let _ = win.show();
                            let _ = win.set_focus();
                        }
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(win) = app.get_webview_window("main") {
                            let _ = win.show();
                            let _ = win.set_focus();
                        }
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            tray_builder.build(app)?;


            #[cfg(target_os = "windows")]
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_shadow(windows_version::OsVersion::current().build >= 22000);
            }

            if let Some(win) = app.get_webview_window("main") {
                let material = commands::appearance::apply_window_material(&win);
                tracing::info!("Window material: {material}");
            }

            if std::env::args().any(|a| a == "--hidden") {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.hide();
                }
            }

            #[cfg(windows)]
            if !cfg!(debug_assertions) {
                if let Err(error) = login::refresh() {
                    tracing::warn!("Could not refresh the TimeFold login item: {error}");
                }
            }
            storage::launch(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                commands::requests::cancel_open(window.app_handle(), false);
                let _ = window.emit("folder:cancel-open", ());
                let should_hide = window
                    .app_handle()
                    .try_state::<AppState>()
                    .map(|s| s.close_to_tray.lock().map(|g| *g).unwrap_or(true))
                    .unwrap_or(false);
                if should_hide {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            storage::storage_ready,
            storage::storage_location,
            storage::storage_paths,
            storage::open_storage_location,
            storage::preview_storage,
            storage::migrate_storage,
            storage::preview_library,
            storage::diagnose_library,
            storage::preview_recovery,
            storage::cancel_recovery,
            storage::recover_library,
            storage::select_library,
            storage::storage_quit,
            commands::dev::run_qa_suite,
            commands::folders::get_platform,
            commands::folders::list_folders,
            commands::folders::add_folder,
            commands::folders::confirm_folder,
            commands::requests::begin_folder_request,
            commands::requests::end_folder_request,
            commands::browse::more_directory,
            commands::folders::update_folder_config,
            commands::folders::rename_folder,
            commands::folders::remove_folder,
            storage::trash::restore_monitoring,
            storage::trash::preview_trash,
            storage::trash::delete_trash,
            storage::trash::pending_trash,
            storage::trash::retry_trash,
            commands::folders::toggle_folder_pause,
            commands::folders::get_folder_scan_progress,
            commands::snapshots::list_files,
            commands::snapshots::list_files_paged,
            commands::snapshots::list_snapshots,
            commands::snapshots::trigger_manual_snapshot,
            commands::timeline::folder_timeline,
            commands::timeline::folder_history_diff,
            commands::timeline::capture_folder,
            commands::timeline::set_folder_point_note,
            commands::timeline::preview_folder,
            commands::timeline::restore_folder,
            commands::snapshots::run_gc,
            commands::snapshots::set_file_override,
            commands::snapshots::set_path_override,
            commands::snapshots::cleanup_orphaned_files,
            commands::snapshots::get_dedup_stats,
            commands::snapshots::get_cas_size,
            commands::snapshots::list_activity_log,
            commands::snapshots::run_integrity_check,
            commands::snapshots::get_storage_breakdown,
            commands::snapshots::snapshot_line_stats,
            commands::appearance::get_window_material,
            commands::browse::list_directory,
            commands::appearance::set_window_theme,
            commands::recover::bulk_recover,
            commands::recover::open_path,
            commands::rewind::preview_diff,
            commands::rewind::rewind_to,
            language::sync_language,
            commands::settings::get_global_settings,
            commands::settings::update_global_settings,
            commands::notes::set_file_note,
            commands::notes::set_snapshot_note,
            commands::notes::search_notes,
        ]);
    let context = tauri::generate_context!();
    #[cfg(windows)]
    storage::restart::run(builder, context);
    #[cfg(not(windows))]
    builder.run(context).expect("error while running TimeFold");
}
