use super::ffi::*;
use std::ffi::c_void;

pub struct SmartDiskInfo {
    pub name: String,
    pub media_type: String,
    pub health_status: String,
    pub is_healthy: bool,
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

#[repr(C)]
struct StoragePredictFailure {
    predict_failure: u32,
    vendor_specific: [u8; 512],
}

pub fn extract_ascii_string(buf: &[u8], offset: u32) -> String {
    if offset == 0 || (offset as usize) >= buf.len() {
        return String::new();
    }
    let start = offset as usize;
    let bytes = &buf[start..];
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

pub fn map_bus_type(bus_type: u32) -> &'static str {
    match bus_type {
        1 => "SCSI",
        2 => "ATAPI",
        3 => "ATA",
        7 => "USB",
        8 => "RAID",
        9 => "iSCSI",
        10 => "SAS",
        11 => "SATA",
        12 => "SD Card",
        13 => "MMC",
        14 => "Virtual Disk",
        16 => "Storage Space",
        17 => "NVMe",
        _ => "Disk",
    }
}

pub fn query_smart_disks() -> Vec<SmartDiskInfo> {
    let mut results = Vec::new();

    for drive_idx in 0..16 {
        let drive_path = format!(r"\\.\PhysicalDrive{}", drive_idx);
        let wide_path = to_wide_null(&drive_path);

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
            continue;
        }

        let query = StoragePropertyQuery {
            property_id: 0,
            query_type: 0,
            additional_parameters: [0],
        };

        let mut out_buf = [0u8; 1024];
        let mut bytes_returned = 0u32;

        let ok_desc = unsafe {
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

        if ok_desc != 0
            && bytes_returned >= std::mem::size_of::<StorageDeviceDescriptorHeader>() as u32
        {
            let header = unsafe { &*(out_buf.as_ptr() as *const StorageDeviceDescriptorHeader) };

            let vendor = extract_ascii_string(&out_buf, header.vendor_id_offset);
            let product = extract_ascii_string(&out_buf, header.product_id_offset);

            let disk_name = if !vendor.is_empty() && !product.contains(&vendor) {
                format!("{} {}", vendor, product)
            } else if !product.is_empty() {
                product
            } else {
                format!("Physical Drive {}", drive_idx)
            };

            let media_type = map_bus_type(header.bus_type).to_string();

            let mut predict_failure = StoragePredictFailure {
                predict_failure: 0,
                vendor_specific: [0; 512],
            };
            let mut predict_bytes = 0u32;

            let ok_predict = unsafe {
                DeviceIoControl(
                    handle,
                    IOCTL_STORAGE_PREDICT_FAILURE,
                    std::ptr::null(),
                    0,
                    &mut predict_failure as *mut _ as *mut c_void,
                    std::mem::size_of::<StoragePredictFailure>() as u32,
                    &mut predict_bytes,
                    std::ptr::null_mut(),
                )
            };

            let (is_healthy, health_status) = if ok_predict != 0 {
                if predict_failure.predict_failure == 0 {
                    (true, "Healthy".to_string())
                } else {
                    (false, "SMART Alert: Predicted Failure".to_string())
                }
            } else {
                (true, "Healthy".to_string())
            };

            results.push(SmartDiskInfo {
                name: disk_name,
                media_type,
                health_status,
                is_healthy,
            });
        }

        unsafe { CloseHandle(handle) };
    }

    results
}
