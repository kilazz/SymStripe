use super::node::{PartKey, VfsCodec};
use crossbeam_queue::ArrayQueue;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// Node of the doubly-linked list for the SIEVE queue.
struct SieveNode {
    part: Arc<RwLock<CachedPart>>,
    prev: Option<PartKey>,
    next: Option<PartKey>,
    visited: AtomicBool,
}

/// Cache shard based on the highly efficient SIEVE algorithm (NSDI '24).
///
/// How it works:
/// 1. New elements are inserted at the `head` of the queue with `visited = false`.
/// 2. On a Cache Hit, only `visited = true` is set — NO queue reorganizations ($O(1)$).
/// 3. Eviction (`hand`) scans from the `tail` towards the `head`:
///    - If `visited == true` -> reset to `false`, `hand` moves to `prev` (second chance).
///    - If `visited == false` -> candidate is immediately evicted (victim found).
pub struct CacheShard {
    entries: HashMap<PartKey, SieveNode>,
    head: Option<PartKey>,
    tail: Option<PartKey>,
    hand: Option<PartKey>,
    pub current_bytes: usize,
    pub max_bytes: usize,
}

impl CacheShard {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::with_capacity(max_bytes / (2 * 1024 * 1024)),
            head: None,
            tail: None,
            hand: None,
            current_bytes: 0,
            max_bytes,
        }
    }

    /// Detaches a node from the doubly-linked list by key
    fn detach(&mut self, key: &PartKey) {
        let (prev, next) = match self.entries.get(key) {
            Some(node) => (node.prev, node.next),
            None => return,
        };

        if let Some(p) = prev {
            if let Some(prev_node) = self.entries.get_mut(&p) {
                prev_node.next = next;
            }
        } else {
            self.head = next;
        }

        if let Some(n) = next {
            if let Some(next_node) = self.entries.get_mut(&n) {
                next_node.prev = prev;
            }
        } else {
            self.tail = prev;
        }
    }

    /// Pushes a node to the front of the list (Head = Most Recent)
    fn push_front(&mut self, key: PartKey, part: Arc<RwLock<CachedPart>>, visited: bool) {
        let old_head = self.head;
        let node = SieveNode {
            part,
            prev: None,
            next: old_head,
            visited: AtomicBool::new(visited),
        };

        self.entries.insert(key, node);

        if let Some(oh) = old_head {
            if let Some(oh_node) = self.entries.get_mut(&oh) {
                oh_node.prev = Some(key);
            }
        } else {
            self.tail = Some(key);
        }
        self.head = Some(key);
    }

    /// Fetches a block from the cache: true O(1) without mutating queue pointers
    pub fn get(&mut self, key: &PartKey) -> Option<Arc<RwLock<CachedPart>>> {
        let node = self.entries.get(key)?;
        node.visited.store(true, Ordering::Relaxed);
        node.part.read().referenced.store(true, Ordering::Relaxed);
        Some(node.part.clone())
    }

    /// Evicts one element following the SIEVE algorithm rules
    fn evict_one(&mut self) -> Option<(PartKey, Arc<RwLock<CachedPart>>)> {
        if self.entries.is_empty() {
            return None;
        }

        let mut curr_key = self.hand.or(self.tail)?;

        loop {
            let (is_visited, prev_key) = {
                let node = self.entries.get(&curr_key)?;
                (node.visited.load(Ordering::Relaxed), node.prev)
            };

            if is_visited {
                if let Some(node) = self.entries.get_mut(&curr_key) {
                    node.visited.store(false, Ordering::Relaxed);
                }
                curr_key = prev_key.or(self.tail)?;
            } else {
                let next_hand = prev_key.or(self.tail);
                self.hand = if next_hand == Some(curr_key) {
                    None
                } else {
                    next_hand
                };

                self.detach(&curr_key);
                let removed_node = self.entries.remove(&curr_key)?;
                return Some((curr_key, removed_node.part));
            }
        }
    }

    /// Inserts a new chunk into the SIEVE cache, triggering evictions if necessary
    pub fn insert_sieve(
        &mut self,
        key: PartKey,
        part: Arc<RwLock<CachedPart>>,
    ) -> Vec<(PartKey, Arc<RwLock<CachedPart>>)> {
        let part_len = part.read().data.len();
        let mut evicted = Vec::new();

        if self.entries.contains_key(&key) {
            self.remove(&key);
        }

        while self.current_bytes + part_len > self.max_bytes && !self.entries.is_empty() {
            if let Some((ev_key, ev_part)) = self.evict_one() {
                let ev_len = ev_part.read().data.len();
                self.current_bytes = self.current_bytes.saturating_sub(ev_len);
                evicted.push((ev_key, ev_part));
            } else {
                break;
            }
        }

        self.push_front(key, part, false);
        self.current_bytes = self.current_bytes.saturating_add(part_len);

        evicted
    }

    /// Re-inserts a dirty chunk back to the head of the cache in case of a disk write error
    pub fn reinsert_dirty(&mut self, key: PartKey, part: Arc<RwLock<CachedPart>>) {
        let len = part.read().data.len();
        if self.entries.contains_key(&key) {
            self.remove(&key);
        }
        self.push_front(key, part, true);
        self.current_bytes = self.current_bytes.saturating_add(len);
    }

    pub fn remove(&mut self, key: &PartKey) -> Option<Arc<RwLock<CachedPart>>> {
        if !self.entries.contains_key(key) {
            return None;
        }

        if self.hand == Some(*key) {
            let prev = self.entries.get(key).and_then(|n| n.prev);
            self.hand = prev.or(self.tail);
            if self.hand == Some(*key) {
                self.hand = None;
            }
        }

        self.detach(key);
        let removed = self.entries.remove(key)?;
        let len = removed.part.read().data.len();
        self.current_bytes = self.current_bytes.saturating_sub(len);
        Some(removed.part)
    }
}

/// Global sharded stripe cache utilizing the SIEVE algorithm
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

    #[inline]
    fn shard_idx(&self, key: &PartKey) -> usize {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        key.file_id.hash(&mut hasher);
        key.part_index.hash(&mut hasher);
        (hasher.finish() as usize) % self.shard_count
    }

    #[inline]
    pub fn shard(&self, key: &PartKey) -> &parking_lot::Mutex<CacheShard> {
        &self.shards[self.shard_idx(key)]
    }

    #[inline]
    pub fn lookup(&self, key: &PartKey) -> Option<Arc<RwLock<CachedPart>>> {
        self.shard(key).lock().get(key)
    }

    #[inline]
    pub fn insert(
        &self,
        key: PartKey,
        part: Arc<RwLock<CachedPart>>,
    ) -> Vec<(PartKey, Arc<RwLock<CachedPart>>)> {
        self.shard(&key).lock().insert_sieve(key, part)
    }

    #[inline]
    pub fn reinsert_dirty(&self, key: PartKey, part: Arc<RwLock<CachedPart>>) {
        self.shard(&key).lock().reinsert_dirty(key, part);
    }

    #[inline]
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
            let keys_to_remove: Vec<PartKey> = s
                .entries
                .iter()
                .filter_map(|(k, node)| if !f(k, &node.part) { Some(*k) } else { None })
                .collect();

            for k in keys_to_remove {
                if let Some(removed) = s.remove(&k) {
                    total_freed += removed.read().data.len();
                }
            }
        }
        total_freed
    }
}

// ============================================================================
// Lock-Free ABA-Proof MPMC BufferPool (Dmitry Vyukov Sequence ArrayQueue)
// ============================================================================

/// High-throughput lock-free buffer pool immune to the ABA problem.
/// Bounded capacities prevent runaway memory allocation during extreme I/O spikes.
pub struct BufferPool {
    pools: [ArrayQueue<Vec<u8>>; 3],
    sizes: [usize; 3],
}

impl BufferPool {
    pub fn new() -> Self {
        Self {
            pools: [
                ArrayQueue::new(64), // 4 MB tier: max 64 cached buffers (256 MB)
                ArrayQueue::new(16), // 16 MB tier: max 16 cached buffers (256 MB)
                ArrayQueue::new(8),  // 64 MB tier: max 8 cached buffers (512 MB)
            ],
            sizes: [4 * 1024 * 1024, 16 * 1024 * 1024, 64 * 1024 * 1024],
        }
    }

    /// Acquires a zero-initialized buffer from the pool or allocates a new one if empty.
    pub fn acquire(&self, size: usize) -> Vec<u8> {
        for (i, &pool_size) in self.sizes.iter().enumerate() {
            if size <= pool_size {
                if let Some(mut buf) = self.pools[i].pop() {
                    buf.resize(size, 0);
                    return buf;
                }
                return vec![0u8; size];
            }
        }
        vec![0u8; size]
    }

    /// Releases a buffer back into the pool. If the pool queue is full, the buffer
    /// is dropped immediately, returning memory to the mimalloc allocator.
    pub fn release(&self, mut buf: Vec<u8>) {
        let cap = buf.capacity();
        for (i, &pool_size) in self.sizes.iter().enumerate() {
            if cap >= pool_size && cap <= pool_size * 2 {
                buf.clear();
                let _ = self.pools[i].push(buf);
                return;
            }
        }
    }
}

impl Default for BufferPool {
    fn default() -> Self {
        Self::new()
    }
}
