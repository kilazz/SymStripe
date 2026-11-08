use super::ffi::*;
use crate::locale;
use std::ffi::c_void;
use std::fs;

pub fn enable_token_privilege(privilege_name: &str) -> bool {
    unsafe {
        let mut token: Handle = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return false;
        }

        let wide_name = to_wide_null(privilege_name);
        let mut luid = LUID {
            low_part: 0,
            high_part: 0,
        };
        if LookupPrivilegeValueW(std::ptr::null(), wide_name.as_ptr(), &mut luid) == 0 {
            CloseHandle(token);
            return false;
        }

        let tp = TOKEN_PRIVILEGES {
            privilege_count: 1,
            privileges: [LUID_AND_ATTRIBUTES {
                luid,
                attributes: SE_PRIVILEGE_ENABLED,
            }],
        };

        let ok = AdjustTokenPrivileges(
            token,
            0,
            &tp,
            std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );

        let err = GetLastError();
        CloseHandle(token);
        ok != 0 && err == 0
    }
}

pub fn is_developer_mode_enabled() -> bool {
    let subkey = to_wide_null(r"SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock");
    let val_name = to_wide_null("AllowDevelopmentWithoutDevLicense");
    let mut hkey = std::ptr::null_mut();

    let res = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if res != 0 || hkey.is_null() {
        return false;
    }

    let mut data: u32 = 0;
    let mut data_size = std::mem::size_of::<u32>() as u32;
    let mut type_val: u32 = 0;

    let query_res = unsafe {
        RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            std::ptr::null_mut(),
            &mut type_val,
            &mut data as *mut u32 as *mut u8,
            &mut data_size,
        )
    };

    unsafe { RegCloseKey(hkey) };
    query_res == 0 && data == 1
}

pub fn test_symlink_privilege() -> Result<(), (u32, bool)> {
    let temp_dir = std::env::temp_dir();
    let target = temp_dir.join(".symstripe_probe_target.tmp");
    let link = temp_dir.join(".symstripe_probe_link.tmp");

    let _ = fs::write(&target, b"test");

    let wide_target = to_wide_null(&target.to_string_lossy());
    let wide_link = to_wide_null(&link.to_string_lossy());

    let success = unsafe { CreateSymbolicLinkW(wide_link.as_ptr(), wide_target.as_ptr(), 0x2) };

    let _ = fs::remove_file(&target);

    if success != 0 {
        let _ = unsafe { DeleteFileW(wide_link.as_ptr()) };
        Ok(())
    } else {
        let err = unsafe { GetLastError() };
        let dev_mode = is_developer_mode_enabled();
        Err((err, dev_mode))
    }
}

pub fn boost_process_priority() {
    unsafe {
        let process = GetCurrentProcess();
        SetPriorityClass(process, ABOVE_NORMAL_PRIORITY_CLASS);

        let throttling = ProcessPowerThrottlingState {
            version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            state_mask: 0,
        };

        SetProcessInformation(
            process,
            PROCESS_POWER_THROTTLING,
            &throttling as *const _ as *const c_void,
            std::mem::size_of::<ProcessPowerThrottlingState>() as u32,
        );
    }
}

pub fn is_run_as_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

pub fn relaunch_as_admin() -> Result<(), String> {
    let exe_path = std::env::current_exe()
        .map_err(|e| locale::tf("admin.exe_path_failed", &[("e", &e.to_string())]))?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args_str = args.join(" ");

    let operation = to_wide_null("runas");
    let file = to_wide_null(&exe_path.to_string_lossy());
    let parameters = to_wide_null(&args_str);
    let directory = to_wide_null("");

    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            parameters.as_ptr(),
            directory.as_ptr(),
            1,
        )
    };

    if result as i32 <= 32 {
        let err = unsafe { GetLastError() };
        return Err(locale::tf(
            "admin.relaunch_failed",
            &[
                ("code", &err.to_string()),
                ("desc", &super::winfsp_sys::winfsp_error_description(err)),
            ],
        ));
    }

    std::process::exit(0);
}
