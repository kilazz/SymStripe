use super::burst::BurstBufferManager;
use super::cache::{BufferPool, ShardedGlobalStripeCache as GlobalStripeCache};
use super::calibration::VfsLogCallback;
use super::compactor::CompactorWorker;
use super::io_engine::AsyncIoEngine;
use super::metadata_db::MetadataDb;
use super::node::{FileNode, PartKey, VfsCodec, hash_path_id};
use super::replication::ReplicationWorker;
use super::tiering::TieringWorker;
use crate::platform::platform_file_ops;
use crate::stripe_math::StripeConfig;
use crate::win32::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use walkdir::WalkDir;
use widestring::U16CStr;

pub const MIN_HDD_OPTIMAL_STRIPE_BYTES: u64 = 64 * 1024 * 1024;

/// Global atomic trigger for live UI topology refreshes
pub static POOL_TOPOLOGY_DIRTY: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug)]
pub struct MetaEntry {
    pub size: u64,
    pub file_id: u64,
}

pub fn is_vfs_internal_part(name: &str) -> bool {
    if name.starts_with(".symstripe") {
        return true;
    }
    if let Some(pos) = name.rfind(".part") {
        let suffix = &name[pos + 5..];
        if let Some(dot) = suffix.find('.') {
            let num_str = &suffix[..dot];
            let ext = &suffix[dot + 1..];
            if !num_str.is_empty()
                && num_str.chars().all(|c| c.is_ascii_digit())
                && matches!(ext, "lz4" | "zst" | "raw" | "patch")
            {
                return true;
            }
        }
    }
    false
}

pub struct SpindleThrottle {
    pub active: AtomicUsize,
    cv: Condvar,
    lock: Mutex<()>,
    max_concurrent: usize,
}

impl SpindleThrottle {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            active: AtomicUsize::new(0),
            cv: Condvar::new(),
            lock: Mutex::new(()),
            max_concurrent,
        }
    }

    pub fn acquire(&self) -> SpindleGuard<'_> {
        let mut g = self.lock.lock();
        while self.active.load(Ordering::Acquire) >= self.max_concurrent {
            self.cv.wait(&mut g);
        }
        self.active.fetch_add(1, Ordering::Release);
        SpindleGuard { throttle: self }
    }
}

pub struct SpindleGuard<'a> {
    throttle: &'a SpindleThrottle,
}

impl<'a> Drop for SpindleGuard<'a> {
    fn drop(&mut self) {
        self.throttle.active.fetch_sub(1, Ordering::Release);
        let _g = self.throttle.lock.lock();
        self.throttle.cv.notify_one();
    }
}

pub(crate) struct LoadingLeaderGuard {
    pub(crate) table: Arc<Mutex<HashMap<PartKey, Arc<Condvar>>>>,
    pub(crate) key: PartKey,
}

impl Drop for LoadingLeaderGuard {
    fn drop(&mut self) {
        let mut inflight = self.table.lock();
        if let Some(cv) = inflight.remove(&self.key) {
            cv.notify_all();
        }
    }
}

/// Sharded high-concurrency table for active virtual file nodes
pub struct ShardedFileNodes {
    shards: Vec<RwLock<HashMap<String, Arc<FileNode>>>>,
    shard_count: usize,
}

impl ShardedFileNodes {
    pub fn new(shard_count: usize) -> Self {
        let shards = (0..shard_count)
            .map(|_| RwLock::new(HashMap::new()))
            .collect();
        Self {
            shards,
            shard_count,
        }
    }

    #[inline]
    fn idx(&self, key: &str) -> usize {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut hasher);
        (hasher.finish() as usize) % self.shard_count
    }

    pub fn get_or_insert_with<F>(&self, key: String, f: F) -> Arc<FileNode>
    where
        F: FnOnce() -> Arc<FileNode>,
    {
        let idx = self.idx(&key);
        {
            let guard = self.shards[idx].read();
            if let Some(node) = guard.get(&key) {
                return node.clone();
            }
        }
        let mut guard = self.shards[idx].write();
        guard.entry(key).or_insert_with(f).clone()
    }

    pub fn remove(&self, key: &str) -> Option<Arc<FileNode>> {
        let idx = self.idx(key);
        self.shards[idx].write().remove(key)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        let idx = self.idx(key);
        self.shards[idx].read().contains_key(key)
    }

    pub fn values(&self) -> Vec<Arc<FileNode>> {
        let mut all = Vec::new();
        for shard in &self.shards {
            for node in shard.read().values() {
                all.push(node.clone());
            }
        }
        all
    }

    pub fn rename_key(&self, old_key: &str, new_key: String) {
        let old_idx = self.idx(old_key);
        let new_idx = self.idx(&new_key);
        if old_idx == new_idx {
            let mut guard = self.shards[old_idx].write();
            if let Some(node) = guard.remove(old_key) {
                guard.insert(new_key, node);
            }
        } else {
            let node = {
                let mut old_guard = self.shards[old_idx].write();
                old_guard.remove(old_key)
            };
            if let Some(node) = node {
                let mut new_guard = self.shards[new_idx].write();
                new_guard.insert(new_key, node);
            }
        }
    }
}

#[derive(Clone)]
pub struct SymStripePoolFs {
    pub members: Arc<Vec<PathBuf>>,
    pub policy: i32,
    pub stripe_config: Arc<RwLock<StripeConfig>>,
    pub custom_size_gb: u64,
    pub pool_codec: VfsCodec,
    pub tiered_storage: bool,
    pub logger: Option<VfsLogCallback>,
    pub meta_db: Arc<MetadataDb>,
    pub l2_cache_path: Option<PathBuf>,
    pub file_nodes: Arc<ShardedFileNodes>,
    pub global_cache: Arc<GlobalStripeCache>,
    pub buffer_pool: Arc<BufferPool>,
    pub prefetch_in_flight: Arc<Mutex<HashSet<PartKey>>>,
    pub in_flight_loads: Arc<Mutex<HashMap<PartKey, Arc<Condvar>>>>,
    pub pool_used_bytes: Arc<AtomicU64>,
    pub spindle_throttles: Arc<Vec<SpindleThrottle>>,
    pub io_engine: Arc<AsyncIoEngine>,
    pub burst_buffer: Arc<BurstBufferManager>,
    pub replication_worker: Arc<ReplicationWorker>,
    #[allow(dead_code)]
    pub tiering_worker: Arc<TieringWorker>,
    #[allow(dead_code)]
    pub compactor_worker: Arc<CompactorWorker>,
    pub topology_dirty: Arc<AtomicBool>,

    pub io_bytes: Arc<Vec<AtomicU64>>,
    pub io_max_latency_ms: Arc<Vec<AtomicU64>>,
    pub cache_hits: Arc<AtomicU64>,
    pub cache_misses: Arc<AtomicU64>,
    pub raw_bytes_written: Arc<AtomicU64>,
    pub compressed_bytes_written: Arc<AtomicU64>,
}

impl SymStripePoolFs {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        members: Vec<PathBuf>,
        policy: i32,
        stripe_size_bytes: u64,
        custom_size_gb: u64,
        codec_idx: i32,
        tiered_storage: bool,
        ram_cache_mb: u32,
        drive_weights: Option<Vec<usize>>,
        l2_cache_path: Option<PathBuf>,
        logger: Option<VfsLogCallback>,
    ) -> Self {
        let num_drives = members.len().max(1);
        let io_bytes = Arc::new(
            (0..num_drives)
                .map(|_| AtomicU64::new(0))
                .collect::<Vec<_>>(),
        );
        let io_max_latency_ms = Arc::new(
            (0..num_drives)
                .map(|_| AtomicU64::new(0))
                .collect::<Vec<_>>(),
        );

        let spindle_throttles = Arc::new(
            members
                .iter()
                .map(|m| {
                    let q_depth = platform_file_ops().get_optimal_queue_depth(m);
                    SpindleThrottle::new(q_depth)
                })
                .collect::<Vec<_>>(),
        );

        let effective_stripe = stripe_size_bytes.max(MIN_HDD_OPTIMAL_STRIPE_BYTES);
        let cache_budget_bytes = (ram_cache_mb as usize).max(512) * 1024 * 1024;

        let stripe_config = Arc::new(RwLock::new(if let Some(weights) = drive_weights {
            StripeConfig::new_weighted(effective_stripe, weights)
        } else {
            StripeConfig::new(effective_stripe, num_drives)
        }));

        let meta_db_path = members[0].clone();
        let meta_db = Arc::new(MetadataDb::new(&meta_db_path).expect("Failed to init Metadata DB"));

        if let Some(ref l2_path) = l2_cache_path {
            let _ = fs::create_dir_all(l2_path);
            if let Some(ref log) = logger {
                log(format!("L2 SSD Cache enabled at: {}", l2_path.display()));
            }
        }

        // Auto-migration from legacy .symstripe_meta to fast B-Tree redb
        if let Some(master) = members.first() {
            for entry in WalkDir::new(master).into_iter().filter_map(|e| e.ok()) {
                if let Ok(meta) = entry.metadata()
                    && meta.is_file()
                {
                    let name = entry.file_name().to_string_lossy();
                    if name.ends_with(".symstripe_meta")
                        && let Ok(s) = fs::read_to_string(entry.path())
                        && let Ok(rel) = entry.path().strip_prefix(master)
                    {
                        let clean = rel
                            .to_string_lossy()
                            .strip_suffix(".symstripe_meta")
                            .unwrap_or("")
                            .to_string();
                        let parts: Vec<&str> = s.trim().split(':').collect();
                        let size = parts
                            .first()
                            .and_then(|v| v.parse::<u64>().ok())
                            .unwrap_or(0);
                        let file_id = parts
                            .get(1)
                            .and_then(|v| v.parse::<u64>().ok())
                            .unwrap_or_else(|| hash_path_id(&clean));
                        meta_db.set_meta(&clean, size, file_id);
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }

        let mut initial_used: u64 = 0;
        for m in &members {
            for entry in WalkDir::new(m).into_iter().filter_map(|e| e.ok()) {
                if let Ok(meta) = entry.metadata()
                    && meta.is_file()
                {
                    let name = entry.file_name().to_string_lossy();
                    if !is_vfs_internal_part(&name) {
                        initial_used += meta.len();
                    }
                }
            }
        }

        let io_engine = AsyncIoEngine::new();
        io_engine.start_workers(4.min(num_drives * 2));

        if let Some(ref log) = logger {
            log(format!(
                "⚡ [I/O ACCELERATOR] Engine Backend: {}",
                io_engine.backend_name()
            ));
        }

        let member_count = members.len();
        let tiering_worker = Arc::new(TieringWorker::new(10));
        let compactor_worker = Arc::new(CompactorWorker::new(600));

        let burst_path = l2_cache_path.as_ref().map(|p| p.join(".symstripe_burst"));
        let burst_buffer = Arc::new(BurstBufferManager::new(burst_path));
        let replication_worker = Arc::new(ReplicationWorker::new());
        let topology_dirty = Arc::new(AtomicBool::new(false));

        let fs = Self {
            members: Arc::new(members),
            policy,
            stripe_config,
            custom_size_gb,
            pool_codec: VfsCodec::from_i32(codec_idx),
            tiered_storage,
            logger,
            meta_db,
            l2_cache_path,
            file_nodes: Arc::new(ShardedFileNodes::new(16)),
            global_cache: Arc::new(GlobalStripeCache::new(
                cache_budget_bytes,
                member_count.max(4),
            )),
            buffer_pool: Arc::new(BufferPool::new()),
            prefetch_in_flight: Arc::new(Mutex::new(HashSet::new())),
            in_flight_loads: Arc::new(Mutex::new(HashMap::new())),
            pool_used_bytes: Arc::new(AtomicU64::new(initial_used)),
            spindle_throttles,
            io_engine,
            burst_buffer: burst_buffer.clone(),
            replication_worker: replication_worker.clone(),
            tiering_worker: tiering_worker.clone(),
            compactor_worker: compactor_worker.clone(),
            topology_dirty,
            io_bytes,
            io_max_latency_ms,
            cache_hits: Arc::new(AtomicU64::new(0)),
            cache_misses: Arc::new(AtomicU64::new(0)),
            raw_bytes_written: Arc::new(AtomicU64::new(0)),
            compressed_bytes_written: Arc::new(AtomicU64::new(0)),
        };

        tiering_worker.start_background_thread(fs.clone());
        burst_buffer.start_flusher_thread(fs.clone());
        compactor_worker.start_background_thread(fs.clone());
        replication_worker.start_background_thread(fs.clone());

        fs
    }

    #[inline]
    pub fn map_part_to_drive(&self, file_id: u64, part_index: u64) -> usize {
        if let Some(d) = self.meta_db.get_chunk_location(file_id, part_index) {
            return d as usize;
        }
        self.stripe_config.read().map_part_to_drive(part_index)
    }

    #[inline]
    pub fn record_part_drive(&self, file_id: u64, part_index: u64, drive_idx: usize) {
        self.meta_db
            .set_chunk_location(file_id, part_index, drive_idx as u8);
    }

    pub fn update_dynamic_weights(&self, weights: Vec<usize>) {
        let mut sc = self.stripe_config.write();
        sc.update_weights(weights);
    }

    #[inline]
    pub fn mark_topology_dirty(&self) {
        self.topology_dirty.store(true, Ordering::Release);
        POOL_TOPOLOGY_DIRTY.store(true, Ordering::Release);
    }

    #[allow(dead_code)]
    pub fn trigger_compaction(&self) -> usize {
        self.compactor_worker.run_compaction_now(self)
    }

    #[inline]
    pub(crate) fn add_used_bytes(&self, val: u64) {
        self.pool_used_bytes.fetch_add(val, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn sub_used_bytes(&self, val: u64) {
        let _ = self
            .pool_used_bytes
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |x| {
                Some(x.saturating_sub(val))
            });
    }

    pub(crate) fn log(&self, msg: String) {
        if let Some(cb) = &self.logger {
            cb(msg);
        }
    }

    pub(crate) fn normalize_path(raw_path: &U16CStr) -> String {
        raw_path
            .to_string_lossy()
            .trim_start_matches('\\')
            .to_string()
    }

    pub(crate) fn read_meta_entry(&self, rel_path: &str) -> Option<MetaEntry> {
        self.meta_db
            .get_meta(rel_path)
            .map(|(size, file_id)| MetaEntry { size, file_id })
    }

    pub(crate) fn save_meta_entry(&self, rel_path: &str, size: u64, file_id: u64) {
        self.meta_db.set_meta(rel_path, size, file_id);
    }

    pub(crate) fn select_jbod_member(&self) -> usize {
        let mut best_idx = 0;
        let mut max_free = 0u64;
        for (idx, m) in self.members.iter().enumerate() {
            if let Some((free, _)) = platform_file_ops().get_disk_space(m)
                && free > max_free
            {
                max_free = free;
                best_idx = idx;
            }
        }
        best_idx
    }

    pub(crate) fn find_direct_files(&self, rel_path: &str) -> Vec<usize> {
        let mut found = Vec::new();
        for (idx, m) in self.members.iter().enumerate() {
            if m.join(rel_path).is_file() {
                found.push(idx);
            }
        }
        if found.is_empty()
            && let Some(idx) = self.meta_db.get_jbod(rel_path)
            && idx < self.members.len()
            && self.members[idx].join(rel_path).is_file()
        {
            found.push(idx);
        }
        found
    }

    pub(crate) fn get_or_create_file_node(
        &self,
        rel_path: &str,
        file_id: u64,
        is_striped: bool,
        present_on: Vec<usize>,
        file_codec: VfsCodec,
        initial_size: u64,
    ) -> Arc<FileNode> {
        let key = rel_path.to_lowercase();
        let node = self.file_nodes.get_or_insert_with(key, || {
            Arc::new(FileNode {
                file_id,
                rel_path: RwLock::new(rel_path.to_string()),
                is_striped,
                present_on,
                file_codec,
                file_size: Mutex::new(initial_size),
                dirty_parts: Mutex::new(HashSet::new()),
                is_modified: Mutex::new(false),
                open_handles: AtomicUsize::new(0),
                open_files: Mutex::new(HashMap::new()),
                last_accessed_part: AtomicU64::new(u64::MAX),
            })
        });
        node.open_handles.fetch_add(1, Ordering::Relaxed);
        node.clone()
    }

    pub(crate) fn get_or_open_direct_file(
        &self,
        node: &FileNode,
        drive_idx: usize,
    ) -> Option<Arc<File>> {
        let mut map = node.open_files.lock();
        if let Some(f) = map.get(&drive_idx) {
            return Some(Arc::clone(f));
        }

        let p = self.members[drive_idx].join(node.rel_path());
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(0x08000000)
            .open(&p)
            .or_else(|_| {
                OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                    .open(&p)
            })
            .ok()?;

        let arc_file = Arc::new(file);
        map.insert(drive_idx, Arc::clone(&arc_file));
        Some(arc_file)
    }

    pub(crate) fn get_l2_cache_path(&self, file_id: u64, part_index: u64) -> Option<PathBuf> {
        self.l2_cache_path
            .as_ref()
            .map(|base| base.join(format!("{}_{}.l2c", file_id, part_index)))
    }

    pub fn resolve_part_paths(
        &self,
        member_idx: usize,
        rel_path: &str,
        part_index: u64,
        ext: &str,
    ) -> (PathBuf, PathBuf) {
        let part_filename = format!("{}.part{}.{}", rel_path, part_index, ext);
        let store_path = self.members[member_idx]
            .join(".symstripe_store")
            .join(&part_filename);
        let legacy_path = self.members[member_idx].join(&part_filename);
        (store_path, legacy_path)
    }
}
