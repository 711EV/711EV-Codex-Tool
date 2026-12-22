use std::collections::HashSet;
#[cfg(test)]
use std::fs;
use std::path::Path;

use chrono::Utc;
use uuid::Uuid;

use crate::discovery::DiscoveredInstance;
use crate::models::{Profile, ProviderBucket, ProviderWorkspaceSnapshot};
use crate::store::Store;

pub fn from_discovery(instance: DiscoveredInstance) -> Profile {
    let timestamp = Utc::now().to_rfc3339();
    Profile {
        id: Uuid::new_v4().to_string(),
        name: instance.name,
        kind: instance.kind,
        codex_home: instance.home.to_string_lossy().to_string(),
        provider_id: instance.provider_id,
        app_path: instance.app_path,
        discovery_source: instance.discovery_source,
        discovery_state: "active".into(),
        last_seen_at: Some(timestamp.clone()),
        unavailable_reason: None,
        providers: instance.providers,
        config_profiles: instance.config_profiles,
        created_at: timestamp.clone(),
        updated_at: timestamp,
    }
}

pub fn provider_id(id: &str) -> &str {
    if id.eq_ignore_ascii_case("openai") {
        "openai"
    } else {
        id
    }
}

/// Only configured or explicitly selected IDs belong in the workspace. A rollout
/// cannot create a provider, including when the configured list is empty.
pub fn workspace(store: &Store, profile: &Profile) -> Result<ProviderWorkspaceSnapshot, String> {
    let home = profile.home_path();
    crate::discovery::check_profile_root(profile)?;
    let disk = crate::discovery::describe_home(home.clone(), "当前配置");
    let configured = store
        .list_provider_ids(&profile.id)
        .map_err(String::from)?
        .into_iter()
        .map(|id| provider_id(&id).to_owned())
        .collect::<HashSet<_>>();
    let main_path = disk.home.join("config.toml");
    let safe_config = crate::discovery::check_file(&main_path).is_ok();
    let missing = safe_config && matches!(main_path.try_exists(), Ok(false));
    let current = if missing {
        provider_id(&profile.provider_id)
    } else {
        provider_id(&disk.provider_id)
    };
    let mut ids = configured.clone();
    ids.insert("openai".into());
    for entry in &disk.providers {
        if (entry.active || Path::new(&entry.source_file) == main_path)
            && !entry.id.trim().is_empty()
        {
            ids.insert(provider_id(&entry.id).to_string());
        }
    }
    let has_current = profile.discovery_state == "active"
        && safe_config
        && (missing || crate::discovery::read_toml(&main_path).is_some());
    let mut provider_buckets = ids
        .into_iter()
        .map(|id| ProviderBucket {
            profile_id: profile.id.clone(),
            is_current: has_current && current == id,
            configured: id == "openai" || configured.contains(&id),
            provider_id: id,
        })
        .collect::<Vec<_>>();
    provider_buckets.sort_by_cached_key(|b| {
        (
            b.provider_id != "openai",
            !b.is_current,
            b.provider_id.to_lowercase(),
            b.provider_id.clone(),
        )
    });
    Ok(ProviderWorkspaceSnapshot { provider_buckets })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_named_profile_controls_current_provider() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join("config.toml"),
            "model_provider = \"openai\"\nprofile = \"work\"\n[profiles.work]\nmodel_provider = \"inline\"\n",
        )
        .unwrap();
        fs::write(
            temp.path().join("work.config.toml"),
            "model_provider = \"relay\"\n",
        )
        .unwrap();
        assert_eq!(
            crate::discovery::describe_home(temp.path().to_owned(), "test").provider_id,
            "relay"
        );
    }
}
