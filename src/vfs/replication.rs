use super::fs::SymStripePoolFs;
use crate::win32::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::os::windows::fs::FileExt;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

/// Maximum pending replication slices in memory before backpressure pauses the writer.
/// 64 chunks * 4 MB = max ~256 MB RAM buffer during heavy write spikes.
const MAX_PENDING_TASKS: usize = 64;

pub struct ReplicationTask {
    pub rel_path: String,
    pub write_offset: u64,
    pub payload: Vec<u8>,
    pub target_drive_indices: Vec<usize>,
}

pub struct ReplicationWorker {
    queue: Arc<Mutex<VecDeque<ReplicationTask>>>,
    not_empty_cv: Arc<Condvar>,
    not_full_cv: Arc<Condvar>,
    stop_signal: Arc<AtomicBool>,
    worker_handle: Mutex<Option<JoinHandle<()>>>,
}

impl ReplicationWorker {
    pub fn new() -> Self {
        Self {
            queue: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_PENDING_TASKS))),
            not_empty_cv: Arc::new(Condvar::new()),
            not_full_cv: Arc::new(Condvar::new()),
            stop_signal: Arc::new(AtomicBool::new(false)),
            worker_handle: Mutex::new(None),
        }
    }

    /// Enqueues a replica write slice. If the queue is saturated, throttles the caller
    /// to avoid OOM when fast NVMe outpaces slow HDD.
    pub fn enqueue(&self, task: ReplicationTask) {
        let mut q = self.queue.lock();
        while q.len() >= MAX_PENDING_TASKS && !self.stop_signal.load(Ordering::Relaxed) {
            self.not_full_cv.wait(&mut q);
        }
        q.push_back(task);
        self.not_empty_cv.notify_one();
    }

    /// Starts the background replication worker thread
    pub fn start_background_thread(&self, fs: SymStripePoolFs) {
        let queue = Arc::clone(&self.queue);
        let not_empty_cv = Arc::clone(&self.not_empty_cv);
        let not_full_cv = Arc::clone(&self.not_full_cv);
        let stop_signal = Arc::clone(&self.stop_signal);

        let handle = thread::spawn(move || {
            loop {
                let task = {
                    let mut q = queue.lock();
                    while q.is_empty() && !stop_signal.load(Ordering::Relaxed) {
                        not_empty_cv.wait(&mut q);
                    }
                    if q.is_empty() && stop_signal.load(Ordering::Relaxed) {
                        break;
                    }
                    let t = q.pop_front();
                    not_full_cv.notify_one();
                    t
                };

                if let Some(task) = task {
                    for &replica_idx in &task.target_drive_indices {
                        let _guard = fs.spindle_throttles[replica_idx].acquire();
                        let p_replica = fs.members[replica_idx].join(&task.rel_path);

                        if let Some(parent) = p_replica.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }

                        if let Ok(replica_file) = OpenOptions::new()
                            .read(true)
                            .write(true)
                            .create(true)
                            .truncate(false)
                            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                            .open(&p_replica)
                            && replica_file
                                .seek_write(&task.payload, task.write_offset)
                                .is_ok()
                            && let Some(counter) = fs.io_bytes.get(replica_idx)
                        {
                            counter.fetch_add(task.payload.len() as u64, Ordering::Relaxed);
                        }
                    }
                }
            }
        });

        *self.worker_handle.lock() = Some(handle);
    }

    /// Stops the worker and drains all remaining replication writes to disk.
    pub fn stop(&self) {
        self.stop_signal.store(true, Ordering::Relaxed);
        self.not_empty_cv.notify_all();
        self.not_full_cv.notify_all();

        if let Some(handle) = self.worker_handle.lock().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ReplicationWorker {
    fn drop(&mut self) {
        self.stop();
    }
}
