mod discovery;
mod error;
mod mcp;
mod mcp_configuration;
mod models;
pub mod portable;
mod process;
mod profiles;
mod provider_config;
mod sessions;
mod store;
mod window;

use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};

use chrono::Utc;

use tauri::{Emitter, Manager, WindowEvent};

use models::{
    AppState, DiscoveryReport, ProfileIssue, ProviderConfigInput, ProviderConfigTemplate,
    ProviderConfigView, ProviderSwitchResult, ProviderWorkspaceSnapshot,
};
use store::Store;

struct AppContext {
    data_dir: PathBuf,
    store: OnceLock<Mutex<Store>>,
    snapshot_watcher: OnceLock<()>,
    provider_scan_cache: Mutex<HashMap<String, Arc<Mutex<sessions::IncrementalSessionCache>>>>,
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
    // Report database startup errors through the retryable workspace gate.
    if context.store.get().is_none() {
        let store = Store::open(&context.data_dir).map_err(String::from)?;
        let _ = context.store.set(Mutex::new(store));
    }
    context
        .store
        .get()
        .expect("store initialized")
        .lock()
        .map_err(|_| "local database lock is unavailable".to_string())
}

#[tauri::command]
fn get_app_state(context: tauri::State<'_, AppContext>) -> Result<AppState, String> {
    let profiles = lock_store(&context)?
        .list_selectable_profiles()
        .map_err(String::from)?;
    Ok(AppState {
        data_dir: context.data_dir.to_string_lossy().to_string(),
        platform: std::env::consts::OS.to_string(),
        profiles,
    })
}

#[tauri::command]
async fn discover_profiles(
    context: tauri::State<'_, AppContext>,
) -> Result<DiscoveryReport, String> {
    let data_dir = context.data_dir.clone();
    let report =
        tauri::async_runtime::spawn_blocking(move || -> Result<DiscoveryReport, String> {
            let store = Store::open(&data_dir).map_err(String::from)?;
            let mut issues =
                provider_config::recover_all(&data_dir, &store).map_err(String::from)?;
            let mut report = discover_and_register(&store)?;
            issues
                .extend(provider_config::poll_official_snapshots(&data_dir).map_err(String::from)?);
            report.issues.extend(issues);
            Ok(report)
        })
        .await
        .map_err(|_| "配置目录检测任务失败".to_string())??;
    context.snapshot_watcher.get_or_init(|| {
        provider_config::start_official_snapshot_watcher(context.data_dir.clone());
    });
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
async fn provider_workspace(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
) -> Result<ProviderWorkspaceSnapshot, String> {
    let store = lock_store(&context)?;
    let profile = store.get_profile(&profile_id).map_err(String::from)?;
    profiles::workspace(&store, &profile)
}

#[tauri::command]
async fn provider_session_stats(
    context: tauri::State<'_, AppContext>,
    profile_id: String,
) -> Result<sessions::SessionStats, String> {
    let (profile, workspace) = {
        let store = lock_store(&context)?;
        let profile = store.get_profile(&profile_id).map_err(String::from)?;
        let workspace = profiles::workspace(&store, &profile)?;
        (profile, workspace)
    };
    // Never hold the store or the global cache lock while traversing files.
    let cache = context
        .provider_scan_cache
        .lock()
        .map_err(|_| "会话统计缓存不可用")?
        .entry(profile_id)
        .or_default()
        .clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut cache = cache.lock().map_err(|_| "会话统计缓存不可用".to_string())?;
        Ok(sessions::statistics(&profile, workspace, &mut cache))
    })
    .await
    .map_err(|_| "会话统计任务失败".to_string())?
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
        discovery::check_profile_root(&profile)?;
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

fn discover_and_register(store: &Store) -> Result<DiscoveryReport, String> {
    let current = store.list_profiles().map_err(String::from)?;
    let scan = discovery::discover(&current);
    register_discovery(store, current, scan, discovery::initial_home)
}

fn register_discovery(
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
            || profile.last_seen_at.is_none()
            || discovery::check_home_path(&home).is_err()
            || !home.is_dir()
        {
            continue;
        }
        let config = home.join("config.toml");
        if discovery::is_codex_config(&config)
            || (!profile.providers.is_empty() && discovery::check_file(&config).is_err())
            || !store
                .list_provider_ids(&profile.id)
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
    let mut issues = Vec::new();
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
        // Temporary loss of a fingerprint must never erase saved keys or snapshots.
        let message = discovery::check_home_path(&profile.home_path())
            .err()
            .unwrap_or_else(|| "配置目录不可用，请重新检测".into());
        store
            .mark_profile_unavailable(&profile.id, &message, &checked_at)
            .map_err(String::from)?;
        issues.push(ProfileIssue {
            profile_id: profile.id.clone(),
            message,
        });
        unavailable_count += 1;
    }
    Ok(DiscoveryReport {
        candidates_scanned: scan.candidates_scanned,
        discovered_count,
        added_count,
        refreshed_count,
        removed_count: 0,
        issues,
        unavailable_count,
        profiles: store.list_selectable_profiles().map_err(String::from)?,
    })
}

pub fn run() {
    let data_dir = portable::resolve_data_dir()
        .unwrap_or_else(|error| panic!("failed to initialize portable storage: {error}"));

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
            store: OnceLock::new(),
            snapshot_watcher: OnceLock::new(),
            provider_scan_cache: Mutex::default(),
        })
        .invoke_handler(tauri::generate_handler![
            get_app_state,
            discover_profiles,
            provider_config_templates,
            provider_config_read,
            provider_config_reveal_key,
            provider_config_save,
            provider_switch,
            provider_workspace,
            provider_session_stats,
            restart_codex_client,
            mcp::ensure_image_mcp,
            mcp::refresh_image_mcp_if_installed,
            mcp::repair_image_mcp,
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
fn link_test_directory(target: &Path, link: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let output = std::process::Command::new("powershell.exe")
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "New-Item -ItemType Junction -Path $env:TEST_LINK -Target $env:TEST_TARGET -ErrorAction Stop | Out-Null"])
            .env("TEST_LINK", link)
            .env("TEST_TARGET", target)
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    assert!(discovery::is_link_or_reparse(
        &fs::symlink_metadata(link).unwrap()
    ));
}

#[cfg(test)]
mod workspace_tests {
    use super::*;

    fn scan(_data: &Path, store: &Store, fallback: Option<&Path>) -> Vec<models::Profile> {
        register_discovery(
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
            let workspace = profiles::workspace(&store, &profile).unwrap();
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
        let reloaded = scan(data, &store, Some(&home)).pop().unwrap();
        assert_eq!(reloaded.id, pending.id);
        assert_eq!(
            profiles::workspace(&store, &reloaded)
                .unwrap()
                .provider_buckets
                .len(),
            3
        );
        provider_config::poll_official_snapshots(data).unwrap();
        assert!(!home.exists());
        provider_config::switch(data, &store, &pending.id, "relay").unwrap();
        assert!(home.join("config.toml").is_file() && home.join("auth.json").is_file());
        assert!(!fs::read_to_string(home.join("config.toml"))
            .unwrap()
            .contains("draft"));
        let active = scan(data, &store, None).pop().unwrap();
        assert_eq!(active.discovery_state, "active");
        assert_eq!(active.id, pending.id);
        assert_eq!(active.provider_id, "relay");
        let workspace = profiles::workspace(&store, &active).unwrap();
        assert_eq!(workspace.provider_buckets.len(), 3);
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
