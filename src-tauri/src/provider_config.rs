//! Second-stage provider configuration support.
//!
//! This module deliberately edits only the primary CODEX_HOME files. Profile
//! overlays and project-level configuration are outside the tool's ownership.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;
use fs2::FileExt;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{json, Value as JsonValue};
use sha2::{Digest, Sha256};
use toml_edit::{value, DocumentMut, Item, Table, TableLike};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::mcp_configuration;
use crate::models::{
    DiscoveredProvider, Profile, ProfileIssue, ProviderConfigInput, ProviderConfigTemplate,
    ProviderConfigView, ProviderSwitchResult,
};
use crate::store::{
    AgentsFileChange, OfficialSnapshotRow, ProviderConfigRow, ProviderSwitchTransactionRow, Store,
};

const OFFICIAL_ID: &str = "openai";
const SEVEN_ELEVEN_ID: &str = "711EV";
const SEVEN_ELEVEN_URL: &str = "https://ai-cn.711ev.com/v1";
const RESPONSES_WIRE_API: &str = "responses";
const FILE_AUTH_STORE: &str = "file";
const DEFAULT_SERVICE_TIER: &str = "fast";
const AUTH_EVENT_DEBOUNCE: Duration = Duration::from_millis(500);
const WATCH_PROFILE_REFRESH: Duration = Duration::from_secs(30);
const SNAPSHOT_FALLBACK_SCAN: Duration = Duration::from_secs(60);

pub fn templates() -> Vec<ProviderConfigTemplate> {
    vec![ProviderConfigTemplate {
        id: "711ev".into(),
        fixed_provider_id: SEVEN_ELEVEN_ID.into(),
        fixed_base_url: SEVEN_ELEVEN_URL.into(),
    }]
}

// Only an explicit switch serializes this document. Missing or malformed
// content is repairable. File access errors must reach the caller first.
fn main_document(bytes: &[u8]) -> DocumentMut {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.trim_start_matches('\u{feff}').parse().ok())
        .unwrap_or_default()
}

fn main_values(bytes: &[u8]) -> toml::Value {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.trim_start_matches('\u{feff}').parse().ok())
        .unwrap_or_else(|| toml::Value::Table(Default::default()))
}

fn set_main_fields(document: &mut DocumentMut, provider_id: &str) {
    let root = document.as_table_mut();
    set_string_value(root, "model_provider", provider_id);
    set_string_value(root, "cli_auth_credentials_store", FILE_AUTH_STORE);
    if root.get("disable_response_storage").is_none() {
        set_bool_value(root, "disable_response_storage", true);
    }
    if root.get("service_tier").is_none() {
        set_string_value(root, "service_tier", DEFAULT_SERVICE_TIER);
    }
}

fn check_profile_path(profile: &Profile) -> AppResult<()> {
    crate::discovery::check_profile_root(profile).map_err(AppError::InvalidPath)
}

fn check_switch_files(home: &Path) -> AppResult<()> {
    crate::discovery::check_home_path(home).map_err(AppError::InvalidPath)?;
    for name in ["config.toml", "auth.json"] {
        crate::discovery::check_file(&home.join(name)).map_err(AppError::InvalidPath)?;
    }
    Ok(())
}

fn validate_unique_id(
    store: &Store,
    profile_id: &str,
    provider_id: &str,
    parsed: &toml::Value,
) -> AppResult<()> {
    if provider_id.eq_ignore_ascii_case(OFFICIAL_ID) {
        return Ok(());
    }
    let conflict = |id: &str| id.eq_ignore_ascii_case(provider_id) && id != provider_id;
    let file_id = parsed
        .get("model_providers")
        .and_then(toml::Value::as_table)
        .and_then(|providers| providers.keys().find(|id| conflict(id)).cloned())
        .or_else(|| top_level_provider(parsed).filter(|id| conflict(id)));
    let db_id = store
        .list_provider_ids(profile_id)?
        .into_iter()
        .find(|id| conflict(id));
    if let Some(existing) = file_id.or(db_id) {
        return Err(AppError::Message(format!(
            "供应商 ID 与已有配置 {existing} 仅大小写不同，请使用其他 ID"
        )));
    }
    Ok(())
}

const RULES_WARNING: &str = "供应商已切换，部分生图规则未能清理";

fn image_rule_update(path: &Path) -> AppResult<Option<(Vec<u8>, Option<Vec<u8>>)>> {
    crate::discovery::check_file(path).map_err(AppError::InvalidPath)?;
    let Some(before) = read_file(path)? else {
        return Ok(None);
    };
    let after = mcp_configuration::remove_image_agents_rules(&before).map_err(AppError::Message)?;
    if after.as_ref() == Some(&before) || before.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    Ok(Some((before, after)))
}

pub fn read(
    data_dir: &Path,
    store: &Store,
    profile_id: &str,
    provider_id: &str,
) -> AppResult<ProviderConfigView> {
    let profile = store.get_profile(profile_id)?;
    read_for_profile(data_dir, store, &profile, provider_id)
}

pub fn reveal_key(store: &Store, profile_id: &str, provider_id: &str) -> AppResult<String> {
    store
        .get_provider_config(profile_id, provider_id)?
        .map(|value| value.api_key)
        .ok_or_else(|| AppError::Message("当前供应商没有可显示的 API 密钥".into()))
}

pub fn save(
    data_dir: &Path,
    store: &Store,
    input: ProviderConfigInput,
) -> AppResult<ProviderConfigView> {
    let profile = store.get_profile(&input.profile_id)?;
    let use_711ev_defaults = input.template.as_deref() == Some("711ev");
    let input_provider_id = input.provider_id.trim();
    let provider_id = if use_711ev_defaults && input_provider_id.is_empty() {
        SEVEN_ELEVEN_ID
    } else {
        input_provider_id
    };
    validate_provider_id(provider_id)?;
    if provider_id.eq_ignore_ascii_case(OFFICIAL_ID) {
        return Err(AppError::Message("官方供应商不支持编辑 API 密钥".into()));
    }
    check_profile_path(&profile)?;
    let _lock = acquire_home_lock(data_dir, &profile.id)?;
    let existing = store.get_provider_config(&input.profile_id, provider_id)?;
    let api_key = input
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| existing.map(|row| row.api_key))
        .ok_or_else(|| AppError::Message("API 密钥不能为空".into()))?;
    let raw_url = input
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| use_711ev_defaults.then_some(SEVEN_ELEVEN_URL))
        .ok_or_else(|| AppError::Message("API 地址不能为空".into()))?;
    let base_url = normalize_url(raw_url)?;

    // The draft is local. A temporarily inaccessible primary file is checked again on apply.
    let parsed = crate::discovery::read_toml(&profile.home_path().join("config.toml"))
        .unwrap_or_else(|| toml::Value::Table(Default::default()));
    validate_unique_id(store, &input.profile_id, provider_id, &parsed)?;
    let timestamp = Utc::now().to_rfc3339();
    let row = ProviderConfigRow {
        profile_id: input.profile_id.clone(),
        provider_id: provider_id.to_string(),
        base_url,
        requires_openai_auth: true,
        api_key,
        managed_by_tool: true,
        created_at: timestamp.clone(),
        updated_at: timestamp,
    };
    // Both current and inactive providers remain drafts until explicitly applied.
    store.upsert_provider_config(&row)?;
    read_for_profile(data_dir, store, &profile, provider_id)
}

pub fn switch(
    data_dir: &Path,
    store: &Store,
    profile_id: &str,
    provider_id: &str,
) -> AppResult<ProviderSwitchResult> {
    // A previous process may have stopped between the two file replacements.
    // Resolve that durable transaction before accepting another write.
    let profile = store.get_profile(profile_id)?;
    let _lock = acquire_home_lock(data_dir, &profile.id)?;
    recover_profile(data_dir, store, &profile)?;
    let home = profile.home_path();
    check_profile_path(&profile)?;
    check_switch_files(&home)?;
    validate_provider_id(provider_id)?;
    let config_path = home.join("config.toml");
    let auth_path = home.join("auth.json");
    let config_before = read_file(&config_path)?;
    let auth_before = read_stable_file(&auth_path)?;
    let config_existed = config_before.is_some();
    let auth_existed = auth_before.is_some();
    let config_before = config_before.unwrap_or_default();
    let auth_before = auth_before.unwrap_or_default();
    validate_unique_id(store, profile_id, provider_id, &main_values(&config_before))?;
    // Keep the exact same official login that the transaction will replace.
    save_official_snapshot(data_dir, store, &profile, &auth_before)?;

    let document = main_document(&config_before);
    let source_eligible = mcp_configuration::document_is_eligible(&document);
    let has_image_server = document
        .get("mcp_servers")
        .and_then(Item::as_table_like)
        .is_some_and(|servers| servers.contains_key("generate_image"));
    let mut target = build_switch_target(store, &profile, provider_id, document)?;
    let keep_image = source_eligible
        && mcp_configuration::provider_is_eligible(&target.config).map_err(AppError::Message)?;
    let mut warning = None;
    let agents_update = if keep_image {
        None
    } else {
        // Disabling the server is mandatory. Its optional instructions may be
        // inaccessible, and must never cause us to overwrite an unrelated file.
        target.config = mcp_configuration::remove_image_configuration(&target.config)
            .map_err(AppError::Message)?;
        if !has_image_server {
            None
        } else {
            match image_rule_update(&home.join("AGENTS.md")) {
                Ok(change) => change,
                Err(_) => {
                    warning = Some(RULES_WARNING.into());
                    None
                }
            }
        }
    };
    if profile.discovery_state == "pending" {
        fs::create_dir_all(&home)?;
        check_profile_path(&profile)?;
        check_switch_files(&home)?;
    }
    let transaction_id = Uuid::new_v4().to_string();
    let transactions = data_dir.join("transactions");
    crate::discovery::check_directory(&transactions).map_err(AppError::InvalidPath)?;
    fs::create_dir_all(&transactions)?;
    let transaction_dir = transactions.join(&transaction_id);
    fs::create_dir(&transaction_dir)?;
    let staged = (|| -> AppResult<ProviderSwitchTransactionRow> {
        set_private_directory_permissions(&transaction_dir)?;
        let config_backup = transaction_dir.join("config.before");
        let auth_backup = transaction_dir.join("auth.before");
        let config_candidate = transaction_dir.join("config.after");
        let auth_candidate = transaction_dir.join("auth.after");
        write_atomic(&config_backup, &config_before)?;
        write_atomic(&auth_backup, &auth_before)?;
        write_atomic(&config_candidate, &target.config)?;
        if let Some(auth) = &target.auth {
            write_atomic(&auth_candidate, auth)?;
        }
        set_private_file_permissions(&config_backup)?;
        set_private_file_permissions(&auth_backup)?;
        set_private_file_permissions(&config_candidate)?;
        if auth_candidate.is_file() {
            set_private_file_permissions(&auth_candidate)?;
        }
        let agents_change = agents_update
            .map(|(before, after)| -> AppResult<AgentsFileChange> {
                let before = Some(before);
                let backup = transaction_dir.join("agents.before");
                let candidate = transaction_dir.join("agents.after");
                for (path, bytes) in [(&backup, &before), (&candidate, &after)] {
                    if let Some(bytes) = bytes {
                        write_atomic(path, bytes)?;
                        set_private_file_permissions(path)?;
                    }
                }
                Ok(AgentsFileChange {
                    backup_path: backup.to_string_lossy().into_owned(),
                    candidate_path: candidate.to_string_lossy().into_owned(),
                    original_sha256: before.as_deref().map(digest),
                    expected_sha256: after.as_deref().map(digest),
                })
            })
            .transpose()?;
        let transaction = ProviderSwitchTransactionRow {
            id: transaction_id.clone(),
            profile_id: profile_id.to_string(),
            provider_id: provider_id.to_string(),
            codex_home: home.to_string_lossy().to_string(),
            config_backup_path: config_backup.to_string_lossy().to_string(),
            config_existed,
            auth_backup_path: auth_backup.to_string_lossy().to_string(),
            auth_existed,
            config_candidate_path: config_candidate.to_string_lossy().to_string(),
            auth_candidate_path: auth_candidate.to_string_lossy().to_string(),
            auth_target_exists: target.auth.is_some(),
            expected_config_sha256: digest(&target.config),
            expected_auth_sha256: target.auth.as_deref().map(digest),
            agents_change,
            phase: "prepared".into(),
            created_at: Utc::now().to_rfc3339(),
        };
        store.insert_switch_transaction(&transaction)?;
        Ok(transaction)
    })();
    let mut transaction = staged.inspect_err(|_| {
        let _ = fs::remove_dir_all(&transaction_dir);
    })?;

    let mut result = commit_switch_transaction(store, &transaction);
    if matches!(result, Err(AppError::RulesWrite(_))) {
        // Never retry a conflict, a failed hash check, or a failed rollback.
        restore_transaction(&transaction)?;
        store.retry_without_rules(&transaction.id)?;
        transaction.agents_change = None;
        transaction.phase = "prepared".into();
        warning = Some(RULES_WARNING.into());
        result = commit_switch_transaction(store, &transaction);
    }
    match result {
        Ok(()) => {
            finish_transaction(store, &transaction)?;
            let mut updated_profile = profile.clone();
            updated_profile.discovery_state = "active".into();
            updated_profile.last_seen_at = Some(Utc::now().to_rfc3339());
            updated_profile.kind = if provider_id.eq_ignore_ascii_case(OFFICIAL_ID) {
                crate::models::ProfileKind::ChatGptAccount
            } else {
                crate::models::ProfileKind::CustomApi
            };
            updated_profile.provider_id = provider_id.to_string();
            for provider in &mut updated_profile.providers {
                provider.active = provider.id == provider_id;
            }
            if !updated_profile
                .providers
                .iter()
                .any(|provider| provider.id == provider_id)
            {
                updated_profile.providers.push(DiscoveredProvider {
                    id: provider_id.to_string(),
                    source_file: config_path.to_string_lossy().to_string(),
                    active: true,
                });
            }
            updated_profile.updated_at = Utc::now().to_rfc3339();
            store.refresh_discovered_profile(&updated_profile)?;
            Ok(ProviderSwitchResult {
                profile_id: profile_id.to_string(),
                provider_id: provider_id.to_string(),
                config_file: config_path.to_string_lossy().to_string(),
                auth_file: auth_path.to_string_lossy().to_string(),
                restarted: false,
                warning,
            })
        }
        Err(error) => {
            let rollback = restore_transaction(&transaction);
            if let Err(rollback_error) = rollback {
                return Err(AppError::Message(format!(
                    "供应商切换失败，且回滚未完成: {error}; {rollback_error}"
                )));
            }
            finish_transaction(store, &transaction)?;
            Err(error)
        }
    }
}

struct SwitchTarget {
    config: Vec<u8>,
    auth: Option<Vec<u8>>,
}

fn build_switch_target(
    store: &Store,
    profile: &Profile,
    provider_id: &str,
    mut document: DocumentMut,
) -> AppResult<SwitchTarget> {
    let auth = if provider_id.eq_ignore_ascii_case(OFFICIAL_ID) {
        set_main_fields(&mut document, OFFICIAL_ID);
        if let Some(snapshot) = store.get_official_snapshot(&profile.id)? {
            let path = PathBuf::from(snapshot.snapshot_path);
            check_snapshot_path(&path)?;
            let bytes = read_file(&path)?;
            if bytes.as_ref().is_some_and(|content| {
                digest(content) != snapshot.source_sha256 || !is_oauth_auth(content)
            }) {
                return Err(AppError::Message(
                    "官方凭据快照完整性校验失败，已中止切换".into(),
                ));
            }
            bytes
        } else {
            None
        }
    } else {
        let row = store
            .get_provider_config(&profile.id, provider_id)?
            .ok_or_else(|| AppError::Message("该供应商尚未配置 API 密钥，请先完成配置".into()))?;
        set_main_fields(&mut document, provider_id);
        upsert_provider_section(&mut document, &row);
        Some(serde_json::to_vec_pretty(
            &json!({ "OPENAI_API_KEY": row.api_key }),
        )?)
    };
    let config = document.to_string();
    config
        .parse::<DocumentMut>()
        .map_err(|_| AppError::Message("无法生成有效的 config.toml".into()))?;
    Ok(SwitchTarget {
        config: config.into_bytes(),
        auth,
    })
}

fn commit_switch_transaction(
    store: &Store,
    transaction: &ProviderSwitchTransactionRow,
) -> AppResult<()> {
    let home = Path::new(&transaction.codex_home);
    check_transaction_files(transaction)?;
    let config_path = home.join("config.toml");
    let auth_path = home.join("auth.json");
    let config_candidate = read_and_verify(
        Path::new(&transaction.config_candidate_path),
        &transaction.expected_config_sha256,
        "配置候选文件",
    )?;
    write_atomic(&config_path, &config_candidate)?;
    verify_file_hash(
        &config_path,
        &transaction.expected_config_sha256,
        "config.toml",
    )?;
    store.update_switch_transaction_phase(&transaction.id, "config_committed")?;

    ensure_auth_is_original_or_target(transaction, &auth_path)?;
    apply_auth_target(transaction, &auth_path)?;
    store.update_switch_transaction_phase(&transaction.id, "auth_committed")?;
    apply_agents_target(transaction)?;
    store.update_switch_transaction_phase(&transaction.id, "agents_committed")?;
    validate_transaction_target(transaction)?;
    store.update_switch_transaction_phase(&transaction.id, "validated")?;
    Ok(())
}

pub fn recover_all(data_dir: &Path, store: &Store) -> AppResult<Vec<ProfileIssue>> {
    let mut issues = Vec::new();
    for profile_id in store.pending_profile_ids()? {
        if let Err(error) = retry_recovery(data_dir, store, &profile_id) {
            issues.push(ProfileIssue {
                profile_id,
                message: format!("供应商切换恢复失败：{error}"),
            });
        }
    }
    Ok(issues)
}

fn retry_recovery(data_dir: &Path, store: &Store, profile_id: &str) -> AppResult<()> {
    let _lock = acquire_home_lock(data_dir, profile_id)?;
    let profile = store.get_profile(profile_id)?;
    recover_profile(data_dir, store, &profile)
}

fn check_recovery_paths(
    data_dir: &Path,
    profile: &Profile,
    transaction: &ProviderSwitchTransactionRow,
) -> AppResult<()> {
    let home = Path::new(&transaction.codex_home);
    if home != profile.home_path()
        || !matches!(Path::new(&transaction.id).file_name(), Some(name) if name == transaction.id.as_str())
    {
        return Err(AppError::InvalidPath(
            "切换事务与配置目录不匹配，已保留事务".into(),
        ));
    }
    check_switch_files(home)?;
    if !home.is_dir() {
        return Err(AppError::InvalidPath("切换事务的配置目录不可用".into()));
    }
    let base = data_dir.join("transactions");
    let dir = base.join(&transaction.id);
    crate::discovery::check_directory(&base).map_err(AppError::InvalidPath)?;
    crate::discovery::check_directory(&dir).map_err(AppError::InvalidPath)?;
    let check_path = |path: &str, expected: &str| -> AppResult<()> {
        if Path::new(path) != dir.join(expected) {
            return Err(AppError::InvalidPath(
                "切换事务文件与备份目录不匹配，已保留事务".into(),
            ));
        }
        Ok(())
    };
    check_path(&transaction.config_backup_path, "config.before")?;
    check_path(&transaction.auth_backup_path, "auth.before")?;
    if !transaction.config_candidate_path.is_empty() {
        check_path(&transaction.config_candidate_path, "config.after")?;
    }
    if !transaction.auth_candidate_path.is_empty() {
        check_path(&transaction.auth_candidate_path, "auth.after")?;
    }
    if let Some(change) = &transaction.agents_change {
        check_path(&change.backup_path, "agents.before")?;
        check_path(&change.candidate_path, "agents.after")?;
    }
    Ok(())
}

// Caller owns the lock for this one home, including during normal switches.
fn recover_profile(data_dir: &Path, store: &Store, profile: &Profile) -> AppResult<()> {
    for transaction in store.pending_switches(&profile.id)? {
        check_recovery_paths(data_dir, profile, &transaction)?;
        // Interrupted three-file switches roll back together, including removed rules.
        if transaction.agents_change.is_some() {
            restore_transaction(&transaction)?;
            finish_transaction(store, &transaction)?;
            continue;
        }
        if transaction.config_candidate_path.is_empty()
            || transaction.expected_config_sha256.is_empty()
        {
            restore_transaction(&transaction)?;
            finish_transaction(store, &transaction)?;
            continue;
        }
        if let Err(recovery_error) = resume_transaction(store, &transaction) {
            if recovery_error.to_string().contains("不能覆盖") {
                return Err(AppError::Message(format!(
                    "未完成的供应商切换检测到外部文件改动，事务已保留: {recovery_error}"
                )));
            }
            if let Err(rollback_error) = restore_transaction(&transaction) {
                return Err(AppError::Message(format!(
                    "未完成的供应商切换无法恢复或回滚: {recovery_error}; {rollback_error}"
                )));
            }
        }
        finish_transaction(store, &transaction)?;
    }
    Ok(())
}

fn resume_transaction(store: &Store, transaction: &ProviderSwitchTransactionRow) -> AppResult<()> {
    let home = Path::new(&transaction.codex_home);
    let config_path = home.join("config.toml");
    let auth_path = home.join("auth.json");
    check_transaction_files(transaction)?;
    match transaction.phase.as_str() {
        "prepared" => {
            let config_hash = checked_file_hash(&config_path)?;
            if config_hash.as_deref() != Some(transaction.expected_config_sha256.as_str()) {
                let candidate = read_and_verify(
                    Path::new(&transaction.config_candidate_path),
                    &transaction.expected_config_sha256,
                    "配置候选文件",
                )?;
                write_atomic(&config_path, &candidate)?;
            }
            verify_file_hash(
                &config_path,
                &transaction.expected_config_sha256,
                "config.toml",
            )?;
            store.update_switch_transaction_phase(&transaction.id, "config_committed")?;
            ensure_auth_is_original_or_target(transaction, &auth_path)?;
            apply_auth_target(transaction, &auth_path)?;
            store.update_switch_transaction_phase(&transaction.id, "auth_committed")?;
        }
        "config_committed" => {
            verify_file_hash(
                &config_path,
                &transaction.expected_config_sha256,
                "config.toml",
            )?;
            ensure_auth_is_original_or_target(transaction, &auth_path)?;
            apply_auth_target(transaction, &auth_path)?;
            store.update_switch_transaction_phase(&transaction.id, "auth_committed")?;
        }
        "auth_committed" | "agents_committed" | "validated" => {}
        phase => {
            return Err(AppError::Message(format!(
                "无法识别的供应商切换事务阶段: {phase}"
            )))
        }
    }
    validate_transaction_target(transaction)?;
    store.update_switch_transaction_phase(&transaction.id, "validated")?;
    Ok(())
}

fn apply_auth_target(
    transaction: &ProviderSwitchTransactionRow,
    auth_path: &Path,
) -> AppResult<()> {
    if transaction.auth_target_exists {
        let expected = transaction
            .expected_auth_sha256
            .as_deref()
            .ok_or_else(|| AppError::Message("认证候选文件缺少期望哈希，无法继续切换".into()))?;
        let candidate = read_and_verify(
            Path::new(&transaction.auth_candidate_path),
            expected,
            "认证候选文件",
        )?;
        write_atomic(auth_path, &candidate)?;
        verify_file_hash(auth_path, expected, "auth.json")?;
    } else if auth_path.exists() {
        fs::remove_file(auth_path)?;
        sync_parent(auth_path)?;
    }
    Ok(())
}

fn apply_agents_target(transaction: &ProviderSwitchTransactionRow) -> AppResult<()> {
    let Some(change) = &transaction.agents_change else {
        return Ok(());
    };
    let path = Path::new(&transaction.codex_home).join("AGENTS.md");
    ensure_agents_is_original_or_target(&path, change)?;
    if checked_file_hash(&path)? == change.expected_sha256 {
        return Ok(());
    }
    if let Some(hash) = &change.expected_sha256 {
        let candidate = read_and_verify(Path::new(&change.candidate_path), hash, "规则候选文件")?;
        write_atomic(&path, &candidate).map_err(|e| match e {
            AppError::Io(io) => AppError::RulesWrite(io),
            other => other,
        })?;
    } else if path.exists() {
        fs::remove_file(&path).map_err(AppError::RulesWrite)?;
        sync_parent(&path)?;
    }
    if checked_file_hash(&path)? != change.expected_sha256 {
        return Err(AppError::Message("AGENTS.md 写入后校验失败".into()));
    }
    Ok(())
}

fn checked_file_hash(path: &Path) -> AppResult<Option<String>> {
    crate::discovery::check_file(path).map_err(AppError::InvalidPath)?;
    match fs::read(path) {
        Ok(bytes) => Ok(Some(digest(&bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn ensure_agents_is_original_or_target(path: &Path, change: &AgentsFileChange) -> AppResult<()> {
    let current = checked_file_hash(path)?;
    if current != change.original_sha256 && current != change.expected_sha256 {
        return Err(AppError::Message(
            "AGENTS.md 已被其他内容修改，不能覆盖；切换事务已保留".into(),
        ));
    }
    Ok(())
}

fn original_file_hash(path: &Path, existed: bool) -> AppResult<Option<String>> {
    if !existed {
        return Ok(None);
    }
    let hash = checked_file_hash(path)?
        .ok_or_else(|| AppError::Message("事务中的原始文件已丢失，无法回滚".into()))?;
    Ok(Some(hash))
}

fn check_transaction_files(transaction: &ProviderSwitchTransactionRow) -> AppResult<()> {
    let home = Path::new(&transaction.codex_home);
    check_switch_files(home)?;
    let current = checked_file_hash(&home.join("config.toml"))?;
    let before = original_file_hash(
        Path::new(&transaction.config_backup_path),
        transaction.config_existed,
    )?;
    if current != before && current.as_deref() != Some(&transaction.expected_config_sha256) {
        return Err(AppError::Message(
            "config.toml 已被其他内容修改，不能覆盖；切换事务已保留".into(),
        ));
    }
    ensure_auth_is_original_or_target(transaction, &home.join("auth.json"))?;
    if let Some(change) = &transaction.agents_change {
        ensure_agents_is_original_or_target(&home.join("AGENTS.md"), change)?;
    }
    Ok(())
}

fn ensure_auth_is_original_or_target(
    transaction: &ProviderSwitchTransactionRow,
    auth_path: &Path,
) -> AppResult<()> {
    let current = checked_file_hash(auth_path)?;
    let original = original_file_hash(
        Path::new(&transaction.auth_backup_path),
        transaction.auth_existed,
    )?;
    let target = transaction.expected_auth_sha256.clone();
    if current != original && current != target {
        return Err(AppError::Message(
            "auth.json 在事务恢复前已被其他内容修改，不能覆盖".into(),
        ));
    }
    Ok(())
}

fn validate_transaction_target(transaction: &ProviderSwitchTransactionRow) -> AppResult<()> {
    let home = Path::new(&transaction.codex_home);
    verify_file_hash(
        &home.join("config.toml"),
        &transaction.expected_config_sha256,
        "config.toml",
    )?;
    let auth_path = home.join("auth.json");
    if transaction.auth_target_exists {
        verify_file_hash(
            &auth_path,
            transaction
                .expected_auth_sha256
                .as_deref()
                .unwrap_or_default(),
            "auth.json",
        )?;
    } else if auth_path.exists() {
        return Err(AppError::Message(
            "auth.json 应已删除，但重新读取时仍然存在".into(),
        ));
    }
    if let Some(change) = &transaction.agents_change {
        if checked_file_hash(&home.join("AGENTS.md"))? != change.expected_sha256 {
            return Err(AppError::Message("AGENTS.md 事务结果校验失败".into()));
        }
    }
    Ok(())
}

fn finish_transaction(store: &Store, transaction: &ProviderSwitchTransactionRow) -> AppResult<()> {
    store.delete_switch_transaction(&transaction.id)?;
    if let Some(directory) = Path::new(&transaction.config_backup_path).parent() {
        let _ = fs::remove_dir_all(directory);
    }
    Ok(())
}

pub fn poll_official_snapshots(data_dir: &Path) -> AppResult<Vec<ProfileIssue>> {
    let store = Store::open(data_dir)?;
    let mut issues = Vec::new();
    for profile in store.list_active_profiles()? {
        let Ok(_lock) = acquire_home_lock(data_dir, &profile.id) else {
            continue;
        };
        if let Err(error) = capture_official_snapshot_locked(data_dir, &store, &profile) {
            issues.push(ProfileIssue {
                profile_id: profile.id,
                message: format!("官方认证备份不可用：{error}"),
            });
        }
    }
    Ok(issues)
}

pub fn start_official_snapshot_watcher(data_dir: PathBuf) {
    thread::spawn(move || {
        if let Err(error) = run_official_snapshot_watcher(&data_dir) {
            eprintln!("official auth watcher stopped: {error}");
        }
    });
}

fn run_official_snapshot_watcher(data_dir: &Path) -> AppResult<()> {
    let (sender, receiver) = mpsc::channel::<notify::Result<Event>>();
    let mut watcher: RecommendedWatcher = notify::recommended_watcher(move |event| {
        let _ = sender.send(event);
    })
    .map_err(|error| AppError::Message(format!("无法启动 auth.json 监听器: {error}")))?;
    let mut profiles = HashMap::<PathBuf, Profile>::new();
    let mut watched_homes = HashSet::<PathBuf>::new();
    let mut pending = HashMap::<PathBuf, Instant>::new();
    let mut last_profile_refresh = Instant::now() - WATCH_PROFILE_REFRESH;
    let mut last_fallback_scan = Instant::now();

    loop {
        if last_profile_refresh.elapsed() >= WATCH_PROFILE_REFRESH {
            refresh_watched_homes(data_dir, &mut watcher, &mut watched_homes, &mut profiles)?;
            last_profile_refresh = Instant::now();
        }

        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(Ok(event)) => queue_auth_events(event, &profiles, &mut pending),
            Ok(Err(error)) => eprintln!("auth.json watch event error: {error}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(AppError::Message("auth.json 监听通道已关闭".into()))
            }
        }

        let ready = pending
            .iter()
            .filter(|(_, queued_at)| queued_at.elapsed() >= AUTH_EVENT_DEBOUNCE)
            .map(|(home, _)| home.clone())
            .collect::<Vec<_>>();
        for home in ready {
            let Some(profile) = profiles.get(&home) else {
                pending.remove(&home);
                continue;
            };
            match capture_snapshot_for_event(data_dir, profile) {
                Ok(true) => {
                    pending.remove(&home);
                }
                Ok(false) => {
                    pending.insert(home, Instant::now());
                }
                Err(error) => {
                    eprintln!("auth.json snapshot update failed: {error}");
                    pending.insert(home, Instant::now());
                }
            }
        }

        if last_fallback_scan.elapsed() >= SNAPSHOT_FALLBACK_SCAN {
            if let Err(error) = poll_official_snapshots(data_dir) {
                eprintln!("official auth fallback scan failed: {error}");
            }
            last_fallback_scan = Instant::now();
        }
    }
}

fn refresh_watched_homes(
    data_dir: &Path,
    watcher: &mut RecommendedWatcher,
    watched_homes: &mut HashSet<PathBuf>,
    profiles: &mut HashMap<PathBuf, Profile>,
) -> AppResult<()> {
    let store = Store::open(data_dir)?;
    let mut next_profiles = store
        .list_active_profiles()?
        .into_iter()
        .filter(|profile| check_profile_path(profile).is_ok())
        .map(|profile| (normalized_path(&profile.home_path()), profile))
        .collect::<HashMap<_, _>>();
    let mut next_homes = next_profiles.keys().cloned().collect::<HashSet<_>>();

    for home in watched_homes.difference(&next_homes) {
        let _ = watcher.unwatch(home);
    }
    for home in next_homes
        .difference(watched_homes)
        .cloned()
        .collect::<Vec<_>>()
    {
        if let Err(error) = watcher.watch(&home, RecursiveMode::NonRecursive) {
            eprintln!("auth.json watch registration failed: {error}");
            next_homes.remove(&home);
            next_profiles.remove(&home);
        }
    }
    *watched_homes = next_homes;
    *profiles = next_profiles;
    Ok(())
}

fn queue_auth_events(
    event: Event,
    profiles: &HashMap<PathBuf, Profile>,
    pending: &mut HashMap<PathBuf, Instant>,
) {
    for path in event.paths {
        let is_auth = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("auth.json"));
        if !is_auth {
            continue;
        }
        if let Some(parent) = path.parent() {
            let home = normalized_path(parent);
            if profiles.contains_key(&home) {
                pending.insert(home, Instant::now());
            }
        }
    }
}

fn capture_snapshot_for_event(data_dir: &Path, profile: &Profile) -> AppResult<bool> {
    let Ok(_lock) = acquire_home_lock(data_dir, &profile.id) else {
        return Ok(false);
    };
    let store = Store::open(data_dir)?;
    capture_official_snapshot_locked(data_dir, &store, profile)?;
    Ok(true)
}

fn normalized_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn capture_official_snapshot_locked(
    data_dir: &Path,
    store: &Store,
    profile: &Profile,
) -> AppResult<()> {
    check_profile_path(profile)?;
    if store.has_pending_switch(&profile.id)? {
        return Ok(());
    }
    let auth_path = profile.home_path().join("auth.json");
    crate::discovery::check_file(&auth_path).map_err(AppError::InvalidPath)?;
    let bytes = match read_stable_file(&auth_path)? {
        Some(bytes) => bytes,
        None => return Ok(()),
    };
    save_official_snapshot(data_dir, store, profile, &bytes)
}

fn snapshot_file(data_dir: &Path, profile: &Profile) -> PathBuf {
    data_dir
        .join("auth-snapshots")
        .join(path_hash(&profile.home_path()))
        .join("auth.json")
}

fn check_snapshot_path(path: &Path) -> AppResult<()> {
    let dir = path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| AppError::InvalidPath("官方凭据备份路径无效".into()))?;
    crate::discovery::check_directory(dir).map_err(AppError::InvalidPath)?;
    crate::discovery::check_directory(path.parent().unwrap()).map_err(AppError::InvalidPath)?;
    crate::discovery::check_file(path).map_err(AppError::InvalidPath)
}

fn save_official_snapshot(
    data_dir: &Path,
    store: &Store,
    profile: &Profile,
    bytes: &[u8],
) -> AppResult<()> {
    let auth_path = profile.home_path().join("auth.json");
    if !is_oauth_auth(bytes) {
        return Ok(());
    }
    let snapshot_path = snapshot_file(data_dir, profile);
    check_snapshot_path(&snapshot_path)?;
    let snapshot_dir = snapshot_path.parent().unwrap();
    fs::create_dir_all(snapshot_dir)?;
    let source_sha256 = digest(bytes);
    let source_modified_at = fs::metadata(&auth_path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .map(chrono::DateTime::<Utc>::from)
        .map(|value| value.to_rfc3339());
    let should_write = match store.get_official_snapshot(&profile.id)? {
        Some(value) => {
            value.source_sha256 != source_sha256
                || Path::new(&value.snapshot_path) != snapshot_path
                || checked_file_hash(&snapshot_path)?.as_deref() != Some(source_sha256.as_str())
        }
        None => true,
    };
    if should_write {
        // Leave the previous backup intact if writing or restricting access fails.
        let staged = snapshot_dir.join(format!("auth-{}.tmp", Uuid::new_v4()));
        let result = (|| -> AppResult<()> {
            write_atomic(&staged, bytes)?;
            set_snapshot_permissions(snapshot_dir, &staged)?;
            verify_file_hash(&staged, &source_sha256, "官方凭据备份")?;
            replace_file(&staged, &snapshot_path)?;
            sync_parent(&snapshot_path)?;
            verify_file_hash(&snapshot_path, &source_sha256, "官方凭据备份")
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(&staged);
            return Err(error);
        }
        store.save_official_snapshot(&OfficialSnapshotRow {
            profile_id: profile.id.clone(),
            snapshot_path: snapshot_path.to_string_lossy().to_string(),
            source_sha256,
            source_modified_at,
            captured_at: Utc::now().to_rfc3339(),
        })?;
    }
    Ok(())
}

fn read_stable_file(path: &Path) -> AppResult<Option<Vec<u8>>> {
    for attempt in 0..5 {
        let before = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let after = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if before.len() == after.len()
            && before.modified().ok() == after.modified().ok()
            && bytes.len() as u64 == after.len()
        {
            return Ok(Some(bytes));
        }
        if attempt < 4 {
            thread::sleep(Duration::from_millis(100));
        }
    }
    Err(AppError::Message(
        "auth.json 持续变化，暂时无法读取稳定内容".into(),
    ))
}

fn read_for_profile(
    data_dir: &Path,
    store: &Store,
    profile: &Profile,
    provider_id: &str,
) -> AppResult<ProviderConfigView> {
    check_profile_path(profile)?;
    let home = profile.home_path();
    let config_path = home.join("config.toml");
    let auth_path = home.join("auth.json");
    let mut switch_blocked_reason = store
        .has_pending_switch(&profile.id)?
        .then(|| "当前目录存在未完成的供应商切换，请刷新后重试".to_string());
    // Local drafts remain readable even when the matching on-disk file is unsafe.
    let mut read_available = |path: &Path| {
        crate::discovery::check_file(path)
            .map_err(AppError::InvalidPath)
            .and_then(|_| read_optional(path))
            .map_err(|e| {
                switch_blocked_reason.get_or_insert_with(|| {
                    format!(
                        "{} 读取失败：{e}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                });
            })
            .ok()
    };
    let config_bytes = read_available(&config_path).unwrap_or_default();
    let parsed = main_values(&config_bytes);
    let provider = parsed
        .get("model_providers")
        .and_then(|value| value.get(provider_id));
    let row = store.get_provider_config(&profile.id, provider_id)?;
    let base_url = row
        .as_ref()
        .map(|value| value.base_url.clone())
        .or_else(|| {
            provider
                .and_then(|value| value.get("base_url"))
                .and_then(toml::Value::as_str)
                .map(str::to_string)
        });
    let auth_file = read_available(&auth_path);
    let auth_bytes = auth_file.as_deref().unwrap_or_default();
    let auth = serde_json::from_slice::<JsonValue>(auth_bytes).ok();
    let api_key = auth
        .as_ref()
        .and_then(|value| value.get("OPENAI_API_KEY"))
        .and_then(JsonValue::as_str)
        .filter(|value| !value.is_empty());
    let oauth = is_oauth_auth(auth_bytes);
    let auth_storage = parsed
        .get("cli_auth_credentials_store")
        .and_then(toml::Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| "unknown".into());
    let official = provider_id.eq_ignore_ascii_case(OFFICIAL_ID);
    let snapshot = if official {
        store.get_official_snapshot(&profile.id)?
    } else {
        None
    };
    let snapshot_status = snapshot
        .as_ref()
        .map(|value| {
            let path = Path::new(&value.snapshot_path);
            if check_snapshot_path(path).is_err() {
                return "conflict";
            }
            match fs::read(path) {
                Ok(bytes) if digest(&bytes) == value.source_sha256 && is_oauth_auth(&bytes) => {
                    "available"
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => "missing",
                _ => "conflict",
            }
        })
        .unwrap_or("missing");
    let db_key = row.as_ref().map(|value| value.api_key.as_str());
    let config_key = provider
        .and_then(|value| value.get("experimental_bearer_token"))
        .and_then(toml::Value::as_str);
    let configured_provider = top_level_provider(&parsed);
    let current_provider = configured_provider
        .as_deref()
        .unwrap_or(&profile.provider_id);
    let is_current =
        crate::profiles::provider_id(current_provider) == crate::profiles::provider_id(provider_id);
    let match_database = row
        .as_ref()
        .is_some_and(|_| is_current && db_key == config_key && db_key == api_key);
    let auth_kind = if auth_file.is_none() {
        "unknown"
    } else if oauth {
        "oauth"
    } else if provider
        .and_then(|value| value.get("env_key"))
        .and_then(toml::Value::as_str)
        .is_some()
    {
        "environment_api_key"
    } else if !auth_bytes.is_empty() && auth.is_none() {
        "unknown"
    } else if api_key.is_some() {
        "database_api_key"
    } else {
        "missing"
    };
    let configured = official || row.is_some();
    if oauth && check_snapshot_path(&snapshot_file(data_dir, profile)).is_err() {
        switch_blocked_reason
            .get_or_insert_with(|| "无法安全备份当前官方登录，请检查备份路径".into());
    }
    if official && snapshot_status == "conflict" {
        switch_blocked_reason.get_or_insert_with(|| "官方凭据快照完整性校验失败".into());
    }
    let can_switch = configured && switch_blocked_reason.is_none();
    let has_pending_changes = if official {
        is_current
            && can_switch
            && (parsed.as_table().is_some_and(|table| table.is_empty())
                || (!oauth && snapshot_status == "available"))
    } else {
        row.as_ref().is_some_and(|value| {
            provider
                .and_then(|item| item.get("name"))
                .and_then(toml::Value::as_str)
                != Some(provider_id)
                || provider
                    .and_then(|item| item.get("base_url"))
                    .and_then(toml::Value::as_str)
                    != Some(value.base_url.as_str())
                || provider
                    .and_then(|item| item.get("wire_api"))
                    .and_then(toml::Value::as_str)
                    != Some(RESPONSES_WIRE_API)
                || provider
                    .and_then(|item| item.get("requires_openai_auth"))
                    .and_then(toml::Value::as_bool)
                    != Some(value.requires_openai_auth)
                || provider
                    .and_then(|item| item.get("experimental_bearer_token"))
                    .and_then(toml::Value::as_str)
                    != Some(value.api_key.as_str())
                || (is_current
                    && (configured_provider.as_deref() != Some(provider_id)
                        || !match_database
                        || auth_storage != FILE_AUTH_STORE
                        || parsed.get("disable_response_storage").is_none()
                        || parsed.get("service_tier").is_none()))
        })
    };
    Ok(ProviderConfigView {
        profile_id: profile.id.clone(),
        provider_id: provider_id.to_string(),
        base_url,
        env_key: provider
            .and_then(|value| value.get("env_key"))
            .and_then(toml::Value::as_str)
            .map(str::to_string),
        requires_openai_auth: provider
            .and_then(|value| value.get("requires_openai_auth"))
            .and_then(toml::Value::as_bool),
        experimental_bearer_token_present: config_key.is_some(),
        auth_json_api_key_present: api_key.is_some(),
        active_key_files_match_database: match_database,
        config_file: config_path.to_string_lossy().to_string(),
        auth_file: auth_path.to_string_lossy().to_string(),
        auth_kind: auth_kind.into(),
        auth_storage,
        official_auth_snapshot_status: snapshot_status.into(),
        official_auth_captured_at: snapshot.map(|value| value.captured_at),
        api_key_masked: row.as_ref().map(|value| mask_key(&value.api_key)),
        managed_by_tool: row.as_ref().is_some_and(|value| value.managed_by_tool),
        configured,
        switch_blocked_reason,
        can_switch,
        has_pending_changes,
        config_fingerprint: digest(&config_bytes),
    })
}

fn validate_provider_id(value: &str) -> AppResult<()> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .chars()
            .next()
            .is_some_and(|value| value.is_ascii_alphanumeric())
        || !value
            .chars()
            .all(|value| value.is_ascii_alphanumeric() || matches!(value, '.' | '-' | '_'))
    {
        return Err(AppError::Message(
            "供应商 ID 只能使用 ASCII 字母、数字、点、短横线和下划线".into(),
        ));
    }
    Ok(())
}

fn top_level_provider(value: &toml::Value) -> Option<String> {
    value
        .get("model_provider")
        .and_then(toml::Value::as_str)
        .map(str::to_string)
}

fn normalize_url(value: &str) -> AppResult<String> {
    let value = value.trim();
    let suffix = [value.find('?'), value.find('#')]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(value.len());
    let mut value = value[..suffix].to_string();
    if !value.starts_with("https://") {
        return Err(AppError::Message("其他供应商只允许使用 HTTPS 地址".into()));
    }
    while value.ends_with('/') {
        value.pop();
    }
    Ok(value)
}

fn is_oauth_auth(bytes: &[u8]) -> bool {
    serde_json::from_slice::<JsonValue>(bytes)
        .ok()
        .and_then(|value| value.get("tokens").cloned())
        .and_then(|value| value.as_object().cloned())
        .is_some_and(|tokens| {
            ["access_token", "refresh_token", "id_token"]
                .iter()
                .any(|key| {
                    tokens
                        .get(*key)
                        .and_then(JsonValue::as_str)
                        .is_some_and(|value| !value.trim().is_empty())
                })
        })
}

fn read_optional(path: &Path) -> AppResult<Vec<u8>> {
    Ok(read_file(path)?.unwrap_or_default())
}

fn read_file(path: &Path) -> AppResult<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> AppResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    let written = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    if let Err(error) = written.and_then(|_| replace_file(&temp, path)) {
        let _ = fs::remove_file(&temp);
        return Err(error.into());
    }
    sync_parent(path)?;
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::rename(source, destination)
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn sync_parent(_path: &Path) -> AppResult<()> {
    #[cfg(unix)]
    if let Some(parent) = _path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn restore_transaction(transaction: &ProviderSwitchTransactionRow) -> AppResult<()> {
    let home = Path::new(&transaction.codex_home);
    let config_path = home.join("config.toml");
    let auth_path = home.join("auth.json");
    check_transaction_files(transaction)?;
    if let Some(change) = &transaction.agents_change {
        let agents_path = home.join("AGENTS.md");
        if checked_file_hash(&agents_path)? != change.original_sha256 {
            if let Some(hash) = &change.original_sha256 {
                let backup = read_and_verify(Path::new(&change.backup_path), hash, "规则备份")?;
                write_atomic(&agents_path, &backup)?;
            } else if agents_path.exists() {
                fs::remove_file(&agents_path)?;
                sync_parent(&agents_path)?;
            }
        }
        if checked_file_hash(&agents_path)? != change.original_sha256 {
            return Err(AppError::Message("AGENTS.md 回滚校验失败".into()));
        }
    }
    for (path, backup, existed) in [
        (
            &config_path,
            &transaction.config_backup_path,
            transaction.config_existed,
        ),
        (
            &auth_path,
            &transaction.auth_backup_path,
            transaction.auth_existed,
        ),
    ] {
        let original = original_file_hash(Path::new(backup), existed)?;
        if checked_file_hash(path)? == original {
            continue;
        }
        if let Some(hash) = original.as_deref() {
            write_atomic(path, &read_and_verify(Path::new(backup), hash, "原始文件")?)?;
        } else {
            fs::remove_file(path)?;
            sync_parent(path)?;
        }
        if checked_file_hash(path)? != original {
            return Err(AppError::Message("配置文件回滚校验失败".into()));
        }
    }
    Ok(())
}

fn read_and_verify(path: &Path, expected: &str, label: &str) -> AppResult<Vec<u8>> {
    crate::discovery::check_file(path).map_err(AppError::InvalidPath)?;
    let bytes =
        fs::read(path).map_err(|error| AppError::Message(format!("无法读取{label}: {error}")))?;
    if digest(&bytes) != expected {
        return Err(AppError::Message(format!("{label}完整性校验失败")));
    }
    Ok(bytes)
}

fn verify_file_hash(path: &Path, expected: &str, label: &str) -> AppResult<()> {
    let actual = checked_file_hash(path)?
        .ok_or_else(|| AppError::Message(format!("{label} 重新读取失败或文件不存在")))?;
    if actual != expected {
        return Err(AppError::Message(format!("{label} 写入后校验失败")));
    }
    Ok(())
}

pub(crate) fn acquire_home_lock(data_dir: &Path, profile_id: &str) -> AppResult<File> {
    if profile_id.is_empty()
        || !profile_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(AppError::InvalidPath("无效的配置目录标识".into()));
    }
    let locks = data_dir.join("locks");
    crate::discovery::check_directory(&locks).map_err(AppError::InvalidPath)?;
    fs::create_dir_all(&locks)?;
    let path = locks.join(format!("{profile_id}.provider.lock"));
    crate::discovery::check_file(&path).map_err(AppError::InvalidPath)?;
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(path)?;
    file.try_lock_exclusive()
        .map_err(|_| AppError::Message("当前存储位置正在处理，请稍后重试".into()))?;
    Ok(file)
}

fn provider_table<'a>(parent: &'a mut dyn TableLike, key: &str) -> &'a mut dyn TableLike {
    if !parent.get(key).is_some_and(Item::is_table_like) {
        let mut table = Table::new();
        table.set_implicit(true);
        parent.insert(key, Item::Table(table));
    }
    parent
        .get_mut(key)
        .and_then(Item::as_table_like_mut)
        .expect("provider table")
}

fn upsert_provider_section(document: &mut DocumentMut, row: &ProviderConfigRow) {
    if let Some(parent) = document
        .get_mut("model_providers")
        .and_then(Item::as_table_mut)
    {
        let has_comments = [parent.decor().prefix(), parent.decor().suffix()]
            .into_iter()
            .flatten()
            .filter_map(|raw| raw.as_str())
            .any(|s| s.contains('#'));
        if !has_comments && parent.iter().all(|(_, item)| item.is_table()) {
            parent.set_implicit(true);
        }
    }
    let providers = provider_table(document.as_table_mut(), "model_providers");
    let provider = provider_table(providers, &row.provider_id);
    set_string_value(provider, "name", &row.provider_id);
    set_string_value(provider, "base_url", &row.base_url);
    set_string_value(provider, "wire_api", RESPONSES_WIRE_API);
    set_bool_value(provider, "requires_openai_auth", row.requires_openai_auth);
    set_string_value(provider, "experimental_bearer_token", &row.api_key);
}

fn set_string_value(table: &mut dyn TableLike, key: &str, new_value: &str) {
    if table
        .get(key)
        .and_then(Item::as_str)
        .is_some_and(|current| current == new_value)
    {
        return;
    }
    insert_preserving_value_decor(table, key, value(new_value));
}

fn set_bool_value(table: &mut dyn TableLike, key: &str, new_value: bool) {
    if table
        .get(key)
        .and_then(Item::as_bool)
        .is_some_and(|current| current == new_value)
    {
        return;
    }
    insert_preserving_value_decor(table, key, value(new_value));
}

fn insert_preserving_value_decor(table: &mut dyn TableLike, key: &str, mut item: Item) {
    let decor = table
        .get(key)
        .and_then(Item::as_value)
        .map(|value| value.decor().clone());
    if let (Some(decor), Some(value)) = (decor, item.as_value_mut()) {
        *value.decor_mut() = decor;
    }
    // Replacing the whole entry drops comments attached to the key.
    if let Some(existing) = table.get_mut(key) {
        *existing = item;
    } else {
        table.insert(key, item);
    }
}

fn mask_key(value: &str) -> String {
    let characters = value.chars().collect::<Vec<_>>();
    if characters.len() <= 8 {
        return "••••".into();
    }
    let prefix = characters.iter().take(4).collect::<String>();
    let suffix = characters.iter().rev().take(4).rev().collect::<String>();
    format!("{prefix}...{suffix}")
}

fn digest(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn path_hash(path: &Path) -> String {
    digest(path.to_string_lossy().as_bytes())
}

fn set_snapshot_permissions(directory: &Path, file: &Path) -> AppResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    {
        let account = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
            (Ok(domain), Ok(name)) if !domain.is_empty() && !name.is_empty() => {
                format!("{domain}\\{name}")
            }
            (_, Ok(name)) if !name.is_empty() => name,
            _ => {
                return Err(AppError::Message(
                    "无法确定当前 Windows 用户，不能设置官方快照权限".into(),
                ))
            }
        };
        for target in [directory, file] {
            let status = std::process::Command::new("icacls.exe")
                .arg(target)
                .args(["/inheritance:r", "/grant:r"])
                .arg(format!("{account}:F"))
                .arg("/grant:r")
                .arg("SYSTEM:F")
                .args(["/C", "/Q"])
                .status()?;
            if !status.success() {
                return Err(AppError::Message(format!(
                    "无法设置官方快照权限: {}",
                    target.display()
                )));
            }
        }
    }
    Ok(())
}

fn set_private_directory_permissions(directory: &Path) -> AppResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    {
        let account = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
            (Ok(domain), Ok(name)) if !domain.is_empty() && !name.is_empty() => {
                format!("{domain}\\{name}")
            }
            (_, Ok(name)) if !name.is_empty() => name,
            _ => {
                return Err(AppError::Message(
                    "无法确定当前 Windows 用户，不能设置事务文件权限".into(),
                ))
            }
        };
        let status = std::process::Command::new("icacls.exe")
            .arg(directory)
            .args(["/inheritance:r", "/grant:r"])
            .arg(format!("{account}:F"))
            .arg("/grant:r")
            .arg("SYSTEM:F")
            .args(["/C", "/Q"])
            .status()?;
        if !status.success() {
            return Err(AppError::Message("无法设置事务文件权限".into()));
        }
    }
    Ok(())
}

fn set_private_file_permissions(file: &Path) -> AppResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    {
        // Transaction files inherit the already restricted ACL of their
        // per-operation directory. Rewriting the child ACL is unnecessary and
        // can briefly loosen inheritance on some Windows versions.
        let _ = file;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ProfileKind;

    fn test_profile(home: &Path, id: &str, provider_id: &str) -> Profile {
        let timestamp = Utc::now().to_rfc3339();
        Profile {
            id: id.into(),
            name: "Test".into(),
            kind: ProfileKind::ChatGptAccount,
            codex_home: home.to_string_lossy().to_string(),
            provider_id: provider_id.into(),
            app_path: None,
            discovery_source: "test".into(),
            discovery_state: "active".into(),
            last_seen_at: Some(timestamp.clone()),
            unavailable_reason: None,
            providers: vec![],
            config_profiles: vec![],
            created_at: timestamp.clone(),
            updated_at: timestamp,
        }
    }

    fn test_provider_row(profile_id: &str, provider_id: &str, key: &str) -> ProviderConfigRow {
        let timestamp = Utc::now().to_rfc3339();
        ProviderConfigRow {
            profile_id: profile_id.into(),
            provider_id: provider_id.into(),
            base_url: "https://example.com/v1".into(),
            requires_openai_auth: true,
            api_key: key.into(),
            managed_by_tool: true,
            created_at: timestamp.clone(),
            updated_at: timestamp,
        }
    }

    fn applied_config(content: &str, row: &ProviderConfigRow) -> String {
        let mut document = main_document(content.as_bytes());
        set_main_fields(&mut document, &row.provider_id);
        upsert_provider_section(&mut document, row);
        document.to_string()
    }

    fn apply_official(data_dir: &Path, home: &Path) {
        fs::create_dir_all(data_dir).unwrap();
        let store = Store::open(data_dir).unwrap();
        if store.list_profiles().unwrap().is_empty() {
            store
                .insert_profile(&test_profile(home, "profile", OFFICIAL_ID))
                .unwrap();
        }
        switch(data_dir, &store, "profile", OFFICIAL_ID).unwrap();
    }

    #[test]
    fn adds_missing_required_fields_to_primary_config() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join("config.toml"),
            "# keep this comment\nmodel_provider = \"openai\"\n\n[mcp_servers.demo]\ncommand = \"demo\"\n",
        )
        .unwrap();

        apply_official(&data_dir, &home);

        let content = fs::read_to_string(home.join("config.toml")).unwrap();
        let parsed = content.parse::<toml::Value>().unwrap();
        assert_eq!(
            parsed["cli_auth_credentials_store"].as_str(),
            Some(FILE_AUTH_STORE)
        );
        assert_eq!(parsed["disable_response_storage"].as_bool(), Some(true));
        assert_eq!(parsed["service_tier"].as_str(), Some(DEFAULT_SERVICE_TIER));
        assert_eq!(
            parsed["mcp_servers"]["demo"]["command"].as_str(),
            Some("demo")
        );
        assert!(content.contains("# keep this comment"));
    }

    #[test]
    fn forces_file_auth_store_but_preserves_other_explicit_values() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join("config.toml"),
            "cli_auth_credentials_store = \"keyring\"\ndisable_response_storage = false\nservice_tier = \"flex\"\n\n[custom]\ncli_auth_credentials_store = \"keyring\"\ndisable_response_storage = false\nservice_tier = \"nested\"\n",
        )
        .unwrap();

        apply_official(&data_dir, &home);

        let first = fs::read(home.join("config.toml")).unwrap();
        let parsed = std::str::from_utf8(&first)
            .unwrap()
            .parse::<toml::Value>()
            .unwrap();
        assert_eq!(
            parsed["cli_auth_credentials_store"].as_str(),
            Some(FILE_AUTH_STORE)
        );
        assert_eq!(parsed["disable_response_storage"].as_bool(), Some(false));
        assert_eq!(parsed["service_tier"].as_str(), Some("flex"));
        assert_eq!(
            parsed["custom"]["cli_auth_credentials_store"].as_str(),
            Some("keyring")
        );
        assert_eq!(
            parsed["custom"]["disable_response_storage"].as_bool(),
            Some(false)
        );
        assert_eq!(parsed["custom"]["service_tier"].as_str(), Some("nested"));

        apply_official(&data_dir, &home);
        assert_eq!(fs::read(home.join("config.toml")).unwrap(), first);
    }

    #[test]
    fn nested_fields_do_not_count_as_primary_config_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join("config.toml"),
            "[profile_settings]\ncli_auth_credentials_store = \"keyring\"\ndisable_response_storage = false\nservice_tier = \"flex\"\n",
        )
        .unwrap();

        apply_official(&data_dir, &home);

        let parsed = fs::read_to_string(home.join("config.toml"))
            .unwrap()
            .parse::<toml::Value>()
            .unwrap();
        assert_eq!(
            parsed["cli_auth_credentials_store"].as_str(),
            Some(FILE_AUTH_STORE)
        );
        assert_eq!(parsed["disable_response_storage"].as_bool(), Some(true));
        assert_eq!(parsed["service_tier"].as_str(), Some(DEFAULT_SERVICE_TIER));
        assert_eq!(
            parsed["profile_settings"]["cli_auth_credentials_store"].as_str(),
            Some("keyring")
        );
    }

    #[test]
    fn reveals_only_the_requested_provider_key() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path()).unwrap();
        store
            .upsert_provider_config(&test_provider_row("profile", "relay", "sk-secret"))
            .unwrap();

        assert_eq!(reveal_key(&store, "profile", "relay").unwrap(), "sk-secret");
        assert!(reveal_key(&store, "profile", "missing").is_err());
    }

    #[test]
    fn updates_primary_provider_without_removing_unknown_fields() {
        let content = "# keep\nmodel_provider = \"openai\" # attached\n\n[model_providers.foo]\nbase_url = \"https://old\"\nunknown = 1\n\n[mcp]\n";
        let result = applied_config(
            content,
            &ProviderConfigRow {
                profile_id: "profile".into(),
                provider_id: "foo".into(),
                base_url: "https://new".into(),
                requires_openai_auth: true,
                api_key: "secret".into(),
                managed_by_tool: true,
                created_at: String::new(),
                updated_at: String::new(),
            },
        );
        assert!(result.contains("# keep"));
        assert!(result.contains("unknown = 1"));
        assert!(result.contains("# attached"));
        assert!(result.contains("name = \"foo\""));
        assert!(result.contains("base_url = \"https://new\""));
        assert!(result.contains("[mcp]"));
        assert!(!result.lines().any(|line| line == "[model_providers]"));
    }

    #[test]
    fn removes_redundant_explicit_provider_parent_header() {
        let content = "[model_providers]\n\n[model_providers.foo]\nbase_url = \"https://old\"\n";
        let result = applied_config(content, &test_provider_row("profile", "foo", "sk-test"));

        assert!(!result.lines().any(|line| line == "[model_providers]"));
        assert!(result.contains("[model_providers.foo]"));
    }

    #[test]
    fn preserves_explicit_provider_parent_with_direct_fields() {
        let content = "[model_providers]\nunknown = \"keep\"\n";
        let result = applied_config(content, &test_provider_row("profile", "foo", "sk-test"));

        assert!(result.lines().any(|line| line == "[model_providers]"));
        assert!(result.contains("unknown = \"keep\""));
        assert!(result.contains("[model_providers.foo]"));
    }

    #[test]
    fn switching_from_relay_without_snapshot_removes_auth_and_preserves_relay_settings() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path();
        let home = data.join("codex-home");
        fs::create_dir_all(&home).unwrap();
        let store = Store::open(data).unwrap();
        store
            .insert_profile(&test_profile(&home, "profile", "relay"))
            .unwrap();
        let config = home.join("config.toml");
        let auth = home.join("auth.json");
        fs::write(
            &config,
            "model_provider = 'relay'\n[model_providers.relay]\nbase_url = 'https://relay.invalid/v1'\n",
        )
        .unwrap();
        for _ in 0..2 {
            fs::write(&auth, br#"{"OPENAI_API_KEY":"test-relay-key"}"#).unwrap();
            switch(data, &store, "profile", OFFICIAL_ID).unwrap();
            let values = main_values(&fs::read(&config).unwrap());
            assert_eq!(values["model_provider"].as_str(), Some(OFFICIAL_ID));
            assert_eq!(
                values["model_providers"]["relay"]["base_url"].as_str(),
                Some("https://relay.invalid/v1")
            );
            assert!(!auth.exists());
            assert!(store.get_official_snapshot("profile").unwrap().is_none());
        }
    }

    #[test]
    fn saves_switches_and_restores_official_auth_without_touching_unknown_config() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let home = temp.path().join("codex-home");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join("config.toml"),
            "# keep\nmodel_provider = \"openai\"\ncli_auth_credentials_store = \"file\"\n\n[mcp.keep]\ncommand = \"demo\"\n",
        )
        .unwrap();
        let official_auth = br#"{"tokens":{"access_token":"official-token"},"unknown":true}"#;
        fs::write(home.join("auth.json"), official_auth).unwrap();
        let store = Store::open(&data_dir).unwrap();
        let timestamp = Utc::now().to_rfc3339();
        store
            .insert_profile(&Profile {
                id: "profile".into(),
                name: "Test".into(),
                kind: ProfileKind::ChatGptAccount,
                codex_home: home.to_string_lossy().to_string(),
                provider_id: "openai".into(),
                app_path: None,
                discovery_source: "test".into(),
                discovery_state: "active".into(),
                last_seen_at: Some(timestamp.clone()),
                unavailable_reason: None,
                providers: vec![],
                config_profiles: vec![],
                created_at: timestamp.clone(),
                updated_at: timestamp,
            })
            .unwrap();

        capture_official_snapshot_locked(&data_dir, &store, &store.get_profile("profile").unwrap())
            .unwrap();
        let saved = save(
            &data_dir,
            &store,
            ProviderConfigInput {
                profile_id: "profile".into(),
                provider_id: "711EV".into(),
                base_url: None,
                api_key: Some("sk-test-provider-key".into()),
                template: Some("711ev".into()),
            },
        )
        .unwrap();
        assert_eq!(
            saved.base_url.as_deref(),
            Some("https://ai-cn.711ev.com/v1")
        );
        assert_eq!(templates()[0].fixed_base_url, "https://ai-cn.711ev.com/v1");
        let added = fs::read_to_string(home.join("config.toml")).unwrap();
        assert!(added.contains("model_provider = \"openai\""));
        let added_config = added.parse::<toml::Value>().unwrap();
        assert!(added_config.get("model_providers").is_none());
        assert!(!added.contains("experimental_bearer_token"));

        switch(&data_dir, &store, "profile", "711EV").unwrap();
        let relay = fs::read_to_string(home.join("config.toml")).unwrap();
        assert!(relay.contains("model_provider = \"711EV\""));
        assert!(relay.contains("base_url = \"https://ai-cn.711ev.com/v1\""));
        assert!(relay.contains("experimental_bearer_token = \"sk-test-provider-key\""));
        assert!(relay.contains("[mcp.keep]"));
        let relay_auth: JsonValue =
            serde_json::from_slice(&fs::read(home.join("auth.json")).unwrap()).unwrap();
        assert_eq!(
            relay_auth,
            json!({ "OPENAI_API_KEY": "sk-test-provider-key" })
        );

        switch(&data_dir, &store, "profile", OFFICIAL_ID).unwrap();
        let official = fs::read_to_string(home.join("config.toml")).unwrap();
        assert!(official.contains("model_provider = \"openai\""));
        assert!(official.contains("experimental_bearer_token = \"sk-test-provider-key\""));
        assert_eq!(fs::read(home.join("auth.json")).unwrap(), official_auth);
        fs::remove_file(home.join("auth.json")).unwrap();
        assert!(
            read(&data_dir, &store, "profile", OFFICIAL_ID)
                .unwrap()
                .has_pending_changes
        );
        switch(&data_dir, &store, "profile", OFFICIAL_ID).unwrap();
        assert_eq!(fs::read(home.join("auth.json")).unwrap(), official_auth);
    }

    #[test]
    fn seven_eleven_template_preserves_explicit_provider_values() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let home = temp.path().join("codex-home");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join("config.toml"),
            "model_provider = \"openai\"\ncli_auth_credentials_store = \"file\"\n",
        )
        .unwrap();
        let store = Store::open(&data_dir).unwrap();
        store
            .insert_profile(&test_profile(&home, "profile", OFFICIAL_ID))
            .unwrap();

        let saved = save(
            &data_dir,
            &store,
            ProviderConfigInput {
                profile_id: "profile".into(),
                provider_id: "custom-711".into(),
                base_url: Some("https://custom.example/v1".into()),
                api_key: Some("sk-custom".into()),
                template: Some("711ev".into()),
            },
        )
        .unwrap();

        assert_eq!(saved.provider_id, "custom-711");
        assert_eq!(saved.base_url.as_deref(), Some("https://custom.example/v1"));
    }

    #[test]
    fn editing_current_provider_only_updates_database_until_apply() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let home = temp.path().join("home");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        let config_before = b"model_provider = \"relay\"\ncli_auth_credentials_store = \"file\"\n\n[model_providers.relay]\nname = \"Old\"\nbase_url = \"https://old.example/v1\"\nwire_api = \"responses\"\nrequires_openai_auth = true\nexperimental_bearer_token = \"sk-old\"\n";
        let auth_before = br#"{"OPENAI_API_KEY":"sk-old"}"#;
        fs::write(home.join("config.toml"), config_before).unwrap();
        fs::write(home.join("auth.json"), auth_before).unwrap();
        let store = Store::open(&data_dir).unwrap();
        store
            .insert_profile(&test_profile(&home, "profile", "relay"))
            .unwrap();
        store
            .upsert_provider_config(&test_provider_row("profile", "relay", "sk-old"))
            .unwrap();

        let saved = save(
            &data_dir,
            &store,
            ProviderConfigInput {
                profile_id: "profile".into(),
                provider_id: "relay".into(),
                base_url: Some("https://new.example/v1".into()),
                api_key: Some("sk-new".into()),
                template: Some("other".into()),
            },
        )
        .unwrap();

        assert_eq!(fs::read(home.join("config.toml")).unwrap(), config_before);
        assert_eq!(fs::read(home.join("auth.json")).unwrap(), auth_before);
        assert!(saved.has_pending_changes);
        assert_eq!(
            store
                .get_provider_config("profile", "relay")
                .unwrap()
                .unwrap()
                .api_key,
            "sk-new"
        );
    }

    #[test]
    fn provider_switch_forces_file_auth_store() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let home = temp.path().join("home");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        let config_before =
            b"model_provider = \"openai\"\ncli_auth_credentials_store = \"keyring\"\n";
        let auth_before = br#"{"tokens":{"access_token":"official"}}"#;
        fs::write(home.join("config.toml"), config_before).unwrap();
        fs::write(home.join("auth.json"), auth_before).unwrap();
        let store = Store::open(&data_dir).unwrap();
        store
            .insert_profile(&test_profile(&home, "profile", "openai"))
            .unwrap();
        store
            .upsert_provider_config(&test_provider_row("profile", "relay", "sk-relay"))
            .unwrap();

        switch(&data_dir, &store, "profile", "relay").unwrap();

        let config = fs::read_to_string(home.join("config.toml")).unwrap();
        let parsed = config.parse::<toml::Value>().unwrap();
        assert_eq!(
            parsed["cli_auth_credentials_store"].as_str(),
            Some(FILE_AUTH_STORE)
        );
        assert_eq!(parsed["disable_response_storage"].as_bool(), Some(true));
        assert_eq!(parsed["service_tier"].as_str(), Some(DEFAULT_SERVICE_TIER));
        assert_eq!(parsed["model_provider"].as_str(), Some("relay"));
        assert_eq!(
            serde_json::from_slice::<JsonValue>(&fs::read(home.join("auth.json")).unwrap())
                .unwrap(),
            json!({ "OPENAI_API_KEY": "sk-relay" })
        );
        assert_ne!(fs::read(home.join("config.toml")).unwrap(), config_before);
        assert_ne!(fs::read(home.join("auth.json")).unwrap(), auth_before);
    }

    #[test]
    fn corrupted_official_snapshot_blocks_restore_without_touching_either_file() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let home = temp.path().join("home");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join("config.toml"),
            "model_provider = \"relay\"\ncli_auth_credentials_store = \"file\"\n",
        )
        .unwrap();
        let official = br#"{"tokens":{"refresh_token":"official"}}"#;
        fs::write(home.join("auth.json"), official).unwrap();
        let store = Store::open(&data_dir).unwrap();
        let profile = test_profile(&home, "profile", "relay");
        store.insert_profile(&profile).unwrap();
        capture_official_snapshot_locked(&data_dir, &store, &profile).unwrap();
        let snapshot = store.get_official_snapshot("profile").unwrap().unwrap();
        fs::write(&snapshot.snapshot_path, b"corrupted").unwrap();
        fs::write(home.join("auth.json"), br#"{"OPENAI_API_KEY":"sk-relay"}"#).unwrap();
        let config_before = fs::read(home.join("config.toml")).unwrap();
        let auth_before = fs::read(home.join("auth.json")).unwrap();

        let view = read(&data_dir, &store, "profile", OFFICIAL_ID).unwrap();
        assert_eq!(view.official_auth_snapshot_status, "conflict");
        assert!(!view.can_switch);
        let error = switch(&data_dir, &store, "profile", OFFICIAL_ID).unwrap_err();
        assert!(error.to_string().contains("完整性校验失败"));
        assert_eq!(fs::read(home.join("config.toml")).unwrap(), config_before);
        assert_eq!(fs::read(home.join("auth.json")).unwrap(), auth_before);
    }

    #[test]
    fn recovery_continues_after_config_was_committed() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let home = temp.path().join("home");
        let transaction_dir = data_dir.join("transactions").join("transaction");
        fs::create_dir_all(&transaction_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        let config_before = b"model_provider = \"openai\"\n";
        let config_after = b"model_provider = \"relay\"\n";
        let auth_before = br#"{"tokens":{"access_token":"official"}}"#;
        let auth_after = br#"{"OPENAI_API_KEY":"sk-relay"}"#;
        fs::write(home.join("config.toml"), config_after).unwrap();
        fs::write(home.join("auth.json"), auth_before).unwrap();
        let config_backup = transaction_dir.join("config.before");
        let auth_backup = transaction_dir.join("auth.before");
        let config_candidate = transaction_dir.join("config.after");
        let auth_candidate = transaction_dir.join("auth.after");
        fs::write(&config_backup, config_before).unwrap();
        fs::write(&auth_backup, auth_before).unwrap();
        fs::write(&config_candidate, config_after).unwrap();
        fs::write(&auth_candidate, auth_after).unwrap();
        let store = Store::open(&data_dir).unwrap();
        store
            .insert_profile(&test_profile(&home, "profile", "openai"))
            .unwrap();
        let transaction = ProviderSwitchTransactionRow {
            id: "transaction".into(),
            profile_id: "profile".into(),
            provider_id: "relay".into(),
            codex_home: home.to_string_lossy().to_string(),
            config_backup_path: config_backup.to_string_lossy().to_string(),
            config_existed: true,
            auth_backup_path: auth_backup.to_string_lossy().to_string(),
            auth_existed: true,
            config_candidate_path: config_candidate.to_string_lossy().to_string(),
            auth_candidate_path: auth_candidate.to_string_lossy().to_string(),
            auth_target_exists: true,
            expected_config_sha256: digest(config_after),
            expected_auth_sha256: Some(digest(auth_after)),
            agents_change: None,
            phase: "config_committed".into(),
            created_at: Utc::now().to_rfc3339(),
        };
        store.insert_switch_transaction(&transaction).unwrap();

        retry_recovery(&data_dir, &store, "profile").unwrap();

        assert_eq!(fs::read(home.join("config.toml")).unwrap(), config_after);
        assert_eq!(fs::read(home.join("auth.json")).unwrap(), auth_after);
        assert!(store.pending_profile_ids().unwrap().is_empty());
        assert!(!transaction_dir.exists());
    }

    fn image_switch_fixture(
        source_eligible: bool,
        target_eligible: bool,
    ) -> (tempfile::TempDir, PathBuf, PathBuf, Store) {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let home = temp.path().join("home");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&home).unwrap();
        let url = if source_eligible {
            "https://AI.711EV.COM/v1"
        } else {
            "https://other.example/v1"
        };
        fs::write(home.join("config.toml"), format!("# keep\nmodel_provider = 'first'\ncli_auth_credentials_store = 'file'\ndisable_response_storage = true\nservice_tier = 'fast'\n[model_providers.first]\nbase_url = '{url}'\n[mcp_servers.other]\ncommand = 'keep'\n")).unwrap();
        fs::write(home.join("auth.json"), br#"{"OPENAI_API_KEY":"first-key"}"#).unwrap();
        fs::write(home.join("image-mcp.exe"), b"fixture").unwrap();
        mcp_configuration::configure(&home, &home.join("image-mcp.exe")).unwrap();
        let store = Store::open(&data).unwrap();
        store
            .insert_profile(&test_profile(&home, "profile", "first"))
            .unwrap();
        let mut row = test_provider_row("profile", "second", "second-key");
        if target_eligible {
            row.base_url = "https://ai.711ev.com/other".into();
        }
        store.upsert_provider_config(&row).unwrap();
        // A saved but unapplied address must not determine source eligibility.
        let mut pending = test_provider_row("profile", "first", "first-key");
        pending.base_url = if source_eligible {
            "https://other.example/v1"
        } else {
            "https://ai.711ev.com/v1"
        }
        .into();
        store.upsert_provider_config(&pending).unwrap();
        (temp, data, home, store)
    }

    #[test]
    fn reopening_preserves_an_existing_711ev_address() {
        let (_temp, data, home, store) = image_switch_fixture(true, false);
        let mut row = test_provider_row("profile", "711EV", "test-key");
        row.base_url = "https://ai.711ev.com/v1".into();
        store.upsert_provider_config(&row).unwrap();
        switch(&data, &store, "profile", "711EV").unwrap();
        let before = fs::read(home.join("config.toml")).unwrap();
        drop(store);

        let store = Store::open(&data).unwrap();
        let saved = read(&data, &store, "profile", "711EV").unwrap();
        assert_eq!(saved.base_url.as_deref(), Some("https://ai.711ev.com/v1"));
        assert!(!saved.has_pending_changes);
        assert_eq!(fs::read(home.join("config.toml")).unwrap(), before);
    }

    #[test]
    fn switching_between_711ev_routes_keeps_image_configuration() {
        let (_temp, data, home, store) = image_switch_fixture(true, false);
        let agents_before = fs::read(home.join("AGENTS.md")).unwrap();
        let executable = home.join("image-mcp.exe");
        // Start on the legacy route, then switch providers and edit the active provider.
        for (id, url) in [
            ("direct", SEVEN_ELEVEN_URL),
            ("711EV", SEVEN_ELEVEN_URL),
            ("711EV", "https://ai.711ev.com/v1"),
            ("711EV", SEVEN_ELEVEN_URL),
        ] {
            save(
                &data,
                &store,
                ProviderConfigInput {
                    profile_id: "profile".into(),
                    provider_id: id.into(),
                    base_url: Some(url.into()),
                    api_key: Some("test-key".into()),
                    template: Some("711ev".into()),
                },
            )
            .unwrap();
            switch(&data, &store, "profile", id).unwrap();
            let config = crate::discovery::read_toml(&home.join("config.toml")).unwrap();
            assert_eq!(
                config["model_providers"][id]["base_url"].as_str(),
                Some(url)
            );
            assert_eq!(fs::read(home.join("AGENTS.md")).unwrap(), agents_before);
            assert_eq!(
                mcp_configuration::inspect(&home, &executable).unwrap(),
                (true, true)
            );
        }

        switch(&data, &store, "profile", "second").unwrap();
        assert_eq!(
            mcp_configuration::inspect(&home, &executable).unwrap(),
            (false, false)
        );
    }

    #[test]
    fn image_cleanup_switch_matrix_uses_applied_source_and_candidate_target() {
        for source in [false, true] {
            for target in [false, true] {
                let (_temp, data, home, store) = image_switch_fixture(source, target);
                let agents_before = fs::read(home.join("AGENTS.md")).unwrap();
                switch(&data, &store, "profile", "second").unwrap();
                let config = fs::read_to_string(home.join("config.toml"))
                    .unwrap()
                    .parse::<toml::Value>()
                    .unwrap();
                assert_eq!(
                    config["mcp_servers"].get("generate_image").is_some(),
                    source && target
                );
                assert_eq!(
                    config["mcp_servers"]["other"]["command"].as_str(),
                    Some("keep")
                );
                if source && target {
                    assert_eq!(fs::read(home.join("AGENTS.md")).unwrap(), agents_before);
                    assert_eq!(
                        mcp_configuration::inspect(&home, &home.join("image-mcp.exe")).unwrap(),
                        (true, true)
                    );
                } else {
                    assert!(!home.join("AGENTS.md").exists());
                    assert_eq!(
                        mcp_configuration::inspect(&home, &home.join("image-mcp.exe")).unwrap(),
                        (false, false)
                    );
                    assert!(!home.join("AGENTS.md").exists());
                }
                let auth: JsonValue =
                    serde_json::from_slice(&fs::read(home.join("auth.json")).unwrap()).unwrap();
                assert_eq!(auth, json!({ "OPENAI_API_KEY": "second-key" }));
                assert!(store.pending_profile_ids().unwrap().is_empty());
            }
        }
    }

    #[test]
    fn image_cleanup_preserves_user_rules_and_never_reenables_on_return() {
        let (_temp, data, home, store) = image_switch_fixture(true, false);
        let rules = fs::read_to_string(home.join("AGENTS.md")).unwrap();
        fs::write(
            home.join("AGENTS.md"),
            format!("\u{feff}# User rules\r\n{rules}"),
        )
        .unwrap();
        switch(&data, &store, "profile", "second").unwrap();
        assert_eq!(
            fs::read_to_string(home.join("AGENTS.md")).unwrap(),
            "\u{feff}# User rules\r\n"
        );
        let mut first = test_provider_row("profile", "first", "first-key");
        first.base_url = "https://ai.711ev.com/v1".into();
        store.upsert_provider_config(&first).unwrap();
        switch(&data, &store, "profile", "first").unwrap();
        assert_eq!(
            mcp_configuration::inspect(&home, &home.join("image-mcp.exe")).unwrap(),
            (false, false)
        );
        assert_eq!(
            fs::read_to_string(home.join("AGENTS.md")).unwrap(),
            "\u{feff}# User rules\r\n"
        );
    }

    #[test]
    fn official_switch_cleans_image_without_erasing_user_rules() {
        let (_temp, data, home, store) = image_switch_fixture(true, true);
        let rules = fs::read_to_string(home.join("AGENTS.md")).unwrap();
        fs::write(home.join("AGENTS.md"), format!("# Keep\n{rules}")).unwrap();
        switch(&data, &store, "profile", "openai").unwrap();
        assert_eq!(
            fs::read_to_string(home.join("AGENTS.md")).unwrap(),
            "# Keep\n"
        );
        assert_eq!(
            mcp_configuration::inspect(&home, &home.join("image-mcp.exe")).unwrap(),
            (false, false)
        );
    }

    #[cfg(windows)]
    #[test]
    fn locked_agents_rolls_back_before_switching_without_rules() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_temp, data, home, store) = image_switch_fixture(true, false);
        let before: Vec<_> = ["config.toml", "auth.json", "AGENTS.md"]
            .iter()
            .map(|name| fs::read(home.join(name)).unwrap())
            .collect();
        let locked = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(home.join("AGENTS.md"))
            .unwrap();
        let result = switch(&data, &store, "profile", "second").unwrap();
        assert_eq!(result.warning.as_deref(), Some(RULES_WARNING));
        assert_ne!(fs::read(home.join("config.toml")).unwrap(), before[0]);
        assert_ne!(fs::read(home.join("auth.json")).unwrap(), before[1]);
        assert_eq!(fs::read(home.join("AGENTS.md")).unwrap(), before[2]);
        assert!(!fs::read_to_string(home.join("config.toml"))
            .unwrap()
            .contains("generate_image"));
        assert!(store.pending_profile_ids().unwrap().is_empty());
        drop(locked);
    }

    fn staged_image_transaction(
        data: &Path,
        home: &Path,
        store: &Store,
    ) -> ProviderSwitchTransactionRow {
        let directory = data.join("transactions").join("image-test");
        fs::create_dir_all(&directory).unwrap();
        let before = fs::read(home.join("config.toml")).unwrap();
        let after = mcp_configuration::remove_image_configuration(&before).unwrap();
        let auth = fs::read(home.join("auth.json")).unwrap();
        let rules = fs::read(home.join("AGENTS.md")).unwrap();
        for (name, bytes) in [
            ("config.before", &before),
            ("config.after", &after),
            ("auth.before", &auth),
            ("auth.after", &auth),
            ("agents.before", &rules),
        ] {
            fs::write(directory.join(name), bytes).unwrap();
        }
        let transaction = ProviderSwitchTransactionRow {
            id: "image-test".into(),
            profile_id: "profile".into(),
            provider_id: "second".into(),
            codex_home: home.to_string_lossy().into_owned(),
            config_backup_path: directory
                .join("config.before")
                .to_string_lossy()
                .into_owned(),
            config_existed: true,
            auth_backup_path: directory.join("auth.before").to_string_lossy().into_owned(),
            auth_existed: true,
            config_candidate_path: directory
                .join("config.after")
                .to_string_lossy()
                .into_owned(),
            auth_candidate_path: directory.join("auth.after").to_string_lossy().into_owned(),
            auth_target_exists: true,
            expected_config_sha256: digest(&after),
            expected_auth_sha256: Some(digest(&auth)),
            agents_change: Some(AgentsFileChange {
                backup_path: directory
                    .join("agents.before")
                    .to_string_lossy()
                    .into_owned(),
                candidate_path: directory
                    .join("agents.after")
                    .to_string_lossy()
                    .into_owned(),
                original_sha256: Some(digest(&rules)),
                expected_sha256: None,
            }),
            phase: "prepared".into(),
            created_at: Utc::now().to_rfc3339(),
        };
        store.insert_switch_transaction(&transaction).unwrap();
        transaction
    }

    #[test]
    fn interrupted_image_cleanup_rolls_back_at_every_commit_stage() {
        for phase in [
            "prepared",
            "config_committed",
            "auth_committed",
            "agents_committed",
            "validated",
        ] {
            let (_temp, data, home, store) = image_switch_fixture(true, false);
            let before: Vec<_> = ["config.toml", "auth.json", "AGENTS.md"]
                .iter()
                .map(|name| fs::read(home.join(name)).unwrap())
                .collect();
            let transaction = staged_image_transaction(&data, &home, &store);
            if phase != "prepared" {
                fs::write(
                    home.join("config.toml"),
                    fs::read(&transaction.config_candidate_path).unwrap(),
                )
                .unwrap();
            }
            if phase == "agents_committed" || phase == "validated" {
                fs::remove_file(home.join("AGENTS.md")).unwrap();
            }
            store
                .update_switch_transaction_phase(&transaction.id, phase)
                .unwrap();
            retry_recovery(&data, &store, "profile").unwrap();
            for (name, bytes) in ["config.toml", "auth.json", "AGENTS.md"].iter().zip(before) {
                assert_eq!(fs::read(home.join(name)).unwrap(), bytes);
            }
            assert!(store.pending_profile_ids().unwrap().is_empty());
        }
    }

    #[test]
    fn cleanup_recovery_preserves_external_changes_and_transaction() {
        for name in ["config.toml", "auth.json", "AGENTS.md"] {
            let (_temp, data, home, store) = image_switch_fixture(true, false);
            let transaction = staged_image_transaction(&data, &home, &store);
            commit_switch_transaction(&store, &transaction).unwrap();
            fs::write(home.join(name), b"external change").unwrap();
            assert!(retry_recovery(&data, &store, "profile")
                .unwrap_err()
                .to_string()
                .contains("不能覆盖"));
            assert_eq!(fs::read(home.join(name)).unwrap(), b"external change");
            assert_eq!(store.pending_profile_ids().unwrap().len(), 1);
        }
    }

    #[test]
    fn corrupt_agents_candidate_restores_all_files() {
        let (_temp, data, home, store) = image_switch_fixture(true, false);
        let before: Vec<_> = ["config.toml", "auth.json", "AGENTS.md"]
            .iter()
            .map(|name| fs::read(home.join(name)).unwrap())
            .collect();
        let mut transaction = staged_image_transaction(&data, &home, &store);
        let change = transaction.agents_change.as_mut().unwrap();
        change.expected_sha256 = Some(digest(b"# Keep\n"));
        fs::write(&change.candidate_path, b"corrupt").unwrap();
        assert!(commit_switch_transaction(&store, &transaction).is_err());
        restore_transaction(&transaction).unwrap();
        for (name, bytes) in ["config.toml", "auth.json", "AGENTS.md"].iter().zip(before) {
            assert_eq!(fs::read(home.join(name)).unwrap(), bytes);
        }
    }

    #[test]
    fn failed_rollback_keeps_transaction_for_manual_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let home = temp.path().join("home");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        let store = Store::open(&data_dir).unwrap();
        store
            .insert_profile(&test_profile(&home, "profile", "openai"))
            .unwrap();
        let transaction = ProviderSwitchTransactionRow {
            id: "broken".into(),
            profile_id: "profile".into(),
            provider_id: "relay".into(),
            codex_home: home.to_string_lossy().to_string(),
            config_backup_path: data_dir
                .join("missing-config")
                .to_string_lossy()
                .to_string(),
            config_existed: true,
            auth_backup_path: data_dir.join("missing-auth").to_string_lossy().to_string(),
            auth_existed: true,
            config_candidate_path: String::new(),
            auth_candidate_path: String::new(),
            auth_target_exists: false,
            expected_config_sha256: String::new(),
            expected_auth_sha256: None,
            agents_change: None,
            phase: "prepared".into(),
            created_at: Utc::now().to_rfc3339(),
        };
        store.insert_switch_transaction(&transaction).unwrap();

        assert!(retry_recovery(&data_dir, &store, "profile").is_err());
        assert_eq!(store.pending_profile_ids().unwrap().len(), 1);
    }

    #[test]
    fn recovery_never_overwrites_a_third_party_config_change() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let home = temp.path().join("home");
        let transaction_dir = data_dir.join("transactions").join("external-change");
        fs::create_dir_all(&transaction_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        let config_before = b"model_provider = \"openai\"\n";
        let config_after = b"model_provider = \"relay\"\n";
        let external_config = b"model_provider = \"other-tool\"\n";
        let auth_before = br#"{"tokens":{"access_token":"official"}}"#;
        fs::write(home.join("config.toml"), external_config).unwrap();
        fs::write(home.join("auth.json"), auth_before).unwrap();
        let config_backup = transaction_dir.join("config.before");
        let auth_backup = transaction_dir.join("auth.before");
        let config_candidate = transaction_dir.join("config.after");
        fs::write(&config_backup, config_before).unwrap();
        fs::write(&auth_backup, auth_before).unwrap();
        fs::write(&config_candidate, config_after).unwrap();
        let store = Store::open(&data_dir).unwrap();
        store
            .insert_profile(&test_profile(&home, "profile", "openai"))
            .unwrap();
        store
            .insert_switch_transaction(&ProviderSwitchTransactionRow {
                id: "external-change".into(),
                profile_id: "profile".into(),
                provider_id: "relay".into(),
                codex_home: home.to_string_lossy().to_string(),
                config_backup_path: config_backup.to_string_lossy().to_string(),
                config_existed: true,
                auth_backup_path: auth_backup.to_string_lossy().to_string(),
                auth_existed: true,
                config_candidate_path: config_candidate.to_string_lossy().to_string(),
                auth_candidate_path: String::new(),
                auth_target_exists: false,
                expected_config_sha256: digest(config_after),
                expected_auth_sha256: None,
                agents_change: None,
                phase: "prepared".into(),
                created_at: Utc::now().to_rfc3339(),
            })
            .unwrap();

        let error = retry_recovery(&data_dir, &store, "profile").unwrap_err();

        assert!(error.to_string().contains("外部文件改动"));
        assert_eq!(fs::read(home.join("config.toml")).unwrap(), external_config);
        assert_eq!(store.pending_profile_ids().unwrap().len(), 1);
    }

    #[test]
    fn auth_events_are_queued_by_home_and_unrelated_files_are_ignored() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let normalized = normalized_path(&home);
        let profiles =
            HashMap::from([(normalized.clone(), test_profile(&home, "profile", "openai"))]);
        let mut pending = HashMap::new();
        let event = Event::new(notify::EventKind::Any)
            .add_path(home.join("config.toml"))
            .add_path(home.join("auth.json"));

        queue_auth_events(event, &profiles, &mut pending);

        assert_eq!(pending.len(), 1);
        assert!(pending.contains_key(&normalized));
    }

    #[test]
    fn applying_repairs_missing_and_broken_files_without_mutating_on_save_or_poll() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let home = temp.path().join("home");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&home).unwrap();
        let store = Store::open(&data).unwrap();
        store
            .insert_profile(&test_profile(&home, "profile", "relay"))
            .unwrap();
        let config = home.join("config.toml");
        let auth = home.join("auth.json");
        let cases: &[(Option<&[u8]>, Option<&[u8]>)] = &[
            (None, None),
            (Some(b"model = 'keep'\n"), None),
            (None, Some(br#"{"OPENAI_API_KEY":"stale"}"#)),
            (Some(b""), Some(b"")),
            (Some(b"[invalid"), Some(b"{broken")),
            (Some(b"\xff\xfe"), Some(b"invalid")),
        ];
        for &(original_config, original_auth) in cases {
            for (path, bytes) in [(&config, original_config), (&auth, original_auth)] {
                if let Some(bytes) = bytes {
                    fs::write(path, bytes).unwrap();
                } else if path.exists() {
                    fs::remove_file(path).unwrap();
                }
            }
            let saved = save(
                &data,
                &store,
                ProviderConfigInput {
                    profile_id: "profile".into(),
                    provider_id: "relay".into(),
                    base_url: Some("https://relay.example/v1".into()),
                    api_key: Some("temporary-test-key".into()),
                    template: None,
                },
            )
            .unwrap();
            assert!(saved.can_switch && saved.has_pending_changes);
            poll_official_snapshots(&data).unwrap();
            assert_eq!(read_file(&config).unwrap().as_deref(), original_config);
            assert_eq!(read_file(&auth).unwrap().as_deref(), original_auth);
            switch(&data, &store, "profile", "relay").unwrap();
            let value = main_values(&fs::read(&config).unwrap());
            if original_config.is_some_and(|v| v.starts_with(b"model =")) {
                assert_eq!(value["model"].as_str(), Some("keep"));
            }
            assert_eq!(value["model_provider"].as_str(), Some("relay"));
            assert_eq!(value["cli_auth_credentials_store"].as_str(), Some("file"));
            assert_eq!(value["service_tier"].as_str(), Some("fast"));
            assert_eq!(value["disable_response_storage"].as_bool(), Some(true));
            assert_eq!(
                value["model_providers"]["relay"]["experimental_bearer_token"].as_str(),
                Some("temporary-test-key")
            );
            assert_eq!(
                serde_json::from_slice::<JsonValue>(&fs::read(&auth).unwrap()).unwrap(),
                json!({"OPENAI_API_KEY":"temporary-test-key"})
            );
            let view = read(&data, &store, "profile", "relay").unwrap();
            assert!(view.active_key_files_match_database && !view.has_pending_changes);
            assert_eq!(fs::read_dir(&home).unwrap().count(), 2);
        }
        fs::write(&auth, br#"{"OPENAI_API_KEY":"stale"}"#).unwrap();
        assert!(
            read(&data, &store, "profile", "relay")
                .unwrap()
                .has_pending_changes
        );
        switch(&data, &store, "profile", "relay").unwrap();
        assert!(
            !read(&data, &store, "profile", "relay")
                .unwrap()
                .has_pending_changes
        );
        switch(&data, &store, "profile", OFFICIAL_ID).unwrap();
        assert!(!auth.exists());
        assert_eq!(
            main_values(&fs::read(config).unwrap())["model_provider"].as_str(),
            Some(OFFICIAL_ID)
        );
    }

    #[test]
    fn repairs_provider_tables_locally_and_preserves_inline_settings() {
        let row = test_provider_row("profile", "foo", "temporary-key");
        for fields in [
            "model_providers = { other = { name = 'other' } }",
            "model_providers = { foo = { custom = 8 }, other = { name = 'other' } }",
            "model_providers = { foo = 123, other = { name = 'other' } }",
            "[model_providers]\nfoo = 'broken'\n[model_providers.other]\nname = 'other'",
            "[model_providers]\nfoo = { custom = 8 }\nother = { name = 'other' }",
            "model_providers = 'broken'",
            "# provider note\n[model_providers] # table note\n[model_providers.foo]\nname = 'old'",
        ] {
            let original = format!("\u{feff}# preserved\nmodel = 'own-model'\nservice_tier = 'flex'\ndisable_response_storage = false\n{fields}\n[mcp_servers.mine]\ncommand = 'keep'\n");
            let result = applied_config(&original, &row);
            let parsed = result.parse::<toml::Value>().unwrap();
            assert!(result.contains("# preserved"));
            if fields.contains("provider note") {
                assert!(result.contains("# provider note") && result.contains("# table note"));
            }
            assert_eq!(parsed["model"].as_str(), Some("own-model"));
            assert_eq!(parsed["service_tier"].as_str(), Some("flex"));
            assert_eq!(parsed["disable_response_storage"].as_bool(), Some(false));
            assert_eq!(
                parsed["mcp_servers"]["mine"]["command"].as_str(),
                Some("keep")
            );
            let providers = &parsed["model_providers"];
            assert_eq!(providers["foo"]["wire_api"].as_str(), Some("responses"));
            if fields.contains("other") {
                assert_eq!(providers["other"]["name"].as_str(), Some("other"));
            }
            if fields.contains("custom") {
                assert_eq!(providers["foo"]["custom"].as_integer(), Some(8));
            }
        }
    }

    #[test]
    fn refuses_non_file_target_before_changing_the_other_file() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join("auth.json")).unwrap();
        fs::write(home.join("config.toml"), b"model = 'keep'").unwrap();
        let store = Store::open(temp.path()).unwrap();
        store
            .insert_profile(&test_profile(&home, "profile", OFFICIAL_ID))
            .unwrap();
        assert!(switch(temp.path(), &store, "profile", OFFICIAL_ID).is_err());
        assert_eq!(
            fs::read(home.join("config.toml")).unwrap(),
            b"model = 'keep'"
        );
        assert!(home.join("auth.json").is_dir());
        assert!(store.pending_profile_ids().unwrap().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn locked_auth_restores_missing_or_invalid_config_without_leaving_a_partial_switch() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let config = home.join("config.toml");
        let auth = home.join("auth.json");
        fs::write(&auth, b"previous").unwrap();
        let store = Store::open(temp.path()).unwrap();
        store
            .insert_profile(&test_profile(&home, "profile", OFFICIAL_ID))
            .unwrap();
        store
            .upsert_provider_config(&test_provider_row("profile", "relay", "test-key"))
            .unwrap();
        let _locked = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&auth)
            .unwrap();
        for before in [None, Some(b"[broken".as_slice())] {
            if let Some(bytes) = before {
                fs::write(&config, bytes).unwrap();
            }
            assert!(switch(temp.path(), &store, "profile", "relay").is_err());
            assert_eq!(read_file(&config).unwrap().as_deref(), before);
            assert_eq!(fs::read(&auth).unwrap(), b"previous");
            assert!(store.pending_profile_ids().unwrap().is_empty());
        }
    }

    #[test]
    fn unsafe_primary_files_only_block_applying_drafts_until_fixed() {
        for name in ["auth.json", "config.toml"] {
            let (_temp, data, home, store) = image_switch_fixture(false, false);
            let path = home.join(name);
            let before = fs::read(&path).unwrap();
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            let view = save(
                &data,
                &store,
                ProviderConfigInput {
                    profile_id: "profile".into(),
                    provider_id: "new".into(),
                    api_key: Some("draft-key".into()),
                    base_url: Some("https://example.invalid".into()),
                    template: None,
                },
            )
            .unwrap();
            assert!(!view.can_switch);
            assert!(view.switch_blocked_reason.unwrap().contains(name));
            assert_eq!(reveal_key(&store, "profile", "new").unwrap(), "draft-key");
            assert!(switch(&data, &store, "profile", "new").is_err());
            assert!(path.is_dir());
            fs::remove_dir(&path).unwrap();
            fs::write(&path, before).unwrap();
            assert!(read(&data, &store, "profile", "new").unwrap().can_switch);
            switch(&data, &store, "profile", "new").unwrap();
        }
    }

    #[test]
    fn apply_rechecks_ids_after_draft_creation_and_normalizes_the_official_provider() {
        let (_temp, data, home, store) = image_switch_fixture(false, false);
        let config = home.join("config.toml");
        let modified =
            "model_provider = 'OpenAI'\n[model_providers.OpenAI]\n[model_providers.SECOND]\n";
        fs::write(&config, modified).unwrap();
        assert!(switch(&data, &store, "profile", "second")
            .unwrap_err()
            .to_string()
            .contains("大小写"));
        assert_eq!(fs::read_to_string(&config).unwrap(), modified);
        switch(&data, &store, "profile", "openai").unwrap();
        assert_eq!(
            main_values(&fs::read(config).unwrap())["model_provider"].as_str(),
            Some("openai")
        );
    }

    #[test]
    fn invalid_or_linked_rules_leave_the_original_intact_but_disable_the_server() {
        for linked in [false, true] {
            let (temp, data, home, store) = image_switch_fixture(true, false);
            let path = home.join("AGENTS.md");
            let broken = "<!-- ChatGPT账号工具:generate-image:start -->\nkeep this\n";
            if linked {
                fs::remove_file(&path).unwrap();
                let outside = temp.path().join("outside");
                fs::create_dir(&outside).unwrap();
                crate::link_test_directory(&outside, &path);
            } else {
                fs::write(&path, broken).unwrap();
            }
            let result = switch(&data, &store, "profile", "second").unwrap();
            assert_eq!(result.warning.as_deref(), Some(RULES_WARNING));
            if linked {
                assert!(crate::discovery::is_link_or_reparse(
                    &fs::symlink_metadata(&path).unwrap()
                ));
            } else {
                assert_eq!(fs::read_to_string(&path).unwrap(), broken);
            }
            assert!(!fs::read_to_string(home.join("config.toml"))
                .unwrap()
                .contains("generate_image"));
            assert!(store.pending_profile_ids().unwrap().is_empty());
            // No image registration remains: ordinary switching ignores AGENTS.md.
            assert!(switch(&data, &store, "profile", "openai")
                .unwrap()
                .warning
                .is_none());
        }
    }

    #[test]
    fn a_conflict_preserves_its_transaction_without_restricting_another_home() {
        let (temp, data, home, store) = image_switch_fixture(true, false);
        let transaction = staged_image_transaction(&data, &home, &store);
        let original = fs::read(home.join("config.toml")).unwrap();
        fs::write(home.join("config.toml"), "model_provider = 'external'").unwrap();
        let other = temp.path().join("second");
        fs::create_dir(&other).unwrap();
        store
            .insert_profile(&test_profile(&other, "other", "openai"))
            .unwrap();
        let issues = recover_all(&data, &store).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].profile_id, "profile");
        assert!(!read(&data, &store, "profile", "second").unwrap().can_switch);
        switch(&data, &store, "other", "openai").unwrap();
        assert!(store.has_pending_switch("profile").unwrap());
        assert!(Path::new(&transaction.config_backup_path).exists());
        assert_eq!(
            fs::read_to_string(home.join("config.toml")).unwrap(),
            "model_provider = 'external'"
        );
        fs::write(home.join("config.toml"), original).unwrap();
        retry_recovery(&data, &store, "profile").unwrap();
        assert!(!store.has_pending_switch("profile").unwrap());
        assert!(read(&data, &store, "profile", "second").unwrap().can_switch);
    }

    #[test]
    fn a_broken_snapshot_location_cannot_lose_a_login_or_block_another_backup() {
        let (temp, data, home, store) = image_switch_fixture(false, false);
        let other = temp.path().join("other");
        fs::create_dir(&other).unwrap();
        store
            .insert_profile(&test_profile(&other, "other", "openai"))
            .unwrap();
        let official = br#"{"tokens":{"access_token":"test-only"}}"#;
        for path in [&home, &other] {
            fs::write(path.join("auth.json"), official).unwrap();
        }
        let snapshot = snapshot_file(&data, &store.get_profile("profile").unwrap());
        fs::create_dir_all(&snapshot).unwrap();
        let issues = poll_official_snapshots(&data).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].profile_id, "profile");
        assert!(store.get_official_snapshot("other").unwrap().is_some());
        assert!(!read(&data, &store, "profile", "second").unwrap().can_switch);
        assert!(switch(&data, &store, "profile", "second").is_err());
        assert_eq!(fs::read(home.join("auth.json")).unwrap(), official);
        fs::remove_dir(&snapshot).unwrap();
        assert!(poll_official_snapshots(&data).unwrap().is_empty());
        fs::write(&snapshot, "damaged").unwrap();
        switch(&data, &store, "profile", "second").unwrap();
        assert_eq!(fs::read(&snapshot).unwrap(), official);
    }

    #[test]
    fn recovery_never_uses_another_profiles_home_or_backup_directory() {
        let (temp, data, home, store) = image_switch_fixture(true, false);
        let mut tx = staged_image_transaction(&data, &home, &store);
        let other = temp.path().join("other");
        fs::create_dir(&other).unwrap();
        let original = fs::read(home.join("config.toml")).unwrap();
        tx.codex_home = other.to_string_lossy().into_owned();
        store.delete_switch_transaction(&tx.id).unwrap();
        store.insert_switch_transaction(&tx).unwrap();
        assert!(retry_recovery(&data, &store, "profile")
            .unwrap_err()
            .to_string()
            .contains("不匹配"));
        assert!(store.has_pending_switch("profile").unwrap());
        tx.codex_home = home.to_string_lossy().into_owned();
        tx.config_backup_path = other.join("config.before").to_string_lossy().into_owned();
        store.delete_switch_transaction(&tx.id).unwrap();
        store.insert_switch_transaction(&tx).unwrap();
        assert!(retry_recovery(&data, &store, "profile")
            .unwrap_err()
            .to_string()
            .contains("不匹配"));
        assert!(store.has_pending_switch("profile").unwrap());
        assert_eq!(fs::read_dir(other).unwrap().count(), 0);
        assert_eq!(fs::read(home.join("config.toml")).unwrap(), original);
    }
}
