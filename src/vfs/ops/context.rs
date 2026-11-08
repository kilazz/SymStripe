use super::super::fs::{SymStripePoolFs, is_vfs_internal_part};
use super::super::node::{PoolFileHandle, VfsCodec, hash_path_id};
use crate::platform::platform_file_ops;
use crate::win32::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, get_default_security_descriptor,
    set_sparse_file, to_wide_null,
};
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use widestring::U16CStr;
use winfsp::FspError;
use winfsp::filesystem::{
    DirBuffer, DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, OpenFileInfo,
    VolumeInfo, WideNameInfo,
};
use winfsp_sys::{FILE_ACCESS_RIGHTS, FILE_FLAGS_AND_ATTRIBUTES};

const STATUS_INVALID_DEVICE_REQUEST: i32 = 0xC0000010_u32 as i32;
const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC0000034_u32 as i32;
const STATUS_BUFFER_TOO_SMALL: i32 = 0xC0000023_u32 as i32;

const FSCTL_DUPLICATE_EXTENTS_TO_FILE: u32 = 0x00098344;
const FSCTL_DUPLICATE_EXTENTS_TO_FILE_EX: u32 = 0x000983E8;

fn set_sparse_file_if_ssd(path: &Path) {
    let bus = crate::win32::get_path_bus_type(path);
    if bus == "NVMe" || bus == "SSD" {
        set_sparse_file(path);
    }
}

impl FileSystemContext for SymStripePoolFs {
    type FileContext = PoolFileHandle;

    fn get_volume_info(&self, out_info: &mut VolumeInfo) -> winfsp::Result<()> {
        let (total_free, total_size) = match self.policy {
            1 => calc_raid0_capacity(&self.members, &self.stripe_config.drive_weights),
            2 => calc_raid1_capacity(&self.members),
            _ => calc_jbod_capacity(&self.members),
        };

        let (total_size, total_free) = if self.custom_size_gb > 0 {
            let fixed_size = self.custom_size_gb * 1024 * 1024 * 1024;
            let used = self.pool_used_bytes.load(Ordering::Relaxed);
            let free = fixed_size.saturating_sub(used);
            (fixed_size, free)
        } else {
            (total_size, total_free)
        };

        out_info.total_size = total_size;
        out_info.free_size = total_free;
        Ok(())
    }

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        sd: Option<&mut [c_void]>,
        _rp: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> winfsp::Result<FileSecurity> {
        let rel_path = Self::normalize_path(file_name);

        let is_dir = if rel_path.is_empty() {
            true
        } else {
            let key = rel_path.to_lowercase();
            if self.meta_db.get_meta(&key).is_some()
                || self.meta_db.get_jbod(&key).is_some()
                || self.file_nodes.read().contains_key(&key)
            {
                false
            } else {
                let mut found_as_file = false;
                let mut found_as_dir = false;
                for m in self.members.iter() {
                    let p = m.join(&rel_path);
                    if p.is_dir() {
                        found_as_dir = true;
                        break;
                    }
                    if p.is_file() {
                        found_as_file = true;
                        break;
                    }
                }

                if found_as_dir {
                    true
                } else if found_as_file {
                    false
                } else {
                    return Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND));
                }
            }
        };

        let desc = get_default_security_descriptor();
        if let Some(buf) = sd {
            if buf.len() < desc.len() {
                return Err(FspError::NTSTATUS(STATUS_BUFFER_TOO_SMALL));
            }
            unsafe {
                std::ptr::copy_nonoverlapping(
                    desc.as_ptr(),
                    buf.as_mut_ptr() as *mut u8,
                    desc.len(),
                );
            }
        }
        Ok(FileSecurity {
            attributes: if is_dir { 0x10 } else { 0x80 },
            reparse: false,
            sz_security_descriptor: desc.len() as u64,
        })
    }

    fn get_security(
        &self,
        _ctx: &Self::FileContext,
        sd: Option<&mut [c_void]>,
    ) -> winfsp::Result<u64> {
        let desc = get_default_security_descriptor();
        if let Some(buf) = sd {
            if buf.len() < desc.len() {
                return Err(FspError::NTSTATUS(STATUS_BUFFER_TOO_SMALL));
            }
            unsafe {
                std::ptr::copy_nonoverlapping(
                    desc.as_ptr(),
                    buf.as_mut_ptr() as *mut u8,
                    desc.len(),
                );
            }
        }
        Ok(desc.len() as u64)
    }

    fn open(
        &self,
        file_name: &U16CStr,
        _create_options: u32,
        _granted_access: u32,
        file_info: &mut OpenFileInfo,
    ) -> winfsp::Result<Self::FileContext> {
        let rel_path = Self::normalize_path(file_name);

        let (is_dir, is_striped, present_on, file_size, file_id) =
            if rel_path.is_empty() || self.members.iter().any(|m| m.join(&rel_path).is_dir()) {
                (true, false, vec![], 0, hash_path_id(&rel_path))
            } else if let Some(meta) = self.read_meta_entry(&rel_path) {
                (false, true, vec![], meta.size, meta.file_id)
            } else {
                let found = self.find_direct_files(&rel_path);
                if found.is_empty() {
                    return Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND));
                }
                let meta = fs::metadata(self.members[found[0]].join(&rel_path))
                    .map_err(|_| FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))?;
                (false, false, found, meta.len(), hash_path_id(&rel_path))
            };

        let node = if !is_dir {
            Some(self.get_or_create_file_node(
                &rel_path,
                file_id,
                is_striped,
                present_on,
                self.pool_codec,
                file_size,
            ))
        } else {
            None
        };

        {
            let current_size = if let Some(n) = &node {
                *n.file_size.lock()
            } else {
                0
            };
            let info = file_info.as_mut();
            *info = FileInfo::default();
            info.file_size = current_size;
            info.allocation_size = if is_dir {
                0
            } else {
                (current_size + 4095) & !4095
            };
            info.file_attributes = if is_dir { 0x10 } else { 0x80 };
            info.hard_links = 1;
            info.index_number = file_id;
        }

        Ok(PoolFileHandle {
            is_dir,
            rel_path: RwLock::new(rel_path),
            node,
            dir_buffer: Mutex::new(DirBuffer::new()),
            delete_on_close: Mutex::new(false),
        })
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        _granted_access: FILE_ACCESS_RIGHTS,
        file_attributes: FILE_FLAGS_AND_ATTRIBUTES,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> winfsp::Result<Self::FileContext> {
        let rel_path = Self::normalize_path(file_name);
        let is_dir = (create_options & 1 != 0) || (file_attributes & 0x10 != 0);
        let file_id = hash_path_id(&rel_path);
        let lower_rel = rel_path.to_lowercase();

        let is_hot_meta = lower_rel.ends_with(".utoc")
            || lower_rel.ends_with(".sig")
            || lower_rel.ends_with(".toc")
            || lower_rel.ends_with(".idx")
            || lower_rel.ends_with(".exe")
            || lower_rel.ends_with(".dll")
            || lower_rel.ends_with(".ini")
            || lower_rel.ends_with(".cfg")
            || lower_rel.ends_with(".sav")
            || lower_rel.ends_with(".save")
            || lower_rel.ends_with(".json")
            || lower_rel.ends_with(".xml")
            || lower_rel.ends_with(".log")
            || lower_rel.ends_with(".txt");

        let is_bulk_stream = lower_rel.ends_with(".ucas")
            || lower_rel.ends_with(".pak")
            || lower_rel.ends_with(".bk2")
            || lower_rel.ends_with(".mp4")
            || lower_rel.ends_with(".wem")
            || lower_rel.ends_with(".pck");

        let actual_codec = if is_bulk_stream || is_hot_meta {
            VfsCodec::Store
        } else {
            self.pool_codec
        };

        let (is_striped, present_on, file_codec) = if is_dir {
            for m in self.members.iter() {
                let _ = fs::create_dir_all(m.join(&rel_path));
                let _ = fs::create_dir_all(m.join(".symstripe_store").join(&rel_path));
            }
            (false, vec![], actual_codec)
        } else if is_hot_meta {
            (false, vec![0], VfsCodec::Store)
        } else if (self.tiered_storage && is_bulk_stream) || self.policy == 1 {
            (true, vec![], actual_codec)
        } else if self.policy == 2 {
            let all: Vec<usize> = (0..self.members.len()).collect();
            (false, all, actual_codec)
        } else {
            (false, vec![self.select_jbod_member()], actual_codec)
        };

        let node = if !is_dir {
            let n = self.get_or_create_file_node(
                &rel_path,
                file_id,
                is_striped,
                present_on.clone(),
                file_codec,
                0,
            );
            *n.is_modified.lock() = true;

            if !is_striped {
                for &idx in &present_on {
                    let p = self.members[idx].join(&rel_path);
                    if let Some(parent) = p.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let _ = OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                        .open(&p);
                    set_sparse_file_if_ssd(&p);
                }
                if present_on.len() == 1 && present_on[0] != 0 {
                    self.meta_db.set_jbod(&rel_path, present_on[0]);
                }
            } else {
                self.save_meta_entry(&rel_path, 0, file_id);
            }
            Some(n)
        } else {
            None
        };

        {
            let now_ft = get_current_filetime();
            let info = file_info.as_mut();
            *info = FileInfo::default();
            info.file_size = 0;
            info.allocation_size = 0;
            info.file_attributes = if is_dir { 0x10 } else { 0x80 };
            info.creation_time = now_ft;
            info.last_access_time = now_ft;
            info.last_write_time = now_ft;
            info.change_time = now_ft;
            info.hard_links = 1;
            info.index_number = file_id;
        }

        self.mark_topology_dirty();
        Ok(PoolFileHandle {
            is_dir,
            rel_path: RwLock::new(rel_path),
            node,
            dir_buffer: Mutex::new(DirBuffer::new()),
            delete_on_close: Mutex::new(false),
        })
    }

    fn write(
        &self,
        context: &Self::FileContext,
        buffer: &[u8],
        offset: u64,
        write_to_eof: bool,
        _constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> winfsp::Result<u32> {
        let node = context
            .node
            .as_ref()
            .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        *node.is_modified.lock() = true;

        let mut current_size = node.file_size.lock();
        let write_offset = if write_to_eof { *current_size } else { offset };

        if !node.is_striped {
            self.write_direct(node, buffer, write_offset)?;
        } else {
            self.write_striped(node, buffer, write_offset)?;
        }

        let new_len = write_offset + buffer.len() as u64;
        if new_len > *current_size {
            *current_size = new_len;
        }

        file_info.file_size = *current_size;
        file_info.allocation_size = (*current_size + 4095) & !4095;
        file_info.file_attributes = 0x80;
        file_info.hard_links = 1;
        file_info.index_number = node.file_id;

        self.mark_topology_dirty();
        Ok(buffer.len() as u32)
    }

    fn read(&self, ctx: &Self::FileContext, buffer: &mut [u8], offset: u64) -> winfsp::Result<u32> {
        let node = ctx
            .node
            .as_ref()
            .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        let current_file_size = *node.file_size.lock();
        if offset >= current_file_size {
            return Ok(0);
        }

        let max_possible = (current_file_size - offset) as usize;
        let bytes_to_read = max_possible.min(buffer.len());
        if bytes_to_read == 0 {
            return Ok(0);
        }

        let target_slice = &mut buffer[..bytes_to_read];

        if !node.is_striped {
            self.read_direct_or_mirrored(node, target_slice, offset)
        } else {
            self.read_striped(node, target_slice, offset, bytes_to_read)
        }
    }

    fn read_directory(
        &self,
        ctx: &Self::FileContext,
        _pat: Option<&U16CStr>,
        marker: DirMarker<'_>,
        buffer: &mut [u8],
    ) -> winfsp::Result<u32> {
        if !ctx.is_dir {
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }

        let dir_buf = ctx.dir_buffer.lock();

        if marker.is_none()
            && let Ok(dir_lock) = dir_buf.acquire(true, None)
        {
            let mut dot = DirInfo::<255>::new();
            {
                let info = dot.file_info_mut();
                info.file_attributes = 0x10;
                info.index_number = hash_path_id(&ctx.rel_path());
                info.hard_links = 1;
            }
            let dot_wide = to_wide_null(".");
            let _ = dot.set_name_raw(&dot_wide[..dot_wide.len() - 1]);
            let _ = dir_lock.write(&mut dot);

            let mut dotdot = DirInfo::<255>::new();
            {
                let info = dotdot.file_info_mut();
                info.file_attributes = 0x10;
                info.index_number = hash_path_id(&format!("{}..", ctx.rel_path()));
                info.hard_links = 1;
            }
            let dotdot_wide = to_wide_null("..");
            let _ = dotdot.set_name_raw(&dotdot_wide[..dotdot_wide.len() - 1]);
            let _ = dir_lock.write(&mut dotdot);

            let rel = ctx.rel_path();
            let mut items: HashMap<String, (String, bool, u64)> = HashMap::new();

            for (name, is_dir, size) in self.meta_db.list_dir(&rel) {
                items.insert(name.to_lowercase(), (name, is_dir, size));
            }

            for m in self.members.iter() {
                if let Ok(entries) = fs::read_dir(m.join(&rel)) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if is_vfs_internal_part(&name) {
                            continue;
                        }

                        let key = name.to_lowercase();
                        if let Entry::Vacant(e) = items.entry(key)
                            && let Ok(meta) = entry.metadata()
                        {
                            let is_dir = meta.is_dir();
                            let size = if is_dir { 0 } else { meta.len() };
                            e.insert((name, is_dir, size));
                        }
                    }
                }
            }

            let mut sorted: Vec<_> = items.into_values().collect();
            sorted.sort_by_key(|a| a.0.to_lowercase());

            for (name, is_dir, size) in sorted {
                let mut dir_info = DirInfo::<255>::new();
                {
                    let info = dir_info.file_info_mut();
                    info.file_size = size;
                    info.allocation_size = if is_dir { 0 } else { (size + 4095) & !4095 };
                    info.file_attributes = if is_dir { 0x10 } else { 0x80 };
                    info.hard_links = 1;
                    info.index_number = hash_path_id(&format!("{}\\{}", rel, name));
                }
                let name_wide = to_wide_null(&name);
                let _ = dir_info.set_name_raw(&name_wide[..name_wide.len() - 1]);
                let _ = dir_lock.write(&mut dir_info);
            }
        }

        Ok(dir_buf.read(marker, buffer))
    }

    fn cleanup(&self, ctx: &Self::FileContext, _name: Option<&U16CStr>, flags: u32) {
        let should_delete = (flags & 0x01 != 0) || *ctx.delete_on_close.lock();

        if should_delete {
            *ctx.delete_on_close.lock() = true;
            let rel = ctx.rel_path();

            if ctx.is_dir {
                self.purge_directory(&rel);
            } else if let Some(node) = &ctx.node {
                self.purge_file_node(node, &rel);
            }
            self.mark_topology_dirty();
            self.log(format!("[VFS PURGE] Deleted '{}'", rel));
        } else if let Some(node) = &ctx.node
            && *node.is_modified.lock()
        {
            self.flush_node_dirty_parts(node);
            let size = *node.file_size.lock();
            if node.is_striped && size > 0 {
                self.save_meta_entry(&node.rel_path(), size, node.file_id);
            }
        }
    }

    fn flush(
        &self,
        ctx: Option<&Self::FileContext>,
        _file_info: &mut FileInfo,
    ) -> winfsp::Result<()> {
        if let Some(ctx) = ctx {
            if *ctx.delete_on_close.lock() {
                return Ok(());
            }
            if let Some(node) = &ctx.node {
                self.flush_node_dirty_parts(node);
                let size = *node.file_size.lock();
                if node.is_striped && size > 0 {
                    self.save_meta_entry(&node.rel_path(), size, node.file_id);
                }
            }
        }
        Ok(())
    }

    fn close(&self, ctx: Self::FileContext) {
        if *ctx.delete_on_close.lock() {
            return;
        }

        if let Some(node) = &ctx.node {
            let remaining = node.open_handles.fetch_sub(1, Ordering::Relaxed) - 1;
            if *node.is_modified.lock() {
                self.flush_node_dirty_parts(node);
                *node.is_modified.lock() = false;
                let size = *node.file_size.lock();
                if node.is_striped && size > 0 {
                    self.save_meta_entry(&node.rel_path(), size, node.file_id);
                }
            }
            if remaining == 0 {
                node.open_files.lock().clear();
                self.file_nodes
                    .write()
                    .remove(&node.rel_path().to_lowercase());
            }
        }
    }

    fn get_file_info(&self, ctx: &Self::FileContext, info: &mut FileInfo) -> winfsp::Result<()> {
        let (size, file_id) = if let Some(node) = &ctx.node {
            (*node.file_size.lock(), node.file_id)
        } else {
            let r = ctx.rel_path();
            (0, hash_path_id(&r))
        };

        *info = FileInfo::default();
        info.file_size = size;
        info.allocation_size = if ctx.is_dir { 0 } else { (size + 4095) & !4095 };
        info.file_attributes = if ctx.is_dir { 0x10 } else { 0x80 };
        info.hard_links = 1;
        info.index_number = file_id;
        Ok(())
    }

    fn set_file_size(
        &self,
        ctx: &Self::FileContext,
        new_size: u64,
        _set_alloc: bool,
        info: &mut FileInfo,
    ) -> winfsp::Result<()> {
        let node = ctx
            .node
            .as_ref()
            .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        *node.is_modified.lock() = true;
        let old_size = *node.file_size.lock();
        *node.file_size.lock() = new_size;

        if !node.is_striped {
            self.resize_direct(node, new_size);
        } else {
            self.resize_striped(node, new_size, old_size);
        }

        info.file_size = new_size;
        info.allocation_size = (new_size + 4095) & !4095;
        info.file_attributes = 0x80;
        info.hard_links = 1;
        info.index_number = node.file_id;

        self.mark_topology_dirty();
        Ok(())
    }

    fn rename(
        &self,
        ctx: &Self::FileContext,
        _old: &U16CStr,
        new_name: &U16CStr,
        _replace: bool,
    ) -> winfsp::Result<()> {
        let new_rel = Self::normalize_path(new_name);
        let old_rel = ctx.rel_path();

        if let Some(node) = &ctx.node {
            node.open_files.lock().clear();

            if *node.is_modified.lock() {
                self.flush_node_dirty_parts(node);
                let size = *node.file_size.lock();
                if node.is_striped && size > 0 {
                    self.save_meta_entry(&old_rel, size, node.file_id);
                }
                *node.is_modified.lock() = false;
            }

            if node.is_striped {
                let mut file_size = *node.file_size.lock();
                if file_size == 0
                    && let Some(meta) = self.read_meta_entry(&old_rel)
                {
                    file_size = meta.size;
                }

                let stripe_size = self.stripe_config.stripe_size_bytes;
                let num_parts = (file_size + stripe_size.saturating_sub(1)) / stripe_size.max(1);

                for part_index in 0..=(num_parts + 2) {
                    let target_drive = self.stripe_config.map_part_to_drive(part_index);
                    for ext in ["lz4", "zst", "raw"] {
                        let (old_store, old_legacy) =
                            self.resolve_part_paths(target_drive, &old_rel, part_index, ext);
                        let (new_store, _new_legacy) =
                            self.resolve_part_paths(target_drive, &new_rel, part_index, ext);

                        for p in [old_store, old_legacy] {
                            if p.exists() {
                                if let Some(parent) = new_store.parent() {
                                    let _ = fs::create_dir_all(parent);
                                }
                                let _ = fs::rename(&p, &new_store);
                            }
                        }
                    }
                }

                if let Some(meta) = self.read_meta_entry(&old_rel) {
                    self.meta_db.remove_meta(&old_rel);
                    self.save_meta_entry(&new_rel, meta.size, meta.file_id);
                }
            } else {
                for &member_idx in &node.present_on {
                    let _spindle_guard = self.spindle_throttles[member_idx].acquire();
                    let old_f = self.members[member_idx].join(&old_rel);
                    let new_f = self.members[member_idx].join(&new_rel);
                    if let Some(parent) = new_f.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    if old_f.exists() {
                        let _ = fs::rename(old_f, new_f);
                    }
                }
                if node.present_on.len() == 1 && node.present_on[0] != 0 {
                    self.meta_db.remove_jbod(&old_rel);
                    self.meta_db.set_jbod(&new_rel, node.present_on[0]);
                }
            }

            *node.rel_path.write() = new_rel.clone();

            {
                let mut map = self.file_nodes.write();
                if let Some(existing_node) = map.remove(&old_rel.to_lowercase()) {
                    map.insert(new_rel.to_lowercase(), existing_node);
                }
            }
        }

        self.mark_topology_dirty();
        self.log(format!("[VFS RENAME] '{}' -> '{}'", old_rel, new_rel));
        *ctx.rel_path.write() = new_rel;
        Ok(())
    }

    fn overwrite(
        &self,
        ctx: &Self::FileContext,
        attr: u32,
        replace: bool,
        _alloc: u64,
        _buf: Option<&[u8]>,
        info: &mut FileInfo,
    ) -> winfsp::Result<()> {
        let node = ctx
            .node
            .as_ref()
            .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        *node.is_modified.lock() = true;
        *node.file_size.lock() = 0;
        let rel = node.rel_path();

        if !node.is_striped {
            for &member_idx in &node.present_on {
                let p = self.members[member_idx].join(&rel);
                let _ = OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                    .open(&p);
            }
        } else {
            self.save_meta_entry(&rel, 0, node.file_id);
        }

        let now_ft = get_current_filetime();
        *info = FileInfo::default();
        info.file_size = 0;
        info.allocation_size = 0;
        info.file_attributes = if replace {
            if attr == 0 { 0x80 } else { attr }
        } else {
            info.file_attributes | attr
        };
        info.hard_links = 1;
        info.index_number = node.file_id;
        info.last_write_time = now_ft;
        info.change_time = now_ft;
        self.mark_topology_dirty();
        Ok(())
    }

    fn set_basic_info(
        &self,
        ctx: &Self::FileContext,
        attr: u32,
        _c: u64,
        _a: u64,
        _w: u64,
        _ch: u64,
        info: &mut FileInfo,
    ) -> winfsp::Result<()> {
        info.file_attributes = if attr != 0 && attr != u32::MAX {
            attr
        } else if ctx.is_dir {
            0x10
        } else {
            0x80
        };
        info.hard_links = 1;
        info.index_number = ctx.node.as_ref().map(|n| n.file_id).unwrap_or(0);
        Ok(())
    }

    fn set_delete(&self, ctx: &Self::FileContext, _f: &U16CStr, del: bool) -> winfsp::Result<()> {
        *ctx.delete_on_close.lock() = del;
        Ok(())
    }

    fn control(
        &self,
        ctx: &Self::FileContext,
        control_code: u32,
        _input: &[u8],
        _output: &mut [u8],
    ) -> winfsp::Result<u32> {
        if control_code == FSCTL_DUPLICATE_EXTENTS_TO_FILE
            || control_code == FSCTL_DUPLICATE_EXTENTS_TO_FILE_EX
        {
            let rel = ctx.rel_path();
            let clone_name = format!("{}.clone_reflink", rel);
            if self.meta_db.create_reflink_clone(&rel, &clone_name) {
                self.mark_topology_dirty();
                self.log(format!(
                    "⚡ [CoW REFLINK] Created zero-copy clone '{}' -> '{}'",
                    rel, clone_name
                ));
                return Ok(0);
            }
        }
        Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))
    }
}

pub(crate) fn calc_raid0_capacity(members: &[PathBuf], weights: &[usize]) -> (u64, u64) {
    let mut min_unit_free = u64::MAX;
    let mut min_unit_total = u64::MAX;
    let mut sum_weights: u64 = 0;

    for (idx, m) in members.iter().enumerate() {
        let w = weights.get(idx).copied().unwrap_or(1).max(1) as u64;
        sum_weights += w;
        if let Some((free, tot)) = platform_file_ops().get_disk_space(m) {
            min_unit_free = min_unit_free.min(free / w);
            min_unit_total = min_unit_total.min(tot / w);
        }
    }

    if min_unit_total != u64::MAX && sum_weights > 0 {
        (
            min_unit_free.saturating_mul(sum_weights),
            min_unit_total.saturating_mul(sum_weights),
        )
    } else {
        (0, 0)
    }
}

pub(crate) fn calc_raid1_capacity(members: &[PathBuf]) -> (u64, u64) {
    let mut min_free = u64::MAX;
    let mut min_total = u64::MAX;
    for m in members.iter() {
        if let Some((free, tot)) = platform_file_ops().get_disk_space(m) {
            min_free = min_free.min(free);
            min_total = min_total.min(tot);
        }
    }
    if min_total != u64::MAX {
        (min_free, min_total)
    } else {
        (0, 0)
    }
}

pub(crate) fn calc_jbod_capacity(members: &[PathBuf]) -> (u64, u64) {
    let mut total_free = 0u64;
    let mut total_size = 0u64;
    for m in members.iter() {
        if let Some((free, tot)) = platform_file_ops().get_disk_space(m) {
            total_free += free;
            total_size += tot;
        }
    }
    (total_free, total_size)
}

pub(crate) fn get_current_filetime() -> u64 {
    let dur = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    (dur.as_secs() + 11644473600) * 10_000_000 + (dur.subsec_nanos() as u64 / 100)
}
