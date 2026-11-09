use super::fs::SymStripePoolFs;
use super::node::PartKey;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

const BURST_MAGIC: &[u8; 8] = b"SYMSTB01";
const BURST_HEADER_SIZE: usize = 32;

pub struct StagedChunkMeta {
    pub file_id: u64,
    pub part_index: u64,
    pub target_drive_idx: usize,
    #[allow(dead_code)]
    pub length: usize,
}

/// NVMe Write-Back Burst Buffer Manager with Crash Recovery:
/// Absorbs high-bandwidth game patches and write spikes at NVMe line speed,
/// staging them in an NVMe directory and flushing to target HDDs in linear order.
pub struct BurstBufferManager {
    burst_dir: Option<PathBuf>,
    pending_queue: Arc<Mutex<VecDeque<PartKey>>>,
    staged_index: Arc<Mutex<HashMap<PartKey, StagedChunkMeta>>>,
    stop_signal: Arc<AtomicBool>,
}

impl BurstBufferManager {
    pub fn new(burst_path: Option<PathBuf>) -> Self {
        let mut pending_queue = VecDeque::new();
        let mut staged_index = HashMap::new();

        if let Some(ref p) = burst_path {
            let _ = fs::create_dir_all(p);

            // =================================================================
            // CRASH RECOVERY: Scan burst directory for unflushed chunks
            // =================================================================
            let mut recovered_count = 0;
            if let Ok(entries) = fs::read_dir(p) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) == Some("burst")
                        && let Ok(mut f) = File::open(&path)
                    {
                        let mut header = [0u8; BURST_HEADER_SIZE];
                        if f.read_exact(&mut header).is_ok() && &header[0..8] == BURST_MAGIC {
                            let file_id = u64::from_le_bytes(header[8..16].try_into().unwrap());
                            let part_index = u64::from_le_bytes(header[16..24].try_into().unwrap());
                            let target_drive_idx =
                                u64::from_le_bytes(header[24..32].try_into().unwrap()) as usize;

                            let data_len = fs::metadata(&path)
                                .map(|m| m.len())
                                .unwrap_or(0)
                                .saturating_sub(BURST_HEADER_SIZE as u64)
                                as usize;

                            let key = PartKey {
                                file_id,
                                part_index,
                            };
                            staged_index.insert(
                                key,
                                StagedChunkMeta {
                                    file_id,
                                    part_index,
                                    target_drive_idx,
                                    length: data_len,
                                },
                            );
                            pending_queue.push_back(key);
                            recovered_count += 1;
                        }
                    }
                }
            }

            if recovered_count > 0 {
                eprintln!(
                    "🔄 [BURST RECOVERY] Recovered {} unflushed burst chunk(s) from previous run.",
                    recovered_count
                );
            }
        }

        Self {
            burst_dir: burst_path,
            pending_queue: Arc::new(Mutex::new(pending_queue)),
            staged_index: Arc::new(Mutex::new(staged_index)),
            stop_signal: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.burst_dir.is_some()
    }

    fn burst_chunk_path(&self, file_id: u64, part_index: u64) -> Option<PathBuf> {
        self.burst_dir
            .as_ref()
            .map(|d| d.join(format!("{}_{}.burst", file_id, part_index)))
    }

    /// Fast NVMe synchronous write with 32-byte recovery header (completes at SSD speed in <1ms)
    pub fn stage_chunk(
        &self,
        file_id: u64,
        part_index: u64,
        target_drive_idx: usize,
        data: &[u8],
    ) -> bool {
        let Some(path) = self.burst_chunk_path(file_id, part_index) else {
            return false;
        };

        let mut header = [0u8; BURST_HEADER_SIZE];
        header[0..8].copy_from_slice(BURST_MAGIC);
        header[8..16].copy_from_slice(&file_id.to_le_bytes());
        header[16..24].copy_from_slice(&part_index.to_le_bytes());
        header[24..32].copy_from_slice(&(target_drive_idx as u64).to_le_bytes());

        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
            && f.write_all(&header).is_ok()
            && f.write_all(data).is_ok()
            && f.sync_all().is_ok()
        {
            let key = PartKey {
                file_id,
                part_index,
            };
            let mut index = self.staged_index.lock();
            index.insert(
                key,
                StagedChunkMeta {
                    file_id,
                    part_index,
                    target_drive_idx,
                    length: data.len(),
                },
            );
            let mut q = self.pending_queue.lock();
            if !q.contains(&key) {
                q.push_back(key);
            }
            return true;
        }
        false
    }

    /// Checks if a requested chunk currently resides in the NVMe burst staging area
    pub fn read_staged_chunk(&self, file_id: u64, part_index: u64) -> Option<Vec<u8>> {
        let path = self.burst_chunk_path(file_id, part_index)?;
        if path.exists() {
            let mut f = File::open(&path).ok()?;
            let mut buf = Vec::new();
            if f.read_to_end(&mut buf).is_ok() && buf.len() >= BURST_HEADER_SIZE {
                return Some(buf[BURST_HEADER_SIZE..].to_vec());
            }
        }
        None
    }

    /// Starts the background flusher thread that drains the burst buffer to destination HDDs
    pub fn start_flusher_thread(&self, fs_ref: SymStripePoolFs) {
        if !self.is_enabled() {
            return;
        }

        let queue = self.pending_queue.clone();
        let index = self.staged_index.clone();
        let stop = self.stop_signal.clone();
        let burst_dir = self.burst_dir.clone().unwrap();

        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(1500));
                if stop.load(Ordering::Relaxed) {
                    break;
                }

                let mut to_flush = Vec::new();
                {
                    let mut q = queue.lock();
                    let idx = index.lock();
                    while let Some(key) = q.pop_front() {
                        if let Some(meta) = idx.get(&key) {
                            to_flush.push((
                                key,
                                meta.file_id,
                                meta.part_index,
                                meta.target_drive_idx,
                            ));
                        }
                        if to_flush.len() >= 16 {
                            break;
                        }
                    }
                }

                if to_flush.is_empty() {
                    continue;
                }

                // Sort by target drive and part index for linear HDD write efficiency
                to_flush.sort_by_key(|item| (item.3, item.2));

                for (key, file_id, part_index, drive_idx) in to_flush {
                    let burst_file = burst_dir.join(format!("{}_{}.burst", file_id, part_index));
                    if let Ok(raw_bytes) = fs::read(&burst_file)
                        && raw_bytes.len() >= BURST_HEADER_SIZE
                    {
                        let payload = &raw_bytes[BURST_HEADER_SIZE..];

                        // Persist to final physical member disk
                        let (store_p, legacy_p) = fs_ref.resolve_part_paths(
                            drive_idx,
                            &format!("{}", file_id),
                            part_index,
                            "raw",
                        );
                        let p = if store_p.exists() { store_p } else { legacy_p };
                        if let Some(parent) = p.parent() {
                            let _ = fs::create_dir_all(parent);
                        }

                        let _guard = fs_ref.spindle_throttles[drive_idx].acquire();
                        if fs::write(&p, payload).is_ok() {
                            let _ = fs::remove_file(&burst_file);
                            index.lock().remove(&key);
                        } else {
                            queue.lock().push_back(key);
                        }
                    } else {
                        index.lock().remove(&key);
                    }
                }
            }
        });
    }

    pub fn stop(&self) {
        self.stop_signal.store(true, Ordering::Relaxed);
    }
}

impl Drop for BurstBufferManager {
    fn drop(&mut self) {
        self.stop();
    }
}
