use super::ffi::*;
use super::privilege::enable_token_privilege;
use parking_lot::Mutex;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::Instant;

#[repr(C)]
pub struct ProcessMemoryCounters {
    pub cb: u32,
    pub page_fault_count: u32,
    pub peak_working_set_size: usize,
    pub working_set_size: usize,
    pub quota_peak_paged_pool_usage: usize,
    pub quota_paged_pool_usage: usize,
    pub quota_peak_non_paged_pool_usage: usize,
    pub quota_non_paged_pool_usage: usize,
    pub pagefile_usage: usize,
    pub peak_pagefile_usage: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct FileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

impl FileTime {
    #[inline]
    fn to_u64(self) -> u64 {
        ((self.dw_high_date_time as u64) << 32) | (self.dw_low_date_time as u64)
    }
}

#[link(name = "psapi")]
unsafe extern "system" {
    fn GetProcessMemoryInfo(
        process: Handle,
        ppsmem_counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessTimes(
        hProcess: Handle,
        lpCreationTime: *mut FileTime,
        lpExitTime: *mut FileTime,
        lpKernelTime: *mut FileTime,
        lpUserTime: *mut FileTime,
    ) -> i32;
}

pub fn get_system_ram_mb() -> u64 {
    let mut mem = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 {
        mem.total_phys / (1024 * 1024)
    } else {
        16384
    }
}

pub fn get_process_memory_mb() -> f64 {
    let mut pmc = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
    };

    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc,
            std::mem::size_of::<ProcessMemoryCounters>() as u32,
        )
    };

    if ok != 0 {
        pmc.working_set_size as f64 / (1024.0 * 1024.0)
    } else {
        0.0
    }
}

struct CpuSample {
    last_sample_instant: Instant,
    last_process_time_100ns: u64,
}

static CPU_TRACKER: OnceLock<Mutex<CpuSample>> = OnceLock::new();

pub fn get_process_cpu_usage() -> f32 {
    let tracker = CPU_TRACKER.get_or_init(|| {
        let mut creation = FileTime::default();
        let mut exit = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();

        unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            );
        }

        Mutex::new(CpuSample {
            last_sample_instant: Instant::now(),
            last_process_time_100ns: kernel.to_u64() + user.to_u64(),
        })
    });

    let mut guard = tracker.lock();
    let now = Instant::now();
    let elapsed_duration = now.duration_since(guard.last_sample_instant);

    if elapsed_duration.as_millis() < 200 {
        return 0.5;
    }

    let mut creation = FileTime::default();
    let mut exit = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();

    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };

    if ok == 0 {
        return 0.0;
    }

    let current_proc_100ns = kernel.to_u64() + user.to_u64();
    let delta_proc_100ns = current_proc_100ns.saturating_sub(guard.last_process_time_100ns);
    let delta_wall_100ns = (elapsed_duration.as_nanos() / 100) as u64;

    guard.last_sample_instant = now;
    guard.last_process_time_100ns = current_proc_100ns;

    if delta_wall_100ns == 0 {
        return 0.0;
    }

    let num_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1) as u64;

    let total_available_100ns = delta_wall_100ns * num_cpus;
    let cpu_pct = (delta_proc_100ns as f32 / total_available_100ns as f32) * 100.0;
    cpu_pct.clamp(0.0, 100.0)
}

pub fn purge_standby_list_and_file_cache() -> Result<(), String> {
    enable_token_privilege("SeProfileSingleProcessPrivilege");
    enable_token_privilege("SeIncreaseQuotaPrivilege");

    unsafe {
        let ntdll_name = to_wide_null("ntdll.dll");
        let h_ntdll = LoadLibraryW(ntdll_name.as_ptr());
        if !h_ntdll.is_null() {
            let p_adjust = GetProcAddress(h_ntdll, c"RtlAdjustPrivilege".as_ptr() as *const u8);
            if !p_adjust.is_null() {
                let rtl_adjust: unsafe extern "system" fn(u32, u8, u8, *mut u8) -> i32 =
                    std::mem::transmute(p_adjust);
                let mut prev = 0u8;
                rtl_adjust(19, 1, 0, &mut prev); // SeProfileSingleProcessPrivilege
                rtl_adjust(13, 1, 0, &mut prev); // SeIncreaseQuotaPrivilege
            }
        }

        let kernel32_name = to_wide_null("kernel32.dll");
        let h_kernel32 = LoadLibraryW(kernel32_name.as_ptr());
        if !h_kernel32.is_null() {
            let p_set_cache =
                GetProcAddress(h_kernel32, c"SetSystemFileCacheSize".as_ptr() as *const u8);
            if !p_set_cache.is_null() {
                let set_cache: unsafe extern "system" fn(usize, usize, u32) -> i32 =
                    std::mem::transmute(p_set_cache);
                let _ = set_cache(usize::MAX, usize::MAX, 0);
            }
        }

        if !h_ntdll.is_null() {
            let p_set_sys_info =
                GetProcAddress(h_ntdll, c"NtSetSystemInformation".as_ptr() as *const u8);
            if !p_set_sys_info.is_null() {
                let nt_set_sys_info: unsafe extern "system" fn(u32, *const c_void, u32) -> i32 =
                    std::mem::transmute(p_set_sys_info);

                let flush_cmd = 3u32; // MemoryFlushModifiedList
                let _ = nt_set_sys_info(80, &flush_cmd as *const _ as *const c_void, 4);

                let purge_cmd = 4u32; // MemoryPurgeStandbyList
                let status = nt_set_sys_info(80, &purge_cmd as *const _ as *const c_void, 4);
                if status < 0 {
                    return Err(format!(
                        "NtSetSystemInformation failed (NTSTATUS 0x{:08X}). Run as Administrator.",
                        status
                    ));
                }
            }
        }
    }

    Ok(())
}
