use super::ffi::*;
use crate::locale;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use winreg::RegKey;

pub fn preload_winfsp_dll() -> Result<(), String> {
    let candidate_dirs = [
        PathBuf::from(r"C:\Program Files (x86)\WinFsp\bin"),
        PathBuf::from(r"C:\Program Files\WinFsp\bin"),
    ];

    let mut found_dir = None;

    for reg_key in [r"SOFTWARE\WinFsp", r"SOFTWARE\WOW6432Node\WinFsp"] {
        if let Ok(hk) = RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(reg_key)
            && let Ok(install_dir) = hk.get_value::<String, _>("InstallDir")
        {
            let p = PathBuf::from(install_dir).join("bin");
            if p.join("winfsp-x64.dll").exists() {
                found_dir = Some(p);
                break;
            }
        }
    }

    let bin_dir = found_dir.unwrap_or_else(|| {
        candidate_dirs
            .into_iter()
            .find(|d| d.join("winfsp-x64.dll").exists())
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)\WinFsp\bin"))
    });

    let dll_path = bin_dir.join("winfsp-x64.dll");
    if dll_path.exists() {
        let wide_dir = to_wide_null(&bin_dir.to_string_lossy());
        let wide_dll = to_wide_null(&dll_path.to_string_lossy());
        unsafe {
            SetDllDirectoryW(wide_dir.as_ptr());
            let handle = LoadLibraryW(wide_dll.as_ptr());
            if handle.is_null() {
                let err = GetLastError();
                return Err(format!("Failed to LoadLibraryW winfsp-x64.dll: code {err}"));
            }
        }
        Ok(())
    } else {
        Err(format!(
            "winfsp-x64.dll not found at {}",
            dll_path.display()
        ))
    }
}

pub fn get_default_security_descriptor() -> &'static [u8] {
    static SD: OnceLock<Vec<u8>> = OnceLock::new();
    SD.get_or_init(|| {
        let sddl = to_wide_null("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)");
        let mut p_sd = std::ptr::null_mut();
        let mut size = 0u32;
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut p_sd,
                &mut size,
            )
        };
        if ok != 0 && !p_sd.is_null() && size > 0 {
            let bytes =
                unsafe { std::slice::from_raw_parts(p_sd as *const u8, size as usize).to_vec() };
            unsafe { LocalFree(p_sd) };
            bytes
        } else {
            vec![
                1, 0, 0x04, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ]
        }
    })
}

pub fn check_winfsp_available() -> Result<(), String> {
    for key_path in [r"SOFTWARE\WinFsp", r"SOFTWARE\WOW6432Node\WinFsp"] {
        let wide_key = to_wide_null(key_path);
        let mut hkey = std::ptr::null_mut();
        let res = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                wide_key.as_ptr(),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if res == 0 && !hkey.is_null() {
            unsafe { RegCloseKey(hkey) };
            return Ok(());
        }
    }

    let standard_paths = [
        r"C:\Program Files (x86)\WinFsp\bin\winfsp-x64.dll",
        r"C:\Program Files\WinFsp\bin\winfsp-x64.dll",
        r"C:\Windows\System32\winfsp-x64.dll",
    ];

    for p in standard_paths {
        if Path::new(p).exists() {
            return Ok(());
        }
    }

    Err("WinFsp runtime is not detected on this system!\n\n\
        Virtual Storage Pool (VFS RAID-0) requires WinFsp.\n\
        Please download and install WinFsp from https://winfsp.dev/ \n\
        (or via Windows Terminal: 'winget install WinFsp.WinFsp') and restart SymStripe."
        .to_string())
}

pub fn winfsp_error_description(code: u32) -> String {
    let key = format!("winfsp.{code}");
    let msg = locale::t(&key);
    if msg == format!("{{{{{key}}}}}") {
        match code {
            0 => "No error".into(),
            2 => "File not found (ERROR_FILE_NOT_FOUND)".into(),
            3 => "Path not found (ERROR_PATH_NOT_FOUND)".into(),
            5 => "Access denied (ERROR_ACCESS_DENIED). Run SymStripe as Administrator.".into(),
            6 => "Invalid handle (ERROR_INVALID_HANDLE)".into(),
            8 => "Not enough memory (ERROR_NOT_ENOUGH_MEMORY)".into(),
            15 => "Drive not ready (ERROR_NOT_READY)".into(),
            21 => "Device not ready (ERROR_DEVICE_NOT_READY)".into(),
            32 => "Process cannot access the file (ERROR_SHARING_VIOLATION)".into(),
            123 => "Invalid file name (ERROR_INVALID_NAME)".into(),
            126 => "Cannot find the specified module (ERROR_MOD_NOT_FOUND)".into(),
            127 => "Cannot find the specified procedure (ERROR_PROC_NOT_FOUND)".into(),
            193 => "Error format execute file (ERROR_EXE_MARKED_INVALID)".into(),
            997 => "Operation pending (ERROR_IO_PENDING)".into(),
            1058 => "Service not started (ERROR_SERVICE_NOT_ACTIVE). WinFsp driver not loaded.".into(),
            1059 => "Circular service dependency (ERROR_SERVICE_CANNOT_ACCEPT_CTRL)".into(),
            1063 => "Service cannot be started (ERROR_SERVICE_DISABLED)".into(),
            1066 => "Service already running (ERROR_SERVICE_ALREADY_RUNNING)".into(),
            1067 => "Service database locked (ERROR_SERVICE_DATABASE_LOCKED)".into(),
            1068 => "Service dependency name not found (ERROR_SERVICE_DEPENDENCY_DELETED)".into(),
            1069 => "Service dependency not found (ERROR_SERVICE_DEPENDENCY_NOT_FOUND)".into(),
            1070 => "Service already disabled (ERROR_SERVICE_ALREADY_DISABLED)".into(),
            1071 => "Service does not exist (ERROR_SERVICE_DOES_NOT_EXIST)".into(),
            1072 => "Circular service dependency (ERROR_SERVICE_CIRCULAR_DEPENDENCY)".into(),
            1073 => "Service name not found (ERROR_SERVICE_NAME_NOT_FOUND)".into(),
            1077 => "No active services (ERROR_NO_ACTIVE_SERVICES)".into(),
            1078 => "Service disabled (ERROR_SERVICE_DISABLED)".into(),
            1275 => "Driver blocked (ERROR_DRIVER_BLOCKED). WinFsp driver blocked by Windows policy.".into(),
            1285 => "DLL delay-load failed (ERROR_DELAY_LOAD_FAILED). winfsp-x64.dll could not be loaded. Ensure WinFsp is installed.".into(),
            1286 => "Driver initialization failed (ERROR_DRIVER_FAILED_PRIOR_UNLOAD)".into(),
            _ => format!("Unknown Win32 error (code {code})"),
        }
    } else {
        msg
    }
}

pub fn check_winfsp_service() -> Result<(), String> {
    unsafe extern "system" {
        fn OpenSCManagerW(
            lpMachineName: *const u16,
            lpDatabaseName: *const u16,
            dwDesiredAccess: u32,
        ) -> Handle;
        fn OpenServiceW(
            hSCManager: Handle,
            lpServiceName: *const u16,
            dwDesiredAccess: u32,
        ) -> Handle;
        fn QueryServiceStatus(hService: Handle, lpServiceStatus: *mut ServiceStatus) -> i32;
        fn CloseServiceHandle(hSCObject: Handle) -> i32;
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    struct ServiceStatus {
        dwServiceType: u32,
        dwCurrentState: u32,
        dwControlsAccepted: u32,
        dwWin32ExitCode: u32,
        dwServiceSpecificExitCode: u32,
        dwCheckPoint: u32,
        dwWaitHint: u32,
    }

    const SC_MANAGER_CONNECT: u32 = 0x00000001;
    const SERVICE_QUERY_STATUS: u32 = 0x00000004;
    const SERVICE_RUNNING: u32 = 0x00000004;
    const SERVICE_START_PENDING: u32 = 0x00000002;
    const SERVICE_STOP_PENDING: u32 = 0x00000003;
    const SERVICE_STOPPED: u32 = 0x00000001;

    let scm_name = to_wide_null("");
    let scm = unsafe { OpenSCManagerW(scm_name.as_ptr(), std::ptr::null(), SC_MANAGER_CONNECT) };

    if scm.is_null() {
        let err = unsafe { GetLastError() };
        return Err(locale::tf(
            "winfsp_service.scm_open_failed",
            &[
                ("code", &err.to_string()),
                ("desc", &winfsp_error_description(err)),
            ],
        ));
    }

    let launcher_svc = to_wide_null("WinFsp.Launcher");
    let mut service = unsafe { OpenServiceW(scm, launcher_svc.as_ptr(), SERVICE_QUERY_STATUS) };
    if service.is_null() {
        let legacy_svc = to_wide_null("winfsp");
        service = unsafe { OpenServiceW(scm, legacy_svc.as_ptr(), SERVICE_QUERY_STATUS) };
    }

    if service.is_null() {
        let err = unsafe { GetLastError() };
        unsafe { CloseServiceHandle(scm) };
        if err == 1060 {
            return Err(locale::t("winfsp_service.service_not_installed"));
        }
        return Err(locale::tf(
            "winfsp_service.service_open_failed",
            &[
                ("code", &err.to_string()),
                ("desc", &winfsp_error_description(err)),
            ],
        ));
    }

    let mut status: ServiceStatus = unsafe { std::mem::zeroed() };
    let ok = unsafe { QueryServiceStatus(service, &mut status) };
    unsafe { CloseServiceHandle(service) };
    unsafe { CloseServiceHandle(scm) };

    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(locale::tf(
            "winfsp_service.status_query_failed",
            &[
                ("code", &err.to_string()),
                ("desc", &winfsp_error_description(err)),
            ],
        ));
    }

    match status.dwCurrentState {
        SERVICE_RUNNING => Ok(()),
        SERVICE_START_PENDING => Err(locale::t("winfsp_service.service_start_pending")),
        SERVICE_STOP_PENDING => Err(locale::t("winfsp_service.service_stop_pending")),
        SERVICE_STOPPED => Err(locale::t("winfsp_service.service_stopped")),
        state => Err(locale::tf(
            "winfsp_service.service_unknown",
            &[("state", &state.to_string())],
        )),
    }
}
