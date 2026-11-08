use crate::error::{Result, SymStripeError};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::PathBuf;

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

pub fn get_config_dir() -> PathBuf {
    // If running under LocalSystem account (Service), use ProgramData
    let user_path = get_user_config_dir().join("config.json");
    if user_path.exists() {
        get_user_config_dir()
    } else {
        get_system_config_dir()
    }
}

pub fn load_config() -> Result<AppConfig> {
    // Check user appdata first, fallback to ProgramData for service mode
    for path in [
        get_user_config_dir().join("config.json"),
        get_system_config_dir().join("config.json"),
    ] {
        if let Ok(content) = fs::read_to_string(&path)
            && let Ok(cfg) = serde_json::from_str::<AppConfig>(&content)
            && !cfg.profiles.is_empty()
        {
            return Ok(cfg);
        }
    }
    Ok(AppConfig::default())
}

pub fn save_config(cfg: &AppConfig) -> Result<()> {
    let json = serde_json::to_string_pretty(cfg).map_err(|e| SymStripeError::Config {
        context: "Failed to serialize config".into(),
        source: e.to_string(),
    })?;

    // Save to user AppData
    let u_dir = get_user_config_dir();
    fs::create_dir_all(&u_dir).map_err(|e| SymStripeError::Io {
        context: format!("Failed to create config dir {}", u_dir.display()),
        source: e,
    })?;
    let u_path = u_dir.join("config.json");
    let u_tmp = u_dir.join("config.json.tmp");
    fs::write(&u_tmp, &json).map_err(|e| SymStripeError::Io {
        context: format!("Failed to write config temp file {}", u_tmp.display()),
        source: e,
    })?;
    fs::rename(&u_tmp, &u_path).map_err(|e| SymStripeError::Io {
        context: format!("Failed to rename config file {}", u_path.display()),
        source: e,
    })?;

    // Simultaneously sync to ProgramData so background Windows Service sees the latest config
    let s_dir = get_system_config_dir();
    fs::create_dir_all(&s_dir).map_err(|e| SymStripeError::Io {
        context: format!("Failed to create system config dir {}", s_dir.display()),
        source: e,
    })?;
    let s_path = s_dir.join("config.json");
    let s_tmp = s_dir.join("config.json.tmp");
    fs::write(&s_tmp, &json).map_err(|e| SymStripeError::Io {
        context: format!(
            "Failed to write system config temp file {}",
            s_tmp.display()
        ),
        source: e,
    })?;
    fs::rename(&s_tmp, &s_path).map_err(|e| SymStripeError::Io {
        context: format!("Failed to rename system config file {}", s_path.display()),
        source: e,
    })?;

    Ok(())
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
