use crate::error::{Result, SymStripeError};
use crate::manifest::{
    ManifestFileEntry, StripingManifest, delete_manifest, load_manifest, save_manifest,
};
use crate::operation_log::{
    OperationJournal, OperationRecord, OperationStatus, OperationType, generate_op_id,
};
use crate::platform::platform_file_ops;
use crate::txn::with_transaction;
use crate::ui::helpers::ProgressThrottler;
use crate::win32::validate_distinct_paths;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const COMPANION_EXTENSIONS: &[&str] = &["utoc", "pak", "sig"];
const DISK_SAFETY_RESERVE_BYTES: u64 = 1024 * 1024 * 1024; // 1 GB safety margin

pub fn is_ext_match(path: &Path, exts: &[String]) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_lowercase();
        return exts.iter().any(|e| e == &ext_lower);
    }
    false
}

pub fn parse_ext_list(ext_str: &str) -> Vec<String> {
    ext_str
        .split(',')
        .map(|s| s.trim().trim_start_matches('.').to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn is_iostore_metadata_companion(path: &Path) -> bool {
    if let Some(file_name) = path.file_name().and_then(|f| f.to_str()) {
        let name_lower = file_name.to_lowercase();
        if name_lower.starts_with("pakchunk0-") || name_lower.starts_with("global.") {
            return true;
        }
    }

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_lowercase();
        if matches!(ext_lower.as_str(), "utoc" | "sig" | "toc" | "idx") {
            return true;
        }
        if ext_lower == "pak" {
            let ucas_companion = path.with_extension("ucas");
            if ucas_companion.exists() {
                return true;
            }
        }
    }
    false
}

fn clean_empty_parents(file_path: &Path, stop_at_root: &Path) {
    let mut current = file_path.to_path_buf();
    while let Some(parent) = current.parent() {
        if parent == stop_at_root || !parent.starts_with(stop_at_root) {
            break;
        }
        if fs::remove_dir(parent).is_ok() {
            current = parent.to_path_buf();
        } else {
            break;
        }
    }
}

pub fn auto_detect_threshold(src_path: &Path, exclusions: &[String]) -> Option<u64> {
    let mut files = Vec::new();
    let mut total_size: u64 = 0;

    for entry in WalkDir::new(src_path).into_iter().filter_map(|e| e.ok()) {
        let p = entry.path();
        if is_ext_match(p, exclusions) || is_iostore_metadata_companion(p) {
            continue;
        }
        if let Some(meta) = fs::symlink_metadata(p).ok().filter(|m| m.is_file()) {
            let size = meta.len();
            files.push(size);
            total_size += size;
        }
    }

    if files.is_empty() {
        return None;
    }

    files.sort_by_key(|item| std::cmp::Reverse(*item));
    let target_size = (total_size as f64 * 0.85) as u64;
    let mut accumulated = 0;
    let mut threshold = files[0];

    for size in files {
        accumulated += size;
        threshold = size;
        if accumulated >= target_size {
            break;
        }
    }

    Some((threshold / 1_048_576).max(64))
}

pub fn verify_and_repair_integrity(src_path: &Path) -> Result<(usize, usize)> {
    let mut manifest = load_manifest(src_path).ok_or_else(|| SymStripeError::Manifest {
        context: format!("No active manifest found in {}", src_path.display()),
    })?;
    let mut intact = 0;
    let mut repaired = 0;
    let mut valid_entries = Vec::new();

    for entry in manifest.files {
        let link_path = src_path.join(&entry.rel_path);
        let target_path = PathBuf::from(&entry.target_file_path);

        if target_path.exists() {
            intact += 1;
            valid_entries.push(entry);
        } else {
            let _ = fs::remove_file(&link_path);
            let backup_path = PathBuf::from(format!("{}.backup", link_path.to_string_lossy()));

            if entry.has_local_backup
                && backup_path.exists()
                && fs::rename(&backup_path, &link_path).is_ok()
            {
                repaired += 1;
            }
            if let Some(target_parent) = target_path.parent() {
                clean_empty_parents(&target_path, target_parent);
            }
        }
    }

    if valid_entries.is_empty() {
        delete_manifest(src_path);
    } else {
        manifest.files = valid_entries;
        save_manifest(src_path, &manifest);
    }

    Ok((intact, repaired))
}

pub struct SimulationPlan {
    pub files: Vec<(PathBuf, u64, bool)>,
    pub drive_bytes: Vec<u64>,
    pub drive_buckets: Vec<Vec<(PathBuf, u64, bool)>>,
    pub total_drives: usize,
}

pub fn calculate_allocation_plan(
    src_path: &Path,
    targets: &[PathBuf],
    min_size_bytes: u64,
    exclusions: &[String],
    media_exts: &[String],
    aggressive_media: bool,
    ue5_safe_mode: bool,
) -> Option<SimulationPlan> {
    for target in targets {
        if validate_distinct_paths(src_path, target).is_err() {
            return None;
        }
    }

    let mut files = Vec::new();

    for entry in WalkDir::new(src_path).into_iter().filter_map(|e| e.ok()) {
        let p = entry.path();

        if is_ext_match(p, exclusions) || is_iostore_metadata_companion(p) {
            continue;
        }

        if let Some(meta) = fs::symlink_metadata(p).ok().filter(|m| m.is_file()) {
            let mut total_candidate_size = meta.len();
            let is_media = aggressive_media && is_ext_match(p, media_exts);

            let is_ucas = p
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("ucas"));
            if ue5_safe_mode && is_ucas {
                for ext in COMPANION_EXTENSIONS {
                    let comp = p.with_extension(ext);
                    if let Ok(comp_meta) = fs::symlink_metadata(&comp) {
                        total_candidate_size += comp_meta.len();
                    }
                }
            }

            if is_media || total_candidate_size >= min_size_bytes {
                files.push((p.to_path_buf(), total_candidate_size, is_media));
            }
        }
    }

    if files.is_empty() {
        return None;
    }

    files.sort_by_key(|item| std::cmp::Reverse(item.1));

    let total_drives = 1 + targets.len();
    let mut drive_bytes: Vec<u64> = vec![0; total_drives];
    let mut drive_buckets: Vec<Vec<(PathBuf, u64, bool)>> = vec![Vec::new(); total_drives];

    let mut initial_free_space: Vec<u64> = Vec::with_capacity(total_drives);
    initial_free_space.push(
        platform_file_ops()
            .get_free_disk_space_bytes(src_path)
            .unwrap_or(u64::MAX / 2),
    );
    for t in targets {
        initial_free_space.push(
            platform_file_ops()
                .get_free_disk_space_bytes(t)
                .unwrap_or(0),
        );
    }

    for (f_path, size, is_media) in files.clone() {
        let target_has_space = |idx: usize| -> bool {
            let planned = drive_bytes[idx];
            let free = initial_free_space[idx];
            free.saturating_sub(planned) >= size + DISK_SAFETY_RESERVE_BYTES
        };

        let best_drive = if is_media && total_drives > 1 {
            let eligible: Vec<usize> = (1..total_drives)
                .filter(|&idx| target_has_space(idx))
                .collect();
            if !eligible.is_empty() {
                eligible
                    .into_iter()
                    .max_by_key(|&idx| initial_free_space[idx].saturating_sub(drive_bytes[idx]))
                    .unwrap_or(1)
            } else {
                0
            }
        } else {
            let mut eligible = Vec::new();
            eligible.push(0);
            for idx in 1..total_drives {
                if target_has_space(idx) {
                    eligible.push(idx);
                }
            }
            eligible
                .into_iter()
                .min_by_key(|&idx| drive_bytes[idx])
                .unwrap_or(0)
        };

        drive_bytes[best_drive] += size;
        drive_buckets[best_drive].push((f_path, size, is_media));
    }

    Some(SimulationPlan {
        files,
        drive_bytes,
        drive_buckets,
        total_drives,
    })
}

pub fn execute_striping(
    src_path: &Path,
    targets: &[PathBuf],
    plan: SimulationPlan,
    keep_backup: bool,
    ue5_safe_mode: bool,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut on_progress: impl FnMut(usize, usize, &str, f32),
) -> Result<usize> {
    for target in targets {
        validate_distinct_paths(src_path, target)?;
    }

    if let Err((os_err, dev_mode)) = platform_file_ops().test_symlink_privilege() {
        return Err(SymStripeError::SymlinkPrivilege {
            code: os_err,
            dev_mode,
        });
    }

    for (idx, target) in targets.iter().enumerate() {
        let required = plan.drive_bytes[idx + 1];
        if let Some(free) = platform_file_ops()
            .get_free_disk_space_bytes(target)
            .filter(|&free| free < required + DISK_SAFETY_RESERVE_BYTES)
        {
            return Err(SymStripeError::InsufficientSpace {
                drive: target.clone(),
                required: required + DISK_SAFETY_RESERVE_BYTES,
                available: free,
            });
        }
    }

    let files_to_move: usize = plan.drive_buckets.iter().skip(1).map(|b| b.len()).sum();
    let total_bytes_to_move: u64 = plan
        .drive_buckets
        .iter()
        .skip(1)
        .flat_map(|b| b.iter().map(|f| f.1))
        .sum();

    let op_id = generate_op_id(src_path);
    let journal = OperationJournal::new()?;
    let total_files = plan.files.len() as u64;

    journal.record_start(&OperationRecord {
        id: op_id.clone(),
        op_type: OperationType::Striping,
        source_path: src_path.to_string_lossy().to_string(),
        target_paths: targets
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect(),
        started_at: std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        status: OperationStatus::InProgress,
        files_total: total_files,
        files_completed: 0,
    })?;

    let result = with_transaction(|txn| {
        let mut manifest = load_manifest(src_path).unwrap_or_else(|| StripingManifest {
            game_path: src_path.to_string_lossy().to_string(),
            total_drives: plan.total_drives,
            files: Vec::new(),
        });

        let mut moved_count = 0;
        let mut bytes_moved_so_far: u64 = 0;
        let progress_throttler = ProgressThrottler::new(30);

        for (target_idx, bucket) in plan.drive_buckets.clone().into_iter().enumerate().skip(1) {
            let target_root = &targets[target_idx - 1];

            for (f_path, size, _) in bucket {
                if cancel
                    .map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
                    .unwrap_or(false)
                {
                    return Err(SymStripeError::Aborted);
                }
                let rel = match f_path.strip_prefix(src_path) {
                    Ok(r) => r,
                    Err(_) => continue,
                };

                let filename = rel
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();

                if filename.to_lowercase().starts_with("pakchunk0-")
                    || filename.to_lowercase().starts_with("global.")
                {
                    continue;
                }

                let target_file = target_root.join(rel);
                let target_parent = target_file.parent().unwrap();
                let _ = fs::create_dir_all(target_parent);

                let current_file_idx = moved_count + 1;

                let target_tmp = target_file.with_extension("symstripe_tmp");
                let mut progress_cb = |transferred: u64, _total: u64| {
                    let current_total = bytes_moved_so_far + transferred;
                    let global_pct = if total_bytes_to_move > 0 {
                        (current_total as f64 / total_bytes_to_move as f64).clamp(0.0, 1.0) as f32
                    } else {
                        1.0
                    };
                    if progress_throttler.should_update() {
                        on_progress(current_file_idx, files_to_move, &filename, global_pct);
                    }
                    // Returning false aborts CopyFileExW for this file.
                    !cancel
                        .map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
                        .unwrap_or(false)
                };

                let copy_res = platform_file_ops().copy_file_with_progress(
                    &f_path,
                    &target_tmp,
                    &mut progress_cb,
                );

                if let Err(e) = copy_res {
                    let _ = fs::remove_file(&target_tmp);
                    return Err(SymStripeError::Io {
                        context: format!("Failed to copy file '{}'", f_path.display()),
                        source: std::io::Error::other(e),
                    });
                }

                if let Err(e) = fs::rename(&target_tmp, &target_file) {
                    let _ = fs::remove_file(&target_tmp);
                    return Err(SymStripeError::Io {
                        context: format!(
                            "Failed to finalize destination file '{}'",
                            target_file.display()
                        ),
                        source: std::io::Error::other(e),
                    });
                }

                let is_ucas = f_path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("ucas"));

                // UNIFIED ATOMIC COMPANION PROCESSING
                if ue5_safe_mode && is_ucas {
                    for ext in COMPANION_EXTENSIONS {
                        let comp_src = f_path.with_extension(ext);
                        let comp_dst = target_file.with_extension(ext);
                        let comp_tmp = comp_dst.with_extension("symstripe_tmp");

                        let mut dummy_cb = |_, _| true;
                        if comp_src.exists()
                            && platform_file_ops()
                                .copy_file_with_progress(&comp_src, &comp_tmp, &mut dummy_cb)
                                .is_ok()
                        {
                            if fs::rename(&comp_tmp, &comp_dst).is_ok() {
                                let comp_stage = PathBuf::from(format!(
                                    "{}.symstripe_stage",
                                    comp_src.to_string_lossy()
                                ));
                                let comp_backup =
                                    PathBuf::from(format!("{}.backup", comp_src.to_string_lossy()));

                                let comp_dest = if keep_backup {
                                    &comp_backup
                                } else {
                                    &comp_stage
                                };

                                txn.record_rename(&comp_src, comp_dest);

                                if fs::rename(&comp_src, comp_dest).is_ok() {
                                    let comp_sym_target = platform_file_ops()
                                        .get_volume_guid_path(&comp_dst)
                                        .unwrap_or_else(|| comp_dst.clone());

                                    txn.record_symlink(&comp_src);

                                    if platform_file_ops()
                                        .create_symlink(
                                            &comp_sym_target.to_string_lossy(),
                                            &comp_src.to_string_lossy(),
                                        )
                                        .is_ok()
                                    {
                                        if !keep_backup {
                                            let _ = fs::remove_file(&comp_stage);
                                        }
                                    } else {
                                        let _ = fs::remove_file(&comp_dst);
                                        return Err(SymStripeError::Other {
                                            context: format!(
                                                "Failed to create companion symlink for '{}'",
                                                comp_src.display()
                                            ),
                                        });
                                    }
                                }
                            } else {
                                let _ = fs::remove_file(&comp_tmp);
                            }
                        }
                    }
                }

                let stage_path =
                    PathBuf::from(format!("{}.symstripe_stage", f_path.to_string_lossy()));
                let backup_path = PathBuf::from(format!("{}.backup", f_path.to_string_lossy()));
                let stage_destination = if keep_backup {
                    &backup_path
                } else {
                    &stage_path
                };

                txn.record_rename(&f_path, stage_destination);

                if let Err(e) = fs::rename(&f_path, stage_destination) {
                    let _ = fs::remove_file(&target_file);
                    clean_empty_parents(&target_file, target_root);

                    return Err(SymStripeError::Io {
                        context: format!("Failed to rename source file '{}'", f_path.display()),
                        source: std::io::Error::other(e),
                    });
                }

                let symlink_target = platform_file_ops()
                    .get_volume_guid_path(&target_file)
                    .unwrap_or_else(|| target_file.clone());

                txn.record_symlink(&f_path);

                if let Err(sym_err) = platform_file_ops()
                    .create_symlink(&symlink_target.to_string_lossy(), &f_path.to_string_lossy())
                {
                    let _ = fs::rename(stage_destination, &f_path);
                    let _ = fs::remove_file(&target_file);
                    clean_empty_parents(&target_file, target_root);

                    return Err(SymStripeError::Io {
                        context: format!("Symlink creation failed for '{}'", f_path.display()),
                        source: std::io::Error::other(sym_err),
                    });
                }

                if !keep_backup {
                    let _ = fs::remove_file(&stage_path);
                }

                manifest.files.push(ManifestFileEntry {
                    rel_path: rel.to_string_lossy().to_string(),
                    target_drive_idx: target_idx,
                    target_file_path: symlink_target.to_string_lossy().to_string(),
                    size_bytes: size,
                    has_local_backup: keep_backup,
                });
                save_manifest(src_path, &manifest);

                bytes_moved_so_far += size;
                moved_count += 1;

                let final_pct = if total_bytes_to_move > 0 {
                    (bytes_moved_so_far as f64 / total_bytes_to_move as f64).clamp(0.0, 1.0) as f32
                } else {
                    1.0
                };
                if progress_throttler.should_update() {
                    on_progress(moved_count, files_to_move, &filename, final_pct);
                }
            }
        }

        Ok(moved_count)
    });

    match &result {
        Ok(_) => {
            journal.update_progress(&op_id, total_files)?;
            journal.record_complete(&op_id)?;
        }
        Err(_) => {
            let _ = journal.update_status(&op_id, OperationStatus::Failed);
        }
    }

    result
}

pub fn execute_revert(
    src_path: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut on_progress: impl FnMut(usize, usize, f32),
) -> Result<usize> {
    let op_id = generate_op_id(src_path);
    let journal = OperationJournal::new()?;
    let total_files = load_manifest(src_path)
        .map(|m| m.files.len() as u64)
        .unwrap_or(0);

    journal.record_start(&OperationRecord {
        id: op_id.clone(),
        op_type: OperationType::Revert,
        source_path: src_path.to_string_lossy().to_string(),
        target_paths: Vec::new(),
        started_at: std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        status: OperationStatus::InProgress,
        files_total: total_files,
        files_completed: 0,
    })?;

    let result = with_transaction(|_txn| {
        let mut reverted = 0;
        let progress_throttler = ProgressThrottler::new(30);

        if let Some(mut manifest) = load_manifest(src_path) {
            let total = manifest.files.len();

            while !manifest.files.is_empty() {
                if cancel
                    .map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
                    .unwrap_or(false)
                {
                    return Err(SymStripeError::Aborted);
                }
                let entry = manifest.files.remove(0);
                let link_path = src_path.join(&entry.rel_path);
                let target_path = PathBuf::from(&entry.target_file_path);
                let backup_path = PathBuf::from(format!("{}.backup", link_path.to_string_lossy()));

                let mut restored = false;

                if entry.has_local_backup && backup_path.exists() {
                    let _ = fs::remove_file(&link_path);
                    if fs::rename(&backup_path, &link_path).is_ok() {
                        let _ = fs::remove_file(&target_path);
                        if let Some(target_parent) = target_path.parent() {
                            clean_empty_parents(&target_path, target_parent);
                        }
                        restored = true;
                    }
                } else if target_path.exists() {
                    let _ = fs::remove_file(&link_path);
                    let mut dummy_cb = |_, _| true;
                    if platform_file_ops()
                        .copy_file_with_progress(&target_path, &link_path, &mut dummy_cb)
                        .is_ok()
                    {
                        let _ = fs::remove_file(&target_path);
                        if let Some(target_parent) = target_path.parent() {
                            clean_empty_parents(&target_path, target_parent);
                        }
                        restored = true;
                    }
                }

                restore_companion_files(&link_path, &target_path);

                if restored {
                    reverted += 1;
                }

                if manifest.files.is_empty() {
                    delete_manifest(src_path);
                } else {
                    save_manifest(src_path, &manifest);
                }

                let pct = if total > 0 {
                    reverted as f32 / total as f32
                } else {
                    1.0
                };
                if progress_throttler.should_update() {
                    on_progress(reverted, total, pct);
                }
            }
        }

        Ok(reverted)
    });

    match &result {
        Ok(_) => {
            journal.update_progress(&op_id, total_files)?;
            journal.record_complete(&op_id)?;
        }
        Err(_) => {
            let _ = journal.update_status(&op_id, OperationStatus::Failed);
        }
    }

    result
}

fn restore_companion_files(link_path: &Path, target_path: &Path) {
    if link_path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("ucas"))
    {
        for ext in COMPANION_EXTENSIONS {
            let comp_primary = link_path.with_extension(ext);
            let comp_target = target_path.with_extension(ext);
            let comp_backup = PathBuf::from(format!("{}.backup", comp_primary.to_string_lossy()));

            if comp_backup.exists() {
                let _ = fs::remove_file(&comp_primary);
                if fs::rename(&comp_backup, &comp_primary).is_ok() {
                    let _ = fs::remove_file(&comp_target);
                }
            } else if comp_target.exists() {
                let _ = fs::remove_file(&comp_primary);
                let mut dummy_cb = |_, _| true;
                if platform_file_ops()
                    .copy_file_with_progress(&comp_target, &comp_primary, &mut dummy_cb)
                    .is_ok()
                {
                    let _ = fs::remove_file(&comp_target);
                }
            }
        }
    }
}

pub fn execute_consolidate(src_path: &Path, chosen_target_dir: &Path) -> Result<usize> {
    let mut manifest = load_manifest(src_path).ok_or_else(|| SymStripeError::Manifest {
        context: format!(
            "No active manifest found for consolidation in {}",
            src_path.display()
        ),
    })?;

    let chosen_str = chosen_target_dir.to_string_lossy().to_string();
    let chosen_guid_str = platform_file_ops()
        .get_volume_guid_path(chosen_target_dir)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();

    let mut remaining_entries = Vec::new();
    let mut consolidated_count = 0;

    for entry in manifest.files {
        let matches_chosen = entry.target_file_path.starts_with(&chosen_str)
            || (!chosen_guid_str.is_empty()
                && entry.target_file_path.starts_with(&chosen_guid_str));

        if matches_chosen {
            let link_path = src_path.join(&entry.rel_path);
            let target_path = PathBuf::from(&entry.target_file_path);
            let backup_path = PathBuf::from(format!("{}.backup", link_path.to_string_lossy()));

            if entry.has_local_backup && backup_path.exists() {
                let _ = fs::remove_file(&link_path);
                if fs::rename(&backup_path, &link_path).is_ok() {
                    let _ = fs::remove_file(&target_path);
                    clean_empty_parents(&target_path, chosen_target_dir);
                    consolidated_count += 1;
                }
            } else if target_path.exists() {
                let _ = fs::remove_file(&link_path);
                let mut dummy_cb = |_, _| true;
                if platform_file_ops()
                    .copy_file_with_progress(&target_path, &link_path, &mut dummy_cb)
                    .is_ok()
                {
                    let _ = fs::remove_file(&target_path);
                    clean_empty_parents(&target_path, chosen_target_dir);
                    consolidated_count += 1;
                }
            }

            restore_companion_files(&link_path, &target_path);
        } else {
            remaining_entries.push(entry);
        }
    }

    if remaining_entries.is_empty() {
        delete_manifest(src_path);
    } else {
        manifest.files = remaining_entries;
        save_manifest(src_path, &manifest);
    }

    let _ = fs::remove_dir(chosen_target_dir);
    Ok(consolidated_count)
}
