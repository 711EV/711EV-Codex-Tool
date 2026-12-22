use std::path::Path;

#[cfg(test)]
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};
use crate::models::{DiscoveredConfigProfile, DiscoveredProvider, Profile, ProfileKind};

#[derive(Debug, Clone)]
pub struct ProviderConfigRow {
    pub profile_id: String,
    pub provider_id: String,
    pub base_url: String,
    pub requires_openai_auth: bool,
    pub api_key: String,
    pub managed_by_tool: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct OfficialSnapshotRow {
    pub profile_id: String,
    pub snapshot_path: String,
    pub source_sha256: String,
    pub source_modified_at: Option<String>,
    pub captured_at: String,
}

#[derive(Debug, Clone)]
pub struct ProviderSwitchTransactionRow {
    pub id: String,
    pub profile_id: String,
    pub provider_id: String,
    pub codex_home: String,
    pub config_backup_path: String,
    pub config_existed: bool,
    pub auth_backup_path: String,
    pub auth_existed: bool,
    pub config_candidate_path: String,
    pub auth_candidate_path: String,
    pub auth_target_exists: bool,
    pub expected_config_sha256: String,
    pub expected_auth_sha256: Option<String>,
    pub agents_change: Option<AgentsFileChange>,
    pub phase: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentsFileChange {
    pub backup_path: String,
    pub candidate_path: String,
    pub original_sha256: Option<String>,
    pub expected_sha256: Option<String>,
}

pub struct Store {
    connection: Connection,
}

impl Store {
    pub fn open(data_dir: &Path) -> AppResult<Self> {
        let connection = Connection::open(data_dir.join("app.sqlite"))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        let store = Self { connection };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> AppResult<()> {
        self.connection.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS profiles (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                kind TEXT NOT NULL,
                codex_home TEXT NOT NULL UNIQUE,
                provider_id TEXT NOT NULL,
                app_path TEXT,
                discovery_source TEXT NOT NULL DEFAULT '已有实例',
                discovery_state TEXT NOT NULL DEFAULT 'active',
                last_seen_at TEXT,
                unavailable_reason TEXT,
                providers_json TEXT NOT NULL DEFAULT '[]',
                config_profiles_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS provider_thread_replicas (
                id TEXT PRIMARY KEY,
                profile_id TEXT NOT NULL,
                source_thread_id TEXT NOT NULL,
                source_provider_id TEXT NOT NULL,
                target_provider_id TEXT NOT NULL,
                replica_thread_id TEXT NOT NULL,
                source_sha256 TEXT NOT NULL,
                replica_sha256 TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                verified_at TEXT,
                deleted_at TEXT,
                UNIQUE(profile_id, source_thread_id, target_provider_id),
                UNIQUE(profile_id, replica_thread_id)
            );

            CREATE TABLE IF NOT EXISTS provider_configurations (
                profile_id TEXT NOT NULL,
                provider_id TEXT NOT NULL,
                base_url TEXT NOT NULL,
                requires_openai_auth INTEGER NOT NULL DEFAULT 1,
                api_key TEXT NOT NULL,
                managed_by_tool INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (profile_id, provider_id)
            );

            CREATE TABLE IF NOT EXISTS official_auth_snapshots (
                profile_id TEXT PRIMARY KEY,
                snapshot_path TEXT NOT NULL,
                source_sha256 TEXT NOT NULL,
                source_modified_at TEXT,
                captured_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS provider_switch_transactions (
                id TEXT PRIMARY KEY,
                profile_id TEXT NOT NULL,
                provider_id TEXT NOT NULL,
                codex_home TEXT NOT NULL,
                config_backup_path TEXT NOT NULL,
                config_existed INTEGER NOT NULL DEFAULT 1,
                auth_backup_path TEXT NOT NULL,
                auth_existed INTEGER NOT NULL,
                config_candidate_path TEXT NOT NULL DEFAULT '',
                auth_candidate_path TEXT NOT NULL DEFAULT '',
                auth_target_exists INTEGER NOT NULL DEFAULT 0,
                expected_config_sha256 TEXT NOT NULL DEFAULT '',
                expected_auth_sha256 TEXT,
                phase TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            DROP TABLE IF EXISTS sync_jobs;
            DROP TABLE IF EXISTS sync_baselines;
            DROP TABLE IF EXISTS provider_replication_jobs;
            "#,
        )?;
        self.remove_legacy_profile_mode()?;
        self.drop_column_if_present("provider_configurations", "display_name")?;
        self.drop_column_if_present("provider_configurations", "url_input_mode")?;
        self.drop_column_if_present("provider_configurations", "wire_api")?;
        self.add_column_if_missing(
            "profiles",
            "discovery_source",
            "TEXT NOT NULL DEFAULT '已有实例'",
        )?;
        self.add_column_if_missing(
            "profiles",
            "discovery_state",
            "TEXT NOT NULL DEFAULT 'active'",
        )?;
        self.add_column_if_missing("profiles", "last_seen_at", "TEXT")?;
        self.add_column_if_missing("profiles", "unavailable_reason", "TEXT")?;
        self.add_column_if_missing("official_auth_snapshots", "source_modified_at", "TEXT")?;
        self.add_column_if_missing(
            "provider_switch_transactions",
            "config_existed",
            "INTEGER NOT NULL DEFAULT 1",
        )?;
        self.add_column_if_missing(
            "provider_switch_transactions",
            "config_candidate_path",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.add_column_if_missing(
            "provider_switch_transactions",
            "auth_candidate_path",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.add_column_if_missing(
            "provider_switch_transactions",
            "auth_target_exists",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        self.add_column_if_missing(
            "provider_switch_transactions",
            "expected_config_sha256",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.add_column_if_missing(
            "provider_switch_transactions",
            "expected_auth_sha256",
            "TEXT",
        )?;
        self.add_column_if_missing("profiles", "providers_json", "TEXT NOT NULL DEFAULT '[]'")?;
        self.add_column_if_missing("provider_switch_transactions", "agents_change_json", "TEXT")?;
        self.add_column_if_missing(
            "profiles",
            "config_profiles_json",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        Ok(())
    }

    fn add_column_if_missing(&self, table: &str, column: &str, definition: &str) -> AppResult<()> {
        let mut statement = self
            .connection
            .prepare(&format!("PRAGMA table_info({table})"))?;
        let names = statement
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?;
        if !names.iter().any(|name| name == column) {
            self.connection.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
                [],
            )?;
        }
        Ok(())
    }

    fn drop_column_if_present(&self, table: &str, column: &str) -> AppResult<()> {
        let exists = {
            let mut statement = self
                .connection
                .prepare(&format!("PRAGMA table_info({table})"))?;
            let names = statement
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<Result<Vec<_>, _>>()?;
            names.iter().any(|name| name == column)
        };
        if exists {
            self.connection
                .execute(&format!("ALTER TABLE {table} DROP COLUMN {column}"), [])?;
        }
        Ok(())
    }

    fn remove_legacy_profile_mode(&self) -> AppResult<()> {
        let has_mode = {
            let mut statement = self.connection.prepare("PRAGMA table_info(profiles)")?;
            let names = statement
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<Result<Vec<_>, _>>()?;
            names.iter().any(|name| name == "mode")
        };
        if has_mode {
            self.connection
                .execute("DELETE FROM profiles WHERE mode = 'managed'", [])?;
            self.connection
                .execute("ALTER TABLE profiles DROP COLUMN mode", [])?;
        }
        Ok(())
    }

    pub fn list_profiles(&self) -> AppResult<Vec<Profile>> {
        let mut statement = self.connection.prepare(
            "SELECT id, name, kind, codex_home, provider_id, app_path,
                    discovery_source, discovery_state, last_seen_at, unavailable_reason,
                    providers_json, config_profiles_json, created_at, updated_at
             FROM profiles ORDER BY created_at ASC",
        )?;
        let rows = statement.query_map([], row_to_profile)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(AppError::from)
    }

    pub fn list_selectable_profiles(&self) -> AppResult<Vec<Profile>> {
        Ok(self
            .list_profiles()?
            .into_iter()
            .filter(|profile| matches!(profile.discovery_state.as_str(), "active" | "pending"))
            .collect())
    }

    pub fn list_active_profiles(&self) -> AppResult<Vec<Profile>> {
        let mut statement = self.connection.prepare(
            "SELECT id, name, kind, codex_home, provider_id, app_path,
                    discovery_source, discovery_state, last_seen_at, unavailable_reason,
                    providers_json, config_profiles_json, created_at, updated_at
             FROM profiles WHERE discovery_state = 'active' ORDER BY created_at ASC",
        )?;
        let rows = statement.query_map([], row_to_profile)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(AppError::from)
    }

    pub fn get_profile(&self, profile_id: &str) -> AppResult<Profile> {
        self.connection
            .query_row(
                "SELECT id, name, kind, codex_home, provider_id, app_path,
                        discovery_source, discovery_state, last_seen_at, unavailable_reason,
                        providers_json, config_profiles_json, created_at, updated_at
                 FROM profiles WHERE id = ?1",
                [profile_id],
                row_to_profile,
            )
            .map_err(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => {
                    AppError::Message(format!("profile not found: {profile_id}"))
                }
                other => AppError::Database(other),
            })
    }

    pub fn insert_profile(&self, profile: &Profile) -> AppResult<()> {
        self.connection.execute(
            "INSERT INTO profiles
             (id, name, kind, codex_home, provider_id, app_path, discovery_source,
              discovery_state, last_seen_at, unavailable_reason, providers_json,
              config_profiles_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                profile.id,
                profile.name,
                kind_text(&profile.kind),
                profile.codex_home,
                profile.provider_id,
                profile.app_path,
                profile.discovery_source,
                profile.discovery_state,
                profile.last_seen_at,
                profile.unavailable_reason,
                serde_json::to_string(&profile.providers)?,
                serde_json::to_string(&profile.config_profiles)?,
                profile.created_at,
                profile.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn refresh_discovered_profile(&self, profile: &Profile) -> AppResult<()> {
        self.connection.execute(
            "UPDATE profiles SET kind = ?2, provider_id = ?3,
             app_path = ?4, discovery_source = ?5,
             discovery_state = ?6, last_seen_at = ?7, unavailable_reason = ?8,
             providers_json = ?9, config_profiles_json = ?10, updated_at = ?11 WHERE id = ?1",
            params![
                profile.id,
                kind_text(&profile.kind),
                profile.provider_id,
                profile.app_path,
                profile.discovery_source,
                profile.discovery_state,
                profile.last_seen_at,
                profile.unavailable_reason,
                serde_json::to_string(&profile.providers)?,
                serde_json::to_string(&profile.config_profiles)?,
                profile.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn mark_profile_unavailable(
        &self,
        profile_id: &str,
        reason: &str,
        checked_at: &str,
    ) -> AppResult<()> {
        self.connection.execute(
            "UPDATE profiles SET discovery_state = 'unavailable',
             unavailable_reason = ?2, updated_at = ?3
             WHERE id = ?1",
            params![profile_id, reason, checked_at],
        )?;
        Ok(())
    }

    pub fn upsert_provider_config(&self, value: &ProviderConfigRow) -> AppResult<()> {
        self.connection.execute(
            "INSERT INTO provider_configurations
             (profile_id, provider_id, base_url, requires_openai_auth,
              api_key, managed_by_tool, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(profile_id, provider_id) DO UPDATE SET
              base_url = excluded.base_url,
              requires_openai_auth = excluded.requires_openai_auth,
              api_key = excluded.api_key,
              managed_by_tool = excluded.managed_by_tool,
              updated_at = excluded.updated_at",
            params![
                value.profile_id,
                value.provider_id,
                value.base_url,
                value.requires_openai_auth,
                value.api_key,
                value.managed_by_tool,
                value.created_at,
                value.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_provider_config(
        &self,
        profile_id: &str,
        provider_id: &str,
    ) -> AppResult<Option<ProviderConfigRow>> {
        let result = self.connection.query_row(
            "SELECT profile_id, provider_id, base_url, requires_openai_auth,
                    api_key, managed_by_tool, created_at, updated_at
             FROM provider_configurations WHERE profile_id = ?1 AND provider_id = ?2",
            params![profile_id, provider_id],
            row_to_provider_config,
        );
        match result {
            Ok(value) => Ok(Some(value)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(error) => Err(AppError::Database(error)),
        }
    }

    // A malformed URL or key affects just its detail request, never the list.
    pub fn list_provider_ids(&self, profile_id: &str) -> AppResult<Vec<String>> {
        let mut statement = self
            .connection
            .prepare("SELECT provider_id FROM provider_configurations WHERE profile_id = ?1")?;
        let rows = statement.query_map([profile_id], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn save_official_snapshot(&self, value: &OfficialSnapshotRow) -> AppResult<()> {
        self.connection.execute(
            "INSERT INTO official_auth_snapshots
             (profile_id, snapshot_path, source_sha256, source_modified_at, captured_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(profile_id) DO UPDATE SET
              snapshot_path = excluded.snapshot_path,
              source_sha256 = excluded.source_sha256,
              source_modified_at = excluded.source_modified_at,
              captured_at = excluded.captured_at",
            params![
                value.profile_id,
                value.snapshot_path,
                value.source_sha256,
                value.source_modified_at,
                value.captured_at
            ],
        )?;
        Ok(())
    }

    pub fn get_official_snapshot(
        &self,
        profile_id: &str,
    ) -> AppResult<Option<OfficialSnapshotRow>> {
        let result = self.connection.query_row(
            "SELECT profile_id, snapshot_path, source_sha256, source_modified_at, captured_at
             FROM official_auth_snapshots WHERE profile_id = ?1",
            [profile_id],
            |row| {
                Ok(OfficialSnapshotRow {
                    profile_id: row.get(0)?,
                    snapshot_path: row.get(1)?,
                    source_sha256: row.get(2)?,
                    source_modified_at: row.get(3)?,
                    captured_at: row.get(4)?,
                })
            },
        );
        match result {
            Ok(value) => Ok(Some(value)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(error) => Err(AppError::Database(error)),
        }
    }

    pub fn insert_switch_transaction(&self, value: &ProviderSwitchTransactionRow) -> AppResult<()> {
        self.connection.execute(
            "INSERT INTO provider_switch_transactions
             (id, profile_id, provider_id, codex_home, config_backup_path, auth_backup_path,
              auth_existed, config_existed, config_candidate_path, auth_candidate_path, auth_target_exists,
              expected_config_sha256, expected_auth_sha256, phase, created_at, agents_change_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                value.id,
                value.profile_id,
                value.provider_id,
                value.codex_home,
                value.config_backup_path,
                value.auth_backup_path,
                value.auth_existed,
                value.config_existed,
                value.config_candidate_path,
                value.auth_candidate_path,
                value.auth_target_exists,
                value.expected_config_sha256,
                value.expected_auth_sha256,
                value.phase,
                value.created_at,
                value.agents_change.as_ref().map(serde_json::to_string).transpose()?,
            ],
        )?;
        Ok(())
    }

    pub fn update_switch_transaction_phase(&self, id: &str, phase: &str) -> AppResult<()> {
        self.connection.execute(
            "UPDATE provider_switch_transactions SET phase = ?2 WHERE id = ?1",
            params![id, phase],
        )?;
        Ok(())
    }

    pub fn retry_without_rules(&self, id: &str) -> AppResult<()> {
        let count = self.connection.execute(
            "UPDATE provider_switch_transactions SET agents_change_json = NULL, phase = 'prepared'
             WHERE id = ?1 AND phase = 'auth_committed' AND agents_change_json IS NOT NULL",
            [id],
        )?;
        if count != 1 {
            return Err(AppError::Message("切换事务已变化，无法重试".into()));
        }
        Ok(())
    }

    pub fn pending_profile_ids(&self) -> AppResult<Vec<String>> {
        let mut statement = self.connection.prepare(
            "SELECT DISTINCT profile_id FROM provider_switch_transactions WHERE phase != 'complete'",
        )?;
        let rows = statement.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn has_pending_switch(&self, profile_id: &str) -> AppResult<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM provider_switch_transactions WHERE profile_id = ?1 AND phase != 'complete')",
            [profile_id], |row| row.get(0),
        )?)
    }

    pub fn pending_switches(
        &self,
        profile_id: &str,
    ) -> AppResult<Vec<ProviderSwitchTransactionRow>> {
        let mut statement = self.connection.prepare(
            "SELECT id, profile_id, provider_id, codex_home, config_backup_path,
                    auth_backup_path, auth_existed, config_existed, config_candidate_path, auth_candidate_path,
                    auth_target_exists, expected_config_sha256, expected_auth_sha256, phase,
                    created_at, agents_change_json
             FROM provider_switch_transactions WHERE phase != 'complete' AND profile_id = ?1 ORDER BY created_at",
        )?;
        let rows = statement.query_map([profile_id], |row| {
            Ok(ProviderSwitchTransactionRow {
                id: row.get(0)?,
                profile_id: row.get(1)?,
                provider_id: row.get(2)?,
                codex_home: row.get(3)?,
                config_backup_path: row.get(4)?,
                auth_backup_path: row.get(5)?,
                auth_existed: row.get::<_, i64>(6)? != 0,
                config_existed: row.get::<_, i64>(7)? != 0,
                config_candidate_path: row.get(8)?,
                auth_candidate_path: row.get(9)?,
                auth_target_exists: row.get::<_, i64>(10)? != 0,
                expected_config_sha256: row.get(11)?,
                expected_auth_sha256: row.get(12)?,
                phase: row.get(13)?,
                created_at: row.get(14)?,
                agents_change: row
                    .get::<_, Option<String>>(15)?
                    .map(|json| {
                        serde_json::from_str(&json).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                15,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })
                    })
                    .transpose()?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(AppError::from)
    }

    pub fn delete_switch_transaction(&self, id: &str) -> AppResult<()> {
        self.connection.execute(
            "DELETE FROM provider_switch_transactions WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }
}

fn row_to_profile(row: &rusqlite::Row<'_>) -> rusqlite::Result<Profile> {
    let kind: String = row.get(2)?;
    Ok(Profile {
        id: row.get(0)?,
        name: row.get(1)?,
        kind: match kind.as_str() {
            "custom_api" => ProfileKind::CustomApi,
            _ => ProfileKind::ChatGptAccount,
        },
        codex_home: row.get(3)?,
        provider_id: row.get(4)?,
        app_path: row.get(5)?,
        discovery_source: row.get(6)?,
        discovery_state: row.get(7)?,
        last_seen_at: row.get(8)?,
        unavailable_reason: row.get(9)?,
        providers: json_column::<DiscoveredProvider>(row, 10),
        config_profiles: json_column::<DiscoveredConfigProfile>(row, 11),
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

fn json_column<T: serde::de::DeserializeOwned>(row: &rusqlite::Row<'_>, index: usize) -> Vec<T> {
    row.get::<_, String>(index)
        .ok()
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default()
}

fn row_to_provider_config(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderConfigRow> {
    Ok(ProviderConfigRow {
        profile_id: row.get(0)?,
        provider_id: row.get(1)?,
        base_url: row.get(2)?,
        requires_openai_auth: row.get::<_, i64>(3)? != 0,
        api_key: row.get(4)?,
        managed_by_tool: row.get::<_, i64>(5)? != 0,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

fn kind_text(kind: &ProfileKind) -> &'static str {
    match kind {
        ProfileKind::ChatGptAccount => "chat_gpt_account",
        ProfileKind::CustomApi => "custom_api",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn migrates_existing_profile_database_without_losing_rows() {
        let temp = TempDir::new().unwrap();
        let database = temp.path().join("app.sqlite");
        let connection = Connection::open(&database).unwrap();
        connection
            .execute_batch(
                r#"
                CREATE TABLE profiles (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    mode TEXT NOT NULL,
                    codex_home TEXT NOT NULL UNIQUE,
                    provider_id TEXT NOT NULL,
                    app_path TEXT,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                INSERT INTO profiles VALUES (
                    'existing', 'Existing', 'chat_gpt_account', 'external',
                    'C:/codex', 'openai', NULL, 'created', 'updated'
                );
                INSERT INTO profiles VALUES (
                    'managed', 'Managed', 'custom_api', 'managed',
                    'C:/legacy-managed', 'relay', NULL, 'created', 'updated'
                );
                "#,
            )
            .unwrap();
        drop(connection);

        let store = Store::open(temp.path()).unwrap();
        let profiles = store.list_profiles().unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "existing");
        assert_eq!(profiles[0].discovery_source, "已有实例");
        assert!(profiles[0].providers.is_empty());
        let columns: Vec<String> = store
            .connection
            .prepare("PRAGMA table_info(profiles)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(!columns.iter().any(|column| column == "mode"));
    }

    #[test]
    fn removes_legacy_provider_metadata_columns_without_losing_config() {
        let temp = TempDir::new().unwrap();
        let database = temp.path().join("app.sqlite");
        let connection = Connection::open(&database).unwrap();
        connection
            .execute_batch(
                r#"
                CREATE TABLE provider_configurations (
                    profile_id TEXT NOT NULL,
                    provider_id TEXT NOT NULL,
                    display_name TEXT NOT NULL,
                    base_url TEXT NOT NULL,
                    url_input_mode TEXT NOT NULL,
                    wire_api TEXT NOT NULL DEFAULT 'responses',
                    requires_openai_auth INTEGER NOT NULL DEFAULT 1,
                    api_key TEXT NOT NULL,
                    managed_by_tool INTEGER NOT NULL DEFAULT 1,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY (profile_id, provider_id)
                );
                INSERT INTO provider_configurations
                    (profile_id, provider_id, display_name, base_url, url_input_mode,
                     wire_api, requires_openai_auth, api_key, managed_by_tool, created_at, updated_at)
                VALUES ('profile', 'relay', 'Old relay', 'https://relay.example/v1',
                        'responses_endpoint', 'responses', 1, 'sk-test', 1, 'created', 'updated');
                "#,
            )
            .unwrap();
        drop(connection);

        let store = Store::open(temp.path()).unwrap();
        let columns: Vec<String> = store
            .connection
            .prepare("PRAGMA table_info(provider_configurations)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(!columns.iter().any(|column| column == "display_name"));
        assert!(!columns.iter().any(|column| column == "url_input_mode"));
        assert!(!columns.iter().any(|column| column == "wire_api"));

        let saved = store
            .get_provider_config("profile", "relay")
            .unwrap()
            .unwrap();
        assert_eq!(saved.provider_id, "relay");
        assert_eq!(saved.base_url, "https://relay.example/v1");
        assert_eq!(saved.api_key, "sk-test");
    }

    #[test]
    fn removes_legacy_sync_and_job_tables() {
        let temp = TempDir::new().unwrap();
        let database = temp.path().join("app.sqlite");
        let connection = Connection::open(&database).unwrap();
        connection
            .execute_batch(
                r#"
                CREATE TABLE sync_jobs (id TEXT PRIMARY KEY);
                CREATE TABLE sync_baselines (thread_id TEXT PRIMARY KEY);
                CREATE TABLE provider_replication_jobs (id TEXT PRIMARY KEY);
                "#,
            )
            .unwrap();
        drop(connection);

        let store = Store::open(temp.path()).unwrap();
        let remaining: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name IN
                 ('sync_jobs', 'sync_baselines', 'provider_replication_jobs')",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(remaining, 0);
    }

    #[test]
    fn unavailable_profile_preserves_drafts_and_snapshot() {
        let temp = TempDir::new().unwrap();
        let store = Store::open(temp.path()).unwrap();
        let home = temp.path().join("codex");
        std::fs::create_dir_all(&home).unwrap();
        let timestamp = Utc::now().to_rfc3339();
        store
            .insert_profile(&Profile {
                id: "profile".into(),
                name: "Profile".into(),
                kind: ProfileKind::ChatGptAccount,
                codex_home: home.to_string_lossy().to_string(),
                provider_id: "openai".into(),
                app_path: None,
                discovery_source: "test".into(),
                discovery_state: "active".into(),
                last_seen_at: Some(timestamp.clone()),
                unavailable_reason: None,
                providers: Vec::new(),
                config_profiles: Vec::new(),
                created_at: timestamp.clone(),
                updated_at: timestamp.clone(),
            })
            .unwrap();
        store
            .upsert_provider_config(&ProviderConfigRow {
                profile_id: "profile".into(),
                provider_id: "relay".into(),
                base_url: "https://example.invalid/v1".into(),
                requires_openai_auth: true,
                api_key: "sk-test".into(),
                managed_by_tool: true,
                created_at: timestamp.clone(),
                updated_at: timestamp.clone(),
            })
            .unwrap();
        let snapshot_path = temp.path().join("auth-snapshots/hash/auth.json");
        std::fs::create_dir_all(snapshot_path.parent().unwrap()).unwrap();
        std::fs::write(&snapshot_path, b"snapshot").unwrap();
        store
            .save_official_snapshot(&OfficialSnapshotRow {
                profile_id: "profile".into(),
                snapshot_path: snapshot_path.to_string_lossy().to_string(),
                source_sha256: "hash".into(),
                source_modified_at: None,
                captured_at: Utc::now().to_rfc3339(),
            })
            .unwrap();

        store
            .mark_profile_unavailable("profile", "unavailable", &timestamp)
            .unwrap();
        assert!(store.list_selectable_profiles().unwrap().is_empty());
        assert!(store
            .get_provider_config("profile", "relay")
            .unwrap()
            .is_some());
        assert!(store.get_official_snapshot("profile").unwrap().is_some());
        assert!(snapshot_path.is_file());
    }

    #[test]
    fn workspace_and_stats_do_not_read_keys_or_modify_existing_replica_rows() {
        use crate::{discovery, profiles, provider_config, sessions};
        use std::fs;
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join("sessions")).unwrap();
        fs::write(home.join("sessions/rollout-only-history.jsonl"),
            r#"{"type":"session_meta","payload":{"id":"old","model_provider":"history","source":"cli"}}"#).unwrap();
        fs::write(home.join("config.toml"),
            "model_provider='Zed'\n[model_providers.OpenAI]\n[model_providers.apple]\n[model_providers.Zed]\n").unwrap();
        fs::write(home.join("unused.config.toml"), "model_provider='unused'").unwrap();
        let profile = profiles::from_discovery(discovery::describe_home(home, "test"));
        let store = Store::open(temp.path()).unwrap();
        store.insert_profile(&profile).unwrap();
        store.connection.execute(
            "INSERT INTO provider_thread_replicas VALUES ('legacy',?1,'old','history','openai','other','abc','def','active','created','checked',NULL)",
            [&profile.id]).unwrap();
        store.connection.execute(
            "INSERT INTO provider_configurations VALUES (?1,'Broken','https://example.invalid',1,x'FF',1,'time','time')",
            [&profile.id]).unwrap();
        store.connection.execute(
            "INSERT INTO provider_configurations VALUES (?1,'OPENAI','https://example.invalid',1,'test',1,'time','time')",
            [&profile.id]).unwrap();
        let before = store.connection.total_changes();
        let mut cache = sessions::IncrementalSessionCache::default();
        for _ in 0..2 {
            let workspace = profiles::workspace(&store, &profile).unwrap();
            let list: Vec<_> = workspace
                .provider_buckets
                .iter()
                .map(|b| (b.provider_id.as_str(), b.is_current, b.configured))
                .collect();
            assert_eq!(
                list,
                [
                    ("openai", false, true),
                    ("Zed", true, false),
                    ("apple", false, false),
                    ("Broken", false, true)
                ]
            );
            assert!(provider_config::read(temp.path(), &store, &profile.id, "Broken").is_err());
            assert!(provider_config::read(temp.path(), &store, &profile.id, "openai").is_ok());
            let stats = sessions::statistics(&profile, workspace, &mut cache);
            let json = serde_json::to_value(stats).unwrap();
            assert!(json["providers"].get("history").is_none());
            assert_eq!(json["providers"]["openai"]["activeRootThreadCount"], 0);
        }
        assert_eq!(store.connection.total_changes(), before);
        let count: i64 = store.connection.query_row(
            "SELECT count(*) FROM provider_thread_replicas WHERE id='legacy' AND status='active' AND verified_at='checked' AND deleted_at IS NULL",
            [], |row| row.get(0)).unwrap();
        assert_eq!(count, 1);
    }
}
