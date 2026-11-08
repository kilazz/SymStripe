use crate::config::save_config;
use crate::platform::platform_file_ops;
use crate::scanner::{get_drive_color, inspect_game_folder};
use crate::striping::{
    auto_detect_threshold, calculate_allocation_plan, execute_consolidate, execute_revert,
    execute_striping, parse_ext_list, verify_and_repair_integrity,
};
use crate::ui::helpers::{append_log, try_start_task, update_status};
use crate::{AppState, AppWindow, StripeBlockUI};
use parking_lot::Mutex;
use rfd::FileDialog;
use slint::{ComponentHandle, ModelRc, SharedString, StandardListViewItem, VecModel};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Helper to set up live folder watcher on game directory
fn setup_folder_watcher(
    state: &Arc<Mutex<AppState>>,
    path: &Path,
    ui_weak: &slint::Weak<AppWindow>,
) {
    if !path.exists() {
        return;
    }
    let weak_watcher = ui_weak.clone();
    let path_to_watch = path.to_path_buf();
    let closure_path = path_to_watch.clone();

    let watcher_res = crate::watch::DirectoryWatcher::new(&path_to_watch, move |event| {
        for changed_path in event.paths {
            if let Some(ext) = changed_path.extension().and_then(|e| e.to_str()) {
                let ext_lower = ext.to_lowercase();
                if matches!(ext_lower.as_str(), "ucas" | "pak" | "utoc" | "sig") {
                    append_log(
                        &weak_watcher,
                        &format!(
                            "📁 Live update detected: {}. Refreshing view...",
                            changed_path.display()
                        ),
                    );
                    inspect_game_folder(&closure_path, &weak_watcher);
                    break;
                }
            }
        }
    });

    if let Ok(watcher) = watcher_res {
        state.lock().folder_watcher = Some(watcher);
        append_log(
            ui_weak,
            &format!(
                "👀 Live File Watcher active on: {}",
                path_to_watch.display()
            ),
        );
    }
}

pub fn bind_paradigm1_handlers(app: &AppWindow, state: Arc<Mutex<AppState>>) {
    let ui_weak = app.as_weak();
    let weak = ui_weak.clone();
    let state_arc = state.clone();

    app.on_browse_primary_folder(move || {
        if let Some(p) = FileDialog::new().pick_folder() {
            let p_str = p.to_string_lossy().to_string();
            let mut st = state_arc.lock();
            let idx = st.config.active_profile_index;
            if let Some(prof) = st.config.profiles.get_mut(idx) {
                prof.primary_path = p_str.clone();
                let _ = save_config(&st.config);
            }
            inspect_game_folder(&p, &weak);
            setup_folder_watcher(&state_arc, &p, &weak);
            p_str.into()
        } else {
            "".into()
        }
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_primary_folder_changed(move |new_path| {
        let p = PathBuf::from(new_path.as_str());
        if p.exists() {
            inspect_game_folder(&p, &weak);
            setup_folder_watcher(&state_arc, &p, &weak);
        }
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_add_target_drive(move || {
        if let Some(folder) = FileDialog::new().pick_folder() {
            let mut st = state_arc.lock();
            let folder_str = folder.to_string_lossy().to_string();
            let idx = st.config.active_profile_index;

            let items = if let Some(prof) = st.config.profiles.get_mut(idx) {
                prof.secondary_targets.push(folder_str);
                super::helpers::build_target_drive_items(&prof.secondary_targets)
            } else {
                return;
            };

            let _ = save_config(&st.config);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_target_drives_list(ModelRc::new(VecModel::from(items)));
            });
            append_log(&weak, "Target destination drive added to profile.");
        }
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_clear_target_drives(move || {
        let mut st = state_arc.lock();
        let idx = st.config.active_profile_index;
        if let Some(prof) = st.config.profiles.get_mut(idx) {
            prof.secondary_targets.clear();
            let _ = save_config(&st.config);
        }
        let _ = weak.upgrade_in_event_loop(|ui| {
            ui.set_target_drives_list(ModelRc::new(VecModel::from(Vec::new())));
        });
        append_log(&weak, "Secondary target drives cleared.");
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_consolidate_target_drive(move || {
        let st_lock = state_arc.clone();

        try_start_task(weak.clone(), "Consolidate Target Drive", move |w| {
            let (src_dir, targets) = {
                let st = st_lock.lock();
                let idx = st.config.active_profile_index;
                let prof = &st.config.profiles[idx];
                (prof.primary_path.clone(), prof.secondary_targets.clone())
            };

            if targets.is_empty() {
                append_log(&w, "No target drives to consolidate.");
                return;
            }

            let src_path = PathBuf::from(&src_dir);
            if !platform_file_ops().confirm(
                "Confirm Consolidation",
                &format!(
                    "This will move all striped files from '{}' back to the primary drive.\n\nContinue?",
                    src_path.display()
                ),
            ) {
                append_log(&w, "Consolidation canceled by user.");
                return;
            }

            append_log(
                &w,
                "Select secondary target folder to consolidate & free...",
            );
            let Some(chosen_folder) = FileDialog::new().pick_folder() else {
                append_log(&w, "Consolidation canceled.");
                return;
            };

            let chosen_str = chosen_folder.to_string_lossy().to_string();
            append_log(&w, &format!("Consolidating files from: {}", chosen_str));

            if let Err(e) = platform_file_ops().validate_directory(&src_path) {
                append_log(&w, &format!("Error: {}", e));
                update_status(&w, "Validation failed.");
                return;
            }

            let _ = w.upgrade_in_event_loop(|ui| {
                ui.set_is_processing(true);
                ui.set_progress(0.0);
            });

            match execute_consolidate(&src_path, &chosen_folder) {
                Ok(count) => {
                    let items = {
                        let mut st = st_lock.lock();
                        let idx = st.config.active_profile_index;
                        if let Some(_prof) = st.config.profiles.get_mut(idx) {
                            _prof.secondary_targets.retain(|t| t != &chosen_str);
                            super::helpers::build_target_drive_items(&_prof.secondary_targets)
                        } else {
                            Vec::new()
                        }
                    };

                    if !items.is_empty() {
                        let _ = save_config(&st_lock.lock().config);
                        let _ = w.upgrade_in_event_loop(move |ui| {
                            ui.set_target_drives_list(ModelRc::new(VecModel::from(items)));
                        });
                    }

                    inspect_game_folder(&src_path, &w);
                    let _ = w.upgrade_in_event_loop(|ui| {
                        ui.set_progress(1.0);
                        ui.set_is_processing(false);
                        ui.set_status_msg("Target drive consolidated and freed.".into());
                    });
                    append_log(&w, &format!("Successfully consolidated {} file(s).", count));
                }
                Err(err) => {
                    append_log(&w, &format!("Error: {}", err));
                    update_status(&w, "Consolidation failed.");
                }
            };
        });
    });

    let weak = ui_weak.clone();
    app.on_auto_detect_threshold(move |src_dir, exclusions_str| {
        let src = src_dir.to_string();
        let excl = exclusions_str.to_string();

        try_start_task(weak.clone(), "Auto Detect Threshold", move |w| {
            let src_path = PathBuf::from(&src);
            if !src_path.exists() {
                append_log(&w, "Error: Primary directory does not exist!");
                return;
            }

            let excl_list = parse_ext_list(&excl);
            update_status(&w, "Auto-detecting optimal threshold...");

            if let Some(optimal_mb) = auto_detect_threshold(&src_path, &excl_list) {
                append_log(
                    &w,
                    &format!(
                        "Auto-Detect: Set threshold to {} MB to cover ~85% of data.",
                        optimal_mb
                    ),
                );
                let _ = w.upgrade_in_event_loop(move |ui| {
                    ui.set_min_size_mb_text(optimal_mb.to_string().into());
                });
                update_status(&w, "Threshold optimized.");
            } else {
                append_log(&w, "Auto-Detect failed: No suitable files found.");
            }
        });
    });

    let weak = ui_weak.clone();
    app.on_verify_integrity(move |src_dir| {
        let src = src_dir.to_string();

        try_start_task(weak.clone(), "Verify Storage Integrity", move |w| {
            let src_path = PathBuf::from(&src);
            append_log(&w, "--- VERIFYING STORAGE INTEGRITY ---");
            update_status(&w, "Verifying manifest and target files...");

            match verify_and_repair_integrity(&src_path) {
                Ok((intact, repaired)) => {
                    append_log(
                        &w,
                        &format!("Integrity check complete: {} file(s) intact.", intact),
                    );
                    if repaired > 0 {
                        append_log(
                            &w,
                            &format!("⚠️ [ALERT] {} missing file(s) detected! Auto-restored from .backup.", repaired),
                        );
                    }
                    inspect_game_folder(&src_path, &w);
                    update_status(&w, "Integrity verified.");
                }
                Err(err) => {
                    append_log(&w, &format!("Integrity error: {}", err));
                    update_status(&w, "Verification failed.");
                }
            }
        });
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_preview_striping(
        move |src_dir,
              min_mb,
              exclusions_str,
              media_exts_str,
              keep_backup,
              aggressive_media,
              ue5_safe_mode| {
            let src = src_dir.to_string();
            let excl = exclusions_str.to_string();
            let media = media_exts_str.to_string();
            let threshold = (min_mb as u64) * 1024 * 1024;
            let st_lock = state_arc.clone();

            try_start_task(weak.clone(), "Preview Striping", move |w| {
                let targets: Vec<PathBuf> = {
                    let st = st_lock.lock();
                    let idx = st.config.active_profile_index;
                    st.config.profiles[idx]
                        .secondary_targets
                        .iter()
                        .map(PathBuf::from)
                        .collect()
                };

                if targets.is_empty() {
                    append_log(&w, "Error: Add at least one secondary drive!");
                    update_status(&w, "Error: No secondary drives specified.");
                    return;
                }

                let src_path = PathBuf::from(&src);
                if !src_path.exists() {
                    append_log(&w, "Error: Primary directory does not exist!");
                    update_status(&w, "Error: Invalid primary directory.");
                    return;
                }

                let excl_list = parse_ext_list(&excl);
                let media_list = parse_ext_list(&media);
                let mode_str = if ue5_safe_mode {
                    "Unreal Engine IoStore Safe Mode (Companion Sync & Protection)"
                } else {
                    "Standard Direct File Symlinks"
                };
                append_log(
                    &w,
                    &format!("--- PREVIEW ANALYSIS (Strategy: {}) ---", mode_str),
                );

                let Some(plan) = calculate_allocation_plan(
                    &src_path,
                    &targets,
                    threshold,
                    &excl_list,
                    &media_list,
                    aggressive_media,
                    ue5_safe_mode,
                ) else {
                    append_log(&w, "No files matching criteria found for striping.");
                    update_status(&w, "No eligible files found.");
                    return;
                };

                let mut list_rows = Vec::new();
                let mut visualizer_items = Vec::new();

                let d1_gb = plan.drive_bytes[0] as f64 / 1e9;
                list_rows.push(format!(
                    "▼ 📁 [DRIVE 1: PRIMARY] — {} archives ({:.2} GB retained)",
                    plan.drive_buckets[0].len(),
                    d1_gb
                ));
                let mut chunk_counter = 0;
                for (f_path, size, _) in &plan.drive_buckets[0] {
                    if let Ok(rel) = f_path.strip_prefix(&src_path) {
                        let name = rel.file_name().unwrap_or_default().to_string_lossy();
                        let mb = *size as f64 / (1024.0 * 1024.0);
                        list_rows.push(format!("   ├─ [LOCAL] {} ({:.1} MB)", name, mb));

                        visualizer_items.push(StripeBlockUI {
                            id: chunk_counter,
                            label: format!("Chunk #{}", chunk_counter + 1).into(),
                            file_name: name.to_string().into(),
                            offset_str: format!("0x{:08X}", chunk_counter * 16 * 1024 * 1024)
                                .into(),
                            size_str: format!("{:.1} MB", mb).into(),
                            drive_name: "Drive 1 (Primary)".into(),
                            status_str: "Retained Locally".into(),
                            color_drive: get_drive_color(0),
                            is_cached: false,
                        });
                        chunk_counter += 1;
                    }
                }

                for (t_idx, target_files) in plan.drive_buckets.iter().enumerate().skip(1) {
                    let target_dir = &targets[t_idx - 1];
                    let dt_gb = plan.drive_bytes[t_idx] as f64 / 1e9;
                    list_rows.push(format!(
                        "▼ 📁 [DRIVE {}: TARGET ({})] — {} archives ({:.2} GB relocated)",
                        t_idx + 1,
                        target_dir.display(),
                        target_files.len(),
                        dt_gb
                    ));

                    for (f_path, size, _) in target_files {
                        if let Ok(rel) = f_path.strip_prefix(&src_path) {
                            let name = rel.file_name().unwrap_or_default().to_string_lossy();
                            let mb = *size as f64 / (1024.0 * 1024.0);
                            let tag = if ue5_safe_mode {
                                "[IoStore Symlink]"
                            } else {
                                "[to Symlink]"
                            };
                            let b_tag = if keep_backup { " [.backup]" } else { "" };
                            list_rows
                                .push(format!("   ├─ {} {} ({:.1} MB){}", tag, name, mb, b_tag));

                            visualizer_items.push(StripeBlockUI {
                                id: chunk_counter,
                                label: format!("Chunk #{}", chunk_counter + 1).into(),
                                file_name: name.to_string().into(),
                                offset_str: format!("0x{:08X}", chunk_counter * 16 * 1024 * 1024)
                                    .into(),
                                size_str: format!("{:.1} MB", mb).into(),
                                drive_name: format!(
                                    "Drive {} ({})",
                                    t_idx + 1,
                                    target_dir.display()
                                )
                                .into(),
                                status_str: "Relocated (Parallel Extent)".into(),
                                color_drive: get_drive_color(t_idx),
                                is_cached: false,
                            });
                            chunk_counter += 1;
                        }
                    }
                }

                let total_size: u64 = plan.drive_bytes.iter().sum();
                let summary = format!(
                    "Total: {} files ({:.1} GB) | Drive 1: {:.1} GB | Split: {:.1} GB",
                    plan.files.len(),
                    total_size as f64 / 1e9,
                    plan.drive_bytes[0] as f64 / 1e9,
                    (total_size - plan.drive_bytes[0]) as f64 / 1e9
                );

                let _ = w.upgrade_in_event_loop(move |ui| {
                    ui.set_summary_text(summary.into());
                    let items: Vec<StandardListViewItem> = list_rows
                        .into_iter()
                        .map(|s| StandardListViewItem::from(SharedString::from(s)))
                        .collect();
                    ui.set_file_list(ModelRc::new(VecModel::from(items)));
                    ui.set_visualizer_blocks(ModelRc::new(VecModel::from(visualizer_items)));
                });

                append_log(&w, "Preview complete. Ready to distribute.");
                update_status(&w, "Preview complete.");
            });
        },
    );

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_apply_striping(
        move |src_dir,
              min_mb,
              exclusions_str,
              media_exts_str,
              keep_backup,
              aggressive_media,
              ue5_safe_mode| {
            let src = src_dir.to_string();
            let excl = exclusions_str.to_string();
            let media = media_exts_str.to_string();
            let threshold = (min_mb as u64) * 1024 * 1024;
            let st_lock = state_arc.clone();

            try_start_task(weak.clone(), "Apply Striping", move |w| {
                {
                    let mut st = st_lock.lock();
                    let idx = st.config.active_profile_index;
                    if let Some(prof) = st.config.profiles.get_mut(idx) {
                        prof.primary_path = src.clone();
                        prof.min_size_mb = min_mb.to_string();
                        prof.exclusions = excl.clone();
                        prof.media_extensions = media.clone();
                        prof.keep_backup = keep_backup;
                        prof.aggressive_media = aggressive_media;
                        prof.ue5_safe_mode = ue5_safe_mode;
                        let _ = save_config(&st.config);
                    }
                }

                let targets: Vec<PathBuf> = {
                    let st = st_lock.lock();
                    let idx = st.config.active_profile_index;
                    st.config.profiles[idx]
                        .secondary_targets
                        .iter()
                        .map(PathBuf::from)
                        .collect()
                };

                if targets.is_empty() {
                    append_log(&w, "Error: Add at least one secondary drive!");
                    update_status(&w, "Error: No secondary drives specified.");
                    return;
                }

                let src_path = PathBuf::from(&src);
                let excl_list = parse_ext_list(&excl);
                let media_list = parse_ext_list(&media);

                if !platform_file_ops().confirm(
                    "Confirm Striping",
                    &format!(
                        "This will relocate matching files from '{}' to {} target drive(s).\n\nContinue?",
                        src_path.display(),
                        targets.len()
                    ),
                ) {
                    append_log(&w, "Striping canceled by user.");
                    update_status(&w, "Striping canceled.");
                    return;
                }

                if let Err(e) = platform_file_ops().validate_directory(&src_path) {
                    append_log(&w, &format!("Error: {}", e));
                    update_status(&w, "Validation failed.");
                    return;
                }

                for target in &targets {
                    if let Err(e) = platform_file_ops().validate_directory(target) {
                        append_log(&w, &format!("Error: {}", e));
                        update_status(&w, "Validation failed.");
                        return;
                    }
                }

                let Some(plan) = calculate_allocation_plan(
                    &src_path,
                    &targets,
                    threshold,
                    &excl_list,
                    &media_list,
                    aggressive_media,
                    ue5_safe_mode,
                ) else {
                    append_log(&w, "No files matching criteria found.");
                    update_status(&w, "No files found to stripe.");
                    return;
                };

                let _ = w.upgrade_in_event_loop(|ui| {
                    ui.set_is_processing(true);
                    ui.set_progress(0.0);
                });

                let w_cb = w.clone();
                let res = execute_striping(
                    &src_path,
                    &targets,
                    plan,
                    keep_backup,
                    ue5_safe_mode,
                    move |curr, total, name, pct| {
                        let status_text = format!(
                            "[{}/{}] Transferring {} ({:.0}%)...",
                            curr,
                            total,
                            name,
                            pct * 100.0
                        );
                        let _ = w_cb.upgrade_in_event_loop(move |ui| {
                            ui.set_progress(pct);
                            ui.set_status_msg(status_text.into());
                        });
                    },
                );

                match res {
                    Ok(moved_count) => {
                        inspect_game_folder(&src_path, &w);
                        let _ = w.upgrade_in_event_loop(|ui| {
                            ui.set_progress(1.0);
                            ui.set_is_processing(false);
                            ui.set_is_already_striped(true);
                            ui.set_status_msg("Striping complete! Manifest generated.".into());
                        });
                        append_log(
                            &w,
                            &format!("Operation complete! Relocated {} archive(s).", moved_count),
                        );
                    }
                    Err(err_msg) => {
                        append_log(&w, &format!("{}", err_msg));
                        let _ = w.upgrade_in_event_loop(|ui| {
                            ui.set_is_processing(false);
                            ui.set_status_msg("Striping aborted.".into());
                        });
                    }
                }
            });
        },
    );

    let weak = ui_weak.clone();
    app.on_revert_striping(move |src_dir| {
        let src = src_dir.to_string();

        try_start_task(weak.clone(), "Revert Striping", move |w| {
            let src_path = PathBuf::from(&src);
            if !platform_file_ops().confirm(
                "Confirm Revert",
                &format!(
                    "This will restore all striped files from targets back to '{}'.\n\nContinue?",
                    src_path.display()
                ),
            ) {
                append_log(&w, "Revert canceled by user.");
                update_status(&w, "Revert canceled.");
                return;
            }

            append_log(&w, &format!("Reverting all files to primary: {}", src));
            update_status(&w, "Reverting files...");

            let _ = w.upgrade_in_event_loop(|ui| {
                ui.set_is_processing(true);
                ui.set_progress(0.0);
            });

            let w_cb = w.clone();
            match execute_revert(&src_path, move |curr, total, pct| {
                let msg = format!("Restoring [{}/{}] ({:.0}%)...", curr, total, pct * 100.0);
                let _ = w_cb.upgrade_in_event_loop(move |ui| {
                    ui.set_progress(pct);
                    ui.set_status_msg(msg.into());
                });
            }) {
                Ok(count) => {
                    let _ = w.upgrade_in_event_loop(|ui| {
                        ui.set_progress(1.0);
                        ui.set_is_processing(false);
                        ui.set_is_already_striped(false);
                        ui.set_summary_text("All files restored to primary drive.".into());
                        ui.set_file_list(ModelRc::new(VecModel::from(Vec::new())));
                        ui.set_visualizer_blocks(ModelRc::new(VecModel::from(Vec::new())));
                        ui.set_status_msg("Reversion complete. Manifest deleted.".into());
                    });

                    append_log(
                        &w,
                        &format!("Reversion complete: {} file(s) restored.", count),
                    );
                }
                Err(err_msg) => {
                    append_log(&w, &format!("Revert error: {}", err_msg));
                    let _ = w.upgrade_in_event_loop(|ui| {
                        ui.set_is_processing(false);
                        ui.set_status_msg("Revert failed.".into());
                    });
                }
            }
        });
    });
}
