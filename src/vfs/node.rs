use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use winfsp::filesystem::DirBuffer;
use xxhash_rust::xxh3::xxh3_64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VfsCodec {
    Lz4 = 0,
    Zstd = 1,
    Store = 2,
}

impl VfsCodec {
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Zstd,
            2 => Self::Store,
            _ => Self::Lz4,
        }
    }
}

/// Computes a 64-bit non-cryptographic hash for stable relative path identifiers.
#[inline]
pub fn hash_path_id(rel_path: &str) -> u64 {
    let lower = rel_path.to_lowercase();
    xxh3_64(lower.as_bytes())
}

/// Unique cache key for an individual stripe chunk based on invariant file_id and block index.
#[derive(Hash, PartialEq, Eq, Clone, Copy, Debug)]
pub struct PartKey {
    pub file_id: u64,
    pub part_index: u64,
}

/// Active in-memory inode representation for an opened virtual filesystem node.
pub struct FileNode {
    /// Invariant numeric file identifier: remains unchanged during renames.
    pub file_id: u64,
    pub rel_path: RwLock<String>,
    pub is_striped: bool,
    pub present_on: Vec<usize>,
    pub file_codec: VfsCodec,
    pub file_size: Mutex<u64>,
    pub dirty_parts: Mutex<HashSet<u64>>,
    pub is_modified: Mutex<bool>,
    pub open_handles: AtomicUsize,

    /// Persistent handle cache: avoids kernel transitions for direct, unstriped files.
    pub open_files: Mutex<HashMap<usize, Arc<File>>>,

    /// Markov chain prefetch predictor states.
    pub last_accessed_part: std::sync::atomic::AtomicU64,
    pub predictive_transitions: Mutex<HashMap<u64, u64>>,
}

impl FileNode {
    pub fn rel_path(&self) -> String {
        self.rel_path.read().clone()
    }
}

/// Per-handle open context created during WinFsp Create/Open dispatch.
pub struct PoolFileHandle {
    pub is_dir: bool,
    pub rel_path: RwLock<String>,
    pub node: Option<Arc<FileNode>>,
    pub dir_buffer: Mutex<DirBuffer>,
    pub delete_on_close: Mutex<bool>,
}

impl PoolFileHandle {
    pub fn rel_path(&self) -> String {
        self.rel_path.read().clone()
    }
}
