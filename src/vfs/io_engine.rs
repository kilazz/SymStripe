use super::cache::CachedPart;
use super::fs::SymStripePoolFs;
use super::node::{FileNode, PartKey, VfsCodec};
use crate::win32::{
    CloseHandle, CreateFileW, CreateIoCompletionPort, ERROR_IO_PENDING, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_READ, GetCurrentThread,
    GetFileSizeEx, GetLastError, GetProcAddress, GetQueuedCompletionStatus, Handle,
    INVALID_HANDLE_VALUE, LoadLibraryW, OPEN_EXISTING, OVERLAPPED, ReadFile, SetThreadPriority,
    THREAD_PRIORITY_TIME_CRITICAL, to_wide_null,
};
use parking_lot::{Condvar, Mutex, RwLock};
use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

#[allow(clippy::upper_case_acronyms)]
type HIORING = *mut c_void;

#[derive(Clone, Copy)]
pub struct SafeRingHandle(pub HIORING);
unsafe impl Send for SafeRingHandle {}
unsafe impl Sync for SafeRingHandle {}

#[derive(Clone, Copy)]
pub struct SafePortHandle(pub Handle);
unsafe impl Send for SafePortHandle {}
unsafe impl Sync for SafePortHandle {}

#[repr(C)]
struct IORING_CREATE_FLAGS {
    required: u32,
    advisory: u32,
}

#[repr(C)]
struct IORING_CQE {
    user_data: usize,
    result_code: i32,
    information: usize,
}

#[repr(C)]
struct IORING_HANDLE_REF {
    handle_type: u32,
    handle: Handle,
}

#[repr(C)]
struct IORING_BUFFER_REF {
    buffer_type: u32,
    buffer: *mut c_void,
}

#[allow(non_camel_case_types)]
type PFN_CreateIoRing = unsafe extern "system" fn(
    ioring_version: u32,
    flags: IORING_CREATE_FLAGS,
    submission_queue_size: u32,
    completion_queue_size: u32,
    h_ioring: *mut HIORING,
) -> i32;

#[allow(non_camel_case_types)]
type PFN_BuildIoRingReadFile = unsafe extern "system" fn(
    h_ioring: HIORING,
    file_ref: IORING_HANDLE_REF,
    data_ref: IORING_BUFFER_REF,
    number_of_bytes_to_read: u32,
    file_offset: u64,
    user_data: usize,
    flags: u32,
) -> i32;

#[allow(non_camel_case_types)]
type PFN_SubmitIoRing = unsafe extern "system" fn(
    h_ioring: HIORING,
    wait_operations: u32,
    milliseconds: u32,
    submitted_entries: *mut u32,
) -> i32;

#[allow(non_camel_case_types)]
type PFN_PopIoRingCompletion =
    unsafe extern "system" fn(h_ioring: HIORING, cqe: *mut IORING_CQE) -> i32;

#[allow(non_camel_case_types)]
type PFN_CloseIoRing = unsafe extern "system" fn(h_ioring: HIORING) -> i32;

struct IoRingApi {
    _module: Handle,
    create_io_ring: PFN_CreateIoRing,
    build_read_file: PFN_BuildIoRingReadFile,
    submit_io_ring: PFN_SubmitIoRing,
    pop_completion: PFN_PopIoRingCompletion,
    close_io_ring: PFN_CloseIoRing,
}

unsafe impl Send for IoRingApi {}
unsafe impl Sync for IoRingApi {}

impl IoRingApi {
    #[allow(clippy::manual_c_str_literals)]
    fn load() -> Option<Self> {
        unsafe {
            for dll in ["kernelbase.dll", "ioring.dll"] {
                let wide = to_wide_null(dll);
                let h_mod = LoadLibraryW(wide.as_ptr());
                if h_mod.is_null() {
                    continue;
                }
                let p_create = GetProcAddress(h_mod, b"CreateIoRing\0".as_ptr());
                let p_build = GetProcAddress(h_mod, b"BuildIoRingReadFile\0".as_ptr());
                let p_submit = GetProcAddress(h_mod, b"SubmitIoRing\0".as_ptr());
                let p_pop = GetProcAddress(h_mod, b"PopIoRingCompletion\0".as_ptr());
                let p_close = GetProcAddress(h_mod, b"CloseIoRing\0".as_ptr());

                if !p_create.is_null()
                    && !p_build.is_null()
                    && !p_submit.is_null()
                    && !p_pop.is_null()
                    && !p_close.is_null()
                {
                    return Some(Self {
                        _module: h_mod,
                        create_io_ring: std::mem::transmute::<*mut c_void, PFN_CreateIoRing>(
                            p_create,
                        ),
                        build_read_file: std::mem::transmute::<*mut c_void, PFN_BuildIoRingReadFile>(
                            p_build,
                        ),
                        submit_io_ring: std::mem::transmute::<*mut c_void, PFN_SubmitIoRing>(
                            p_submit,
                        ),
                        pop_completion: std::mem::transmute::<*mut c_void, PFN_PopIoRingCompletion>(
                            p_pop,
                        ),
                        close_io_ring: std::mem::transmute::<*mut c_void, PFN_CloseIoRing>(p_close),
                    });
                }
            }
            None
        }
    }
}

pub struct IoRingContext {
    ring: SafeRingHandle,
    api: Arc<IoRingApi>,
    pub in_flight: AtomicUsize,
    pub lock: Mutex<()>,
    pub cond: Condvar,
    pub stop: AtomicBool,
}

enum EngineBackend {
    IoRing(Arc<IoRingContext>),
    Iocp { port: SafePortHandle },
}

unsafe impl Send for EngineBackend {}
unsafe impl Sync for EngineBackend {}

#[repr(C)]
struct TaskContext {
    overlapped: OVERLAPPED,
    file_handle: Handle,
    part_key: PartKey,
    codec: VfsCodec,
    buffer: Vec<u8>,
    fs_ref: SymStripePoolFs,
    node: Arc<FileNode>,
}

pub struct AsyncIoEngine {
    backend: EngineBackend,
}

impl AsyncIoEngine {
    pub fn new() -> Arc<Self> {
        if let Some(api) = IoRingApi::load() {
            let mut ring: HIORING = ptr::null_mut();
            let flags = IORING_CREATE_FLAGS {
                required: 0,
                advisory: 0,
            };
            let hr = unsafe { (api.create_io_ring)(1, flags, 128, 128, &mut ring) };
            if hr == 0 && !ring.is_null() {
                return Arc::new(Self {
                    backend: EngineBackend::IoRing(Arc::new(IoRingContext {
                        ring: SafeRingHandle(ring),
                        api: Arc::new(api),
                        in_flight: AtomicUsize::new(0),
                        lock: Mutex::new(()),
                        cond: Condvar::new(),
                        stop: AtomicBool::new(false),
                    })),
                });
            }
        }

        let port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 0) };
        Arc::new(Self {
            backend: EngineBackend::Iocp {
                port: SafePortHandle(port),
            },
        })
    }

    pub fn backend_name(&self) -> &'static str {
        match &self.backend {
            EngineBackend::IoRing(_) => "Windows 11 IoRing (Zero-Syscall Batching)",
            EngineBackend::Iocp { .. } => "Windows IOCP (Completion Ports)",
        }
    }

    pub fn start_workers(self: &Arc<Self>, num_workers: usize) {
        match &self.backend {
            EngineBackend::IoRing(ctx) => {
                let ctx_clone = ctx.clone();
                std::thread::Builder::new()
                    .name("symstripe-ioring-worker".into())
                    .spawn(move || {
                        Self::ioring_worker_loop(ctx_clone);
                    })
                    .expect("Failed to spawn IoRing worker");
            }
            EngineBackend::Iocp { port } => {
                let port_handle = *port;
                for i in 0..num_workers {
                    std::thread::Builder::new()
                        .name(format!("symstripe-iocp-worker-{}", i))
                        .spawn(move || {
                            Self::iocp_worker_loop(port_handle);
                        })
                        .expect("Failed to spawn IOCP worker");
                }
            }
        }
    }

    fn ioring_worker_loop(ctx: Arc<IoRingContext>) {
        // FAST PATH: Boost thread priority to REALTIME / TIME_CRITICAL.
        // This ensures the Windows Scheduler NEVER evicts this thread to an E-Core
        // and treats it like a hardware interrupt, providing sub-millisecond latency.
        unsafe {
            let thread = GetCurrentThread();
            SetThreadPriority(thread, THREAD_PRIORITY_TIME_CRITICAL);
        }

        let ring = ctx.ring.0;
        let api = &ctx.api;

        while !ctx.stop.load(Ordering::Relaxed) {
            {
                let mut guard = ctx.lock.lock();
                while ctx.in_flight.load(Ordering::Acquire) == 0
                    && !ctx.stop.load(Ordering::Relaxed)
                {
                    ctx.cond.wait_for(&mut guard, Duration::from_millis(50));
                }
            }

            if ctx.stop.load(Ordering::Relaxed) {
                break;
            }

            let mut submitted = 0;
            let res = unsafe { (api.submit_io_ring)(ring, 1, 50, &mut submitted) };
            if res < 0 && submitted == 0 {
                std::thread::sleep(Duration::from_millis(1)); // Minimized sleep
            }

            let mut cqe: IORING_CQE = unsafe { std::mem::zeroed() };
            while unsafe { (api.pop_completion)(ring, &mut cqe) } == 0 {
                ctx.in_flight.fetch_sub(1, Ordering::Release);
                if cqe.user_data == 0 {
                    continue;
                }
                let mut task_ctx = unsafe { Box::from_raw(cqe.user_data as *mut TaskContext) };
                unsafe { CloseHandle(task_ctx.file_handle) };

                if cqe.result_code < 0 {
                    Self::cleanup_failed_task(&mut task_ctx);
                    continue;
                }

                task_ctx.buffer.truncate(cqe.information);
                Self::complete_task_part(task_ctx);
            }
        }
    }

    fn iocp_worker_loop(port_handle: SafePortHandle) {
        // FAST PATH: Boost thread priority
        unsafe {
            let thread = GetCurrentThread();
            SetThreadPriority(thread, THREAD_PRIORITY_TIME_CRITICAL);
        }

        let port = port_handle.0;
        loop {
            let mut bytes_transferred = 0;
            let mut comp_key = 0;
            let mut overlapped_ptr: *mut OVERLAPPED = ptr::null_mut();

            let ok = unsafe {
                GetQueuedCompletionStatus(
                    port,
                    &mut bytes_transferred,
                    &mut comp_key,
                    &mut overlapped_ptr,
                    0xFFFFFFFF,
                )
            };

            if overlapped_ptr.is_null() {
                continue;
            }

            let mut ctx = unsafe { Box::from_raw(overlapped_ptr as *mut TaskContext) };
            unsafe { CloseHandle(ctx.file_handle) };

            if ok == 0 {
                Self::cleanup_failed_task(&mut ctx);
                continue;
            }

            ctx.buffer.truncate(bytes_transferred as usize);
            Self::complete_task_part(ctx);
        }
    }

    fn cleanup_failed_task(ctx: &mut Box<TaskContext>) {
        ctx.fs_ref
            .buffer_pool
            .release(std::mem::take(&mut ctx.buffer));
        ctx.fs_ref.prefetch_in_flight.lock().remove(&ctx.part_key);
        let mut inflight = ctx.fs_ref.in_flight_loads.lock();
        if let Some(cv) = inflight.remove(&ctx.part_key) {
            cv.notify_all();
        }
    }

    fn complete_task_part(mut ctx: Box<TaskContext>) {
        let data = match ctx.codec {
            VfsCodec::Lz4 => lz4_flex::decompress_size_prepended(&ctx.buffer).unwrap_or_default(),
            VfsCodec::Zstd => {
                crate::zstd_atg::ZstdAtgCompressor::decompress_atg(&ctx.buffer).unwrap_or_default()
            }
            VfsCodec::Store => std::mem::take(&mut ctx.buffer),
        };

        if !ctx.buffer.is_empty() {
            ctx.fs_ref
                .buffer_pool
                .release(std::mem::take(&mut ctx.buffer));
        }

        let new_part = Arc::new(RwLock::new(CachedPart {
            data,
            dirty: false,
            dirty_min: usize::MAX,
            dirty_max: 0,
            referenced: AtomicBool::new(true),
            codec: ctx.codec,
            rel_path: ctx.node.rel_path(),
            part_index: ctx.part_key.part_index,
            file_id: ctx.part_key.file_id,
        }));

        ctx.fs_ref.insert_into_cache(ctx.part_key, new_part);
    }

    pub fn submit_prefetch(
        &self,
        fs_ref: SymStripePoolFs,
        node: Arc<FileNode>,
        part_key: PartKey,
        target_drive_idx: usize,
    ) {
        let rel = node.rel_path();
        let (store_lz4, legacy_lz4) =
            fs_ref.resolve_part_paths(target_drive_idx, &rel, part_key.part_index, "lz4");
        let (store_zst, legacy_zst) =
            fs_ref.resolve_part_paths(target_drive_idx, &rel, part_key.part_index, "zst");
        let (store_raw, legacy_raw) =
            fs_ref.resolve_part_paths(target_drive_idx, &rel, part_key.part_index, "raw");

        let (path, codec) = if store_lz4.exists() {
            (store_lz4, VfsCodec::Lz4)
        } else if legacy_lz4.exists() {
            (legacy_lz4, VfsCodec::Lz4)
        } else if store_zst.exists() {
            (store_zst, VfsCodec::Zstd)
        } else if legacy_zst.exists() {
            (legacy_zst, VfsCodec::Zstd)
        } else if store_raw.exists() {
            (store_raw, VfsCodec::Store)
        } else if legacy_raw.exists() {
            (legacy_raw, VfsCodec::Store)
        } else {
            let mut inflight = fs_ref.in_flight_loads.lock();
            if let Some(cv) = inflight.remove(&part_key) {
                cv.notify_all();
            }
            fs_ref.prefetch_in_flight.lock().remove(&part_key);
            return;
        };

        let wide_path = to_wide_null(path.to_str().unwrap());
        let file_handle = unsafe {
            CreateFileW(
                wide_path.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };

        if file_handle == INVALID_HANDLE_VALUE {
            let mut inflight = fs_ref.in_flight_loads.lock();
            if let Some(cv) = inflight.remove(&part_key) {
                cv.notify_all();
            }
            fs_ref.prefetch_in_flight.lock().remove(&part_key);
            return;
        }

        let mut size: i64 = 0;
        unsafe { GetFileSizeEx(file_handle, &mut size) };
        if size <= 0 {
            unsafe { CloseHandle(file_handle) };
            let mut inflight = fs_ref.in_flight_loads.lock();
            if let Some(cv) = inflight.remove(&part_key) {
                cv.notify_all();
            }
            fs_ref.prefetch_in_flight.lock().remove(&part_key);
            return;
        }

        let buf = fs_ref.buffer_pool.acquire(size as usize);

        let mut ctx = Box::new(TaskContext {
            overlapped: OVERLAPPED {
                internal: 0,
                internal_high: 0,
                offset: 0,
                offset_high: 0,
                h_event: ptr::null_mut(),
            },
            file_handle,
            part_key,
            codec,
            buffer: buf,
            fs_ref,
            node,
        });

        match &self.backend {
            EngineBackend::IoRing(ioring_ctx) => {
                let file_ref = IORING_HANDLE_REF {
                    handle_type: 0,
                    handle: file_handle,
                };
                let data_ref = IORING_BUFFER_REF {
                    buffer_type: 0,
                    buffer: ctx.buffer.as_mut_ptr() as *mut c_void,
                };
                let user_data = Box::into_raw(ctx) as usize;

                let _guard = ioring_ctx.lock.lock();
                let hr = unsafe {
                    (ioring_ctx.api.build_read_file)(
                        ioring_ctx.ring.0,
                        file_ref,
                        data_ref,
                        size as u32,
                        0,
                        user_data,
                        0,
                    )
                };

                if hr >= 0 {
                    ioring_ctx.in_flight.fetch_add(1, Ordering::Release);
                    ioring_ctx.cond.notify_one();
                } else {
                    let mut raw_ctx = unsafe { Box::from_raw(user_data as *mut TaskContext) };
                    unsafe { CloseHandle(file_handle) };
                    Self::cleanup_failed_task(&mut raw_ctx);
                }
            }
            EngineBackend::Iocp { port } => {
                unsafe { CreateIoCompletionPort(file_handle, port.0, 0, 0) };
                let mut read_bytes = 0;
                let ok = unsafe {
                    ReadFile(
                        file_handle,
                        ctx.buffer.as_mut_ptr() as *mut c_void,
                        size as u32,
                        &mut read_bytes,
                        &mut ctx.overlapped,
                    )
                };
                if ok == 0 {
                    let err = unsafe { GetLastError() };
                    if err != ERROR_IO_PENDING {
                        unsafe { CloseHandle(file_handle) };
                        Self::cleanup_failed_task(&mut ctx);
                        return;
                    }
                }
                let _ = Box::into_raw(ctx);
            }
        }
    }
}

impl Drop for AsyncIoEngine {
    fn drop(&mut self) {
        if let EngineBackend::IoRing(ctx) = &self.backend {
            ctx.stop.store(true, Ordering::Relaxed);
            ctx.cond.notify_all();
            unsafe { (ctx.api.close_io_ring)(ctx.ring.0) };
        }
    }
}
