use crate::config::save_config;
use crate::locale::{t, tf};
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

                let session = st.pool_session.as_deref();
                inspect_pool_storage(&members, stripe_mb, &w, session);
                append_log(&weak, &t("Storage folder member added."));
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
            ui.set_summary_text(t("All pool members cleared.").into());
        });
        append_log(&weak, &t("All pool members cleared."));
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
            0 => t("Capacity (JBOD)"),
            1 => t("Speed (RAID-0)"),
            _ => t("Mirror (RAID-1)"),
        };
        append_log(
            &weak,
            &tf(
                "Storage policy changed to: {policy}",
                &[("policy", &policy_name)],
            ),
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

        let st = state_arc.lock();
        let session = st.pool_session.as_deref();
        inspect_pool_storage(&members, stripe, &weak, session);
        append_log(
            &weak,
            &tf(
                "Stripe block size changed to: {stripe_mb} MB",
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
            append_log(&weak, &t("Auto-Detect Pool: No member folders added yet."));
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

        // RAID-0 striped: usable capacity is limited by the smallest member
        // RAID-1 mirror: single copy must fit on the smallest member
        // JBOD: sum of all members
        let calculated_gb = if valid_drives == 0 {
            0
        } else if policy == 1 {
            (min_free_bytes * (valid_drives as u64)) / (1024 * 1024 * 1024)
        } else if policy == 2 {
            min_free_bytes / (1024 * 1024 * 1024)
        } else {
            total_free_bytes / (1024 * 1024 * 1024)
        };

        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_pool_custom_size_gb_text(calculated_gb.to_string().into());
        });

        let policy_str = match policy {
            1 => t("Speed (RAID-0)"),
            2 => t("Mirror (RAID-1)"),
            _ => t("Capacity (JBOD)"),
        };
        append_log(
            &weak,
            &tf(
                "Auto-calculated capacity: {gb} GB across {count} drive(s) ({policy}).",
                &[
                    ("gb", &calculated_gb.to_string()),
                    ("count", &valid_drives.to_string()),
                    ("policy", &policy_str),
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
                "Recommended RAM Cache: {mb} MB (Detected {ram} GB total).",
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
                        append_log(&w, &t("Mount aborted: No storage members added."));
                        update_status(&w, &t("Mount aborted: No members."));
                        return;
                    }

                    if !platform_file_ops().is_run_as_admin() {
                        append_log(&w, &t("Administrative privileges required for VFS mount."));
                        match platform_file_ops().relaunch_as_admin() {
                            Ok(()) => return,
                            Err(e) => {
                                append_log(
                                    &w,
                                    &tf("Failed to elevate process: {desc}", &[("desc", &e)]),
                                );
                                update_status(&w, &t("Mount aborted: Administrator required."));
                                return;
                            }
                        }
                    }

                    let quota_msg = if custom_gb > 0 {
                        format!("{} GB", custom_gb)
                    } else {
                        t("Auto").to_string()
                    };
                    let cache_msg = if ram_cache_mb > 0 {
                        format!("{} MB RAM Cache", ram_cache_mb)
                    } else {
                        t("Auto RAM Cache").to_string()
                    };

                    append_log(
                        &w,
                        &tf(
                            "Mounting pool at {drive} ({quota}, {cache})...",
                            &[
                                ("drive", &drive),
                                ("quota", &quota_msg),
                                ("cache", &cache_msg),
                            ],
                        ),
                    );
                    update_status(&w, &t("Mounting Virtual Storage Pool...").to_string());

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
                                    tf(
                                        "Virtual Storage Pool Active at {drive}",
                                        &[("drive", &drive_clone)],
                                    )
                                    .into(),
                                );
                            });

                            let session_ref = st.pool_session.as_deref();
                            inspect_pool_storage(&members, stripe_mb, &w, session_ref);
                            append_log(
                                &w,
                                &tf(
                                    "Virtual Storage Pool successfully mounted at {drive}",
                                    &[("drive", &drive)],
                                ),
                            );
                        }
                        Err(err) => {
                            append_log(&w, &tf("Failed to mount pool: {err}", &[("err", &err)]));
                            update_status(&w, &t("Pool Mount Failed."));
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
            ui.set_status_msg(t("Virtual Storage Pool unmounted.").into());
        });
        append_log(&weak, &t("Virtual Storage Pool unmounted."));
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

        let st = state_arc.lock();
        let session = st.pool_session.as_deref();
        inspect_pool_storage(&members, stripe_mb, &weak, session);
        append_log(&weak, &t("Pool file topology index refreshed."));
        update_status(&weak, &t("Pool index refreshed."));
    });

    let weak = ui_weak.clone();
    let state_arc = state.clone();
    app.on_run_tiering_scan(move || {
        let is_mounted = state_arc.lock().pool_session.is_some();
        if !is_mounted {
            append_log(
                &weak,
                &t("Tiering Scan: Virtual Storage Pool is not mounted."),
            );
            update_status(&weak, &t("Tiering scan aborted: pool unmounted."));
            return;
        }

        let st_lock = state_arc.clone();
        spawn_job(TaskKind::Tiering, "Tiering Scan", weak.clone(), move |w, _token| {
            append_log(
                &w,
                &t("[TIERING] Analyzing access heatmap and scanning for cold-to-hot chunk migrations..."),
            );
            update_status(&w, &t("Running Storage Tiering scan..."));

            let res = {
                let st = st_lock.lock();
                st.pool_session.as_ref().map(|s| s.trigger_tiering())
            };

            match res {
                Some(Ok(count)) => {
                    if count > 0 {
                        append_log(
                            &w,
                            &tf(
                                "[TIERING] Complete: Promoted {count} hot chunk(s) to fast L2 SSD tier.",
                                &[("count", &count.to_string())],
                            ),
                        );
                        update_status(
                            &w,
                            &tf("Tiering complete: {count} promoted.", &[("count", &count.to_string())]),
                        );
                    } else {
                        append_log(
                            &w,
                            &t("[TIERING] Scan complete: All hot chunks are already cached or on fast tier."),
                        );
                        update_status(&w, &t("Tiering scan: no migrations needed."));
                    }
                }
                Some(Err(e)) => {
                    append_log(&w, &tf("[TIERING ERROR] {err}", &[("err", &e)]));
                    update_status(&w, &t("Tiering scan error."));
                }
                None => {
                    append_log(&w, &t("[TIERING] Virtual Pool was unmounted during scan."));
                }
            }
        });
    });

    // Native Slint Gettext dynamic language switcher
    let weak = ui_weak.clone();
    app.on_language_switched(move |lang_code| {
        let target_lang = match lang_code.trim().to_lowercase().as_str() {
            "ru" | "русский" => "ru",
            _ => "en",
        };

        // 1. Select the bundled translation table in Slint
        match slint::select_bundled_translation(target_lang) {
            Ok(()) => {
                append_log(
                    &weak,
                    &format!("Slint translation switched to: {}", target_lang),
                );
            }
            Err(e) => {
                append_log(
                    &weak,
                    &format!(
                        "Failed to switch Slint translation to {}: {:?}",
                        target_lang, e
                    ),
                );
            }
        }

        // 2. Mark all @tr(...) strings dirty so the UI redraws immediately
        slint::update_all_translations();

        // 3. Switch Rust-side locale so t() and tf() calls update
        let new_locale = crate::locale::find_and_load(target_lang);
        crate::locale::init(new_locale);

        let is_ru = target_lang == "ru";
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_current_locale(target_lang.into());
            ui.set_active_locale_idx(if is_ru { 1 } else { 0 });
        });
    });
}
