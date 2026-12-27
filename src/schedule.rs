use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, Local, Timelike, Utc};

use crate::models::LayoutSetWithItems;

/// "Every Day" mask (all 7 day-bits set). Stored in the
/// `schedules.day_of_week` column. Other values:
///   - 0 = never
///   - single bit (1 << day) = that day only
///   - bitwise OR of multiple (1<<day) = several days
///   - 62 (Mon-Fri) and 65 (Sun+Sat) are common presets that the
///     frontend uses, but they are not symbolic here.
pub const DAY_EVERY: i32 = -1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScheduleTimeWindow {
    pub start_time: String,
    pub end_time: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScheduleDayWindow {
    pub day: i32,
    pub enabled: bool,
    /// Multiple intervals for this weekday. `None` means a legacy JSON row
    /// that only stores the scalar `start_time`/`end_time` pair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intervals: Option<Vec<ScheduleTimeWindow>>,
    /// Compatibility interval used by older clients and scalar schedule fields.
    pub start_time: String,
    pub end_time: String,
}

impl ScheduleDayWindow {
    pub fn effective_intervals(&self) -> Vec<ScheduleTimeWindow> {
        self.intervals.clone().unwrap_or_else(|| {
            vec![ScheduleTimeWindow {
                start_time: self.start_time.clone(),
                end_time: self.end_time.clone(),
            }]
        })
    }

    fn is_active_at(&self, time: &str) -> bool {
        if !self.enabled {
            return false;
        }
        match &self.intervals {
            Some(intervals) => intervals.iter().any(|interval| interval.is_active_at(time)),
            None => ScheduleTimeWindow {
                start_time: self.start_time.clone(),
                end_time: self.end_time.clone(),
            }
            .is_active_at(time),
        }
    }

    fn continues_overnight_at(&self, time: &str) -> bool {
        if !self.enabled {
            return false;
        }
        match &self.intervals {
            Some(intervals) => intervals.iter().any(|interval| interval.continues_overnight_at(time)),
            None => ScheduleTimeWindow {
                start_time: self.start_time.clone(),
                end_time: self.end_time.clone(),
            }
            .continues_overnight_at(time),
        }
    }
}

impl ScheduleTimeWindow {
    fn is_active_at(&self, time: &str) -> bool {
        if self.start_time == self.end_time {
            return false;
        }
        if self.start_time < self.end_time {
            time >= self.start_time.as_str() && time <= self.end_time.as_str()
        } else {
            time >= self.start_time.as_str()
        }
    }

    fn continues_overnight_at(&self, time: &str) -> bool {
        self.start_time > self.end_time && time <= self.end_time.as_str()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleEntry {
    pub id: String,
    /// Connector or scope identifier. For layout-switch schedules
    /// this is the display name (e.g. "DP-1") or
    /// "<client_id>:DP-1" form.
    pub display: String,
    /// Layout to show on `start_time`. For set-cycling schedules
    /// this MUST be empty (`layout_set_id` is used instead).
    pub layout_id: String,
    /// Layout set to cycle through during this schedule's active
    /// window. Mutually exclusive with `layout_id` - if set,
    /// `layout_id` should be empty. The scheduler picks the
    /// current entry based on the local time and the entries'
    /// `interval_secs`.
    #[serde(default)]
    pub layout_set_id: Option<String>,
    /// Bitmask of days this schedule is active. See `DAY_EVERY` for
    /// the encoding.
    pub day_of_week: i32,
    /// Optional per-day windows. An empty vector preserves legacy shared-time behavior.
    #[serde(default)]
    pub day_windows: Vec<ScheduleDayWindow>,
    pub start_time: String, // HH:MM format
    pub end_time: String,   // HH:MM format
    pub created_at: String,

    /// Action this schedule triggers. Defaults to `switch_layout`
    /// for backward compatibility with rows created before this
    /// column existed. Other valid values: `power_on`, `display_sleep`, `power_off`.
    #[serde(default = "default_action")]
    pub action: String,

    /// Target client for a client-scoped layout switch or a
    /// `power_on`/`power_off` action. NULL for legacy server-display
    /// layout switches.
    #[serde(default)]
    pub target_client: Option<String>,

    /// For power actions: the state to send ("on" / "sleep" / "off").
    /// NULL for layout switches.
    #[serde(default)]
    pub power_state: Option<String>,

    #[serde(default)]
    pub display_name: Option<String>,

    /// For power actions: which control method to use (auto, ddc, cec, ir).
    #[serde(default)]
    pub control_method: Option<String>,

    /// Display index on the target client for layout, power, or display-settings schedules.
    #[serde(default)]
    pub display_index: Option<i32>,

    /// DDC/CI brightness (VCP 10) for `display_settings` schedules.
    #[serde(default)]
    pub brightness: Option<i32>,

    /// DDC/CI contrast (VCP 12) for `display_settings` schedules.
    #[serde(default)]
    pub contrast: Option<i32>,

    /// Action to queue once the active schedule window ends.
    /// Currently supported values are `none` and `power_on`.
    #[serde(default = "default_end_action")]
    pub end_action: String,
}

impl ScheduleEntry {
    pub fn is_active_at(&self, current_time: &str, day_of_week: i32) -> bool {
        if !(0..=6).contains(&day_of_week) || chrono::NaiveTime::parse_from_str(current_time, "%H:%M").is_err() {
            return false;
        }
        if !self.day_windows.is_empty() {
            let today = self.day_windows.iter().find(|window| window.day == day_of_week);
            let previous_day = (day_of_week + 6) % 7;
            let previous = self.day_windows.iter().find(|window| window.day == previous_day);
            return today.is_some_and(|window| window.is_active_at(current_time))
                || previous.is_some_and(|window| window.continues_overnight_at(current_time));
        }

        let is_day = |day| self.day_of_week == DAY_EVERY || (self.day_of_week & (1 << day)) != 0;
        if self.start_time <= self.end_time {
            is_day(day_of_week)
                && current_time >= self.start_time.as_str()
                && current_time <= self.end_time.as_str()
        } else {
            (is_day(day_of_week) && current_time >= self.start_time.as_str())
                || (is_day((day_of_week + 6) % 7) && current_time <= self.end_time.as_str())
        }
    }
}

fn default_action() -> String {
    "switch_layout".to_string()
}

fn default_end_action() -> String {
    "none".to_string()
}

/// Desired display power after overlapping schedules are combined.
/// Higher rank wins: `power_off` > `display_sleep` > `power_on`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesiredPower {
    On,
    Sleep,
    Off,
}

impl DesiredPower {
    fn rank(self) -> u8 {
        match self {
            Self::Off => 3,
            Self::Sleep => 2,
            Self::On => 1,
        }
    }

    fn from_action(action: &str) -> Option<Self> {
        match action {
            "power_off" => Some(Self::Off),
            "display_sleep" => Some(Self::Sleep),
            "power_on" => Some(Self::On),
            _ => None,
        }
    }

    fn as_action(self) -> &'static str {
        match self {
            Self::On => "power_on",
            Self::Sleep => "display_sleep",
            Self::Off => "power_off",
        }
    }

    fn command_state(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Sleep => "sleep",
            Self::Off => "off",
        }
    }

    fn wants_on(self) -> bool {
        matches!(self, Self::On)
    }
}

fn is_power_action(action: &str) -> bool {
    DesiredPower::from_action(action).is_some()
}

fn schedule_action(schedule: &ScheduleEntry) -> &str {
    if schedule.action.is_empty() {
        "switch_layout"
    } else {
        schedule.action.as_str()
    }
}

/// Stored rows always have a display index. A missing index is display 0,
/// matching the scheduler's historical default. Negative indexes are treated
/// as a device-wide / all-displays target so they combine with per-display
/// schedules on the same client.
fn schedule_display_index(schedule: &ScheduleEntry) -> i32 {
    schedule.display_index.unwrap_or(0)
}

fn schedule_targets_all_displays(schedule: &ScheduleEntry) -> bool {
    schedule.display_index.is_some_and(|index| index < 0)
}

fn resolve_desired_power<I>(states: I) -> Option<DesiredPower>
where
    I: IntoIterator<Item = DesiredPower>,
{
    states.into_iter().max_by_key(|state| state.rank())
}

fn pick_winning_power_schedule<'a>(
    schedules: &[&'a ScheduleEntry],
    desired: DesiredPower,
) -> Option<&'a ScheduleEntry> {
    schedules
        .iter()
        .copied()
        .filter(|schedule| DesiredPower::from_action(schedule_action(schedule)) == Some(desired))
        .min_by(|left, right| left.id.cmp(&right.id))
}

/// Background scheduler started from `main.rs`.
///
/// Tick interval: 30 seconds. All times are minute-resolution - a
/// tick can fire up to 30s "late" but the next tick catches it.
///
/// For each active `switch_layout` schedule, this updates the
/// matching display assignment and bumps the refresh epoch so
/// connected players reload. If the schedule references a
/// `layout_set_id` (and `layout_id` is empty), the current entry is
/// picked from the set by local time and each entry's
/// `interval_secs`. `display_settings` and power schedules queue a
/// client command for `target_client`.
pub async fn run_repository_scheduler(repository: crate::api::ClientRepository) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
    loop {
        interval.tick().await;
        run_repository_scheduler_tick(&repository).await;
    }
}

/// One scheduler tick. Read-only maintenance skips the tick without taking the
/// cluster lock. When another node holds `screentra.job.schedule_runner`, the
/// tick is skipped. Returns whether this process ran the schedule pass.
pub(crate) async fn run_repository_scheduler_tick(
    repository: &crate::api::ClientRepository,
) -> bool {
    if crate::maintenance::writes_paused() {
        return false;
    }
    crate::advisory_lock::try_with_job_lock_for_repo(
        repository,
        crate::advisory_lock::JOB_SCHEDULE_RUNNER,
        || async {
            if let Err(e) = apply_repository_schedules_at(repository, Local::now()).await {
                log::error!("Scheduler error: {e}");
            }
        },
    )
    .await
    .is_some()
}

async fn apply_repository_schedules_at(
    repository: &crate::api::ClientRepository,
    now: DateTime<Local>,
) -> Result<(), String> {
    let day = now.weekday().num_days_from_sunday() as i32;
    let current_time = format!("{:02}:{:02}", now.hour(), now.minute());
    let active = repository
        .get_active_schedules_full(&current_time, day)
        .await?;
    let current_active: HashSet<String> = active
        .iter()
        .map(|schedule| schedule.id.clone())
        .collect();
    if !active.is_empty() {
        log::info!(
            "Scheduler active schedules count={} local_time={} day={}",
            active.len(),
            current_time,
            day
        );
    }
    let now_rfc = chrono::Utc::now().to_rfc3339();
    for schedule in &active {
        let action = if schedule.action.is_empty() {
            "switch_layout"
        } else {
            schedule.action.as_str()
        };
        match action {
            "switch_layout" => {
                let layout_id = resolve_repository_layout(repository, &schedule, now).await?;
                if layout_id.is_empty() {
                    continue;
                }
                // New schedules identify the actual registered client and
                // display index. Older schedules only have `display` and are
                // retained through the legacy server-display path.
                let target_client = schedule.target_client.as_deref().filter(|id| !id.is_empty());
                let changed = if let Some(client_id) = target_client {
                    let display_index = i64::from(schedule.display_index.unwrap_or(0));
                    let current = repository
                        .get_display_assignment_and_last_seen(client_id, display_index)
                        .await?;
                    let changed = current
                        .as_ref()
                        .and_then(|(layout, _)| layout.as_deref())
                        != Some(layout_id.as_str());
                    if changed {
                        let updated = repository
                            .set_display_layout(client_id, display_index, Some(&layout_id))
                            .await?;
                        if updated != 1 {
                            return Err(format!(
                                "layout schedule {} targeted missing client display {client_id}:{display_index}",
                                schedule.id
                            ));
                        }
                    }
                    changed
                } else {
                    let current = repository.get_display_assignment(&schedule.display).await?;
                    let changed = current
                        .as_ref()
                        .and_then(|assignment| assignment.layout_id.as_deref())
                        != Some(layout_id.as_str());
                    if changed {
                        repository
                            .set_display_assignment(&schedule.display, Some(&layout_id))
                            .await?;
                    }
                    changed
                };
                if changed {
                    let _ = repository.bump_refresh_epoch().await;
                    crate::pg_notify::invalidate_all().await;
                    let _ = repository
                        .log_schedule_run(
                            &schedule.id,
                            "switch_layout",
                            &schedule.display,
                            true,
                            None,
                            &now_rfc,
                        )
                        .await;
                }
            }
            "display_settings" => {
                apply_repository_display_settings_action(repository, &schedule, &now_rfc).await?;
            }
            "power_on" | "display_sleep" | "power_off" => {
                // Power schedules are resolved together per display after this
                // loop so overlapping windows cannot queue conflicting commands.
            }
            other => {
                let message = format!("unknown action '{other}'");
                let _ = repository
                    .log_schedule_run(
                        &schedule.id,
                        other,
                        &schedule.display,
                        false,
                        Some(&message),
                        &now_rfc,
                    )
                    .await;
            }
        }
    }
    let all_schedules = repository.list_schedules().await?;
    let mut previously_active = HashSet::new();
    for schedule in &all_schedules {
        if repository
            .get_schedule_runtime_active(&schedule.id)
            .await?
            .unwrap_or(false)
        {
            previously_active.insert(schedule.id.clone());
        }
    }
    let ended_ids: HashSet<String> = schedules_needing_end_action(
        &previously_active,
        &current_active,
        &all_schedules,
    )
    .into_iter()
    .collect();
    let unresolved_power_targets = apply_resolved_display_power(
        repository,
        &active,
        &all_schedules,
        &ended_ids,
        &now_rfc,
    )
    .await?;
    for schedule in &all_schedules {
        let is_active = current_active.contains(&schedule.id);
        if is_active {
            repository.set_schedule_runtime_active(&schedule.id, true).await?;
            continue;
        }
        if ended_ids.contains(&schedule.id) {
            let target = schedule.target_client.as_deref().unwrap_or("");
            let display_index = schedule_display_index(schedule);
            let still_pending = unresolved_power_targets.iter().any(|(client, index)| {
                client == target
                    && (schedule_targets_all_displays(schedule) || *index == display_index)
            });
            if !still_pending {
                repository.set_schedule_runtime_active(&schedule.id, false).await?;
            }
        } else {
            repository.set_schedule_runtime_active(&schedule.id, false).await?;
        }
    }
    Ok(())
}

fn schedules_needing_end_action(
    previously_active: &HashSet<String>,
    current_active: &HashSet<String>,
    schedules: &[ScheduleEntry],
) -> Vec<String> {
    schedules
        .iter()
        .filter(|schedule| {
            previously_active.contains(&schedule.id)
                && !current_active.contains(&schedule.id)
                && schedule.end_action == "power_on"
        })
        .map(|schedule| schedule.id.clone())
        .collect()
}

async fn layout_is_currently_active(
    repository: &crate::api::ClientRepository,
    layout_id: &str,
    now: DateTime<Utc>,
) -> Result<bool, String> {
    match repository.get_layout(layout_id).await? {
        Some(layout) => Ok(crate::content_expiry::layout_is_active(&layout, now)),
        None => Ok(false),
    }
}

async fn filter_set_for_now(
    repository: &crate::api::ClientRepository,
    set: &LayoutSetWithItems,
    now: DateTime<Utc>,
) -> Result<LayoutSetWithItems, String> {
    let mut active_ids = std::collections::HashSet::new();
    for entry in &set.items {
        if crate::content_expiry::entry_window_is_active(entry, now)
            && layout_is_currently_active(repository, &entry.layout_id, now).await?
        {
            active_ids.insert(entry.layout_id.clone());
        }
    }
    Ok(crate::content_expiry::filter_active_set_entries(
        set,
        |layout_id| active_ids.contains(layout_id),
        now,
    ))
}

async fn resolve_repository_layout(
    repository: &crate::api::ClientRepository,
    schedule: &ScheduleEntry,
    now: DateTime<Local>,
) -> Result<String, String> {
    let now_utc = now.with_timezone(&Utc);
    if !schedule.layout_id.is_empty() {
        if layout_is_currently_active(repository, &schedule.layout_id, now_utc).await? {
            return Ok(schedule.layout_id.clone());
        }
        return Ok(String::new());
    }
    let Some(set_id) = schedule.layout_set_id.as_deref().filter(|id| !id.is_empty()) else {
        return Ok(String::new());
    };
    let Some(set) = repository.get_layout_set(set_id).await? else {
        return Ok(String::new());
    };
    let set = filter_set_for_now(repository, &set, now_utc).await?;
    Ok(pick_entry_from_set(&set, &schedule.start_time, now)
        .map(|entry| entry.layout_id.clone())
        .unwrap_or_default())
}

pub(crate) fn schedule_targets_client_display(schedule: &ScheduleEntry, client_id: &str, display_index: i64) -> bool {
    let action = if schedule.action.is_empty() {
        "switch_layout"
    } else {
        schedule.action.as_str()
    };
    if action != "switch_layout" {
        return false;
    }
    if let Some(target) = schedule.target_client.as_deref().filter(|id| !id.is_empty()) {
        return target == client_id && i64::from(schedule.display_index.unwrap_or(0)) == display_index;
    }
    schedule.display == client_id || schedule.display.starts_with(&format!("{client_id}:"))
}

/// Active scheduled layout for a client display, ignoring expired or unpublished content.
pub(crate) async fn scheduled_layout_for_display(
    repository: &crate::api::ClientRepository,
    client_id: &str,
    display_index: i64,
    now: DateTime<Local>,
) -> Result<Option<String>, String> {
    let day = now.weekday().num_days_from_sunday() as i32;
    let current_time = format!("{:02}:{:02}", now.hour(), now.minute());
    let active = repository
        .get_active_schedules_full(&current_time, day)
        .await?;
    let mut chosen = None;
    for schedule in active {
        if !schedule_targets_client_display(&schedule, client_id, display_index) {
            continue;
        }
        let layout_id = resolve_repository_layout(repository, &schedule, now).await?;
        if !layout_id.is_empty() {
            chosen = Some(layout_id);
        }
    }
    Ok(chosen)
}

async fn apply_repository_display_settings_action(
    repository: &crate::api::ClientRepository,
    schedule: &ScheduleEntry,
    now_rfc: &str,
) -> Result<(), String> {
    let target = schedule.target_client.as_deref().unwrap_or("");
    let (command, payload) = display_settings_command(
        schedule.display_index.unwrap_or(0),
        schedule.brightness,
        schedule.contrast,
    );
    // The API validates new schedules, but rows written before that validation (or edited in
    // the database) must not queue a DDC command at an empty or wrong target.
    if target.is_empty()
        || schedule.control_method.as_deref() != Some("ddc")
        || (schedule.brightness.is_none() && schedule.contrast.is_none())
    {
        let message = "display_settings schedules require a target client, DDC/CI, and brightness or contrast";
        let _ = repository
            .log_schedule_run(&schedule.id, &command, target, false, Some(message), now_rfc)
            .await;
        return Ok(());
    }
    let payload_json = payload.to_string();
    let result = repository
        .queue_client_command(target, &command, Some(&payload_json), now_rfc, Some("scheduler"))
        .await;
    let (success, message) = match result {
        Ok(()) => (true, format!("queued {command} via ddc")),
        Err(error) => (false, error),
    };
    let _ = repository
        .log_schedule_run(&schedule.id, &command, target, success, Some(&message), now_rfc)
        .await;
    Ok(())
}

async fn client_display_indexes(
    repository: &crate::api::ClientRepository,
    client_id: &str,
    schedules: &[ScheduleEntry],
) -> Result<Vec<i32>, String> {
    let mut indexes: HashSet<i32> = HashSet::new();
    if let Ok((_, _, displays)) = repository.list_client_displays(client_id).await {
        for display in displays {
            if let Ok(index) = i32::try_from(display.display_index) {
                indexes.insert(index);
            }
        }
    }
    for schedule in schedules {
        if schedule.target_client.as_deref() == Some(client_id) && is_power_action(schedule_action(schedule))
        {
            if !schedule_targets_all_displays(schedule) {
                indexes.insert(schedule_display_index(schedule));
            }
        }
    }
    if indexes.is_empty() {
        indexes.insert(0);
    }
    let mut indexes: Vec<i32> = indexes.into_iter().collect();
    indexes.sort_unstable();
    Ok(indexes)
}

fn displays_covered_by_schedule(schedule: &ScheduleEntry, client_indexes: &[i32]) -> Vec<i32> {
    if schedule_targets_all_displays(schedule) {
        client_indexes.to_vec()
    } else {
        vec![schedule_display_index(schedule)]
    }
}

/// Resolve one desired power state per `(client, display)` and queue at most
/// one command for that display. Returns targets that still need a retry.
async fn apply_resolved_display_power(
    repository: &crate::api::ClientRepository,
    active: &[ScheduleEntry],
    all_schedules: &[ScheduleEntry],
    ended_ids: &HashSet<String>,
    now_rfc: &str,
) -> Result<HashSet<(String, i32)>, String> {
    let mut unresolved = HashSet::new();
    let mut clients: HashSet<String> = HashSet::new();
    for schedule in all_schedules {
        if !is_power_action(schedule_action(schedule)) {
            continue;
        }
        match schedule.target_client.as_deref().filter(|id| !id.is_empty()) {
            Some(client_id) => {
                clients.insert(client_id.to_string());
            }
            None if active.iter().any(|item| item.id == schedule.id) => {
                let action = schedule_action(schedule);
                let message = format!("{action} schedule {} has no target_client", schedule.id);
                let _ = repository
                    .log_schedule_run(&schedule.id, action, "", false, Some(&message), now_rfc)
                    .await;
            }
            None => {}
        }
    }

    let mut client_indexes: HashMap<String, Vec<i32>> = HashMap::new();
    for client_id in &clients {
        client_indexes.insert(
            client_id.clone(),
            client_display_indexes(repository, client_id, all_schedules).await?,
        );
    }

    let mut targets: HashSet<(String, i32)> = HashSet::new();
    for schedule in all_schedules {
        if !is_power_action(schedule_action(schedule)) {
            continue;
        }
        let Some(client_id) = schedule.target_client.as_deref().filter(|id| !id.is_empty()) else {
            continue;
        };
        let indexes = client_indexes
            .get(client_id)
            .map(Vec::as_slice)
            .unwrap_or(&[0]);
        let relevant = active.iter().any(|item| item.id == schedule.id) || ended_ids.contains(&schedule.id);
        if !relevant {
            continue;
        }
        for display_index in displays_covered_by_schedule(schedule, indexes) {
            targets.insert((client_id.to_string(), display_index));
        }
    }

    let mut targets: Vec<(String, i32)> = targets.into_iter().collect();
    targets.sort();

    for (client_id, display_index) in targets {
        let indexes = client_indexes
            .get(&client_id)
            .map(Vec::as_slice)
            .unwrap_or(&[0]);
        let covering_active: Vec<&ScheduleEntry> = active
            .iter()
            .filter(|schedule| {
                is_power_action(schedule_action(schedule))
                    && schedule.target_client.as_deref() == Some(client_id.as_str())
                    && displays_covered_by_schedule(schedule, indexes).contains(&display_index)
            })
            .collect();
        let covering_ended: Vec<&ScheduleEntry> = all_schedules
            .iter()
            .filter(|schedule| {
                ended_ids.contains(&schedule.id)
                    && schedule.target_client.as_deref() == Some(client_id.as_str())
                    && displays_covered_by_schedule(schedule, indexes).contains(&display_index)
            })
            .collect();

        let desired = resolve_desired_power(
            covering_active
                .iter()
                .filter_map(|schedule| DesiredPower::from_action(schedule_action(schedule))),
        );
        let (desired, source, end_action) = if let Some(desired) = desired {
            let source = pick_winning_power_schedule(&covering_active, desired)
                .or_else(|| covering_active.first().copied());
            (desired, source, false)
        } else if covering_ended.iter().any(|schedule| schedule.end_action == "power_on") {
            let source = covering_ended
                .iter()
                .copied()
                .filter(|schedule| schedule.end_action == "power_on")
                .min_by(|left, right| left.id.cmp(&right.id));
            (DesiredPower::On, source, true)
        } else {
            continue;
        };
        let Some(source) = source else {
            continue;
        };

        let related_ids: Vec<String> = covering_active
            .iter()
            .chain(covering_ended.iter())
            .map(|schedule| schedule.id.clone())
            .chain(
                all_schedules.iter().filter_map(|schedule| {
                    if is_power_action(schedule_action(schedule))
                        && schedule.target_client.as_deref() == Some(client_id.as_str())
                        && displays_covered_by_schedule(schedule, indexes).contains(&display_index)
                    {
                        Some(schedule.id.clone())
                    } else {
                        None
                    }
                }),
            )
            .collect();

        let settled = apply_resolved_power_command(
            repository,
            source,
            &client_id,
            display_index,
            desired,
            end_action,
            &related_ids,
            now_rfc,
        )
        .await?;
        if !settled {
            unresolved.insert((client_id, display_index));
        }
    }
    Ok(unresolved)
}

async fn apply_resolved_power_command(
    repository: &crate::api::ClientRepository,
    schedule: &ScheduleEntry,
    target: &str,
    display_index: i32,
    desired: DesiredPower,
    end_action: bool,
    related_ids: &[String],
    now_rfc: &str,
) -> Result<bool, String> {
    let method = schedule.control_method.as_deref().unwrap_or("auto");
    let state = desired.command_state();
    let (command, payload) = power_command(method, state, display_index);
    let payload_json = payload.to_string();
    let desired_on = desired.wants_on();
    if scheduled_power_already_satisfied(
        repository,
        target,
        display_index,
        related_ids,
        &command,
        &payload_json,
        desired_on,
    )
    .await?
    {
        log::debug!(
            "Scheduler skipped {command} for {target} display {display_index}: already in resolved power state {}",
            desired.as_action()
        );
        return Ok(true);
    }
    let requested_by = if end_action { "scheduler-end" } else { "scheduler" };
    match repository
        .queue_client_command(target, &command, Some(&payload_json), now_rfc, Some(requested_by))
        .await
    {
        Ok(()) => {
            let detail = format!("action={command}");
            if let Err(error) = repository
                .record_audit_event(
                    Some("scheduler"),
                    Some("service"),
                    "client_command_persist",
                    Some(target),
                    "success",
                    Some(&detail),
                    now_rfc,
                )
                .await
            {
                log::warn!("scheduler: audit event client_command_persist for {target} not recorded: {error}");
            }
            if let Err(error) = repository
                .record_audit_event(
                    Some("scheduler"),
                    Some("service"),
                    "client_command_create",
                    Some(target),
                    "success",
                    Some(&detail),
                    now_rfc,
                )
                .await
            {
                log::warn!("scheduler: audit event client_command_create for {target} not recorded: {error}");
            }
            let message = if end_action {
                format!("queued end action {command} state=on")
            } else {
                format!(
                    "queued {command} via {method} state={}",
                    if desired_on { "on" } else { "off" }
                )
            };
            let action = if end_action { "end_power_on" } else { command.as_str() };
            let _ = repository
                .log_schedule_run(
                    &schedule.id,
                    action,
                    target,
                    true,
                    Some(&message),
                    now_rfc,
                )
                .await;
            Ok(true)
        }
        Err(error) => {
            let action = if end_action { "end_power_on" } else { command.as_str() };
            let _ = repository
                .log_schedule_run(
                    &schedule.id,
                    action,
                    target,
                    false,
                    Some(&error),
                    now_rfc,
                )
                .await;
            Ok(false)
        }
    }
}

async fn scheduled_power_command_pending(
    repository: &crate::api::ClientRepository,
    target: &str,
    command: &str,
    payload_json: &str,
) -> Result<bool, String> {
    Ok(repository
        .get_client_command(target)
        .await?
        .is_some_and(|(_, pending_action, pending_payload, _, _)| {
            pending_action == command && pending_payload.as_deref() == Some(payload_json)
        }))
}

fn schedule_run_matches_power_state(run: &crate::models::ScheduleRun, desired_on: bool) -> bool {
    let wanted = if desired_on { "state=on" } else { "state=off" };
    run.success
        && run
            .message
            .as_deref()
            .is_some_and(|message| message.contains(wanted))
}

/// Skip a scheduled power command when the display is already in the desired
/// state, the same command is already pending, or this display already applied it.
async fn scheduled_power_already_satisfied(
    repository: &crate::api::ClientRepository,
    target: &str,
    display_index: i32,
    related_ids: &[String],
    command: &str,
    payload_json: &str,
    desired_on: bool,
) -> Result<bool, String> {
    if target.is_empty() {
        return Ok(false);
    }
    if scheduled_power_command_pending(repository, target, command, payload_json).await? {
        return Ok(true);
    }

    let reported_enabled = repository
        .get_client_display_enabled(target, i64::from(display_index))
        .await?;
    // Heartbeat `enabled` is the DRM/DPMS output state. CEC/DDC can leave that
    // bit unchanged, so those methods rely on the last successful run instead.
    if command == "display_power" {
        if reported_enabled == Some(desired_on) {
            return Ok(true);
        }
        if reported_enabled == Some(!desired_on) {
            return Ok(false);
        }
    }

    let mut window_already_active = false;
    let mut latest_run: Option<crate::models::ScheduleRun> = None;
    for schedule_id in related_ids {
        if repository
            .get_schedule_runtime_active(schedule_id)
            .await?
            .unwrap_or(false)
        {
            window_already_active = true;
        }
        if let Some(run) = repository.latest_schedule_run(schedule_id).await? {
            let replace = latest_run.as_ref().is_none_or(|current| {
                run.occurred_at > current.occurred_at
                    || (run.occurred_at == current.occurred_at && run.id > current.id)
            });
            if replace {
                latest_run = Some(run);
            }
        }
    }
    if !window_already_active {
        return Ok(false);
    }
    Ok(latest_run
        .as_ref()
        .is_some_and(|run| schedule_run_matches_power_state(run, desired_on)))
}

fn power_command(
    method: &str,
    state: &str,
    display_index: i32,
) -> (String, serde_json::Value) {
    match (method, state) {
        (_, "sleep") => (
            "display_power".to_string(),
            serde_json::json!({ "state": "off", "display_index": display_index }),
        ),
        ("dpms", "on") => (
            "display_power".to_string(),
            serde_json::json!({ "state": "on", "display_index": display_index }),
        ),
        ("dpms", _) => (
            "display_power".to_string(),
            serde_json::json!({ "state": "off", "display_index": display_index }),
        ),
        ("ddc", _) => {
            // MCCS VCP D6: 1=on, 2=standby, 4=full power off.
            let value = match state {
                "on" => 1,
                "sleep" | "standby" => 2,
                _ => 4,
            };
            (
                "ddc_set".to_string(),
                serde_json::json!({ "vcp": "D6", "value": value, "display_index": display_index }),
            )
        }
        ("cec", "off") | ("auto", "off") => (
            "cec_send".to_string(),
            serde_json::json!({ "cmd": "standby 0" }),
        ),
        ("cec", _) | ("auto", "on") => (
            "cec_send".to_string(),
            serde_json::json!({ "cmd": "pow 0" }),
        ),
        ("ir", _) => (
            "ir_blast".to_string(),
            serde_json::json!({ "state": state }),
        ),
        _ => (
            "cec_send".to_string(),
            serde_json::json!({ "cmd": if state == "on" { "pow 0" } else { "standby 0" } }),
        ),
    }
}

fn display_settings_command(
    display_index: i32,
    brightness: Option<i32>,
    contrast: Option<i32>,
) -> (String, serde_json::Value) {
    let mut payload = serde_json::Map::new();
    payload.insert("display_index".to_string(), serde_json::json!(display_index));
    if let Some(value) = brightness {
        payload.insert("brightness".to_string(), serde_json::json!(value));
    }
    if let Some(value) = contrast {
        payload.insert("contrast".to_string(), serde_json::json!(value));
    }
    ("display_settings".to_string(), serde_json::Value::Object(payload))
}

/// Pick the layout-set entry that should be active at local time
/// `now`. The entry's `interval_secs` defines how long it should
/// show; entries are visited in `position` order (shuffled
/// deterministically per-day if `set.shuffle` is true). The current
/// entry is the one whose cumulative interval window contains the
/// seconds-into-schedule-window value.
pub fn pick_entry_from_set<'a>(
    set: &'a LayoutSetWithItems,
    schedule_start_hhmm: &str,
    now: DateTime<Local>,
) -> Option<&'a crate::models::LayoutSetEntry> {
    if set.items.is_empty() {
        return None;
    }
    let mut entries: Vec<&crate::models::LayoutSetEntry> = set.items.iter().collect();
    // Stable sort by position so shuffle is deterministic when applied.
    entries.sort_by_key(|e| e.position);

    // Total cycle length = sum of each entry's interval_secs (falling
    // back to the set's `dwell_secs` per entry).
    let total_cycle: u64 = entries
        .iter()
        .map(|e| {
            e.interval_secs
                .map(|i| i as u64)
                .unwrap_or(set.dwell_secs as u64)
        })
        .sum();
    if total_cycle == 0 {
        // All entries have 0 interval. Fall back to the first entry.
        return entries.first().copied();
    }

    // Compute seconds-into-schedule-window.
    let (sh, sm) = parse_hhmm(schedule_start_hhmm);
    let start_seconds_today = sh * 3600 + sm * 60;
    let now_seconds_today = now.hour() * 3600 + now.minute() * 60 + now.second() as u32;
    // The schedule might cross midnight; if now is before start on the
    // wall clock, treat it as yesterday.
    let seconds_into = if now_seconds_today >= start_seconds_today {
        (now_seconds_today - start_seconds_today) as u64
    } else {
        // Crossed midnight: now is on the next day.
        let secs_today_remaining = 24 * 3600 - start_seconds_today;
        secs_today_remaining as u64 + now_seconds_today as u64
    };
    let cycle_pos = seconds_into % total_cycle;

    // Optionally shuffle (deterministic per-day).
    if set.shuffle {
        let day_seed = now.format("%Y%m%d").to_string();
        let mut hash: u64 = 0xcbf29ce484222325; // FNV-1a offset basis
        for byte in day_seed.bytes() {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x100000001b3); // FNV-1a prime
        }
        // Fisher-Yates with our seeded RNG.
        for i in (1..entries.len()).rev() {
            hash = hash.wrapping_mul(0x100000001b3) ^ (hash >> 13);
            let j = (hash as usize) % (i + 1);
            entries.swap(i, j);
        }
    }

    // Walk the cumulative sum and pick the entry whose window
    // contains cycle_pos.
    let mut cum: u64 = 0;
    for entry in &entries {
        let dur = entry
            .interval_secs
            .map(|i| i as u64)
            .unwrap_or(set.dwell_secs as u64);
        if cycle_pos < cum + dur {
            return Some(*entry);
        }
        cum += dur;
    }
    entries.first().copied()
}

fn parse_hhmm(s: &str) -> (u32, u32) {
    let mut it = s.split(':');
    let h = it.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    let m = it.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    (h, m)
}

#[cfg(test)]
mod tests {
    use super::*;
    
    #[test]
    fn ddc_power_modes_use_distinct_mccs_values() {
        let (_, on) = power_command("ddc", "on", 0);
        let (_, standby) = power_command("ddc", "standby", 0);
        let (_, off) = power_command("ddc", "off", 0);

        assert_eq!(on["vcp"], "D6");
        assert_eq!(on["value"], 1);
        assert_eq!(standby["value"], 2);
        assert_eq!(off["value"], 4);
    }

    #[test]
    fn dpms_power_mode_uses_display_power_action() {
        let (on_action, on) = power_command("dpms", "on", 0);
        let (off_action, off) = power_command("dpms", "off", 0);

        assert_eq!(on_action, "display_power");
        assert_eq!(on["state"], "on");
        assert_eq!(off_action, "display_power");
        assert_eq!(off["state"], "off");
        assert_eq!(off["display_index"], 0);
    }

    #[test]
    fn schedule_end_action_fires_only_after_active_window_ends() {
        let mut schedule = active_schedule("end-1", "client-a:DP-1", "");
        schedule.action = "display_sleep".to_string();
        schedule.end_action = "power_on".to_string();
        let previous = std::collections::HashSet::from([schedule.id.clone()]);
        let current = std::collections::HashSet::new();
        let ended = schedules_needing_end_action(&previous, &current, &[schedule.clone()]);
        assert_eq!(ended, vec!["end-1"]);

        let still_active = std::collections::HashSet::from([schedule.id.clone()]);
        assert!(schedules_needing_end_action(&previous, &still_active, &[schedule]).is_empty());
    }

    #[test]
    fn display_settings_command_contains_only_bounded_requested_values() {
        let (action, payload) = display_settings_command(2, Some(35), Some(80));
        assert_eq!(action, "display_settings");
        assert_eq!(payload, serde_json::json!({
            "display_index": 2,
            "brightness": 35,
            "contrast": 80,
        }));

        let (_, brightness_only) = display_settings_command(0, Some(0), None);
        assert_eq!(brightness_only, serde_json::json!({
            "display_index": 0,
            "brightness": 0,
        }));
    }
    use crate::models::LayoutSetEntry;
    use crate::postgres::PostgresStore;
    use chrono::TimeZone;
    use std::sync::Arc;

    /// A store on its own empty PostgreSQL database (see `crate::test_db`).
    async fn fresh_db() -> Arc<PostgresStore> {
        crate::test_db::store().await
    }

    /// Run one scheduler tick through the production repository path.
    async fn tick(db: &Arc<PostgresStore>, now: DateTime<Local>) -> Result<(), String> {
        apply_repository_schedules_at(&crate::api::ClientRepository::Postgres(db.clone()), now).await
    }

    fn monday_afternoon() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 9, 14, 14, 30, 0).unwrap()
    }

    fn monday_late_evening() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 9, 14, 23, 30, 0).unwrap()
    }

    fn tuesday_early_morning() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 9, 15, 1, 30, 0).unwrap()
    }

    /// Insert a real `layouts` row so the FK from `schedules.layout_id`
    /// is satisfied. Returns the new layout's id.
    async fn insert_layout(db: &PostgresStore, id: &str) -> String {
        use crate::models::SetScheduleItem;
        let layout = crate::models::Layout {
            id: id.to_string(),
            name: id.to_string(),
            widgets: Vec::new(),
            interactive: false,
            page_type: "single".to_string(),
            timing_mode: "global".to_string(),
            duration: 15,
            shuffle: false,
            items: Vec::<SetScheduleItem>::new(),
            canvas_orientation: "landscape".to_string(),
            folder_id: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            data_capture: None, interactive_theme: None, kind: "signage".into(), publish_at: None, expires_at: None,
        };
        db.save_layout(&layout).await.expect("create layout");
        id.to_string()
    }

    fn active_schedule(id: &str, display: &str, layout_id: &str) -> ScheduleEntry {
        ScheduleEntry {
            id: id.to_string(),
            display: display.to_string(),
            layout_id: layout_id.to_string(),
            layout_set_id: None,
            day_of_week: DAY_EVERY,
            day_windows: Vec::new(),
            start_time: "00:00".to_string(),
            end_time: "23:59".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            action: "switch_layout".to_string(),
            target_client: None,
            power_state: None,
            display_name: Some(display.to_string()),
            control_method: None,
            display_index: None,
            brightness: None,
            contrast: None,
            end_action: "none".to_string(),
        }
    }

    #[test]
    fn day_specific_schedule_windows_activate_independently_and_legacy_masks_still_work() {
        let mut schedule = active_schedule("day-specific", "Display", "layout");
        schedule.day_windows = (0..7)
            .map(|day| ScheduleDayWindow {
                day,
                enabled: day == 1 || day == 2,
                intervals: None,
                start_time: if day == 1 { "08:30" } else if day == 2 { "10:00" } else { "09:00" }.into(),
                end_time: if day == 1 { "16:00" } else if day == 2 { "18:30" } else { "17:00" }.into(),
            })
            .collect();
        assert!(schedule.is_active_at("09:00", 1));
        assert!(!schedule.is_active_at("08:00", 1));
        assert!(!schedule.is_active_at("09:00", 2));
        assert!(schedule.is_active_at("10:00", 2));
        assert!(!schedule.is_active_at("12:00", 3));

        let mut legacy = active_schedule("legacy", "Display", "layout");
        legacy.day_of_week = 62;
        assert!(legacy.is_active_at("12:00", 1));
        assert!(!legacy.is_active_at("12:00", 0));
    }

    #[test]
    fn schedule_entry_default_action_is_switch_layout() {
        assert_eq!(default_action(), "switch_layout");
    }

    #[test]
    fn schedule_entry_serializes_round_trip() {
        let entry = ScheduleEntry {
            id: "test-1".to_string(),
            display: "DP-1".to_string(),
            layout_id: "layout-A".to_string(),
            layout_set_id: None,
            day_of_week: DAY_EVERY,
            day_windows: Vec::new(),
            start_time: "08:00".to_string(),
            end_time: "17:00".to_string(),
            created_at: "2026-09-12T00:00:00Z".to_string(),
            action: "switch_layout".to_string(),
            target_client: None,
            power_state: None,
            display_name: Some("Test Display".to_string()),
            control_method: None,
            display_index: None,
            brightness: None,
            contrast: None,
            end_action: "none".to_string(),
        };
        let json = serde_json::to_string(&entry).unwrap();
        let back: ScheduleEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, "test-1");
        assert_eq!(back.layout_id, "layout-A");
    }

    #[test]
    fn schedule_entry_round_trips_day_specific_windows() {
        let json = r#"{
            "id":"display-hours","display":"client:HDMI-A-1","layout_id":"",
            "day_of_week":6,"start_time":"08:30","end_time":"16:00",
            "created_at":"2026-12-17T00:00:00Z","action":"power_on",
            "target_client":"client","day_windows":[
                {"day":1,"enabled":true,"start_time":"08:30","end_time":"16:00"},
                {"day":2,"enabled":true,"start_time":"10:00","end_time":"18:30"}
            ]
        }"#;
        let entry: ScheduleEntry = serde_json::from_str(json).unwrap();
        let round_trip = serde_json::to_value(entry).unwrap();
        assert_eq!(round_trip["day_windows"][0]["day"], 1);
        assert_eq!(round_trip["day_windows"][0]["start_time"], "08:30");
        assert_eq!(round_trip["day_windows"][1]["start_time"], "10:00");
    }

    #[test]
    fn a_day_can_have_multiple_active_windows_including_overnight_rollover() {
        let mut schedule = active_schedule("multi-window", "Display", "layout");
        schedule.day_windows = serde_json::from_value(serde_json::json!([
            {"day":1,"enabled":true,"start_time":"08:00","end_time":"10:00","intervals":[
                {"start_time":"08:00","end_time":"10:00"},
                {"start_time":"12:00","end_time":"14:00"},
                {"start_time":"22:00","end_time":"02:00"}
            ]},
            {"day":2,"enabled":true,"start_time":"09:00","end_time":"11:00","intervals":[
                {"start_time":"09:00","end_time":"11:00"}
            ]}
        ]))
        .unwrap();

        assert!(schedule.is_active_at("09:00", 1));
        assert!(!schedule.is_active_at("11:00", 1));
        assert!(schedule.is_active_at("13:00", 1));
        assert!(schedule.is_active_at("23:00", 1));
        assert!(schedule.is_active_at("01:00", 2));
        assert!(schedule.is_active_at("10:00", 2));
        assert!(!schedule.is_active_at("15:00", 2));
    }

    #[test]
    fn schedule_entry_action_defaults_when_missing() {
        let json = r#"{
            "id": "x", "display": "DP-1", "layout_id": "L",
            "day_of_week": -1, "start_time": "00:00", "end_time": "23:59",
            "created_at": "2026-01-01T00:00:00Z"
        }"#;
        let entry: ScheduleEntry = serde_json::from_str(json).unwrap();
        assert_eq!(entry.action, "switch_layout");
    }

    #[tokio::test]
    async fn scheduler_applies_active_switch_layout_schedule() {
        let sched = active_schedule("s1", "TestDisplay", "layout-A");
        let db = fresh_db().await;
        insert_layout(&db, "layout-A").await;
        db.create_schedule(&sched).await.expect("create_schedule");
        assert!(db.get_display_assignment("TestDisplay").await.unwrap().is_none());
        tick(&db, monday_afternoon())
            .await
            .expect("tick");
        let assignment = db
            .get_display_assignment("TestDisplay").await
            .unwrap()
            .expect("assignment should now exist");
        assert_eq!(assignment.layout_id.as_deref(), Some("layout-A"));
    }

    #[tokio::test]
    async fn scheduler_tick_skips_when_advisory_lock_is_held() {
        let sched = active_schedule("s-lock", "LockDisplay", "layout-lock");
        let db = fresh_db().await;
        insert_layout(&db, "layout-lock").await;
        db.create_schedule(&sched).await.expect("create_schedule");
        let repo = crate::api::ClientRepository::Postgres(db.clone());
        let held = crate::advisory_lock::try_acquire(
            db.database_url(),
            crate::advisory_lock::JOB_SCHEDULE_RUNNER,
        )
        .await
        .expect("hold schedule lock")
        .expect("schedule lock should be free");
        assert!(
            !run_repository_scheduler_tick(&repo).await,
            "held lock must skip the scheduler tick"
        );
        assert!(
            db.get_display_assignment("LockDisplay")
                .await
                .unwrap()
                .is_none(),
            "skipped tick must not apply the schedule"
        );
        held.release().await;
        assert!(run_repository_scheduler_tick(&repo).await);
        let assignment = db
            .get_display_assignment("LockDisplay")
            .await
            .unwrap()
            .expect("assignment after the lock is released");
        assert_eq!(assignment.layout_id.as_deref(), Some("layout-lock"));
    }

    #[tokio::test]
    async fn scheduler_tick_still_skips_during_read_only_maintenance() {
        let _lock = crate::maintenance::TEST_LOCK.lock().await;
        let sched = active_schedule("s-ro", "RoDisplay", "layout-ro");
        let db = fresh_db().await;
        insert_layout(&db, "layout-ro").await;
        db.create_schedule(&sched).await.expect("create_schedule");
        let repo = crate::api::ClientRepository::Postgres(db.clone());
        let guard = crate::maintenance::TestGuard::activate();
        guard.enable(Some("pause writers"));
        assert!(!run_repository_scheduler_tick(&repo).await);
        assert!(db
            .get_display_assignment("RoDisplay")
            .await
            .unwrap()
            .is_none());
        guard.disable();
        assert!(run_repository_scheduler_tick(&repo).await);
        let assignment = db
            .get_display_assignment("RoDisplay")
            .await
            .unwrap()
            .expect("assignment after read-only ends");
        assert_eq!(assignment.layout_id.as_deref(), Some("layout-ro"));
    }

    #[tokio::test]
    async fn scheduler_idempotent_when_assignment_already_matches() {
        let sched = active_schedule("s1", "TestDisplay", "layout-A");
        let db = fresh_db().await;
        insert_layout(&db, "layout-A").await;
        db.create_schedule(&sched).await.expect("create_schedule");
        let now = monday_afternoon();
        tick(&db, now).await.expect("first tick");
        let epoch_after_first = db.get_refresh_epoch().await.unwrap();
        assert!(epoch_after_first > 0);
        tick(&db, now).await.expect("second tick");
        let epoch_after_second = db.get_refresh_epoch().await.unwrap();
        assert_eq!(epoch_after_first, epoch_after_second);
    }

    #[tokio::test]
    async fn scheduler_skips_inactive_schedule_by_day_mask() {
        let mut sched = active_schedule("s1", "TestDisplay", "layout-A");
        sched.day_of_week = 1 << 6; // Saturday only
        let db = fresh_db().await;
        insert_layout(&db, "layout-A").await;
        db.create_schedule(&sched).await.expect("create_schedule");
        tick(&db, monday_afternoon())
            .await
            .expect("tick");
        assert!(db.get_display_assignment("TestDisplay").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn scheduler_skips_inactive_schedule_by_time_window() {
        let mut sched = active_schedule("s1", "TestDisplay", "layout-A");
        sched.start_time = "22:00".to_string();
        sched.end_time = "23:00".to_string();
        let db = fresh_db().await;
        insert_layout(&db, "layout-A").await;
        db.create_schedule(&sched).await.expect("create_schedule");
        tick(&db, monday_afternoon())
            .await
            .expect("tick");
        assert!(db.get_display_assignment("TestDisplay").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn scheduler_applies_overnight_schedule_on_start_and_next_day() {
        let mut sched = active_schedule("overnight", "TestDisplay", "layout-A");
        sched.day_of_week = 1 << 1; // Monday start day only
        sched.start_time = "22:00".to_string();
        sched.end_time = "02:00".to_string();
        let db = fresh_db().await;
        insert_layout(&db, "layout-A").await;
        db.create_schedule(&sched).await.expect("create_schedule");

        tick(&db, monday_late_evening())
            .await
            .expect("Monday late-evening tick");
        assert_eq!(
            db.get_display_assignment("TestDisplay").await
                .unwrap()
                .and_then(|assignment| assignment.layout_id),
            Some("layout-A".to_string())
        );

        db.delete_display_assignment("TestDisplay").await
            .expect("clear assignment");
        tick(&db, tuesday_early_morning())
            .await
            .expect("Tuesday early-morning tick");
        assert_eq!(
            db.get_display_assignment("TestDisplay").await
                .unwrap()
                .and_then(|assignment| assignment.layout_id),
            Some("layout-A".to_string())
        );
    }

    // ── Layout-set cycling tests ───────────────────────────────────

    fn make_set_with_items(
        id: &str,
        items: Vec<(&'static str, u32, u32)>, // (layout_id, position, interval_secs)
    ) -> LayoutSetWithItems {
        LayoutSetWithItems {
            id: id.to_string(),
            name: id.to_string(),
            shuffle: false,
            dwell_secs: 30,
            items: items
                .into_iter()
                .map(|(layout_id, position, interval_secs)| LayoutSetEntry {
                    id: format!("{id}-{layout_id}"),
                    layout_set_id: id.to_string(),
                    layout_id: layout_id.to_string(),
                    position,
                    interval_secs: Some(interval_secs),
                    transition: None,
                    publish_at: None,
                    expires_at: None,
                })
                .collect(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn pick_entry_first_when_at_schedule_start() {
        // At the start of the schedule, we should pick the first
        // entry.
        let set = make_set_with_items(
            "set",
            vec![("A", 0, 60), ("B", 1, 60), ("C", 2, 60)],
        );
        let entry = pick_entry_from_set(&set, "14:00", monday_afternoon()).unwrap();
        assert_eq!(entry.layout_id, "A");
    }

    #[test]
    fn pick_entry_advances_within_cycle() {
        // cycle = 180s (60+60+60). At 14:01:30 (90s into), we
        // should be in the second entry (B).
        let set = make_set_with_items(
            "set",
            vec![("A", 0, 60), ("B", 1, 60), ("C", 2, 60)],
        );
        let t = Local.with_ymd_and_hms(2026, 9, 14, 14, 1, 30).unwrap();
        let entry = pick_entry_from_set(&set, "14:00", t).unwrap();
        assert_eq!(entry.layout_id, "B");
    }

    #[test]
    fn pick_entry_loops_within_cycle() {
        // cycle = 180s. At 14:02:30 (150s into), we should be in
        // the third entry (C).
        let set = make_set_with_items(
            "set",
            vec![("A", 0, 60), ("B", 1, 60), ("C", 2, 60)],
        );
        let t = Local.with_ymd_and_hms(2026, 9, 14, 14, 2, 30).unwrap();
        let entry = pick_entry_from_set(&set, "14:00", t).unwrap();
        assert_eq!(entry.layout_id, "C");
    }

    #[test]
    fn pick_entry_wraps_to_next_cycle() {
        // cycle = 180s. At 14:00:30 + 180s = 14:03:30, we're back
        // to entry A (180 mod 180 == 0).
        let set = make_set_with_items(
            "set",
            vec![("A", 0, 60), ("B", 1, 60), ("C", 2, 60)],
        );
        let t = Local.with_ymd_and_hms(2026, 9, 14, 14, 3, 30).unwrap();
        let entry = pick_entry_from_set(&set, "14:00", t).unwrap();
        assert_eq!(entry.layout_id, "A");
    }

    #[test]
    fn pick_entry_handles_unequal_intervals() {
        // cycle = 360s (60 + 120 + 180). At 14:01:30 we're 90s
        // in: A is [0, 60), B is [60, 180), so we should be in B.
        let set = make_set_with_items(
            "set",
            vec![("A", 0, 60), ("B", 1, 120), ("C", 2, 180)],
        );
        let t = Local.with_ymd_and_hms(2026, 9, 14, 14, 1, 30).unwrap();
        let entry = pick_entry_from_set(&set, "14:00", t).unwrap();
        assert_eq!(entry.layout_id, "B");
    }

    #[test]
    fn pick_entry_with_shuffle_is_deterministic_per_day() {
        let mut set = make_set_with_items(
            "set",
            vec![("A", 0, 60), ("B", 1, 60), ("C", 2, 60), ("D", 3, 60)],
        );
        set.shuffle = true;
        let t = Local.with_ymd_and_hms(2026, 9, 14, 14, 0, 0).unwrap();
        let first = pick_entry_from_set(&set, "14:00", t).unwrap().layout_id.clone();
        let second = pick_entry_from_set(&set, "14:00", t).unwrap().layout_id.clone();
        assert_eq!(first, second, "shuffle must be deterministic for the same time");
    }

    #[test]
    fn pick_entry_with_shuffle_can_vary_across_days() {
        // With 4 items and shuffle, the day-seed should produce
        // different orderings on different days for at least some
        // day pair.
        let mut set = make_set_with_items(
            "set",
            vec![("A", 0, 60), ("B", 1, 60), ("C", 2, 60), ("D", 3, 60)],
        );
        set.shuffle = true;
        let t1 = Local.with_ymd_and_hms(2026, 9, 14, 14, 0, 0).unwrap();
        let t2 = Local.with_ymd_and_hms(2026, 9, 15, 14, 0, 0).unwrap();
        let first1 = pick_entry_from_set(&set, "14:00", t1).unwrap().layout_id.clone();
        let first2 = pick_entry_from_set(&set, "14:00", t2).unwrap().layout_id.clone();
        // Statistically with 4 items, different days should yield
        // different orderings with overwhelming probability. If
        // this ever flakes, increase the item count.
        assert_ne!(first1, first2, "shuffle order should differ between days");
    }

    #[test]
    fn pick_entry_empty_set_returns_none() {
        let set = make_set_with_items("set", vec![]);
        assert!(pick_entry_from_set(&set, "14:00", monday_afternoon()).is_none());
    }

    #[test]
    fn pick_entry_falls_back_to_first_when_all_intervals_zero() {
        // If all entries have interval_secs = 0, total_cycle = 0;
        // we should fall back to the first entry rather than
        // dividing by zero.
        let set = make_set_with_items(
            "set",
            vec![("A", 0, 0), ("B", 1, 0), ("C", 2, 0)],
        );
        let entry = pick_entry_from_set(&set, "14:00", monday_afternoon()).unwrap();
        assert_eq!(entry.layout_id, "A");
    }

    #[tokio::test]
    async fn scheduler_cycles_through_layout_set() {
        // End-to-end: create a schedule with layout_set_id and
        // verify the scheduler picks the current entry from the
        // set and writes it to display_state.
        let db = fresh_db().await;
        // The `layout_set_entries` table has a FK to
        // `layouts(id)`, so we must create the layouts before
        // creating the set.
        for lid in ["layout-A", "layout-B", "layout-C"] {
            insert_layout(&db, lid).await;
        }
        // Create a layout set with 3 entries, each 60s long.
        let set = LayoutSetWithItems {
            id: "test-set".to_string(),
            name: "test set".to_string(),
            shuffle: false,
            dwell_secs: 30,
            items: vec![
                LayoutSetEntry {
                    id: "test-set-A".to_string(),
                    layout_set_id: "test-set".to_string(),
                    layout_id: "layout-A".to_string(),
                    position: 0,
                    interval_secs: Some(60),
                    transition: None,
                    publish_at: None,
                    expires_at: None,
                },
                LayoutSetEntry {
                    id: "test-set-B".to_string(),
                    layout_set_id: "test-set".to_string(),
                    layout_id: "layout-B".to_string(),
                    position: 1,
                    interval_secs: Some(60),
                    transition: None,
                    publish_at: None,
                    expires_at: None,
                },
                LayoutSetEntry {
                    id: "test-set-C".to_string(),
                    layout_set_id: "test-set".to_string(),
                    layout_id: "layout-C".to_string(),
                    position: 2,
                    interval_secs: Some(60),
                    transition: None,
                    publish_at: None,
                    expires_at: None,
                },
            ],
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
        };
        db.create_layout_set(&set).await.expect("create set");
        // Create a schedule that uses the set.
        let sched = ScheduleEntry {
            id: "cycle-sched".to_string(),
            display: "CycleDisplay".to_string(),
            layout_id: "".to_string(), // empty - use the set
            layout_set_id: Some("test-set".to_string()),
            day_of_week: DAY_EVERY,
            day_windows: Vec::new(),
            start_time: "00:00".to_string(),
            end_time: "23:59".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            action: "switch_layout".to_string(),
            target_client: None,
            power_state: None,
            display_name: Some("Cycle Display".to_string()),
            control_method: None,
            display_index: None,
        brightness: None,
        contrast: None,
        end_action: "none".to_string(),
        };
        db.create_schedule(&sched).await.expect("create schedule");

        // Tick at 00:00:30 - should be in layout-A.
        let t1 = Local.with_ymd_and_hms(2026, 9, 14, 0, 0, 30).unwrap();
        tick(&db, t1).await.expect("tick 1");
        let a1 = db.get_display_assignment("CycleDisplay").await.unwrap();
        assert_eq!(a1.unwrap().layout_id.as_deref(), Some("layout-A"));

        // Tick at 00:01:30 - should advance to layout-B.
        let t2 = Local.with_ymd_and_hms(2026, 9, 14, 0, 1, 30).unwrap();
        tick(&db, t2).await.expect("tick 2");
        let a2 = db.get_display_assignment("CycleDisplay").await.unwrap();
        assert_eq!(a2.unwrap().layout_id.as_deref(), Some("layout-B"));
    }

    async fn insert_power_client(db: &PostgresStore, client_id: &str, enabled: Option<bool>) {
        db.client_for_tests()
            .await
            .batch_execute(&format!(
                "INSERT INTO clients (id, name, address, last_seen) VALUES ('{client_id}', 'Power client', '127.0.0.1', '2026-09-14T00:00:00Z')"
            ))
            .await
            .expect("insert client");
        if let Some(enabled) = enabled {
            db.client_for_tests()
                .await
                .execute(
                    "INSERT INTO client_displays (client_id, display_index, connector, enabled, last_seen) VALUES ($1, 0, 'eDP-1', $2, '2026-09-14T00:00:00Z')",
                    &[&client_id, &enabled],
                )
                .await
                .expect("insert display");
        }
    }

    async fn queued_command_count(db: &PostgresStore, client_id: &str) -> i64 {
        db.client_for_tests()
            .await
            .query_one(
                "SELECT count(*) FROM client_commands WHERE client_id=$1",
                &[&client_id],
            )
            .await
            .expect("count")
            .get(0)
    }

    fn dpms_power_schedule(id: &str, client_id: &str, action: &str) -> ScheduleEntry {
        let mut sched = active_schedule(id, "eDP-1", "");
        sched.action = action.to_string();
        sched.target_client = Some(client_id.to_string());
        sched.control_method = Some("dpms".to_string());
        sched.power_state = Some(if action == "power_on" { "on" } else { "off" }.to_string());
        sched.display_index = Some(0);
        sched.layout_id = String::new();
        sched
    }

    #[tokio::test]
    async fn scheduler_power_action_records_both_audit_events() {
        let db = fresh_db().await;
        insert_layout(&db, "layout-A").await;
        db.client_for_tests().await
            .batch_execute(
                "INSERT INTO clients (id, name, address, last_seen) VALUES ('power-client', 'Power client', '127.0.0.1', '2026-09-14T00:00:00Z')",
            )
            .await
            .expect("insert client");
        let mut sched = active_schedule("power", "TestDisplay", "layout-A");
        sched.action = "power_off".to_string();
        sched.target_client = Some("power-client".to_string());
        db.create_schedule(&sched).await.expect("create_schedule");
        tick(&db, monday_afternoon()).await.expect("tick");
        let events = db.list_audit_events(50).await.expect("audit events");
        let kinds: Vec<&str> = events
            .iter()
            .filter(|event| event.actor.as_deref() == Some("scheduler"))
            .map(|event| event.event_type.as_str())
            .collect();
        assert!(kinds.contains(&"client_command_persist"), "{kinds:?}");
        assert!(kinds.contains(&"client_command_create"), "{kinds:?}");
    }

    #[tokio::test]
    async fn scheduler_does_not_requeue_display_power_when_output_already_on() {
        let db = fresh_db().await;
        insert_power_client(&db, "power-on-client", Some(true)).await;
        let sched = dpms_power_schedule("power-on", "power-on-client", "power_on");
        db.create_schedule(&sched).await.expect("create_schedule");

        tick(&db, monday_afternoon()).await.expect("first tick");
        assert_eq!(queued_command_count(&db, "power-on-client").await, 0);

        tick(&db, monday_afternoon()).await.expect("second tick");
        assert_eq!(queued_command_count(&db, "power-on-client").await, 0);
        let runs = db.list_schedule_runs(10).await.expect("runs");
        assert!(runs.is_empty(), "{runs:?}");
    }

    #[tokio::test]
    async fn scheduler_queues_display_power_once_until_output_matches() {
        let db = fresh_db().await;
        insert_power_client(&db, "power-wake-client", Some(false)).await;
        let sched = dpms_power_schedule("power-wake", "power-wake-client", "power_on");
        db.create_schedule(&sched).await.expect("create_schedule");

        tick(&db, monday_afternoon()).await.expect("first tick");
        assert_eq!(queued_command_count(&db, "power-wake-client").await, 1);
        let command = db
            .get_client_command("power-wake-client")
            .await
            .expect("command")
            .expect("queued");
        assert_eq!(command.1, "display_power");
        assert!(command.2.as_deref().unwrap_or("").contains("\"state\":\"on\""));

        db.clear_client_command("power-wake-client")
            .await
            .expect("ack");
        tick(&db, monday_afternoon()).await.expect("retry while still off");
        assert_eq!(queued_command_count(&db, "power-wake-client").await, 1);

        db.clear_client_command("power-wake-client")
            .await
            .expect("ack retry");
        db.client_for_tests()
            .await
            .execute(
                "UPDATE client_displays SET enabled=true WHERE client_id=$1",
                &[&"power-wake-client"],
            )
            .await
            .expect("mark display on");
        tick(&db, monday_afternoon()).await.expect("tick after wake");
        assert_eq!(queued_command_count(&db, "power-wake-client").await, 0);
    }

    #[tokio::test]
    async fn scheduler_does_not_requeue_after_successful_power_command_without_heartbeat() {
        let db = fresh_db().await;
        insert_power_client(&db, "power-nohb-client", None).await;
        let sched = dpms_power_schedule("power-nohb", "power-nohb-client", "power_on");
        db.create_schedule(&sched).await.expect("create_schedule");

        tick(&db, monday_afternoon()).await.expect("first tick");
        assert_eq!(queued_command_count(&db, "power-nohb-client").await, 1);
        db.clear_client_command("power-nohb-client")
            .await
            .expect("ack");
        tick(&db, monday_afternoon()).await.expect("second tick");
        assert_eq!(queued_command_count(&db, "power-nohb-client").await, 0);
        let runs = db.list_schedule_runs(10).await.expect("runs");
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert!(runs[0].success);
        assert!(
            runs[0]
                .message
                .as_deref()
                .unwrap_or("")
                .contains("state=on"),
            "{runs:?}"
        );
    }

    #[tokio::test]
    async fn scheduler_retries_power_command_after_failed_queue() {
        let db = fresh_db().await;
        let sched = dpms_power_schedule("power-retry", "power-retry-client", "power_on");
        db.create_schedule(&sched).await.expect("create_schedule");

        tick(&db, monday_afternoon()).await.expect("tick without client");
        assert_eq!(queued_command_count(&db, "power-retry-client").await, 0);
        let failed = db.list_schedule_runs(10).await.expect("runs");
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(!failed[0].success);

        insert_power_client(&db, "power-retry-client", Some(false)).await;
        tick(&db, monday_afternoon()).await.expect("retry tick");
        assert_eq!(queued_command_count(&db, "power-retry-client").await, 1);
    }

    #[tokio::test]
    async fn scheduler_end_action_powers_on_only_when_output_is_off() {
        let db = fresh_db().await;
        insert_power_client(&db, "power-end-client", Some(true)).await;
        let mut sched = dpms_power_schedule("power-end", "power-end-client", "display_sleep");
        sched.power_state = Some("sleep".to_string());
        sched.end_action = "power_on".to_string();
        sched.start_time = "22:00".to_string();
        sched.end_time = "23:00".to_string();
        db.create_schedule(&sched).await.expect("create_schedule");

        let sleep_at = Local.with_ymd_and_hms(2026, 9, 14, 22, 30, 0).unwrap();
        tick(&db, sleep_at).await.expect("sleep window");
        assert_eq!(queued_command_count(&db, "power-end-client").await, 1);
        db.clear_client_command("power-end-client")
            .await
            .expect("ack sleep");
        db.client_for_tests()
            .await
            .execute(
                "UPDATE client_displays SET enabled=false WHERE client_id=$1",
                &[&"power-end-client"],
            )
            .await
            .expect("mark display off");

        tick(&db, monday_afternoon()).await.expect("after window");
        assert_eq!(queued_command_count(&db, "power-end-client").await, 1);
        let command = db
            .get_client_command("power-end-client")
            .await
            .expect("command")
            .expect("queued end action");
        assert_eq!(command.1, "display_power");
        assert!(command.2.as_deref().unwrap_or("").contains("\"state\":\"on\""));
    }

    #[tokio::test]
    async fn scheduler_refuses_invalid_display_settings_rows() {
        let db = fresh_db().await;
        insert_layout(&db, "layout-A").await;
        db.client_for_tests().await
            .batch_execute(
                "INSERT INTO clients (id, name, address, last_seen) VALUES ('ddc-client', 'DDC client', '127.0.0.1', '2026-09-14T00:00:00Z')",
            )
            .await
            .expect("insert client");
        let mut sched = active_schedule("ddc-bad", "TestDisplay", "layout-A");
        sched.action = "display_settings".to_string();
        sched.target_client = Some("ddc-client".to_string());
        sched.control_method = Some("cec".to_string());
        sched.brightness = Some(40);
        db.create_schedule(&sched).await.expect("create_schedule");
        tick(&db, monday_afternoon()).await.expect("tick");
        let runs = db.list_schedule_runs(10).await.expect("runs");
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert!(!runs[0].success);
        let queued: i64 = db
            .client_for_tests().await
            .query_one("SELECT count(*) FROM client_commands WHERE client_id='ddc-client'", &[])
            .await
            .expect("count")
            .get(0);
        assert_eq!(queued, 0);
    }

    fn monday_at(hour: u32, minute: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 9, 14, hour, minute, 0).unwrap()
    }

    fn tuesday_at(hour: u32, minute: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 9, 15, hour, minute, 0).unwrap()
    }

    fn friday_at(hour: u32, minute: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 9, 18, hour, minute, 0).unwrap()
    }

    fn live_device_power_on_schedule(client_id: &str) -> ScheduleEntry {
        let mut sched = dpms_power_schedule("sched-a-on", client_id, "power_on");
        sched.day_of_week = 1 << 1;
        sched.start_time = "07:20".to_string();
        sched.end_time = "17:00".to_string();
        sched
    }

    fn live_device_sleep_schedule(client_id: &str) -> ScheduleEntry {
        let mut sched = dpms_power_schedule("sched-b-sleep", client_id, "display_sleep");
        sched.power_state = Some("sleep".to_string());
        sched.day_of_week = (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4);
        sched.start_time = "14:35".to_string();
        sched.end_time = "07:30".to_string();
        sched.end_action = "power_on".to_string();
        sched
    }

    async fn queued_power_state(db: &PostgresStore, client_id: &str) -> Option<String> {
        db.get_client_command(client_id)
            .await
            .expect("command")
            .and_then(|command| {
                let payload = command.2?;
                serde_json::from_str::<serde_json::Value>(&payload)
                    .ok()?
                    .get("state")?
                    .as_str()
                    .map(str::to_string)
            })
    }

    async fn ack_and_set_display(db: &PostgresStore, client_id: &str, enabled: bool) {
        db.clear_client_command(client_id).await.expect("ack");
        db.client_for_tests()
            .await
            .execute(
                "UPDATE client_displays SET enabled=$2 WHERE client_id=$1 AND display_index=0",
                &[&client_id, &enabled],
            )
            .await
            .expect("set display enabled");
    }

    #[test]
    fn overlapping_power_precedence_is_off_then_sleep_then_on() {
        assert_eq!(
            resolve_desired_power([DesiredPower::On, DesiredPower::Sleep, DesiredPower::Off]),
            Some(DesiredPower::Off)
        );
        assert_eq!(
            resolve_desired_power([DesiredPower::On, DesiredPower::Sleep]),
            Some(DesiredPower::Sleep)
        );
        assert_eq!(resolve_desired_power([DesiredPower::On]), Some(DesiredPower::On));
        assert_eq!(resolve_desired_power([]), None);
    }

    #[test]
    fn overnight_sleep_window_covers_the_next_morning_until_end() {
        let sleep = live_device_sleep_schedule("client");
        assert!(!sleep.is_active_at("07:20", 1), "Monday morning is before the sleep window");
        assert!(sleep.is_active_at("14:35", 1));
        assert!(sleep.is_active_at("17:00", 1));
        assert!(sleep.is_active_at("01:30", 2), "Tuesday 01:30 is Monday's overnight tail");
        assert!(sleep.is_active_at("07:30", 2), "overnight windows stay active through the end minute");
        assert!(!sleep.is_active_at("07:31", 2));
        assert!(sleep.is_active_at("07:30", 5), "Friday morning is Thursday's overnight tail");
        assert!(!sleep.is_active_at("07:31", 5));
        assert!(!sleep.is_active_at("15:00", 0), "Sunday is outside Mon-Thu");
    }

    #[tokio::test]
    async fn live_device_overlap_resolves_to_sleep_once_without_oscillation() {
        let db = fresh_db().await;
        insert_power_client(&db, "kiosk-54", Some(true)).await;
        db.create_schedule(&live_device_power_on_schedule("kiosk-54"))
            .await
            .expect("power_on schedule");
        db.create_schedule(&live_device_sleep_schedule("kiosk-54"))
            .await
            .expect("sleep schedule");

        tick(&db, monday_at(14, 35)).await.expect("overlap start");
        assert_eq!(queued_command_count(&db, "kiosk-54").await, 1);
        assert_eq!(queued_power_state(&db, "kiosk-54").await.as_deref(), Some("off"));
        ack_and_set_display(&db, "kiosk-54", false).await;

        for minute in [36, 40, 50] {
            tick(&db, monday_at(14, minute)).await.expect("repeat overlap tick");
            assert_eq!(
                queued_command_count(&db, "kiosk-54").await,
                0,
                "overlapping windows must not re-queue at 14:{minute}"
            );
        }
        tick(&db, monday_at(16, 59)).await.expect("late overlap");
        assert_eq!(queued_command_count(&db, "kiosk-54").await, 0);
        tick(&db, monday_at(17, 0)).await.expect("power_on inclusive end");
        assert_eq!(
            queued_command_count(&db, "kiosk-54").await,
            0,
            "17:00 is still inside the sleep window"
        );
    }

    #[tokio::test]
    async fn overlapping_power_off_beats_sleep_and_on() {
        let db = fresh_db().await;
        insert_power_client(&db, "precedence-client", Some(true)).await;
        let mut on = dpms_power_schedule("prec-on", "precedence-client", "power_on");
        on.start_time = "07:00".to_string();
        on.end_time = "18:00".to_string();
        let mut sleep = dpms_power_schedule("prec-sleep", "precedence-client", "display_sleep");
        sleep.power_state = Some("sleep".to_string());
        sleep.start_time = "12:00".to_string();
        sleep.end_time = "16:00".to_string();
        let mut off = dpms_power_schedule("prec-off", "precedence-client", "power_off");
        off.start_time = "13:00".to_string();
        off.end_time = "15:00".to_string();
        db.create_schedule(&on).await.expect("on");
        db.create_schedule(&sleep).await.expect("sleep");
        db.create_schedule(&off).await.expect("off");

        tick(&db, monday_at(13, 30)).await.expect("all three active");
        assert_eq!(queued_power_state(&db, "precedence-client").await.as_deref(), Some("off"));
        ack_and_set_display(&db, "precedence-client", false).await;
        tick(&db, monday_at(13, 31)).await.expect("repeat");
        assert_eq!(queued_command_count(&db, "precedence-client").await, 0);

        tick(&db, monday_at(15, 1)).await.expect("off window ended, sleep remains");
        assert_eq!(queued_command_count(&db, "precedence-client").await, 0);
        tick(&db, monday_at(16, 1)).await.expect("sleep ended, power_on remains");
        assert_eq!(queued_power_state(&db, "precedence-client").await.as_deref(), Some("on"));
    }

    #[tokio::test]
    async fn overnight_end_action_powers_on_only_after_sleep_window() {
        let db = fresh_db().await;
        insert_power_client(&db, "overnight-client", Some(true)).await;
        db.create_schedule(&live_device_power_on_schedule("overnight-client"))
            .await
            .expect("power_on");
        db.create_schedule(&live_device_sleep_schedule("overnight-client"))
            .await
            .expect("sleep");

        tick(&db, monday_at(7, 20)).await.expect("power_on start");
        assert_eq!(queued_command_count(&db, "overnight-client").await, 0);

        tick(&db, monday_at(14, 35)).await.expect("sleep starts");
        assert_eq!(queued_power_state(&db, "overnight-client").await.as_deref(), Some("off"));
        ack_and_set_display(&db, "overnight-client", false).await;

        tick(&db, monday_at(17, 0)).await.expect("power_on ends, sleep continues");
        assert_eq!(queued_command_count(&db, "overnight-client").await, 0);

        tick(&db, tuesday_at(1, 30)).await.expect("overnight tail");
        assert_eq!(queued_command_count(&db, "overnight-client").await, 0);

        tick(&db, tuesday_at(7, 30)).await.expect("inclusive sleep end");
        assert_eq!(queued_command_count(&db, "overnight-client").await, 0);

        tick(&db, tuesday_at(7, 31)).await.expect("end_action power_on");
        assert_eq!(queued_power_state(&db, "overnight-client").await.as_deref(), Some("on"));
        ack_and_set_display(&db, "overnight-client", true).await;
        tick(&db, tuesday_at(7, 32)).await.expect("no repeat wake");
        assert_eq!(queued_command_count(&db, "overnight-client").await, 0);

        tick(&db, friday_at(7, 31)).await.expect("Friday after Thursday overnight");
        // Display is already on from Tuesday; Friday 07:31 should stay idle.
        assert_eq!(queued_command_count(&db, "overnight-client").await, 0);
    }

    #[tokio::test]
    async fn end_action_does_not_power_on_while_another_sleep_window_is_active() {
        let db = fresh_db().await;
        insert_power_client(&db, "end-block-client", Some(false)).await;
        let mut short_sleep = dpms_power_schedule("short-sleep", "end-block-client", "display_sleep");
        short_sleep.power_state = Some("sleep".to_string());
        short_sleep.start_time = "14:00".to_string();
        short_sleep.end_time = "15:00".to_string();
        short_sleep.end_action = "power_on".to_string();
        let mut long_sleep = dpms_power_schedule("long-sleep", "end-block-client", "display_sleep");
        long_sleep.power_state = Some("sleep".to_string());
        long_sleep.start_time = "14:30".to_string();
        long_sleep.end_time = "16:00".to_string();
        db.create_schedule(&short_sleep).await.expect("short");
        db.create_schedule(&long_sleep).await.expect("long");

        tick(&db, monday_at(14, 45)).await.expect("both sleeping");
        assert_eq!(queued_command_count(&db, "end-block-client").await, 0);

        tick(&db, monday_at(15, 1)).await.expect("short window ended");
        assert_eq!(
            queued_command_count(&db, "end-block-client").await,
            0,
            "end_action power_on must wait until no sleep/off window remains"
        );
    }

    #[tokio::test]
    async fn power_schedules_on_different_displays_resolve_independently() {
        let db = fresh_db().await;
        insert_power_client(&db, "multi-display", Some(true)).await;
        db.client_for_tests()
            .await
            .execute(
                "INSERT INTO client_displays (client_id, display_index, connector, enabled, last_seen) VALUES ($1, 1, 'HDMI-A-1', true, '2026-09-14T00:00:00Z')",
                &[&"multi-display"],
            )
            .await
            .expect("second display");

        let mut sleep = dpms_power_schedule("disp0-sleep", "multi-display", "display_sleep");
        sleep.power_state = Some("sleep".to_string());
        sleep.display_index = Some(0);
        let mut on = dpms_power_schedule("disp1-on", "multi-display", "power_on");
        on.display_index = Some(1);
        db.create_schedule(&sleep).await.expect("sleep");
        db.create_schedule(&on).await.expect("on");

        tick(&db, monday_afternoon()).await.expect("first display");
        let first = db
            .get_client_command("multi-display")
            .await
            .expect("command")
            .expect("queued");
        assert!(first.2.as_deref().unwrap_or("").contains("\"display_index\":0"));
        assert!(first.2.as_deref().unwrap_or("").contains("\"state\":\"off\""));
        db.clear_client_command("multi-display").await.expect("ack");
        db.client_for_tests()
            .await
            .execute(
                "UPDATE client_displays SET enabled=false WHERE client_id=$1 AND display_index=0",
                &[&"multi-display"],
            )
            .await
            .expect("display 0 off");

        tick(&db, monday_afternoon()).await.expect("second display already on");
        assert_eq!(
            queued_command_count(&db, "multi-display").await,
            0,
            "display 1 is already on, and display 0 is already asleep"
        );
    }

    #[tokio::test]
    async fn all_displays_sleep_overrides_a_specific_display_power_on() {
        let db = fresh_db().await;
        insert_power_client(&db, "all-displays-client", Some(true)).await;
        db.client_for_tests()
            .await
            .execute(
                "INSERT INTO client_displays (client_id, display_index, connector, enabled, last_seen) VALUES ($1, 1, 'HDMI-A-1', true, '2026-09-14T00:00:00Z')",
                &[&"all-displays-client"],
            )
            .await
            .expect("second display");

        let mut on = dpms_power_schedule("specific-on", "all-displays-client", "power_on");
        on.display_index = Some(0);
        let mut sleep = dpms_power_schedule("all-sleep", "all-displays-client", "display_sleep");
        sleep.power_state = Some("sleep".to_string());
        sleep.display_index = Some(-1);
        db.create_schedule(&on).await.expect("on");
        db.create_schedule(&sleep).await.expect("all sleep");

        tick(&db, monday_afternoon()).await.expect("resolve overlap");
        let first = db
            .get_client_command("all-displays-client")
            .await
            .expect("command")
            .expect("queued");
        let payload = first.2.unwrap_or_default();
        assert!(payload.contains("\"state\":\"off\""), "{payload}");
        db.clear_client_command("all-displays-client").await.expect("ack");
        let index: i32 = serde_json::from_str::<serde_json::Value>(&payload)
            .ok()
            .and_then(|value| value.get("display_index")?.as_i64())
            .unwrap_or(0) as i32;
        db.client_for_tests()
            .await
            .execute(
                "UPDATE client_displays SET enabled=false WHERE client_id=$1 AND display_index=$2",
                &[&"all-displays-client", &index],
            )
            .await
            .expect("mark slept display off");

        tick(&db, monday_afternoon()).await.expect("remaining display");
        let second = db
            .get_client_command("all-displays-client")
            .await
            .expect("command")
            .expect("queued remaining display");
        assert!(second.2.as_deref().unwrap_or("").contains("\"state\":\"off\""));
    }
}
