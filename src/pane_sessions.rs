use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::prefs::default_state_dir;

const STORE_VERSION: u32 = 1;
const MAX_STORED_PANES: usize = 128;
const MAX_RECORD_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1000; // 30 days

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PaneSessionRecord {
    #[serde(default = "default_version")]
    pub version: u32,
    pub pane_id: String,
    pub session_id: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restore_args: Vec<String>,
    pub updated_at_ms: u64,
    pub clean_exit: bool,
}

const fn default_version() -> u32 {
    STORE_VERSION
}

/// Validates a Tern pane ID so it is safe to use as a filename stem.
pub fn sanitize_pane_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Reads the current Tern pane ID from `TERN_PANE`, if present and valid.
pub fn current_tern_pane_id() -> Option<String> {
    let raw = std::env::var("TERN_PANE").ok()?;
    sanitize_pane_id(&raw)
}

/// Compares two workspace paths after canonicalizing when possible.
pub fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Atomic per-pane store under `<state_dir>/pane-sessions/<pane_id>.json`.
///
/// Using one file per pane avoids read-modify-write races when Tern restores
/// multiple `agyx` panes concurrently after a daemon restart.
#[derive(Clone, Debug)]
pub struct PaneSessionStore {
    directory: PathBuf,
}

impl PaneSessionStore {
    pub fn new(state_dir: Option<PathBuf>) -> Self {
        let directory = state_dir
            .map(|d| d.join("pane-sessions"))
            .unwrap_or_else(|| default_state_dir().join("pane-sessions"));
        Self { directory }
    }

    fn path_for(&self, pane_id: &str) -> Option<PathBuf> {
        let safe = sanitize_pane_id(pane_id)?;
        Some(self.directory.join(format!("{safe}.json")))
    }

    pub fn get(&self, pane_id: &str) -> Option<PaneSessionRecord> {
        let path = self.path_for(pane_id)?;
        read_record(&path)
    }

    /// Finds the most recently updated unclean (`clean_exit == false`) record for `cwd`.
    /// Used as a fallback when a restored pane received a different `TERN_PANE` ID.
    pub fn find_latest_unclean_for_cwd(&self, cwd: &Path) -> Option<PaneSessionRecord> {
        let rd = fs::read_dir(&self.directory).ok()?;
        let mut best: Option<PaneSessionRecord> = None;
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(rec) = read_record(&path) else {
                continue;
            };
            if rec.clean_exit || rec.session_id.is_empty() {
                continue;
            }
            if !paths_match(Path::new(&rec.cwd), cwd) {
                continue;
            }
            let replace = match &best {
                None => true,
                Some(prev) => rec.updated_at_ms > prev.updated_at_ms,
            };
            if replace {
                best = Some(rec);
            }
        }
        best
    }

    pub fn record_active(
        &self,
        pane_id: &str,
        session_id: &str,
        cwd: &Path,
        restore_args: &[String],
        now_ms: u64,
    ) -> Result<(), String> {
        if session_id.is_empty() || session_id == "local" {
            return Ok(());
        }
        let Some(safe_pane) = sanitize_pane_id(pane_id) else {
            return Ok(());
        };
        let record = PaneSessionRecord {
            version: STORE_VERSION,
            pane_id: safe_pane.clone(),
            session_id: session_id.to_string(),
            cwd: cwd.display().to_string(),
            restore_args: restore_args.to_vec(),
            updated_at_ms: now_ms,
            clean_exit: false,
        };
        let path = self.directory.join(format!("{safe_pane}.json"));
        self.write_record(&path, &record)?;
        self.prune_stale(now_ms);
        Ok(())
    }

    pub fn mark_clean_exit(&self, pane_id: &str, now_ms: u64) -> Result<(), String> {
        let Some(path) = self.path_for(pane_id) else {
            return Ok(());
        };
        let Some(mut record) = read_record(&path) else {
            return Ok(());
        };
        record.clean_exit = true;
        record.updated_at_ms = now_ms;
        self.write_record(&path, &record)
    }

    pub fn remove_session(&self, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let Ok(rd) = fs::read_dir(&self.directory) else {
            return;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Some(rec) = read_record(&path)
                && rec.session_id == session_id
            {
                let _ = fs::remove_file(&path);
            }
        }
    }

    fn write_record(&self, path: &Path, record: &PaneSessionRecord) -> Result<(), String> {
        fs::create_dir_all(&self.directory).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700));
        }
        let tmp = self.directory.join(format!(
            "{}.{}.{}.tmp",
            record.pane_id,
            std::process::id(),
            record.updated_at_ms
        ));
        let json = serde_json::to_string_pretty(record).map_err(|e| e.to_string())?;
        {
            let mut opts = OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp).map_err(|e| e.to_string())?;
            f.write_all(json.as_bytes()).map_err(|e| e.to_string())?;
            f.write_all(b"\n").map_err(|e| e.to_string())?;
            let _ = f.sync_all();
        }
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            e.to_string()
        })
    }

    fn prune_stale(&self, now_ms: u64) {
        let Ok(rd) = fs::read_dir(&self.directory) else {
            return;
        };
        let mut records: Vec<(PathBuf, u64)> = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(rec) = read_record(&path) else {
                continue;
            };
            if now_ms.saturating_sub(rec.updated_at_ms) > MAX_RECORD_AGE_MS {
                let _ = fs::remove_file(&path);
                continue;
            }
            records.push((path, rec.updated_at_ms));
        }
        if records.len() > MAX_STORED_PANES {
            records.sort_by_key(|(_, ts)| *ts);
            let remove_count = records.len() - MAX_STORED_PANES;
            for (path, _) in records.into_iter().take(remove_count) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn read_record(path: &Path) -> Option<PaneSessionRecord> {
    let bytes = fs::read(path).ok()?;
    let rec: PaneSessionRecord = serde_json::from_slice(&bytes).ok()?;
    if rec.session_id.trim().is_empty() {
        return None;
    }
    Some(rec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_pane_session_and_clean_exit_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = PaneSessionStore::new(Some(dir.path().to_path_buf()));
        let cwd = dir.path();

        store
            .record_active(
                "2293512536211",
                "sess-abc",
                cwd,
                &["--model".into(), "gemini".into()],
                1_000,
            )
            .unwrap();
        let loaded = store.get("2293512536211").expect("stored record");
        assert_eq!(loaded.session_id, "sess-abc");
        assert_eq!(loaded.restore_args, vec!["--model", "gemini"]);
        assert!(!loaded.clean_exit);

        let fallback = store
            .find_latest_unclean_for_cwd(cwd)
            .expect("unclean fallback");
        assert_eq!(fallback.session_id, "sess-abc");

        store.mark_clean_exit("2293512536211", 2_000).unwrap();
        let after = store.get("2293512536211").expect("still readable");
        assert!(after.clean_exit);
        assert_eq!(after.session_id, "sess-abc");
        assert!(store.find_latest_unclean_for_cwd(cwd).is_none());

        store.remove_session("sess-abc");
        assert!(store.get("2293512536211").is_none());
    }

    #[test]
    fn rejects_unsafe_pane_ids_and_prunes_excess_records() {
        assert!(sanitize_pane_id("../escape").is_none());
        assert!(sanitize_pane_id("pane/1").is_none());
        assert!(sanitize_pane_id("").is_none());
        assert_eq!(sanitize_pane_id(" 12345 "), Some("12345".to_string()));

        let dir = tempfile::tempdir().unwrap();
        let store = PaneSessionStore::new(Some(dir.path().to_path_buf()));
        let base_ts = 1_000_000_000u64;
        for i in 0..(MAX_STORED_PANES + 10) {
            store
                .record_active(
                    &format!("pane-{i}"),
                    &format!("sess-{i}"),
                    dir.path(),
                    &[],
                    base_ts + i as u64,
                )
                .unwrap();
        }
        assert!(store.get("pane-0").is_none());
        assert!(store.get(&format!("pane-{}", MAX_STORED_PANES + 9)).is_some());
    }
}
