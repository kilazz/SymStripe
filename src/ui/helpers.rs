use crate::config::{Profile, save_config};
use crate::platform::platform_file_ops;
use crate::scanner::{inspect_game_folder, inspect_pool_storage};
use crate::{AppState, AppWindow};
use parking_lot::Mutex;
use slint::{ComponentHandle, ModelRc, SharedString, StandardListViewItem, VecModel};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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

/// Cooperative cancellation handle handed to every background job.
/// Jobs poll [`TaskToken::is_cancelled`] at safe checkpoints (per file,
/// between benchmark phases) so the UI can really stop work instead of
/// just logging that the user pressed a button.
#[derive(Clone, Debug)]
pub struct TaskToken(Arc<AtomicBool>);

impl TaskToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn as_atomic(&self) -> &AtomicBool {
        self.0.as_ref()
    }
}

impl Default for TaskToken {
    fn default() -> Self {
        Self::new()
    }
}

/// Logical job category. At most one job of the same category runs at a
/// time (same kind waits in a per-kind queue), while *different*
/// categories (Benchmark + Scan, Preview + Tiering, …) run in parallel.
/// This replaces the old single global `AtomicBool` that serialized
/// every background operation against every other one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskKind {
    Preview,
    Striping,
    Revert,
    Consolidate,
    Verify,
    AutoDetect,
    Benchmark,
    Scan,
    Pool,
    Tiering,
}

impl TaskKind {
    pub fn label(self) -> &'static str {
        match self {
            TaskKind::Preview => "Preview",
            TaskKind::Striping => "Striping",
            TaskKind::Revert => "Revert",
            TaskKind::Consolidate => "Consolidate",
            TaskKind::Verify => "Verify",
            TaskKind::AutoDetect => "AutoDetect",
            TaskKind::Benchmark => "Benchmark",
            TaskKind::Scan => "Scan",
            TaskKind::Pool => "Pool",
            TaskKind::Tiering => "Tiering",
        }
    }
}

/// Typed outcome of submitting a job instead of a bare bool / string.
#[derive(Debug, Clone, PartialEq)]
pub enum TaskOutcome {
    Started {
        id: u64,
        kind: TaskKind,
        queued: bool,
    },
}

type JobBox = Box<dyn FnOnce(slint::Weak<AppWindow>, TaskToken) + Send + 'static>;

struct RunningJob {
    token: TaskToken,
}

struct QueuedJob {
    id: u64,
    name: String,
    ui_weak: slint::Weak<AppWindow>,
    job: JobBox,
}

#[derive(Default)]
struct JobState {
    running: HashMap<TaskKind, RunningJob>,
    queue: HashMap<TaskKind, VecDeque<QueuedJob>>,
}

static JOBS: std::sync::LazyLock<Mutex<JobState>> =
    std::sync::LazyLock::new(|| Mutex::new(JobState::default()));
static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);

/// Starts (or queues) a background job. Returns the typed outcome so
/// callers can react programmatically instead of parsing log strings.
pub fn spawn_job<F>(
    kind: TaskKind,
    task_name: &str,
    ui_weak: slint::Weak<AppWindow>,
    task: F,
) -> TaskOutcome
where
    F: FnOnce(slint::Weak<AppWindow>, TaskToken) + Send + 'static,
{
    let id = NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed);
    let token = TaskToken::new();
    let mut boxed_task: Option<JobBox> = Some(Box::new(task) as JobBox);

    let should_queue = {
        let mut state = JOBS.lock();
        match state.running.entry(kind) {
            std::collections::hash_map::Entry::Occupied(_) => {
                state.queue.entry(kind).or_default().push_back(QueuedJob {
                    id,
                    name: task_name.to_string(),
                    ui_weak: ui_weak.clone(),
                    job: boxed_task
                        .take()
                        .expect("boxed_task must exist before queueing"),
                });
                true
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(RunningJob {
                    token: token.clone(),
                });
                false
            }
        }
    };

    if should_queue {
        append_log(
            &ui_weak,
            &format!(
                "Job #{} ({}) queued: another {} job is running.",
                id,
                task_name,
                kind.label()
            ),
        );
        return TaskOutcome::Started {
            id,
            kind,
            queued: true,
        };
    }

    let log_weak = ui_weak.clone();
    let job = boxed_task
        .take()
        .expect("boxed_task must exist before spawning");
    spawn_thread(kind, id, task_name.to_string(), ui_weak, job, token);
    append_log(&log_weak, &format!("Job #{} ({}) started.", id, task_name));
    TaskOutcome::Started {
        id,
        kind,
        queued: false,
    }
}

fn spawn_thread(
    kind: TaskKind,
    id: u64,
    name: String,
    ui_weak: slint::Weak<AppWindow>,
    job: JobBox,
    token: TaskToken,
) {
    let weak_for_log = ui_weak.clone();
    thread::spawn(move || {
        let cancelled = token.is_cancelled();
        if !cancelled {
            job(ui_weak.clone(), token.clone());
        }
        let cancelled = token.is_cancelled();
        // Free the per-kind slot and promote the next queued job.
        let next = {
            let mut state = JOBS.lock();
            state.running.remove(&kind);
            state.queue.get_mut(&kind).and_then(|q| q.pop_front())
        };
        if cancelled {
            append_log(&weak_for_log, &format!("Job #{} ({}) cancelled.", id, name));
        } else {
            append_log(&weak_for_log, &format!("Job #{} ({}) finished.", id, name));
        }
        if let Some(next_job) = next {
            // Re-register as running and spawn it.
            let next_token = TaskToken::new();
            {
                let mut state = JOBS.lock();
                state.running.insert(
                    kind,
                    RunningJob {
                        token: next_token.clone(),
                    },
                );
            }
            append_log(
                &next_job.ui_weak,
                &format!(
                    "Job #{} ({}) started (dequeued).",
                    next_job.id, next_job.name
                ),
            );
            spawn_thread(
                kind,
                next_job.id,
                next_job.name,
                next_job.ui_weak,
                next_job.job,
                next_token,
            );
        }
    });
}

/// Cancels every running and queued job. Returns how many tokens were
/// signalled (running) vs dropped (queued).
pub fn cancel_all_jobs(ui_weak: &slint::Weak<AppWindow>) -> usize {
    let (running, queued) = {
        let mut state = JOBS.lock();
        let running: Vec<TaskToken> = state.running.values().map(|r| r.token.clone()).collect();
        let queued = state.queue.values().map(|q| q.len()).sum::<usize>();
        state.queue.clear();
        (running, queued)
    };
    let count = running.len();
    for token in running {
        token.cancel();
    }
    append_log(
        ui_weak,
        &format!(
            "Cancellation requested for {} running job(s); dropped {} queued job(s).",
            count, queued
        ),
    );
    count
}

const MAX_LOG_CHARS: usize = 50_000;

pub fn append_log(ui_handle: &slint::Weak<AppWindow>, msg: &str) {
    let msg_string = msg.to_string();
    let _ = ui_handle.upgrade_in_event_loop(move |ui| {
        let mut logs = ui.get_log_text().to_string();
        logs.push_str(&format!("[SymStripe] {}\n", msg_string));
        if logs.len() > MAX_LOG_CHARS {
            let cut = logs.len() - MAX_LOG_CHARS;
            if let Some(boundary) = logs[cut..].find('\n') {
                logs = logs[cut + boundary + 1..].to_string();
            } else {
                logs = logs[cut..].to_string();
            }
        }
        ui.set_log_text(logs.into());
    });
}

pub fn update_status(ui_handle: &slint::Weak<AppWindow>, msg: &str) {
    let msg_string = msg.to_string();
    let _ = ui_handle.upgrade_in_event_loop(move |ui| {
        ui.set_status_is_error(false);
        ui.set_status_msg(msg_string.into());
    });
}

pub fn update_status_error(ui_handle: &slint::Weak<AppWindow>, msg: &str) {
    let msg_string = msg.to_string();
    let _ = ui_handle.upgrade_in_event_loop(move |ui| {
        ui.set_status_is_error(true);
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
    app.set_l2_cache_path(profile.l2_cache_path.clone().into());
    app.set_l2_cache_enabled(profile.l2_cache_enabled);
    app.set_vfs_drive_letter(profile.pool_mount_point.clone().into());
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

    let weak_cancel = weak.clone();
    app.on_cancel_current_task(move || {
        cancel_all_jobs(&weak_cancel);
        update_status_error(&weak_cancel, "Cancellation requested.");
    });

    let weak2 = weak.clone();
    let state_arc2 = state_arc.clone();
    app.on_disk_selected(move |idx| {
        state_arc2.lock().selected_disk_idx = idx;
        append_log(&weak2, &format!("Topology: selected disk #{}", idx + 1));
    });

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
