use crate::config::save_config;
use crate::locale::{init as locale_init, t, tf};
use crate::platform::{PoolMountConfig, platform_file_ops, pool_filesystem};
use crate::scanner::inspect_pool_storage;
use crate::ui::helpers::{TaskKind, append_log, spawn_job, update_status};
use crate::vfs::VfsLogCallback;
use crate::{AppState, AppWindow};
use parking_lot::Mutex;
use rfd::FileDialog;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::path::PathBuf;
use std::sync::Arc;

pub fn bind_paradigm2_handlers(app: &AppWindow, state: Arc<Mutex<AppState>>) {
    let ui_weak = app.as_weak();
    let weak = ui_weak.clone();
    let state_arc = state.clone();

    app.on_add_pool_member(move || {
        if let Some(folder) = FileDialog::new().pick_folder() {
            let mut st = state_arc.lock();
            let folder_str = folder.to_string_lossy().to_string();
            let idx = st.config.active_profile_index;

            let (members, stripe_mb, items) = if let Some(prof) = st.config.profiles.get_mut(idx) {
                prof.pool_members.push(folder_str);
                let members: Vec<PathBuf> = prof.pool_members.iter().map(PathBuf::from).collect();
                let stripe_mb = prof.pool_stripe_mb;
                let items = super::helpers::build_pool_member_items(&prof.pool_members);
                (members, stripe_mb, Some(items))
            } else {
                (Vec::new(), 0, None)
            };

            if let Some(items) = items {
                let _ = save_config(&st.config);
                let w = weak.clone();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_pool_members_list(ModelRc::new(VecModel::from(items)));
                });

                inspect_pool_storage(&members, stripe_mb, &w);
                append_log(&weak, &t("ui.add_pool_member"));
            }
        }
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_clear_pool_members(move || {
        let mut st = state_arc.lock();
        let idx = st.config.active_profile_index;
        if let Some(prof) = st.config.profiles.get_mut(idx) {
            prof.pool_members.clear();
            let _ = save_config(&st.config);
        }

        let _ = weak.upgrade_in_event_loop(|ui| {
            ui.set_pool_members_list(ModelRc::new(VecModel::from(Vec::new())));
            ui.set_file_list(ModelRc::new(VecModel::from(Vec::new())));
            ui.set_visualizer_blocks(ModelRc::new(VecModel::from(Vec::new())));
            ui.set_summary_text("All pool members cleared.".into());
        });
        append_log(&weak, &t("ui.clear_pool_members"));
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_pool_policy_switched(move |policy_idx| {
        let mut st = state_arc.lock();
        let idx = st.config.active_profile_index;
        if let Some(prof) = st.config.profiles.get_mut(idx) {
            prof.pool_policy = policy_idx;
            let _ = save_config(&st.config);
        }
        let policy_name = match policy_idx {
            0 => "Capacity (JBOD)",
            1 => "Speed (RAID-0)",
            _ => "Performance Mirror (RAID-1)",
        };
        append_log(
            &weak,
            &tf("ui.pool_policy_switched", &[("policy", policy_name)]),
        );
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_pool_stripe_changed(move |stripe_mb| {
        let (members, stripe) = {
            let mut st = state_arc.lock();
            let idx = st.config.active_profile_index;
            if let Some(prof) = st.config.profiles.get_mut(idx) {
                prof.pool_stripe_mb = stripe_mb as u32;
            }
            let _ = save_config(&st.config);
            let prof = &st.config.profiles[idx];
            (
                prof.pool_members
                    .iter()
                    .map(PathBuf::from)
                    .collect::<Vec<_>>(),
                prof.pool_stripe_mb,
            )
        };

        inspect_pool_storage(&members, stripe, &weak);
        append_log(
            &weak,
            &tf(
                "ui.pool_stripe_changed",
                &[("stripe_mb", &stripe_mb.to_string())],
            ),
        );
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_auto_detect_pool_size(move || {
        let (members, policy) = {
            let st = state_arc.lock();
            let idx = st.config.active_profile_index;
            let prof = &st.config.profiles[idx];
            (
                prof.pool_members
                    .iter()
                    .map(PathBuf::from)
                    .collect::<Vec<_>>(),
                prof.pool_policy,
            )
        };

        if members.is_empty() {
            append_log(&weak, "Auto-Detect Pool: No member folders added yet.");
            return;
        }

        let mut total_free_bytes: u64 = 0;
        let mut min_free_bytes = u64::MAX;
        let mut valid_drives = 0;

        for member in &members {
            if let Some((free, _)) = platform_file_ops().get_disk_space(member) {
                total_free_bytes += free;
                if free < min_free_bytes {
                    min_free_bytes = free;
                }
                valid_drives += 1;
            }
        }

        let calculated_gb = if valid_drives == 0 {
            0
        } else if policy == 1 {
            // RAID-0 striped: usable capacity is limited by the smallest member.
            (min_free_bytes * (valid_drives as u64)) / (1024 * 1024 * 1024)
        } else if policy == 2 {
            // RAID-1 mirror: single copy must fit on the smallest member.
            min_free_bytes / (1024 * 1024 * 1024)
        } else {
            // JBOD: sum of all members.
            total_free_bytes / (1024 * 1024 * 1024)
        };

        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_pool_custom_size_gb_text(calculated_gb.to_string().into());
        });

        let policy_str = match policy {
            1 => "Speed (RAID-0)",
            2 => "Mirror (RAID-1)",
            _ => "Capacity (JBOD)",
        };
        append_log(
            &weak,
            &tf(
                "ui.pool_auto_detect",
                &[
                    ("policy", policy_str),
                    ("gb", &calculated_gb.to_string()),
                    ("count", &valid_drives.to_string()),
                ],
            ),
        );
    });

    let weak = ui_weak.clone();
    app.on_auto_detect_ram_cache(move || {
        let ram_mb = platform_file_ops().get_system_ram_mb();
        let recommended_mb = if ram_mb >= 32768 {
            4096
        } else if ram_mb >= 16384 {
            2048
        } else {
            1024
        };
        let w = weak.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_pool_ram_cache_mb_text(recommended_mb.to_string().into());
        });
        append_log(
            &w,
            &tf(
                "ui.ram_cache_auto_detect",
                &[
                    ("mb", &recommended_mb.to_string()),
                    ("ram", &format!("{:.1}", ram_mb as f64 / 1024.0)),
                ],
            ),
        );
    });

    let state_arc = state.clone();
    app.on_browse_l2_folder(move || {
        if let Some(folder) = FileDialog::new().pick_folder() {
            let picked = folder.to_string_lossy().to_string();
            let mut st = state_arc.lock();
            let idx = st.config.active_profile_index;
            if let Some(prof) = st.config.profiles.get_mut(idx) {
                prof.l2_cache_path = picked.clone();
                prof.l2_cache_enabled = true;
                let _ = save_config(&st.config);
            }
            picked.into()
        } else {
            "".into()
        }
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_mount_pool(
        move |drive_letter,
              custom_size_str,
              codec_idx,
              tiered_storage,
              ram_cache_mb_f32,
              l2_enabled,
              l2_path_str| {
            let st_lock = state_arc.clone();
            let drive = drive_letter.to_string();
            let size_str = custom_size_str.to_string();
            let ram_cache_mb = ram_cache_mb_f32.max(0.0) as u32;
            let l2_enabled_val = l2_enabled;
            let l2_path_val = l2_path_str.to_string();

            spawn_job(
                TaskKind::Pool,
                "Mount Pool",
                weak.clone(),
                move |w, _token| {
                    let (members, policy, stripe_mb, custom_gb) = {
                        let mut st = st_lock.lock();
                        let idx = st.config.active_profile_index;

                        st.config.profiles[idx].pool_custom_size_gb = size_str.clone();
                        st.config.profiles[idx].pool_codec = codec_idx;
                        st.config.profiles[idx].tiered_storage = tiered_storage;
                        st.config.profiles[idx].pool_ram_cache_mb = ram_cache_mb;
                        st.config.profiles[idx].pool_mount_point = drive.clone();
                        if l2_enabled_val {
                            st.config.profiles[idx].l2_cache_enabled = true;
                            st.config.profiles[idx].l2_cache_path = l2_path_val.clone();
                        } else {
                            st.config.profiles[idx].l2_cache_enabled = false;
                        }
                        let _ = save_config(&st.config);

                        let prof = &st.config.profiles[idx];
                        let parsed_gb = size_str.trim().parse::<u64>().unwrap_or(0);
                        (
                            prof.pool_members
                                .iter()
                                .map(PathBuf::from)
                                .collect::<Vec<_>>(),
                            prof.pool_policy,
                            prof.pool_stripe_mb,
                            parsed_gb,
                        )
                    };

                    if members.is_empty() {
                        append_log(&w, &t("ui.mount_pool_aborted_no_members"));
                        update_status(&w, &t("ui.mount_pool_aborted_no_members"));
                        return;
                    }

                    if !platform_file_ops().is_run_as_admin() {
                        append_log(&w, &t("admin.admin_required"));
                        match platform_file_ops().relaunch_as_admin() {
                            Ok(()) => return,
                            Err(e) => {
                                append_log(&w, &tf("admin.relaunch_failed", &[("desc", &e)]));
                                update_status(&w, &t("admin.mount_aborted_admin"));
                                return;
                            }
                        }
                    }

                    let quota_msg = if custom_gb > 0 {
                        format!("{} GB", custom_gb)
                    } else {
                        "Auto".to_string()
                    };
                    let cache_msg = if ram_cache_mb > 0 {
                        format!("{} MB RAM Cache", ram_cache_mb)
                    } else {
                        "Auto RAM Cache".to_string()
                    };

                    append_log(
                        &w,
                        &tf(
                            "ui.mount_pool_start",
                            &[
                                ("drive", &drive),
                                ("quota", &quota_msg),
                                ("cache", &cache_msg),
                            ],
                        ),
                    );
                    update_status(&w, "Mounting Virtual Storage Pool...");

                    let stripe_bytes = (stripe_mb as u64) * 1024 * 1024;
                    let w_log = w.clone();
                    let logger: Option<VfsLogCallback> = Some(Arc::new(move |msg: String| {
                        append_log(&w_log, &msg);
                    }));

                    let l2_path_opt = if l2_enabled_val && !l2_path_val.is_empty() {
                        Some(l2_path_val)
                    } else {
                        None
                    };

                    let mount_config = PoolMountConfig {
                        mount_point: drive.clone(),
                        members: members
                            .iter()
                            .map(|p| p.to_string_lossy().to_string())
                            .collect(),
                        policy,
                        stripe_size_bytes: stripe_bytes,
                        custom_size_gb: custom_gb,
                        codec_idx,
                        tiered_storage,
                        ram_cache_mb,
                        l2_cache_path: l2_path_opt,
                        logger,
                    };

                    match pool_filesystem().mount_pool(&mount_config) {
                        Ok(session) => {
                            let mut st = st_lock.lock();
                            st.pool_session = Some(session);

                            let drive_clone = drive.clone();
                            let _ = w.upgrade_in_event_loop(move |ui| {
                                ui.set_is_pool_mounted(true);
                                ui.set_status_msg(
                                    format!("Virtual Storage Pool Active at {}", drive_clone)
                                        .into(),
                                );
                            });

                            inspect_pool_storage(&members, stripe_mb, &w);
                            append_log(&w, &tf("ui.mount_pool_success", &[("drive", &drive)]));
                        }
                        Err(err) => {
                            append_log(&w, &tf("ui.mount_pool_error", &[("err", &err)]));
                            update_status(&w, "Pool Mount Failed.");
                        }
                    }
                },
            );
        },
    );

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_unmount_pool(move || {
        let mut st = state_arc.lock();
        st.pool_session = None;

        let _ = weak.upgrade_in_event_loop(|ui| {
            ui.set_is_pool_mounted(false);
            ui.set_status_msg(t("ui.mount_pool_unmounted").into());
        });
        append_log(&weak, &t("ui.mount_pool_unmounted"));
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_refresh_pool_index(move || {
        let (members, stripe_mb) = {
            let st = state_arc.lock();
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

        inspect_pool_storage(&members, stripe_mb, &weak);
        append_log(&weak, &t("ui.pool_index_refreshed"));
        update_status(&weak, "Pool index refreshed.");
    });

    // REAL ASSET TIERING SCAN TRIGGER
    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_run_tiering_scan(move || {
        let is_mounted = state_arc.lock().pool_session.is_some();
        if !is_mounted {
            append_log(
                &weak,
                "⚠️ Tiering Scan: Virtual Storage Pool is not mounted.",
            );
            update_status(&weak, "Tiering scan aborted: pool unmounted.");
            return;
        }

        let st_lock = state_arc.clone();
        spawn_job(TaskKind::Tiering, "Tiering Scan", weak.clone(), move |w, _token| {
            append_log(
                &w,
                "🔥 [TIERING] Analyzing access heatmap and scanning for cold-to-hot chunk migrations...",
            );
            update_status(&w, "Running Storage Tiering scan...");

            let res = {
                let st = st_lock.lock();
                st.pool_session.as_ref().map(|s| s.trigger_tiering())
            };

            match res {
                Some(Ok(count)) => {
                    if count > 0 {
                        append_log(
                            &w,
                            &format!(
                                "🔥 [TIERING] Complete: Promoted {} hot chunk(s) to fast L2 SSD tier.",
                                count
                            ),
                        );
                        update_status(&w, &format!("Tiering complete: {} promoted.", count));
                    } else {
                        append_log(
                            &w,
                            "ℹ️ [TIERING] Scan complete: All hot chunks are already cached or on fast tier.",
                        );
                        update_status(&w, "Tiering scan: no migrations needed.");
                    }
                }
                Some(Err(e)) => {
                    append_log(&w, &format!("⚠️ [TIERING ERROR] {}", e));
                    update_status(&w, "Tiering scan error.");
                }
                None => {
                    append_log(&w, "⚠️ [TIERING] Virtual Pool was unmounted during scan.");
                }
            }
        });
    });

    // ROBUST LANGUAGE SWITCHER HANDLER (EN / RU)
    let weak = ui_weak.clone();
    app.on_language_switched(move |lang_code| {
        let target_lang = match lang_code.trim().to_lowercase().as_str() {
            "ru" | "русский" => "ru",
            _ => "en",
        };

        let new_locale = crate::locale::find_and_load(target_lang);
        locale_init(new_locale.clone());

        let weak_inner = weak.clone();
        let lang_str = new_locale.lang().to_string();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let is_ru = lang_str == "ru";
            ui.set_current_locale(lang_str.as_str().into());
            ui.set_active_locale_idx(if is_ru { 1 } else { 0 });
            append_log(
                &weak_inner,
                &tf(
                    "ui.language_switched",
                    &[("lang", &lang_str.to_uppercase())],
                ),
            );
        });
    });
}
