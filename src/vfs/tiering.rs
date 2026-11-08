use super::fs::SymStripePoolFs;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

/// Background Tiering Engine:
/// Monitors chunk access heatmap from MetadataDb.
/// Hot chunks (heat > threshold) residing on slow mechanical disks
/// are automatically migrated to the L2 SSD Cache.
pub struct TieringWorker {
    heat_threshold: u32,
    stop_signal: Arc<AtomicBool>,
}

impl TieringWorker {
    pub fn new(heat_threshold: u32) -> Self {
        Self {
            heat_threshold,
            stop_signal: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn start_background_thread(&self, fs: SymStripePoolFs) {
        let stop_clone = self.stop_signal.clone();
        let worker_self = TieringWorker {
            heat_threshold: self.heat_threshold,
            stop_signal: stop_clone.clone(),
        };

        thread::spawn(move || {
            while !stop_clone.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_secs(60));
                if stop_clone.load(Ordering::Relaxed) {
                    break;
                }
                worker_self.run_scan_now(&fs);
            }
        });
    }

    /// Executes an on-demand scan over the Metadata DB heatmap and offloads hot blocks to L2 SSD.
    pub fn run_scan_now(&self, fs: &SymStripePoolFs) -> usize {
        if fs.l2_cache_path.is_none() {
            return 0;
        }

        let hot_chunks = fs.meta_db.list_hot_chunks(self.heat_threshold);
        if hot_chunks.is_empty() {
            return 0;
        }

        let mut migrated_count = 0;

        for (file_id, part_index, _heat) in hot_chunks {
            if self.stop_signal.load(Ordering::Relaxed) {
                break;
            }
            if fs.meta_db.is_in_l2(file_id, part_index) {
                continue;
            }

            let target_drive = fs.stripe_config.map_part_to_drive(part_index);
            let target_bus = crate::win32::get_path_bus_type(&fs.members[target_drive]);

            // Only offload if the chunk is on a slower HDD/SATA spindle
            if target_bus == "NVMe" {
                continue;
            }

            if let Some(l2_path) = fs.get_l2_cache_path(file_id, part_index) {
                let mut source_data = None;

                for ext in ["lz4", "zst", "raw"] {
                    let part_filename = format!("{}.part{}.{}", file_id, part_index, ext);
                    let store_p = fs.members[target_drive]
                        .join(".symstripe_store")
                        .join(&part_filename);
                    if store_p.exists()
                        && let Ok(data) = fs::read(&store_p)
                    {
                        source_data = Some((data, ext));
                        break;
                    }
                }

                if let Some((raw_payload, ext)) = source_data {
                    let decompressed = match ext {
                        "lz4" => {
                            lz4_flex::decompress_size_prepended(&raw_payload).unwrap_or_default()
                        }
                        "zst" => crate::zstd_atg::ZstdAtgCompressor::decompress_atg(&raw_payload)
                            .unwrap_or_default(),
                        _ => raw_payload,
                    };

                    if !decompressed.is_empty() && fs::write(&l2_path, &decompressed).is_ok() {
                        fs.meta_db.set_l2_flag(file_id, part_index, true);
                        migrated_count += 1;
                    }
                }
            }

            if migrated_count >= 32 {
                break;
            }
        }

        if migrated_count > 0 {
            fs.log(format!(
                "🔥 [TIERING WORKER] Successfully promoted {} hot chunk(s) to fast L2 SSD tier.",
                migrated_count
            ));
        }

        migrated_count
    }

    pub fn stop(&self) {
        self.stop_signal.store(true, Ordering::Relaxed);
    }
}

impl Drop for TieringWorker {
    fn drop(&mut self) {
        self.stop();
    }
}
