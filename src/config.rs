use crate::error::{Result, SymStripeError};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn default_true() -> bool {
    true
}
fn default_false() -> bool {
    false
}
fn default_zero() -> i32 {
    0
}
fn default_pool_policy() -> i32 {
    1 // 0 = JBOD, 1 = RAID-0 (Striped), 2 = RAID-1 (Mirror)
}
fn default_stripe_mb() -> u32 {
    64 // Optimal 64 MB default stripe size for HDDs and large container archives
}
fn default_mount_point() -> String {
    "Z:".to_string()
}
fn default_custom_size_gb() -> String {
    "0".to_string()
}
fn default_ram_cache_mb() -> u32 {
    2048 // 2048 MB default RAM cache budget for smooth asset streaming
}
fn default_l2_cache_path() -> String {
    r"C:\ProgramData\SymStripe\L2Cache".to_string()
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Profile {
    pub name: String,

    // Paradigm 1: In-Place Game Optimizer
    pub primary_path: String,
    pub secondary_targets: Vec<String>,
    pub min_size_mb: String,
    pub exclusions: String,
    pub media_extensions: String,
    #[serde(default = "default_true")]
    pub keep_backup: bool,
    #[serde(default = "default_false")]
    pub aggressive_media: bool,
    #[serde(default = "default_true")]
    pub ue5_safe_mode: bool,

    #[serde(default = "default_zero")]
    pub mode_idx: i32,

    // Paradigm 2: Virtual Storage Pool
    #[serde(default = "Vec::new")]
    pub pool_members: Vec<String>,
    #[serde(default = "default_pool_policy")]
    pub pool_policy: i32,
    #[serde(default = "default_stripe_mb")]
    pub pool_stripe_mb: u32,
    #[serde(default = "default_mount_point")]
    pub pool_mount_point: String,
    #[serde(default = "default_custom_size_gb")]
    pub pool_custom_size_gb: String,
    #[serde(default = "default_ram_cache_mb")]
    pub pool_ram_cache_mb: u32,

    // VFS Advanced Codec & Tiering Features
    #[serde(default = "default_zero")]
    pub pool_codec: i32,
    #[serde(default = "default_false")]
    pub tiered_storage: bool,
    #[serde(default = "default_l2_cache_path")]
    pub l2_cache_path: String,
    #[serde(default = "default_false")]
    pub l2_cache_enabled: bool,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            name: "Default Profile".to_string(),
            primary_path: String::new(),
            secondary_targets: Vec::new(),
            min_size_mb: "64".to_string(),
            exclusions: "exe, dll, pdb, utoc, sig".to_string(),
            media_extensions: "bik, bk2, mp4, fsb, pck, wem".to_string(),
            keep_backup: true,
            aggressive_media: false,
            ue5_safe_mode: true,
            mode_idx: 0,
            pool_members: Vec::new(),
            pool_policy: 1,
            pool_stripe_mb: 64,
            pool_mount_point: "Z:".to_string(),
            pool_custom_size_gb: "0".to_string(),
            pool_ram_cache_mb: 2048,
            pool_codec: 0,
            tiered_storage: false,
            l2_cache_path: default_l2_cache_path(),
            l2_cache_enabled: false,
        }
    }
}

pub fn get_user_config_dir() -> PathBuf {
    if let Some(appdata) = env::var_os("APPDATA") {
        PathBuf::from(appdata).join("SymStripe")
    } else {
        PathBuf::from(".")
    }
}

pub fn get_system_config_dir() -> PathBuf {
    if let Some(programdata) = env::var_os("ProgramData") {
        PathBuf::from(programdata).join("SymStripe")
    } else {
        PathBuf::from(r"C:\ProgramData\SymStripe")
    }
}

/// Canonical config directory: a single source of truth shared by both
/// the interactive GUI and the background service. `ProgramData` is the
/// shared location; `%APPDATA%` is legacy and read once for migration.
pub fn canonical_config_dir() -> PathBuf {
    if fs::create_dir_all(get_system_config_dir()).is_ok() {
        get_system_config_dir()
    } else {
        get_user_config_dir()
    }
}

fn atomic_write(dir: &Path, json: &str) -> Result<()> {
    fs::create_dir_all(dir).map_err(|e| SymStripeError::Io {
        context: format!("Failed to create config dir {}", dir.display()),
        source: e,
    })?;
    let path = dir.join("config.json");
    let tmp = dir.join("config.json.tmp");
    fs::write(&tmp, json).map_err(|e| SymStripeError::Io {
        context: format!("Failed to write config temp file {}", tmp.display()),
        source: e,
    })?;
    fs::rename(&tmp, &path).map_err(|e| SymStripeError::Io {
        context: format!("Failed to rename config file {}", path.display()),
        source: e,
    })?;
    Ok(())
}

pub fn get_config_dir() -> PathBuf {
    canonical_config_dir()
}

pub fn load_config() -> Result<AppConfig> {
    // 1) Canonical (ProgramData) location.
    let canonical_path = get_system_config_dir().join("config.json");
    if let Ok(content) = fs::read_to_string(&canonical_path)
        && let Ok(cfg) = serde_json::from_str::<AppConfig>(&content)
        && !cfg.profiles.is_empty()
    {
        return Ok(cfg);
    }

    // 2) Legacy AppData location: migrate to canonical and return.
    let legacy_path = get_user_config_dir().join("config.json");
    if let Ok(content) = fs::read_to_string(&legacy_path)
        && let Ok(cfg) = serde_json::from_str::<AppConfig>(&content)
        && !cfg.profiles.is_empty()
    {
        let _ = save_config(&cfg);
        return Ok(cfg);
    }

    Ok(AppConfig::default())
}

pub fn save_config(cfg: &AppConfig) -> Result<()> {
    let json = serde_json::to_string_pretty(cfg).map_err(|e| SymStripeError::Config {
        context: "Failed to serialize config".into(),
        source: e.to_string(),
    })?;

    // Single canonical store. If ProgramData is not writable (e.g. a
    // non-admin user on a locked-down machine) fall back to AppData
    // instead of silently keeping two divergent copies.
    if atomic_write(&get_system_config_dir(), &json).is_ok() {
        return Ok(());
    }
    let _ = fs::remove_file(get_system_config_dir().join("config.json.tmp"));
    atomic_write(&get_user_config_dir(), &json)
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AppConfig {
    pub active_profile_index: usize,
    #[serde(default = "default_false")]
    pub auto_start: bool,
    pub profiles: Vec<Profile>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            active_profile_index: 0,
            auto_start: false,
            profiles: vec![Profile::default()],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config_serializes() {
        let cfg = AppConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let deserialized: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(cfg.active_profile_index, deserialized.active_profile_index);
        assert_eq!(cfg.profiles.len(), deserialized.profiles.len());
    }

    #[test]
    fn test_save_and_load_config_roundtrip() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.json");

        let mut cfg = AppConfig::default();
        cfg.profiles[0].name = "Test Profile".to_string();
        cfg.profiles[0].primary_path = "C:\\Games".to_string();
        cfg.auto_start = true;

        // Write directly to test path
        let json = serde_json::to_string_pretty(&cfg).unwrap();
        std::fs::write(&config_path, &json).unwrap();

        let loaded: AppConfig =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        assert_eq!(loaded.profiles[0].name, "Test Profile");
        assert_eq!(loaded.auto_start, true);
    }
}
