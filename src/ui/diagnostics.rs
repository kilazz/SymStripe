use crate::benchmark::{run_benchmark_test, run_vfs_benchmark};
use crate::locale::{t, tf};
use crate::platform::platform_file_ops;
use crate::ui::helpers::{TaskKind, append_log, spawn_job, update_status};
use crate::{AppState, AppWindow, SmartDiskUI, VolumeDiagUI};
use parking_lot::Mutex;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn bind_diagnostics_handlers(app: &AppWindow, state: Arc<Mutex<AppState>>) {
    let ui_weak = app.as_weak();
    let weak = ui_weak.clone();
    let state_arc = state.clone();

    app.on_copy_ai_report(move || {
        let st = state_arc.lock();
        let mut report = String::from("=== SYMSTRIPE AI DIAGNOSTIC REPORT ===\n");
        let win = st.graph_window_secs;
        let skip = st.metrics.len().saturating_sub(win);

        let mut d1_max = 0.0_f32;
        let mut d2_max = 0.0_f32;
        let mut max_lat = 0u64;
        let mut count = 0;

        for pt in st.metrics.iter().skip(skip) {
            d1_max = d1_max.max(pt.drive_speeds_mbs.first().copied().unwrap_or(0.0));
            d2_max = d2_max.max(pt.drive_speeds_mbs.get(1).copied().unwrap_or(0.0));
            max_lat = max_lat.max(pt.max_lat_ms);
            count += 1;
        }

        report.push_str(&format!("Window Analyzed: {} seconds\n", count));
        report.push_str(&format!("Drive 1: Peak Read: {:.1} MB/s\n", d1_max));
        report.push_str(&format!("Drive 2: Peak Read: {:.1} MB/s\n", d2_max));
        report.push_str(&format!("Max Array Latency: {} ms\n", max_lat));

        use std::io::Write;
        use std::process::{Command, Stdio};
        if let Ok(mut child) = Command::new("clip").stdin(Stdio::piped()).spawn()
            && let Some(mut stdin) = child.stdin.take()
        {
            let _ = stdin.write_all(report.as_bytes());
        }

        append_log(&weak, &t("AI diagnostic report copied to clipboard."));
    });

    let state_arc = state.clone();
    app.on_set_graph_window(move |secs| {
        state_arc.lock().graph_window_secs = secs as usize;
    });

    let weak = ui_weak.clone();
    app.on_block_clicked(move |idx| {
        append_log(&weak, &format!("Inspecting physical block #{}", idx + 1));
    });

    let weak = ui_weak.clone();
    app.on_purge_standby_cache(move || {
        let w = weak.clone();
        match platform_file_ops().purge_standby_list_and_file_cache() {
            Ok(()) => {
                append_log(
                    &w,
                    &t("Standby list and system file cache purged successfully."),
                );
                update_status(&w, &t("Standby cache purged."));
            }
            Err(err) => {
                append_log(
                    &w,
                    &tf("Failed to purge standby cache: {err}", &[("err", &err)]),
                );
                update_status(&w, "Purge failed.");
            }
        }
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_run_benchmark(move || {
        let st_lock = state_arc.clone();

        spawn_job(
            TaskKind::Benchmark,
            "Hardware Benchmark",
            weak.clone(),
            move |w, token| {
                if token.is_cancelled() {
                    return;
                }
                let (src_dir, targets, mode_str, vfs_mount) = {
                    let st = st_lock.lock();
                    let idx = st.config.active_profile_index;
                    let prof = &st.config.profiles[idx];

                    let mount = if prof.mode_idx == 1 && st.pool_session.is_some() {
                        Some(prof.pool_mount_point.clone())
                    } else {
                        None
                    };

                    if prof.mode_idx == 0 {
                        (
                            prof.primary_path.clone(),
                            prof.secondary_targets
                                .iter()
                                .map(PathBuf::from)
                                .collect::<Vec<_>>(),
                            "In-Place Optimizer".to_string(),
                            mount,
                        )
                    } else {
                        let members: Vec<PathBuf> =
                            prof.pool_members.iter().map(PathBuf::from).collect();
                        let src = members
                            .first()
                            .map(|p| p.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let tgts = if members.len() > 1 {
                            members[1..].to_vec()
                        } else {
                            Vec::new()
                        };
                        (src, tgts, "Virtual Storage Pool".to_string(), mount)
                    }
                };

                if src_dir.is_empty() || targets.is_empty() {
                    append_log(
                        &w,
                        &format!(
                            "Error: [{}] requires at least 2 distinct drive locations.",
                            mode_str
                        ),
                    );
                    return;
                }

                let total_drives = 1 + targets.len();
                append_log(
                    &w,
                    &tf(
                        "Starting parallel storage benchmark across {drives} drive(s) [{mode}]...",
                        &[("drives", &total_drives.to_string()), ("mode", &mode_str)],
                    ),
                );
                update_status(
                    &w,
                    &t("Profiling host RAM bandwidth and Direct I/O latency..."),
                );

                if token.is_cancelled() {
                    let _ = w.upgrade_in_event_loop(|ui| {
                        ui.set_is_processing(false);
                    });
                    return;
                }

                let _ = w.upgrade_in_event_loop(|ui| {
                    ui.set_is_processing(true);
                    ui.set_progress(0.2);
                });

                if token.is_cancelled() {
                    let _ = w.upgrade_in_event_loop(|ui| {
                        ui.set_is_processing(false);
                    });
                    append_log(&w, "Benchmark cancelled by user.");
                    return;
                }

                match run_benchmark_test(Path::new(&src_dir), &targets) {
                    Ok(res) => {
                        append_log(&w, &t("--- STORAGE BUS & BUFFER TELEMETRY ---"));
                        append_log(
                            &w,
                            &tf(
                                "Host RAM Bandwidth: {gb} GB/s",
                                &[("gb", &format!("{:.1}", res.ram_bandwidth_gbs))],
                            ),
                        );
                        append_log(
                            &w,
                            &tf(
                                "Cold Physical Read ({bus}): {mb} MB/s",
                                &[
                                    ("bus", &res.bus_label),
                                    ("mb", &format!("{:.1}", res.disk_cold_mbs)),
                                ],
                            ),
                        );
                        append_log(
                            &w,
                            &tf(
                                "Warm Cached Read ({bus}): {mb} MB/s",
                                &[
                                    ("bus", &res.bus_label),
                                    ("mb", &format!("{:.1}", res.disk_warm_mbs)),
                                ],
                            ),
                        );

                        append_log(&w, &t("--- PARALLEL ARRAY READ PERFORMANCE ---"));
                        append_log(
                            &w,
                            &tf(
                                "Single Drive Read: {mb} MB/s",
                                &[("mb", &format!("{:.1}", res.single_speed_mbs))],
                            ),
                        );
                        for (d_idx, spd) in res.per_drive_speeds_mbs.iter().enumerate() {
                            append_log(
                                &w,
                                &tf(
                                    "Drive {drive} Speed: {mb} MB/s",
                                    &[
                                        ("drive", &(d_idx + 1).to_string()),
                                        ("mb", &format!("{:.1}", spd)),
                                    ],
                                ),
                            );
                        }
                        append_log(
                            &w,
                            &tf(
                                "Parallel Multi-Drive Read ({drives} drives): {mb} MB/s",
                                &[
                                    ("drives", &res.drives_tested.to_string()),
                                    ("mb", &format!("{:.1}", res.parallel_speed_mbs)),
                                ],
                            ),
                        );
                        append_log(
                            &w,
                            &tf(
                                "Measured Acceleration Boost: {boost}%",
                                &[("boost", &format!("{:+.1}", res.boost_percentage))],
                            ),
                        );

                        append_log(&w, &t("--- ASSET STREAMING SIMULATION (RANDOM I/O) ---"));
                        append_log(
                            &w,
                            &tf(
                                "Streaming IOPS: {iops} ops/s",
                                &[("iops", &format!("{:.1}", res.streaming_iops))],
                            ),
                        );
                        append_log(
                            &w,
                            &tf(
                                "Streaming Throughput: {mb} MB/s",
                                &[("mb", &format!("{:.1}", res.streaming_throughput_mbs))],
                            ),
                        );
                        append_log(
                            &w,
                            &tf(
                                "Average Latency: {lat} ms",
                                &[("lat", &format!("{:.2}", res.avg_latency_ms))],
                            ),
                        );
                        append_log(
                            &w,
                            &tf(
                                "Streaming Stalls (>250ms): {stalls}",
                                &[("stalls", &res.streaming_stalls.to_string())],
                            ),
                        );

                        if let Some(mount_path) = vfs_mount {
                            append_log(&w, " ");
                            append_log(&w, &t("--- VFS ACCELERATION LAYER BENCHMARK ---"));
                            update_status(&w, &t("Profiling VFS RAM Cache & Async IoEngine..."));

                            let v_path =
                                PathBuf::from(format!("{}\\", mount_path.trim_end_matches('\\')));

                            if let Ok(vfs_res) = run_vfs_benchmark(&v_path) {
                                append_log(
                                    &w,
                                    &tf(
                                        "VFS Sequential Read: {mb} MB/s",
                                        &[("mb", &format!("{:.1}", vfs_res.seq_read_mbs))],
                                    ),
                                );
                                append_log(
                                    &w,
                                    &tf(
                                        "VFS Streaming IOPS: {iops} ops/s",
                                        &[("iops", &format!("{:.1}", vfs_res.streaming_iops))],
                                    ),
                                );
                                append_log(
                                    &w,
                                    &tf(
                                        "VFS Streaming Throughput: {mb} MB/s",
                                        &[(
                                            "mb",
                                            &format!("{:.1}", vfs_res.streaming_throughput_mbs),
                                        )],
                                    ),
                                );
                                append_log(
                                    &w,
                                    &tf(
                                        "VFS Average Latency: {lat} ms",
                                        &[("lat", &format!("{:.2}", vfs_res.avg_latency_ms))],
                                    ),
                                );
                                append_log(
                                    &w,
                                    &tf(
                                        "VFS Streaming Stalls: {stalls}",
                                        &[("stalls", &vfs_res.stalls.to_string())],
                                    ),
                                );

                                let hw_iops = res.streaming_iops.max(1.0);
                                let vfs_boost =
                                    ((vfs_res.streaming_iops - hw_iops) / hw_iops) * 100.0;
                                append_log(
                                    &w,
                                    &tf(
                                        "VFS Software Acceleration Boost: {boost}%",
                                        &[("boost", &format!("{:+.1}", vfs_boost))],
                                    ),
                                );
                            }
                        }

                        let _ = w.upgrade_in_event_loop(move |ui| {
                            ui.set_bench_ram_bandwidth(
                                format!("{:.1} GB/s", res.ram_bandwidth_gbs).into(),
                            );
                            ui.set_bench_cold_io(format!("{:.0} MB/s", res.disk_cold_mbs).into());
                            ui.set_bench_warm_io(format!("{:.0} MB/s", res.disk_warm_mbs).into());
                            ui.set_bench_parallel_speed(
                                format!("{:.1} MB/s", res.parallel_speed_mbs).into(),
                            );
                            ui.set_bench_boost_pct(format!("{:+.1}%", res.boost_percentage).into());
                            ui.set_bench_streaming_iops(
                                format!("{:.0} ops/s", res.streaming_iops).into(),
                            );
                            ui.set_bench_avg_latency(
                                format!("{:.2} ms", res.avg_latency_ms).into(),
                            );
                            ui.set_bench_stalls_count(res.streaming_stalls as i32);
                            ui.set_has_bench_results(true);

                            ui.set_progress(1.0);
                            ui.set_is_processing(false);
                            ui.set_status_is_error(false);
                            ui.set_status_msg(t("Benchmark completed.").into());
                        });
                    }
                    Err(err) => {
                        append_log(
                            &w,
                            &tf("Benchmark failed: {err}", &[("err", &err.to_string())]),
                        );
                        let _ = w.upgrade_in_event_loop(|ui| {
                            ui.set_is_processing(false);
                            ui.set_status_is_error(true);
                            ui.set_status_msg("Benchmark failed.".into());
                        });
                    }
                }
            },
        );
    });

    let weak = ui_weak.clone();
    app.on_scan_drives(move || {
        spawn_job(
            TaskKind::Scan,
            "Scan Drives",
            weak.clone(),
            move |w, _token| {
                append_log(&w, &t("--- PHYSICAL DISK & S.M.A.R.T. STATUS ---"));
                update_status(&w, &t("Querying hardware S.M.A.R.T. status..."));

                let smart_disks = platform_file_ops().query_smart_disks();
                let mut warning_found = false;
                let mut smart_ui_items = Vec::new();

                for disk in &smart_disks {
                    let symbol = if disk.is_healthy {
                        "[OK]"
                    } else {
                        warning_found = true;
                        "[ALERT]"
                    };
                    append_log(
                        &w,
                        &format!(
                            "{} [{}] {} - Status: {}",
                            symbol, disk.media_type, disk.name, disk.health_status
                        ),
                    );

                    smart_ui_items.push(SmartDiskUI {
                        name: disk.name.clone().into(),
                        media_type: disk.media_type.clone().into(),
                        health_status: disk.health_status.clone().into(),
                        is_healthy: disk.is_healthy,
                    });
                }

                if warning_found {
                    append_log(
                        &w,
                        &t("⚠️ S.M.A.R.T. Alert detected on one or more drives!"),
                    );
                    let _ = w.upgrade_in_event_loop(|ui| {
                        ui.set_smart_alert_text(
                            "⚠️ S.M.A.R.T. Warning detected! Keep Safe Mode (.backup) enabled."
                                .into(),
                        );
                    });
                } else {
                    append_log(
                        &w,
                        &t("✅ All queried physical drives report Healthy S.M.A.R.T. status."),
                    );
                    let _ = w.upgrade_in_event_loop(|ui| {
                        ui.set_smart_alert_text("".into());
                    });
                }

                append_log(&w, &t("--- DIRECTSTORAGE BYPASSIO STATUS ---"));
                let mut vol_ui_items = Vec::new();
                let mut any_bypass = false;

                for (root, free_gb, total_gb) in platform_file_ops().get_logical_volumes() {
                    let path = Path::new(&root);
                    let status = platform_file_ops().query_bypass_io(path);
                    let bus = platform_file_ops().get_path_bus_type(path);
                    let badge = if status.is_supported {
                        "🟢 [BYPASSIO READY]"
                    } else {
                        "⚪ [STANDARD STREAM]"
                    };

                    append_log(
                        &w,
                        &format!("Volume {}: {} - {}", root, badge, status.reason),
                    );
                    if status.is_supported {
                        any_bypass = true;
                    }

                    vol_ui_items.push(VolumeDiagUI {
                        root: root.into(),
                        bus_type: bus.into(),
                        is_bypassio_supported: status.is_supported,
                        bypassio_reason: status.reason.into(),
                        free_gb: format!("{:.1} GB", free_gb).into(),
                        total_gb: format!("{:.1} GB", total_gb).into(),
                    });
                }

                let _ = w.upgrade_in_event_loop(move |ui| {
                    ui.set_smart_diagnostics(ModelRc::new(VecModel::from(smart_ui_items)));
                    ui.set_volume_diagnostics(ModelRc::new(VecModel::from(vol_ui_items)));
                    ui.set_is_directstorage_ready(any_bypass);
                    ui.set_status_msg("Diagnostics scan complete.".into());
                });

                update_status(&w, &t("Diagnostics scan complete."));
            },
        );
    });
}
