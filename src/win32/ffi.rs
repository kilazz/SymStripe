use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;

pub type Handle = *mut c_void;
pub const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

pub const FILE_SHARE_READ: u32 = 0x00000001;
pub const FILE_SHARE_WRITE: u32 = 0x00000002;
pub const FILE_SHARE_DELETE: u32 = 0x00000004;

pub const OPEN_EXISTING: u32 = 3;
pub const CREATE_ALWAYS: u32 = 2;

pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x00000080;

pub const GENERIC_READ: u32 = 0x80000000;
pub const GENERIC_WRITE: u32 = 0x40000000;

pub const FILE_FLAG_NO_BUFFERING: u32 = 0x20000000;
pub const FILE_FLAG_WRITE_THROUGH: u32 = 0x80000000;
pub const FILE_FLAG_OVERLAPPED: u32 = 0x40000000;

pub const ERROR_IO_PENDING: u32 = 997;

pub const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D1400;
pub const IOCTL_STORAGE_PREDICT_FAILURE: u32 = 0x002D1100;
pub const FSCTL_SET_SPARSE: u32 = 0x000900C4;
pub const FSCTL_MANAGE_BYPASS_IO: u32 = 0x00090280;

pub const HKEY_LOCAL_MACHINE: *mut c_void = (0x80000002_u32 as i32 as isize) as *mut c_void;
pub const KEY_READ: u32 = 0x20019;

pub const PROGRESS_CONTINUE: u32 = 0;
pub const PROGRESS_CANCEL: u32 = 1;

pub const PROCESS_POWER_THROTTLING: u32 = 4;
pub const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
pub const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;
pub const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x00008000;

pub const SE_PRIVILEGE_ENABLED: u32 = 0x00000002;
pub const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
pub const TOKEN_QUERY: u32 = 0x0008;

// Thread Priority Constants
pub const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;

pub type PVectoredExceptionHandler = unsafe extern "system" fn(pointers: *mut c_void) -> i32;

#[repr(C)]
#[allow(clippy::upper_case_acronyms)]
pub struct OVERLAPPED {
    pub internal: usize,
    pub internal_high: usize,
    pub offset: u32,
    pub offset_high: u32,
    pub h_event: Handle,
}

#[allow(non_camel_case_types)]
pub type LPPROGRESS_ROUTINE = Option<
    unsafe extern "system" fn(
        total_file_size: i64,
        total_bytes_transferred: i64,
        stream_size: i64,
        stream_bytes_transferred: i64,
        stream_number: u32,
        callback_reason: u32,
        source_file: Handle,
        destination_file: Handle,
        data: *mut c_void,
    ) -> u32,
>;

#[repr(C)]
pub struct MemoryStatusEx {
    pub length: u32,
    pub memory_load: u32,
    pub total_phys: u64,
    pub avail_phys: u64,
    pub total_page_file: u64,
    pub avail_page_file: u64,
    pub total_virtual: u64,
    pub avail_virtual: u64,
    pub avail_extended_virtual: u64,
}

#[repr(C)]
pub struct ProcessPowerThrottlingState {
    pub version: u32,
    pub control_mask: u32,
    pub state_mask: u32,
}

#[repr(C)]
#[allow(clippy::upper_case_acronyms)]
pub struct LUID {
    pub low_part: u32,
    pub high_part: i32,
}

#[repr(C)]
pub struct LUID_AND_ATTRIBUTES {
    pub luid: LUID,
    pub attributes: u32,
}

#[repr(C)]
pub struct TOKEN_PRIVILEGES {
    pub privilege_count: u32,
    pub privileges: [LUID_AND_ATTRIBUTES; 1],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn GetLogicalDrives() -> u32;
    pub fn GetDiskFreeSpaceExW(
        lpDirectoryName: *const u16,
        lpFreeBytesAvailableToCaller: *mut u64,
        lpTotalNumberOfBytes: *mut u64,
        lpTotalNumberOfFreeBytes: *mut u64,
    ) -> i32;
    pub fn GetVolumePathNameW(
        lpszFileName: *const u16,
        lpszVolumePathName: *mut u16,
        cchBufferLength: u32,
    ) -> i32;
    pub fn GetVolumeNameForVolumeMountPointW(
        lpszVolumeMountPoint: *const u16,
        lpszVolumeName: *mut u16,
        cchBufferLength: u32,
    ) -> i32;
    pub fn CreateFileW(
        lpFileName: *const u16,
        dwDesiredAccess: u32,
        dwShareMode: u32,
        lpSecurityAttributes: *mut c_void,
        dwCreationDisposition: u32,
        dwFlagsAndAttributes: u32,
        hTemplateFile: *mut c_void,
    ) -> Handle;
    pub fn WriteFile(
        hFile: Handle,
        lpBuffer: *const c_void,
        nNumberOfBytesToWrite: u32,
        lpNumberOfBytesWritten: *mut u32,
        lpOverlapped: *mut c_void,
    ) -> i32;
    pub fn ReadFile(
        hFile: Handle,
        lpBuffer: *mut c_void,
        nNumberOfBytesToRead: u32,
        lpNumberOfBytesRead: *mut u32,
        lpOverlapped: *mut OVERLAPPED,
    ) -> i32;
    pub fn GetFileSizeEx(hFile: Handle, lpFileSize: *mut i64) -> i32;
    pub fn CreateIoCompletionPort(
        FileHandle: Handle,
        ExistingCompletionPort: Handle,
        CompletionKey: usize,
        NumberOfConcurrentThreads: u32,
    ) -> Handle;
    pub fn GetQueuedCompletionStatus(
        CompletionPort: Handle,
        lpNumberOfBytesTransferred: *mut u32,
        lpCompletionKey: *mut usize,
        lpOverlapped: *mut *mut OVERLAPPED,
        dwMilliseconds: u32,
    ) -> i32;
    pub fn CloseHandle(hObject: Handle) -> i32;
    pub fn DeviceIoControl(
        hDevice: Handle,
        dwIoControlCode: u32,
        lpInBuffer: *const c_void,
        nInBufferSize: u32,
        lpOutBuffer: *mut c_void,
        nOutBufferSize: u32,
        lpBytesReturned: *mut u32,
        lpOverlapped: *mut c_void,
    ) -> i32;
    pub fn CreateSymbolicLinkW(
        lpSymlinkFileName: *const u16,
        lpTargetFileName: *const u16,
        dwFlags: u32,
    ) -> u8;
    pub fn DeleteFileW(lpFileName: *const u16) -> i32;
    pub fn GetLastError() -> u32;
    pub fn SetUnhandledExceptionFilter(
        lpTopLevelExceptionFilter: Option<PVectoredExceptionHandler>,
    ) -> *mut c_void;
    pub fn SetThreadStackGuarantee(StackSizeInBytes: *mut u32) -> i32;
    pub fn GlobalMemoryStatusEx(lpBuffer: *mut MemoryStatusEx) -> i32;
    pub fn CopyFileExW(
        lpExistingFileName: *const u16,
        lpNewFileName: *const u16,
        lpProgressRoutine: LPPROGRESS_ROUTINE,
        lpData: *mut c_void,
        pbCancel: *const i32,
        dwCopyFlags: u32,
    ) -> i32;
    pub fn GetCurrentProcess() -> Handle;
    pub fn GetCurrentThread() -> Handle;
    pub fn SetPriorityClass(hProcess: Handle, dwPriorityClass: u32) -> i32;
    pub fn SetThreadPriority(hThread: Handle, nPriority: i32) -> i32;
    pub fn SetProcessInformation(
        hProcess: Handle,
        ProcessInformationClass: u32,
        ProcessInformation: *const c_void,
        ProcessInformationSize: u32,
    ) -> i32;
    pub fn SetDllDirectoryW(lpPathName: *const u16) -> i32;
    pub fn LoadLibraryW(lpLibFileName: *const u16) -> Handle;
    pub fn GetProcAddress(hModule: Handle, lpProcName: *const u8) -> *mut c_void;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    pub fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sd_str: *const u16,
        rev: u32,
        sd: *mut *mut c_void,
        sz: *mut u32,
    ) -> i32;
    pub fn LocalFree(mem: *mut c_void) -> *mut c_void;
    pub fn RegOpenKeyExW(
        hKey: *mut c_void,
        lpSubKey: *const u16,
        ulOptions: u32,
        samDesired: u32,
        phkResult: *mut *mut c_void,
    ) -> i32;
    pub fn RegQueryValueExW(
        hKey: *mut c_void,
        lpValueName: *const u16,
        lpReserved: *mut u32,
        lpType: *mut u32,
        lpData: *mut u8,
        lpcbData: *mut u32,
    ) -> i32;
    pub fn RegCloseKey(hKey: *mut c_void) -> i32;
    pub fn OpenProcessToken(
        ProcessHandle: Handle,
        DesiredAccess: u32,
        TokenHandle: *mut Handle,
    ) -> i32;
    pub fn LookupPrivilegeValueW(
        lpSystemName: *const u16,
        lpName: *const u16,
        lpLuid: *mut LUID,
    ) -> i32;
    pub fn AdjustTokenPrivileges(
        TokenHandle: Handle,
        DisableAllPrivileges: i32,
        NewState: *const TOKEN_PRIVILEGES,
        BufferLength: u32,
        PreviousState: *mut c_void,
        ReturnLength: *mut u32,
    ) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn MessageBoxW(
        h_wnd: Handle,
        lp_text: *const u16,
        lp_caption: *const u16,
        u_type: u32,
    ) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    pub fn IsUserAnAdmin() -> i32;
    pub fn ShellExecuteW(
        hwnd: Handle,
        lpOperation: *const u16,
        lpFile: *const u16,
        lpParameters: *const u16,
        lpDirectory: *const u16,
        nShowCmd: i32,
    ) -> Handle;
}

pub fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
