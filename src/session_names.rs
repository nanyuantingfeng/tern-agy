use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::prefs::default_state_dir;

pub fn normalize_session_name(name: &str) -> Result<String, String> {
    if name
        .chars()
        .any(|ch| ch.is_control() || ch == '\u{2028}' || ch == '\u{2029}')
    {
        return Err("Session names must be a single line without control characters".into());
    }
    let trimmed = name.trim();
    if trimmed.encode_utf16().count() > 160 {
        return Err("Session names must be at most 160 UTF-16 units".into());
    }
    Ok(trimmed.to_string())
}

#[derive(Clone, Debug)]
pub struct SessionNames {
    cwd: String,
    directory: PathBuf,
}

impl SessionNames {
    pub fn new(cwd: &Path, state_dir: Option<PathBuf>) -> Self {
        let directory = state_dir
            .map(|d| d.join("session-names"))
            .unwrap_or_else(|| default_state_dir().join("session-names"));
        Self {
            cwd: cwd.display().to_string(),
            directory,
        }
    }

    fn filename(&self, session_id: &str) -> PathBuf {
        let key = serde_json::to_string(&(&self.cwd, session_id)).unwrap_or_default();
        let mut hasher = Sha256::new();
        hasher.update(key.as_bytes());
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        self.directory.join(format!("{hex}.txt"))
    }

    pub fn get(&self, session_id: &str) -> Result<Option<String>, String> {
        let path = self.filename(session_id);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| "Stored session name is not valid UTF-8".to_string())?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let normalized = normalize_session_name(text)?;
        if normalized.is_empty() || normalized != text {
            return Err("Stored session name is empty or untrimmed".into());
        }
        Ok(Some(normalized))
    }

    pub fn get_many(&self, session_ids: &[String]) -> HashMap<String, Option<String>> {
        let mut out = HashMap::with_capacity(session_ids.len());
        if session_ids.is_empty() {
            return out;
        }
        let present: HashSet<String> = match fs::read_dir(&self.directory) {
            Ok(rd) => rd
                .filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect(),
            Err(_) => {
                for id in session_ids {
                    out.insert(id.clone(), None);
                }
                return out;
            }
        };
        for id in session_ids {
            let file = self.filename(id);
            let fname = file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if !present.contains(fname) {
                out.insert(id.clone(), None);
                continue;
            }
            out.insert(id.clone(), self.get(id).ok().flatten());
        }
        out
    }

    pub fn set(&self, session_id: &str, name: &str) -> Result<(), String> {
        let normalized = normalize_session_name(name)?;
        let path = self.filename(session_id);
        if normalized.is_empty() {
            match fs::remove_file(&path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e.to_string()),
            }
        }
        fs::create_dir_all(&self.directory).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700));
        }
        let tmp = self.directory.join(format!(
            "{}.{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp).map_err(|e| e.to_string())?;
            f.write_all(normalized.as_bytes())
                .map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
        }
        if let Err(e) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_and_clears_session_names_safely() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionNames::new(dir.path(), Some(dir.path().to_path_buf()));
        assert_eq!(store.get("s1").unwrap(), None);
        store.set("s1", "  Refactor UI  ").unwrap();
        assert_eq!(store.get("s1").unwrap().as_deref(), Some("Refactor UI"));
        let batch = store.get_many(&["s1".into(), "s2".into()]);
        assert_eq!(batch.get("s1").cloned().flatten().as_deref(), Some("Refactor UI"));
        assert_eq!(batch.get("s2").cloned().flatten(), None);
        store.set("s1", "   ").unwrap();
        assert_eq!(store.get("s1").unwrap(), None);
        assert!(store.set("s1", "bad\nline").is_err());
    }
}
