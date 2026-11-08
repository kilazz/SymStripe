use super::ffi::*;
use std::ffi::c_void;
use std::path::Path;

#[repr(C)]
struct FsBpioInput {
    operation: u32,
    in_flags: u32,
    reserved1: u64,
    reserved2: u64,
}

#[repr(C)]
struct FsBpioOutput {
    operation_status: u32,
    out_flags: u32,
    reserved1: u64,
    reserved2: u64,
}

#[derive(Clone, Debug)]
pub struct BypassIoStatus {
    pub is_supported: bool,
    pub reason: String,
}

pub fn query_bypass_io_support(path: &Path) -> BypassIoStatus {
    let path_str = path.to_string_lossy();
    let letter = path_str.chars().next().filter(|c| c.is_ascii_alphabetic());

    let Some(c) = letter else {
        return BypassIoStatus {
            is_supported: false,
            reason: "Invalid drive path".into(),
        };
    };

    let drive_root = format!(r"\\.\{}:", c);
    let wide_path = to_wide_null(&drive_root);

    let handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };

    if handle == INVALID_HANDLE_VALUE {
        return BypassIoStatus {
            is_supported: false,
            reason: "Unable to open volume device handle".into(),
        };
    }

    let input = FsBpioInput {
        operation: 1,
        in_flags: 0,
        reserved1: 0,
        reserved2: 0,
    };

    let mut output: FsBpioOutput = unsafe { std::mem::zeroed() };
    let mut bytes_returned = 0u32;

    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_MANAGE_BYPASS_IO,
            &input as *const _ as *const c_void,
            std::mem::size_of::<FsBpioInput>() as u32,
            &mut output as *mut _ as *mut c_void,
            std::mem::size_of::<FsBpioOutput>() as u32,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };

    unsafe { CloseHandle(handle) };

    let bus = super::storage::get_path_bus_type(path);

    if ok != 0 && output.operation_status == 0 {
        BypassIoStatus {
            is_supported: true,
            reason: format!(
                "DirectStorage BypassIO Hardware Acceleration Active ({})",
                bus
            ),
        }
    } else if bus != "NVMe" {
        BypassIoStatus {
            is_supported: false,
            reason: format!(
                "BypassIO requires NVMe storage (detected: {}). Falling back to Standard DirectStorage Tier 2.",
                bus
            ),
        }
    } else {
        BypassIoStatus {
            is_supported: false,
            reason: "BypassIO filter veto or virtual storage layer. Falling back to Standard Win32 DirectStorage stream.".into(),
        }
    }
}
