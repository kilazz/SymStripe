use crate::locale::t;
use crate::scanner::get_drive_color;
use crate::striping::{calculate_allocation_plan, parse_ext_list};
use crate::ui::helpers::{TaskKind, append_log, spawn_job, update_status, update_status_error};
use crate::{AppState, AppWindow, StripeBlockUI};
use parking_lot::Mutex;
use slint::{ModelRc, SharedString, StandardListViewItem, VecModel};
use std::path::PathBuf;
use std::sync::Arc;

pub fn bind_preview(app: &AppWindow, state: Arc<Mutex<AppState>>, weak: slint::Weak<AppWindow>) {
    let state_arc = state;
    let weak2 = weak.clone();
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
            let min_mb = min_mb.max(1) as u64;
            let threshold = min_mb * 1024 * 1024;
            let st_lock = state_arc.clone();

            spawn_job(
                TaskKind::Preview,
                "Preview Striping",
                weak2.clone(),
                move |w, _token| {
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
                        update_status_error(&w, "Error: No secondary drives specified.");
                        return;
                    }

                    let src_path = PathBuf::from(&src);
                    if !src_path.exists() {
                        append_log(&w, "Error: Primary directory does not exist!");
                        update_status_error(&w, "Error: Invalid primary directory.");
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
                                color_heat: slint::Color::from_rgb_u8(14, 165, 233),
                                is_cached: false,
                                heat_level: 0,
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
                                list_rows.push(format!(
                                    "   ├─ {} {} ({:.1} MB){}",
                                    tag, name, mb, b_tag
                                ));

                                visualizer_items.push(StripeBlockUI {
                                    id: chunk_counter,
                                    label: format!("Chunk #{}", chunk_counter + 1).into(),
                                    file_name: name.to_string().into(),
                                    offset_str: format!(
                                        "0x{:08X}",
                                        chunk_counter * 16 * 1024 * 1024
                                    )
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
                                    color_heat: slint::Color::from_rgb_u8(14, 165, 233),
                                    is_cached: false,
                                    heat_level: 0,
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

                    append_log(&w, &t("ui.preview_complete"));
                    update_status(&w, "Preview complete.");
                },
            );
        },
    );
}
