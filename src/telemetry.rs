use crate::platform::platform_file_ops;
use crate::{AppState, AppWindow, MetricPoint, TopologyDiskUI};
use parking_lot::Mutex;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tray_icon::{
    TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

pub const MAX_TRACKED_DRIVES: usize = 8;

pub struct StorageIoTracker {
    pub bytes: [AtomicU64; MAX_TRACKED_DRIVES],
    pub lats_us: [AtomicU64; MAX_TRACKED_DRIVES],
}

impl StorageIoTracker {
    pub const fn new() -> Self {
        Self {
            bytes: [
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
            ],
            lats_us: [
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
            ],
        }
    }

    #[inline]
    pub fn record_io(&self, drive_idx: usize, byte_count: usize, latency_us: u64) {
        if drive_idx < MAX_TRACKED_DRIVES {
            self.bytes[drive_idx].fetch_add(byte_count as u64, Ordering::Relaxed);
            self.lats_us[drive_idx].fetch_max(latency_us, Ordering::Relaxed);
        }
    }
}

pub static GLOBAL_IO_TRACKER: StorageIoTracker = StorageIoTracker::new();

#[inline]
pub fn report_benchmark_io(drive_idx: usize, bytes: usize, latency_us: u64) {
    GLOBAL_IO_TRACKER.record_io(drive_idx, bytes, latency_us);
}

fn fmt_bucket_pct(pct: f32, count: u64) -> String {
    if count == 0 || pct <= 0.0 {
        "0%".to_string()
    } else if pct < 0.001 {
        "<0.1%".to_string()
    } else if pct < 0.1 {
        format!("{:.1}%", pct * 100.0)
    } else {
        format!("{:.0}%", pct * 100.0)
    }
}

pub fn init_tray_and_telemetry(
    state: Arc<Mutex<AppState>>,
    ui_weak: slint::Weak<AppWindow>,
) -> TrayIcon {
    let tray_menu = Menu::new();
    let quit_i = MenuItem::new("Quit", true, None);
    let open_i = MenuItem::new("Open Dashboard", true, None);
    let unmount_i = MenuItem::new("Unmount Virtual Pool", true, None);

    tray_menu
        .append_items(&[
            &open_i,
            &unmount_i,
            &PredefinedMenuItem::separator(),
            &quit_i,
        ])
        .unwrap();

    let quit_id = quit_i.id().clone();
    let open_id = open_i.id().clone();
    let unmount_id = unmount_i.id().clone();

    let rgba = vec![255u8; 16 * 16 * 4];
    let icon = tray_icon::Icon::from_rgba(rgba, 16, 16).unwrap();

    let tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_tooltip("SymStripe Parallel Storage Accelerator")
        .with_icon(icon)
        .build()
        .unwrap();

    let state_telemetry = state;
    let ui_weak_telemetry = ui_weak;

    thread::spawn(move || {
        let mut last_tick = Instant::now();
        let mut last_sec_tick = Instant::now();
        let mut last_topology_refresh = Instant::now();

        let mut accum_bytes: [u64; MAX_TRACKED_DRIVES] = [0; MAX_TRACKED_DRIVES];
        let mut sec_latency_samples: Vec<u64> = Vec::with_capacity(1024);

        static START_TIME: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let app_start_instant = START_TIME.get_or_init(Instant::now);

        loop {
            thread::sleep(Duration::from_millis(250));
            let elapsed = last_tick.elapsed().as_secs_f64();
            last_tick = Instant::now();

            if let Ok(event) = MenuEvent::receiver().try_recv() {
                if event.id == quit_id {
                    {
                        let mut st = state_telemetry.lock();
                        st.pool_session = None;
                    }
                    std::process::exit(0);
                } else if event.id == open_id {
                    let ui = ui_weak_telemetry.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui.upgrade() {
                            let _ = ui.window().show();
                        }
                    });
                } else if event.id == unmount_id {
                    let st_clone = state_telemetry.clone();
                    let ui = ui_weak_telemetry.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        st_clone.lock().pool_session = None;
                        if let Some(ui) = ui.upgrade() {
                            ui.set_is_pool_mounted(false);
                            ui.set_status_msg("Virtual Storage Pool unmounted.".into());
                        }
                    });
                }
            }

            if let Ok(TrayIconEvent::DoubleClick { .. }) = TrayIconEvent::receiver().try_recv() {
                let ui = ui_weak_telemetry.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui.upgrade() {
                        let _ = ui.window().show();
                    }
                });
            }

            let is_dirty = crate::vfs::fs::POOL_TOPOLOGY_DIRTY.swap(false, Ordering::Acquire);
            if is_dirty && last_topology_refresh.elapsed() >= Duration::from_millis(1500) {
                last_topology_refresh = Instant::now();
                let (members, stripe_mb) = {
                    let st = state_telemetry.lock();
                    let idx = st.config.active_profile_index;
                    let prof = &st.config.profiles[idx];
                    (
                        prof.pool_members
                            .iter()
                            .map(PathBuf::from)
                            .collect::<Vec<_>>(),
                        prof.pool_stripe_mb,
                    )
                };
                let st = state_telemetry.lock();
                crate::scanner::inspect_pool_storage(
                    &members,
                    stripe_mb,
                    &ui_weak_telemetry,
                    st.pool_session.as_deref(),
                );
            }

            let (stats_io, stats_graph) = {
                let mut st = state_telemetry.lock();

                let mut current_bytes = [0u64; MAX_TRACKED_DRIVES];

                for (i, byte) in current_bytes.iter_mut().enumerate() {
                    *byte += GLOBAL_IO_TRACKER.bytes[i].swap(0, Ordering::Relaxed);
                    let l = GLOBAL_IO_TRACKER.lats_us[i].swap(0, Ordering::Relaxed);
                    if l > 0 {
                        sec_latency_samples.push(l);
                    }
                }

                let (names, hit_rate, saved_gb, engine_name) =
                    if let Some(session) = &st.pool_session {
                        let (deltas, lats) = session.sample_and_reset_io();
                        for (i, &d) in deltas.iter().enumerate().take(MAX_TRACKED_DRIVES) {
                            current_bytes[i] += d;
                        }
                        for &l in &lats {
                            if l > 0 {
                                sec_latency_samples.push(l);
                            }
                        }

                        let stats = session.get_stats();
                        (
                            stats.member_labels,
                            stats.cache_hit_rate,
                            stats.saved_space_gb,
                            stats.io_engine_name,
                        )
                    } else {
                        (
                            vec![
                                "Drive 1 (Primary)".to_string(),
                                "Drive 2 (Secondary)".to_string(),
                            ],
                            0.0,
                            0.0,
                            "Windows IOCP".to_string(),
                        )
                    };

                for i in 0..MAX_TRACKED_DRIVES {
                    accum_bytes[i] += current_bytes[i];
                }

                let mut g_update = None;
                let sec_elapsed = last_sec_tick.elapsed().as_secs_f64();

                if sec_elapsed >= 1.0 {
                    let mut speeds = Vec::with_capacity(MAX_TRACKED_DRIVES);
                    let mut total_sec_bytes = 0u64;

                    for &bytes in &accum_bytes[..MAX_TRACKED_DRIVES] {
                        let spd = (bytes as f32 / 1_048_576.0) / sec_elapsed as f32;
                        speeds.push(spd);
                        total_sec_bytes += bytes;
                    }

                    let total_mbs = (total_sec_bytes as f32 / 1_048_576.0) / sec_elapsed as f32;

                    sec_latency_samples.sort_unstable();
                    let n = sec_latency_samples.len();

                    let mut c1 = 0u32;
                    let mut c2 = 0u32;
                    let mut c3 = 0u32;
                    let mut c4 = 0u32;
                    for &us in &sec_latency_samples {
                        if us < 1000 {
                            c1 += 1;
                        } else if us < 5000 {
                            c2 += 1;
                        } else if us < 20000 {
                            c3 += 1;
                        } else {
                            c4 += 1;
                        }
                    }

                    let stride = (n / 250).max(1);
                    let sample_subset: Vec<u32> = sec_latency_samples
                        .iter()
                        .step_by(stride)
                        .take(250)
                        .map(|&us| us.min(u32::MAX as u64) as u32)
                        .collect();

                    let overall_max_lat_ms =
                        (sec_latency_samples.last().copied().unwrap_or(0) as f32) / 1000.0;

                    st.metrics.push_back(MetricPoint {
                        drive_speeds_mbs: speeds.clone(),
                        drive_lats_ms: vec![],
                        total_mbs,
                        max_lat_ms: overall_max_lat_ms as u64,
                        bucket_counts: [c1, c2, c3, c4],
                        latency_samples: sample_subset,
                    });

                    if st.metrics.len() > 300 {
                        st.metrics.pop_front();
                    }

                    let win = st.graph_window_secs;
                    let skip = st.metrics.len().saturating_sub(win);

                    let mut dynamic_max = 50.0_f32;
                    let mut win_peak = 0.0_f32;

                    let mut win_total_b1 = 0u64;
                    let mut win_total_b2 = 0u64;
                    let mut win_total_b3 = 0u64;
                    let mut win_total_b4 = 0u64;
                    let mut win_all_samples: Vec<u32> = Vec::with_capacity(4096);

                    for pt in st.metrics.iter().skip(skip) {
                        win_peak = win_peak.max(pt.total_mbs);
                        for &spd in &pt.drive_speeds_mbs {
                            dynamic_max = dynamic_max.max(spd * 1.15);
                        }
                        win_total_b1 += pt.bucket_counts[0] as u64;
                        win_total_b2 += pt.bucket_counts[1] as u64;
                        win_total_b3 += pt.bucket_counts[2] as u64;
                        win_total_b4 += pt.bucket_counts[3] as u64;
                        win_all_samples.extend_from_slice(&pt.latency_samples);
                    }

                    let win_total_ops = win_total_b1 + win_total_b2 + win_total_b3 + win_total_b4;
                    let (b1_pct, b2_pct, b3_pct, b4_pct) = if win_total_ops > 0 {
                        let fn_ops = win_total_ops as f32;
                        (
                            win_total_b1 as f32 / fn_ops,
                            win_total_b2 as f32 / fn_ops,
                            win_total_b3 as f32 / fn_ops,
                            win_total_b4 as f32 / fn_ops,
                        )
                    } else {
                        (0.0, 0.0, 0.0, 0.0)
                    };

                    let b1_txt = fmt_bucket_pct(b1_pct, win_total_b1);
                    let b2_txt = fmt_bucket_pct(b2_pct, win_total_b2);
                    let b3_txt = fmt_bucket_pct(b3_pct, win_total_b3);
                    let b4_txt = fmt_bucket_pct(b4_pct, win_total_b4);

                    let win_info = if win_total_ops > 0 {
                        format!("{} ops ({}s)", win_total_ops, win)
                    } else {
                        format!("Idle ({}s)", win)
                    };

                    win_all_samples.sort_unstable();
                    let wn = win_all_samples.len();

                    let avg_lat = if wn > 0 {
                        (win_all_samples.iter().map(|&x| x as f64).sum::<f64>() / wn as f64) as f32
                            / 1000.0
                    } else {
                        0.0
                    };

                    let p99_lat = if wn > 0 {
                        let idx = ((wn as f64 * 0.99).floor() as usize).min(wn - 1);
                        (win_all_samples[idx] as f32) / 1000.0
                    } else {
                        0.0
                    };

                    let p999_lat = if wn > 0 {
                        let idx = ((wn as f64 * 0.999).floor() as usize).min(wn - 1);
                        (win_all_samples[idx] as f32) / 1000.0
                    } else {
                        0.0
                    };

                    let mut graph_data = Vec::new();
                    for pt in st.metrics.iter().skip(skip) {
                        let d1 = pt.drive_speeds_mbs.first().copied().unwrap_or(0.0);
                        let d2 = pt.drive_speeds_mbs.get(1).copied().unwrap_or(0.0);
                        graph_data.push(crate::GraphPoint {
                            d1_val: (d1 / dynamic_max).clamp(0.0, 1.0),
                            d2_val: (d2 / dynamic_max).clamp(0.0, 1.0),
                            is_stall: pt.max_lat_ms > 250,
                        });
                    }

                    let d1_sec = (accum_bytes[0] as f32 / 1_048_576.0) / sec_elapsed as f32;
                    let d2_sec = (accum_bytes[1] as f32 / 1_048_576.0) / sec_elapsed as f32;

                    let insights_code: i32 = if overall_max_lat_ms > 250.0 {
                        3
                    } else if d1_sec > 15.0 && d2_sec > 15.0 {
                        1
                    } else if (d1_sec > 15.0 && d2_sec < 2.0) || (d2_sec > 15.0 && d1_sec < 2.0) {
                        2
                    } else {
                        0
                    };

                    let prof_idx = st.config.active_profile_index;
                    let prof = &st.config.profiles[prof_idx];
                    let mut topology_items = Vec::new();
                    let mut pool_total_b: u64 = 0;
                    let mut pool_free_b: u64 = 0;

                    let smart_disks = platform_file_ops().query_smart_disks();
                    let any_smart_alert = smart_disks.iter().any(|d| !d.is_healthy);

                    let members = &prof.pool_members;
                    if !members.is_empty() {
                        for (idx, member_path_str) in members.iter().enumerate() {
                            let p = Path::new(member_path_str);
                            let bus = platform_file_ops().get_path_bus_type(p);
                            let (cap_str, used_pct) = match platform_file_ops().get_disk_space(p) {
                                Some((free_b, total_b)) if total_b > 0 => {
                                    pool_total_b += total_b;
                                    pool_free_b += free_b;
                                    let used = ((total_b.saturating_sub(free_b)) as f32
                                        / total_b as f32)
                                        .clamp(0.0, 1.0);
                                    let total_gb = total_b as f64 / 1_073_741_824.0;
                                    let cap = if total_gb >= 1024.0 {
                                        format!("{:.1} TB", total_gb / 1024.0)
                                    } else {
                                        format!("{:.0} GB", total_gb)
                                    };
                                    (cap, used)
                                }
                                _ => ("—".to_string(), 0.0),
                            };

                            let read_spd = speeds.get(idx).copied().unwrap_or(0.0);
                            let read_str = format!("{:.1} MB/s", read_spd);

                            let role_str = if idx == 0 {
                                "Primary OS / Cache".to_string()
                            } else if idx == 1 {
                                "Secondary Spindle".to_string()
                            } else {
                                "Archival Pool".to_string()
                            };

                            let is_disk_healthy = p.exists() && !any_smart_alert;
                            let health_str = if is_disk_healthy {
                                "Healthy".to_string()
                            } else {
                                "Alert".to_string()
                            };

                            topology_items.push(TopologyDiskUI {
                                id: idx as i32,
                                name: member_path_str.clone().into(),
                                bus_type: bus.into(),
                                role: role_str.into(),
                                capacity_total: cap_str.into(),
                                used_pct,
                                read_speed: read_str.clone().into(),
                                write_speed: "—".into(),
                                temp_c: "—".into(),
                                health_status: health_str.into(),
                                is_healthy: is_disk_healthy,
                                stream_read_speed: read_str.into(),
                                stream_write_speed: "—".into(),
                            });
                        }
                    } else {
                        for (idx, (root, free_gb, total_gb)) in platform_file_ops()
                            .get_logical_volumes()
                            .into_iter()
                            .take(3)
                            .enumerate()
                        {
                            let p = Path::new(&root);
                            let bus = platform_file_ops().get_path_bus_type(p);
                            let used_pct =
                                ((total_gb - free_gb) / total_gb.max(0.1)).clamp(0.0, 1.0) as f32;
                            let cap_str = if total_gb >= 1024.0 {
                                format!("{:.1} TB", total_gb / 1024.0)
                            } else {
                                format!("{:.0} GB", total_gb)
                            };

                            let role_str = if idx == 0 {
                                "Primary Storage".to_string()
                            } else if idx == 1 {
                                "Secondary Storage".to_string()
                            } else {
                                "Archive Volume".to_string()
                            };

                            topology_items.push(TopologyDiskUI {
                                id: idx as i32,
                                name: root.into(),
                                bus_type: bus.into(),
                                role: role_str.into(),
                                capacity_total: cap_str.into(),
                                used_pct,
                                read_speed: "0.0 MB/s".into(),
                                write_speed: "—".into(),
                                temp_c: "—".into(),
                                health_status: "Healthy".into(),
                                is_healthy: true,
                                stream_read_speed: "0.0 MB/s".into(),
                                stream_write_speed: "—".into(),
                            });
                        }
                    }

                    let format_cap = |b: u64| {
                        let gb = b as f64 / 1_073_741_824.0;
                        if gb >= 1024.0 {
                            format!("{:.1} TB", gb / 1024.0)
                        } else {
                            format!("{:.0} GB", gb)
                        }
                    };

                    let custom_gb = prof.pool_custom_size_gb.trim().parse::<u64>().unwrap_or(0);
                    let (vfs_total_str, vfs_free_str) = if custom_gb > 0 {
                        let total_b = custom_gb * 1024 * 1024 * 1024;
                        (format_cap(total_b), format_cap(total_b))
                    } else {
                        let members_paths: Vec<PathBuf> =
                            prof.pool_members.iter().map(PathBuf::from).collect();
                        let (t_b, f_b) = if prof.pool_policy == 1 && !members_paths.is_empty() {
                            let mut min_free = u64::MAX;
                            let mut min_tot = u64::MAX;
                            for m in &members_paths {
                                if let Some((f, t)) = platform_file_ops().get_disk_space(m) {
                                    min_free = min_free.min(f);
                                    min_tot = min_tot.min(t);
                                }
                            }
                            let count = members_paths.len() as u64;
                            if min_tot != u64::MAX {
                                (min_tot * count, min_free * count)
                            } else {
                                (pool_total_b, pool_free_b)
                            }
                        } else if prof.pool_policy == 2 && !members_paths.is_empty() {
                            let mut min_free = u64::MAX;
                            let mut min_tot = u64::MAX;
                            for m in &members_paths {
                                if let Some((f, t)) = platform_file_ops().get_disk_space(m) {
                                    min_free = min_free.min(f);
                                    min_tot = min_tot.min(t);
                                }
                            }
                            if min_tot != u64::MAX {
                                (min_tot, min_free)
                            } else {
                                (pool_total_b, pool_free_b)
                            }
                        } else {
                            (pool_total_b, pool_free_b)
                        };

                        if t_b > 0 {
                            (format_cap(t_b), format_cap(f_b))
                        } else {
                            ("—".to_string(), "—".to_string())
                        }
                    };

                    let next_selected: i32 = if topology_items.is_empty() {
                        0
                    } else {
                        st.selected_disk_idx
                            .clamp(0, (topology_items.len() - 1) as i32)
                    };
                    st.selected_disk_idx = next_selected;

                    // Adaptive asymmetric weighting engine
                    if let Some(session) = &st.pool_session {
                        let prof = &st.config.profiles[st.config.active_profile_index];
                        let num_drives = prof.pool_members.len();

                        if prof.pool_policy == 1 && num_drives >= 2 {
                            let lat1 = GLOBAL_IO_TRACKER.lats_us[0].load(Ordering::Relaxed) / 1000;
                            let lat2 = GLOBAL_IO_TRACKER.lats_us[1].load(Ordering::Relaxed) / 1000;

                            static CURRENT_WEIGHTS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
                            let mut w_lock = CURRENT_WEIGHTS.lock();
                            if w_lock.is_empty() {
                                *w_lock = vec![1; num_drives];
                            }

                            let mut target_weights = vec![1; num_drives];

                            if lat2 > 100 && lat1 < 30 {
                                target_weights[0] = 3;
                                target_weights[1] = 1;
                            } else if lat1 > 100 && lat2 < 30 {
                                target_weights[0] = 1;
                                target_weights[1] = 3;
                            }

                            if *w_lock != target_weights {
                                session.update_weights(target_weights.clone());
                                let msg = format!(
                                    "⚡ [ADAPTIVE STRIPING] Drive latency imbalance (D1: {}ms, D2: {}ms). Dynamic schedule adjusted to {:?}.",
                                    lat1, lat2, target_weights
                                );
                                crate::ui::helpers::append_log(&ui_weak_telemetry, &msg);
                                *w_lock = target_weights;
                            }
                        }
                    }

                    g_update = Some((
                        graph_data,
                        insights_code,
                        dynamic_max,
                        win_peak,
                        avg_lat,
                        p99_lat,
                        p999_lat,
                        topology_items,
                        vfs_total_str,
                        vfs_free_str,
                        next_selected,
                        b1_pct,
                        b2_pct,
                        b3_pct,
                        b4_pct,
                        b1_txt,
                        b2_txt,
                        b3_txt,
                        b4_txt,
                        win_info,
                    ));

                    accum_bytes = [0; MAX_TRACKED_DRIVES];
                    sec_latency_samples.clear();
                    last_sec_tick = Instant::now();
                }

                (
                    Some((
                        current_bytes[0],
                        current_bytes[1],
                        names,
                        hit_rate,
                        saved_gb,
                        engine_name,
                    )),
                    g_update,
                )
            };

            let uptime_secs = app_start_instant.elapsed().as_secs();
            let uptime_str = format!(
                "{:02}:{:02}:{:02}",
                uptime_secs / 3600,
                (uptime_secs % 3600) / 60,
                uptime_secs % 60
            );

            let ram_mb = crate::win32::memory::get_process_memory_mb();
            let ram_str = if ram_mb >= 1024.0 {
                format!("{:.1} GB", ram_mb / 1024.0)
            } else {
                format!("{:.0} MB", ram_mb)
            };

            let cpu_pct = crate::win32::memory::get_process_cpu_usage();
            let cpu_str = format!("{:.1}%", cpu_pct);

            let svc_status = if platform_file_ops().check_winfsp_service().is_ok() {
                "Active"
            } else {
                "Standby"
            };

            let _ = ui_weak_telemetry.upgrade_in_event_loop(move |ui| {
                ui.set_sys_service_status(svc_status.into());
                ui.set_sys_uptime(uptime_str.into());
                ui.set_sys_ram_usage(ram_str.into());
                ui.set_sys_cpu_usage(cpu_str.into());

                if let Some((d1_b, d2_b, names, hit_rate, saved_gb, engine_name)) = stats_io {
                    let d1_mbs = (d1_b as f64 / 1_048_576.0) / elapsed.max(0.001);
                    let d2_mbs = (d2_b as f64 / 1_048_576.0) / elapsed.max(0.001);
                    let total_mbs = d1_mbs + d2_mbs;

                    let max_scale = (d1_mbs.max(d2_mbs) * 1.25).max(100.0);
                    ui.set_drive1_speed_text(format!("{:.1} MB/s", d1_mbs).into());
                    ui.set_drive2_speed_text(format!("{:.1} MB/s", d2_mbs).into());
                    ui.set_drive1_load_pct((d1_mbs / max_scale).clamp(0.0, 1.0) as f32);
                    ui.set_drive2_load_pct((d2_mbs / max_scale).clamp(0.0, 1.0) as f32);
                    ui.set_total_io_text(format!("{:.1} MB/s", total_mbs).into());

                    ui.set_cache_hit_rate_text(format!("{:.1}%", hit_rate).into());
                    ui.set_saved_space_text(format!("{:.2} GB", saved_gb).into());
                    ui.set_io_engine_backend(engine_name.into());

                    let hit_ratio = (hit_rate as f32 / 100.0).clamp(0.0, 1.0);
                    ui.set_cache_efficiency_pct(hit_ratio);
                    ui.set_cache_efficiency_text(format!("{:.0}%", hit_rate).into());

                    if let Some(n1) = names.first() {
                        ui.set_drive1_label(n1.as_str().into());
                    }
                    if let Some(n2) = names.get(1) {
                        ui.set_drive2_label(n2.as_str().into());
                    }
                    ui.set_is_io_active(total_mbs > 0.5);
                }

                if let Some((
                    g_data,
                    _insights_code,
                    dyn_max,
                    win_peak,
                    avg_lat,
                    p99_lat,
                    p999_lat,
                    topo_disks,
                    vfs_total,
                    vfs_free,
                    next_selected,
                    b1_pct,
                    b2_pct,
                    b3_pct,
                    b4_pct,
                    b1_txt,
                    b2_txt,
                    b3_txt,
                    b4_txt,
                    win_info,
                )) = stats_graph
                {
                    ui.set_graph_data(ModelRc::new(VecModel::from(g_data)));
                    ui.set_perf_peak_speed_text(format!("{:.1} MB/s", dyn_max).into());
                    ui.set_perf_half_speed_text(format!("{:.1} MB/s", dyn_max * 0.5).into());
                    ui.set_perf_window_peak_text(format!("{:.1} MB/s", win_peak).into());
                    ui.set_perf_avg_latency_text(format!("{:.2} ms", avg_lat).into());
                    ui.set_perf_p99_latency_text(format!("{:.2} ms", p99_lat).into());
                    ui.set_perf_p999_latency_text(format!("{:.2} ms", p999_lat).into());

                    ui.set_lat_b1_pct(b1_pct);
                    ui.set_lat_b2_pct(b2_pct);
                    ui.set_lat_b3_pct(b3_pct);
                    ui.set_lat_b4_pct(b4_pct);
                    ui.set_lat_b1_text(b1_txt.into());
                    ui.set_lat_b2_text(b2_txt.into());
                    ui.set_lat_b3_text(b3_txt.into());
                    ui.set_lat_b4_text(b4_txt.into());
                    ui.set_lat_window_info(win_info.into());

                    ui.set_topology_disks(ModelRc::new(VecModel::from(topo_disks)));
                    ui.set_vfs_agg_read_speed(format!("{:.1} MB/s", win_peak).into());
                    ui.set_vfs_agg_write_speed("—".into());
                    ui.set_vfs_total_capacity(vfs_total.into());
                    ui.set_vfs_free_capacity(vfs_free.into());
                    ui.set_selected_disk_idx(next_selected);
                }
            });
        }
    });

    tray_icon
}
