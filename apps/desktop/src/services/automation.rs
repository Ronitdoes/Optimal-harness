use super::connection::Host;
use anyhow::{Context, Result, bail, ensure};
use optimal_runtime::{
    protocol::desktop::Request,
    service,
    storage::sqlite::{Event as JournalEvent, backup_database},
};
use optimal_runtime::{
    protocol::desktop::{SessionKey, Start},
    service::Endpoint,
};
use ring::hmac;
use serde::Deserialize;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Schedule {
    Manual,
    Interval { minutes: u32 },
    Daily { hour: u8, minute: u8 },
    Weekdays { hour: u8, minute: u8 },
    Weekly { weekday: u8, hour: u8, minute: u8 },
    Idle,
}

impl Schedule {
    pub(crate) fn is_scheduled(self) -> bool {
        !matches!(self, Self::Manual)
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Manual => "Manual".into(),
            Self::Interval { minutes } => format!("Every {minutes} min"),
            Self::Daily { hour, minute } => format!("Daily at {hour:02}:{minute:02}"),
            Self::Weekdays { hour, minute } => {
                format!("Every weekday at {hour:02}:{minute:02}")
            }
            Self::Weekly {
                weekday,
                hour,
                minute,
            } => format!(
                "Weekly on {} at {hour:02}:{minute:02}",
                weekday_short(weekday)
            ),
            Self::Idle => "Runs when idle".into(),
        }
    }

    pub(crate) fn validate(self) -> Result<()> {
        match self {
            Self::Manual | Self::Idle => Ok(()),
            Self::Interval { minutes } => {
                ensure!(
                    (1..=525_600).contains(&minutes),
                    "Enter an interval between 1 and 525,600 minutes."
                );
                Ok(())
            }
            Self::Daily { hour, minute } | Self::Weekdays { hour, minute } => {
                ensure!(
                    hour < 24 && minute < 60,
                    "Enter a valid time between 00:00 and 23:59."
                );
                Ok(())
            }
            Self::Weekly {
                weekday,
                hour,
                minute,
            } => {
                ensure!(weekday < 7, "Choose a valid day of the week.");
                ensure!(
                    hour < 24 && minute < 60,
                    "Enter a valid time between 00:00 and 23:59."
                );
                Ok(())
            }
        }
    }

    pub(crate) fn next_after(self, after_unix: u64) -> u64 {
        match self {
            Self::Manual | Self::Idle => 0,
            Self::Interval { minutes } => after_unix + u64::from(minutes.max(1)) * 60,
            Self::Daily { .. } | Self::Weekdays { .. } | Self::Weekly { .. } => {
                next_calendar_occurrence(self, after_unix, local_to_utc_secs, utc_to_local_parts)
                    .unwrap_or(after_unix + 86_400)
            }
        }
    }

    fn legacy_minutes(self) -> u32 {
        match self {
            Self::Interval { minutes } => minutes,
            _ => 0,
        }
    }
}

pub(crate) fn weekday_short(weekday: u8) -> &'static str {
    match weekday {
        0 => "Mon",
        1 => "Tue",
        2 => "Wed",
        3 => "Thu",
        4 => "Fri",
        5 => "Sat",
        _ => "Sun",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LocalParts {
    year: i32,
    month: u8,
    day: u8,
    weekday: u8,
    hour: u8,
    minute: u8,
}

fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    ((y + i64::from(m <= 2)) as i32, m as u8, d as u8)
}

fn weekday_from_days(days_since_epoch: i64) -> u8 {
    ((days_since_epoch + 3).rem_euclid(7)) as u8
}

#[cfg(windows)]
fn utc_to_local_parts(unix_secs: u64) -> LocalParts {
    use windows_sys::Win32::{
        Foundation::SYSTEMTIME, System::Time::SystemTimeToTzSpecificLocalTime,
    };
    let days = (unix_secs / 86_400) as i64;
    let sod = unix_secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let utc = SYSTEMTIME {
        wYear: year as u16,
        wMonth: u16::from(month),
        wDayOfWeek: ((weekday_from_days(days) + 1) % 7) as u16,
        wDay: u16::from(day),
        wHour: (sod / 3600) as u16,
        wMinute: ((sod % 3600) / 60) as u16,
        wSecond: (sod % 60) as u16,
        wMilliseconds: 0,
    };
    let mut local = SYSTEMTIME::default();
    let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) };
    let target = if ok != 0 { local } else { utc };
    let local_days = days_from_civil(
        i32::from(target.wYear),
        target.wMonth as u8,
        target.wDay as u8,
    );
    LocalParts {
        year: i32::from(target.wYear),
        month: target.wMonth as u8,
        day: target.wDay as u8,
        weekday: weekday_from_days(local_days),
        hour: target.wHour as u8,
        minute: target.wMinute as u8,
    }
}

#[cfg(windows)]
fn local_to_utc_secs(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> Option<u64> {
    use windows_sys::Win32::{
        Foundation::SYSTEMTIME, System::Time::TzSpecificLocalTimeToSystemTime,
    };
    let days = days_from_civil(year, month, day);
    let local = SYSTEMTIME {
        wYear: year as u16,
        wMonth: u16::from(month),
        wDayOfWeek: ((weekday_from_days(days) + 1) % 7) as u16,
        wDay: u16::from(day),
        wHour: u16::from(hour),
        wMinute: u16::from(minute),
        wSecond: 0,
        wMilliseconds: 0,
    };
    let mut utc = SYSTEMTIME::default();
    let ok = unsafe { TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local, &mut utc) };
    if ok == 0 {
        return None;
    }
    let utc_days = days_from_civil(i32::from(utc.wYear), utc.wMonth as u8, utc.wDay as u8);
    let secs = utc_days * 86_400
        + i64::from(utc.wHour) * 3600
        + i64::from(utc.wMinute) * 60
        + i64::from(utc.wSecond);
    u64::try_from(secs).ok()
}

#[cfg(unix)]
fn utc_to_local_parts(unix_secs: u64) -> LocalParts {
    let raw = unix_secs.min(i64::MAX as u64) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&raw, &mut tm);
    }
    let weekday = ((tm.tm_wday + 6) % 7) as u8;
    LocalParts {
        year: tm.tm_year + 1900,
        month: (tm.tm_mon + 1) as u8,
        day: tm.tm_mday as u8,
        weekday,
        hour: tm.tm_hour as u8,
        minute: tm.tm_min as u8,
    }
}

#[cfg(unix)]
fn local_to_utc_secs(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> Option<u64> {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year - 1900;
    tm.tm_mon = i32::from(month) - 1;
    tm.tm_mday = i32::from(day);
    tm.tm_hour = i32::from(hour);
    tm.tm_min = i32::from(minute);
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    let value = unsafe { libc::mktime(&mut tm) };
    if value < 0 {
        return None;
    }
    u64::try_from(value).ok()
}

fn next_calendar_occurrence(
    schedule: Schedule,
    after_unix: u64,
    to_utc: impl Fn(i32, u8, u8, u8, u8) -> Option<u64>,
    to_local: impl Fn(u64) -> LocalParts,
) -> Option<u64> {
    let local_now = to_local(after_unix);
    let base_day = days_from_civil(local_now.year, local_now.month, local_now.day);
    for offset in 0..=8 {
        let day_index = base_day + offset;
        let weekday = weekday_from_days(day_index);
        let (target_hour, target_minute) = match schedule {
            Schedule::Daily { hour, minute } => (hour, minute),
            Schedule::Weekdays { hour, minute } => {
                if weekday >= 5 {
                    continue;
                }
                (hour, minute)
            }
            Schedule::Weekly {
                weekday: wanted,
                hour,
                minute,
            } => {
                if weekday != wanted {
                    continue;
                }
                (hour, minute)
            }
            _ => return None,
        };
        let (year, month, day) = civil_from_days(day_index);
        if let Some(candidate) = to_utc(year, month, day, target_hour, target_minute)
            && candidate > after_unix
        {
            return Some(candidate);
        }
    }
    None
}

pub(crate) fn format_timestamp(unix_secs: u64) -> String {
    let current = utc_to_local_parts(now());
    let target = utc_to_local_parts(unix_secs);
    if current.year == target.year && current.month == target.month && current.day == target.day {
        format!("Today {:02}:{:02}", target.hour, target.minute)
    } else {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            target.year, target.month, target.day, target.hour, target.minute
        )
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Workflow {
    pub name: String,
    pub key: SessionKey,
    pub prompt: String,
    pub minutes: u32,
    pub next: u64,
    pub status: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub schedule: Option<Schedule>,
    #[serde(default)]
    pub template_id: Option<String>,
    #[serde(default)]
    pub last_run: Option<u64>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Workflow {
    pub fn new(name: String, key: SessionKey, prompt: String, minutes: u32) -> Result<Self> {
        ensure!(
            !name.trim().is_empty() && !prompt.trim().is_empty(),
            "Enter a workflow name and prompt."
        );
        ensure!(
            name.len() <= 120 && prompt.len() <= 96000,
            "Workflow name or prompt is too long."
        );
        Ok(Self {
            name,
            key,
            prompt,
            minutes,
            next: if minutes == 0 {
                0
            } else {
                now() + u64::from(minutes) * 60
            },
            status: "Ready".into(),
            enabled: true,
            schedule: None,
            template_id: None,
            last_run: None,
        })
    }

    pub(crate) fn with_schedule(
        name: String,
        key: SessionKey,
        prompt: String,
        schedule: Schedule,
        template_id: Option<String>,
    ) -> Result<Self> {
        ensure!(
            !name.trim().is_empty() && !prompt.trim().is_empty(),
            "Enter a task name and prompt."
        );
        ensure!(
            name.len() <= 120 && prompt.len() <= 96000,
            "Task name or prompt is too long."
        );
        schedule.validate()?;
        let next = schedule.next_after(now());
        Ok(Self {
            name: name.trim().to_owned(),
            key,
            prompt,
            minutes: schedule.legacy_minutes(),
            next,
            status: match schedule {
                Schedule::Idle => "Waiting for idle time".into(),
                Schedule::Manual => "Ready".into(),
                _ => "Scheduled".into(),
            },
            enabled: true,
            schedule: Some(schedule),
            template_id,
            last_run: None,
        })
    }

    pub(crate) fn effective_schedule(&self) -> Schedule {
        self.schedule.unwrap_or(if self.minutes == 0 {
            Schedule::Manual
        } else {
            Schedule::Interval {
                minutes: self.minutes,
            }
        })
    }

    pub(crate) fn is_scheduled(&self) -> bool {
        self.effective_schedule().is_scheduled()
    }

    pub(crate) fn schedule_label(&self) -> String {
        self.effective_schedule().label()
    }

    fn request(&self) -> Request {
        Request::Start {
            key: self.key.clone(),
            input: Start::Prompt {
                text: self.prompt.clone(),
            },
        }
    }
}

pub(crate) struct Automation {
    file: PathBuf,
    decision_log_path: PathBuf,
    decision_log: Arc<Mutex<Option<fs::File>>>,
    jobs: Mutex<Vec<Workflow>>,
    api: Mutex<Option<CancellationToken>>,
    working: AtomicUsize,
}

impl Automation {
    pub fn load(dir: &Path) -> Result<Self> {
        let file = dir.join("workflows.json");
        let jobs = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            file,
            decision_log_path: dir.join("automation-decisions.jsonl"),
            decision_log: Arc::default(),
            jobs: Mutex::new(jobs),
            api: Mutex::default(),
            working: AtomicUsize::new(0),
        })
    }
}

impl Automation {
    pub fn workflows(&self) -> Vec<Workflow> {
        self.jobs.lock().unwrap().clone()
    }
    pub fn enabled(&self) -> bool {
        self.api
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|token| !token.is_cancelled())
    }
    pub fn busy(&self) -> bool {
        self.enabled()
            || self.working.load(Ordering::Acquire) > 0
            || self
                .jobs
                .lock()
                .unwrap()
                .iter()
                .any(|j| j.enabled && j.is_scheduled())
    }
    fn change<T>(&self, f: impl FnOnce(&mut Vec<Workflow>) -> T) -> Result<T> {
        let mut jobs = self.jobs.lock().unwrap();
        let mut updated = jobs.clone();
        let value = f(&mut updated);
        let mut file = tempfile::NamedTempFile::new_in(self.file.parent().unwrap())?;
        serde_json::to_writer(&mut file, &updated)?;
        file.as_file().sync_all()?;
        file.persist(&self.file)?;
        *jobs = updated;
        Ok(value)
    }
    pub fn save(&self, job: Workflow) -> Result<()> {
        self.change(|jobs| {
            jobs.retain(|j| j.name != job.name);
            jobs.push(job);
        })
    }
    pub fn set_enabled(&self, name: &str, enabled: bool) -> Result<()> {
        let time = now();
        self.change(|jobs| {
            if let Some(job) = jobs.iter_mut().find(|j| j.name == name) {
                job.enabled = enabled;
                if enabled {
                    let schedule = job.effective_schedule();
                    job.next = schedule.next_after(time);
                    job.status = match schedule {
                        Schedule::Idle => "Waiting for idle time".into(),
                        Schedule::Manual => "Ready".into(),
                        _ => "Scheduled".into(),
                    };
                } else {
                    job.status = "Paused".into();
                }
            }
        })
    }
    pub fn remove(&self, name: &str) -> Result<()> {
        self.change(|jobs| jobs.retain(|j| j.name != name))
    }
    pub fn start(host: &Arc<Host>) {
        let weak = Arc::downgrade(host);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let Some(host) = weak.upgrade() else { break };
                let (busy, _) = host.service.desktop_activity();
                host.keep_awake.set_active(busy);
                let time = now();
                let has_due = host.automation.jobs.lock().unwrap().iter().any(|j| {
                    j.enabled
                        && match j.effective_schedule() {
                            Schedule::Manual => false,
                            Schedule::Idle => !busy,
                            _ => j.next <= time,
                        }
                });
                if !has_due {
                    continue;
                }
                let Ok(batch) = host.automation.change(|jobs| {
                    let mut batch = Vec::new();
                    let mut took_idle = false;
                    for j in jobs.iter_mut() {
                        if !j.enabled {
                            continue;
                        }
                        match j.effective_schedule() {
                            Schedule::Manual => {}
                            Schedule::Idle => {
                                if !busy && !took_idle {
                                    took_idle = true;
                                    j.enabled = false;
                                    j.next = 0;
                                    j.last_run = Some(time);
                                    j.status = format!("Started {}", format_timestamp(time));
                                    batch.push(j.clone());
                                }
                            }
                            schedule => {
                                if j.next <= time {
                                    j.next = schedule.next_after(time);
                                    j.last_run = Some(time);
                                    batch.push(j.clone());
                                }
                            }
                        }
                    }
                    batch
                }) else {
                    continue;
                };
                for j in batch {
                    let status = match host.exchange(j.request()).await {
                        Ok(_) => format!("Started {}", format_timestamp(time)),
                        Err(e) => e.to_string(),
                    };
                    let _ = host.automation.change(|jobs| {
                        if let Some(job) = jobs
                            .iter_mut()
                            .find(|s| s.name == j.name && s.next == j.next)
                        {
                            job.status = status;
                        }
                    });
                }
            }
        });
    }
    pub fn disable(&self) {
        if let Some(cancel) = self.api.lock().unwrap().take() {
            cancel.cancel();
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Value(Value),
    Replay(Vec<JournalEvent<Box<serde_json::value::RawValue>>>),
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Envelope {
    Result(Reply),
    Error(String),
}

impl Host {
    async fn exchange(&self, req: Request) -> Result<Value> {
        let reply = service::exchange(&mut self.service.local_client(), req).await?;
        Ok(serde_json::to_value(reply)?)
    }

    pub async fn execute(&self, body: Value, script: Option<&str>) -> Result<Value> {
        match self.dispatch(body, script).await? {
            Reply::Value(value) => Ok(value),
            Reply::Replay(events) => Ok(serde_json::to_value(events)?),
        }
    }

    async fn encoded_reply(&self, body: Value, id: &str) -> serde_json::Result<Vec<u8>> {
        let envelope = match self.dispatch(body, Some(id)).await {
            Ok(reply) => Envelope::Result(reply),
            Err(error) => Envelope::Error(error.to_string()),
        };
        serde_json::to_vec(&envelope)
    }

    async fn dispatch(&self, body: Value, script: Option<&str>) -> Result<Reply> {
        self.automation.working.fetch_add(1, Ordering::AcqRel);
        struct Guard<'a>(&'a AtomicUsize);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _guard = Guard(&self.automation.working);
        let parse_optional_i64 = |body: &Value, field: &str, default: i64| -> Result<i64> {
            match body.get(field) {
                None | Some(Value::Null) => Ok(default),
                Some(value) => value
                    .as_i64()
                    .with_context(|| format!("{field} must be an integer")),
            }
        };
        if body["type"] == "replay" {
            let session = body["session"].as_str().context("Missing session")?;
            let after = parse_optional_i64(&body, "after", 0)?;
            anyhow::ensure!(after >= 0, "the replay cursor must be nonnegative");
            return Ok(Reply::Replay(
                self.database.replay_raw(session, after).await?,
            ));
        }
        self.execute_value(body, script).await.map(Reply::Value)
    }

    async fn execute_value(&self, body: Value, script: Option<&str>) -> Result<Value> {
        let field = |key: &str| body[key].as_str().with_context(|| format!("Missing {key}"));
        let parse_optional_u64 = |body: &Value, field: &str, default: u64| -> Result<u64> {
            match body.get(field) {
                None | Some(Value::Null) => Ok(default),
                Some(value) => value
                    .as_u64()
                    .with_context(|| format!("{field} must be a nonnegative integer")),
            }
        };
        match field("type")? {
            #[cfg(feature = "bench")]
            "profile" => Ok(optimal_core::perf::snapshot()),
            "workflows" => Ok(serde_json::to_value(self.automation.workflows())?),
            "run_workflow" => {
                let name = field("name")?;
                let job = self
                    .automation
                    .workflows()
                    .into_iter()
                    .find(|j| j.name == name)
                    .context("Unknown workflow")?;
                self.exchange(job.request()).await
            }
            "providers" => Ok(serde_json::to_value(optimal_providers::list())?),
            "pending" => Ok(serde_json::to_value(self.database.pending().await?)?),
            "wait_run" => {
                let key = serde_json::from_value(body["key"].clone())?;
                let ms = parse_optional_u64(&body, "timeout_ms", 5000)?.min(5000);
                Ok(serde_json::to_value(
                    self.service
                        .wait_run(&key, Duration::from_millis(ms))
                        .await?,
                )?)
            }
            "backup" if script.is_none() => {
                backup_database(
                    self.directory.join("sessions.sqlite"),
                    field("destination")?,
                )
                .await?;
                Ok(json!({"backup":field("destination")?}))
            }
            "recover" if script.is_none() => {
                ensure!(
                    !self.service.desktop_activity().0,
                    "Finish active work before recovery."
                );
                self.database.recover().await?;
                Ok(json!("Session recovery complete"))
            }
            "clear_credential" if script.is_none() => {
                optimal_providers::credentials::clear_provider(field("provider")?)?;
                Ok(json!("Credential removed"))
            }
            "demo" => {
                let answer = crate::probes::demo::demo(
                    &mut optimal_core::session::MemorySessionStore::default(),
                )
                .await?;
                Ok(json!(answer))
            }
            "diagnostics" if script.is_none() => {
                let scratch = tempfile::tempdir()?;
                crate::probes::files::run(scratch.path())?;
                #[cfg(unix)]
                crate::probes::files::check_replacement(scratch.path()).await?;
                crate::probes::sqlite::run(scratch.path()).await?;
                tokio::time::timeout(Duration::from_secs(5), crate::probes::http::run()).await??;
                Ok(json!("File, SQLite, event and HTTP checks passed"))
            }
            _ => {
                let request: Request = serde_json::from_value(body)?;
                match &request {
                    Request::Start {
                        input: Start::Browser { .. },
                        ..
                    }
                    | Request::ResolveAutomation { .. } => {
                        bail!("Use the desktop controls for this action.")
                    }
                    Request::Shutdown
                    | Request::Handshake
                    | Request::Subscribe { .. }
                    | Request::SubscribeWindow { .. } => {
                        bail!("Use the desktop controls or replay for this action.")
                    }
                    #[cfg(feature = "bench")]
                    Request::Configure { configuration, .. }
                        if self.instance.starts_with("bench-")
                            && std::env::args().nth(1).as_deref() == Some("--automation-smoke")
                            && configuration.provider == "bench"
                            && !configuration.allow_shell
                            && !configuration.full_control => {}
                    Request::Configure { .. } | Request::DeleteSession { .. }
                        if script.is_some() =>
                    {
                        bail!("Manage sessions and permissions in Optimal.")
                    }
                    Request::Resolve { id, decision } => {
                        let entry = json!({"time":now(),"actor":script.unwrap_or("desktop"),"approval":id,"requested":decision});
                        let mut line = serde_json::to_vec(&entry)?;
                        line.push(b'\n');
                        let log_slot = self.automation.decision_log.clone();
                        let log_path = self.automation.decision_log_path.clone();
                        tokio::task::spawn_blocking(move || -> Result<()> {
                            let mut guard = log_slot.lock().unwrap();
                            if guard.is_none() {
                                let file = fs::OpenOptions::new()
                                    .append(true)
                                    .create(true)
                                    .open(&log_path)?;
                                *guard = Some(file);
                            }
                            let file = guard.as_mut().expect("opened decision log");
                            file.write_all(&line)?;
                            file.flush()?;
                            Ok(())
                        })
                        .await??;
                    }
                    _ => {}
                }
                self.exchange(match request {
                    Request::Resolve { id, decision } => {
                        Request::ResolveAutomation { id, decision }
                    }
                    other => other,
                })
                .await
            }
        }
    }

    pub fn enable(self: &Arc<Self>) -> Result<String> {
        let mut api = self.automation.api.lock().unwrap();
        ensure!(
            !api.as_ref().is_some_and(|t| !t.is_cancelled()),
            "Disable the current key first."
        );
        let name = format!("api-{}", self.instance);
        let mut listener = Endpoint::for_user(&name)?.bind()?;
        let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *bytes).map_err(|_| anyhow::anyhow!("Random key unavailable"))?;
        let key = Arc::new(hmac::Key::new(hmac::HMAC_SHA256, &*bytes));
        let id = Arc::new(format!(
            "{:02x?}",
            &ring::digest::digest(&ring::digest::SHA256, &*bytes).as_ref()[..8]
        ));
        let cancel = CancellationToken::new();
        *api = Some(cancel.clone());
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let limit = Arc::new(tokio::sync::Semaphore::new(16));
            loop {
                let peer =
                    tokio::select! {_ = cancel.cancelled()=>break, peer=listener.accept()=>peer};
                let Ok(mut pipe) = peer else {
                    cancel.cancel();
                    break;
                };
                let Ok(permit) = limit.clone().try_acquire_owned() else {
                    continue;
                };
                let Some(host) = weak.upgrade() else { break };
                let (key, id, cancel) = (key.clone(), id.clone(), cancel.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    let start = tokio::select! {
                        _=cancel.cancelled()=>return,
                        start=tokio::time::timeout(Duration::from_secs(5),authenticate(&mut pipe,&key))=>start,
                    };
                    let Ok(Ok((challenge, persistent, first_body))) = start else {
                        return;
                    };
                    if cancel.is_cancelled() {
                        return;
                    }
                    if !persistent {
                        let Ok(encoded) = host.encoded_reply(first_body, &id).await else {
                            return;
                        };
                        let _ = tokio::time::timeout(Duration::from_secs(10), async {
                            pipe.write_all(&encoded).await?;
                            pipe.write_all(b"\n").await?;
                            pipe.flush().await
                        })
                        .await;
                        return;
                    }
                    let mut next_body = Some(first_body);
                    let mut seq = 1u64;
                    loop {
                        let body = match next_body.take() {
                            Some(body) => body,
                            None => {
                                let frame = tokio::select! {
                                    _=cancel.cancelled()=>return,
                                    frame=tokio::time::timeout(Duration::from_secs(60),read_persistent(&mut pipe,&key,&challenge,seq))=>frame,
                                };
                                seq = seq.saturating_add(1);
                                match frame {
                                    Ok(Ok(Some(body))) => body,
                                    _ => return,
                                }
                            }
                        };
                        if cancel.is_cancelled() {
                            return;
                        }
                        let Ok(encoded) = host.encoded_reply(body, &id).await else {
                            return;
                        };
                        let written = tokio::time::timeout(Duration::from_secs(10), async {
                            let len = u32::try_from(encoded.len()).context("Response too large")?;
                            pipe.write_u32(len).await?;
                            pipe.write_all(&encoded).await?;
                            pipe.flush().await?;
                            Ok::<_, anyhow::Error>(())
                        })
                        .await;
                        if !matches!(written, Ok(Ok(()))) {
                            return;
                        }
                    }
                });
            }
        });
        Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }
}

const PERSISTENT_FLAG: u32 = 1 << 31;

async fn authenticate(
    pipe: &mut (impl AsyncReadExt + AsyncWriteExt + Unpin),
    key: &hmac::Key,
) -> Result<([u8; 32], bool, Value)> {
    let mut challenge = [0u8; 32];
    getrandom::fill(&mut challenge).map_err(|_| anyhow::anyhow!("Challenge unavailable"))?;
    pipe.write_all(&challenge).await?;
    pipe.flush().await?;
    let header = pipe.read_u32().await?;
    let persistent = (header & PERSISTENT_FLAG) != 0;
    let len = (header & !PERSISTENT_FLAG) as usize;
    ensure!((1..=1024 * 1024).contains(&len), "Invalid packet size");
    let mut signature = [0u8; 32];
    pipe.read_exact(&mut signature).await?;
    let mut signed = Vec::with_capacity(32 + usize::from(persistent) * 8 + len);
    signed.extend_from_slice(&challenge);
    if persistent {
        signed.extend_from_slice(&0u64.to_be_bytes());
    }
    let body_start = signed.len();
    signed.resize(body_start + len, 0);
    pipe.read_exact(&mut signed[body_start..]).await?;
    hmac::verify(key, &signed, &signature).map_err(|_| anyhow::anyhow!("Invalid signature"))?;
    Ok((
        challenge,
        persistent,
        serde_json::from_slice(&signed[body_start..])?,
    ))
}

async fn read_persistent(
    pipe: &mut (impl AsyncReadExt + Unpin),
    key: &hmac::Key,
    challenge: &[u8; 32],
    seq: u64,
) -> Result<Option<Value>> {
    let header = match pipe.read_u32().await {
        Ok(header) => header,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(header & PERSISTENT_FLAG == 0, "Invalid persistent frame");
    let len = header as usize;
    ensure!((1..=1024 * 1024).contains(&len), "Invalid packet size");
    let mut signature = [0u8; 32];
    pipe.read_exact(&mut signature).await?;
    let mut signed = Vec::with_capacity(40 + len);
    signed.extend_from_slice(challenge);
    signed.extend_from_slice(&seq.to_be_bytes());
    signed.resize(40 + len, 0);
    pipe.read_exact(&mut signed[40..]).await?;
    hmac::verify(key, &signed, &signature).map_err(|_| anyhow::anyhow!("Invalid signature"))?;
    Ok(Some(serde_json::from_slice(&signed[40..])?))
}

#[cfg(feature = "bench")]
pub async fn benchmark() -> Result<()> {
    use super::connection::Connection;
    if std::env::var_os("OPTIMAL_PROFILE").is_some() {
        optimal_core::perf::enable();
    }
    let name = format!("bench-{}", std::process::id());
    let dir = tempfile::tempdir()?;
    let host = Connection::new(name.clone(), Some(dir.path().join("profile")), false)
        .await?
        .0;
    let key = host.enable()?;
    let pipe = Endpoint::for_user(&format!("api-{name}"))?;
    println!(
        "{}",
        json!({"pipe":pipe.pipe_name(),"key":key,"wait_run":true,"persistent":true})
    );
    std::io::stdout().flush()?;
    tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new())).await??;
    host.automation.disable();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::connection::Connection;
    use super::*;

    #[tokio::test]
    async fn offline_chat_without_workspace_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Connection::new("offline".into(), Some(dir.path().join("profile")), true);
        let host = open().await.unwrap().0;
        let config = json!({"type":"configure","session":"preview","configuration":{
            "workspace":"","model":"optimal/demo","allow_write":false,
            "allow_shell":false,"protected":[]
        }});
        #[cfg(unix)]
        {
            let mut unsupported = config.clone();
            unsupported["configuration"]["workspace"] = json!(dir.path());
            unsupported["configuration"]["allow_shell"] = json!(true);
            assert!(host.execute(unsupported, None).await.is_err());
        }
        host.execute(config, None).await.unwrap();
        let key = json!({"session":"preview","branch":"main"});
        host.execute(
            json!({"type":"start","key":key,
            "input":{"mode":"prompt","text":"Check the service connection."}}),
            None,
        )
        .await
        .unwrap();
        let status = host
            .execute(json!({"type":"wait_run","key":key}), None)
            .await
            .unwrap();
        assert_eq!(status["active"], false);
        assert_eq!(status["pending"], json!([]));
        let query = json!({"type":"replay","session":"preview"});
        let events = host.execute(query.clone(), None).await.unwrap();
        assert!(events.to_string().contains("The service is connected."));
        drop(host);
        let reopened = open().await.unwrap().0;
        assert_eq!(reopened.execute(query, None).await.unwrap(), events);
        let backup = dir.path().join("backup.sqlite");
        reopened
            .execute(json!({"type":"backup","destination":backup}), None)
            .await
            .unwrap();
        let copy = optimal_runtime::storage::sqlite::Database::open_existing(&backup)
            .await
            .unwrap();
        assert!(!copy.replay("preview", 0).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn authenticated_request_and_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let name = format!("auth-{}", std::process::id());
        let host = Connection::new(name.clone(), Some(dir.path().join("profile")), true)
            .await
            .unwrap()
            .0;
        assert!(!host.automation.busy());
        let key = host.enable().unwrap();
        let endpoint = Endpoint::for_user(&format!("api-{name}")).unwrap();
        let bytes: Vec<_> = (0..64)
            .step_by(2)
            .map(|i| u8::from_str_radix(&key[i..i + 2], 16).unwrap())
            .collect();
        for valid in [true, false] {
            let mut client = endpoint.connect().await.unwrap();
            let mut nonce = [0; 32];
            client.read_exact(&mut nonce).await.unwrap();
            let body = br#"{"type":"list"}"#;
            let mut data = nonce.to_vec();
            data.extend_from_slice(body);
            let key = hmac::Key::new(hmac::HMAC_SHA256, if valid { &bytes } else { &[0; 32] });
            client.write_u32(body.len() as u32).await.unwrap();
            client
                .write_all(hmac::sign(&key, &data).as_ref())
                .await
                .unwrap();
            client.write_all(body).await.unwrap();
            let mut answer = String::new();
            let _ =
                tokio::time::timeout(Duration::from_secs(3), client.read_to_string(&mut answer))
                    .await
                    .unwrap();
            if valid {
                assert!(answer.contains("sessions"), "{answer}");
            } else {
                assert!(answer.is_empty());
            }
        }
        assert!(host.automation.busy());
        host.automation.disable();
        assert!(!host.automation.enabled());
    }

    #[tokio::test]
    async fn persistent_pipe_reuses_connection_and_rejects_replayed_sequence() {
        let dir = tempfile::tempdir().unwrap();
        let name = format!("persist-{}", std::process::id());
        let host = Connection::new(name.clone(), Some(dir.path().join("profile")), true)
            .await
            .unwrap()
            .0;
        let key_hex = host.enable().unwrap();
        let endpoint = Endpoint::for_user(&format!("api-{name}")).unwrap();
        let key_bytes: Vec<_> = (0..64)
            .step_by(2)
            .map(|i| u8::from_str_radix(&key_hex[i..i + 2], 16).unwrap())
            .collect();
        let key = hmac::Key::new(hmac::HMAC_SHA256, &key_bytes);

        let mut client = endpoint.connect().await.unwrap();
        let mut nonce = [0u8; 32];
        client.read_exact(&mut nonce).await.unwrap();

        let body = br#"{"type":"list"}"#;
        let send_seq = |seq: u64, first: bool| {
            let mut signed = Vec::with_capacity(40 + body.len());
            signed.extend_from_slice(&nonce);
            signed.extend_from_slice(&seq.to_be_bytes());
            signed.extend_from_slice(body);
            let sig = hmac::sign(&key, &signed);
            let header = if first {
                PERSISTENT_FLAG | body.len() as u32
            } else {
                body.len() as u32
            };
            (header, sig)
        };

        for (seq, first) in [(0, true), (1, false)] {
            let (header, sig) = send_seq(seq, first);
            client.write_u32(header).await.unwrap();
            client.write_all(sig.as_ref()).await.unwrap();
            client.write_all(body).await.unwrap();
            client.flush().await.unwrap();
            let resp_len = client.read_u32().await.unwrap() as usize;
            let mut resp = vec![0u8; resp_len];
            client.read_exact(&mut resp).await.unwrap();
            assert!(String::from_utf8_lossy(&resp).contains("sessions"));
        }

        let (header, sig) = send_seq(1, false);
        client.write_u32(header).await.unwrap();
        client.write_all(sig.as_ref()).await.unwrap();
        client.write_all(body).await.unwrap();
        client.flush().await.unwrap();
        let mut trailing = [0u8; 1];
        let closed = tokio::time::timeout(Duration::from_secs(3), client.read(&mut trailing))
            .await
            .unwrap();
        assert!(matches!(closed, Ok(0) | Err(_)), "{closed:?}");
        host.automation.disable();
    }

    #[tokio::test]
    async fn wait_run_observes_manual_approval_and_completion() {
        let dir = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let host = Connection::new("wait-test".into(), Some(dir.path().join("profile")), true)
            .await
            .unwrap()
            .0;
        let key = json!({"session":"wait","branch":"main"});
        let wait = json!({"type":"wait_run","key":key});
        assert!(host.execute(wait.clone(), None).await.is_err());
        let config = json!({"type":"configure","session":"wait","configuration":{
            "workspace":repo.path(),"model":"optimal/demo","allow_write":true,
            "allow_shell":false,"protected":[]
        }});
        host.execute(config, None).await.unwrap();
        host.execute(
            json!({"type":"start","key":key,
            "input":{"mode":"prompt","text":"Write the demo file"}}),
            None,
        )
        .await
        .unwrap();
        let status = host.execute(wait.clone(), Some("test")).await.unwrap();
        assert_eq!(status["active"], true);
        assert_eq!(status["pending"].as_array().unwrap().len(), 1);
        assert!(!repo.path().join("optimal-demo.txt").exists());
        let id = &status["pending"][0]["id"];
        host.execute(
            json!({"type":"resolve","id":id,"decision":"allow"}),
            Some("test"),
        )
        .await
        .unwrap();
        let status = host.execute(wait.clone(), Some("test")).await.unwrap();
        assert_eq!(status["active"], false);
        assert_eq!(status["pending"], json!([]));
        assert!(repo.path().join("optimal-demo.txt").is_file());
        assert_eq!(host.execute(wait, None).await.unwrap(), status);

        let events = host.database.replay("wait", 0).await.unwrap();
        assert!(!events.is_empty());
        for after in [0, events[0].sequence, events.last().unwrap().sequence] {
            let body = json!({"type":"replay","session":"wait","after":after});
            let expected =
                serde_json::to_value(host.database.replay("wait", after).await.unwrap()).unwrap();
            let encoded = host.encoded_reply(body.clone(), "test").await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&encoded).unwrap(),
                json!({"result":expected})
            );
            assert_eq!(host.execute(body, None).await.unwrap(), expected);
        }
        let invalid = json!({"type":"replay","session":"wait","after":-1});
        let encoded = host.encoded_reply(invalid, "test").await.unwrap();
        assert!(serde_json::from_slice::<Value>(&encoded).unwrap()["error"].is_string());
        for bad in [
            json!({"type":"replay","session":"wait","after":"not-a-number"}),
            json!({"type":"replay","session":"wait","after":1.5}),
            json!({"type":"wait_run","key":key,"timeout_ms":"fast"}),
            json!({"type":"wait_run","key":key,"timeout_ms":-5}),
        ] {
            let encoded = host.encoded_reply(bad, "test").await.unwrap();
            assert!(serde_json::from_slice::<Value>(&encoded).unwrap()["error"].is_string());
        }
    }

    #[tokio::test]
    async fn scheduled_prompt_uses_existing_session_and_can_be_backed_up() {
        let dir = tempfile::tempdir().unwrap();
        let host = Connection::new(
            "schedule-test".into(),
            Some(dir.path().join("profile")),
            true,
        )
        .await
        .unwrap()
        .0;
        let config = json!({"type":"configure","session":"schedule","configuration":{
            "workspace":"","model":"optimal/demo","allow_write":false,"allow_shell":false,"protected":[]
        }});
        assert!(host.execute(config.clone(), Some("test")).await.is_err());
        host.execute(config, None).await.unwrap();
        let key = SessionKey {
            session: "schedule".into(),
            branch: "main".into(),
        };
        let mut job = Workflow::new("scheduled".into(), key, "Test".into(), 60).unwrap();
        job.next = 0;
        host.automation.save(job).unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let events = host.database.replay("schedule", 0).await.unwrap();
                if events.iter().any(|e| e.kind == "message") && !host.service.desktop_activity().0
                {
                    assert_eq!(events.iter().filter(|e| e.kind == "run_started").count(), 1);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        assert!(host.automation.workflows()[0].next > now());
        let dest = dir.path().join("snapshot.sqlite");
        let backup = json!({"type":"backup","destination":dest});
        host.execute(backup.clone(), None).await.unwrap();
        assert!(host.execute(backup, None).await.is_err());
        let copy = optimal_runtime::storage::sqlite::Database::open_existing(&dest)
            .await
            .unwrap();
        assert!(!copy.replay("schedule", 0).await.unwrap().is_empty());
        let answer = host.execute(json!({"type":"demo"}), None).await.unwrap();
        assert!(answer.as_str().unwrap().contains("27"));
        host.execute(json!({"type":"diagnostics"}), None)
            .await
            .unwrap();
    }

    #[test]
    fn only_scheduled_workflows_keep_the_app_alive() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Automation::load(dir.path()).unwrap();
        let key = SessionKey {
            session: "example".into(),
            branch: "main".into(),
        };
        let mut job = Workflow::new("daily".into(), key, "Test".into(), 0).unwrap();
        jobs.save(job.clone()).unwrap();
        assert!(!jobs.busy());
        job.minutes = 1440;
        jobs.save(job).unwrap();
        let jobs = Automation::load(dir.path()).unwrap();
        assert!(jobs.busy());
        assert_eq!(jobs.workflows().len(), 1);
        jobs.remove("daily").unwrap();
        assert!(!jobs.busy());
    }

    #[test]
    fn legacy_workflows_json_loads_with_defaults_and_calendar_schedules_advance() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = json!([{
            "name": "hourly",
            "key": {"session": "s1", "branch": "main"},
            "prompt": "Check status",
            "minutes": 60,
            "next": 100,
            "status": "Ready"
        }]);
        fs::write(dir.path().join("workflows.json"), legacy.to_string()).unwrap();
        let loaded = Automation::load(dir.path()).unwrap();
        let jobs = loaded.workflows();
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].enabled);
        assert_eq!(
            jobs[0].effective_schedule(),
            Schedule::Interval { minutes: 60 }
        );
        assert_eq!(jobs[0].schedule_label(), "Every 60 min");
        assert!(loaded.busy());
        loaded.set_enabled("hourly", false).unwrap();
        assert!(!loaded.busy());

        let to_local = |ts: u64| {
            let days = (ts / 86_400) as i64;
            let sod = ts % 86_400;
            let (year, month, day) = civil_from_days(days);
            LocalParts {
                year,
                month,
                day,
                weekday: weekday_from_days(days),
                hour: (sod / 3600) as u8,
                minute: ((sod % 3600) / 60) as u8,
            }
        };
        let to_utc = |y, m, d, h, min| {
            let days = days_from_civil(y, m, d);
            u64::try_from(days * 86_400 + i64::from(h) * 3600 + i64::from(min) * 60).ok()
        };
        let friday_morning = to_utc(2027, 1, 1, 10, 0).unwrap();
        let next_weekday = next_calendar_occurrence(
            Schedule::Weekdays { hour: 9, minute: 0 },
            friday_morning,
            to_utc,
            to_local,
        )
        .unwrap();
        let monday = to_local(next_weekday);
        assert_eq!(
            (monday.year, monday.month, monday.day, monday.weekday),
            (2027, 1, 4, 0)
        );

        let next_daily = next_calendar_occurrence(
            Schedule::Daily {
                hour: 10,
                minute: 0,
            },
            friday_morning,
            to_utc,
            to_local,
        )
        .unwrap();
        let saturday = to_local(next_daily);
        assert_eq!((saturday.year, saturday.month, saturday.day), (2027, 1, 2));

        let next_wed = next_calendar_occurrence(
            Schedule::Weekly {
                weekday: 2,
                hour: 15,
                minute: 0,
            },
            friday_morning,
            to_utc,
            to_local,
        )
        .unwrap();
        let wed = to_local(next_wed);
        assert_eq!((wed.year, wed.month, wed.day, wed.weekday), (2027, 1, 6, 2));
        assert!(
            Schedule::Daily {
                hour: 24,
                minute: 0
            }
            .validate()
            .is_err()
        );
        assert!(Schedule::Interval { minutes: 0 }.validate().is_err());
    }

    #[tokio::test]
    async fn idle_task_waits_for_idle_runs_once_and_disables_itself() {
        let dir = tempfile::tempdir().unwrap();
        let host = Connection::new("idle-test".into(), Some(dir.path().join("profile")), true)
            .await
            .unwrap()
            .0;
        let config = json!({"type":"configure","session":"idle","configuration":{
            "workspace":"","model":"optimal/demo","allow_write":false,"allow_shell":false,"protected":[]
        }});
        host.execute(config, None).await.unwrap();
        let key = SessionKey {
            session: "idle".into(),
            branch: "main".into(),
        };
        let job = Workflow::with_schedule(
            "idle-once".into(),
            key,
            "Run while idle".into(),
            Schedule::Idle,
            None,
        )
        .unwrap();
        host.automation.save(job).unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let jobs = host.automation.workflows();
                let events = host.database.replay("idle", 0).await.unwrap();
                if !jobs[0].enabled && events.iter().any(|e| e.kind == "run_started") {
                    assert_eq!(events.iter().filter(|e| e.kind == "run_started").count(), 1);
                    assert!(jobs[0].last_run.is_some());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
    }
}
