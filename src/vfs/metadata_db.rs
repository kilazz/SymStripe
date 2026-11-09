use parking_lot::{Condvar, Mutex, RwLock};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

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

const BATCH_FLUSH_THRESHOLD: usize = 128;

enum DbMutation {
    SetMeta {
        path: String,
        size: u64,
        file_id: u64,
    },
    RemoveMeta {
        path: String,
    },
    SetJbod {
        path: String,
        drive_idx: u64,
    },
    RemoveJbod {
        path: String,
    },
    SetL2 {
        file_id: u64,
        part_index: u64,
        in_l2: bool,
    },
    SetChecksum {
        file_id: u64,
        part_index: u64,
        hash: u64,
    },
    RemoveChecksum {
        file_id: u64,
        part_index: u64,
    },
    MarkModified {
        file_id: u64,
        part_index: u64,
    },
    SetChunkLoc {
        file_id: u64,
        part_index: u64,
        drive_idx: u8,
    },
    RemoveChunkLoc {
        file_id: u64,
        part_index: u64,
    },
}

#[derive(Default)]
struct BatchState {
    pending_ops: Vec<DbMutation>,
    dirty_heat: HashSet<(u64, u64)>,
}

pub struct MetadataDb {
    db: Arc<Database>,
    batch_state: Arc<Mutex<BatchState>>,
    cond: Arc<Condvar>,
    stop: Arc<AtomicBool>,
    flusher_handle: Mutex<Option<std::thread::JoinHandle<()>>>,

    // High-concurrency In-Memory Read-Through Overlays (<15ns reads)
    meta_cache: RwLock<HashMap<String, Option<(u64, u64)>>>,
    jbod_cache: RwLock<HashMap<String, Option<usize>>>,
    heat_cache: Arc<RwLock<HashMap<(u64, u64), u32>>>,
    l2_cache: RwLock<HashMap<(u64, u64), bool>>,
    checksum_cache: RwLock<HashMap<(u64, u64), Option<u64>>>,
    modified_cache: RwLock<HashMap<(u64, u64), bool>>,
    chunk_loc_cache: RwLock<HashMap<(u64, u64), Option<u8>>>,
}

impl MetadataDb {
    pub fn new(path: &Path) -> Result<Self, redb::Error> {
        let db = Arc::new(Database::create(path.join("symstripe_vfs.redb"))?);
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

        let batch_state = Arc::new(Mutex::new(BatchState::default()));
        let cond = Arc::new(Condvar::new());
        let stop = Arc::new(AtomicBool::new(false));
        let heat_cache = Arc::new(RwLock::new(HashMap::new()));

        let db_clone = Arc::clone(&db);
        let batch_clone = Arc::clone(&batch_state);
        let cond_clone = Arc::clone(&cond);
        let stop_clone = Arc::clone(&stop);
        let heat_cache_clone = Arc::clone(&heat_cache);

        let flusher_handle = std::thread::Builder::new()
            .name("symstripe-redb-batcher".into())
            .spawn(move || {
                while !stop_clone.load(Ordering::Relaxed) {
                    {
                        let mut state = batch_clone.lock();
                        while state.pending_ops.is_empty()
                            && state.dirty_heat.is_empty()
                            && !stop_clone.load(Ordering::Relaxed)
                        {
                            cond_clone.wait_for(&mut state, Duration::from_millis(100));
                        }
                    }
                    if stop_clone.load(Ordering::Relaxed) {
                        break;
                    }
                    Self::flush_internal(&db_clone, &batch_clone, &heat_cache_clone);
                }
            })
            .expect("Failed to spawn redb flusher thread");

        Ok(Self {
            db,
            batch_state,
            cond,
            stop,
            flusher_handle: Mutex::new(Some(flusher_handle)),
            meta_cache: RwLock::new(HashMap::new()),
            jbod_cache: RwLock::new(HashMap::new()),
            heat_cache,
            l2_cache: RwLock::new(HashMap::new()),
            checksum_cache: RwLock::new(HashMap::new()),
            modified_cache: RwLock::new(HashMap::new()),
            chunk_loc_cache: RwLock::new(HashMap::new()),
        })
    }

    fn enqueue_mutation(&self, mutation: DbMutation) {
        let should_notify = {
            let mut state = self.batch_state.lock();
            state.pending_ops.push(mutation);
            state.pending_ops.len() >= BATCH_FLUSH_THRESHOLD
        };
        if should_notify {
            self.cond.notify_one();
        }
    }

    fn flush_internal(
        db: &Database,
        batch_state: &Mutex<BatchState>,
        heat_cache: &RwLock<HashMap<(u64, u64), u32>>,
    ) {
        let (ops, dirty_heat) = {
            let mut state = batch_state.lock();
            if state.pending_ops.is_empty() && state.dirty_heat.is_empty() {
                return;
            }
            (
                std::mem::take(&mut state.pending_ops),
                std::mem::take(&mut state.dirty_heat),
            )
        };
        Self::commit_batch(db, ops, dirty_heat, heat_cache);
    }

    fn commit_batch(
        db: &Database,
        ops: Vec<DbMutation>,
        dirty_heat: HashSet<(u64, u64)>,
        heat_cache: &RwLock<HashMap<(u64, u64), u32>>,
    ) {
        if ops.is_empty() && dirty_heat.is_empty() {
            return;
        }

        let Ok(write_txn) = db.begin_write() else {
            return;
        };

        {
            let mut meta_table = write_txn.open_table(META_TABLE).ok();
            let mut jbod_table = write_txn.open_table(JBOD_TABLE).ok();
            let mut heat_table = write_txn.open_table(HEAT_TABLE).ok();
            let mut l2_table = write_txn.open_table(L2_TABLE).ok();
            let mut checksum_table = write_txn.open_table(CHECKSUM_TABLE).ok();
            let mut modified_table = write_txn.open_table(MODIFIED_CHUNKS_TABLE).ok();
            let mut chunk_loc_table = write_txn.open_table(CHUNK_LOC_TABLE).ok();

            for op in ops {
                match op {
                    DbMutation::SetMeta {
                        path,
                        size,
                        file_id,
                    } => {
                        if let Some(t) = meta_table.as_mut() {
                            let _ = t.insert(path.as_str(), (size, file_id));
                        }
                    }
                    DbMutation::RemoveMeta { path } => {
                        if let Some(t) = meta_table.as_mut() {
                            let _ = t.remove(path.as_str());
                        }
                    }
                    DbMutation::SetJbod { path, drive_idx } => {
                        if let Some(t) = jbod_table.as_mut() {
                            let _ = t.insert(path.as_str(), drive_idx);
                        }
                    }
                    DbMutation::RemoveJbod { path } => {
                        if let Some(t) = jbod_table.as_mut() {
                            let _ = t.remove(path.as_str());
                        }
                    }
                    DbMutation::SetL2 {
                        file_id,
                        part_index,
                        in_l2,
                    } => {
                        if let Some(t) = l2_table.as_mut() {
                            if in_l2 {
                                let _ = t.insert((file_id, part_index), true);
                            } else {
                                let _ = t.remove((file_id, part_index));
                            }
                        }
                    }
                    DbMutation::SetChecksum {
                        file_id,
                        part_index,
                        hash,
                    } => {
                        if let Some(t) = checksum_table.as_mut() {
                            let _ = t.insert((file_id, part_index), hash);
                        }
                    }
                    DbMutation::RemoveChecksum {
                        file_id,
                        part_index,
                    } => {
                        if let Some(t) = checksum_table.as_mut() {
                            let _ = t.remove((file_id, part_index));
                        }
                    }
                    DbMutation::MarkModified {
                        file_id,
                        part_index,
                    } => {
                        if let Some(t) = modified_table.as_mut() {
                            let _ = t.insert((file_id, part_index), true);
                        }
                    }
                    DbMutation::SetChunkLoc {
                        file_id,
                        part_index,
                        drive_idx,
                    } => {
                        if let Some(t) = chunk_loc_table.as_mut() {
                            let _ = t.insert((file_id, part_index), drive_idx);
                        }
                    }
                    DbMutation::RemoveChunkLoc {
                        file_id,
                        part_index,
                    } => {
                        if let Some(t) = chunk_loc_table.as_mut() {
                            let _ = t.remove((file_id, part_index));
                        }
                    }
                }
            }

            if !dirty_heat.is_empty()
                && let Some(t) = heat_table.as_mut()
            {
                let cache = heat_cache.read();
                for key in dirty_heat {
                    if let Some(&heat) = cache.get(&key) {
                        let _ = t.insert(key, heat);
                    }
                }
            }
        }

        let _ = write_txn.commit();
    }

    /// Synchronously flushes all accumulated in-memory mutations into redb.
    pub fn flush_sync(&self) {
        Self::flush_internal(&self.db, &self.batch_state, &self.heat_cache);
    }

    pub fn get_meta(&self, path: &str) -> Option<(u64, u64)> {
        let key = path.to_lowercase();
        {
            let cache = self.meta_cache.read();
            if let Some(entry) = cache.get(&key) {
                return *entry;
            }
        }

        let val = (|| {
            let read_txn = self.db.begin_read().ok()?;
            let table = read_txn.open_table(META_TABLE).ok()?;
            table.get(key.as_str()).ok().flatten().map(|v| v.value())
        })();

        self.meta_cache.write().insert(key, val);
        val
    }

    pub fn set_meta(&self, path: &str, size: u64, file_id: u64) {
        let key = path.to_lowercase();
        self.meta_cache
            .write()
            .insert(key.clone(), Some((size, file_id)));
        self.enqueue_mutation(DbMutation::SetMeta {
            path: key,
            size,
            file_id,
        });
    }

    pub fn remove_meta(&self, path: &str) {
        let key = path.to_lowercase();
        self.meta_cache.write().insert(key.clone(), None);
        self.enqueue_mutation(DbMutation::RemoveMeta { path: key });
    }

    // =========================================================================
    // TRUE CHUNK-LEVEL COPY-ON-WRITE (CoW REFLINK)
    // =========================================================================

    pub fn create_reflink_clone(&self, src_path: &str, dst_path: &str) -> bool {
        self.flush_sync();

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
            self.meta_cache.write().clear();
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
        let key = (file_id, part_index);
        {
            let cache = self.modified_cache.read();
            if let Some(&modified) = cache.get(&key) {
                return modified;
            }
        }

        let val = (|| {
            let read_txn = self.db.begin_read().ok()?;
            let table = read_txn.open_table(MODIFIED_CHUNKS_TABLE).ok()?;
            table.get(key).ok().flatten().map(|v| v.value())
        })()
        .unwrap_or(false);

        self.modified_cache.write().insert(key, val);
        val
    }

    pub fn mark_chunk_modified(&self, file_id: u64, part_index: u64) {
        let key = (file_id, part_index);
        self.modified_cache.write().insert(key, true);
        self.enqueue_mutation(DbMutation::MarkModified {
            file_id,
            part_index,
        });
    }

    pub fn release_file_reference(&self, file_id: u64) -> bool {
        self.flush_sync();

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
        let key = (file_id, part_index);
        {
            let cache = self.chunk_loc_cache.read();
            if let Some(loc) = cache.get(&key) {
                return *loc;
            }
        }

        let val = (|| {
            let read_txn = self.db.begin_read().ok()?;
            let table = read_txn.open_table(CHUNK_LOC_TABLE).ok()?;
            table.get(key).ok().flatten().map(|v| v.value())
        })();

        self.chunk_loc_cache.write().insert(key, val);
        val
    }

    pub fn set_chunk_location(&self, file_id: u64, part_index: u64, drive_idx: u8) {
        let key = (file_id, part_index);
        self.chunk_loc_cache.write().insert(key, Some(drive_idx));
        self.enqueue_mutation(DbMutation::SetChunkLoc {
            file_id,
            part_index,
            drive_idx,
        });
    }

    pub fn remove_chunk_location(&self, file_id: u64, part_index: u64) {
        let key = (file_id, part_index);
        self.chunk_loc_cache.write().insert(key, None);
        self.enqueue_mutation(DbMutation::RemoveChunkLoc {
            file_id,
            part_index,
        });
    }

    // =========================================================================
    // CHECKSUMS, JBOD & HEATMAP
    // =========================================================================

    pub fn set_checksum(&self, file_id: u64, part_index: u64, hash: u64) {
        let key = (file_id, part_index);
        self.checksum_cache.write().insert(key, Some(hash));
        self.enqueue_mutation(DbMutation::SetChecksum {
            file_id,
            part_index,
            hash,
        });
    }

    pub fn get_checksum(&self, file_id: u64, part_index: u64) -> Option<u64> {
        let key = (file_id, part_index);
        {
            let cache = self.checksum_cache.read();
            if let Some(h) = cache.get(&key) {
                return *h;
            }
        }

        let val = (|| {
            let read_txn = self.db.begin_read().ok()?;
            let table = read_txn.open_table(CHECKSUM_TABLE).ok()?;
            table.get(key).ok().flatten().map(|v| v.value())
        })();

        self.checksum_cache.write().insert(key, val);
        val
    }

    pub fn remove_checksum(&self, file_id: u64, part_index: u64) {
        let key = (file_id, part_index);
        self.checksum_cache.write().insert(key, None);
        self.enqueue_mutation(DbMutation::RemoveChecksum {
            file_id,
            part_index,
        });
    }

    pub fn set_jbod(&self, path: &str, drive_idx: usize) {
        let key = path.to_lowercase();
        self.jbod_cache.write().insert(key.clone(), Some(drive_idx));
        self.enqueue_mutation(DbMutation::SetJbod {
            path: key,
            drive_idx: drive_idx as u64,
        });
    }

    pub fn get_jbod(&self, path: &str) -> Option<usize> {
        let key = path.to_lowercase();
        {
            let cache = self.jbod_cache.read();
            if let Some(idx) = cache.get(&key) {
                return *idx;
            }
        }

        let val = (|| {
            let read_txn = self.db.begin_read().ok()?;
            let table = read_txn.open_table(JBOD_TABLE).ok()?;
            table
                .get(key.as_str())
                .ok()
                .flatten()
                .map(|v| v.value() as usize)
        })();

        self.jbod_cache.write().insert(key, val);
        val
    }

    pub fn remove_jbod(&self, path: &str) {
        let key = path.to_lowercase();
        self.jbod_cache.write().insert(key.clone(), None);
        self.enqueue_mutation(DbMutation::RemoveJbod { path: key });
    }

    fn get_heat_from_db(&self, key: (u64, u64)) -> Option<u32> {
        let read_txn = self.db.begin_read().ok()?;
        let table = read_txn.open_table(HEAT_TABLE).ok()?;
        table.get(key).ok().flatten().map(|v| v.value())
    }

    pub fn get_heat(&self, file_id: u64, part_index: u64) -> u32 {
        let key = (file_id, part_index);
        if let Some(&h) = self.heat_cache.read().get(&key) {
            return h;
        }
        self.get_heat_from_db(key).unwrap_or(0)
    }

    /// Fast zero-disk in-memory heat counter increment.
    pub fn increment_heat(&self, file_id: u64, part_index: u64) -> u32 {
        let key = (file_id, part_index);
        let new_heat = {
            let mut cache = self.heat_cache.write();
            let entry = cache
                .entry(key)
                .or_insert_with(|| self.get_heat_from_db(key).unwrap_or(0));
            *entry = entry.saturating_add(1);
            *entry
        };

        {
            let mut state = self.batch_state.lock();
            state.dirty_heat.insert(key);
        }
        new_heat
    }

    pub fn list_hot_chunks(&self, threshold: u32) -> Vec<(u64, u64, u32)> {
        self.flush_sync();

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
        let key = (file_id, part_index);
        {
            let cache = self.l2_cache.read();
            if let Some(&in_l2) = cache.get(&key) {
                return in_l2;
            }
        }

        let val = (|| {
            let read_txn = self.db.begin_read().ok()?;
            let table = read_txn.open_table(L2_TABLE).ok()?;
            table.get(key).ok().flatten().map(|v| v.value())
        })()
        .unwrap_or(false);

        self.l2_cache.write().insert(key, val);
        val
    }

    pub fn set_l2_flag(&self, file_id: u64, part_index: u64, in_l2: bool) {
        let key = (file_id, part_index);
        self.l2_cache.write().insert(key, in_l2);
        self.enqueue_mutation(DbMutation::SetL2 {
            file_id,
            part_index,
            in_l2,
        });
    }

    pub fn list_dir(&self, rel_path: &str) -> Vec<(String, bool, u64)> {
        self.flush_sync();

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

impl Drop for MetadataDb {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.cond.notify_all();
        if let Some(h) = self.flusher_handle.lock().take() {
            let _ = h.join();
        }
        self.flush_sync();
    }
}
