#[global_allocator]
static GLOBAL: rustfs_mimalloc::MiMalloc = rustfs_mimalloc::MiMalloc;

mod aligned_buf;
mod benchmark;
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

use config::{AppConfig, load_config};
use locale::{t, tf};
use operation_log::OperationJournal;
use parking_lot::Mutex;
use slint::CloseRequestResponse;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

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
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let locale = if std::env::var("SYMSTRIPE_LANG").ok().as_deref() == Some("ru") {
        crate::locale::find_and_load("ru")
    } else {
        crate::locale::find_and_load("en")
    };
    locale::init(locale);

    // Process CLI commands
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        match args[1].as_str() {
            #[cfg(target_os = "windows")]
            "--service" => {
                service::run_service()?;
                return Ok(());
            }
            #[cfg(target_os = "windows")]
            "--install-service" => {
                service::install_service()?;
                println!("{}", t("cli.service_installed"));
                println!("{}", t("cli.service_auto_start"));
                return Ok(());
            }
            #[cfg(target_os = "windows")]
            "--uninstall-service" => {
                service::uninstall_service()?;
                println!("✅ {}", t("cli.service_uninstalled"));
                return Ok(());
            }
            #[cfg(not(target_os = "windows"))]
            "--service" | "--install-service" | "--uninstall-service" => {
                eprintln!("{}", t("cli.service_not_available"));
                return Ok(());
            }
            "--list-interrupted" => {
                let journal = OperationJournal::new()?;
                let interrupted = journal.list_interrupted()?;
                if interrupted.is_empty() {
                    println!("{}", t("cli.no_interrupted_ops"));
                } else {
                    println!("{}", t("cli.interrupted_ops_header"));
                    for op in &interrupted {
                        println!(
                            "  ID: {} | Type: {:?} | Source: {} | Status: {:?} | Progress: {}/{}",
                            op.id,
                            op.op_type,
                            op.source_path,
                            op.status,
                            op.files_completed,
                            op.files_total
                        );
                    }
                }
                return Ok(());
            }
            "--recover" => {
                let journal = OperationJournal::new()?;
                let interrupted = journal.list_interrupted()?;
                if interrupted.is_empty() {
                    println!("{}", t("cli.no_interrupted_to_recover"));
                } else {
                    println!(
                        "{}",
                        tf(
                            "cli.interrupted_found",
                            &[("count", &interrupted.len().to_string())]
                        )
                    );
                    for op in &interrupted {
                        println!("  ID: {} | Source: {}", op.id, op.source_path);
                    }
                }
                return Ok(());
            }
            "--apply-striping" => {
                if args.len() < 4 {
                    eprintln!("{}", t("cli.apply_striping_usage"));
                    eprintln!("{}", t("cli.apply_striping_example"));
                    return Ok(());
                }
                let src_dir = PathBuf::from(&args[2]);
                let targets: Vec<PathBuf> = args[3..].iter().map(PathBuf::from).collect();

                if !src_dir.exists() {
                    eprintln!(
                        "{}",
                        tf(
                            "cli.source_not_exists",
                            &[("path", &src_dir.display().to_string())]
                        )
                    );
                    return Ok(());
                }

                println!("{}", t("cli.striping_start"));
                println!(
                    "   {}",
                    tf("cli.source", &[("path", &src_dir.display().to_string())])
                );
                println!(
                    "   {}",
                    tf("cli.targets", &[("targets", &format!("{:?}", targets))])
                );

                let min_size_mb = 64u64;
                let exclusions = "exe, dll, pdb, utoc, sig";
                let media_extensions = "bik, bk2, mp4, fsb, pck, wem";
                let keep_backup = true;
                let aggressive_media = false;
                let ue5_safe_mode = true;

                let threshold = min_size_mb * 1024 * 1024;
                let excl_list: Vec<String> = exclusions
                    .split(',')
                    .map(|s| s.trim().trim_start_matches('.').to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
                let media_list: Vec<String> = media_extensions
                    .split(',')
                    .map(|s| s.trim().trim_start_matches('.').to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();

                let plan = crate::striping::calculate_allocation_plan(
                    &src_dir,
                    &targets,
                    threshold,
                    &excl_list,
                    &media_list,
                    aggressive_media,
                    ue5_safe_mode,
                )
                .ok_or_else(|| {
                    Box::new(std::io::Error::other(
                        "No files matching criteria found for striping.",
                    )) as Box<dyn std::error::Error>
                })?;

                println!(
                    "{}",
                    tf(
                        "cli.plan",
                        &[
                            ("count", &plan.files.len().to_string()),
                            (
                                "gb",
                                &format!(
                                    "{:.2}",
                                    plan.drive_bytes.iter().sum::<u64>() as f64 / 1e9
                                )
                            ),
                        ]
                    )
                );

                let moved_count = crate::striping::execute_striping(
                    &src_dir,
                    &targets,
                    plan,
                    keep_backup,
                    ue5_safe_mode,
                    |curr, total, name, pct| {
                        println!("   [{}/{}] {} ({:.0}%)", curr, total, name, pct * 100.0);
                    },
                )?;

                println!(
                    "{}",
                    tf("cli.striping_done", &[("count", &moved_count.to_string())])
                );
                return Ok(());
            }
            _ => {}
        }
    }

    #[cfg(target_os = "windows")]
    {
        crate::platform::platform_file_ops().boost_process_priority();
        crash_handler::setup_crash_handler();

        match crate::platform::platform_file_ops().check_winfsp_service() {
            Ok(()) => {}
            Err(e) => {
                eprintln!("⚠️  WARNING: WinFsp service not available:");
                eprintln!("      {e}");
                eprintln!("      Virtual disk (VFS RAID-0) will not work.");
                eprintln!("      Install WinFsp: https://winfsp.dev/");
                eprintln!("      Restart as Administrator.\n");
            }
        }

        let app = AppWindow::new()?;
        let initial_config = load_config()?;

        let state = Arc::new(Mutex::new(AppState {
            config: initial_config,
            pool_session: None,
            folder_watcher: None,
            metrics: VecDeque::with_capacity(300),
            graph_window_secs: 60,
        }));

        // Check for interrupted operations and log directly into GUI system console
        let journal = OperationJournal::new()?;
        let interrupted = journal.list_interrupted()?;
        if !interrupted.is_empty() {
            let warn_text = format!(
                "⚠️ WARNING: {} interrupted operation(s) detected from previous run. Use CLI --recover.",
                interrupted.len()
            );
            crate::ui::helpers::append_log(&app.as_weak(), &warn_text);
        }

        ui::profile::init_ui_state(&app, state.clone());
        let _tray_icon = telemetry::init_tray_and_telemetry(state.clone(), app.as_weak());
        ui::bind_ui_handlers(&app, state.clone());

        app.window()
            .on_close_requested(move || CloseRequestResponse::HideWindow);

        app.run()?;
        state.lock().pool_session = None;
    }

    #[cfg(not(target_os = "windows"))]
    {
        println!("{}", t("cli.linux_mode"));
        println!("{}", t("cli.no_gui"));
        println!("{}", t("cli.use_cli"));

        let _state = Arc::new(Mutex::new(AppState {
            config: load_config()?,
            pool_session: None,
            folder_watcher: None,
            metrics: VecDeque::with_capacity(300),
            graph_window_secs: 60,
        }));

        println!("{}", t("cli.ready"));
    }

    Ok(())
}
