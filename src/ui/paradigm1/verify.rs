use crate::AppWindow;
use crate::locale::tf;
use crate::scanner::inspect_game_folder;
use crate::striping::verify_and_repair_integrity;
use crate::ui::helpers::{TaskKind, append_log, spawn_job, update_status, update_status_error};
use std::path::PathBuf;

pub fn bind_verify(app: &AppWindow, weak: slint::Weak<AppWindow>) {
    let weak2 = weak.clone();
    app.on_verify_integrity(move |src_dir| {
        let src = src_dir.to_string();

        spawn_job(
            TaskKind::Verify,
            "Verify Storage Integrity",
            weak2.clone(),
            move |w, _token| {
                let src_path = PathBuf::from(&src);
                append_log(&w, "--- VERIFYING STORAGE INTEGRITY ---");
                update_status(&w, "Verifying manifest and target files...");

                match verify_and_repair_integrity(&src_path) {
                    Ok((intact, repaired)) => {
                        append_log(
                            &w,
                            &tf("ui.integrity_complete", &[("count", &intact.to_string())]),
                        );
                        if repaired > 0 {
                            append_log(
                                &w,
                                &tf("ui.integrity_repaired", &[("count", &repaired.to_string())]),
                            );
                        }
                        inspect_game_folder(&src_path, &w);
                        update_status(&w, "Integrity verified.");
                    }
                    Err(err) => {
                        append_log(&w, &tf("ui.integrity_error", &[("err", &err.to_string())]));
                        update_status_error(&w, "Verification failed.");
                    }
                }
            },
        );
    });
}
