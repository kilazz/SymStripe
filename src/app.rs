//! GUI bootstrap: the only module that creates the Slint window and
//! wires telemetry/UI handlers. CLI dispatch lives in [`crate::cli`].

use crate::AppState;
use crate::AppWindow;
use crate::config::load_config;
#[cfg(not(target_os = "windows"))]
use crate::locale::t;
use crate::operation_log::OperationJournal;
use parking_lot::Mutex;
use slint::{CloseRequestResponse, ComponentHandle};
use std::collections::VecDeque;
use std::sync::Arc;

#[cfg(target_os = "windows")]
pub fn run_gui() -> Result<(), Box<dyn std::error::Error>> {
    crate::platform::platform_file_ops().boost_process_priority();
    crate::crash_handler::setup_crash_handler();

    match crate::platform::platform_file_ops().check_winfsp_service() {
        Ok(()) => {}
        Err(e) => {
            eprintln!("WARNING: WinFsp service not available:");
            eprintln!("      {e}");
            eprintln!("      Virtual disk (VFS RAID-0) will not work.");
            eprintln!("      Install WinFsp: https://winfsp.dev/");
            eprintln!("      Restart as Administrator.\n");
        }
    }

    let app = AppWindow::new()?;

    // Slint bundled translations must be selected after the window component is initialized
    let initial_lang = crate::locale::locale().lang().to_string();
    let _ = slint::select_bundled_translation(&initial_lang);

    let initial_config = load_config()?;

    let state = Arc::new(Mutex::new(AppState {
        config: initial_config,
        pool_session: None,
        folder_watcher: None,
        metrics: VecDeque::with_capacity(300),
        graph_window_secs: 60,
        selected_disk_idx: 0,
    }));

    let journal = OperationJournal::new()?;
    let interrupted = journal.list_interrupted()?;
    if !interrupted.is_empty() {
        let warn_text = format!(
            "WARNING: {} interrupted operation(s) detected from previous run. Use CLI --recover.",
            interrupted.len()
        );
        crate::ui::helpers::append_log(&app.as_weak(), &warn_text);
    }

    crate::ui::profile::init_ui_state(&app, state.clone());
    let _tray_icon = crate::telemetry::init_tray_and_telemetry(state.clone(), app.as_weak());
    crate::ui::bind_ui_handlers(&app, state.clone());

    app.window()
        .on_close_requested(move || CloseRequestResponse::HideWindow);

    app.run()?;
    state.lock().pool_session = None;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn run_headless_notice() -> Result<(), Box<dyn std::error::Error>> {
    println!("{}", t("cli.linux_mode"));
    println!("{}", t("cli.no_gui"));
    println!("{}", t("cli.use_cli"));

    let _state = Arc::new(Mutex::new(AppState {
        config: load_config()?,
        pool_session: None,
        folder_watcher: None,
        metrics: VecDeque::with_capacity(300),
        graph_window_secs: 60,
        selected_disk_idx: 0,
    }));

    println!("{}", t("cli.ready"));
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn run_gui() -> Result<(), Box<dyn std::error::Error>> {
    run_headless_notice()
}
