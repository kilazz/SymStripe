use super::ffi::*;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use winreg::RegKey;
use winreg::enums::*;

pub fn set_sparse_file(path: &Path) -> bool {
    let wide = to_wide_null(&path.to_string_lossy());
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return false;
    }
    let mut bytes_returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };
    unsafe { CloseHandle(handle) };
    ok != 0
}

pub fn get_disk_space(path: &Path) -> Option<(u64, u64)> {
    let path_str = path.to_str()?;
    let wide = to_wide_null(path_str);
    let mut free_avail: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;

    let ok =
        unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_avail, &mut total, &mut total_free) };
    if ok != 0 {
        Some((free_avail, total))
    } else {
        None
    }
}

pub fn get_free_disk_space_bytes(path: &Path) -> Option<u64> {
    get_disk_space(path).map(|(free, _)| free)
}

pub fn get_logical_volumes() -> Vec<(String, f64, f64)> {
    let mut volumes = Vec::new();
    let drives_mask = unsafe { GetLogicalDrives() };

    for i in 0..26 {
        if (drives_mask & (1 << i)) != 0 {
            let letter = (b'A' + i) as char;
            let root = format!("{}:\\", letter);
            let wide_root = to_wide_null(&root);

            let mut free_avail: u64 = 0;
            let mut total: u64 = 0;
            let mut total_free: u64 = 0;

            let ok = unsafe {
                GetDiskFreeSpaceExW(
                    wide_root.as_ptr(),
                    &mut free_avail,
                    &mut total,
                    &mut total_free,
                )
            };

            if ok != 0 {
                let total_gb = total as f64 / 1e9;
                let free_gb = total_free as f64 / 1e9;
                volumes.push((root, free_gb, total_gb));
            }
        }
    }
    volumes
}

pub fn get_path_bus_type(path: &Path) -> String {
    let path_str = path.to_string_lossy();
    let letter = path_str.chars().next().filter(|c| c.is_ascii_alphabetic());

    let Some(c) = letter else {
        return "Storage".to_string();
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
        return "Storage".to_string();
    }

    #[repr(C)]
    struct StoragePropertyQuery {
        property_id: u32,
        query_type: u32,
        additional_parameters: [u8; 1],
    }

    #[repr(C)]
    struct StorageDeviceDescriptorHeader {
        version: u32,
        size: u32,
        device_type: u8,
        device_type_modifier: u8,
        removable_media: u8,
        command_queueing: u8,
        vendor_id_offset: u32,
        product_id_offset: u32,
        product_revision_offset: u32,
        serial_number_offset: u32,
        bus_type: u32,
        raw_properties_length: u32,
    }

    let query = StoragePropertyQuery {
        property_id: 0,
        query_type: 0,
        additional_parameters: [0],
    };

    let mut out_buf = [0u8; 1024];
    let mut bytes_returned = 0u32;

    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query as *const _ as *const c_void,
            std::mem::size_of::<StoragePropertyQuery>() as u32,
            out_buf.as_mut_ptr() as *mut c_void,
            out_buf.len() as u32,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };

    unsafe { CloseHandle(handle) };

    if ok != 0 && bytes_returned >= std::mem::size_of::<StorageDeviceDescriptorHeader>() as u32 {
        let header = unsafe { &*(out_buf.as_ptr() as *const StorageDeviceDescriptorHeader) };
        super::smart::map_bus_type(header.bus_type).to_string()
    } else {
        "Storage".to_string()
    }
}

pub fn optimal_io_size(bus_type: &str) -> usize {
    match bus_type {
        "NVMe" | "SSD" => 64 * 1024 * 1024,
        "SATA" | "ATA" => 8 * 1024 * 1024,
        "USB" => 4 * 1024 * 1024,
        _ => 2 * 1024 * 1024,
    }
}

pub struct VolumeGuidCache {
    cache: Mutex<HashMap<PathBuf, PathBuf>>,
}

impl VolumeGuidCache {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn resolve(&self, path: &Path) -> Option<PathBuf> {
        let mut cache = self.cache.lock();
        if let Some(cached) = cache.get(path) {
            return Some(cached.clone());
        }
        let guid = get_volume_guid_path_uncached(path)?;
        cache.insert(path.to_path_buf(), guid.clone());
        Some(guid)
    }
}

impl Default for VolumeGuidCache {
    fn default() -> Self {
        Self::new()
    }
}

pub static VOLUME_GUID_CACHE: OnceLock<VolumeGuidCache> = OnceLock::new();

pub fn get_volume_guid_path(path: &Path) -> Option<PathBuf> {
    VOLUME_GUID_CACHE
        .get_or_init(VolumeGuidCache::new)
        .resolve(path)
}

fn get_volume_guid_path_uncached(path: &Path) -> Option<PathBuf> {
    let path_str = path.to_str()?;
    if path_str.starts_with(r"\\?\Volume{") {
        return Some(path.to_path_buf());
    }

    let wide_path = to_wide_null(path_str);
    let mut mount_point = [0u16; 512];

    let ok_path = unsafe {
        GetVolumePathNameW(
            wide_path.as_ptr(),
            mount_point.as_mut_ptr(),
            mount_point.len() as u32,
        )
    };
    if ok_path == 0 {
        return None;
    }

    let mut volume_guid = [0u16; 128];
    let ok_guid = unsafe {
        GetVolumeNameForVolumeMountPointW(
            mount_point.as_ptr(),
            volume_guid.as_mut_ptr(),
            volume_guid.len() as u32,
        )
    };
    if ok_guid == 0 {
        return None;
    }

    let mount_point_len = mount_point.iter().position(|&c| c == 0)?;
    let mount_point_str = String::from_utf16_lossy(&mount_point[..mount_point_len]);

    let guid_len = volume_guid.iter().position(|&c| c == 0)?;
    let guid_str = String::from_utf16_lossy(&volume_guid[..guid_len]);

    let rel = path_str
        .strip_prefix(&mount_point_str)
        .or_else(|| path_str.strip_prefix(mount_point_str.trim_end_matches('\\')))?;

    let clean_rel = rel.trim_start_matches('\\');
    let full_guid_path = if clean_rel.is_empty() {
        guid_str
    } else {
        format!("{}\\{}", guid_str.trim_end_matches('\\'), clean_rel)
    };

    Some(PathBuf::from(full_guid_path))
}

unsafe extern "system" fn copy_progress_bridge<F>(
    total_file_size: i64,
    total_bytes_transferred: i64,
    _stream_size: i64,
    _stream_bytes_transferred: i64,
    _stream_number: u32,
    _callback_reason: u32,
    _source_file: Handle,
    _destination_file: Handle,
    data: *mut c_void,
) -> u32
where
    F: FnMut(u64, u64) -> bool,
{
    if data.is_null() {
        return PROGRESS_CONTINUE;
    }

    let callback = unsafe { &mut *(data as *mut F) };
    let transferred = total_bytes_transferred.max(0) as u64;
    let total = total_file_size.max(0) as u64;

    if callback(transferred, total) {
        PROGRESS_CONTINUE
    } else {
        PROGRESS_CANCEL
    }
}

pub fn copy_file_with_progress<F>(src: &Path, dst: &Path, mut progress_fn: F) -> Result<u64, String>
where
    F: FnMut(u64, u64) -> bool,
{
    let src_wide = to_wide_null(&src.to_string_lossy());
    let dst_wide = to_wide_null(&dst.to_string_lossy());

    let data_ptr = &mut progress_fn as *mut F as *mut c_void;

    let res = unsafe {
        CopyFileExW(
            src_wide.as_ptr(),
            dst_wide.as_ptr(),
            Some(copy_progress_bridge::<F>),
            data_ptr,
            std::ptr::null(),
            0,
        )
    };

    if res != 0 {
        let size = fs::metadata(dst).map(|m| m.len()).unwrap_or(0);
        Ok(size)
    } else {
        let err = unsafe { GetLastError() };
        Err(format!("CopyFileExW failed with Win32 Error: {}", err))
    }
}

pub fn validate_directory(path: &Path) -> crate::error::Result<()> {
    if !path.exists() {
        return Err(crate::error::SymStripeError::NotFound {
            path: path.to_path_buf(),
        });
    }
    if !path.is_dir() {
        return Err(crate::error::SymStripeError::Validation {
            context: format!("Path is not a directory: {}", path.display()),
        });
    }
    Ok(())
}

pub fn validate_distinct_paths(src: &Path, target: &Path) -> crate::error::Result<()> {
    if src == target {
        return Err(crate::error::SymStripeError::Validation {
            context: "Source and target cannot be the same directory.".into(),
        });
    }
    Ok(())
}

pub fn set_auto_start(enable: bool) {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok((key, _)) = hkcu.create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run") {
        if enable {
            if let Ok(exe_path) = std::env::current_exe() {
                let _ = key.set_value("SymStripe", &exe_path.to_string_lossy().to_string());
            }
        } else {
            let _ = key.delete_value("SymStripe");
        }
    }
}

pub fn confirm(title: &str, message: &str) -> bool {
    let title_wide = to_wide_null(title);
    let msg_wide = to_wide_null(message);
    const MB_OKCANCEL: u32 = 0x00000001;
    const ID_OK: i32 = 1;
    const MB_ICONWARNING: u32 = 0x00000030;
    let result = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            msg_wide.as_ptr(),
            title_wide.as_ptr(),
            MB_OKCANCEL | MB_ICONWARNING,
        )
    };
    result == ID_OK
}
