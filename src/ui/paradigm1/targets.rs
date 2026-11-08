use crate::config::save_config;
use crate::locale::t;
use crate::scanner::inspect_game_folder;
use crate::ui::helpers::append_log;
use crate::{AppState, AppWindow};
use parking_lot::Mutex;
use rfd::FileDialog;
use slint::{ModelRc, VecModel};
use std::sync::Arc;

use super::setup_folder_watcher;

pub fn bind_browse_primary(
    app: &AppWindow,
    state: Arc<Mutex<AppState>>,
    weak: slint::Weak<AppWindow>,
) {
    let state_arc = state.clone();
    let weak2 = weak.clone();
    app.on_browse_primary_folder(move || {
        if let Some(p) = FileDialog::new().pick_folder() {
            let p_str = p.to_string_lossy().to_string();
            let mut st = state_arc.lock();
            let idx = st.config.active_profile_index;
            if let Some(prof) = st.config.profiles.get_mut(idx) {
                prof.primary_path = p_str.clone();
                let _ = save_config(&st.config);
            }
            inspect_game_folder(&p, &weak2);
            setup_folder_watcher(&state_arc, &p, &weak2);
            p_str.into()
        } else {
            "".into()
        }
    });
}

pub fn bind_add_target(app: &AppWindow, state: Arc<Mutex<AppState>>, weak: slint::Weak<AppWindow>) {
    let state_arc = state;
    let weak2 = weak.clone();
    app.on_add_target_drive(move || {
        if let Some(folder) = FileDialog::new().pick_folder() {
            let mut st = state_arc.lock();
            let folder_str = folder.to_string_lossy().to_string();
            let idx = st.config.active_profile_index;

            let items = if let Some(prof) = st.config.profiles.get_mut(idx) {
                prof.secondary_targets.push(folder_str);
                crate::ui::helpers::build_target_drive_items(&prof.secondary_targets)
            } else {
                return;
            };

            let _ = save_config(&st.config);
            let _ = weak2.upgrade_in_event_loop(move |ui| {
                ui.set_target_drives_list(ModelRc::new(VecModel::from(items)));
            });
            append_log(&weak2, &t("ui.target_drive_added"));
        }
    });
}

pub fn bind_clear_targets(
    app: &AppWindow,
    state: Arc<Mutex<AppState>>,
    weak: slint::Weak<AppWindow>,
) {
    let state_arc = state;
    let weak2 = weak.clone();
    app.on_clear_target_drives(move || {
        let mut st = state_arc.lock();
        let idx = st.config.active_profile_index;
        if let Some(prof) = st.config.profiles.get_mut(idx) {
            prof.secondary_targets.clear();
            let _ = save_config(&st.config);
        }
        let _ = weak2.upgrade_in_event_loop(|ui| {
            ui.set_target_drives_list(ModelRc::new(VecModel::from(Vec::new())));
        });
        append_log(&weak2, &t("ui.target_drives_cleared"));
    });
}
