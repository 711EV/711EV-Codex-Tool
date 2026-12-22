use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProfileKind {
    ChatGptAccount,
    CustomApi,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredProvider {
    pub id: String,
    pub source_file: String,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredConfigProfile {
    pub name: String,
    pub source_file: String,
    pub provider_id: Option<String>,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub kind: ProfileKind,
    pub codex_home: String,
    pub provider_id: String,
    pub app_path: Option<String>,
    pub discovery_source: String,
    pub discovery_state: String,
    pub last_seen_at: Option<String>,
    pub unavailable_reason: Option<String>,
    pub providers: Vec<DiscoveredProvider>,
    pub config_profiles: Vec<DiscoveredConfigProfile>,
    pub created_at: String,
    pub updated_at: String,
}

impl Profile {
    pub fn home_path(&self) -> PathBuf {
        PathBuf::from(&self.codex_home)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfigInput {
    pub profile_id: String,
    pub provider_id: String,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub template: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfigTemplate {
    pub id: String,
    pub fixed_provider_id: String,
    pub fixed_base_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfigView {
    pub profile_id: String,
    pub provider_id: String,
    pub base_url: Option<String>,
    pub env_key: Option<String>,
    pub requires_openai_auth: Option<bool>,
    pub experimental_bearer_token_present: bool,
    pub auth_json_api_key_present: bool,
    pub active_key_files_match_database: bool,
    pub config_file: String,
    pub auth_file: String,
    pub auth_kind: String,
    pub auth_storage: String,
    pub official_auth_snapshot_status: String,
    pub official_auth_captured_at: Option<String>,
    pub api_key_masked: Option<String>,
    pub managed_by_tool: bool,
    pub configured: bool,
    pub can_switch: bool,
    pub switch_blocked_reason: Option<String>,
    pub has_pending_changes: bool,
    pub config_fingerprint: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSwitchResult {
    pub profile_id: String,
    pub provider_id: String,
    pub config_file: String,
    pub auth_file: String,
    pub restarted: bool,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppState {
    pub data_dir: String,
    pub platform: String,
    pub profiles: Vec<Profile>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryReport {
    pub candidates_scanned: usize,
    pub discovered_count: usize,
    pub added_count: usize,
    pub refreshed_count: usize,
    pub removed_count: usize,
    pub unavailable_count: usize,
    pub profiles: Vec<Profile>,
    pub issues: Vec<ProfileIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileIssue {
    pub profile_id: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBucket {
    pub profile_id: String,
    pub provider_id: String,
    pub is_current: bool,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderWorkspaceSnapshot {
    pub provider_buckets: Vec<ProviderBucket>,
}
