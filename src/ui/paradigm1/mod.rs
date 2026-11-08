pub mod apply;
pub mod consolidate;
pub mod preview;
pub mod revert;
pub mod scanner_helpers;
pub mod targets;
pub mod threshold;
pub mod verify;

use crate::{AppState, AppWindow};
use parking_lot::Mutex;
use slint::ComponentHandle;
use std::sync::Arc;

pub(crate) use scanner_helpers::setup_folder_watcher;

pub fn bind_paradigm1_handlers(app: &AppWindow, state: Arc<Mutex<AppState>>) {
    let ui_weak = app.as_weak();
    let state_arc = state.clone();

    // Folder browsing / targets
    targets::bind_browse_primary(app, state_arc.clone(), ui_weak.clone());

    let weak = ui_weak.clone();
    let state_arc2 = state_arc.clone();
    app.on_primary_folder_changed(move |new_path| {
        let p = std::path::PathBuf::from(new_path.as_str());
        if p.exists() {
            crate::scanner::inspect_game_folder(&p, &weak);
            setup_folder_watcher(&state_arc2, &p, &weak);
        }
    });

    targets::bind_add_target(app, state_arc.clone(), ui_weak.clone());
    targets::bind_clear_targets(app, state_arc.clone(), ui_weak.clone());

    // Long operations
    consolidate::bind_consolidate(app, state_arc.clone(), ui_weak.clone());
    threshold::bind_threshold(app, ui_weak.clone());
    verify::bind_verify(app, ui_weak.clone());
    preview::bind_preview(app, state_arc.clone(), ui_weak.clone());
    apply::bind_apply(app, state_arc.clone(), ui_weak.clone());
    revert::bind_revert(app, ui_weak.clone());
}
