//! Platform abstraction layer for SymStripe.
//! Provides cross-platform abstractions for filesystem operations,
//! VFS mounting, and OS-specific services.

#![allow(dead_code)]

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "windows")]
pub mod windows;

use std::path::{Path, PathBuf};

/// Configuration for mounting a Virtual Storage Pool.
#[derive(Clone, Default)]
pub struct PoolMountConfig {
    pub mount_point: String,
    pub members: Vec<String>,
    pub policy: i32,
    pub stripe_size_bytes: u64,
    pub custom_size_gb: u64,
    pub codec_idx: i32,
    pub tiered_storage: bool,
    pub ram_cache_mb: u32,
    pub l2_cache_path: Option<String>,
    pub logger: Option<crate::vfs::calibration::VfsLogCallback>,
}

impl std::fmt::Debug for PoolMountConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolMountConfig")
            .field("mount_point", &self.mount_point)
            .field("members", &self.members)
            .field("policy", &self.policy)
            .field("stripe_size_bytes", &self.stripe_size_bytes)
            .field("custom_size_gb", &self.custom_size_gb)
            .field("codec_idx", &self.codec_idx)
            .field("tiered_storage", &self.tiered_storage)
            .field("ram_cache_mb", &self.ram_cache_mb)
            .field("l2_cache_path", &self.l2_cache_path)
            .field("logger", &self.logger.as_ref().map(|_| "<logger_callback>"))
            .finish()
    }
}

/// Telemetry metrics sampled from a live pool session.
#[derive(Clone, Debug, Default)]
pub struct PoolSessionStats {
    pub member_labels: Vec<String>,
    pub cache_hit_rate: f64,
    pub saved_space_gb: f64,
    pub io_engine_name: String,
}

/// Trait for a mounted virtual pool session.
pub trait PoolSession: Send + Sync {
    fn sample_and_reset_io(&self) -> (Vec<u64>, Vec<u64>);
    fn get_stats(&self) -> PoolSessionStats;
    fn trigger_tiering(&self) -> Result<usize, String>;
    fn update_weights(&self, _weights: Vec<usize>) {}
    fn check_chunk_status(&self, _file_rel: &str, _part_index: u64) -> (bool, u32) {
        (false, 0)
    }
}

/// Trait for platform-specific filesystem operations.
pub trait PoolFilesystem: Send + Sync {
    fn mount_pool(&self, config: &PoolMountConfig) -> Result<Box<dyn PoolSession>, String>;
}

/// Hardware S.M.A.R.T. health record.
#[derive(Clone, Debug)]
pub struct SmartDiskInfo {
    pub name: String,
    pub media_type: String,
    pub health_status: String,
    pub is_healthy: bool,
}

/// DirectStorage BypassIO diagnosis status record.
#[derive(Clone, Debug, Default)]
pub struct BypassIoStatusInfo {
    pub is_supported: bool,
    pub reason: String,
}

/// Trait for platform-specific file, volume, and OS privilege operations.
pub trait PlatformFileOps: Send + Sync {
    fn test_symlink_privilege(&self) -> Result<(), (u32, bool)>;
    fn create_symlink(&self, target: &str, link: &str) -> Result<(), String>;
    fn is_run_as_admin(&self) -> bool;
    fn relaunch_as_admin(&self) -> Result<(), String>;
    fn get_disk_space(&self, path: &Path) -> Option<(u64, u64)>;
    fn get_free_disk_space_bytes(&self, path: &Path) -> Option<u64>;
    fn get_system_ram_mb(&self) -> u64;
    fn get_logical_volumes(&self) -> Vec<(String, f64, f64)>;
    fn query_smart_disks(&self) -> Vec<SmartDiskInfo>;
    fn set_auto_start(&self, enable: bool);
    fn get_volume_guid_path(&self, path: &Path) -> Option<PathBuf>;
    fn confirm(&self, title: &str, message: &str) -> bool;
    fn validate_directory(&self, path: &Path) -> crate::error::Result<()>;
    fn check_winfsp_service(&self) -> Result<(), String>;
    fn boost_process_priority(&self);
    fn copy_file_with_progress(
        &self,
        src: &Path,
        dst: &Path,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<u64, String>;
    fn get_optimal_queue_depth(&self, path: &Path) -> usize;

    // Platform abstraction extensions
    fn get_path_bus_type(&self, path: &Path) -> String;
    fn set_sparse_file(&self, path: &Path) -> bool;
    fn purge_standby_list_and_file_cache(&self) -> Result<(), String>;
    fn query_bypass_io(&self, path: &Path) -> BypassIoStatusInfo;
}

/// Trait for background Windows/OS service lifecycle operations.
pub trait WindowsService: Send + Sync {
    fn install_service(&self) -> Result<(), String>;
    fn uninstall_service(&self) -> Result<(), String>;
    fn run_service(&self) -> Result<(), String>;
}

pub fn pool_filesystem() -> Box<dyn PoolFilesystem> {
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WinFspPoolFs)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxPoolFs)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        panic!("Unsupported platform for SymStripe VFS");
    }
}

pub fn platform_file_ops() -> Box<dyn PlatformFileOps> {
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::Win32FileOps)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxFileOps)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        panic!("Unsupported platform for file operations");
    }
}

pub fn windows_service() -> Box<dyn WindowsService> {
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WinService)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxService)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        panic!("Unsupported platform for service operations");
    }
}
