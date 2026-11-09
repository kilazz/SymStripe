use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use std::collections::HashMap;
use std::path::Path;

const META_TABLE: TableDefinition<&str, (u64, u64)> = TableDefinition::new("metadata");
const JBOD_TABLE: TableDefinition<&str, u64> = TableDefinition::new("jbod");
const HEAT_TABLE: TableDefinition<(u64, u64), u32> = TableDefinition::new("chunk_heat");
const L2_TABLE: TableDefinition<(u64, u64), bool> = TableDefinition::new("l2_cache");
const CLONE_REF_TABLE: TableDefinition<u64, u32> = TableDefinition::new("clone_refs");
const CHECKSUM_TABLE: TableDefinition<(u64, u64), u64> = TableDefinition::new("chunk_checksums");

// True CoW & Dynamic Chunk Location Tables
const CLONE_PARENT_TABLE: TableDefinition<u64, u64> = TableDefinition::new("clone_parents");
const PARENT_PATH_TABLE: TableDefinition<u64, &str> = TableDefinition::new("parent_paths");
const MODIFIED_CHUNKS_TABLE: TableDefinition<(u64, u64), bool> =
    TableDefinition::new("modified_chunks");
const CHUNK_LOC_TABLE: TableDefinition<(u64, u64), u8> = TableDefinition::new("chunk_loc");

pub struct MetadataDb {
    db: Database,
}

impl MetadataDb {
    pub fn new(path: &Path) -> Result<Self, redb::Error> {
        let db = Database::create(path.join("symstripe_vfs.redb"))?;
        let write_txn = db.begin_write()?;
        {
            let _ = write_txn.open_table(META_TABLE)?;
            let _ = write_txn.open_table(JBOD_TABLE)?;
            let _ = write_txn.open_table(HEAT_TABLE)?;
            let _ = write_txn.open_table(L2_TABLE)?;
            let _ = write_txn.open_table(CLONE_REF_TABLE)?;
            let _ = write_txn.open_table(CHECKSUM_TABLE)?;
            let _ = write_txn.open_table(CLONE_PARENT_TABLE)?;
            let _ = write_txn.open_table(PARENT_PATH_TABLE)?;
            let _ = write_txn.open_table(MODIFIED_CHUNKS_TABLE)?;
            let _ = write_txn.open_table(CHUNK_LOC_TABLE)?;
        }
        write_txn.commit()?;
        Ok(Self { db })
    }

    pub fn get_meta(&self, path: &str) -> Option<(u64, u64)> {
        let read_txn = self.db.begin_read().ok()?;
        let table = read_txn.open_table(META_TABLE).ok()?;
        table
            .get(path.to_lowercase().as_str())
            .ok()
            .flatten()
            .map(|v| v.value())
    }

    pub fn set_meta(&self, path: &str, size: u64, file_id: u64) {
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(META_TABLE) {
                let _ = table.insert(path.to_lowercase().as_str(), (size, file_id));
            }
            let _ = write_txn.commit();
        }
    }

    pub fn remove_meta(&self, path: &str) {
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(META_TABLE) {
                let _ = table.remove(path.to_lowercase().as_str());
            }
            let _ = write_txn.commit();
        }
    }

    // =========================================================================
    // TRUE CHUNK-LEVEL COPY-ON-WRITE (CoW REFLINK)
    // =========================================================================

    /// Instant CoW Clone: clones single files OR entire directory trees in 1-2 ms.
    pub fn create_reflink_clone(&self, src_path: &str, dst_path: &str) -> bool {
        let src_clean = src_path.trim_matches('\\');
        let dst_clean = dst_path.trim_matches('\\');

        let Ok(write_txn) = self.db.begin_write() else {
            return false;
        };

        let mut ok = false;

        {
            let Ok(mut meta_table) = write_txn.open_table(META_TABLE) else {
                return false;
            };
            let Ok(mut ref_table) = write_txn.open_table(CLONE_REF_TABLE) else {
                return false;
            };
            let Ok(mut parent_table) = write_txn.open_table(CLONE_PARENT_TABLE) else {
                return false;
            };
            let Ok(mut path_table) = write_txn.open_table(PARENT_PATH_TABLE) else {
                return false;
            };

            // Scenario 1: src_path is a single file
            let src_info = meta_table
                .get(src_clean.to_lowercase().as_str())
                .ok()
                .flatten()
                .map(|v| v.value());

            if let Some((size, src_file_id)) = src_info {
                let dst_file_id = crate::vfs::node::hash_path_id(dst_clean);

                let cur_refs = ref_table
                    .get(src_file_id)
                    .ok()
                    .flatten()
                    .map(|v| v.value())
                    .unwrap_or(1);
                let _ = ref_table.insert(src_file_id, cur_refs + 1);
                let _ = parent_table.insert(dst_file_id, src_file_id);
                let _ = path_table.insert(dst_file_id, src_clean);
                let _ = meta_table.insert(dst_clean.to_lowercase().as_str(), (size, dst_file_id));
                ok = true;
            } else {
                // Scenario 2: src_path is a directory tree
                let prefix = format!("{}\\", src_clean.to_lowercase());
                let end_prefix = format!("{}\u{ffff}", prefix);

                let to_clone: Vec<(String, u64, u64)> = {
                    let mut list = Vec::new();
                    if let Ok(range) = meta_table.range(prefix.as_str()..end_prefix.as_str()) {
                        for kv in range.flatten() {
                            let path_str = kv.0.value().to_string();
                            let (size, file_id) = kv.1.value();
                            list.push((path_str, size, file_id));
                        }
                    }
                    list
                };

                if !to_clone.is_empty() {
                    for (child_src, size, src_file_id) in &to_clone {
                        if let Some(rel) = child_src.strip_prefix(&src_clean.to_lowercase()) {
                            let child_dst = format!("{}{}", dst_clean, rel);
                            let dst_file_id = crate::vfs::node::hash_path_id(&child_dst);

                            let cur_refs = ref_table
                                .get(*src_file_id)
                                .ok()
                                .flatten()
                                .map(|v| v.value())
                                .unwrap_or(1);
                            let _ = ref_table.insert(*src_file_id, cur_refs + 1);
                            let _ = parent_table.insert(dst_file_id, *src_file_id);
                            let _ = path_table.insert(dst_file_id, child_src.as_str());
                            let _ = meta_table
                                .insert(child_dst.to_lowercase().as_str(), (*size, dst_file_id));
                        }
                    }
                    ok = true;
                }
            }
        }

        if ok && write_txn.commit().is_ok() {
            return true;
        }
        false
    }

    pub fn get_clone_parent(&self, file_id: u64) -> Option<(u64, String)> {
        let read_txn = self.db.begin_read().ok()?;
        let parent_table = read_txn.open_table(CLONE_PARENT_TABLE).ok()?;
        let path_table = read_txn.open_table(PARENT_PATH_TABLE).ok()?;

        let parent_id = parent_table.get(file_id).ok().flatten()?.value();
        let parent_path = path_table.get(file_id).ok().flatten()?.value().to_string();

        Some((parent_id, parent_path))
    }

    pub fn is_chunk_modified(&self, file_id: u64, part_index: u64) -> bool {
        let read_txn = match self.db.begin_read() {
            Ok(txn) => txn,
            Err(_) => return true,
        };
        let table = match read_txn.open_table(MODIFIED_CHUNKS_TABLE) {
            Ok(t) => t,
            Err(_) => return true,
        };
        table
            .get((file_id, part_index))
            .ok()
            .flatten()
            .map(|v| v.value())
            .unwrap_or(false)
    }

    pub fn mark_chunk_modified(&self, file_id: u64, part_index: u64) {
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(MODIFIED_CHUNKS_TABLE) {
                let _ = table.insert((file_id, part_index), true);
            }
            let _ = write_txn.commit();
        }
    }

    pub fn release_file_reference(&self, file_id: u64) -> bool {
        if let Ok(write_txn) = self.db.begin_write() {
            let mut should_delete = true;
            if let Ok(mut ref_table) = write_txn.open_table(CLONE_REF_TABLE) {
                let current_refs = ref_table
                    .get(file_id)
                    .ok()
                    .flatten()
                    .map(|v| v.value())
                    .unwrap_or(1);
                if current_refs > 1 {
                    let _ = ref_table.insert(file_id, current_refs - 1);
                    should_delete = false;
                } else {
                    let _ = ref_table.remove(file_id);
                }
            }
            if let Ok(mut parent_table) = write_txn.open_table(CLONE_PARENT_TABLE) {
                let _ = parent_table.remove(file_id);
            }
            if let Ok(mut path_table) = write_txn.open_table(PARENT_PATH_TABLE) {
                let _ = path_table.remove(file_id);
            }
            let _ = write_txn.commit();
            return should_delete;
        }
        true
    }

    // =========================================================================
    // DYNAMIC CHUNK LOCATION TRACKING
    // =========================================================================

    pub fn get_chunk_location(&self, file_id: u64, part_index: u64) -> Option<u8> {
        let read_txn = self.db.begin_read().ok()?;
        let table = read_txn.open_table(CHUNK_LOC_TABLE).ok()?;
        table
            .get((file_id, part_index))
            .ok()
            .flatten()
            .map(|v| v.value())
    }

    pub fn set_chunk_location(&self, file_id: u64, part_index: u64, drive_idx: u8) {
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(CHUNK_LOC_TABLE) {
                let _ = table.insert((file_id, part_index), drive_idx);
            }
            let _ = write_txn.commit();
        }
    }

    pub fn remove_chunk_location(&self, file_id: u64, part_index: u64) {
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(CHUNK_LOC_TABLE) {
                let _ = table.remove((file_id, part_index));
            }
            let _ = write_txn.commit();
        }
    }

    // =========================================================================
    // CHECKSUMS, JBOD & HEATMAP
    // =========================================================================

    pub fn set_checksum(&self, file_id: u64, part_index: u64, hash: u64) {
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(CHECKSUM_TABLE) {
                let _ = table.insert((file_id, part_index), hash);
            }
            let _ = write_txn.commit();
        }
    }

    pub fn get_checksum(&self, file_id: u64, part_index: u64) -> Option<u64> {
        let read_txn = self.db.begin_read().ok()?;
        let table = read_txn.open_table(CHECKSUM_TABLE).ok()?;
        table
            .get((file_id, part_index))
            .ok()
            .flatten()
            .map(|v| v.value())
    }

    pub fn remove_checksum(&self, file_id: u64, part_index: u64) {
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(CHECKSUM_TABLE) {
                let _ = table.remove((file_id, part_index));
            }
            let _ = write_txn.commit();
        }
    }

    pub fn set_jbod(&self, path: &str, drive_idx: usize) {
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(JBOD_TABLE) {
                let _ = table.insert(path.to_lowercase().as_str(), drive_idx as u64);
            }
            let _ = write_txn.commit();
        }
    }

    pub fn get_jbod(&self, path: &str) -> Option<usize> {
        let read_txn = self.db.begin_read().ok()?;
        let table = read_txn.open_table(JBOD_TABLE).ok()?;
        table
            .get(path.to_lowercase().as_str())
            .ok()
            .flatten()
            .map(|v| v.value() as usize)
    }

    pub fn remove_jbod(&self, path: &str) {
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(JBOD_TABLE) {
                let _ = table.remove(path.to_lowercase().as_str());
            }
            let _ = write_txn.commit();
        }
    }

    pub fn increment_heat(&self, file_id: u64, part_index: u64) -> u32 {
        if let Ok(write_txn) = self.db.begin_write() {
            let mut new_heat = 0;
            if let Ok(mut table) = write_txn.open_table(HEAT_TABLE) {
                let current_heat = table
                    .get((file_id, part_index))
                    .ok()
                    .flatten()
                    .map(|v| v.value())
                    .unwrap_or(0);
                new_heat = current_heat.saturating_add(1);
                let _ = table.insert((file_id, part_index), new_heat);
            }
            let _ = write_txn.commit();
            return new_heat;
        }
        0
    }

    pub fn list_hot_chunks(&self, threshold: u32) -> Vec<(u64, u64, u32)> {
        let mut results = Vec::new();
        if let Ok(read_txn) = self.db.begin_read()
            && let Ok(table) = read_txn.open_table(HEAT_TABLE)
            && let Ok(iter) = table.iter()
        {
            for item in iter.flatten() {
                let (file_id, part_index) = item.0.value();
                let heat = item.1.value();
                if heat >= threshold {
                    results.push((file_id, part_index, heat));
                }
            }
        }
        results.sort_by_key(|r| std::cmp::Reverse(r.2));
        results
    }

    pub fn is_in_l2(&self, file_id: u64, part_index: u64) -> bool {
        let read_txn = match self.db.begin_read() {
            Ok(txn) => txn,
            Err(_) => return false,
        };
        let table = match read_txn.open_table(L2_TABLE) {
            Ok(t) => t,
            Err(_) => return false,
        };
        table
            .get((file_id, part_index))
            .ok()
            .flatten()
            .map(|v| v.value())
            .unwrap_or(false)
    }

    pub fn set_l2_flag(&self, file_id: u64, part_index: u64, in_l2: bool) {
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(L2_TABLE) {
                if in_l2 {
                    let _ = table.insert((file_id, part_index), true);
                } else {
                    let _ = table.remove((file_id, part_index));
                }
            }
            let _ = write_txn.commit();
        }
    }

    pub fn list_dir(&self, rel_path: &str) -> Vec<(String, bool, u64)> {
        let mut results = HashMap::new();
        let rel_lower = rel_path.to_lowercase();
        let prefix = if rel_lower.is_empty() {
            String::new()
        } else {
            format!("{}\\", rel_lower)
        };
        let end_prefix = format!("{}\u{ffff}", prefix);

        if let Ok(read_txn) = self.db.begin_read()
            && let Ok(table) = read_txn.open_table(META_TABLE)
            && let Ok(range) = table.range(prefix.as_str()..end_prefix.as_str())
        {
            for kv in range.flatten() {
                let key_str = kv.0.value();
                if let Some(remainder) = key_str.strip_prefix(&prefix) {
                    if let Some(slash_idx) = remainder.find('\\') {
                        let dir_name = &remainder[..slash_idx];
                        results.insert(dir_name.to_string(), (true, 0));
                    } else {
                        results.insert(remainder.to_string(), (false, kv.1.value().0));
                    }
                }
            }
        }
        results
            .into_iter()
            .map(|(name, (is_dir, size))| (name, is_dir, size))
            .collect()
    }
}
