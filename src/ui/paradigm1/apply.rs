use crate::config::save_config;
use crate::locale::{t, tf};
use crate::platform::platform_file_ops;
use crate::scanner::inspect_game_folder;
use crate::striping::{calculate_allocation_plan, execute_striping, parse_ext_list};
use crate::ui::helpers::{TaskKind, append_log, spawn_job, update_status, update_status_error};
use crate::{AppState, AppWindow};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;

pub fn bind_apply(app: &AppWindow, state: Arc<Mutex<AppState>>, weak: slint::Weak<AppWindow>) {
    let state_arc = state;
    let weak2 = weak.clone();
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
            let min_mb = min_mb.max(1) as u64;
            let threshold = min_mb * 1024 * 1024;
            let st_lock = state_arc.clone();

            // Confirm dialog on the UI thread ( MessageBox from a worker
            // thread has no HWND context on Windows).
            {
                let targets_check: Vec<PathBuf> = {
                    let st = st_lock.lock();
                    let idx = st.config.active_profile_index;
                    st.config.profiles[idx]
                        .secondary_targets
                        .iter()
                        .map(PathBuf::from)
                        .collect()
                };
                if targets_check.is_empty() {
                    append_log(&weak2, "Error: Add at least one secondary drive!");
                    update_status_error(&weak2, "Error: No secondary drives specified.");
                    return;
                }
                let src_path_check = PathBuf::from(&src);
                if !platform_file_ops().confirm(
                    "Confirm Striping",
                    &format!(
                        "This will relocate matching files from '{}' to {} target drive(s).\n\nContinue?",
                        src_path_check.display(),
                        targets_check.len()
                    ),
                ) {
                    append_log(&weak2, "Striping canceled by user.");
                    update_status(&weak2, "Striping canceled.");
                    return;
                }
            }

            spawn_job(TaskKind::Striping, "Apply Striping", weak2.clone(), move |w, token| {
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
                    update_status_error(&w, "Error: No secondary drives specified.");
                    return;
                }

                let src_path = PathBuf::from(&src);
                let excl_list = parse_ext_list(&excl);
                let media_list = parse_ext_list(&media);

                if let Err(e) = platform_file_ops().validate_directory(&src_path) {
                    append_log(&w, &format!("Error: {}", e));
                    update_status_error(&w, "Validation failed.");
                    return;
                }

                for target in &targets {
                    if let Err(e) = platform_file_ops().validate_directory(target) {
                        append_log(&w, &format!("Error: {}", e));
                        update_status_error(&w, "Validation failed.");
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
                    Some(token.as_atomic()),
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
                            ui.set_status_is_error(false);
                            ui.set_status_msg("Striping complete! Manifest generated.".into());
                        });
                        append_log(
                            &w,
                            &tf("ui.striping_complete", &[("count", &moved_count.to_string())]),
                        );
                    }
                    Err(err_msg) => {
                        append_log(&w, &format!("{}", err_msg));
                        let _ = w.upgrade_in_event_loop(|ui| {
                            ui.set_is_processing(false);
                            ui.set_status_is_error(true);
                            ui.set_status_msg("Striping aborted.".into());
                        });
                        append_log(&w, &t("ui.striping_aborted"));
                    }
                }
            });
        },
    );
}
