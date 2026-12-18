mod app_server;
mod discovery;
mod error;
mod mcp;
mod mcp_configuration;
mod models;
pub mod portable;
mod process;
mod profiles;
mod provider_config;
mod replication;
mod sessions;
mod store;
mod window;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use chrono::Utc;

use tauri::{Emitter, Manager, WindowEvent};

use models::{
    AppState, ArchiveCleanupPreview, ArchiveCleanupResult, DiscoveryReport, ProviderConfigInput,
    ProviderConfigTemplate, ProviderConfigView, ProviderSwitchResult, ProviderWorkspaceSnapshot,
    ReplicaMapping, ReplicationPreview, ReplicationProgress, ReplicationResult, SessionRecord,
    UpdateSyncPreview,
};
use store::Store;

struct AppContext {
    data_dir: PathBuf,
    store: Mutex<Store>,
    provider_scan_cache: Arc<Mutex<HashMap<String, sessions::IncrementalSessionCache>>>,
}

pub struct AppLifecycle {
    allow_exit: AtomicBool,
}

impl AppLifecycle {
    fn new() -> Self {
        Self {
            allow_exit: AtomicBool::new(false),
        }
    }
}

pub fn show_main_window(app: &tauri::AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("main") {
        window::arrange_initial_window(&window)?;
        window::remove_native_border(&window)?;
        window.unminimize()?;
        window.show()?;
        window.set_focus()?;
    }
    Ok(())
}

fn lock_store(context: &AppContext) -> Result<std::sync::MutexGuard<'_, Store>, String> {
    context
        .store
        .lock()
        .map_err(|_| "local database lock is unavailable".to_string())
}

#[tauri::command]
fn get_app_state(context: tauri::State<'_, AppContext>) -> Result<AppState, String> {
    let profiles = lock_store(&context)?
        .list_selectable_profiles()
        .map_err(String::from)?;
    let app_server_path = profiles
        .iter()
        .find_map(|profile| app_server::detect(profile.app_path.as_deref()))
        .or_else(|| app_server::detect(None))
        .map(|path| path.to_string_lossy().to_string());
    Ok(AppState {
        data_dir: context.data_dir.to_string_lossy().to_string(),
        platform: std::env::consts::OS.to_string(),
        profiles,
        app_server_path,
    })
}

#[tauri::command]
fn discover_profiles(context: tauri::State<'_, AppContext>) -> Result<DiscoveryReport, String> {
    let recovery_store = Store::open(&context.data_dir).map_err(String::from)?;
    provider_config::recover_transactions(&context.data_dir, &recovery_store)
        .map_err(String::from)?;
    let report = {
        let store = lock_store(&context)?;
        discover_and_register(&context.data_dir, &store)?
    };
    provider_config::poll_official_snapshots(&context.data_dir).map_err(String::from)?;
    Ok(report)
}

#[tauri::command]
fn provider_config_templates() -> Vec<ProviderConfigTemplate> {
    provider_config::templates()
}

#[tauri::command]
fn provider_config_read(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    provider_id: String,
) -> Result<ProviderConfigView, String> {
    let store = lock_store(&context)?;
    provider_config::read(&context.data_dir, &store, &profile_id, &provider_id)
        .map_err(String::from)
}

#[tauri::command]
fn provider_config_reveal_key(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    provider_id: String,
) -> Result<String, String> {
    let store = lock_store(&context)?;
    provider_config::reveal_key(&store, &profile_id, &provider_id).map_err(String::from)
}

#[tauri::command]
fn provider_config_save(
    context: tauri::State<'_, AppContext>,
    input: ProviderConfigInput,
) -> Result<ProviderConfigView, String> {
    let store = lock_store(&context)?;
    provider_config::save(&context.data_dir, &store, input).map_err(String::from)
}

#[tauri::command]
async fn provider_switch(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    provider_id: String,
) -> Result<ProviderSwitchResult, String> {
    let data_dir = context.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        if profile.discovery_state == "pending" {
            let home = discovery::initial_home()?.ok_or("未检测到 ChatGPT 客户端，请重新检测")?;
            if discovery::normalized_path_key(&home)
                != discovery::normalized_path_key(&profile.home_path())
            {
                return Err("当前配置目录已变化，请重新检测后再使用".into());
            }
        }
        provider_config::switch(&data_dir, &store, &profile_id, &provider_id).map_err(String::from)
    })
    .await
    .map_err(|error| format!("provider switch task failed: {error}"))?
}

#[tauri::command]
fn scan_sessions(
    context: tauri::State<'_, AppContext>,
    profile_id: Option<String>,
) -> Result<Vec<SessionRecord>, String> {
    let store = lock_store(&context)?;
    if let Some(profile_id) = profile_id {
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        return sessions::scan_profile(&profile)
            .map(|values| {
                values
                    .iter()
                    .map(|value| value.to_record(&profile))
                    .collect()
            })
            .map_err(String::from);
    }
    let profiles = store.list_active_profiles().map_err(String::from)?;
    sessions::aggregate_sessions(&profiles).map_err(String::from)
}

#[tauri::command]
async fn provider_workspace(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    provider_id: Option<String>,
) -> Result<ProviderWorkspaceSnapshot, String> {
    let profile = {
        let store = lock_store(&context)?;
        store.get_profile(&profile_id).map_err(String::from)?
    };
    let cache = Arc::clone(&context.provider_scan_cache);
    let data_dir = context.data_dir.clone();

    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let mut profile = profile;
        let configured = prepare_workspace(&store, &mut profile)?;
        let pending = profile.discovery_state == "pending";
        let mut session_cache = cache
            .lock()
            .map_err(|_| "provider scan cache lock is unavailable".to_string())?
            .remove(&profile_id)
            .unwrap_or_default();
        let snapshots = if pending {
            Ok(Vec::new())
        } else {
            sessions::scan_profile_incremental(&profile, &mut session_cache)
        };
        cache
            .lock()
            .map_err(|_| "provider scan cache lock is unavailable".to_string())?
            .insert(profile_id, session_cache);
        let snapshots = snapshots.map_err(String::from)?;
        let mappings = if pending {
            Vec::new()
        } else {
            replication::reconcile_archived_mappings(&store, &profile.id, &snapshots)
                .map_err(String::from)?
        };
        let scan = replication::provider_scan_from_snapshots(&profile, &mappings, snapshots)
            .map_err(String::from)?;
        let mut workspace = scan.workspace(provider_id.as_deref());
        for bucket in &mut workspace.provider_buckets {
            bucket.configured |= configured.contains(&bucket.provider_id);
        }
        Ok(workspace)
    })
    .await
    .map_err(|error| format!("provider scan task failed: {error}"))?
}

// Include saved drafts on every refresh, even before Codex has created any sessions.
fn prepare_workspace(
    store: &Store,
    profile: &mut models::Profile,
) -> Result<HashSet<String>, String> {
    let home = profile.home_path();
    discovery::check_home_path(&home)?;
    let configured = store
        .list_provider_configs(&profile.id)
        .map_err(String::from)?
        .into_iter()
        .map(|row| row.provider_id)
        .collect::<HashSet<_>>();
    let disk = discovery::describe_home(home.clone(), "当前配置");
    profile.providers = disk.providers;
    for id in configured.iter().map(String::as_str) {
        if !profile.providers.iter().any(|entry| entry.id == id) {
            profile.providers.push(models::DiscoveredProvider {
                id: id.into(),
                source_file: home.join("config.toml").to_string_lossy().into_owned(),
                active: false,
            });
        }
    }
    Ok(configured)
}

#[tauri::command]
async fn archive_cleanup_preview(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    provider_id: String,
) -> Result<ArchiveCleanupPreview, String> {
    let data_dir = context.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        replication::preview_archive_cleanup(&store, &profile, &provider_id).map_err(String::from)
    })
    .await
    .map_err(|error| format!("archive cleanup preview task failed: {error}"))?
}

#[tauri::command]
async fn archive_cleanup_execute(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    provider_id: String,
    thread_ids: Vec<String>,
    force_close_client: bool,
) -> Result<ArchiveCleanupResult, String> {
    let data_dir = context.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        replication::cleanup_archived_sessions(
            &data_dir,
            &store,
            &profile,
            &provider_id,
            &thread_ids,
            force_close_client,
        )
        .map_err(String::from)
    })
    .await
    .map_err(|error| format!("archive cleanup task failed: {error}"))?
}

#[tauri::command]
async fn invalid_child_cleanup_preview(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    provider_id: String,
) -> Result<ArchiveCleanupPreview, String> {
    let data_dir = context.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        replication::preview_invalid_child_cleanup(&store, &profile, &provider_id)
            .map_err(String::from)
    })
    .await
    .map_err(|error| format!("child cleanup preview task failed: {error}"))?
}

#[tauri::command]
async fn invalid_child_cleanup_execute(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    provider_id: String,
    thread_ids: Vec<String>,
    force_close_client: bool,
) -> Result<ArchiveCleanupResult, String> {
    let data_dir = context.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        replication::cleanup_invalid_child_sessions(
            &data_dir,
            &store,
            &profile,
            &provider_id,
            &thread_ids,
            force_close_client,
        )
        .map_err(String::from)
    })
    .await
    .map_err(|error| format!("child cleanup task failed: {error}"))?
}

#[tauri::command]
async fn replication_preview(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    source_thread_ids: Vec<String>,
) -> Result<ReplicationPreview, String> {
    let data_dir = context.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        replication::preview(&store, &profile, &source_thread_ids).map_err(String::from)
    })
    .await
    .map_err(|error| format!("replication preview task failed: {error}"))?
}

#[tauri::command]
async fn replication_execute(
    app: tauri::AppHandle,
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    source_thread_ids: Vec<String>,
    force_close_client: bool,
    expected_target_provider: Option<String>,
    request_id: String,
) -> Result<ReplicationResult, String> {
    let data_dir = context.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        let report = |progress: ReplicationProgress| {
            let _ = app.emit("replication-progress", progress);
        };
        replication::execute(
            &data_dir,
            &store,
            &profile,
            &source_thread_ids,
            force_close_client,
            &request_id,
            expected_target_provider.as_deref(),
            &report,
        )
        .map_err(String::from)
    })
    .await
    .map_err(|error| format!("replication execute task failed: {error}"))?
}

#[tauri::command]
async fn replication_migrate(
    app: tauri::AppHandle,
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    source_thread_ids: Vec<String>,
    force_close_client: bool,
    request_id: String,
) -> Result<ReplicationResult, String> {
    let data_dir = context.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        let report = |progress: ReplicationProgress| {
            let _ = app.emit("replication-progress", progress);
        };
        replication::migrate(
            &data_dir,
            &store,
            &profile,
            &source_thread_ids,
            force_close_client,
            &request_id,
            &report,
        )
        .map_err(String::from)
    })
    .await
    .map_err(|error| format!("replication migration task failed: {error}"))?
}

#[tauri::command]
async fn restart_codex_client(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
) -> Result<bool, String> {
    let data_dir = context.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        let home = profile.home_path();
        let started =
            process::force_restart(profile.app_path.as_deref(), &home).map_err(String::from)?;
        if !started {
            return Err("未检测到 ChatGPT 启动路径".into());
        }
        Ok(true)
    })
    .await
    .map_err(|error| format!("ChatGPT restart task failed: {error}"))?
}

#[tauri::command]
async fn replication_sync_updates(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    force_close_client: bool,
) -> Result<ReplicationResult, String> {
    let data_dir = context.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        replication::sync_updates(&data_dir, &store, &profile, force_close_client)
            .map_err(String::from)
    })
    .await
    .map_err(|error| format!("replication update sync task failed: {error}"))?
}

#[tauri::command]
async fn replication_sync_preview(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
) -> Result<UpdateSyncPreview, String> {
    let data_dir = context.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = Store::open(&data_dir).map_err(String::from)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        replication::preview_updates(&store, &profile).map_err(String::from)
    })
    .await
    .map_err(|error| format!("replication update preview task failed: {error}"))?
}

#[tauri::command]
fn replication_history(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
) -> Result<Vec<ReplicaMapping>, String> {
    let store = lock_store(&context)?;
    replication::history(&store, &profile_id).map_err(String::from)
}

#[tauri::command]
fn replication_cleanup_orphans(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
    force_close_client: bool,
) -> Result<Vec<ReplicaMapping>, String> {
    let store = lock_store(&context)?;
    let profile = store.get_profile(&profile_id).map_err(String::from)?;
    replication::cleanup_orphans(&store, &profile, force_close_client).map_err(String::from)
}

fn discover_and_register(
    data_dir: &std::path::Path,
    store: &Store,
) -> Result<DiscoveryReport, String> {
    let current = store.list_profiles().map_err(String::from)?;
    let scan = discovery::discover(&current);
    register_discovery(data_dir, store, current, scan, discovery::initial_home)
}

fn register_discovery(
    data_dir: &Path,
    store: &Store,
    current: Vec<models::Profile>,
    mut scan: discovery::DiscoveryScan,
    initial_home: impl FnOnce() -> Result<Option<PathBuf>, String>,
) -> Result<DiscoveryReport, String> {
    // Keep trusted, already registered homes when only the config files exist.
    // Never use this weaker test for arbitrary sibling or managed directories.
    let found = scan
        .instances
        .iter()
        .map(|i| discovery::normalized_path_key(&i.home))
        .collect::<HashSet<_>>();
    for profile in &current {
        let home = profile.home_path();
        if found.contains(&discovery::normalized_path_key(&home))
            || !home.is_dir()
            || profile.discovery_state != "active"
            || discovery::check_home_path(&home).is_err()
        {
            continue;
        }
        if discovery::is_codex_config(&home.join("config.toml"))
            || !store
                .list_provider_configs(&profile.id)
                .map_err(String::from)?
                .is_empty()
        {
            scan.instances
                .push(discovery::describe_home(home, "已登记实例"));
        }
    }
    let mut pending = false;
    if scan.instances.is_empty() {
        if let Some(home) = initial_home()? {
            discovery::check_home_path(&home)?;
            pending = !discovery::is_codex_config(&home.join("config.toml"));
            scan.instances
                .push(discovery::describe_home(home, "ChatGPT 配置目录"));
        }
    }
    let discovered_count = scan.instances.len();
    let mut by_path = current
        .iter()
        .map(|profile| {
            (
                discovery::normalized_path_key(&profile.home_path()),
                profile.clone(),
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    let mut added_count = 0;
    let mut refreshed_count = 0;
    let mut removed_count = 0;
    let mut unavailable_count = 0;
    let mut seen_paths = HashSet::new();
    let checked_at = Utc::now().to_rfc3339();
    for instance in scan.instances {
        let key = discovery::normalized_path_key(&instance.home);
        seen_paths.insert(key.clone());
        let mut refreshed = profiles::from_discovery(instance);
        if pending {
            refreshed.discovery_state = "pending".into();
            refreshed.last_seen_at = None;
        }
        if let Some(existing) = by_path.get(&key) {
            refreshed.id = existing.id.clone();
            refreshed.name = existing.name.clone();
            refreshed.created_at = existing.created_at.clone();
            if refreshed.discovery_source == "已登记实例" {
                refreshed.discovery_source = existing.discovery_source.clone();
            }
            let provider_is_configured = discovery::read_toml(
                &refreshed.home_path().join("config.toml"),
            )
            .is_some_and(|config| {
                config.get("model_provider").is_some() || config.get("profile").is_some()
            });
            if !provider_is_configured {
                refreshed.provider_id = existing.provider_id.clone();
                refreshed.kind = existing.kind.clone();
                if !existing.providers.is_empty() {
                    refreshed.providers = existing.providers.clone();
                }
            }
            if refreshed.app_path.is_none() {
                refreshed.app_path = existing
                    .app_path
                    .as_deref()
                    .filter(|path| process::is_restartable_client_path(path))
                    .map(str::to_string);
            }
            store
                .refresh_discovered_profile(&refreshed)
                .map_err(String::from)?;
            refreshed_count += 1;
        } else {
            store.insert_profile(&refreshed).map_err(String::from)?;
            by_path.insert(key, refreshed);
            added_count += 1;
        }
    }

    for profile in &current {
        let key = discovery::normalized_path_key(&profile.home_path());
        if seen_paths.contains(&key) {
            continue;
        }
        if profile.discovery_state == "pending"
            || discovery::check_home_path(&profile.home_path()).is_err()
        {
            store
                .mark_profile_unavailable(&profile.id, "配置目录不可用，请重新检测", &checked_at)
                .map_err(String::from)?;
            unavailable_count += 1;
            continue;
        }
        match discovery::validate_codex_home(&profile.home_path()) {
            discovery::CodexHomeStatus::Unavailable => {
                store
                    .mark_profile_unavailable(&profile.id, "目录不存在或当前无法访问", &checked_at)
                    .map_err(String::from)?;
                unavailable_count += 1;
            }
            discovery::CodexHomeStatus::Invalid => {
                if let Some(snapshot_path) = store
                    .remove_profile_index(&profile.id)
                    .map_err(String::from)?
                {
                    remove_owned_snapshot(data_dir, Path::new(&snapshot_path));
                }
                removed_count += 1;
            }
            discovery::CodexHomeStatus::Valid => {
                // A valid registered path should normally be returned by the
                // candidate scan. Keep it active if a source was temporarily
                // unavailable during the scan.
                let mut restored = profile.clone();
                restored.app_path = restored
                    .app_path
                    .as_deref()
                    .filter(|path| process::is_restartable_client_path(path))
                    .map(str::to_string);
                restored.discovery_state = "active".into();
                restored.last_seen_at = Some(checked_at.clone());
                restored.unavailable_reason = None;
                store
                    .refresh_discovered_profile(&restored)
                    .map_err(String::from)?;
                refreshed_count += 1;
            }
        }
    }
    Ok(DiscoveryReport {
        candidates_scanned: scan.candidates_scanned,
        discovered_count,
        added_count,
        refreshed_count,
        removed_count,
        unavailable_count,
        profiles: store.list_selectable_profiles().map_err(String::from)?,
    })
}

fn remove_owned_snapshot(data_dir: &Path, snapshot_path: &Path) {
    let snapshot_root = data_dir.join("auth-snapshots");
    if !snapshot_path.starts_with(&snapshot_root) {
        return;
    }
    let _ = fs::remove_file(snapshot_path);
    if let Some(parent) = snapshot_path.parent() {
        let _ = fs::remove_dir(parent);
    }
}

pub fn run() {
    let data_dir = portable::resolve_data_dir()
        .unwrap_or_else(|error| panic!("failed to initialize portable storage: {error}"));
    let store = Store::open(&data_dir)
        .unwrap_or_else(|error| panic!("failed to open local database: {error}"));
    if let Err(error) = provider_config::recover_transactions(&data_dir, &store) {
        eprintln!("failed to recover provider switch transaction: {error}");
    }
    if let Err(error) = discover_and_register(&data_dir, &store) {
        eprintln!("failed to discover local profiles: {error}");
    }
    if let Err(error) = provider_config::poll_official_snapshots(&data_dir) {
        eprintln!("failed to capture initial official auth snapshot: {error}");
    }
    provider_config::start_official_snapshot_watcher(data_dir.clone());

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .manage(AppLifecycle::new())
        .setup(|app| {
            app.handle()
                .plugin(tauri_plugin_updater::Builder::new().build())?;
            let icon = app.default_window_icon().cloned();
            if let Some(window) = app.get_webview_window("main") {
                if let Some(icon) = icon.clone() {
                    window.set_icon(icon)?;
                }
                window.set_resizable(false)?;
                window.set_maximizable(false)?;
                window::remove_native_border(&window)?;
                window::arrange_initial_window(&window)?;
                window.show()?;
                window.set_focus()?;
                let close_window = window.clone();
                window.on_window_event(move |event| match event {
                    WindowEvent::ScaleFactorChanged { .. } => {
                        let _ = window::arrange_initial_window(&close_window);
                        let _ = window::remove_native_border(&close_window);
                    }
                    WindowEvent::CloseRequested { api, .. } => {
                        if !close_window
                            .app_handle()
                            .state::<AppLifecycle>()
                            .allow_exit
                            .load(Ordering::SeqCst)
                        {
                            api.prevent_close();
                            let _ = close_window.hide();
                        }
                    }
                    _ => {}
                });
            }
            let menu = tauri::menu::MenuBuilder::new(app)
                .text("show-main-window", "显示主窗口")
                .text("check-update", "检查更新")
                .separator()
                .text("exit-app", "退出")
                .build()?;
            let mut tray_builder = tauri::tray::TrayIconBuilder::with_id("main-tray")
                .menu(&menu)
                .tooltip("ChatGPT中转工具")
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show-main-window" => {
                        let _ = show_main_window(app);
                    }
                    "check-update" => {
                        let _ = show_main_window(app);
                        let _ = app.emit("app://check-update", ());
                    }
                    "exit-app" => {
                        app.state::<AppLifecycle>()
                            .allow_exit
                            .store(true, Ordering::SeqCst);
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if matches!(
                        event,
                        tauri::tray::TrayIconEvent::Click {
                            button: tauri::tray::MouseButton::Left,
                            button_state: tauri::tray::MouseButtonState::Up,
                            ..
                        }
                    ) {
                        let _ = show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = icon {
                tray_builder = tray_builder.icon(icon);
            }
            tray_builder.build(app)?;
            Ok(())
        })
        .manage(AppContext {
            data_dir,
            store: Mutex::new(store),
            provider_scan_cache: Arc::new(Mutex::new(HashMap::new())),
        })
        .invoke_handler(tauri::generate_handler![
            get_app_state,
            discover_profiles,
            provider_config_templates,
            provider_config_read,
            provider_config_reveal_key,
            provider_config_save,
            provider_switch,
            scan_sessions,
            provider_workspace,
            archive_cleanup_preview,
            archive_cleanup_execute,
            invalid_child_cleanup_preview,
            invalid_child_cleanup_execute,
            replication_preview,
            replication_execute,
            replication_migrate,
            restart_codex_client,
            mcp::ensure_image_mcp,
            mcp::refresh_image_mcp_if_installed,
            mcp::repair_image_mcp,
            replication_sync_preview,
            replication_sync_updates,
            replication_history,
            replication_cleanup_orphans,
        ])
        .build(tauri::generate_context!())
        .expect("error while building ChatGPT relay tool")
        .run(|app, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen {
                has_visible_windows: false,
                ..
            } = event
            {
                let _ = show_main_window(app);
            }

            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}

#[cfg(test)]
mod workspace_tests {
    use super::*;

    fn scan(data: &Path, store: &Store, fallback: Option<&Path>) -> Vec<models::Profile> {
        register_discovery(
            data,
            store,
            store.list_profiles().unwrap(),
            discovery::DiscoveryScan {
                candidates_scanned: 0,
                instances: Vec::new(),
            },
            || Ok(fallback.map(Path::to_path_buf)),
        )
        .unwrap()
        .profiles
    }

    #[test]
    fn first_use_can_apply_official_without_any_login_or_sessions() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path();
        let home = data.join("new").join(".codex");
        let store = Store::open(data).unwrap();
        let mut profile = scan(data, &store, Some(&home)).pop().unwrap();
        for first_use in [true, false] {
            prepare_workspace(&store, &mut profile).unwrap();
            let workspace = replication::provider_scan_from_snapshots(&profile, &[], Vec::new())
                .unwrap()
                .workspace(None);
            assert_eq!(workspace.provider_buckets.len(), 1);
            let official = &workspace.provider_buckets[0];
            assert_eq!(official.provider_id, "openai");
            assert!(official.configured);
            assert_eq!(official.is_current, !first_use);
            let view = provider_config::read(data, &store, &profile.id, "openai").unwrap();
            assert_eq!(view.auth_kind, "missing");
            assert_eq!(view.official_auth_snapshot_status, "missing");
            assert!(view.can_switch);
            assert_eq!(home.exists(), !first_use);

            provider_config::switch(data, &store, &profile.id, "openai").unwrap();
            let config = fs::read_to_string(home.join("config.toml"))
                .unwrap()
                .parse::<toml::Value>()
                .unwrap();
            assert_eq!(config["model_provider"].as_str(), Some("openai"));
            assert!(!home.join("auth.json").exists());
            profile = store.get_profile(&profile.id).unwrap();
            assert_eq!(profile.discovery_state, "active");
        }
    }

    #[test]
    fn first_use_and_restarts_preserve_the_directory_and_database_only_providers() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path();
        let home = data.join("new").join(".codex");
        let store = Store::open(data).unwrap();
        assert!(scan(data, &store, None).is_empty());
        let pending = scan(data, &store, Some(&home)).pop().unwrap();
        assert_eq!(pending.discovery_state, "pending");
        for id in ["relay", "draft"] {
            provider_config::save(
                data,
                &store,
                ProviderConfigInput {
                    profile_id: pending.id.clone(),
                    provider_id: id.into(),
                    base_url: Some("https://example.invalid/v1".into()),
                    api_key: Some("test-only-key".into()),
                    template: None,
                },
            )
            .unwrap();
        }
        drop(store);
        let store = Store::open(data).unwrap();
        let mut reloaded = scan(data, &store, Some(&home)).pop().unwrap();
        assert_eq!(reloaded.id, pending.id);
        assert_eq!(prepare_workspace(&store, &mut reloaded).unwrap().len(), 2);
        provider_config::poll_official_snapshots(data).unwrap();
        assert!(!home.exists());
        provider_config::switch(data, &store, &pending.id, "relay").unwrap();
        assert!(home.join("config.toml").is_file() && home.join("auth.json").is_file());
        assert!(!fs::read_to_string(home.join("config.toml"))
            .unwrap()
            .contains("draft"));
        let mut active = scan(data, &store, None).pop().unwrap();
        assert_eq!(active.discovery_state, "active");
        assert_eq!(active.id, pending.id);
        assert_eq!(active.provider_id, "relay");
        let configured = prepare_workspace(&store, &mut active).unwrap();
        assert!(configured.contains("draft"));
        let workspace = replication::provider_scan_from_snapshots(&active, &[], Vec::new())
            .unwrap()
            .workspace(None);
        assert!(workspace
            .provider_buckets
            .iter()
            .any(|bucket| bucket.provider_id == "draft" && !bucket.is_current));
        assert_eq!(workspace.provider_buckets[0].provider_id, "openai");
        assert!(workspace.provider_buckets[0].configured);
        assert!(!workspace.provider_buckets[0].is_current);
        fs::remove_file(home.join("config.toml")).unwrap();
        let repairable = scan(data, &store, None).pop().unwrap();
        assert_eq!(repairable.provider_id, "relay");
        assert!(
            provider_config::read(data, &store, &repairable.id, "relay")
                .unwrap()
                .has_pending_changes
        );
        assert!(!home.join("config.toml").exists());
    }
}
