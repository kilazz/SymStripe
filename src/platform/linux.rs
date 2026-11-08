//! Linux-specific implementation of platform abstractions.
//! Provides stubs and POSIX implementations for Unix platforms.

use crate::platform::{
    BypassIoStatusInfo, PlatformFileOps, PoolFilesystem, PoolMountConfig, PoolSession,
    PoolSessionStats, SmartDiskInfo, WindowsService,
};
use std::path::{Path, PathBuf};

pub struct LinuxPoolFs;

impl PoolFilesystem for LinuxPoolFs {
    fn mount_pool(&self, _config: &PoolMountConfig) -> Result<Box<dyn PoolSession>, String> {
        Err("Linux VFS mount not yet implemented. Use CLI mode.".into())
    }
}

pub struct LinuxPoolSession;

impl PoolSession for LinuxPoolSession {
    fn sample_and_reset_io(&self) -> (Vec<u64>, Vec<u64>) {
        (Vec::new(), Vec::new())
    }

    fn get_stats(&self) -> PoolSessionStats {
        PoolSessionStats::default()
    }

    fn trigger_tiering(&self) -> Result<usize, String> {
        Ok(0)
    }
}

pub struct LinuxFileOps;

impl PlatformFileOps for LinuxFileOps {
    fn test_symlink_privilege(&self) -> Result<(), (u32, bool)> {
        Ok(())
    }

    fn create_symlink(&self, target: &str, link: &str) -> Result<(), String> {
        std::os::unix::fs::symlink(target, link).map_err(|e| format!("Symlink failed: {e}"))
    }

    fn is_run_as_admin(&self) -> bool {
        std::env::var("USER").ok().as_deref() == Some("root")
    }

    fn relaunch_as_admin(&self) -> Result<(), String> {
        Err("Relaunch as admin is not supported on Linux".into())
    }

    fn get_disk_space(&self, path: &Path) -> Option<(u64, u64)> {
        std::fs::metadata(path).ok().map(|m| (m.len(), 0))
    }

    fn get_free_disk_space_bytes(&self, path: &Path) -> Option<u64> {
        self.get_disk_space(path).map(|(free, _)| free)
    }

    fn get_system_ram_mb(&self) -> u64 {
        16384
    }

    fn get_logical_volumes(&self) -> Vec<(String, f64, f64)> {
        vec![("/".to_string(), 0.0, 0.0)]
    }

    fn query_smart_disks(&self) -> Vec<SmartDiskInfo> {
        Vec::new()
    }

    fn set_auto_start(&self, _enable: bool) {}

    fn get_volume_guid_path(&self, path: &Path) -> Option<PathBuf> {
        Some(path.to_path_buf())
    }

    fn confirm(&self, _title: &str, _message: &str) -> bool {
        true
    }

    fn validate_directory(&self, path: &Path) -> crate::error::Result<()> {
        if !path.exists() {
            return Err(crate::error::SymStripeError::NotFound {
                path: path.to_path_buf(),
            });
        }
        if !path.is_dir() {
            return Err(crate::error::SymStripeError::Validation {
                context: format!("Path is not a directory: {}", path.display()),
            });
        }
        Ok(())
    }

    fn check_winfsp_service(&self) -> Result<(), String> {
        Err("WinFsp is not supported on Linux".into())
    }

    fn boost_process_priority(&self) {}

    fn copy_file_with_progress(
        &self,
        src: &Path,
        dst: &Path,
        _progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<u64, String> {
        std::fs::copy(src, dst).map_err(|e| e.to_string())
    }

    fn get_optimal_queue_depth(&self, _path: &Path) -> usize {
        32
    }

    fn get_path_bus_type(&self, _path: &Path) -> String {
        "POSIX".to_string()
    }

    fn set_sparse_file(&self, _path: &Path) -> bool {
        false
    }

    fn purge_standby_list_and_file_cache(&self) -> Result<(), String> {
        Ok(())
    }

    fn query_bypass_io(&self, _path: &Path) -> BypassIoStatusInfo {
        BypassIoStatusInfo {
            is_supported: false,
            reason: "BypassIO is unsupported on Linux.".to_string(),
        }
    }
}

pub struct LinuxService;

impl WindowsService for LinuxService {
    fn install_service(&self) -> Result<(), String> {
        Err("Windows Service manager not available on Linux".into())
    }

    fn uninstall_service(&self) -> Result<(), String> {
        Err("Windows Service manager not available on Linux".into())
    }

    fn run_service(&self) -> Result<(), String> {
        Err("Windows Service dispatcher not available on Linux".into())
    }
}
