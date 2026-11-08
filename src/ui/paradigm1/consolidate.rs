use crate::config::save_config;
use crate::locale::{t, tf};
use crate::platform::platform_file_ops;
use crate::scanner::inspect_game_folder;
use crate::striping::execute_consolidate;
use crate::ui::helpers::{TaskKind, append_log, spawn_job, update_status_error};
use crate::{AppState, AppWindow};
use parking_lot::Mutex;
use rfd::FileDialog;
use slint::{ModelRc, VecModel};
use std::path::PathBuf;
use std::sync::Arc;

pub fn bind_consolidate(
    app: &AppWindow,
    state: Arc<Mutex<AppState>>,
    weak: slint::Weak<AppWindow>,
) {
    let state_arc = state;
    let weak2 = weak.clone();
    app.on_consolidate_target_drive(move || {
        let st_lock = state_arc.clone();

        // Dialogs run on the UI thread (this handler). `rfd` panics/fails
        // when invoked from a worker thread without an HWND, so the legacy
        // pattern of picking inside `spawn_job` must not return.
        let (src_dir, targets) = {
            let st = st_lock.lock();
            let idx = st.config.active_profile_index;
            let prof = &st.config.profiles[idx];
            (prof.primary_path.clone(), prof.secondary_targets.clone())
        };
        if targets.is_empty() {
            append_log(&weak2, "No target drives to consolidate.");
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
            append_log(&weak2, &t("ui.consolidation_canceled"));
            return;
        }
        append_log(
            &weak2,
            "Select secondary target folder to consolidate & free...",
        );
        let Some(chosen_folder) = FileDialog::new().pick_folder() else {
            append_log(&weak2, &t("ui.consolidation_canceled"));
            return;
        };
        let chosen_str = chosen_folder.to_string_lossy().to_string();
        append_log(&weak2, &tf("ui.consolidation_start", &[("folder", &chosen_str)]));

        spawn_job(
            TaskKind::Consolidate,
            "Consolidate Target Drive",
            weak2.clone(),
            move |w, token| {
                if token.is_cancelled() {
                    return;
                }

                if let Err(e) = platform_file_ops().validate_directory(&src_path) {
                    append_log(&w, &format!("Error: {}", e));
                    update_status_error(&w, "Validation failed.");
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
                                crate::ui::helpers::build_target_drive_items(&_prof.secondary_targets)
                            } else {
                                Vec::new()
                            }
                        };

                        {
                            let _ = save_config(&st_lock.lock().config);
                            let _ = w.upgrade_in_event_loop(move |ui| {
                                ui.set_target_drives_list(ModelRc::new(VecModel::from(items)));
                            });
                        }

                        inspect_game_folder(&src_path, &w);
                        let _ = w.upgrade_in_event_loop(|ui| {
                            ui.set_progress(1.0);
                            ui.set_is_processing(false);
                            ui.set_status_is_error(false);
                            ui.set_status_msg("Target drive consolidated and freed.".into());
                        });
                        append_log(
                            &w,
                            &tf("ui.consolidation_success", &[("count", &count.to_string())]),
                        );
                    }
                    Err(err) => {
                        append_log(
                            &w,
                            &tf("ui.consolidation_error", &[("err", &err.to_string())]),
                        );
                        let _ = w.upgrade_in_event_loop(|ui| {
                            ui.set_is_processing(false);
                        });
                        update_status_error(&w, "Consolidation failed.");
                    }
                };
            },
        );
    });
}
