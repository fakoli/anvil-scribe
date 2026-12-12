//! Persistent, strictly non-secret local preferences for Anvil Scribe.
//!
//! Security and privacy invariants:
//! - Stores UI preferences, server connection URL, non-secret OS Keychain reference
//!   labels, per-profile default targets, and custom model target definitions ONLY.
//! - NEVER stores raw API keys/tokens, transcripts, memos, outputs, or audio bytes.
//! - `auto_connect_on_launch` defaults to `false` so fresh launches stay strictly offline.
//! - Every loaded `server_url` is re-validated via [`crate::scribe_client::validate_server_url`]
//!   and every loaded `credential_ref` / `server_auth_ref` is re-validated via
//!   [`crate::core::validate_credential_ref`]; invalid values are dropped cleanly.
//! - Atomic persistence: creates parent directory with `0700` on Unix, refuses symlinks
//!   (`symlink_metadata` + `O_NOFOLLOW`), caps reads at 128 KiB, writes to a `0600`
//!   sibling temp file, syncs to disk, and atomically renames over `settings.json`.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::{
    DEFAULT_SCALE_INDEX, DEFAULT_TARGET_ID, ModelProvider, ModelTarget, TEXT_SCALES,
    FREEFORM_PROFILE_ID, MAX_CUSTOM_PROFILES, builtin_targets, is_builtin_profile_id,
    is_profile_preference_id, is_valid_slug, validate_credential_ref,
};
use crate::scribe_client::validate_server_url;

/// Current persisted settings schema version.
pub const SETTINGS_SCHEMA_VERSION: u32 = 1;

/// Maximum accepted settings file size on read/write (128 KiB).
pub const MAX_SETTINGS_BYTES: usize = 128 * 1024;

/// Maximum number of persisted custom model targets.
const MAX_CUSTOM_TARGETS: usize = 64;

/// Maximum remembered profile-to-target selections. These are device-local UI preferences,
/// not memo content or model credentials.
const MAX_REMEMBERED_PROFILE_TARGETS: usize = MAX_CUSTOM_PROFILES + 8 + 1;

/// Content-free error taxonomy for settings persistence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsStoreError {
    MissingConfigDir,
    RefusedSymlink,
    TooLarge,
    IoError,
}

impl fmt::Display for SettingsStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::MissingConfigDir => "Could not resolve local settings directory.",
            Self::RefusedSymlink => "Refused to write settings to a symbolic link.",
            Self::TooLarge => "Settings payload exceeds the 128 KiB safety limit.",
            Self::IoError => "Unable to write local preferences to disk.",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for SettingsStoreError {}

/// Non-secret persisted representation of a custom model target.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedCustomTarget {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub model: String,
    pub endpoint_url: String,
    pub credential_ref: String,
}

impl From<&ModelTarget> for PersistedCustomTarget {
    fn from(target: &ModelTarget) -> Self {
        Self {
            id: target.id.clone(),
            label: target.label.clone(),
            detail: target.detail.clone(),
            model: target.model.clone(),
            endpoint_url: target.endpoint_url.clone(),
            credential_ref: target.credential_ref.clone(),
        }
    }
}

impl PersistedCustomTarget {
    pub fn into_model_target(self) -> ModelTarget {
        ModelTarget {
            id: self.id,
            label: self.label,
            detail: if self.detail.is_empty() {
                "Custom external model target".to_string()
            } else {
                self.detail
            },
            model: self.model,
            provider: ModelProvider::Custom,
            endpoint_url: self.endpoint_url,
            credential_ref: self.credential_ref,
            builtin: false,
        }
    }
}

/// Non-secret user preferences persisted locally in `settings.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedSettings {
    pub schema_version: u32,
    pub server_url: String,
    pub server_auth_ref: String,
    pub auto_connect_on_launch: bool,
    pub theme_mode: String,
    pub scale_index: usize,
    pub ruled_paper: bool,
    pub default_target_id: String,
    /// Older settings didn't distinguish an explicit choice from a server default.
    pub default_target_is_explicit: Option<bool>,
    pub builtin_default_targets: BTreeMap<String, String>,
    pub last_compose_profile_id: String,
    pub last_compose_target_ids: BTreeMap<String, String>,
    pub custom_targets: Vec<PersistedCustomTarget>,
}

impl Default for PersistedSettings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            server_url: String::new(),
            server_auth_ref: String::new(),
            auto_connect_on_launch: false,
            theme_mode: "dark".to_string(),
            scale_index: DEFAULT_SCALE_INDEX,
            ruled_paper: true,
            default_target_id: DEFAULT_TARGET_ID.to_string(),
            default_target_is_explicit: None,
            builtin_default_targets: BTreeMap::new(),
            last_compose_profile_id: FREEFORM_PROFILE_ID.to_string(),
            last_compose_target_ids: BTreeMap::new(),
            custom_targets: Vec::new(),
        }
    }
}

impl PersistedSettings {
    /// Re-validates and normalizes every field so invalid URLs, raw secrets,
    /// unknown built-in profile keys, or out-of-range indices are never accepted.
    pub fn sanitized(self) -> Self {
        let server_url = match validate_server_url(&self.server_url) {
            Ok(parsed) => parsed.as_str().trim_end_matches('/').to_string(),
            Err(_) => String::new(),
        };
        let auto_connect_on_launch = self.auto_connect_on_launch && !server_url.is_empty();
        let server_auth_ref = validate_credential_ref(&self.server_auth_ref).unwrap_or_default();
        let theme_mode = if self.theme_mode.trim().eq_ignore_ascii_case("light") {
            "light".to_string()
        } else {
            "dark".to_string()
        };
        let scale_index = self.scale_index.min(TEXT_SCALES.len().saturating_sub(1));

        let builtin_ids: HashSet<String> = builtin_targets().into_iter().map(|t| t.id).collect();
        let mut seen_custom_ids: HashSet<String> = HashSet::new();
        let mut custom_targets = Vec::new();
        for mut item in self.custom_targets.into_iter().take(MAX_CUSTOM_TARGETS) {
            item.id = item.id.trim().to_string();
            item.label = item.label.trim().to_string();
            item.model = item.model.trim().to_string();
            item.detail = item.detail.trim().to_string();
            if item.id.is_empty()
                || item.label.is_empty()
                || item.model.is_empty()
                || builtin_ids.contains(&item.id)
                || !seen_custom_ids.insert(item.id.clone())
            {
                continue;
            }
            item.endpoint_url = if item.endpoint_url.trim().is_empty() {
                String::new()
            } else {
                validate_server_url(&item.endpoint_url)
                    .map(|u| u.as_str().trim_end_matches('/').to_string())
                    .unwrap_or_default()
            };
            item.credential_ref =
                validate_credential_ref(&item.credential_ref).unwrap_or_default();
            custom_targets.push(item);
        }

        let builtin_default_targets: BTreeMap<String, String> = self
            .builtin_default_targets
            .into_iter()
            .filter_map(|(prof_id, target_id)| {
                let target_trimmed = target_id.trim().to_string();
                if is_builtin_profile_id(&prof_id) && !target_trimmed.is_empty() {
                    Some((prof_id, target_trimmed))
                } else {
                    None
                }
            })
            .collect();

        let default_target_id = {
            let trimmed = self.default_target_id.trim();
            if trimmed.is_empty() {
                DEFAULT_TARGET_ID.to_string()
            } else {
                trimmed.to_string()
            }
        };

        let last_compose_profile_id = {
            let trimmed = self.last_compose_profile_id.trim();
            if is_profile_preference_id(trimmed) {
                trimmed.to_string()
            } else {
                FREEFORM_PROFILE_ID.to_string()
            }
        };
        // A stale or oversized file must not evict the current choice just
        // because its profile sorts after older entries.
        let mut choices = self.last_compose_target_ids;
        let last_compose_target_ids = choices
            .remove_entry(&last_compose_profile_id)
            .into_iter()
            .chain(choices)
            .filter_map(|(profile_id, target_id)| {
                let profile_id = profile_id.trim().to_string();
                let target_id = target_id.trim().to_string();
                (is_profile_preference_id(&profile_id) && is_valid_slug(&target_id))
                    .then_some((profile_id, target_id))
            })
            .take(MAX_REMEMBERED_PROFILE_TARGETS)
            .collect();

        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            server_url,
            server_auth_ref,
            auto_connect_on_launch,
            theme_mode,
            scale_index,
            ruled_paper: self.ruled_paper,
            default_target_id,
            default_target_is_explicit: self.default_target_is_explicit,
            builtin_default_targets,
            last_compose_profile_id,
            last_compose_target_ids,
            custom_targets,
        }
    }
}

/// Resolves the OS-appropriate path to `settings.json`.
pub fn default_settings_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
        Some(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("com.fakoli.anvil-scribe")
                .join("settings.json"),
        )
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("anvil-scribe").join("settings.json"));
        }
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
        Some(
            PathBuf::from(home)
                .join(".config")
                .join("anvil-scribe")
                .join("settings.json"),
        )
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var_os("APPDATA").filter(|v| !v.is_empty())?;
        Some(PathBuf::from(appdata).join("anvil-scribe").join("settings.json"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
        Some(
            PathBuf::from(home)
                .join(".config")
                .join("anvil-scribe")
                .join("settings.json"),
        )
    }
}

/// Loads persisted preferences from the default OS path, falling back cleanly to defaults.
pub fn load_default() -> PersistedSettings {
    let Some(path) = default_settings_path() else {
        return PersistedSettings::default();
    };
    load_from_path(&path)
}

/// Saves preferences atomically to the default OS path.
pub fn save_default(settings: &PersistedSettings) -> Result<(), SettingsStoreError> {
    let path = default_settings_path().ok_or(SettingsStoreError::MissingConfigDir)?;
    save_to_path(&path, settings)
}

/// Loads and validates `PersistedSettings` from `path`, refusing symlinks and oversized files.
pub fn load_from_path(path: &Path) -> PersistedSettings {
    let Ok(lmeta) = fs::symlink_metadata(path) else {
        return PersistedSettings::default();
    };
    if !lmeta.file_type().is_file() || lmeta.len() > MAX_SETTINGS_BYTES as u64 {
        return PersistedSettings::default();
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }

    let Ok(file) = opts.open(path) else {
        return PersistedSettings::default();
    };
    let Ok(fmeta) = file.metadata() else {
        return PersistedSettings::default();
    };
    if !fmeta.file_type().is_file() || fmeta.len() > MAX_SETTINGS_BYTES as u64 {
        return PersistedSettings::default();
    }

    let mut bytes = Vec::with_capacity((fmeta.len() as usize).min(MAX_SETTINGS_BYTES));
    if file
        .take((MAX_SETTINGS_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > MAX_SETTINGS_BYTES
    {
        return PersistedSettings::default();
    }

    serde_json::from_slice::<PersistedSettings>(&bytes)
        .map(PersistedSettings::sanitized)
        .unwrap_or_default()
}

/// Sanitizes and atomically writes `PersistedSettings` to `path` (`0700` dir, `0600` file on Unix).
pub fn save_to_path(path: &Path, settings: &PersistedSettings) -> Result<(), SettingsStoreError> {
    let clean = settings.clone().sanitized();
    let encoded =
        serde_json::to_vec_pretty(&clean).map_err(|_| SettingsStoreError::IoError)?;
    if encoded.len().saturating_add(1) > MAX_SETTINGS_BYTES {
        return Err(SettingsStoreError::TooLarge);
    }

    let parent = path.parent().ok_or(SettingsStoreError::MissingConfigDir)?;
    fs::create_dir_all(parent).map_err(|_| SettingsStoreError::IoError)?;
    let parent_meta = fs::symlink_metadata(parent).map_err(|_| SettingsStoreError::IoError)?;
    if !parent_meta.file_type().is_dir() {
        return Err(SettingsStoreError::RefusedSymlink);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }

    if let Ok(lmeta) = fs::symlink_metadata(path) {
        if !lmeta.file_type().is_file() {
            return Err(SettingsStoreError::RefusedSymlink);
        }
    }

    let tmp_name = format!(".settings-{}.tmp", uuid::Uuid::new_v4().simple());
    let tmp_path = parent.join(tmp_name);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        opts.custom_flags(libc::O_NOFOLLOW);
    }

    let write_res: Result<(), SettingsStoreError> = (|| {
        let mut file = opts.open(&tmp_path).map_err(|_| SettingsStoreError::IoError)?;
        file.write_all(&encoded)
            .map_err(|_| SettingsStoreError::IoError)?;
        file.write_all(b"\n")
            .map_err(|_| SettingsStoreError::IoError)?;
        file.sync_all().map_err(|_| SettingsStoreError::IoError)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    // Re-check target is not a symlink immediately prior to rename.
    if let Ok(lmeta) = fs::symlink_metadata(path) {
        if !lmeta.file_type().is_file() {
            let _ = fs::remove_file(&tmp_path);
            return Err(SettingsStoreError::RefusedSymlink);
        }
    }

    #[cfg(windows)]
    {
        if path.exists() {
            let _ = fs::remove_file(path);
        }
    }

    if fs::rename(&tmp_path, path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return Err(SettingsStoreError::IoError);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "anvil-scribe-settings-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    #[test]
    fn round_trip_save_and_load_preserves_non_secret_preferences() {
        let dir = unique_test_dir("roundtrip");
        let path = dir.join("nested").join("settings.json");

        let mut builtin_map = BTreeMap::new();
        builtin_map.insert("email".to_string(), "primary".to_string());
        let mut remembered_targets = BTreeMap::new();
        remembered_targets.insert("tasks".to_string(), "secondary".to_string());
        let input = PersistedSettings {
            schema_version: SETTINGS_SCHEMA_VERSION,
            server_url: "https://scribe.example.test/".to_string(),
            server_auth_ref: "keychain:scribe-token".to_string(),
            auto_connect_on_launch: true,
            theme_mode: "light".to_string(),
            scale_index: 3,
            ruled_paper: false,
            default_target_id: "primary".to_string(),
            default_target_is_explicit: Some(true),
            builtin_default_targets: builtin_map,
            last_compose_profile_id: "tasks".to_string(),
            last_compose_target_ids: remembered_targets,
            custom_targets: vec![PersistedCustomTarget {
                id: "custom-ext".to_string(),
                label: "External Writer".to_string(),
                detail: "Drafting endpoint".to_string(),
                model: "example-model".to_string(),
                endpoint_url: "https://api.example.test/v1".to_string(),
                credential_ref: "keychain:ext-writer".to_string(),
            }],
        };

        save_to_path(&path, &input).expect("save settings");
        let loaded = load_from_path(&path);

        assert_eq!(loaded.schema_version, SETTINGS_SCHEMA_VERSION);
        assert_eq!(loaded.server_url, "https://scribe.example.test");
        assert_eq!(loaded.server_auth_ref, "keychain:scribe-token");
        assert!(loaded.auto_connect_on_launch);
        assert_eq!(loaded.theme_mode, "light");
        assert_eq!(loaded.scale_index, 3);
        assert!(!loaded.ruled_paper);
        assert_eq!(loaded.default_target_id, "primary");
        assert_eq!(loaded.default_target_is_explicit, Some(true));
        assert_eq!(loaded.last_compose_profile_id, "tasks");
        assert_eq!(
            loaded.last_compose_target_ids.get("tasks").map(String::as_str),
            Some("secondary")
        );
        assert_eq!(
            loaded.builtin_default_targets.get("email").map(String::as_str),
            Some("primary")
        );
        assert_eq!(loaded.custom_targets.len(), 1);
        assert_eq!(loaded.custom_targets[0].credential_ref, "keychain:ext-writer");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_and_corrupt_files_fall_back_to_safe_offline_defaults() {
        let dir = unique_test_dir("missing-corrupt");
        let missing = dir.join("does-not-exist.json");
        let def = load_from_path(&missing);
        assert_eq!(def, PersistedSettings::default());
        assert!(!def.auto_connect_on_launch);
        assert_eq!(def.theme_mode, "dark");
        assert!(def.ruled_paper);

        fs::create_dir_all(&dir).expect("create dir");
        let corrupt = dir.join("settings.json");
        fs::write(&corrupt, b"{not valid json!!!").expect("write corrupt");
        assert_eq!(load_from_path(&corrupt), PersistedSettings::default());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn selection_preferences_are_backward_compatible_and_accept_slug_hyphens() {
        let dir = unique_test_dir("selection-preferences");
        let old_path = dir.join("old.json");
        fs::create_dir_all(&dir).expect("create dir");
        fs::write(
            &old_path,
            br#"{"schema_version":1,"theme_mode":"light","default_target_id":"primary"}"#,
        )
        .expect("write old settings");
        let old = load_from_path(&old_path);
        assert_eq!(old.default_target_id, "primary");
        assert_eq!(old.default_target_is_explicit, None);
        assert_eq!(old.last_compose_profile_id, FREEFORM_PROFILE_ID);
        assert!(old.last_compose_target_ids.is_empty());

        let current_path = dir.join("current.json");
        fs::write(
            &current_path,
            br#"{
                "last_compose_profile_id":"technical-doc",
                "last_compose_target_ids":{
                    "technical-doc":"remote-target-1",
                    "custom-0123456789abcdef0123456789abcdef":"other"
                }
            }"#,
        )
        .expect("write current settings");
        let current = load_from_path(&current_path);
        assert_eq!(current.last_compose_profile_id, "technical-doc");
        assert_eq!(current.last_compose_target_ids.len(), 2);
        assert_eq!(
            current
                .last_compose_target_ids
                .get("technical-doc")
                .map(String::as_str),
            Some("remote-target-1")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_preferences_keep_the_last_selected_model() {
        let mut choices: BTreeMap<_, _> = (0..MAX_REMEMBERED_PROFILE_TARGETS)
            .map(|index| (format!("custom-{index}"), "other".to_string()))
            .collect();
        choices.insert("tasks".to_string(), "preferred".to_string());
        let settings = PersistedSettings {
            last_compose_profile_id: "tasks".to_string(),
            last_compose_target_ids: choices,
            ..PersistedSettings::default()
        }.sanitized();
        assert_eq!(settings.last_compose_target_ids.len(), MAX_REMEMBERED_PROFILE_TARGETS);
        assert_eq!(settings.last_compose_target_ids.get("tasks").map(String::as_str), Some("preferred"));
    }

    #[test]
    fn selection_preferences_keep_every_supported_profile_mapping() {
        let mut last_compose_target_ids = BTreeMap::new();
        for index in 0..MAX_CUSTOM_PROFILES {
            last_compose_target_ids.insert(
                format!("custom-{index:02}"),
                format!("target-{index:02}"),
            );
        }
        for profile in crate::core::builtin_profiles() {
            last_compose_target_ids.insert(profile.id, "primary".to_string());
        }
        last_compose_target_ids.insert(FREEFORM_PROFILE_ID.to_string(), "voice".to_string());

        let sanitized = PersistedSettings {
            last_compose_target_ids,
            ..PersistedSettings::default()
        }
        .sanitized();

        assert_eq!(sanitized.last_compose_target_ids.len(), MAX_REMEMBERED_PROFILE_TARGETS);
        assert_eq!(
            sanitized
                .last_compose_target_ids
                .get("custom-63")
                .map(String::as_str),
            Some("target-63")
        );
        assert_eq!(
            sanitized
                .last_compose_target_ids
                .get(FREEFORM_PROFILE_ID)
                .map(String::as_str),
            Some("voice")
        );
    }

    #[test]
    fn load_strips_raw_secrets_invalid_urls_and_clamps_bounds() {
        let dir = unique_test_dir("sanitize");
        fs::create_dir_all(&dir).expect("create dir");
        let path = dir.join("settings.json");

        let hostile_json = r#"{
            "schema_version": 99,
            "server_url": "http://remote.example.test:8787",
            "server_auth_ref": "sk-raw-secret-must-not-load",
            "auto_connect_on_launch": true,
            "theme_mode": "neon-green",
            "scale_index": 999,
            "ruled_paper": true,
            "default_target_id": "voice",
            "builtin_default_targets": {
                "email": "primary",
                "unknown_profile": "voice"
            },
            "custom_targets": [
                {
                    "id": "custom-1",
                    "label": "Custom",
                    "detail": "Note",
                    "model": "m1",
                    "endpoint_url": "http://user:pass@remote.example.test",
                    "credential_ref": "Bearer leaked-secret"
                }
            ]
        }"#;
        fs::write(&path, hostile_json).expect("write hostile json");

        let loaded = load_from_path(&path);
        assert_eq!(loaded.schema_version, SETTINGS_SCHEMA_VERSION);
        assert_eq!(loaded.server_url, "");
        assert_eq!(loaded.server_auth_ref, "");
        assert!(!loaded.auto_connect_on_launch);
        assert_eq!(loaded.theme_mode, "dark");
        assert_eq!(loaded.scale_index, TEXT_SCALES.len() - 1);
        assert!(loaded.builtin_default_targets.contains_key("email"));
        assert!(!loaded.builtin_default_targets.contains_key("unknown_profile"));
        assert_eq!(loaded.custom_targets.len(), 1);
        assert_eq!(loaded.custom_targets[0].endpoint_url, "");
        assert_eq!(loaded.custom_targets[0].credential_ref, "");

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn unix_enforces_0600_file_0700_dir_and_refuses_symlinks() {
        use std::os::unix::fs::PermissionsExt;

        let dir = unique_test_dir("unix-perms");
        let nested = dir.join("config-dir");
        let path = nested.join("settings.json");

        let prefs = PersistedSettings {
            theme_mode: "light".to_string(),
            ..PersistedSettings::default()
        };
        save_to_path(&path, &prefs).expect("save settings");

        let file_mode = fs::metadata(&path).expect("file meta").permissions().mode() & 0o777;
        let dir_mode = fs::metadata(&nested).expect("dir meta").permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);

        // Symlink at target path must be refused by both load_from_path and save_to_path.
        let symlink_path = dir.join("symlink-settings.json");
        std::os::unix::fs::symlink(&path, &symlink_path).expect("create symlink");
        assert_eq!(load_from_path(&symlink_path), PersistedSettings::default());
        assert_eq!(
            save_to_path(&symlink_path, &prefs),
            Err(SettingsStoreError::RefusedSymlink)
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
