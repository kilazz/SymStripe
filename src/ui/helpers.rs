use crate::config::{Profile, save_config};
use crate::platform::platform_file_ops;
use crate::scanner::{inspect_game_folder, inspect_pool_storage};
use crate::{AppState, AppWindow};
use parking_lot::Mutex;
use slint::{ComponentHandle, ModelRc, SharedString, StandardListViewItem, VecModel};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

pub struct ProgressThrottler {
    interval: Duration,
    last_update: Mutex<Instant>,
}

impl ProgressThrottler {
    pub fn new(fps: u32) -> Self {
        Self {
            interval: Duration::from_secs_f64(1.0 / fps as f64),
            last_update: Mutex::new(Instant::now()),
        }
    }

    pub fn should_update(&self) -> bool {
        let mut last = self.last_update.lock();
        if last.elapsed() >= self.interval {
            *last = Instant::now();
            true
        } else {
            false
        }
    }
}

impl Default for ProgressThrottler {
    fn default() -> Self {
        Self::new(30)
    }
}

static IS_BACKGROUND_TASK_BUSY: AtomicBool = AtomicBool::new(false);

struct TaskGuard;
impl Drop for TaskGuard {
    fn drop(&mut self) {
        IS_BACKGROUND_TASK_BUSY.store(false, Ordering::SeqCst);
    }
}

pub fn try_start_task<F>(ui_weak: slint::Weak<AppWindow>, task_name: &str, task: F)
where
    F: FnOnce(slint::Weak<AppWindow>) + Send + 'static,
{
    if IS_BACKGROUND_TASK_BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        append_log(
            &ui_weak,
            &format!(
                "⚠️ Operation '{}' ignored: another background task is currently active.",
                task_name
            ),
        );
        return;
    }

    thread::spawn(move || {
        let _guard = TaskGuard;
        task(ui_weak);
    });
}

pub fn append_log(ui_handle: &slint::Weak<AppWindow>, msg: &str) {
    let msg_string = msg.to_string();
    let _ = ui_handle.upgrade_in_event_loop(move |ui| {
        let mut logs = ui.get_log_text().to_string();
        logs.push_str(&format!("[SymStripe] {}\n", msg_string));
        ui.set_log_text(logs.into());
    });
}

pub fn update_status(ui_handle: &slint::Weak<AppWindow>, msg: &str) {
    let msg_string = msg.to_string();
    let _ = ui_handle.upgrade_in_event_loop(move |ui| {
        ui.set_status_msg(msg_string.into());
    });
}

pub(crate) fn build_target_drive_items(targets: &[String]) -> Vec<StandardListViewItem> {
    targets
        .iter()
        .enumerate()
        .map(|(i, p)| format!("[Drive {}] {}", i + 2, p))
        .map(|s| StandardListViewItem::from(SharedString::from(s)))
        .collect()
}

pub(crate) fn build_pool_member_items(members: &[String]) -> Vec<StandardListViewItem> {
    members
        .iter()
        .enumerate()
        .map(|(i, p)| format!("[Member {}] {}", i + 1, p))
        .map(|s| StandardListViewItem::from(SharedString::from(s)))
        .collect()
}

pub fn sync_profile_to_ui(app: &AppWindow, profile: &Profile) {
    app.set_primary_path(profile.primary_path.clone().into());
    app.set_min_size_mb_text(profile.min_size_mb.clone().into());
    app.set_exclusions_text(profile.exclusions.clone().into());
    app.set_media_extensions_text(profile.media_extensions.clone().into());
    app.set_keep_backup(profile.keep_backup);
    app.set_aggressive_media(profile.aggressive_media);
    app.set_ue5_safe_mode(profile.ue5_safe_mode);
    app.set_active_mode_idx(profile.mode_idx);

    app.set_target_drives_list(ModelRc::new(VecModel::from(build_target_drive_items(
        &profile.secondary_targets,
    ))));
    app.set_pool_members_list(ModelRc::new(VecModel::from(build_pool_member_items(
        &profile.pool_members,
    ))));
    app.set_pool_policy_idx(profile.pool_policy);
    app.set_pool_stripe_mb(profile.pool_stripe_mb as i32);
    app.set_pool_mount_point(profile.pool_mount_point.clone().into());
    app.set_pool_custom_size_gb_text(profile.pool_custom_size_gb.clone().into());
    app.set_pool_ram_cache_mb_text(profile.pool_ram_cache_mb.to_string().into());
    app.set_vfs_codec_index(profile.pool_codec);
    app.set_tiered_storage_enabled(profile.tiered_storage);
}

pub fn apply_profile_to_ui(profile: &Profile, app: &AppWindow, ui_weak: &slint::Weak<AppWindow>) {
    sync_profile_to_ui(app, profile);

    if profile.mode_idx == 0 && !profile.primary_path.is_empty() {
        inspect_game_folder(Path::new(&profile.primary_path), ui_weak);
    } else if profile.mode_idx == 1 && !profile.pool_members.is_empty() {
        let members: Vec<PathBuf> = profile.pool_members.iter().map(PathBuf::from).collect();
        inspect_pool_storage(&members, profile.pool_stripe_mb, ui_weak);
    }
}

pub fn bind_shared_handlers(app: &AppWindow, state: Arc<Mutex<AppState>>) {
    let ui_weak = app.as_weak();
    let weak = ui_weak.clone();
    let state_arc = state.clone();

    app.on_auto_start_toggled(move |checked| {
        platform_file_ops().set_auto_start(checked);
        let mut st = state_arc.lock();
        st.config.auto_start = checked;
        let _ = save_config(&st.config);
        append_log(
            &weak,
            &format!(
                "Windows Auto-Start: {}",
                if checked { "Enabled" } else { "Disabled" }
            ),
        );
    });
}
