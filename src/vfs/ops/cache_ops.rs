use super::super::cache::CachedPart;
use super::super::fs::{LoadingLeaderGuard, SymStripePoolFs};
use super::super::node::{PartKey, VfsCodec};
use crate::zstd_atg::ZstdAtgCompressor;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use xxhash_rust::xxh3::xxh3_64;

type DirtyPartBuckets = HashMap<usize, Vec<(u64, Arc<RwLock<CachedPart>>)>>;

impl SymStripePoolFs {
    /// Evicts a chunk to disk. Returns true if successful or if chunk was clean.
    /// Computes and stores the physical block XXH3 checksum into MetadataDb for bit-rot protection.
    pub(crate) fn evict_part_to_disk(&self, part_arc: &Arc<RwLock<CachedPart>>) -> bool {
        let mut part = part_arc.write();

        if !part.dirty {
            if self.l2_cache_path.is_some() {
                let current_heat = self.meta_db.increment_heat(part.file_id, part.part_index);
                if current_heat > 3
                    && !self.meta_db.is_in_l2(part.file_id, part.part_index)
                    && let Some(l2_path) = self.get_l2_cache_path(part.file_id, part.part_index)
                {
                    if let Some(parent) = l2_path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    if fs::write(&l2_path, &part.data).is_ok() {
                        self.meta_db
                            .set_l2_flag(part.file_id, part.part_index, true);
                    }
                }
            }
            return true;
        }

        let target_drive_idx = self.map_part_to_drive(part.file_id, part.part_index);
        let ext = match part.codec {
            VfsCodec::Lz4 => "lz4",
            VfsCodec::Zstd => "zst",
            VfsCodec::Store => "raw",
        };
        let (base_path, legacy_path) =
            self.resolve_part_paths(target_drive_idx, &part.rel_path, part.part_index, ext);

        // Recursively create target parent directories for nested subfolders
        if let Some(parent) = base_path.parent() {
            let _ = fs::create_dir_all(parent);
        }

        let patch_path = base_path.with_extension(format!("{}.patch", ext));
        let patch_size = fs::metadata(&patch_path).map(|m| m.len()).unwrap_or(0);
        let dirty_len = part.dirty_max.saturating_sub(part.dirty_min);

        // Delta Patching Optimization for small writes
        if dirty_len <= 2 * 1024 * 1024
            && patch_size < 4 * 1024 * 1024
            && part.codec != VfsCodec::Store
            && let Ok(mut f) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&patch_path)
        {
            let mut header = [0u8; 16];
            header[0..8].copy_from_slice(&(part.dirty_min as u64).to_le_bytes());
            header[8..16].copy_from_slice(&(dirty_len as u64).to_le_bytes());

            let patch_ok = f
                .write_all(&header)
                .and_then(|_| f.write_all(&part.data[part.dirty_min..part.dirty_max]))
                .is_ok();

            if patch_ok {
                part.dirty = false;
                part.dirty_min = usize::MAX;
                part.dirty_max = 0;

                self.record_part_drive(part.file_id, part.part_index, target_drive_idx);
                self.meta_db
                    .mark_chunk_modified(part.file_id, part.part_index);

                if self.l2_cache_path.is_some()
                    && self.meta_db.is_in_l2(part.file_id, part.part_index)
                {
                    if let Some(l2_path) = self.get_l2_cache_path(part.file_id, part.part_index) {
                        let _ = fs::remove_file(l2_path);
                    }
                    self.meta_db
                        .set_l2_flag(part.file_id, part.part_index, false);
                }
                self.mark_topology_dirty();
                return true;
            }
        }

        let _spindle_guard = self.spindle_throttles[target_drive_idx].acquire();
        let old_len = fs::metadata(&base_path)
            .or_else(|_| fs::metadata(&legacy_path))
            .map(|m| m.len())
            .unwrap_or(0);

        let compressed = match part.codec {
            VfsCodec::Lz4 => lz4_flex::compress_prepend_size(&part.data),
            VfsCodec::Zstd => {
                ZstdAtgCompressor::compress_atg(&part.data, 3).unwrap_or_else(|_| part.data.clone())
            }
            VfsCodec::Store => part.data.clone(),
        };

        let new_len = compressed.len() as u64;

        // Compute XXH3-64 block checksum of physical payload before writing
        let checksum = xxh3_64(&compressed);

        // Guaranteed Data Integrity: only mark not dirty if physical write succeeds
        match fs::write(&base_path, &compressed) {
            Ok(_) => {
                self.meta_db
                    .set_checksum(part.file_id, part.part_index, checksum);
                self.record_part_drive(part.file_id, part.part_index, target_drive_idx);
                self.meta_db
                    .mark_chunk_modified(part.file_id, part.part_index);

                let diff = new_len as i64 - old_len as i64;
                if diff > 0 {
                    self.add_used_bytes(diff as u64);
                } else if diff < 0 {
                    self.sub_used_bytes((-diff) as u64);
                }

                self.raw_bytes_written
                    .fetch_add(part.data.len() as u64, Ordering::Relaxed);
                self.compressed_bytes_written
                    .fetch_add(new_len, Ordering::Relaxed);

                let _ = fs::remove_file(&patch_path);
                if legacy_path.exists() && legacy_path != base_path {
                    let _ = fs::remove_file(&legacy_path);
                }

                if self.l2_cache_path.is_some()
                    && self.meta_db.is_in_l2(part.file_id, part.part_index)
                {
                    if let Some(l2_path) = self.get_l2_cache_path(part.file_id, part.part_index) {
                        let _ = fs::remove_file(l2_path);
                    }
                    self.meta_db
                        .set_l2_flag(part.file_id, part.part_index, false);
                }

                part.dirty = false;
                part.dirty_min = usize::MAX;
                part.dirty_max = 0;
                self.mark_topology_dirty();
                true
            }
            Err(e) => {
                self.log(format!(
                    "❌ [CRITICAL I/O ERROR] Failed to flush chunk to disk '{}': {}. Kept safe in RAM cache.",
                    base_path.display(),
                    e
                ));
                false
            }
        }
    }

    pub(crate) fn insert_into_cache(&self, key: PartKey, new_part: Arc<RwLock<CachedPart>>) {
        let evicted_parts = self.global_cache.insert(key, new_part.clone());
        for (ev_key, ev) in evicted_parts {
            if !self.evict_part_to_disk(&ev) {
                // If disk flush failed, re-insert back into cache to preserve user data
                self.global_cache.reinsert_dirty(ev_key, ev);
            }
        }
        self.prefetch_in_flight.lock().remove(&key);
        let mut inflight = self.in_flight_loads.lock();
        if let Some(cv) = inflight.remove(&key) {
            cv.notify_all();
        }
    }

    pub(crate) fn flush_node_dirty_parts(&self, node: &super::super::node::FileNode) {
        let dirty_indices: Vec<u64> = node.dirty_parts.lock().drain().collect();
        if dirty_indices.is_empty() {
            return;
        }

        let mut drive_buckets: DirtyPartBuckets = HashMap::new();
        for part_idx in dirty_indices {
            let key = PartKey {
                file_id: node.file_id,
                part_index: part_idx,
            };
            if let Some(part_arc) = self.global_cache.lookup(&key) {
                let target_drive = self.map_part_to_drive(node.file_id, part_idx);
                drive_buckets
                    .entry(target_drive)
                    .or_default()
                    .push((part_idx, part_arc));
            }
        }
        for (_drive, mut parts) in drive_buckets {
            parts.sort_unstable_by_key(|(idx, _)| *idx);
            for (p_idx, part_arc) in parts {
                if !self.evict_part_to_disk(&part_arc) {
                    node.dirty_parts.lock().insert(p_idx);
                }
            }
        }
    }

    pub(crate) fn flush_all_dirty_nodes(&self) {
        let nodes: Vec<Arc<super::super::node::FileNode>> = self.file_nodes.values();
        for node in nodes {
            if *node.is_modified.lock() {
                self.flush_node_dirty_parts(&node);
                let size = *node.file_size.lock();
                if node.is_striped && size > 0 {
                    self.save_meta_entry(&node.rel_path(), size, node.file_id);
                }
            }
        }
        self.meta_db.flush_sync();
    }
    pub(crate) fn fetch_cached_part(
        &self,
        node: &Arc<super::super::node::FileNode>,
        part_index: u64,
        target_drive_idx: usize,
        allow_prefetch: bool,
    ) -> Result<Arc<RwLock<CachedPart>>, winfsp::FspError> {
        let key = PartKey {
            file_id: node.file_id,
            part_index,
        };

        let _loading_guard = loop {
            if let Some(part) = self.global_cache.lookup(&key) {
                self.cache_hits.fetch_add(1, Ordering::Relaxed);
                self.meta_db.increment_heat(node.file_id, part_index);
                return Ok(part);
            }
            let mut inflight = self.in_flight_loads.lock();
            if let Some(cv) = inflight.get(&key).cloned() {
                cv.wait(&mut inflight);
                continue;
            } else {
                let cv = Arc::new(parking_lot::Condvar::new());
                inflight.insert(key, cv);
                break LoadingLeaderGuard {
                    table: self.in_flight_loads.clone(),
                    key,
                };
            }
        };

        self.cache_misses.fetch_add(1, Ordering::Relaxed);
        self.meta_db.increment_heat(node.file_id, part_index);

        let mut data = Vec::new();
        let mut loaded_codec = node.file_codec;

        // =====================================================================
        // TRUE CoW RESOLUTION: Read unmodified chunk from parent clone source
        // =====================================================================
        let parent_clone_info = if !self.meta_db.is_chunk_modified(node.file_id, part_index) {
            self.meta_db.get_clone_parent(node.file_id)
        } else {
            None
        };

        let (lookup_file_id, lookup_rel, lookup_drive) =
            if let Some((parent_id, ref parent_rel)) = parent_clone_info {
                let parent_drive = self.map_part_to_drive(parent_id, part_index);
                (parent_id, parent_rel.clone(), parent_drive)
            } else {
                (node.file_id, node.rel_path(), target_drive_idx)
            };

        // Check RAM cache of parent
        let parent_key = PartKey {
            file_id: lookup_file_id,
            part_index,
        };
        if lookup_file_id != node.file_id
            && let Some(parent_part) = self.global_cache.lookup(&parent_key)
        {
            let p = parent_part.read();
            data = p.data.clone();
            loaded_codec = p.codec;
        }

        // Try NVMe Burst Buffer before hitting mechanical disks (Read-After-Write Consistency)
        if data.is_empty()
            && self.burst_buffer.is_enabled()
            && let Some(burst_data) = self
                .burst_buffer
                .read_staged_chunk(lookup_file_id, part_index)
        {
            data = burst_data;
            loaded_codec = VfsCodec::Store;
        }

        // Try L2 SSD Cache
        if data.is_empty()
            && self.l2_cache_path.is_some()
            && self.meta_db.is_in_l2(lookup_file_id, part_index)
            && let Some(l2_path) = self.get_l2_cache_path(lookup_file_id, part_index)
        {
            if let Ok(l2_data) = fs::read(&l2_path) {
                data = l2_data;
                loaded_codec = VfsCodec::Store;
            } else {
                self.meta_db.set_l2_flag(lookup_file_id, part_index, false);
            }
        }

        // Read physical chunk from member disks
        if data.is_empty() {
            let (store_lz4, legacy_lz4) =
                self.resolve_part_paths(lookup_drive, &lookup_rel, part_index, "lz4");
            let (store_zst, legacy_zst) =
                self.resolve_part_paths(lookup_drive, &lookup_rel, part_index, "zst");
            let (store_raw, legacy_raw) =
                self.resolve_part_paths(lookup_drive, &lookup_rel, part_index, "raw");

            let lz4_p = if store_lz4.exists() {
                store_lz4
            } else {
                legacy_lz4
            };
            let zst_p = if store_zst.exists() {
                store_zst
            } else {
                legacy_zst
            };
            let raw_p = if store_raw.exists() {
                store_raw
            } else {
                legacy_raw
            };

            let _spindle_guard = self.spindle_throttles[lookup_drive].acquire();
            let mut raw_bytes_read = Vec::new();

            if lz4_p.exists()
                && let Ok(comp) = fs::read(&lz4_p)
            {
                raw_bytes_read = comp;
                loaded_codec = VfsCodec::Lz4;
            } else if zst_p.exists()
                && let Ok(comp) = fs::read(&zst_p)
            {
                raw_bytes_read = comp;
                loaded_codec = VfsCodec::Zstd;
            } else if raw_p.exists()
                && let Ok(raw) = fs::read(&raw_p)
            {
                raw_bytes_read = raw;
                loaded_codec = VfsCodec::Store;
            }

            // Checksum verification and auto-healing
            if !raw_bytes_read.is_empty() {
                let actual_hash = xxh3_64(&raw_bytes_read);
                if let Some(expected_hash) = self.meta_db.get_checksum(lookup_file_id, part_index)
                    && actual_hash != expected_hash
                {
                    self.log(format!(
                        "⚠️ [BIT-ROT DETECTED] Checksum mismatch for chunk #{} in '{}'! Expected {:016X}, got {:016X}.",
                        part_index, lookup_rel, expected_hash, actual_hash
                    ));

                    let backup_p = self.members[0].join(format!("{}.backup", lookup_rel));
                    if backup_p.exists() {
                        self.log(format!(
                            "🩹 [AUTO-HEALING] Attempting chunk recovery from backup: {}",
                            backup_p.display()
                        ));
                        if let Ok(clean_data) = fs::read(&backup_p) {
                            let stripe_size = self.stripe_config.read().stripe_size_bytes as usize;
                            let offset = (part_index as usize) * stripe_size;
                            if offset < clean_data.len() {
                                let end = (offset + stripe_size).min(clean_data.len());
                                raw_bytes_read = clean_data[offset..end].to_vec();
                                loaded_codec = VfsCodec::Store;
                                self.log(format!(
                                    "✅ [AUTO-HEALING] Chunk #{} successfully restored from backup.",
                                    part_index
                                ));
                            }
                        }
                    }
                }

                data = match loaded_codec {
                    VfsCodec::Lz4 => {
                        lz4_flex::decompress_size_prepended(&raw_bytes_read).unwrap_or_default()
                    }
                    VfsCodec::Zstd => {
                        crate::zstd_atg::ZstdAtgCompressor::decompress_atg(&raw_bytes_read)
                            .unwrap_or_default()
                    }
                    VfsCodec::Store => raw_bytes_read,
                };
            }

            let patch_p = lz4_p.with_extension(format!(
                "{}.patch",
                match loaded_codec {
                    VfsCodec::Lz4 => "lz4",
                    VfsCodec::Zstd => "zst",
                    VfsCodec::Store => "raw",
                }
            ));

            if patch_p.exists()
                && let Ok(patch_data) = fs::read(&patch_p)
            {
                let mut cur = 0;
                while cur + 16 <= patch_data.len() {
                    let offset =
                        u64::from_le_bytes(patch_data[cur..cur + 8].try_into().unwrap()) as usize;
                    let len = u64::from_le_bytes(patch_data[cur + 8..cur + 16].try_into().unwrap())
                        as usize;
                    cur += 16;
                    if cur + len <= patch_data.len() {
                        if offset + len > data.len() {
                            data.resize(offset + len, 0);
                        }
                        data[offset..offset + len].copy_from_slice(&patch_data[cur..cur + len]);
                    }
                    cur += len;
                }
            }
        }

        let new_part = Arc::new(RwLock::new(CachedPart {
            data,
            dirty: false,
            dirty_min: usize::MAX,
            dirty_max: 0,
            referenced: AtomicBool::new(true),
            codec: loaded_codec,
            rel_path: node.rel_path(),
            part_index,
            file_id: node.file_id,
        }));

        self.insert_into_cache(key, new_part.clone());

        // Aware I/O Container Prefetching (IoStore & Adaptive Stride Detection)
        if allow_prefetch {
            let mut prefetch_queue: Vec<(u64, u64)> = Vec::new();
            let lower_rel = node.rel_path().to_lowercase();

            if lower_rel.ends_with(".utoc") {
                let ucas_rel = node.rel_path()[..node.rel_path().len() - 5].to_string() + ".ucas";
                if let Some(ucas_meta) = self.read_meta_entry(&ucas_rel) {
                    for p in 0..4 {
                        prefetch_queue.push((ucas_meta.file_id, p));
                    }
                }
            } else {
                let last = node.last_accessed_part.swap(part_index, Ordering::Relaxed);
                let file_size = *node.file_size.lock();
                let stripe_size = self.stripe_config.read().stripe_size_bytes;

                if last != u64::MAX && part_index > last {
                    let stride = part_index - last;
                    if stride <= 4 {
                        for step in 1..=3 {
                            let predicted = part_index + (step * stride);
                            if predicted.saturating_mul(stripe_size) < file_size {
                                prefetch_queue.push((node.file_id, predicted));
                            }
                        }
                    }
                } else {
                    for step in 1..=2 {
                        let next_p = part_index + step;
                        if next_p.saturating_mul(stripe_size) < file_size {
                            prefetch_queue.push((node.file_id, next_p));
                        }
                    }
                }
            }

            let mut in_flight = self.prefetch_in_flight.lock();
            let mut loads = self.in_flight_loads.lock();

            for (fid, p_idx) in prefetch_queue {
                let p_key = PartKey {
                    file_id: fid,
                    part_index: p_idx,
                };
                if self.global_cache.lookup(&p_key).is_none()
                    && !in_flight.contains(&p_key)
                    && !loads.contains_key(&p_key)
                {
                    in_flight.insert(p_key);
                    loads.insert(p_key, Arc::new(parking_lot::Condvar::new()));

                    let target_d = self.map_part_to_drive(fid, p_idx);
                    self.io_engine
                        .submit_prefetch(self.clone(), Arc::clone(node), p_key, target_d);
                }
            }
        }

        Ok(new_part)
    }
}
