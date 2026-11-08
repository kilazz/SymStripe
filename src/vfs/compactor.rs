use super::fs::SymStripePoolFs;
use super::node::VfsCodec;
use crate::zstd_atg::ZstdAtgCompressor;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use walkdir::WalkDir;

/// Background Compactor & Garbage Collector Engine:
/// Periodically scans for accumulated `.patch` delta files and merges them
/// back into their primary base chunks (.raw, .lz4, .zst) via atomic file swaps.
pub struct CompactorWorker {
    interval_secs: u64,
    stop_signal: Arc<AtomicBool>,
}

impl CompactorWorker {
    pub fn new(interval_secs: u64) -> Self {
        Self {
            interval_secs,
            stop_signal: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn start_background_thread(&self, fs: SymStripePoolFs) {
        let stop_clone = self.stop_signal.clone();
        let total_sleep_secs = self.interval_secs;
        let worker = CompactorWorker {
            interval_secs: self.interval_secs,
            stop_signal: stop_clone.clone(),
        };

        thread::spawn(move || {
            while !stop_clone.load(Ordering::Relaxed) {
                // Sleep with 2-second granularity to respond quickly on shutdown
                for _ in 0..(total_sleep_secs / 2).max(1) {
                    thread::sleep(Duration::from_secs(2));
                    if stop_clone.load(Ordering::Relaxed) {
                        return;
                    }
                }
                worker.run_compaction_now(&fs);
            }
        });
    }

    /// Executes an on-demand compaction sweep across all storage pool member disks.
    pub fn run_compaction_now(&self, fs: &SymStripePoolFs) -> usize {
        let mut compacted_count = 0;

        for (member_idx, member_root) in fs.members.iter().enumerate() {
            if self.stop_signal.load(Ordering::Relaxed) {
                break;
            }

            let store_dir = member_root.join(".symstripe_store");
            let scan_roots = [store_dir, member_root.clone()];

            for scan_root in scan_roots {
                if !scan_root.exists() {
                    continue;
                }

                for entry in WalkDir::new(&scan_root).into_iter().filter_map(|e| e.ok()) {
                    if self.stop_signal.load(Ordering::Relaxed) {
                        break;
                    }

                    if !entry.file_type().is_file() {
                        continue;
                    }

                    let path = entry.path();
                    let file_name = path.file_name().unwrap_or_default().to_string_lossy();

                    if !file_name.ends_with(".patch") {
                        continue;
                    }

                    // Format: <relative_path>.part<idx>.<ext>.patch
                    let patch_path = path.to_path_buf();
                    let base_file_name = match file_name.strip_suffix(".patch") {
                        Some(b) => b,
                        None => continue,
                    };

                    let base_path = patch_path.with_file_name(base_file_name);
                    if !base_path.exists() {
                        // Orphaned patch with no base file; safe to delete
                        let _ = fs::remove_file(&patch_path);
                        continue;
                    }

                    let codec = if base_file_name.ends_with(".lz4") {
                        VfsCodec::Lz4
                    } else if base_file_name.ends_with(".zst") {
                        VfsCodec::Zstd
                    } else {
                        VfsCodec::Store
                    };

                    // Protect spindle I/O queue
                    let _guard = fs.spindle_throttles[member_idx].acquire();

                    if let Ok(patch_data) = fs::read(&patch_path)
                        && !patch_data.is_empty()
                        && let Ok(base_raw) = fs::read(&base_path)
                    {
                        let old_base_len = base_raw.len() as u64;
                        let old_patch_len = patch_data.len() as u64;

                        // Decompress base chunk
                        let mut decompressed = match codec {
                            VfsCodec::Lz4 => {
                                lz4_flex::decompress_size_prepended(&base_raw).unwrap_or_default()
                            }
                            VfsCodec::Zstd => {
                                ZstdAtgCompressor::decompress_atg(&base_raw).unwrap_or_default()
                            }
                            VfsCodec::Store => base_raw,
                        };

                        if decompressed.is_empty() {
                            continue;
                        }

                        // Replay patch sequence: [offset: u64][length: u64][payload]
                        let mut cur = 0;
                        while cur + 16 <= patch_data.len() {
                            let offset =
                                u64::from_le_bytes(patch_data[cur..cur + 8].try_into().unwrap())
                                    as usize;
                            let len = u64::from_le_bytes(
                                patch_data[cur + 8..cur + 16].try_into().unwrap(),
                            ) as usize;
                            cur += 16;
                            if cur + len <= patch_data.len() {
                                if offset + len > decompressed.len() {
                                    decompressed.resize(offset + len, 0);
                                }
                                decompressed[offset..offset + len]
                                    .copy_from_slice(&patch_data[cur..cur + len]);
                            }
                            cur += len;
                        }

                        // Re-compress finalized chunk
                        let new_compressed = match codec {
                            VfsCodec::Lz4 => lz4_flex::compress_prepend_size(&decompressed),
                            VfsCodec::Zstd => ZstdAtgCompressor::compress_atg(&decompressed, 3)
                                .unwrap_or_else(|_| decompressed.clone()),
                            VfsCodec::Store => decompressed,
                        };

                        let tmp_path = base_path.with_extension("compact_tmp");
                        if fs::write(&tmp_path, &new_compressed).is_ok()
                            && fs::rename(&tmp_path, &base_path).is_ok()
                        {
                            let _ = fs::remove_file(&patch_path);

                            let new_base_len = new_compressed.len() as u64;
                            let old_total = old_base_len + old_patch_len;
                            if new_base_len < old_total {
                                fs.sub_used_bytes(old_total - new_base_len);
                            } else {
                                fs.add_used_bytes(new_base_len - old_total);
                            }

                            compacted_count += 1;
                        } else {
                            let _ = fs::remove_file(&tmp_path);
                        }
                    }
                }
            }
        }

        if compacted_count > 0 {
            fs.mark_topology_dirty();
            fs.log(format!(
                "🗜️ [COMPACTOR] Garbage Collector merged and compacted {} .patch delta chunk(s).",
                compacted_count
            ));
        }

        compacted_count
    }

    pub fn stop(&self) {
        self.stop_signal.store(true, Ordering::Relaxed);
    }
}

impl Drop for CompactorWorker {
    fn drop(&mut self) {
        self.stop();
    }
}
