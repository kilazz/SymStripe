use crate::AppWindow;
use crate::locale::{t, tf};
use crate::platform::platform_file_ops;
use crate::striping::execute_revert;
use crate::ui::helpers::{TaskKind, append_log, spawn_job, update_status};
use slint::{ModelRc, VecModel};
use std::path::PathBuf;

pub fn bind_revert(app: &AppWindow, weak: slint::Weak<AppWindow>) {
    let weak2 = weak.clone();
    app.on_revert_striping(move |src_dir| {
        let src = src_dir.to_string();
        let src_path_check = PathBuf::from(&src);
        if !platform_file_ops().confirm(
            "Confirm Revert",
            &format!(
                "This will restore all striped files from targets back to '{}'.\n\nContinue?",
                src_path_check.display()
            ),
        ) {
            append_log(&weak2, &t("ui.revert_canceled"));
            update_status(&weak2, "Revert canceled.");
            return;
        }

        spawn_job(
            TaskKind::Revert,
            "Revert Striping",
            weak2.clone(),
            move |w, token| {
                let src_path = PathBuf::from(&src);
                append_log(&w, &format!("Reverting all files to primary: {}", src));
                update_status(&w, "Reverting files...");

                let _ = w.upgrade_in_event_loop(|ui| {
                    ui.set_is_processing(true);
                    ui.set_progress(0.0);
                });

                let w_cb = w.clone();
                match execute_revert(
                    &src_path,
                    Some(token.as_atomic()),
                    move |curr, total, pct| {
                        let msg =
                            format!("Restoring [{}/{}] ({:.0}%)...", curr, total, pct * 100.0);
                        let _ = w_cb.upgrade_in_event_loop(move |ui| {
                            ui.set_progress(pct);
                            ui.set_status_msg(msg.into());
                        });
                    },
                ) {
                    Ok(count) => {
                        let _ = w.upgrade_in_event_loop(|ui| {
                            ui.set_progress(1.0);
                            ui.set_is_processing(false);
                            ui.set_is_already_striped(false);
                            ui.set_status_is_error(false);
                            ui.set_summary_text("All files restored to primary drive.".into());
                            ui.set_file_list(ModelRc::new(VecModel::from(Vec::new())));
                            ui.set_visualizer_blocks(ModelRc::new(VecModel::from(Vec::new())));
                            ui.set_status_msg("Reversion complete. Manifest deleted.".into());
                        });

                        append_log(
                            &w,
                            &tf("ui.revert_complete", &[("count", &count.to_string())]),
                        );
                    }
                    Err(err_msg) => {
                        append_log(&w, &format!("Revert error: {}", err_msg));
                        let _ = w.upgrade_in_event_loop(|ui| {
                            ui.set_is_processing(false);
                            ui.set_status_is_error(true);
                            ui.set_status_msg("Revert failed.".into());
                        });
                    }
                }
            },
        );
    });
}
