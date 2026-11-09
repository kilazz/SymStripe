//! Windows-specific implementation of platform abstractions.
//! Uses WinFsp for VFS and Win32 API for system operations.

#![allow(dead_code)]

use crate::platform::{
    BypassIoStatusInfo, PlatformFileOps, PoolFilesystem, PoolMountConfig, PoolSession,
    PoolSessionStats, SmartDiskInfo, WindowsService,
};
use crate::win32;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

pub struct WinFspPoolFs;

impl PoolFilesystem for WinFspPoolFs {
    fn mount_pool(&self, config: &PoolMountConfig) -> Result<Box<dyn PoolSession>, String> {
        let members: Vec<PathBuf> = config.members.iter().map(PathBuf::from).collect();
        crate::vfs::session::mount_storage_pool(
            &config.mount_point,
            &members,
            config.policy,
            config.stripe_size_bytes,
            config.custom_size_gb,
            config.codec_idx,
            config.tiered_storage,
            config.ram_cache_mb,
            config.l2_cache_path.clone(),
            config.logger.clone(),
        )
        .map(|session| Box::new(WinFspPoolSession(session)) as Box<dyn PoolSession>)
        .map_err(|e| format!("WinFsp mount error: {e}"))
    }
}

pub struct WinFspPoolSession(crate::vfs::session::VfsPoolSession);

unsafe impl Send for WinFspPoolSession {}
unsafe impl Sync for WinFspPoolSession {}

impl PoolSession for WinFspPoolSession {
    fn sample_and_reset_io(&self) -> (Vec<u64>, Vec<u64>) {
        self.0.sample_and_reset_io()
    }

    fn get_stats(&self) -> PoolSessionStats {
        let member_labels: Vec<String> = self
            .0
            .member_paths
            .iter()
            .enumerate()
            .map(|(i, p)| format!("Drive {} ({})", i + 1, p.to_string_lossy()))
            .collect();

        let hits = self.0.cache_hits.load(Ordering::Relaxed);
        let misses = self.0.cache_misses.load(Ordering::Relaxed);
        let total = hits + misses;
        let cache_hit_rate = if total > 0 {
            (hits as f64 / total as f64) * 100.0
        } else {
            0.0
        };

        let raw = self.0.raw_bytes.load(Ordering::Relaxed);
        let comp = self.0.compressed_bytes.load(Ordering::Relaxed);
        let saved_space_gb = raw.saturating_sub(comp) as f64 / 1_073_741_824.0;

        PoolSessionStats {
            member_labels,
            cache_hit_rate,
            saved_space_gb,
            io_engine_name: self.0.io_engine_name.clone(),
        }
    }

    fn trigger_tiering(&self) -> Result<usize, String> {
        self.0.trigger_tiering()
    }

    fn update_weights(&self, weights: Vec<usize>) {
        self.0.update_weights(weights);
    }

    fn check_chunk_status(&self, file_rel: &str, part_index: u64) -> (bool, u32) {
        self.0.check_chunk_status(file_rel, part_index)
    }
}

pub struct Win32FileOps;

impl PlatformFileOps for Win32FileOps {
    fn test_symlink_privilege(&self) -> Result<(), (u32, bool)> {
        crate::win32::test_symlink_privilege()
    }

    fn create_symlink(&self, target: &str, link: &str) -> Result<(), String> {
        let target_wide = crate::win32::to_wide_null(target);
        let link_wide = crate::win32::to_wide_null(link);
        let success =
            unsafe { win32::CreateSymbolicLinkW(link_wide.as_ptr(), target_wide.as_ptr(), 0x2) };
        if success != 0 {
            Ok(())
        } else {
            let err = unsafe { win32::GetLastError() };
            Err(format!("Symlink creation failed (Win32 code {err})"))
        }
    }

    fn is_run_as_admin(&self) -> bool {
        crate::win32::is_run_as_admin()
    }

    fn relaunch_as_admin(&self) -> Result<(), String> {
        crate::win32::relaunch_as_admin()
    }

    fn get_disk_space(&self, path: &Path) -> Option<(u64, u64)> {
        crate::win32::get_disk_space(path)
    }

    fn get_free_disk_space_bytes(&self, path: &Path) -> Option<u64> {
        crate::win32::get_free_disk_space_bytes(path)
    }

    fn get_system_ram_mb(&self) -> u64 {
        crate::win32::get_system_ram_mb()
    }

    fn get_logical_volumes(&self) -> Vec<(String, f64, f64)> {
        crate::win32::get_logical_volumes()
    }

    fn query_smart_disks(&self) -> Vec<SmartDiskInfo> {
        crate::win32::query_smart_disks()
            .into_iter()
            .map(|d| SmartDiskInfo {
                name: d.name,
                media_type: d.media_type,
                health_status: d.health_status,
                is_healthy: d.is_healthy,
            })
            .collect()
    }

    fn set_auto_start(&self, enable: bool) {
        crate::win32::set_auto_start(enable);
    }

    fn get_volume_guid_path(&self, path: &Path) -> Option<PathBuf> {
        crate::win32::get_volume_guid_path(path)
    }

    fn confirm(&self, title: &str, message: &str) -> bool {
        crate::win32::confirm(title, message)
    }

    fn validate_directory(&self, path: &Path) -> crate::error::Result<()> {
        crate::win32::validate_directory(path)
    }

    fn check_winfsp_service(&self) -> Result<(), String> {
        crate::win32::check_winfsp_service()
    }

    fn boost_process_priority(&self) {
        crate::win32::boost_process_priority();
    }

    fn copy_file_with_progress(
        &self,
        src: &Path,
        dst: &Path,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<u64, String> {
        crate::win32::copy_file_with_progress(src, dst, progress)
    }

    fn get_optimal_queue_depth(&self, path: &Path) -> usize {
        let bus_type = crate::win32::get_path_bus_type(path);
        match bus_type.as_str() {
            "NVMe" => 128,
            "SSD" | "SAS" => 32,
            "SATA" | "ATA" => 8,
            _ => 4,
        }
    }

    fn get_path_bus_type(&self, path: &Path) -> String {
        crate::win32::get_path_bus_type(path)
    }

    fn set_sparse_file(&self, path: &Path) -> bool {
        let bus = crate::win32::get_path_bus_type(path);
        if bus == "NVMe" || bus == "SSD" {
            crate::win32::set_sparse_file(path)
        } else {
            false
        }
    }

    fn purge_standby_list_and_file_cache(&self) -> Result<(), String> {
        crate::win32::purge_standby_list_and_file_cache()
    }

    fn query_bypass_io(&self, path: &Path) -> BypassIoStatusInfo {
        let status = crate::win32::query_bypass_io_support(path);
        BypassIoStatusInfo {
            is_supported: status.is_supported,
            reason: status.reason,
        }
    }
}

pub struct WinService;

impl WindowsService for WinService {
    fn install_service(&self) -> Result<(), String> {
        crate::service::install_service().map_err(|e| format!("Failed to install service: {e}"))
    }

    fn uninstall_service(&self) -> Result<(), String> {
        crate::service::uninstall_service().map_err(|e| format!("Failed to uninstall service: {e}"))
    }

    fn run_service(&self) -> Result<(), String> {
        crate::service::run_service().map_err(|e| format!("Service error: {e}"))
    }
}
