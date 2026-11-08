#[global_allocator]
static GLOBAL: rustfs_mimalloc::MiMalloc = rustfs_mimalloc::MiMalloc;

mod aligned_buf;
mod app;
mod benchmark;
mod cli;
mod config;
mod crash_handler;
mod error;
mod locale;
mod manifest;
mod operation_log;
mod platform;
mod scanner;
mod stripe_math;
mod striping;
mod txn;
mod vfs;
mod watch;
mod zstd_atg;

// Platform-specific modules
#[cfg(target_os = "windows")]
mod service;
#[cfg(target_os = "windows")]
mod telemetry;
#[cfg(target_os = "windows")]
mod ui;
#[cfg(target_os = "windows")]
mod win32;

use config::AppConfig;
use std::collections::VecDeque;

slint::include_modules!();

#[derive(Clone, Debug)]
pub struct MetricPoint {
    pub drive_speeds_mbs: Vec<f32>,
    pub drive_lats_ms: Vec<u64>,
    pub total_mbs: f32,
    pub max_lat_ms: u64,
}

pub struct AppState {
    pub config: AppConfig,
    pub pool_session: Option<Box<dyn crate::platform::PoolSession>>,
    pub folder_watcher: Option<crate::watch::DirectoryWatcher>,
    pub metrics: VecDeque<MetricPoint>,
    pub graph_window_secs: usize,
    pub selected_disk_idx: i32,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let locale = if std::env::var("SYMSTRIPE_LANG").ok().as_deref() == Some("ru") {
        crate::locale::find_and_load("ru")
    } else {
        crate::locale::find_and_load("en")
    };
    let lang = locale.lang().to_string();
    locale::init(locale);

    let args: Vec<String> = std::env::args().collect();
    if crate::cli::maybe_run_cli(&args)?.is_some() {
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    {
        let _ = slint::select_bundled_translation(&lang);
        crate::app::run_gui()
    }

    #[cfg(not(target_os = "windows"))]
    {
        crate::app::run_headless_notice()
    }
}
