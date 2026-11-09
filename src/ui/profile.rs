use crate::config::{Profile, save_config};
use crate::locale;
use crate::scanner::{inspect_game_folder, inspect_pool_storage};
use crate::ui::helpers::{apply_profile_to_ui, sync_profile_to_ui};
use crate::{AppState, AppWindow};
use parking_lot::Mutex;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn bind_profile_handlers(app: &AppWindow, state: Arc<Mutex<AppState>>) {
    let ui_weak = app.as_weak();
    let weak = ui_weak.clone();
    let state_arc = state.clone();

    app.on_profile_selected(move |idx| {
        let mut st = state_arc.lock();
        let idx = (idx as usize).min(st.config.profiles.len().saturating_sub(1));
        st.config.active_profile_index = idx;
        let _ = save_config(&st.config);

        if let Some(prof) = st.config.profiles.get(idx).cloned() {
            let w = weak.clone();
            let prof_ui = prof.clone();
            let session = st.pool_session.as_deref();

            if prof_ui.mode_idx == 0 && !prof_ui.primary_path.is_empty() {
                inspect_game_folder(Path::new(&prof_ui.primary_path), &w);
            } else if prof_ui.mode_idx == 1 && !prof_ui.pool_members.is_empty() {
                let members: Vec<PathBuf> =
                    prof_ui.pool_members.iter().map(PathBuf::from).collect();
                inspect_pool_storage(&members, prof_ui.pool_stripe_mb, &w, session);
            }

            let _ = weak.upgrade_in_event_loop(move |ui| {
                sync_profile_to_ui(&ui, &prof_ui);
            });

            append_log_weak(
                &weak,
                &locale::tf("ui.profile_switched", &[("name", &prof.name)]),
            );
        }
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_create_profile(move || {
        let mut st = state_arc.lock();
        let new_count = st.config.profiles.len() + 1;
        let new_profile = Profile {
            name: format!("Profile {}", new_count),
            ..Profile::default()
        };
        st.config.profiles.push(new_profile);
        let new_idx = st.config.profiles.len() - 1;
        st.config.active_profile_index = new_idx;
        let _ = save_config(&st.config);

        let names: Vec<SharedString> = st
            .config
            .profiles
            .iter()
            .map(|p| p.name.clone().into())
            .collect();
        let prof = st.config.profiles[new_idx].clone();
        let prof_name = prof.name.clone();

        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_profile_names(ModelRc::new(VecModel::from(names)));
            ui.set_active_profile_idx(new_idx as i32);
            sync_profile_to_ui(&ui, &prof);
            ui.set_file_list(ModelRc::new(VecModel::from(Vec::new())));
            ui.set_visualizer_blocks(ModelRc::new(VecModel::from(Vec::new())));
            ui.set_summary_text("Ready for analysis.".into());
            ui.set_is_already_striped(false);
        });
        append_log_weak(
            &weak,
            &locale::tf("ui.profile_created", &[("name", &prof_name)]),
        );
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_delete_profile(move || {
        let mut st = state_arc.lock();
        if st.config.profiles.len() <= 1 {
            append_log_weak(&weak, &locale::t("ui.profile_cannot_delete"));
            return;
        }

        let curr_idx = st.config.active_profile_index;
        let deleted_name = st.config.profiles.remove(curr_idx).name;
        st.config.active_profile_index = st
            .config
            .active_profile_index
            .min(st.config.profiles.len() - 1);
        let _ = save_config(&st.config);

        let names: Vec<SharedString> = st
            .config
            .profiles
            .iter()
            .map(|p| p.name.clone().into())
            .collect();
        let new_active_idx = st.config.active_profile_index;
        let prof = st.config.profiles[new_active_idx].clone();

        let w = weak.clone();
        let session = st.pool_session.as_deref();
        if prof.mode_idx == 0 && !prof.primary_path.is_empty() {
            inspect_game_folder(Path::new(&prof.primary_path), &w);
        } else if prof.mode_idx == 1 && !prof.pool_members.is_empty() {
            let members: Vec<PathBuf> = prof.pool_members.iter().map(PathBuf::from).collect();
            inspect_pool_storage(&members, prof.pool_stripe_mb, &w, session);
        }

        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_profile_names(ModelRc::new(VecModel::from(names)));
            ui.set_active_profile_idx(new_active_idx as i32);
            sync_profile_to_ui(&ui, &prof);
        });
        append_log_weak(
            &weak,
            &locale::tf("ui.profile_deleted", &[("name", &deleted_name)]),
        );
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_mode_switched(move |mode_idx| {
        let (members, stripe_mb, primary) = {
            let mut st = state_arc.lock();
            let idx = st.config.active_profile_index;
            if let Some(prof) = st.config.profiles.get_mut(idx) {
                prof.mode_idx = mode_idx;
                let _ = save_config(&st.config);
            }
            let prof = &st.config.profiles[idx];
            (
                prof.pool_members
                    .iter()
                    .map(PathBuf::from)
                    .collect::<Vec<_>>(),
                prof.pool_stripe_mb,
                prof.primary_path.clone(),
            )
        };

        let st = state_arc.lock();
        let session = st.pool_session.as_deref();

        if mode_idx == 0 && !primary.is_empty() {
            inspect_game_folder(Path::new(&primary), &weak);
        } else if mode_idx == 1 && !members.is_empty() {
            inspect_pool_storage(&members, stripe_mb, &weak, session);
        }

        let mode_name = if mode_idx == 0 {
            "In-Place Game Optimizer (Source -> Targets)"
        } else {
            "Virtual Storage Pool (Unified Multi-Drive VFS)"
        };
        append_log_weak(
            &weak,
            &format!("Architecture Paradigm switched to: {}", mode_name),
        );
    });
}

fn append_log_weak(ui_handle: &slint::Weak<AppWindow>, msg: &str) {
    crate::ui::helpers::append_log(ui_handle, msg);
}

/// Initialises UI state from the current config and active locale on startup.
pub fn init_ui_state(app: &AppWindow, state: Arc<Mutex<AppState>>) {
    let st = state.lock();
    let profile_names: Vec<SharedString> = st
        .config
        .profiles
        .iter()
        .map(|p| p.name.clone().into())
        .collect();
    app.set_profile_names(ModelRc::new(VecModel::from(profile_names)));
    app.set_auto_start_enabled(st.config.auto_start);

    // Sync active locale to compact EN / RU switcher
    let current_lang = locale::locale().lang().to_string();
    app.set_current_locale(current_lang.as_str().into());
    app.set_active_locale_idx(if current_lang == "ru" { 1 } else { 0 });

    let active_idx = st
        .config
        .active_profile_index
        .min(st.config.profiles.len().saturating_sub(1));
    app.set_active_profile_idx(active_idx as i32);

    if let Some(prof) = st.config.profiles.get(active_idx) {
        apply_profile_to_ui(prof, app, &app.as_weak());
    }
}
