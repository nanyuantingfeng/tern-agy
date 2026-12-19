use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const DEFAULT_MODEL_ID: &str = "gemini-4-hydrogen";
pub const DEFAULT_THINKING_ID: &str = "high";
pub const DEFAULT_MODE_ID: &str = "auto";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffMode {
    #[default]
    Auto,
    Unified,
    Split,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolDisplay {
    #[default]
    Compact,
    Expanded,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TranscriptDensity {
    #[default]
    Comfortable,
    Compact,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MotionPref {
    #[default]
    Auto,
    Full,
    Reduced,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueueDelivery {
    #[default]
    BatchAll,
    OneByOne,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPrefs {
    #[serde(default)]
    pub diff_mode: DiffMode,
    #[serde(default)]
    pub tool_display: ToolDisplay,
    #[serde(default)]
    pub thought_expanded: bool,
    #[serde(default = "default_true")]
    pub show_key_legend: bool,
    #[serde(default = "default_composer_lines")]
    pub composer_lines: u32,
    #[serde(default)]
    pub transcript_density: TranscriptDensity,
    #[serde(default = "default_true")]
    pub show_timestamps: bool,
    #[serde(default)]
    pub auto_preview_media: bool,
    #[serde(default = "default_true")]
    pub notify_on_turn_complete: bool,
    #[serde(default = "default_true")]
    pub remember_model: bool,
    #[serde(default = "default_true")]
    pub sandbox: bool,
    #[serde(default = "default_max_fps")]
    pub max_fps: u32,
    #[serde(default)]
    pub motion: MotionPref,
    #[serde(default)]
    pub queue_delivery: QueueDelivery,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_thinking: Option<String>,
}

const fn default_true() -> bool {
    true
}

const fn default_composer_lines() -> u32 {
    6
}

const fn default_max_fps() -> u32 {
    25
}

impl Default for UserPrefs {
    fn default() -> Self {
        Self {
            diff_mode: DiffMode::Auto,
            tool_display: ToolDisplay::Compact,
            thought_expanded: false,
            show_key_legend: true,
            composer_lines: 6,
            transcript_density: TranscriptDensity::Comfortable,
            show_timestamps: true,
            auto_preview_media: false,
            notify_on_turn_complete: true,
            remember_model: true,
            sandbox: true,
            max_fps: 25,
            motion: MotionPref::Auto,
            queue_delivery: QueueDelivery::BatchAll,
            last_model: None,
            last_thinking: None,
        }
    }
}

impl UserPrefs {
    pub fn normalized(mut self) -> Self {
        self.composer_lines = match self.composer_lines {
            4 | 10 => self.composer_lines,
            _ => 6,
        };
        self.max_fps = self.max_fps.clamp(5, 60);
        self.last_model = self
            .last_model
            .and_then(|s| {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_string())
            });
        self.last_thinking = self
            .last_thinking
            .and_then(|s| {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_string())
            });
        self
    }
}

pub fn default_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        let p = PathBuf::from(&xdg);
        if p.is_absolute() {
            return p.join("agyx");
        }
    }
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".local").join("state").join("agyx")
}

#[derive(Clone, Debug)]
pub struct PrefsStore {
    directory: PathBuf,
    file_path: PathBuf,
}

impl PrefsStore {
    pub fn new(state_dir: Option<PathBuf>) -> Self {
        let directory = state_dir.unwrap_or_else(default_state_dir);
        let file_path = directory.join("prefs.json");
        Self {
            directory,
            file_path,
        }
    }

    pub fn load(&self) -> UserPrefs {
        match fs::read(&self.file_path) {
            Ok(bytes) => {
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    return UserPrefs::default();
                };
                let text = text.strip_prefix('\u{feff}').unwrap_or(text);
                serde_json::from_str::<UserPrefs>(text)
                    .map(UserPrefs::normalized)
                    .unwrap_or_default()
            }
            Err(_) => UserPrefs::default(),
        }
    }

    pub fn save(&self, prefs: &UserPrefs) -> std::io::Result<UserPrefs> {
        let normalized = prefs.clone().normalized();
        fs::create_dir_all(&self.directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700));
        }
        let tmp_name = format!(
            "{}.{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let tmp_path = self.directory.join(tmp_name);
        let json = serde_json::to_string_pretty(&normalized).unwrap_or_else(|_| "{}".into());
        {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
        }
        if let Err(err) = fs::rename(&tmp_path, &self.file_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(normalized)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_and_normalizes_prefs() {
        let dir = tempfile::tempdir().unwrap();
        let store = PrefsStore::new(Some(dir.path().to_path_buf()));
        assert_eq!(store.load(), UserPrefs::default());

        let prefs = UserPrefs {
            diff_mode: DiffMode::Split,
            max_fps: 120,
            composer_lines: 7,
            sandbox: false,
            queue_delivery: QueueDelivery::OneByOne,
            last_model: Some("  gemini-4-neon  ".into()),
            ..UserPrefs::default()
        };
        let saved = store.save(&prefs).unwrap();
        assert_eq!(saved.max_fps, 60);
        assert_eq!(saved.composer_lines, 6);
        assert!(!saved.sandbox);
        assert_eq!(saved.queue_delivery, QueueDelivery::OneByOne);
        assert_eq!(saved.last_model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(store.load(), saved);
    }
}
