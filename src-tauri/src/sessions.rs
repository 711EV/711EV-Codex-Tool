//! Read-only, per-home rollout statistics. The cache never contains chat text.
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;
use serde_json::Value;

use crate::discovery::{check_profile_root, is_link_or_reparse};
use crate::models::{Profile, ProviderWorkspaceSnapshot};
use crate::profiles::provider_id;

const ROOTS: [&str; 2] = ["sessions", "archived_sessions"];

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStats {
    providers: HashMap<String, Counts>,
    warning: Option<String>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Counts {
    active_root_thread_count: Option<usize>,
    archived_thread_count: Option<usize>,
    internal_thread_count: Option<usize>,
    total_bytes: Option<u64>,
}

impl Counts {
    fn empty() -> Self {
        Self {
            active_root_thread_count: Some(0),
            archived_thread_count: Some(0),
            internal_thread_count: Some(0),
            total_bytes: Some(0),
        }
    }

    fn invalidate(&mut self, archived: bool, interactive: Option<bool>) {
        self.total_bytes = None;
        if archived {
            self.archived_thread_count = None;
        } else {
            if interactive != Some(false) {
                self.active_root_thread_count = None;
            }
            if interactive != Some(true) {
                self.internal_thread_count = None;
            }
        }
    }

    fn count(&mut self, record: &Record) {
        let count = if record.archived {
            &mut self.archived_thread_count
        } else if record.interactive {
            &mut self.active_root_thread_count
        } else {
            &mut self.internal_thread_count
        };
        if let Some(n) = count {
            *n += 1;
        }
        if let Some(bytes) = &mut self.total_bytes {
            *bytes += record.bytes;
        }
    }
}

#[derive(Clone)]
struct Record {
    id: String,
    provider: String,
    interactive: bool,
    archived: bool,
    modified: SystemTime,
    bytes: u64,
}

#[derive(Default)]
pub struct IncrementalSessionCache {
    records: HashMap<PathBuf, Record>,
    seen: [bool; 2],
}

#[derive(Default)]
struct Incomplete {
    provider: Option<String>,
    interactive: Option<bool>,
}

impl SessionStats {
    fn incomplete(&mut self, archived: bool, scope: Incomplete) {
        if let Some(id) = scope.provider {
            let Some(counts) = self.providers.get_mut(&id) else {
                return;
            };
            counts.invalidate(archived, scope.interactive);
        } else {
            for counts in self.providers.values_mut() {
                counts.invalidate(archived, scope.interactive);
            }
        }
        self.warning = Some("部分会话文件缺失、损坏或不可安全读取，相关统计暂不可用".into());
    }
}

pub fn statistics(
    profile: &Profile,
    workspace: ProviderWorkspaceSnapshot,
    cache: &mut IncrementalSessionCache,
) -> SessionStats {
    let mut stats = SessionStats {
        providers: workspace
            .provider_buckets
            .into_iter()
            .map(|b| (b.provider_id, Counts::empty()))
            .collect(),
        warning: None,
    };
    if let Err(reason) = scan(profile, cache, &mut stats) {
        cache.records.clear();
        for counts in stats.providers.values_mut() {
            counts.invalidate(false, None);
            counts.invalidate(true, None);
        }
        stats.warning = Some(reason);
    }
    stats
}

fn scan(
    profile: &Profile,
    cache: &mut IncrementalSessionCache,
    stats: &mut SessionStats,
) -> Result<(), String> {
    check_profile_root(profile)?;
    let home = profile.home_path();
    let mut next = HashMap::new();
    for (i, name) in ROOTS.iter().enumerate() {
        let root = home.join(name);
        let archived = i == 1;
        let failure = || format!("{name} 目录不安全或无法读取，会话统计暂不可用");
        match fs::symlink_metadata(&root) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && !cache.seen[i] => continue,
            Ok(meta) if meta.is_dir() && !is_link_or_reparse(&meta) => cache.seen[i] = true,
            _ => {
                cache.seen[i] = true;
                return Err(failure());
            }
        }
        let canonical = fs::canonicalize(&root).map_err(|_| failure())?;
        if canonical.parent() != Some(fs::canonicalize(&home).map_err(|_| failure())?.as_path()) {
            return Err(failure());
        }
        let mut pending = vec![root.clone()];
        while let Some(dir) = pending.pop() {
            let meta = fs::symlink_metadata(&dir).map_err(|_| failure())?;
            if !meta.is_dir()
                || is_link_or_reparse(&meta)
                || !fs::canonicalize(&dir)
                    .map_err(|_| failure())?
                    .starts_with(&canonical)
            {
                return Err(failure());
            }
            for entry in fs::read_dir(&dir).map_err(|_| failure())? {
                let path = entry.map_err(|_| failure())?.path();
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let rollout = name.starts_with("rollout-") && name.ends_with(".jsonl");
                let meta = match fs::symlink_metadata(&path) {
                    Ok(m) if !is_link_or_reparse(&m) => m,
                    _ => {
                        stats.incomplete(archived, Incomplete::default());
                        continue;
                    }
                };
                if rollout && !meta.is_file() {
                    stats.incomplete(archived, Incomplete::default());
                } else if meta.is_dir() {
                    pending.push(path);
                } else if rollout {
                    match read_record(&path, &canonical, archived, cache.records.get(&path)) {
                        Ok(record) => {
                            next.insert(path, record);
                        }
                        Err(scope) => stats.incomplete(archived, scope),
                    }
                }
            }
        }
    }
    // Choose the newest file, preferring active over archived on tied mtimes.
    let mut unique = HashMap::new();
    for (path, record) in &next {
        let candidate = (record.modified, !record.archived, path);
        let best = unique.entry(&record.id).or_insert(candidate);
        *best = (*best).max(candidate);
    }
    for (_, _, path) in unique.into_values() {
        let record = &next[path];
        if let Some(counts) = stats.providers.get_mut(&record.provider) {
            counts.count(record);
        }
    }
    cache.records = next;
    Ok(())
}

fn open_rollout(path: &Path, root: &Path) -> io::Result<File> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || is_link_or_reparse(&meta) || !fs::canonicalize(path)?.starts_with(root) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn read_record(
    path: &Path,
    root: &Path,
    archived: bool,
    cached: Option<&Record>,
) -> Result<Record, Incomplete> {
    let file = open_rollout(path, root).map_err(|_| Incomplete::default())?;
    let meta = file.metadata().map_err(|_| Incomplete::default())?;
    if !meta.is_file() || is_link_or_reparse(&meta) {
        return Err(Incomplete::default());
    }
    let modified = meta.modified().map_err(|_| Incomplete::default())?;
    let bytes = meta.len();
    if let Some(existing) =
        cached.filter(|r| r.modified == modified && r.bytes == bytes && r.archived == archived)
    {
        return Ok(existing.clone());
    }
    let mut incomplete = Incomplete::default();
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        // A damaged rollout can contain one unterminated line. Bound the
        // buffer so it cannot consume memory proportional to the whole chat.
        const MAX_LINE_BYTES: u64 = 16 * 1024 * 1024;
        let Ok(n) =
            std::io::Read::take(&mut reader, MAX_LINE_BYTES + 1).read_until(b'\n', &mut line)
        else {
            break;
        };
        if n == 0 || n as u64 > MAX_LINE_BYTES {
            break;
        }
        let json_line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&line);
        let Ok(value) = serde_json::from_slice::<Value>(json_line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("session_meta") {
            continue;
        }
        let payload = value.get("payload").unwrap_or(&value);
        let field = |key: &str| {
            payload
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        };
        let provider = field("model_provider").map(provider_id);
        let interactive = !field("thread_source").is_some_and(|v| !v.eq_ignore_ascii_case("user"))
            && field("source")
                .is_some_and(|s| s.eq_ignore_ascii_case("cli") || s.eq_ignore_ascii_case("vscode"));
        if let (Some(id), Some(provider)) = (field("id").or_else(|| field("session_id")), provider)
        {
            return Ok(Record {
                id: id.into(),
                provider: provider.into(),
                interactive,
                archived,
                modified,
                bytes,
            });
        }
        incomplete = Incomplete {
            provider: provider.map(str::to_owned),
            interactive: payload.get("source").map(|_| interactive),
        };
    }
    Err(incomplete)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{discovery, profiles, store::Store};
    use serde_json::json;
    use std::time::Duration;

    fn fixture() -> (tempfile::TempDir, Store, Profile, IncrementalSessionCache) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("codex");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("config.toml"), "model_provider = 'Relay'\n").unwrap();
        let profile = profiles::from_discovery(discovery::describe_home(home, "test"));
        let store = Store::open(temp.path()).unwrap();
        store.insert_profile(&profile).unwrap();
        (temp, store, profile, IncrementalSessionCache::default())
    }

    fn refresh(
        store: &Store,
        profile: &Profile,
        cache: &mut IncrementalSessionCache,
    ) -> SessionStats {
        statistics(profile, profiles::workspace(store, profile).unwrap(), cache)
    }

    fn rollout(home: &Path, name: &str, payload: Value, seconds: u64) -> u64 {
        let path = home.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = format!(
            "{{}}\n{}\n",
            json!({"type": "session_meta", "payload": payload})
        )
        .into_bytes();
        // Even a non-UTF8 body after the first metadata row should never be parsed.
        bytes.extend_from_slice(b"\xff private body");
        fs::write(&path, &bytes).unwrap();
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds))
            .unwrap();
        bytes.len() as u64
    }

    fn assert_unavailable(stats: &SessionStats) {
        assert!(stats.warning.is_some());
        assert_eq!(stats.providers.len(), 2);
        for c in stats.providers.values() {
            assert_eq!(
                (
                    c.active_root_thread_count,
                    c.archived_thread_count,
                    c.internal_thread_count,
                    c.total_bytes
                ),
                (None, None, None, None)
            );
        }
    }

    #[test]
    fn counts_by_id_and_class_without_index_or_history_cards_and_never_writes() {
        let (_temp, store, profile, mut cache) = fixture();
        let home = profile.home_path();
        fs::create_dir(home.join("session_index.jsonl")).unwrap();
        fs::write(home.join("sqlite"), [0xff]).unwrap();
        fs::create_dir(home.join(".codex-global-state.json")).unwrap();
        let a = "sessions/day/rollout-a.jsonl";
        let b = "sessions/day/rollout-b.jsonl";
        let c = "archived_sessions/rollout-c.jsonl";
        let d = "sessions/day/rollout-d.jsonl";
        let e = "archived_sessions/rollout-e.jsonl";
        let f = "sessions/day/rollout-f.jsonl";
        let g = "sessions/day/rollout-g.jsonl";
        let cli = json!({"id": "one", "model_provider": "Relay", "source": "cli"});
        let active = rollout(&home, a, cli.clone(), 2);
        let child = rollout(
            &home,
            b,
            json!({"id": "two", "model_provider": "Relay", "source": "cli", "thread_source": "subagent"}),
            1,
        );
        rollout(&home, c, cli, 2); // tied archive loses
        rollout(
            &home,
            d,
            json!({"id":"three","model_provider":"openai","source":"vscode"}),
            1,
        );
        let archived = rollout(
            &home,
            e,
            json!({"id":"three","model_provider":"Relay","source":{"subagent":{}}}),
            3,
        );
        let official = rollout(
            &home,
            f,
            json!({"id":"four","model_provider":"OpenAI","source":"vscode"}),
            4,
        );
        rollout(
            &home,
            g,
            json!({"id":"five","model_provider":"old","source":"cli"}),
            5,
        );
        fs::write(home.join("sessions/day/ignored.jsonl"), "bad").unwrap();
        let snapshot = || {
            let mut files = ["sessions/day", "archived_sessions"]
                .into_iter()
                .flat_map(|folder| fs::read_dir(home.join(folder)).unwrap())
                .map(|entry| {
                    let entry = entry.unwrap();
                    (
                        entry.path(),
                        entry.metadata().unwrap().modified().unwrap(),
                        fs::read(entry.path()).unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            files.sort();
            files
        };
        let before = snapshot();
        for _ in 0..2 {
            let stats = refresh(&store, &profile, &mut cache);
            assert!(stats.warning.is_none());
            assert_eq!(stats.providers.len(), 2);
            assert_eq!(
                stats.providers["Relay"],
                Counts {
                    active_root_thread_count: Some(1),
                    archived_thread_count: Some(1),
                    internal_thread_count: Some(1),
                    total_bytes: Some(active + child + archived)
                }
            );
            assert_eq!(
                stats.providers["openai"],
                Counts {
                    active_root_thread_count: Some(1),
                    total_bytes: Some(official),
                    ..Counts::empty()
                }
            );
            let wire = serde_json::to_string(&stats).unwrap();
            for value in ["rollout-", "old", "private body", "one", "three"] {
                assert!(!wire.contains(value));
            }
        }
        assert_eq!(before, snapshot());
        assert_eq!(cache.records.len(), 7);
        let new = rollout(
            &home,
            c,
            json!({"id":"one","model_provider":"Relay","source":"cli"}),
            10,
        );
        let stats = refresh(&store, &profile, &mut cache);
        assert_eq!(stats.providers["Relay"].archived_thread_count, Some(2));
        assert_eq!(stats.providers["Relay"].active_root_thread_count, Some(0));
        assert_eq!(
            stats.providers["Relay"].total_bytes,
            Some(new + child + archived)
        );
    }

    #[test]
    fn zeros_and_incomplete_metrics_recover_without_reusing_the_last_good_count() {
        let (_temp, store, profile, mut cache) = fixture();
        let home = profile.home_path();
        let empty = refresh(&store, &profile, &mut cache);
        assert!(empty.warning.is_none());
        assert!(empty.providers.values().all(|c| c == &Counts::empty()));
        let valid = json!({"id":"valid","source":"cli","model_provider":"Relay"});
        rollout(&home, "sessions/rollout-ok.jsonl", valid, 1);
        let bad = "sessions/rollout-bad.jsonl";
        rollout(
            &home,
            bad,
            json!({"id":"test","source":"cli","model_provider":"Relay"}),
            1,
        );
        assert_eq!(
            refresh(&store, &profile, &mut cache).providers["Relay"].active_root_thread_count,
            Some(2)
        );
        rollout(
            &home,
            bad,
            json!({"source":"cli","model_provider":"Relay"}),
            2,
        );
        let partial = refresh(&store, &profile, &mut cache);
        assert!(partial.warning.is_some());
        assert_eq!(
            partial.providers["Relay"],
            Counts {
                active_root_thread_count: None,
                total_bytes: None,
                ..Counts::empty()
            }
        );
        assert_eq!(partial.providers["openai"], Counts::empty());
        assert_eq!(cache.records.len(), 1);
        fs::write(home.join(bad), b"{broken").unwrap();
        for counts in refresh(&store, &profile, &mut cache).providers.values() {
            assert_eq!(
                counts,
                &Counts {
                    active_root_thread_count: None,
                    internal_thread_count: None,
                    total_bytes: None,
                    ..Counts::empty()
                }
            );
        }
        fs::remove_file(home.join(bad)).unwrap();
        let archived = "archived_sessions/rollout-broken.jsonl";
        rollout(&home, archived, json!({"id": "missing-provider"}), 1);
        let stats = refresh(&store, &profile, &mut cache);
        for counts in stats.providers.values() {
            assert_eq!(counts.archived_thread_count, None);
            assert_eq!(counts.internal_thread_count, Some(0));
            assert_eq!(counts.total_bytes, None);
        }
        assert_eq!(stats.providers["Relay"].active_root_thread_count, Some(1));
        fs::remove_file(home.join(archived)).unwrap();
        let stats = refresh(&store, &profile, &mut cache);
        assert!(stats.warning.is_none());
        assert_eq!(stats.providers["openai"], Counts::empty());
        assert_eq!(stats.providers["Relay"].archived_thread_count, Some(0));
        assert!(stats.providers["Relay"].total_bytes.is_some());
    }

    #[test]
    fn lost_root_is_not_an_empty_root_and_a_disappearing_file_cannot_hit_the_cache() {
        let (_temp, store, profile, mut cache) = fixture();
        let home = profile.home_path();
        let path = "sessions/rollout-short.jsonl";
        rollout(
            &home,
            path,
            json!({"id":"one","model_provider":"openai","source":"cli"}),
            1,
        );
        refresh(&store, &profile, &mut cache);
        let cached = cache.records.get(&home.join(path)).unwrap();
        fs::remove_file(home.join(path)).unwrap();
        assert!(read_record(
            &home.join(path),
            &home.join("sessions"),
            false,
            Some(cached)
        )
        .is_err());
        fs::remove_dir(home.join("sessions")).unwrap();
        assert_unavailable(&refresh(&store, &profile, &mut cache));
        assert!(cache.records.is_empty());
        fs::create_dir(home.join("sessions")).unwrap();
        assert_eq!(
            refresh(&store, &profile, &mut cache).providers["openai"],
            Counts::empty()
        );
    }

    #[test]
    fn nested_link_is_skipped_and_a_linked_root_disables_all_metrics() {
        let (temp, store, profile, mut cache) = fixture();
        let home = temp.path().join("codex");
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::create_dir(home.join("archived_sessions")).unwrap();
        let file = outside.join("rollout-outside.jsonl");
        fs::write(&file, b"outside").unwrap();
        crate::link_test_directory(&outside, &home.join("archived_sessions/nested"));
        let stats = refresh(&store, &profile, &mut cache);
        assert!(stats.warning.is_some());
        for counts in stats.providers.values() {
            assert_eq!(
                counts,
                &Counts {
                    archived_thread_count: None,
                    total_bytes: None,
                    ..Counts::empty()
                }
            );
        }
        crate::link_test_directory(&outside, &home.join("sessions"));
        assert_unavailable(&refresh(&store, &profile, &mut cache));
        assert!(cache.records.is_empty());
        assert_eq!(fs::read(file).unwrap(), b"outside");
    }
}
