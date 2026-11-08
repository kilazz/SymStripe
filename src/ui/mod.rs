pub mod diagnostics;
pub mod helpers;
pub mod paradigm1;
pub mod paradigm2;
pub mod profile;

use crate::{AppState, AppWindow};
use parking_lot::Mutex;
use std::sync::Arc;

/// Binds every Slint callback to its domain logic.
/// Entry point called from `src/main.rs`.
pub fn bind_ui_handlers(app: &AppWindow, state: Arc<Mutex<AppState>>) {
    profile::bind_profile_handlers(app, state.clone());
    paradigm1::bind_paradigm1_handlers(app, state.clone());
    paradigm2::bind_paradigm2_handlers(app, state.clone());
    diagnostics::bind_diagnostics_handlers(app, state.clone());
    helpers::bind_shared_handlers(app, state);
}
