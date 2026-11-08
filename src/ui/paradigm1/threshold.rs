use crate::AppWindow;
use crate::locale::{t, tf};
use crate::striping::{auto_detect_threshold, parse_ext_list};
use crate::ui::helpers::{TaskKind, append_log, spawn_job, update_status};
use std::path::PathBuf;

pub fn bind_threshold(app: &AppWindow, weak: slint::Weak<AppWindow>) {
    let weak2 = weak.clone();
    app.on_auto_detect_threshold(move |src_dir, exclusions_str| {
        let src = src_dir.to_string();
        let excl = exclusions_str.to_string();

        spawn_job(
            TaskKind::AutoDetect,
            "Auto Detect Threshold",
            weak2.clone(),
            move |w, _token| {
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
                        &tf(
                            "ui.auto_detect_threshold",
                            &[("mb", &optimal_mb.to_string())],
                        ),
                    );
                    let _ = w.upgrade_in_event_loop(move |ui| {
                        ui.set_min_size_mb_text(optimal_mb.to_string().into());
                    });
                    update_status(&w, "Threshold optimized.");
                } else {
                    append_log(&w, &t("ui.auto_detect_failed"));
                }
            },
        );
    });
}
