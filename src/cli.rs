//! Command-line entry points. Pure headless operations only — the GUI
//! bootstrap lives in [`crate::app::run_gui`] and the CLI dispatcher
//! must not import `slint` widgets.

use crate::locale::{t, tf};
use crate::operation_log::OperationJournal;
use std::path::PathBuf;

/// Handles `--service`, `--install-service`, `--list-interrupted`,
/// `--recover` and `--apply-striping` arguments.
///
/// Returns `Ok(Some(()))` if a CLI argument was consumed and the process
/// should exit, `Ok(None)` if it should fall through to the GUI.
pub fn maybe_run_cli(args: &[String]) -> Result<Option<()>, Box<dyn std::error::Error>> {
    if args.len() <= 1 {
        return Ok(None);
    }

    match args[1].as_str() {
        #[cfg(target_os = "windows")]
        "--service" => {
            crate::service::run_service()?;
            return Ok(Some(()));
        }
        #[cfg(target_os = "windows")]
        "--install-service" => {
            crate::service::install_service()?;
            println!("{}", t("cli.service_installed"));
            println!("{}", t("cli.service_auto_start"));
            return Ok(Some(()));
        }
        #[cfg(target_os = "windows")]
        "--uninstall-service" => {
            crate::service::uninstall_service()?;
            println!("✅ {}", t("cli.service_uninstalled"));
            return Ok(Some(()));
        }
        #[cfg(not(target_os = "windows"))]
        "--service" | "--install-service" | "--uninstall-service" => {
            eprintln!("{}", t("cli.service_not_available"));
            return Ok(Some(()));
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
            return Ok(Some(()));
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
            return Ok(Some(()));
        }
        "--apply-striping" => {
            run_headless_striping(args)?;
            return Ok(Some(()));
        }
        _ => {}
    }

    Ok(None)
}

fn run_headless_striping(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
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
                    &format!("{:.2}", plan.drive_bytes.iter().sum::<u64>() as f64 / 1e9)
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
        None,
        |curr, total, name, pct| {
            println!("   [{}/{}] {} ({:.0}%)", curr, total, name, pct * 100.0);
        },
    )?;

    println!(
        "{}",
        tf("cli.striping_done", &[("count", &moved_count.to_string())])
    );
    Ok(())
}
