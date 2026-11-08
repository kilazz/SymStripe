use crate::scanner::inspect_game_folder;
use crate::ui::helpers::append_log;
use crate::{AppState, AppWindow};
use parking_lot::Mutex;
use std::path::Path;
use std::sync::Arc;

/// Helper to set up live folder watcher on game directory
pub fn setup_folder_watcher(
    state: &Arc<Mutex<AppState>>,
    path: &Path,
    ui_weak: &slint::Weak<AppWindow>,
) {
    if !path.exists() {
        return;
    }
    let weak_watcher = ui_weak.clone();
    let path_to_watch = path.to_path_buf();
    let closure_path = path_to_watch.clone();

    let watcher_res = crate::watch::DirectoryWatcher::new(&path_to_watch, move |event| {
        for changed_path in event.paths {
            if let Some(ext) = changed_path.extension().and_then(|e| e.to_str()) {
                let ext_lower = ext.to_lowercase();
                if matches!(ext_lower.as_str(), "ucas" | "pak" | "utoc" | "sig") {
                    append_log(
                        &weak_watcher,
                        &format!(
                            "📁 Live update detected: {}. Refreshing view...",
                            changed_path.display()
                        ),
                    );
                    inspect_game_folder(&closure_path, &weak_watcher);
                    break;
                }
            }
        }
    });

    if let Ok(watcher) = watcher_res {
        state.lock().folder_watcher = Some(watcher);
        append_log(
            ui_weak,
            &format!(
                "👀 Live File Watcher active on: {}",
                path_to_watch.display()
            ),
        );
    }
}
