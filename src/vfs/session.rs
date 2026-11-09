use super::calibration::{VfsLogCallback, auto_calibrate_drive_weights};
use super::fs::SymStripePoolFs;
use crate::win32::{check_winfsp_available, preload_winfsp_dll, winfsp_error_description};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use winfsp::host::{FileSystemHost, VolumeParams};

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHChangeNotify(wEventId: i32, uFlags: u32, dwItem1: *const u16, dwItem2: *const u16);
}

const SHCNE_DRIVEADD: i32 = 0x00000100;
const SHCNE_DRIVEREMOVED: i32 = 0x00000080;
const SHCNF_PATHW: u32 = 0x0005;

fn notify_shell_drive_change(mount_target: &str, added: bool) {
    let clean = mount_target.trim_start_matches(r"\\.\");
    if clean.len() >= 2 && clean.chars().nth(1) == Some(':') {
        let root = format!("{}\\", &clean[..2]);
        let mut wide: Vec<u16> = OsStr::new(&root).encode_wide().collect();
        wide.push(0);
        let event = if added {
            SHCNE_DRIVEADD
        } else {
            SHCNE_DRIVEREMOVED
        };
        unsafe {
            SHChangeNotify(event, SHCNF_PATHW, wide.as_ptr(), std::ptr::null());
        }
    }
}

pub struct VfsPoolSession {
    _host: FileSystemHost<SymStripePoolFs>,
    pub io_bytes: Arc<Vec<AtomicU64>>,
    pub member_paths: Vec<PathBuf>,
    pub io_max_latency_ms: Arc<Vec<AtomicU64>>,
    pub cache_hits: Arc<AtomicU64>,
    pub cache_misses: Arc<AtomicU64>,
    pub raw_bytes: Arc<AtomicU64>,
    pub compressed_bytes: Arc<AtomicU64>,
    pub mount_point: String,
    pub io_engine_name: String,
    stop_flusher: Arc<AtomicBool>,
    flusher_handle: Option<std::thread::JoinHandle<()>>,
    pub fs_ref: SymStripePoolFs,
}

unsafe impl Send for VfsPoolSession {}
unsafe impl Sync for VfsPoolSession {}

impl VfsPoolSession {
    pub fn sample_and_reset_io(&self) -> (Vec<u64>, Vec<u64>) {
        let bytes = self
            .io_bytes
            .iter()
            .map(|c| c.swap(0, Ordering::Relaxed))
            .collect();
        let lats = self
            .io_max_latency_ms
            .iter()
            .map(|c| c.swap(0, Ordering::Relaxed))
            .collect();
        (bytes, lats)
    }

    pub fn trigger_tiering(&self) -> Result<usize, String> {
        if self.fs_ref.l2_cache_path.is_none() {
            return Err("L2 SSD Cache is not configured for this pool.".into());
        }
        let count = self.fs_ref.tiering_worker.run_scan_now(&self.fs_ref);
        Ok(count)
    }

    pub fn update_weights(&self, weights: Vec<usize>) {
        self.fs_ref.update_dynamic_weights(weights);
    }

    pub fn check_chunk_status(&self, file_rel: &str, part_index: u64) -> (bool, u32) {
        let file_id = crate::vfs::node::hash_path_id(file_rel);
        let key = crate::vfs::node::PartKey {
            file_id,
            part_index,
        };
        let is_cached = self.fs_ref.global_cache.lookup(&key).is_some();
        let heat = self.fs_ref.meta_db.get_heat(file_id, part_index);
        (is_cached, heat)
    }
}

impl Drop for VfsPoolSession {
    fn drop(&mut self) {
        self.stop_flusher.store(true, Ordering::Relaxed);
        if let Some(h) = self.flusher_handle.take() {
            let _ = h.join();
        }
        // Drain and wait for all in-flight asynchronous replication writes to complete
        self.fs_ref.replication_worker.stop();
        self.fs_ref.flush_all_dirty_nodes();
        self.fs_ref.meta_db.flush_sync();
        notify_shell_drive_change(&self.mount_point, false);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn mount_storage_pool(
    mount_target: &str,
    members: &[PathBuf],
    policy: i32,
    stripe_size_bytes: u64,
    custom_size_gb: u64,
    codec_idx: i32,
    tiered_storage: bool,
    ram_cache_mb: u32,
    l2_cache_path: Option<String>,
    logger: Option<VfsLogCallback>,
) -> Result<VfsPoolSession, String> {
    if members.is_empty() {
        return Err("Cannot mount pool: no storage members specified.".into());
    }

    check_winfsp_available()?;
    let _ = preload_winfsp_dll();

    let _init = winfsp::winfsp_init().map_err(|e| match &e {
        winfsp::FspError::WIN32(code) => {
            format!(
                "WinFsp init failed: {} (code {code})",
                winfsp_error_description(*code)
            )
        }
        winfsp::FspError::NTSTATUS(code) => {
            format!(
                "WinFsp init failed: NTSTATUS 0x{code:08X} ({})",
                winfsp_error_description((*code).unsigned_abs())
            )
        }
        _ => format!("WinFsp init failed: {e}"),
    })?;

    let drive_weights = if policy == 1 && members.len() > 1 {
        Some(auto_calibrate_drive_weights(members, &logger))
    } else {
        None
    };

    let pool_fs = SymStripePoolFs::new(
        members.to_vec(),
        policy,
        stripe_size_bytes,
        custom_size_gb,
        codec_idx,
        tiered_storage,
        ram_cache_mb,
        drive_weights,
        l2_cache_path.map(PathBuf::from),
        logger,
    );

    let io_engine_name = pool_fs.io_engine.backend_name().to_string();
    let io_bytes = pool_fs.io_bytes.clone();
    let io_max_latency_ms = pool_fs.io_max_latency_ms.clone();
    let cache_hits = pool_fs.cache_hits.clone();
    let cache_misses = pool_fs.cache_misses.clone();
    let raw_bytes = pool_fs.raw_bytes_written.clone();
    let compressed_bytes = pool_fs.compressed_bytes_written.clone();

    let mut vp = VolumeParams::new();
    vp.filesystem_name("NTFS");
    vp.volume_serial_number(0x594D5354);
    vp.case_preserved_names(true);
    vp.case_sensitive_search(false);
    vp.unicode_on_disk(true);
    vp.flush_and_purge_on_cleanup(true);

    vp.file_info_timeout(1000);
    vp.dir_info_timeout(1000);
    vp.volume_info_timeout(1000);
    vp.post_cleanup_when_modified_only(true);

    let mut host =
        FileSystemHost::new(vp, pool_fs.clone()).map_err(|e| format!("Host error: {:?}", e))?;

    let clean_target = mount_target.trim_end_matches('\\');
    let is_drive_letter = (clean_target.len() == 2 && clean_target.ends_with(':'))
        || (clean_target.len() == 1 && clean_target.chars().all(|c| c.is_ascii_alphabetic()));

    let target_letter = if is_drive_letter {
        if clean_target.len() == 1 {
            format!("{}:", clean_target)
        } else {
            clean_target.to_string()
        }
    } else {
        clean_target.to_string()
    };

    let mount_result = if is_drive_letter && !target_letter.starts_with(r"\\.\") {
        let mount_manager_target = format!(r"\\.\{}", target_letter);
        host.mount(&mount_manager_target)
            .or_else(|_| host.mount(&target_letter))
    } else {
        host.mount(&target_letter)
    };

    mount_result.map_err(|e| format!("Mount error '{}': {:?}", target_letter, e))?;

    FileSystemHost::<SymStripePoolFs>::start(&mut host)
        .map_err(|e| format!("Dispatcher error: {:?}", e))?;

    notify_shell_drive_change(&target_letter, true);

    let stop_flusher = Arc::new(AtomicBool::new(false));
    let stop_clone = stop_flusher.clone();
    let fs_bg = pool_fs.clone();

    let flusher_handle = std::thread::spawn(move || {
        while !stop_clone.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(2500));
            if stop_clone.load(Ordering::Relaxed) {
                break;
            }
            fs_bg.flush_all_dirty_nodes();
        }
    });

    Ok(VfsPoolSession {
        _host: host,
        io_bytes,
        member_paths: members.to_vec(),
        io_max_latency_ms,
        cache_hits,
        cache_misses,
        raw_bytes,
        compressed_bytes,
        mount_point: target_letter,
        io_engine_name,
        stop_flusher,
        flusher_handle: Some(flusher_handle),
        fs_ref: pool_fs,
    })
}
