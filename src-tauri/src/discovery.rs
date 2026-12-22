use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};

use crate::models::{DiscoveredConfigProfile, DiscoveredProvider, Profile, ProfileKind};

const MAX_CONFIG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_METADATA_BYTES: u64 = 4 * 1024 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 512;

#[derive(Debug, Clone)]
pub struct DiscoveredInstance {
    pub home: PathBuf,
    pub name: String,
    pub kind: ProfileKind,
    pub provider_id: String,
    pub discovery_source: String,
    pub providers: Vec<DiscoveredProvider>,
    pub config_profiles: Vec<DiscoveredConfigProfile>,
    pub app_path: Option<String>,
}

#[derive(Debug)]
pub struct DiscoveryScan {
    pub candidates_scanned: usize,
    pub instances: Vec<DiscoveredInstance>,
}

#[derive(Debug, Clone)]
struct Candidate {
    path: PathBuf,
    source: String,
    name_hint: Option<String>,
    app_path: Option<String>,
}

#[derive(Debug, Default)]
struct ConfigMetadata {
    active_provider: String,
    providers: Vec<DiscoveredProvider>,
    config_profiles: Vec<DiscoveredConfigProfile>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstanceStoreFile {
    #[serde(default)]
    instances: Vec<ManagedInstanceReference>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedInstanceReference {
    name: Option<String>,
    user_data_dir: String,
}

pub fn discover(known_profiles: &[Profile]) -> DiscoveryScan {
    let mut candidates = Vec::new();
    // A running ChatGPT instance is the strongest source of truth because it
    // carries the exact CODEX_HOME currently used by the desktop client.
    collect_process_candidates(&mut candidates);
    if let Some(path) = std::env::var_os("CODEX_HOME").map(PathBuf::from) {
        push_candidate(&mut candidates, path, "CODEX_HOME 环境变量", None, None);
    }
    for profile in known_profiles {
        push_candidate(
            &mut candidates,
            profile.home_path(),
            "已登记实例",
            Some(profile.name.clone()),
            profile.app_path.clone(),
        );
    }
    // Keep the default home after explicitly registered homes.  The remaining
    // standard roots are lower-priority fallbacks and are merged afterwards.
    collect_standard_candidates(&mut candidates);
    collect_managed_metadata_candidates(&mut candidates);

    discover_candidates(candidates)
}

fn collect_standard_candidates(candidates: &mut Vec<Candidate>) {
    if let Some(home) = dirs::home_dir() {
        push_candidate(
            candidates,
            home.join(".codex"),
            "Codex 默认目录",
            Some("当前登录账号".into()),
            None,
        );
        for root in known_cockpit_roots(&home) {
            collect_directories(
                &root.join("instances").join("codex"),
                "Cockpit Tools 托管实例",
                candidates,
            );
        }
    }

    if let Some(extra_roots) = std::env::var_os("CODEX_SYNC_DISCOVERY_ROOTS") {
        for root in std::env::split_paths(&extra_roots) {
            collect_directories(&root, "用户配置的发现目录", candidates);
            push_candidate(candidates, root, "用户配置的发现目录", None, None);
        }
    }

    for base in standard_config_bases() {
        for name in [
            ".antigravity_cockpit",
            ".antigravity_cockpit_dev",
            "cockpit-tools",
            "com.jlcodes.cockpit-tools",
        ] {
            collect_directories(
                &base.join(name).join("instances").join("codex"),
                "常见切换工具目录",
                candidates,
            );
        }
    }
}

fn collect_process_candidates(candidates: &mut Vec<Candidate>) {
    for home in crate::process::running_codex_homes() {
        push_candidate(candidates, home, "运行中的 ChatGPT", None, None);
    }

    let mut system = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::everything()),
    );
    system.refresh_processes(ProcessesToUpdate::All, true);
    for process in system.processes().values() {
        if process.pid().as_u32() == std::process::id() {
            continue;
        }
        let name = process.name().to_string_lossy().to_ascii_lowercase();
        let stem = name.strip_suffix(".exe").unwrap_or(&name);
        let supported_process = is_chatgpt_desktop_process(stem, process.exe(), process.cmd())
            || stem == "cockpit-tools"
            || stem == "cockpit tools"
            || stem == "antigravity cockpit";
        if !supported_process {
            continue;
        }
        let app_path = restartable_process_path(stem, process.exe());
        for entry in process.environ() {
            if let Some(path) = environment_value(entry, "CODEX_HOME") {
                push_candidate(
                    candidates,
                    PathBuf::from(path),
                    "运行中的客户端",
                    None,
                    app_path.clone(),
                );
            }
        }
        let command = process
            .cmd()
            .iter()
            .map(|part| part.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        for path in command_line_codex_homes(&command) {
            push_candidate(candidates, path, "运行中的客户端", None, app_path.clone());
        }
    }
}

fn restartable_process_path(process_stem: &str, executable: Option<&Path>) -> Option<String> {
    if !is_chatgpt_process_stem(process_stem) {
        return None;
    }
    executable.map(|path| path.to_string_lossy().to_string())
}

fn is_chatgpt_process_stem(stem: &str) -> bool {
    stem == "chatgpt" || (cfg!(target_os = "macos") && stem == "codex")
}

fn is_chatgpt_desktop_process(
    stem: &str,
    executable: Option<&Path>,
    command: &[std::ffi::OsString],
) -> bool {
    if !is_chatgpt_process_stem(stem) {
        return false;
    }
    if command.iter().any(|argument| {
        let value = argument.to_string_lossy().to_ascii_lowercase();
        value == "--type"
            || value.starts_with("--type=")
            || value == "app-server"
            || value == "--app-server"
            || value == "app_server"
    }) {
        return false;
    }
    if cfg!(target_os = "macos") && stem == "codex" {
        return executable.is_some_and(|path| {
            path.to_string_lossy()
                .to_ascii_lowercase()
                .contains(".app/contents/macos")
                || path
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .contains(".app\\contents\\macos")
        });
    }
    executable.is_some()
}

fn collect_managed_metadata_candidates(candidates: &mut Vec<Candidate>) {
    let mut roots = Vec::new();
    if let Some(home) = dirs::home_dir() {
        roots.extend(known_cockpit_roots(&home));
    }
    for key in [
        "COCKPIT_TOOLS_TEST_DATA_DIR",
        "COCKPIT_TEST_DATA_DIR",
        "COCKPIT_TOOLS_DATA_DIR",
    ] {
        if let Some(path) = std::env::var_os(key) {
            roots.push(PathBuf::from(path));
        }
    }
    for base in standard_config_bases() {
        roots.extend([
            base.join(".antigravity_cockpit"),
            base.join(".antigravity_cockpit_dev"),
            base.join("cockpit-tools"),
            base.join("com.jlcodes.cockpit-tools"),
        ]);
    }

    let mut seen = HashSet::new();
    for root in roots {
        let key = normalized_path_key(&root);
        if !seen.insert(key) {
            continue;
        }
        collect_instance_store(&root.join("codex_instances.json"), candidates);
    }
}

fn known_cockpit_roots(home: &Path) -> [PathBuf; 2] {
    [
        home.join(".antigravity_cockpit"),
        home.join(".antigravity_cockpit_dev"),
    ]
}

fn standard_config_bases() -> Vec<PathBuf> {
    let mut values: Vec<PathBuf> = Vec::new();
    if let Some(path) = dirs::config_dir() {
        values.push(path);
    }
    if let Some(path) = dirs::data_local_dir() {
        values.push(path);
    }
    values
}

fn collect_instance_store(path: &Path, candidates: &mut Vec<Candidate>) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if !is_regular_file(path) || metadata.len() > MAX_METADATA_BYTES {
        return;
    }
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };
    let Ok(store) = serde_json::from_str::<InstanceStoreFile>(&content) else {
        return;
    };
    for instance in store.instances {
        if instance.user_data_dir.trim().is_empty() {
            continue;
        }
        push_candidate(
            candidates,
            PathBuf::from(instance.user_data_dir),
            "Cockpit Tools 实例清单",
            instance.name.filter(|name| !name.trim().is_empty()),
            None,
        );
    }
}

fn collect_directories(root: &Path, source: &str, candidates: &mut Vec<Candidate>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten().take(MAX_DIRECTORY_ENTRIES) {
        let path = entry.path();
        if is_safe_directory(&path) {
            push_candidate(candidates, path, source, None, None);
        }
    }
}

fn discover_candidates(candidates: Vec<Candidate>) -> DiscoveryScan {
    let candidates = deduplicate_candidates(candidates);
    let initial_count = candidates.len();
    let mut verified = candidates
        .into_iter()
        .filter_map(inspect_candidate)
        .collect::<Vec<_>>();

    let mut sibling_candidates = Vec::new();
    for instance in &verified {
        let Some(parent) = instance.home.parent() else {
            continue;
        };
        if parent.parent().is_none() {
            continue;
        }
        collect_possible_directories(parent, "已发现实例的同级目录", &mut sibling_candidates);
    }

    let existing = verified
        .iter()
        .map(|instance| normalized_path_key(&instance.home))
        .collect::<HashSet<_>>();
    let sibling_candidates = deduplicate_candidates(sibling_candidates);
    let sibling_count = sibling_candidates.len();
    for candidate in sibling_candidates {
        if existing.contains(&normalized_path_key(&candidate.path)) {
            continue;
        }
        if let Some(instance) = inspect_candidate(candidate) {
            verified.push(instance);
        }
    }

    let mut seen = HashSet::new();
    let instances = verified
        .into_iter()
        .filter(|instance| seen.insert(normalized_path_key(&instance.home)))
        .collect();
    DiscoveryScan {
        candidates_scanned: initial_count + sibling_count,
        instances,
    }
}

fn inspect_candidate(candidate: Candidate) -> Option<DiscoveredInstance> {
    let explicit = matches!(
        candidate.source.as_str(),
        "运行中的 ChatGPT"
            | "运行中的客户端"
            | "CODEX_HOME 环境变量"
            | "已登记实例"
            | "Codex 默认目录"
            | "Cockpit Tools 实例清单"
    );
    if check_home_path(&candidate.path).is_err()
        || (!explicit && has_claude_parent(&candidate.path))
        || !is_codex_home(&candidate.path)
    {
        return None;
    }
    Some(describe_candidate(candidate))
}

pub(crate) fn initial_home() -> Result<Option<PathBuf>, String> {
    let running = crate::process::running_codex_homes();
    if running.is_empty() && !crate::process::installed_or_running().map_err(String::from)? {
        return Ok(None);
    }
    resolve_initial_home(
        running,
        std::env::var_os("CODEX_HOME").map(PathBuf::from),
        dirs::home_dir(),
    )
    .map(Some)
}

fn resolve_initial_home(
    mut running: Vec<PathBuf>,
    env: Option<PathBuf>,
    user: Option<PathBuf>,
) -> Result<PathBuf, String> {
    if running.len() > 1 {
        return Err(
            "检测到多个运行中的 ChatGPT 配置目录，无法确定新建位置，请关闭多余实例后重新检测"
                .into(),
        );
    }
    let home = running
        .pop()
        .or_else(|| env.filter(|path| !path.as_os_str().is_empty()))
        .or_else(|| user.map(|base| base.join(".codex")))
        .ok_or_else(|| "无法确定 Codex 配置目录".to_string())?;
    check_home_path(&home)?;
    Ok(home)
}

pub(crate) fn describe_home(path: PathBuf, source: &str) -> DiscoveredInstance {
    describe_candidate(Candidate {
        path,
        source: source.into(),
        name_hint: None,
        app_path: None,
    })
}

fn describe_candidate(candidate: Candidate) -> DiscoveredInstance {
    let home = canonical_path(&candidate.path);
    let metadata = inspect_config(&home);
    let provider_id = if metadata.active_provider.is_empty() {
        "openai".to_string()
    } else {
        metadata.active_provider.clone()
    };
    let official_provider = provider_id.eq_ignore_ascii_case("openai");
    let custom_provider = metadata.providers.iter().any(|provider| {
        provider.id.eq_ignore_ascii_case(&provider_id)
            && !provider.id.eq_ignore_ascii_case("openai")
    });
    let kind = if !official_provider || custom_provider {
        ProfileKind::CustomApi
    } else {
        ProfileKind::ChatGptAccount
    };
    let name = candidate
        .name_hint
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| {
            home.file_name()
                .and_then(OsStr::to_str)
                .filter(|name| !name.is_empty())
                .map(|name| format!("Codex · {name}"))
                .unwrap_or_else(|| "Codex 本地实例".into())
        });
    DiscoveredInstance {
        home,
        name,
        kind,
        provider_id,
        discovery_source: candidate.source,
        providers: metadata.providers,
        config_profiles: metadata.config_profiles,
        app_path: candidate.app_path,
    }
}

// 允许目录尚未创建。检查现有父目录可防止首次写入穿过链接或重解析点。
pub(crate) fn check_home_path(home: &Path) -> Result<(), String> {
    if !home.is_absolute()
        || home.parent().is_none()
        || home.to_str().is_none()
        || home
            .to_string_lossy()
            .split(['/', '\\'])
            .any(|part| part == "..")
        || home.file_name().is_some_and(is_claude_name)
    {
        return Err("Codex 存储路径无效，请检查 CODEX_HOME".into());
    }
    #[cfg(windows)]
    if !matches!(home.components().next(), Some(std::path::Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err("Codex 存储目录必须是本地磁盘路径".into());
    }
    for path in home.ancestors().collect::<Vec<_>>().into_iter().rev() {
        check_directory(path)?;
    }
    if has_claude_parent(home)
        && !is_codex_config(&home.join("config.toml"))
        && !has_strong_data(home)
    {
        return Err("Claude 子目录缺少有效的 Codex 配置特征".into());
    }
    Ok(())
}

fn is_claude_name(name: &OsStr) -> bool {
    name.eq_ignore_ascii_case("claude") || name.eq_ignore_ascii_case(".claude")
}

fn has_claude_parent(home: &Path) -> bool {
    home.ancestors()
        .skip(1)
        .filter_map(Path::file_name)
        .any(is_claude_name)
}

pub(crate) fn check_profile_root(profile: &Profile) -> Result<(), String> {
    let home = profile.home_path();
    check_home_path(&home)?;
    match profile.discovery_state.as_str() {
        "active" if home.is_dir() => Ok(()),
        "pending" => Ok(()),
        _ => Err("当前配置目录不可用，请重新检测".into()),
    }
}

pub(crate) fn check_directory(path: &Path) -> Result<(), String> {
    if path_metadata(path)?.is_some_and(|meta| !meta.is_dir() || is_link_or_reparse(&meta)) {
        return Err("目录类型无效或包含符号链接、重解析点".into());
    }
    Ok(())
}

/// Validate just the file this operation will use. Absence is allowed on first use.
pub(crate) fn check_file(path: &Path) -> Result<(), String> {
    if let Some(meta) = path_metadata(path)? {
        if !meta.is_file() || is_link_or_reparse(&meta) {
            return Err(format!(
                "{} 路径不安全，无法操作该文件",
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
    }
    Ok(())
}

fn path_metadata(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("无法检查 Codex 存储路径：{err}")),
    }
}

fn is_codex_home(home: &Path) -> bool {
    // A valid config can identify a home even when all optional sources have
    // been relocated. A session directory by itself is never evidence.
    is_safe_directory(home) && (is_codex_config(&home.join("config.toml")) || has_strong_data(home))
}

fn has_strong_data(home: &Path) -> bool {
    ["session_index.jsonl", ".codex-global-state.json"]
        .iter()
        .any(|name| is_regular_file(&home.join(name)))
        || contains_state_database(home)
        || contains_state_database(&home.join("sqlite"))
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !is_link_or_reparse(&m))
}

fn is_safe_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !is_link_or_reparse(&m))
}

#[cfg(windows)]
pub(crate) fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
pub(crate) fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

pub(crate) fn is_codex_config(path: &Path) -> bool {
    let Some(value) = read_toml(path) else {
        return false;
    };
    if value.get("model_provider").is_some() || value.get("model_providers").is_some() {
        return true;
    }
    [
        "cli_auth_credentials_store",
        "disable_response_storage",
        "sandbox_mode",
        "mcp_servers",
    ]
    .iter()
    .filter(|key| value.get(**key).is_some())
    .count()
        >= 2
}

fn is_possible_codex_directory(path: &Path) -> bool {
    if !is_safe_directory(path) {
        return false;
    }
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name == ".codex" || name.contains("codex") {
        return true;
    }
    [
        "config.toml",
        "session_index.jsonl",
        ".codex-global-state.json",
    ]
    .iter()
    .any(|file| is_regular_file(&path.join(file)))
        || contains_state_database(&path.join("sqlite"))
}

fn collect_possible_directories(root: &Path, source: &str, candidates: &mut Vec<Candidate>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten().take(MAX_DIRECTORY_ENTRIES) {
        let path = entry.path();
        if is_possible_codex_directory(&path) {
            push_candidate(candidates, path, source, None, None);
        }
    }
}

fn contains_state_database(directory: &Path) -> bool {
    if !is_safe_directory(directory) {
        return false;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    entries.flatten().take(MAX_DIRECTORY_ENTRIES).any(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        name.starts_with("state_") && name.ends_with(".sqlite") && is_regular_file(&entry.path())
    })
}

fn inspect_config(home: &Path) -> ConfigMetadata {
    let main_path = home.join("config.toml");
    let main = read_toml(&main_path);
    let selected_profile = main
        .as_ref()
        .and_then(|value| value.get("profile"))
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    let mut active_provider = main
        .as_ref()
        .and_then(|value| value.get("model_provider"))
        .and_then(toml::Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("openai")
        .to_string();
    let mut provider_sources = HashMap::<String, String>::new();
    if let Some(table) = main
        .as_ref()
        .and_then(|value| value.get("model_providers"))
        .and_then(toml::Value::as_table)
    {
        for id in table.keys() {
            provider_sources.insert(id.clone(), main_path.to_string_lossy().to_string());
        }
    }
    provider_sources
        .entry(active_provider.clone())
        .or_insert_with(|| main_path.to_string_lossy().to_string());

    let mut config_profiles = Vec::new();
    if let Some(table) = main
        .as_ref()
        .and_then(|value| value.get("profiles"))
        .and_then(toml::Value::as_table)
    {
        for (name, value) in table {
            let provider_id = value
                .get("model_provider")
                .and_then(toml::Value::as_str)
                .map(str::to_string);
            if selected_profile.as_deref() == Some(name.as_str()) {
                if let Some(provider) = &provider_id {
                    active_provider = provider.clone();
                }
            }
            if let Some(provider) = &provider_id {
                provider_sources
                    .entry(provider.clone())
                    .or_insert_with(|| main_path.to_string_lossy().to_string());
            }
            config_profiles.push(DiscoveredConfigProfile {
                name: name.clone(),
                source_file: main_path.to_string_lossy().to_string(),
                provider_id,
                active: selected_profile.as_deref() == Some(name),
            });
        }
    }

    if let Ok(entries) = fs::read_dir(home) {
        for entry in entries.flatten().take(MAX_DIRECTORY_ENTRIES) {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            let Some(name) = file_name.strip_suffix(".config.toml") else {
                continue;
            };
            if name.is_empty() || file_name == "config.toml" {
                continue;
            }
            let value = read_toml(&path);
            let provider_id = value
                .as_ref()
                .and_then(|value| value.get("model_provider"))
                .and_then(toml::Value::as_str)
                .map(str::to_string);
            if selected_profile.as_deref() == Some(name) {
                if let Some(provider) = &provider_id {
                    active_provider = provider.clone();
                }
            }
            if let Some(provider) = &provider_id {
                provider_sources
                    .entry(provider.clone())
                    .or_insert_with(|| path.to_string_lossy().to_string());
            }
            config_profiles.push(DiscoveredConfigProfile {
                name: name.to_string(),
                source_file: path.to_string_lossy().to_string(),
                provider_id,
                active: selected_profile.as_deref() == Some(name),
            });
        }
    }

    let mut providers = provider_sources
        .into_iter()
        .map(|(id, source_file)| DiscoveredProvider {
            active: id == active_provider,
            id,
            source_file,
        })
        .collect::<Vec<_>>();
    providers.sort_by(|left, right| left.id.cmp(&right.id));
    config_profiles.sort_by(|left, right| left.name.cmp(&right.name));
    ConfigMetadata {
        active_provider,
        providers,
        config_profiles,
    }
}

pub(crate) fn read_toml(path: &Path) -> Option<toml::Value> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if is_link_or_reparse(&metadata) || !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
        return None;
    }
    fs::read_to_string(path)
        .ok()?
        .trim_start_matches('\u{feff}')
        .parse()
        .ok()
}

fn environment_value(entry: &OsStr, name: &str) -> Option<String> {
    let value = entry.to_string_lossy();
    let (key, value) = value.split_once('=')?;
    (key.eq_ignore_ascii_case(name) && !value.trim().is_empty()).then(|| value.to_string())
}

fn command_line_codex_homes(command: &[String]) -> Vec<PathBuf> {
    let mut values = Vec::new();
    let mut index = 0;
    while index < command.len() {
        let value = command[index].trim_matches('"');
        let lowercase = value.to_ascii_lowercase();
        if let Some(path) = assignment_codex_home(value) {
            values.push(PathBuf::from(path));
        } else if lowercase == "--codex-home" && index + 1 < command.len() {
            index += 1;
            values.push(PathBuf::from(command[index].trim_matches('"')));
        } else if matches!(lowercase.as_str(), "--env" | "-e") && index + 1 < command.len() {
            index += 1;
            let next = command[index].trim_matches('"');
            if let Some(path) = assignment_codex_home(next) {
                values.push(PathBuf::from(path));
            } else if next.eq_ignore_ascii_case("CODEX_HOME") && index + 1 < command.len() {
                index += 1;
                values.push(PathBuf::from(command[index].trim_matches('"')));
            }
        }
        index += 1;
    }
    values
}

fn assignment_codex_home(value: &str) -> Option<String> {
    let (key, path) = value.split_once('=')?;
    let key = key.trim_start_matches("$env:").trim_start_matches("env:");
    (matches!(
        key.to_ascii_lowercase().as_str(),
        "codex_home" | "--codex-home"
    ) && !path.trim_matches('"').is_empty())
    .then(|| path.trim_matches('"').to_string())
}

fn push_candidate(
    candidates: &mut Vec<Candidate>,
    path: PathBuf,
    source: &str,
    name_hint: Option<String>,
    app_path: Option<String>,
) {
    if path.as_os_str().is_empty() {
        return;
    }
    candidates.push(Candidate {
        path,
        source: source.into(),
        name_hint,
        app_path,
    });
}

fn deduplicate_candidates(candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut indexes = HashMap::<String, usize>::new();
    let mut values: Vec<Candidate> = Vec::new();
    for candidate in candidates {
        let key = normalized_path_key(&candidate.path);
        if let Some(index) = indexes.get(&key).copied() {
            let existing = &mut values[index];
            if existing.name_hint.is_none() {
                existing.name_hint = candidate.name_hint.clone();
            }
            if existing.app_path.is_none() {
                existing.app_path = candidate.app_path.clone();
            }
        } else {
            indexes.insert(key, values.len());
            values.push(candidate);
        }
    }
    values
}

pub fn canonical_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub fn normalized_path_key(path: &Path) -> String {
    // An unsafe alias must not claim the ID (or drafts) of a genuine directory.
    let resolved = if check_home_path(path).is_ok() {
        canonical_path(path)
    } else {
        path.to_owned()
    };
    let value = resolved
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if cfg!(windows) {
        value.to_ascii_lowercase()
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_chatgpt_main_processes_only() {
        let executable = Path::new(r"C:\Users\demo\AppData\Local\Programs\ChatGPT\ChatGPT.exe");
        assert!(is_chatgpt_desktop_process("chatgpt", Some(executable), &[]));
        assert!(!is_chatgpt_desktop_process(
            "chatgpt",
            Some(executable),
            &[std::ffi::OsString::from("--type=renderer")],
        ));
        assert!(!is_chatgpt_desktop_process("codex", Some(executable), &[]));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn cli_process_is_not_saved_as_the_restartable_client() {
        let cli = Path::new("C:/Program Files/WindowsApps/OpenAI.Codex/app/resources/codex.exe");
        let desktop = Path::new("C:/Program Files/WindowsApps/OpenAI.Codex/app/ChatGPT.exe");
        assert_eq!(restartable_process_path("codex", Some(cli)), None);
        assert_eq!(
            restartable_process_path("chatgpt", Some(desktop)),
            Some(desktop.to_string_lossy().to_string())
        );
    }
    use tempfile::TempDir;

    fn codex_home(root: &Path, name: &str, config: &str) -> PathBuf {
        let path = root.join(name);
        fs::create_dir_all(path.join("sessions")).unwrap();
        fs::write(path.join("config.toml"), config).unwrap();
        path
    }

    #[test]
    fn rejects_directories_without_a_codex_fingerprint() {
        let temp = TempDir::new().unwrap();
        fs::write(
            temp.path().join("config.toml"),
            "[build]\ntarget-dir = \"target\"\n",
        )
        .unwrap();
        let scan = discover_candidates(vec![Candidate {
            path: temp.path().to_path_buf(),
            source: "test".into(),
            name_hint: None,
            app_path: None,
        }]);
        assert!(scan.instances.is_empty());
    }

    #[test]
    fn discovers_sibling_homes_and_deduplicates_paths() {
        let temp = TempDir::new().unwrap();
        let first = codex_home(temp.path(), "first", "model_provider = \"openai\"\n");
        let second = codex_home(temp.path(), "second", "model_provider = \"relay\"\n");
        let scan = discover_candidates(vec![
            Candidate {
                path: first.clone(),
                source: "test".into(),
                name_hint: None,
                app_path: None,
            },
            Candidate {
                path: first,
                source: "duplicate".into(),
                name_hint: None,
                app_path: None,
            },
        ]);
        assert_eq!(scan.instances.len(), 2);
        let second_key = normalized_path_key(&second);
        assert!(scan
            .instances
            .iter()
            .any(|value| normalized_path_key(&value.home) == second_key));
    }

    #[test]
    fn reads_provider_and_named_profile_metadata() {
        let temp = TempDir::new().unwrap();
        let home = codex_home(
            temp.path(),
            "profile",
            "model_provider = \"relay\"\nprofile = \"work\"\n[model_providers.relay]\nbase_url = \"https://example.invalid\"\n[model_providers.backup]\nbase_url = \"https://backup.invalid\"\n",
        );
        fs::write(
            home.join("work.config.toml"),
            "model_provider = \"backup\"\n",
        )
        .unwrap();
        let scan = discover_candidates(vec![Candidate {
            path: home,
            source: "test".into(),
            name_hint: None,
            app_path: None,
        }]);
        let instance = &scan.instances[0];
        assert_eq!(instance.provider_id, "backup");
        assert_eq!(instance.providers.len(), 2);
        assert_eq!(instance.config_profiles.len(), 1);
        assert!(instance.config_profiles[0].active);
    }

    #[test]
    fn reads_supported_instance_store_references() {
        let temp = TempDir::new().unwrap();
        let home = codex_home(temp.path(), "managed", "model_provider = \"openai\"\n");
        let metadata = temp.path().join("codex_instances.json");
        fs::write(
            &metadata,
            serde_json::json!({
                "instances": [{"name": "工作账号", "userDataDir": home}]
            })
            .to_string(),
        )
        .unwrap();
        let mut candidates = Vec::new();
        collect_instance_store(&metadata, &mut candidates);
        let scan = discover_candidates(candidates);
        assert_eq!(scan.instances.len(), 1);
        assert_eq!(scan.instances[0].name, "工作账号");
    }

    #[test]
    fn does_not_parse_auth_contents_for_a_valid_home() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("account");
        fs::create_dir_all(home.join("sessions")).unwrap();
        fs::write(home.join("config.toml"), "model_provider = \"openai\"\n").unwrap();
        fs::write(home.join("auth.json"), b"not-json-and-never-parsed").unwrap();
        let scan = discover_candidates(vec![Candidate {
            path: home,
            source: "test".into(),
            name_hint: None,
            app_path: None,
        }]);
        assert_eq!(scan.instances.len(), 1);
    }

    #[test]
    fn valid_config_is_enough_when_every_optional_source_is_unavailable() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        fs::create_dir(&home).unwrap();
        for name in ["sessions", "archived_sessions", "sqlite", "AGENTS.md"] {
            fs::write(home.join(name), [0xff]).unwrap();
        }
        for name in ["session_index.jsonl", ".codex-global-state.json"] {
            fs::create_dir(home.join(name)).unwrap();
        }
        fs::write(home.join("config.toml"), "model_provider = 'relay'").unwrap();
        assert!(is_codex_home(&home));
        assert_eq!(
            discover_candidates(vec![Candidate {
                path: home,
                source: "CODEX_HOME 环境变量".into(),
                name_hint: None,
                app_path: None,
            }])
            .instances
            .len(),
            1
        );
    }

    #[test]
    fn rejects_sessions_only_directory() {
        let temp = TempDir::new().unwrap();
        fs::create_dir_all(temp.path().join("sessions")).unwrap();
        let scan = discover_candidates(vec![Candidate {
            path: temp.path().to_path_buf(),
            source: "test".into(),
            name_hint: None,
            app_path: None,
        }]);
        assert!(scan.instances.is_empty());
    }

    #[test]
    fn does_not_discover_claude_like_sibling_from_sessions_only() {
        let temp = TempDir::new().unwrap();
        let codex = codex_home(temp.path(), ".codex", "model_provider = \"openai\"\n");
        let claude = temp.path().join(".claude");
        fs::create_dir_all(claude.join("sessions")).unwrap();
        let scan = discover_candidates(vec![Candidate {
            path: codex,
            source: "test".into(),
            name_hint: None,
            app_path: None,
        }]);
        assert_eq!(scan.instances.len(), 1);
        assert!(scan.instances[0].home.ends_with(".codex"));
    }

    #[test]
    fn extracts_common_codex_home_command_line_forms() {
        let values = command_line_codex_homes(&[
            "codex".into(),
            "--codex-home=C:/one".into(),
            "--env".into(),
            "CODEX_HOME".into(),
            "C:/two".into(),
            "$env:CODEX_HOME=C:/three".into(),
        ]);
        assert_eq!(
            values,
            vec![
                PathBuf::from("C:/one"),
                PathBuf::from("C:/two"),
                PathBuf::from("C:/three")
            ]
        );
    }

    #[test]
    fn selected_inline_profile_controls_the_active_provider() {
        let temp = TempDir::new().unwrap();
        let home = codex_home(
            temp.path(),
            "profile",
            "profile = \"work\"\n[model_providers.relay]\nbase_url = \"https://example.invalid\"\n[profiles.work]\nmodel_provider = \"relay\"\n",
        );
        let scan = discover_candidates(vec![Candidate {
            path: home,
            source: "test".into(),
            name_hint: None,
            app_path: None,
        }]);
        assert_eq!(scan.instances[0].provider_id, "relay");
        assert!(scan.instances[0].config_profiles[0].active);
    }

    #[test]
    fn initial_path_is_selected_without_creating_it() {
        let temp = TempDir::new().unwrap();
        let user = temp.path().to_path_buf();
        let running = user.join("process");
        let env = user.join("env");
        let resolve = |instances, environment| {
            resolve_initial_home(instances, environment, Some(user.clone()))
        };
        assert_eq!(
            resolve(vec![running.clone()], Some(env.clone())).unwrap(),
            running
        );
        assert_eq!(resolve(Vec::new(), Some(env.clone())).unwrap(), env);
        assert_eq!(resolve(Vec::new(), None).unwrap(), user.join(".codex"));
        assert!(resolve(vec![running, env], None).is_err());
        assert!(resolve(Vec::new(), Some(user.join(".claude"))).is_err());
        assert!(resolve(Vec::new(), Some(PathBuf::from("relative"))).is_err());
        assert_eq!(fs::read_dir(user).unwrap().count(), 0);
    }

    #[test]
    fn claude_parents_require_both_a_known_source_and_codex_evidence() {
        let temp = TempDir::new().unwrap();
        for name in [".claude", "Claude"] {
            let root = temp.path().join(name);
            let home = root.join("codex");
            fs::create_dir_all(home.join("sessions")).unwrap();
            let candidate = |source: &str| Candidate {
                path: home.clone(),
                source: source.into(),
                name_hint: None,
                app_path: None,
            };
            assert!(check_home_path(&root).is_err());
            assert!(inspect_candidate(candidate("CODEX_HOME 环境变量")).is_none());
            fs::write(home.join("config.toml"), "model_provider = 'Custom'").unwrap();
            assert!(inspect_candidate(candidate("CODEX_HOME 环境变量")).is_some());
            assert!(inspect_candidate(candidate("已登记实例")).is_some());
            assert!(inspect_candidate(candidate("已发现实例的同级目录")).is_none());
        }
    }

    #[test]
    fn a_link_at_or_above_the_home_is_rejected_and_cannot_claim_the_real_id() {
        let temp = TempDir::new().unwrap();
        let real = codex_home(temp.path(), "real", "model_provider = 'openai'");
        let link = temp.path().join("link");
        crate::link_test_directory(&real, &link);
        assert!(check_home_path(&link).is_err());
        assert!(check_home_path(&link.join("child")).is_err());
        assert_ne!(normalized_path_key(&real), normalized_path_key(&link));
        assert!(check_home_path(&real).is_ok());
    }
}
