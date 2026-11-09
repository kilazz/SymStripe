use super::super::fs::SymStripePoolFs;
use super::super::node::{FileNode, PartKey};
use super::super::replication::ReplicationTask;
use crate::platform::platform_file_ops;
use crate::win32::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};
use std::fs::{self, OpenOptions};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;
use walkdir::WalkDir;
use winfsp::FspError;

const STATUS_IO_DEVICE_ERROR: i32 = 0xC0000185_u32 as i32;

fn set_sparse_file_if_ssd(path: &Path) {
    platform_file_ops().set_sparse_file(path);
}

impl SymStripePoolFs {
    // ==================== WRITE STRATEGIES ====================

    pub(crate) fn write_direct(
        &self,
        node: &FileNode,
        buffer: &[u8],
        write_offset: u64,
    ) -> winfsp::Result<()> {
        let primary_drive_idx = node.present_on[0];
        let p_primary = self.members[primary_drive_idx].join(node.rel_path());
        let old_len = fs::metadata(&p_primary).map(|m| m.len()).unwrap_or(0);

        {
            let _spindle_guard = self.spindle_throttles[primary_drive_idx].acquire();
            if let Some(parent) = p_primary.parent() {
                let _ = fs::create_dir_all(parent);
            }

            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(&p_primary)
                .map_err(|_| FspError::NTSTATUS(STATUS_IO_DEVICE_ERROR))?;

            let t0 = Instant::now();
            file.seek_write(buffer, write_offset)
                .map_err(|_| FspError::NTSTATUS(STATUS_IO_DEVICE_ERROR))?;
            let lat_us = t0.elapsed().as_micros() as u64;

            if let Some(counter) = self.io_bytes.get(primary_drive_idx) {
                counter.fetch_add(buffer.len() as u64, Ordering::Relaxed);
            }
            if let Some(lat_counter) = self.io_max_latency_ms.get(primary_drive_idx) {
                lat_counter.fetch_max(lat_us, Ordering::Relaxed);
            }
        }

        let new_len = fs::metadata(&p_primary).map(|m| m.len()).unwrap_or(old_len);
        let diff = new_len as i64 - old_len as i64;
        if diff > 0 {
            self.add_used_bytes(diff as u64);
        } else if diff < 0 {
            self.sub_used_bytes((-diff) as u64);
        }

        if node.present_on.len() > 1 {
            let replica_members = node.present_on[1..].to_vec();
            self.replication_worker.enqueue(ReplicationTask {
                rel_path: node.rel_path(),
                write_offset,
                payload: buffer.to_vec(),
                target_drive_indices: replica_members,
            });
        }

        Ok(())
    }

    pub(crate) fn write_striped(
        &self,
        node: &Arc<FileNode>,
        buffer: &[u8],
        write_offset: u64,
    ) -> winfsp::Result<()> {
        let buffer_len = buffer.len();
        let slices = self
            .stripe_config
            .read()
            .map_io_slices(write_offset, buffer_len);
        let mut tasks = Vec::with_capacity(slices.len());
        let mut remaining_buf = buffer;

        for slice in slices {
            let t0 = Instant::now();
            let part_arc =
                self.fetch_cached_part(node, slice.part_index, slice.target_drive_idx, false)?;
            let lat_us = t0.elapsed().as_micros() as u64;
            if let Some(lat_counter) = self.io_max_latency_ms.get(slice.target_drive_idx) {
                lat_counter.fetch_max(lat_us, Ordering::Relaxed);
            }

            let len = slice.length.min(remaining_buf.len());
            let (src_slice, rest) = remaining_buf.split_at(len);
            remaining_buf = rest;
            tasks.push((slice, part_arc, src_slice));
        }

        let io_bytes = self.io_bytes.clone();
        let codec = node.file_codec;

        for (slice, part_arc, src_slice) in tasks {
            node.dirty_parts.lock().insert(slice.part_index);
            let mut part = part_arc.write();
            let start_idx = slice.offset_in_part as usize;
            let end_pos = start_idx + src_slice.len();

            if part.data.len() < end_pos {
                part.data.resize(end_pos, 0);
            }

            part.data[start_idx..end_pos].copy_from_slice(src_slice);
            part.dirty = true;
            part.dirty_min = part.dirty_min.min(start_idx);
            part.dirty_max = part.dirty_max.max(end_pos);
            part.codec = codec;
            part.referenced.store(true, Ordering::Relaxed);

            self.record_part_drive(node.file_id, slice.part_index, slice.target_drive_idx);
            self.meta_db
                .mark_chunk_modified(node.file_id, slice.part_index);

            if self.burst_buffer.is_enabled() {
                self.burst_buffer.stage_chunk(
                    node.file_id,
                    slice.part_index,
                    slice.target_drive_idx,
                    &part.data,
                );
            }

            if let Some(counter) = io_bytes.get(slice.target_drive_idx) {
                counter.fetch_add(src_slice.len() as u64, Ordering::Relaxed);
            }
        }

        Ok(())
    }

    // ==================== READ STRATEGIES ====================

    pub(crate) fn read_direct_or_mirrored(
        &self,
        node: &FileNode,
        target_slice: &mut [u8],
        offset: u64,
    ) -> winfsp::Result<u32> {
        let num_mirrors = node.present_on.len();

        let target_drive = if num_mirrors > 1 {
            let q0 = self.spindle_throttles[node.present_on[0]]
                .active
                .load(Ordering::Relaxed);
            let q1 = self.spindle_throttles[node.present_on[1]]
                .active
                .load(Ordering::Relaxed);

            if q0 > 2 && q1 <= 1 {
                node.present_on[1]
            } else if q1 > 2 && q0 <= 1 {
                node.present_on[0]
            } else {
                let block_idx = offset / (2 * 1024 * 1024);
                let schedule_slot = (block_idx % 3) as usize;
                if schedule_slot < 2 {
                    node.present_on[0]
                } else {
                    node.present_on[1]
                }
            }
        } else {
            node.present_on[0]
        };

        let _spindle_guard = self.spindle_throttles[target_drive].acquire();
        let file = self
            .get_or_open_direct_file(node, target_drive)
            .ok_or(FspError::NTSTATUS(STATUS_IO_DEVICE_ERROR))?;

        let t0 = Instant::now();
        let actual_read = file
            .seek_read(target_slice, offset)
            .map_err(|_| FspError::NTSTATUS(STATUS_IO_DEVICE_ERROR))?;
        let lat_us = t0.elapsed().as_micros() as u64;

        if let Some(counter) = self.io_bytes.get(target_drive) {
            counter.fetch_add(actual_read as u64, Ordering::Relaxed);
        }
        if let Some(lat_counter) = self.io_max_latency_ms.get(target_drive) {
            lat_counter.fetch_max(lat_us, Ordering::Relaxed);
        }
        Ok(actual_read as u32)
    }

    pub(crate) fn read_striped(
        &self,
        node: &Arc<FileNode>,
        target_slice: &mut [u8],
        offset: u64,
        bytes_to_read: usize,
    ) -> winfsp::Result<u32> {
        let slices = self
            .stripe_config
            .read()
            .map_io_slices(offset, bytes_to_read);
        let mut tasks = Vec::with_capacity(slices.len());
        let mut remaining_dest = target_slice;

        for (i, slice) in slices.iter().enumerate() {
            let is_last = i + 1 == slices.len();
            let t0 = Instant::now();
            let part_arc =
                self.fetch_cached_part(node, slice.part_index, slice.target_drive_idx, is_last)?;
            let lat_us = t0.elapsed().as_micros() as u64;

            if let Some(lat_counter) = self.io_max_latency_ms.get(slice.target_drive_idx) {
                lat_counter.fetch_max(lat_us, Ordering::Relaxed);
            }

            let len = slice.length.min(remaining_dest.len());
            let (dest, rest) = remaining_dest.split_at_mut(len);
            remaining_dest = rest;
            tasks.push((slice, part_arc, dest));
        }

        let io_bytes = self.io_bytes.clone();
        let mut total = 0;

        for (slice, part_arc, dest) in tasks {
            let part = part_arc.read();
            part.referenced.store(true, Ordering::Relaxed);
            let src_len = part.data.len();
            let offset_idx = slice.offset_in_part as usize;

            if offset_idx < src_len {
                let copy_len = (src_len - offset_idx).min(dest.len());
                dest[..copy_len].copy_from_slice(&part.data[offset_idx..offset_idx + copy_len]);
                if copy_len < dest.len() {
                    dest[copy_len..].fill(0);
                }
                if let Some(counter) = io_bytes.get(slice.target_drive_idx) {
                    counter.fetch_add(copy_len as u64, Ordering::Relaxed);
                }
                total += copy_len;
            } else {
                dest.fill(0);
            }
        }

        Ok(total as u32)
    }

    // ==================== TRUNCATE / RESIZE STRATEGIES ====================

    pub(crate) fn resize_direct(&self, node: &FileNode, new_size: u64) {
        let rel = node.rel_path();
        let mut size_diff = 0i64;

        for &member_idx in &node.present_on {
            let p = self.members[member_idx].join(&rel);
            if let Some(parent) = p.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let old_len = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let _spindle_guard = self.spindle_throttles[member_idx].acquire();
            if let Ok(f) = OpenOptions::new()
                .write(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(&p)
            {
                set_sparse_file_if_ssd(&p);
                let _ = f.set_len(new_size);
                let new_len = fs::metadata(&p).map(|m| m.len()).unwrap_or(new_size);
                size_diff += (new_len as i64) - (old_len as i64);
            }
        }

        if size_diff > 0 {
            self.add_used_bytes(size_diff as u64);
        } else if size_diff < 0 {
            self.sub_used_bytes((-size_diff) as u64);
        }
    }

    pub(crate) fn resize_striped(&self, node: &FileNode, new_size: u64, old_size: u64) {
        let rel = node.rel_path();
        self.save_meta_entry(&rel, new_size, node.file_id);

        if new_size >= old_size {
            return;
        }

        let stripe_size = self.stripe_config.read().stripe_size_bytes;
        let last_kept_part = new_size / stripe_size;
        let old_num_parts = (old_size + stripe_size.saturating_sub(1)) / stripe_size.max(1);

        for p_idx in (last_kept_part + 1)..=old_num_parts {
            let k = PartKey {
                file_id: node.file_id,
                part_index: p_idx,
            };
            self.global_cache.remove(&k);
            self.meta_db.remove_checksum(node.file_id, p_idx);
            self.meta_db.remove_chunk_location(node.file_id, p_idx);

            if self.l2_cache_path.is_some() {
                if let Some(l2_path) = self.get_l2_cache_path(node.file_id, p_idx) {
                    let _ = fs::remove_file(l2_path);
                }
                self.meta_db.set_l2_flag(node.file_id, p_idx, false);
            }
        }

        let remainder = (new_size % stripe_size) as usize;
        if remainder > 0 {
            let k = PartKey {
                file_id: node.file_id,
                part_index: last_kept_part,
            };
            if let Some(part_arc) = self.global_cache.lookup(&k) {
                let mut part = part_arc.write();
                if part.data.len() > remainder {
                    part.data.truncate(remainder);
                    part.dirty = true;
                }
            }
        }

        for p_idx in (last_kept_part + 1)..=old_num_parts {
            let target_drive = self.map_part_to_drive(node.file_id, p_idx);
            for ext in ["lz4", "zst", "raw"] {
                let (store_p, legacy_p) = self.resolve_part_paths(target_drive, &rel, p_idx, ext);
                for p in [store_p, legacy_p] {
                    if let Ok(m) = fs::metadata(&p) {
                        self.sub_used_bytes(m.len());
                        let _ = fs::remove_file(&p);
                    }
                }
            }
        }
    }

    // ==================== PURGE / DELETE STRATEGIES ====================

    pub(crate) fn purge_file_node(&self, node: &FileNode, rel: &str) {
        *node.is_modified.lock() = false;
        node.open_files.lock().clear();
        self.file_nodes.remove(&rel.to_lowercase());

        let _freed = self
            .global_cache
            .retain_all_shards(|k, _v| k.file_id != node.file_id);

        let should_delete_physical = self.meta_db.release_file_reference(node.file_id);
        self.meta_db.remove_meta(rel);

        if !should_delete_physical {
            return;
        }

        if node.is_striped {
            let mut file_size = *node.file_size.lock();
            if file_size == 0
                && let Some(meta) = self.read_meta_entry(rel)
            {
                file_size = meta.size;
            }

            let stripe_size = self.stripe_config.read().stripe_size_bytes;
            let num_parts = (file_size + stripe_size.saturating_sub(1)) / stripe_size.max(1);

            for part_index in 0..=(num_parts + 2) {
                self.meta_db.remove_checksum(node.file_id, part_index);
                self.meta_db.remove_chunk_location(node.file_id, part_index);

                if self.l2_cache_path.is_some() {
                    if let Some(l2_path) = self.get_l2_cache_path(node.file_id, part_index) {
                        let _ = fs::remove_file(l2_path);
                    }
                    self.meta_db.set_l2_flag(node.file_id, part_index, false);
                }

                let target_drive_idx = self.map_part_to_drive(node.file_id, part_index);
                for ext in ["lz4", "zst", "raw"] {
                    let (store_p, legacy_p) =
                        self.resolve_part_paths(target_drive_idx, rel, part_index, ext);

                    for p in [store_p, legacy_p] {
                        if let Ok(m) = fs::metadata(&p) {
                            self.sub_used_bytes(m.len());
                            let _ = fs::remove_file(&p);
                        }
                    }
                }
            }
        } else {
            let mut total_del = 0;
            for &member_idx in &node.present_on {
                let target_p = self.members[member_idx].join(rel);
                if let Ok(m) = fs::metadata(&target_p) {
                    total_del += m.len();
                }
                let _ = fs::remove_file(&target_p);
            }
            self.sub_used_bytes(total_del);

            if node.present_on.len() == 1 && node.present_on[0] != 0 {
                self.meta_db.remove_jbod(rel);
            }
        }
    }

    pub(crate) fn purge_directory(&self, rel: &str) {
        self.meta_db.remove_meta(rel);
        for m in self.members.iter() {
            let d1 = m.join(rel);
            let d2 = m.join(".symstripe_store").join(rel);
            for dir in [&d1, &d2] {
                if dir.exists() {
                    for entry in WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
                        if let Ok(m) = entry.metadata()
                            && m.is_file()
                        {
                            self.sub_used_bytes(m.len());
                        }
                    }
                    let _ = fs::remove_dir_all(dir);
                }
            }
        }
    }
}
