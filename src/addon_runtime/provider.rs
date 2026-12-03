//! Supervisor for the sandboxed WASM provider helper (`screentra-addon-host`).
//!
//! The WASM runtime is NOT linked into this binary.  Each provider (add-on id + package digest +
//! component) gets its own helper process, spawned with a cleared environment, working directory `/`,
//! piped stdio only, and the OS limits the helper applies to itself (RLIMIT_AS/CPU/NOFILE/NPROC=0,
//! no_new_privs, a fresh network namespace when unprivileged user namespaces exist).  The supervisor:
//!
//! * re-reads `/proc/<pid>/limits` after `hello` and refuses a helper whose limits are not the ones
//!   it asked for (defence in depth: a replaced or buggy helper binary cannot silently run unconfined);
//! * enforces a wall-clock budget for the *compute* part of a call (time spent waiting for the host to
//!   answer a `fetch` is not charged to the provider, but a hard overall cap applies) and kills the
//!   helper when it is exceeded;
//! * serialises calls per provider, recycles helpers (call count, age), and applies a crash/failure
//!   circuit breaker so a hostile provider cannot make the server respawn it in a loop;
//! * answers `fetch`/`publish` requests only through a callback supplied by the gateway, so the
//!   provider never gets a socket and every request goes through the same checks as a widget's.

use super::RuntimeError;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

#[path = "../../addon-host/src/protocol.rs"]
pub mod host_protocol;
use host_protocol::{decode_payload, encode_frame, encode_json, parse_header, Frame, HEADER_LEN, KIND_BIN, PROTOCOL_VERSION};

/// Opt-in switch for WASM providers (also requires the widget runtime flag).
pub const ENV_PROVIDERS: &str = "SCREENTRA_CAST_ADDON_PROVIDERS";
/// Path of the helper binary (default: `screentra-addon-host` next to this executable).
pub const ENV_HOST_BIN: &str = "SCREENTRA_CAST_ADDON_HOST_BIN";
pub const HELPER_NAME: &str = "screentra-addon-host";

pub fn default_helper_path() -> PathBuf {
    std::env::var(ENV_HOST_BIN).map(PathBuf::from).unwrap_or_else(|_| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(HELPER_NAME)))
            .unwrap_or_else(|| PathBuf::from(HELPER_NAME))
    })
}

#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub helper_bin: PathBuf,
    /// Wall-clock budget for the provider's own computation per call.
    pub compute_timeout: Duration,
    /// Hard cap for a whole call including time spent waiting for host answers.
    pub total_timeout: Duration,
    /// Time allowed for spawn + hello + module load.
    pub start_timeout: Duration,
    pub fuel: u64,
    pub memory_bytes: u64,
    pub response_bytes: usize,
    /// Cap for one host answer (a `fetch` result) copied into the guest; raw channels need room for a
    /// base64 body of up to 4 MiB (Phase 4).
    pub answer_bytes: usize,
    pub max_fetches: u32,
    pub max_publishes: u32,
    pub address_space_mb: u64,
    pub cpu_seconds: u64,
    pub nofile: u64,
    pub isolate_network: bool,
    /// Refuse a helper that could not enter a private network namespace (default: warn only).
    pub require_netns: bool,
    /// Refuse helpers that report (or show in /proc) a weaker sandbox than requested.
    pub require_sandbox: bool,
    pub max_helpers: usize,
    pub idle_ttl: Duration,
    pub max_calls_per_helper: u64,
    pub max_helper_age: Duration,
    pub failure_window: Duration,
    pub failure_limit: usize,
    pub cooldown: Duration,
}

impl ProviderConfig {
    pub fn new(helper_bin: PathBuf) -> ProviderConfig {
        ProviderConfig {
            helper_bin,
            compute_timeout: Duration::from_secs(5),
            total_timeout: Duration::from_secs(30),
            start_timeout: Duration::from_secs(5),
            fuel: 20_000_000,
            memory_bytes: 16 * 1024 * 1024,
            response_bytes: super::gateway::MAX_PAYLOAD_BYTES,
            answer_bytes: 6 * 1024 * 1024,
            max_fetches: 4,
            max_publishes: 4,
            address_space_mb: 768,
            cpu_seconds: 300,
            nofile: 16,
            isolate_network: true,
            require_netns: false,
            require_sandbox: true,
            max_helpers: 4,
            idle_ttl: Duration::from_secs(60),
            max_calls_per_helper: 1000,
            max_helper_age: Duration::from_secs(600),
            failure_window: Duration::from_secs(300),
            failure_limit: 3,
            cooldown: Duration::from_secs(120),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderKey {
    pub addon_id: String,
    /// Manifest digest: an updated package gets its own helper.
    pub digest: String,
    pub component: String,
    /// Per-call fuel from the signed manifest's component `limits` (None = host default).
    pub fuel: Option<u64>,
    /// Phase 4 component limits (None = host default): linear memory, host fetches, overall time cap.
    pub memory_mb: Option<u64>,
    pub fetches: Option<u32>,
    pub timeout_s: Option<u64>,
    /// Largest answer in bytes (None = host default `response_bytes`).
    pub output_bytes: Option<usize>,
}

impl ProviderKey {
    pub fn new(addon_id: &str, digest: &str, component: &str) -> ProviderKey {
        ProviderKey { addon_id: addon_id.into(), digest: digest.into(), component: component.into(), fuel: None, memory_mb: None, fetches: None, timeout_s: None, output_bytes: None }
    }
}

/// Why a provider call failed.  `code` is stable and safe to show; nothing here carries provider-controlled text
/// beyond the helper's bounded `message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderFailure {
    pub code: &'static str,
    pub message: String,
}

impl ProviderFailure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        ProviderFailure { code, message: message.into() }
    }

    /// Map to the HTTP-facing error the gateway returns.
    pub fn to_runtime(&self) -> RuntimeError {
        let (status, code) = match self.code {
            "timeout" => (504, "provider_timeout"),
            "disabled" => (503, "provider_disabled"),
            "busy" => (503, "provider_busy"),
            "invalid_module" => (502, "provider_invalid"),
            "sandbox" => (503, "provider_sandbox_unavailable"),
            "out_of_fuel" | "stack_overflow" => (502, "provider_limit"),
            "too_large" | "bad_output" | "bad_pointer" => (502, "provider_bad_output"),
            "unavailable" => (503, "provider_unavailable"),
            _ => (502, "provider_failed"),
        };
        RuntimeError::new(status, code, "the add-on's provider could not answer")
    }
}

pub struct ProviderOutput {
    pub response: Value,
    pub fuel_used: u64,
    /// Linear memory after the call (= peak; 0 from a helper older than Phase 4).
    pub memory_bytes: u64,
}

struct Helper {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    pid: u32,
    started: Instant,
    last_used: Instant,
    calls: u64,
    next_id: u64,
}

#[derive(Default)]
struct SlotState {
    helper: Option<Helper>,
    failures: VecDeque<Instant>,
    disabled_until: Option<Instant>,
}

struct Slot {
    state: tokio::sync::Mutex<SlotState>,
}

pub struct ProviderHost {
    config: ProviderConfig,
    slots: Mutex<HashMap<ProviderKey, Arc<Slot>>>,
    live: Arc<AtomicUsize>,
}

fn expected_limits(config: &ProviderConfig) -> Vec<(&'static str, u64)> {
    vec![
        ("Max address space", config.address_space_mb * 1024 * 1024),
        ("Max cpu time", config.cpu_seconds),
        ("Max open files", config.nofile),
        ("Max processes", 0),
        ("Max file size", 0),
        ("Max core file size", 0),
        ("Max locked memory", 0),
    ]
}

/// Parse `/proc/<pid>/limits` text into `(label, soft, hard)`; "unlimited" is `u64::MAX`.
pub fn parse_proc_limits(text: &str) -> Vec<(String, u64, u64)> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        // "Max cpu time              300                  300                  seconds"
        let cols: Vec<&str> = line.split("  ").map(str::trim).filter(|c| !c.is_empty()).collect();
        if cols.len() >= 3 {
            let num = |s: &str| if s == "unlimited" { Some(u64::MAX) } else { s.parse::<u64>().ok() };
            if let (Some(soft), Some(hard)) = (num(cols[1]), num(cols[2])) {
                out.push((cols[0].to_string(), soft, hard));
            }
        }
    }
    out
}

/// Check the kernel's view of a helper against what was requested.  Returns the first mismatch.
pub fn verify_limits(pid: u32, config: &ProviderConfig) -> Result<(), String> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/limits")).map_err(|e| format!("cannot read /proc/{pid}/limits: {e}"))?;
    let seen = parse_proc_limits(&text);
    for (label, want) in expected_limits(config) {
        match seen.iter().find(|(l, _, _)| l == label) {
            Some((_, soft, hard)) if *soft == want && *hard == want => {}
            Some((_, soft, hard)) => return Err(format!("{label}: expected {want}, kernel reports {soft}/{hard}")),
            None => return Err(format!("{label}: not reported")),
        }
    }
    Ok(())
}

async fn read_frame_async(stdout: &mut ChildStdout) -> Result<Frame, ProviderFailure> {
    let mut header = [0u8; HEADER_LEN];
    stdout.read_exact(&mut header).await.map_err(|_| ProviderFailure::new("crashed", "helper closed its output"))?;
    let (kind, len) = parse_header(&header).map_err(|_| ProviderFailure::new("crashed", "helper sent an invalid frame"))?;
    let mut payload = vec![0u8; len];
    stdout.read_exact(&mut payload).await.map_err(|_| ProviderFailure::new("crashed", "helper sent a truncated frame"))?;
    decode_payload(kind, payload).map_err(|_| ProviderFailure::new("crashed", "helper sent an invalid frame"))
}

async fn write_all(stdin: &mut ChildStdin, bytes: &[u8]) -> Result<(), ProviderFailure> {
    stdin.write_all(bytes).await.map_err(|_| ProviderFailure::new("crashed", "helper is gone"))?;
    stdin.flush().await.map_err(|_| ProviderFailure::new("crashed", "helper is gone"))
}

async fn kill(helper: &mut Helper, live: &AtomicUsize) {
    let _ = helper.child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), helper.child.wait()).await;
    live.fetch_sub(1, Ordering::SeqCst);
}

impl ProviderHost {
    pub fn new(config: ProviderConfig) -> ProviderHost {
        ProviderHost { config, slots: Mutex::new(HashMap::new()), live: Arc::new(AtomicUsize::new(0)) }
    }

    pub fn config(&self) -> &ProviderConfig {
        &self.config
    }

    /// Number of helper processes currently alive.
    pub fn live_helpers(&self) -> usize {
        self.live.load(Ordering::SeqCst)
    }

    /// Keys of the providers that currently hold a live helper (used by the enforcement sweep).
    pub fn live_keys(&self) -> Vec<ProviderKey> {
        let slots: Vec<(ProviderKey, Arc<Slot>)> = self.slots.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, s)| (k.clone(), s.clone())).collect();
        slots.into_iter().filter(|(_, s)| s.state.try_lock().map(|st| st.helper.is_some()).unwrap_or(true)).map(|(k, _)| k).collect()
    }

    /// Kill the helper of one provider key (and forget its breaker state).
    pub async fn stop_key(&self, key: &ProviderKey) {
        let slot = self.slots.lock().unwrap_or_else(|e| e.into_inner()).get(key).cloned();
        if let Some(slot) = slot {
            let mut st = slot.state.lock().await;
            if let Some(mut h) = st.helper.take() {
                kill(&mut h, &self.live).await;
            }
        }
    }

    /// Pids of the helper processes currently held by idle slots (diagnostics and tests).
    pub fn helper_pids(&self) -> Vec<u32> {
        let slots: Vec<Arc<Slot>> = self.slots.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        slots.iter().filter_map(|s| s.state.try_lock().ok().and_then(|st| st.helper.as_ref().map(|h| h.pid))).collect()
    }

    fn slot(&self, key: &ProviderKey) -> Arc<Slot> {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if slots.len() > 256 {
            // Forget slots that hold no helper and are not cooling down (bounded memory).
            slots.retain(|_, s| match s.state.try_lock() {
                Ok(st) => st.helper.is_some() || st.disabled_until.is_some_and(|t| t > Instant::now()),
                Err(_) => true,
            });
        }
        slots.entry(key.clone()).or_insert_with(|| Arc::new(Slot { state: tokio::sync::Mutex::new(SlotState::default()) })).clone()
    }

    /// Kill every idle helper (any provider) whose last use is older than `older_than`.
    pub async fn reap_idle(&self, older_than: Duration) -> usize {
        let slots: Vec<Arc<Slot>> = self.slots.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        let mut reaped = 0;
        for slot in slots {
            if let Ok(mut st) = slot.state.try_lock() {
                let idle = st.helper.as_ref().is_some_and(|h| h.last_used.elapsed() >= older_than);
                if idle {
                    if let Some(mut h) = st.helper.take() {
                        kill(&mut h, &self.live).await;
                        reaped += 1;
                    }
                }
            }
        }
        reaped
    }

    /// Kill every helper (global kill switch).
    pub async fn stop_all(&self) {
        let slots: Vec<Arc<Slot>> = self.slots.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        for slot in slots {
            let mut st = slot.state.lock().await;
            if let Some(mut h) = st.helper.take() {
                kill(&mut h, &self.live).await;
            }
        }
    }

    /// Kill the helpers of one add-on (admin disable / revoke should call this; idle exit covers the rest).
    pub async fn stop_addon(&self, addon_id: &str) {
        let slots: Vec<Arc<Slot>> =
            self.slots.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|(k, _)| k.addon_id == addon_id).map(|(_, s)| s.clone()).collect();
        for slot in slots {
            let mut st = slot.state.lock().await;
            if let Some(mut h) = st.helper.take() {
                kill(&mut h, &self.live).await;
            }
        }
    }

    async fn spawn(&self, module: &[u8], key: &ProviderKey) -> Result<Helper, ProviderFailure> {
        if self.live.load(Ordering::SeqCst) >= self.config.max_helpers {
            self.reap_idle(Duration::from_secs(1)).await;
            if self.live.load(Ordering::SeqCst) >= self.config.max_helpers {
                return Err(ProviderFailure::new("busy", "too many provider helpers are running"));
            }
        }
        let c = &self.config;
        let mut cmd = Command::new(&c.helper_bin);
        cmd.arg("--address-space-mb").arg(c.address_space_mb.to_string());
        cmd.arg("--cpu-seconds").arg(c.cpu_seconds.to_string());
        cmd.arg("--nofile").arg(c.nofile.to_string());
        cmd.arg("--idle-seconds").arg(c.idle_ttl.as_secs().max(1).to_string());
        if !c.isolate_network {
            cmd.arg("--no-netns");
        }
        cmd.env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|_| ProviderFailure::new("unavailable", "the add-on host helper cannot be started"))?;
        let pid = child.id().unwrap_or(0);
        self.live.fetch_add(1, Ordering::SeqCst);
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.start_kill();
            self.live.fetch_sub(1, Ordering::SeqCst);
            return Err(ProviderFailure::new("unavailable", "helper stdio is unavailable"));
        };
        let mut helper = Helper { child, stdin, stdout, pid, started: Instant::now(), last_used: Instant::now(), calls: 0, next_id: 0 };
        match tokio::time::timeout(c.start_timeout, self.handshake(&mut helper, module, key)).await {
            Ok(Ok(())) => Ok(helper),
            Ok(Err(f)) => {
                kill(&mut helper, &self.live).await;
                Err(f)
            }
            Err(_) => {
                kill(&mut helper, &self.live).await;
                Err(ProviderFailure::new("timeout", "helper did not start in time"))
            }
        }
    }

    async fn handshake(&self, helper: &mut Helper, module: &[u8], key: &ProviderKey) -> Result<(), ProviderFailure> {
        let c = &self.config;
        let Frame::Json(hello) = read_frame_async(&mut helper.stdout).await? else {
            return Err(ProviderFailure::new("crashed", "helper did not say hello"));
        };
        if hello["type"] != "hello" || hello["protocol"] != PROTOCOL_VERSION || hello["pid"].as_u64() != Some(helper.pid as u64) {
            return Err(ProviderFailure::new("crashed", "unexpected hello"));
        }
        if c.require_sandbox {
            let sb = &hello["sandbox"];
            if sb["no_new_privs"] != true || sb["limits_applied"] != true {
                return Err(ProviderFailure::new("sandbox", "helper did not confine itself"));
            }
            if c.isolate_network && c.require_netns && sb["netns"] != true {
                return Err(ProviderFailure::new("sandbox", "helper could not enter its own network namespace"));
            }
            if c.isolate_network && sb["netns"] != true {
                log::warn!("provider helper pid {} runs without a private network namespace (unprivileged user namespaces unavailable?)", helper.pid);
            }
            if let Err(why) = verify_limits(helper.pid, c) {
                log::error!("provider helper pid {}: {why}", helper.pid);
                return Err(ProviderFailure::new("sandbox", "helper limits are not the requested ones"));
            }
        }
        let load = json!({ "type": "load", "limits": {
            "memory_bytes": key.memory_mb.map(|m| m * 1024 * 1024).unwrap_or(c.memory_bytes), "fuel": key.fuel.unwrap_or(c.fuel),
            "max_fetches": key.fetches.unwrap_or(c.max_fetches), "max_publishes": c.max_publishes,
            "response_bytes": key.output_bytes.unwrap_or(c.response_bytes), "answer_bytes": c.answer_bytes,
        }});
        write_all(&mut helper.stdin, &encode_json(&load)).await?;
        write_all(&mut helper.stdin, &encode_frame(KIND_BIN, module)).await?;
        match read_frame_async(&mut helper.stdout).await? {
            Frame::Json(m) if m["type"] == "loaded" && m["ok"] == true => Ok(()),
            Frame::Json(m) if m["type"] == "loaded" => {
                Err(ProviderFailure::new("invalid_module", m["message"].as_str().unwrap_or("module rejected").chars().take(200).collect::<String>()))
            }
            _ => Err(ProviderFailure::new("crashed", "unexpected reply to load")),
        }
    }

    fn record_failure(&self, state: &mut SlotState) {
        let now = Instant::now();
        let window = self.config.failure_window;
        state.failures.push_back(now);
        while state.failures.front().is_some_and(|t| now.duration_since(*t) > window) {
            state.failures.pop_front();
        }
        if state.failures.len() >= self.config.failure_limit {
            state.disabled_until = Some(now + self.config.cooldown);
            state.failures.clear();
        }
    }

    /// Run one `provide` call.  `on_host(op, request)` answers the provider's `fetch` / `publish` requests.
    pub async fn call<F, Fut>(
        &self,
        key: &ProviderKey,
        module: &[u8],
        request: Value,
        mut on_host: F,
    ) -> Result<ProviderOutput, ProviderFailure>
    where
        F: FnMut(String, Value) -> Fut,
        Fut: Future<Output = Value>,
    {
        let slot = self.slot(key);
        let mut state = slot.state.lock().await;
        if let Some(until) = state.disabled_until {
            if Instant::now() < until {
                return Err(ProviderFailure::new("disabled", "the provider failed repeatedly and is cooling down"));
            }
            state.disabled_until = None;
        }
        // Recycle: exited, worn out, or old.
        if let Some(h) = state.helper.as_mut() {
            let exited = matches!(h.child.try_wait(), Ok(Some(_)) | Err(_));
            let worn = h.calls >= self.config.max_calls_per_helper || h.started.elapsed() >= self.config.max_helper_age;
            let idle = h.last_used.elapsed() >= self.config.idle_ttl;
            if exited || worn || idle {
                if let Some(mut old) = state.helper.take() {
                    kill(&mut old, &self.live).await;
                }
            }
        }
        if state.helper.is_none() {
            match self.spawn(module, key).await {
                Ok(h) => state.helper = Some(h),
                Err(f) => {
                    if matches!(f.code, "invalid_module" | "crashed" | "timeout" | "sandbox") {
                        self.record_failure(&mut state);
                    }
                    return Err(f);
                }
            }
        }
        let mut helper = state.helper.take().expect("helper present");
        let total = key.timeout_s.map(Duration::from_secs).unwrap_or(self.config.total_timeout);
        let outcome = self.run_call(&mut helper, request, total, &mut on_host).await;
        helper.last_used = Instant::now();
        helper.calls += 1;
        match outcome {
            Ok(out) => {
                state.helper = Some(helper);
                Ok(out)
            }
            Err(f) => {
                // After any failure the helper is discarded: the next call starts from a clean instance.
                kill(&mut helper, &self.live).await;
                self.record_failure(&mut state);
                Err(f)
            }
        }
    }

    async fn run_call<F, Fut>(&self, helper: &mut Helper, request: Value, total_timeout: Duration, on_host: &mut F) -> Result<ProviderOutput, ProviderFailure>
    where
        F: FnMut(String, Value) -> Fut,
        Fut: Future<Output = Value>,
    {
        helper.next_id += 1;
        let id = helper.next_id;
        write_all(&mut helper.stdin, &encode_json(&json!({ "type": "call", "id": id, "request": request }))).await?;
        let started = Instant::now();
        let mut waiting = Duration::ZERO; // time spent answering host requests: not charged to the provider
        loop {
            let elapsed = started.elapsed();
            if elapsed >= total_timeout {
                return Err(ProviderFailure::new("timeout", "call exceeded its overall time cap"));
            }
            let compute_used = elapsed.saturating_sub(waiting);
            let budget = self.config.compute_timeout.saturating_sub(compute_used).min(total_timeout - elapsed);
            if budget.is_zero() {
                return Err(ProviderFailure::new("timeout", "provider exceeded its compute time"));
            }
            let frame = match tokio::time::timeout(budget, read_frame_async(&mut helper.stdout)).await {
                Ok(f) => f?,
                Err(_) => return Err(ProviderFailure::new("timeout", "provider exceeded its compute time")),
            };
            let Frame::Json(m) = frame else { return Err(ProviderFailure::new("crashed", "unexpected binary frame")) };
            match m["type"].as_str() {
                Some("log") => {
                    let level = m["level"].as_str().unwrap_or("info");
                    let msg: String = m["msg"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(512).collect();
                    log::info!("provider log [{level}] {msg}");
                }
                Some("host") => {
                    let (Some(host_id), Some(op)) = (m["id"].as_u64(), m["op"].as_str()) else {
                        return Err(ProviderFailure::new("crashed", "malformed host request"));
                    };
                    if m["call"].as_u64() != Some(id) || !matches!(op, "fetch" | "publish") {
                        return Err(ProviderFailure::new("crashed", "unexpected host request"));
                    }
                    let began = Instant::now();
                    let answer = on_host(op.to_string(), m["request"].clone()).await;
                    waiting += began.elapsed();
                    write_all(&mut helper.stdin, &encode_json(&json!({ "type": "host_result", "id": host_id, "response": answer }))).await?;
                }
                Some("result") if m["id"].as_u64() == Some(id) => {
                    if m["ok"] == true {
                        return Ok(ProviderOutput { response: m["response"].clone(), fuel_used: m["fuel_used"].as_u64().unwrap_or(0), memory_bytes: m["memory_bytes"].as_u64().unwrap_or(0) });
                    }
                    let code = match m["code"].as_str().unwrap_or("") {
                        "out_of_fuel" => "out_of_fuel",
                        "stack_overflow" => "stack_overflow",
                        "too_large" => "too_large",
                        "bad_output" => "bad_output",
                        "bad_pointer" => "bad_pointer",
                        "bad_module" => "invalid_module",
                        "trap" => "trap",
                        _ => "failed",
                    };
                    return Err(ProviderFailure::new(code, m["message"].as_str().unwrap_or("").chars().take(200).collect::<String>()));
                }
                _ => return Err(ProviderFailure::new("crashed", "unexpected message from helper")),
            }
        }
    }
}
