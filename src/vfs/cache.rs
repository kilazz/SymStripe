use super::node::{PartKey, VfsCodec};
use parking_lot::RwLock;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// In-memory representation of an individual file stripe chunk.
pub struct CachedPart {
    pub data: Vec<u8>,
    pub dirty: bool,
    pub dirty_min: usize,
    pub dirty_max: usize,
    pub referenced: AtomicBool,
    pub codec: VfsCodec,
    pub rel_path: String,
    pub part_index: u64,
    pub file_id: u64,
}

/// 2Q Scan-Resistant Cache Shard:
/// Separates transient streaming reads (textures, audio) from long-term hot assets (shaders, indexes).
pub struct CacheShard {
    pub entries: HashMap<PartKey, Arc<RwLock<CachedPart>>>,

    /// A1_in: FIFO queue for probationary items (allocated ~25% of shard bytes)
    pub a1_in: VecDeque<PartKey>,

    /// Am: Protected LRU queue for verified frequent items (~75% of shard bytes)
    pub am: VecDeque<PartKey>,

    /// A1_out: Ghost key history (stores keys evicted from A1_in without payload)
    pub a1_out: VecDeque<PartKey>,

    pub current_bytes: usize,
    pub max_bytes: usize,
    pub a1_max_bytes: usize,
    pub a1_current_bytes: usize,
}

impl CacheShard {
    pub fn new(max_bytes: usize) -> Self {
        let a1_max_bytes = max_bytes / 4; // 25% probation window
        Self {
            entries: HashMap::with_capacity(max_bytes / (2 * 1024 * 1024)),
            a1_in: VecDeque::new(),
            am: VecDeque::new(),
            a1_out: VecDeque::with_capacity(512),
            current_bytes: 0,
            max_bytes,
            a1_max_bytes,
            a1_current_bytes: 0,
        }
    }

    /// O(1) Amortized 2Q Lookup with promotion
    pub fn get(&mut self, key: &PartKey) -> Option<Arc<RwLock<CachedPart>>> {
        let part_arc = self.entries.get(key)?.clone();

        // If present in Am: move to most-recently-used position in Am
        if let Some(pos) = self.am.iter().position(|k| k == key) {
            self.am.remove(pos);
            self.am.push_back(*key);
            part_arc
                .read()
                .referenced
                .store(true, std::sync::atomic::Ordering::Relaxed);
            return Some(part_arc);
        }

        // If present in probationary A1_in: promoted to Am upon second hit
        if let Some(pos) = self.a1_in.iter().position(|k| k == key) {
            self.a1_in.remove(pos);
            let part_len = part_arc.read().data.len();
            self.a1_current_bytes = self.a1_current_bytes.saturating_sub(part_len);
            self.am.push_back(*key);
            part_arc
                .read()
                .referenced
                .store(true, std::sync::atomic::Ordering::Relaxed);
            return Some(part_arc);
        }

        Some(part_arc)
    }

    /// Inserts a chunk into the 2Q cache, returning evicted candidates as (PartKey, Arc<RwLock<CachedPart>>)
    pub fn insert_2q(
        &mut self,
        key: PartKey,
        part: Arc<RwLock<CachedPart>>,
    ) -> Vec<(PartKey, Arc<RwLock<CachedPart>>)> {
        let part_len = part.read().data.len();
        let mut evicted = Vec::new();

        // Ensure total byte budget
        while self.current_bytes + part_len > self.max_bytes {
            // First check if probationary queue exceeded its 25% budget
            if self.a1_current_bytes > self.a1_max_bytes && !self.a1_in.is_empty() {
                if let Some(ev_key) = self.a1_in.pop_front()
                    && let Some(ev_part) = self.entries.remove(&ev_key)
                {
                    let ev_len = ev_part.read().data.len();
                    self.a1_current_bytes = self.a1_current_bytes.saturating_sub(ev_len);
                    self.current_bytes = self.current_bytes.saturating_sub(ev_len);
                    if self.a1_out.len() >= 512 {
                        self.a1_out.pop_front();
                    }
                    self.a1_out.push_back(ev_key);
                    evicted.push((ev_key, ev_part));
                }
            } else if let Some(ev_key) = self.am.pop_front() {
                // Evict LRU from protected queue Am
                if let Some(ev_part) = self.entries.remove(&ev_key) {
                    let ev_len = ev_part.read().data.len();
                    self.current_bytes = self.current_bytes.saturating_sub(ev_len);
                    evicted.push((ev_key, ev_part));
                }
            } else if let Some(ev_key) = self.a1_in.pop_front()
                && let Some(ev_part) = self.entries.remove(&ev_key)
            {
                let ev_len = ev_part.read().data.len();
                self.a1_current_bytes = self.a1_current_bytes.saturating_sub(ev_len);
                self.current_bytes = self.current_bytes.saturating_sub(ev_len);
                evicted.push((ev_key, ev_part));
            } else {
                break;
            }
        }

        // Check if key was in ghost queue (proven second reference)
        if let Some(pos) = self.a1_out.iter().position(|k| k == &key) {
            self.a1_out.remove(pos);
            self.am.push_back(key);
        } else {
            self.a1_in.push_back(key);
            self.a1_current_bytes = self.a1_current_bytes.saturating_add(part_len);
        }

        self.current_bytes = self.current_bytes.saturating_add(part_len);
        self.entries.insert(key, part);

        evicted
    }

    /// Re-inserts a dirty chunk that failed disk eviction back into protected queue Am
    /// to guarantee zero data loss.
    pub fn reinsert_dirty(&mut self, key: PartKey, part: Arc<RwLock<CachedPart>>) {
        let len = part.read().data.len();
        self.current_bytes = self.current_bytes.saturating_add(len);
        self.am.push_back(key);
        self.entries.insert(key, part);
    }

    pub fn remove(&mut self, key: &PartKey) -> Option<Arc<RwLock<CachedPart>>> {
        let part = self.entries.remove(key);
        if let Some(ref p) = part {
            let len = p.read().data.len();
            self.current_bytes = self.current_bytes.saturating_sub(len);
            if let Some(pos) = self.a1_in.iter().position(|k| k == key) {
                self.a1_in.remove(pos);
                self.a1_current_bytes = self.a1_current_bytes.saturating_sub(len);
            }
            if let Some(pos) = self.am.iter().position(|k| k == key) {
                self.am.remove(pos);
            }
            if let Some(pos) = self.a1_out.iter().position(|k| k == key) {
                self.a1_out.remove(pos);
            }
        }
        part
    }
}

/// Global byte-bounded 2Q Cache shared across all virtual filesystem worker threads.
pub struct ShardedGlobalStripeCache {
    shards: Vec<parking_lot::Mutex<CacheShard>>,
    shard_count: usize,
}

impl ShardedGlobalStripeCache {
    pub fn new(total_bytes: usize, shard_count: usize) -> Self {
        let per_shard = total_bytes / shard_count.max(1);
        let shards = (0..shard_count.max(1))
            .map(|_| parking_lot::Mutex::new(CacheShard::new(per_shard)))
            .collect();
        Self {
            shards,
            shard_count: shard_count.max(1),
        }
    }

    fn shard_idx(&self, key: &PartKey) -> usize {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        key.file_id.hash(&mut hasher);
        key.part_index.hash(&mut hasher);
        (hasher.finish() as usize) % self.shard_count
    }

    pub fn shard(&self, key: &PartKey) -> &parking_lot::Mutex<CacheShard> {
        &self.shards[self.shard_idx(key)]
    }

    pub fn lookup(&self, key: &PartKey) -> Option<Arc<RwLock<CachedPart>>> {
        self.shard(key).lock().get(key)
    }

    pub fn insert(
        &self,
        key: PartKey,
        part: Arc<RwLock<CachedPart>>,
    ) -> Vec<(PartKey, Arc<RwLock<CachedPart>>)> {
        self.shard(&key).lock().insert_2q(key, part)
    }

    pub fn reinsert_dirty(&self, key: PartKey, part: Arc<RwLock<CachedPart>>) {
        self.shard(&key).lock().reinsert_dirty(key, part);
    }

    pub fn remove(&self, key: &PartKey) -> Option<Arc<RwLock<CachedPart>>> {
        self.shard(key).lock().remove(key)
    }

    pub fn retain_all_shards<F>(&self, f: F) -> usize
    where
        F: Fn(&PartKey, &Arc<RwLock<CachedPart>>) -> bool,
    {
        let mut total_freed = 0usize;
        for shard in &self.shards {
            let mut s = shard.lock();
            let mut freed = 0usize;
            s.entries.retain(|k, v| {
                if f(k, v) {
                    true
                } else {
                    let len = v.read().data.len();
                    freed += len;
                    false
                }
            });
            s.current_bytes = s.current_bytes.saturating_sub(freed);
            let keep_keys: Vec<PartKey> = s.entries.keys().copied().collect();
            s.a1_in.retain(|k| keep_keys.contains(k));
            s.am.retain(|k| keep_keys.contains(k));
            total_freed += freed;
        }
        total_freed
    }
}

/// Recyclable memory buffer pool categorized by size class (4 MB, 16 MB, 64 MB).
pub struct BufferPool {
    pools: [parking_lot::Mutex<Vec<Vec<u8>>>; 3],
    sizes: [usize; 3],
}

impl BufferPool {
    pub fn new() -> Self {
        Self {
            pools: [
                parking_lot::Mutex::new(Vec::with_capacity(16)), // 4 MB
                parking_lot::Mutex::new(Vec::with_capacity(16)), // 16 MB
                parking_lot::Mutex::new(Vec::with_capacity(8)),  // 64 MB
            ],
            sizes: [4 * 1024 * 1024, 16 * 1024 * 1024, 64 * 1024 * 1024],
        }
    }

    pub fn acquire(&self, size: usize) -> Vec<u8> {
        for (i, &pool_size) in self.sizes.iter().enumerate() {
            if size <= pool_size {
                if let Some(mut buf) = self.pools[i].lock().pop() {
                    buf.resize(size, 0);
                    return buf;
                }
                return vec![0u8; size];
            }
        }
        vec![0u8; size]
    }

    pub fn release(&self, mut buf: Vec<u8>) {
        let cap = buf.capacity();
        for (i, &pool_size) in self.sizes.iter().enumerate() {
            if cap >= pool_size && cap <= pool_size * 2 {
                let mut pool = self.pools[i].lock();
                if pool.len() < 16 {
                    buf.clear();
                    pool.push(buf);
                    return;
                }
            }
        }
    }
}

impl Default for BufferPool {
    fn default() -> Self {
        Self::new()
    }
}
