//! Process supervisor for service-tier add-on components (Phase 2c) — the ffmpeg/RTSP class.
//!
//! A service component is a program from a signed package.  It only ever runs when (a) the add-on is active
//! and trusted, (b) an administrator gave the explicit `services` approval, and (c) `SCREENTRA_CAST_ADDON_SERVICES`
//! is on.  It then runs inside the confinement built by the `screentra-addon-launch` binary (namespaces, private
//! filesystem, no capabilities, seccomp deny list, rlimits — see `addon-host/src/launch/main.rs`) and inside a
//! cgroup v2 with memory / pids / CPU limits when the host delegates them (`cgroup.rs`; otherwise rlimit
//! fallbacks that are reported as such).  Network: none, except the manifest's `network_connect` targets, which
//! the component reaches through loopback listeners in its private network namespace; every connection is opened
//! by THIS process after checking the target list and an address policy (no loopback/link-local/multicast).
//!
//! Supervision: restart with exponential backoff; the same circuit breaker as providers (3 failures in 5 min →
//! 2 min pause); an optional output-silence watchdog; graceful stop (SIGTERM, grace, SIGKILL, then the cgroup);
//! nothing survives the server (control-socket EOF and parent-death signals, see the launcher).
use super::assets::{ActiveAddon, AddonLoader};
use super::cgroup::{CgroupManager, Limits, ServiceCgroup};
use crate::addon_pkg::service::{parse_services, parse_targets, NetTarget, Restart, ServiceDecl};
use crate::addon_pkg::store::APPROVAL_SERVICES;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, watch};

#[path = "../../addon-host/src/ctl.rs"]
pub mod ctl;

pub const ENV_SERVICES: &str = "SCREENTRA_CAST_ADDON_SERVICES";
pub const ENV_LAUNCH_BIN: &str = "SCREENTRA_CAST_ADDON_LAUNCH_BIN";
pub const ENV_RUN_DIR: &str = "SCREENTRA_CAST_ADDON_RUN_DIR";
pub const ENV_NET_LOOPBACK: &str = "SCREENTRA_CAST_ADDON_NET_ALLOW_LOOPBACK";
pub const LAUNCH_NAME: &str = "screentra-addon-launch";
/// First loopback port of a component's relay listeners (inside its own network namespace).
pub const RELAY_BASE_PORT: u16 = 20000;
/// Processes the launcher chain itself needs inside the limits (launcher, namespace parent, init).
const LAUNCHER_PIDS: u64 = 3;

pub fn default_launch_path() -> PathBuf {
    std::env::var(ENV_LAUNCH_BIN).map(PathBuf::from).unwrap_or_else(|_| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(LAUNCH_NAME)))
            .unwrap_or_else(|| PathBuf::from(LAUNCH_NAME))
    })
}

#[derive(Debug, Clone)]
pub struct ServiceConfig {
    pub launch_bin: PathBuf,
    /// Staging area; one subdirectory per server process.
    pub run_dir: PathBuf,
    pub max_memory_mb: u64,
    pub max_pids: u64,
    pub max_cpu_percent: u64,
    pub max_tmp_mb: u64,
    pub max_services: usize,
    pub start_timeout: Duration,
    pub stop_grace: Duration,
    pub backoff_initial: Duration,
    pub backoff_max: Duration,
    pub failure_window: Duration,
    pub failure_limit: usize,
    pub cooldown: Duration,
    /// A run at least this long resets the backoff.
    pub stable_after: Duration,
    /// Refuse to run a component whose sandbox report is weaker than the full set.
    pub require_sandbox: bool,
    /// Test-only: let `network_connect` targets resolve to loopback.
    pub allow_loopback_targets: bool,
    pub seccomp: bool,
    pub nice: i32,
    pub sample_every: Duration,
}

impl ServiceConfig {
    pub fn new(launch_bin: PathBuf, run_dir: PathBuf) -> ServiceConfig {
        ServiceConfig {
            launch_bin,
            run_dir,
            max_memory_mb: 1024,
            max_pids: 256,
            max_cpu_percent: 200,
            max_tmp_mb: 256,
            max_services: 4,
            start_timeout: Duration::from_secs(15),
            stop_grace: Duration::from_secs(3),
            backoff_initial: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
            failure_window: Duration::from_secs(300),
            failure_limit: 3,
            cooldown: Duration::from_secs(120),
            stable_after: Duration::from_secs(60),
            require_sandbox: true,
            allow_loopback_targets: false,
            seccomp: true,
            nice: 10,
            sample_every: Duration::from_secs(5),
        }
    }
}

/// Address policy for relayed connections: LAN hosts are the whole point (cameras), but never this machine's own
/// services, link-local/metadata addresses, multicast or "any".
pub fn addr_allowed(ip: IpAddr, allow_loopback: bool) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return allow_loopback;
            }
            let o = v4.octets();
            !(v4.is_unspecified() || v4.is_multicast() || v4.is_broadcast() || v4.is_link_local() || o[0] == 0 || o[0] >= 240)
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return allow_loopback;
            }
            let seg0 = v6.segments()[0];
            !(v6.is_unspecified() || v6.is_multicast() || (seg0 & 0xffc0) == 0xfe80)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServiceKey {
    pub addon_id: String,
    pub digest: String,
    pub component: String,
}

impl ServiceKey {
    fn label(&self) -> String {
        format!("{}/{}", self.addon_id, self.component)
    }
}

// ------------------------------------------------------------------ network broker (server side of the relay)

struct NetBroker {
    targets: Vec<NetTarget>,
    allow_loopback: bool,
    ok: AtomicU64,
    denied: AtomicU64,
    recent: Mutex<VecDeque<Instant>>,
    label: String,
}

const CONNECTS_PER_MINUTE: usize = 60;

impl NetBroker {
    fn open(&self, idx: usize) -> Result<TcpStream, String> {
        let t = self.targets.get(idx).ok_or("no such target")?;
        {
            let mut r = self.recent.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            while r.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60)) {
                r.pop_front();
            }
            if r.len() >= CONNECTS_PER_MINUTE {
                return Err("connection rate limit".into());
            }
            r.push_back(now);
        }
        let addrs: Vec<SocketAddr> = (t.host.as_str(), t.port).to_socket_addrs().map_err(|e| format!("resolve: {e}"))?.collect();
        let allowed: Vec<SocketAddr> = addrs.into_iter().filter(|a| addr_allowed(a.ip(), self.allow_loopback)).collect();
        if allowed.is_empty() {
            return Err("target resolves only to addresses that are never reachable from a component".into());
        }
        let mut last = String::from("no address");
        for a in allowed {
            match TcpStream::connect_timeout(&a, Duration::from_secs(5)) {
                Ok(s) => {
                    let _ = s.set_nodelay(true);
                    return Ok(s);
                }
                Err(e) => last = e.to_string(),
            }
        }
        Err(format!("connect: {last}"))
    }
}

fn ctl_reader(sock: OwnedFd, tx: mpsc::UnboundedSender<Value>, broker: Arc<NetBroker>) {
    loop {
        match ctl::recv(sock.as_raw_fd()) {
            Ok(Some((msg, _fd))) => {
                if msg["t"] == "connect" {
                    let id = msg["id"].as_u64().unwrap_or(0);
                    let idx = msg["target"].as_u64().unwrap_or(u64::MAX) as usize;
                    let Ok(reply) = sock.try_clone() else { continue };
                    let broker = broker.clone();
                    std::thread::spawn(move || match broker.open(idx) {
                        Ok(stream) => {
                            broker.ok.fetch_add(1, Ordering::Relaxed);
                            let _ = ctl::send(reply.as_raw_fd(), &json!({ "t": "conn", "id": id, "ok": true }), Some(stream.as_raw_fd()));
                        }
                        Err(e) => {
                            broker.denied.fetch_add(1, Ordering::Relaxed);
                            log::warn!("add-on service {}: connection to target #{idx} refused: {e}", broker.label);
                            let _ = ctl::send(reply.as_raw_fd(), &json!({ "t": "conn", "id": id, "ok": false, "err": "refused" }), None);
                        }
                    });
                } else if tx.send(msg).is_err() {
                    return;
                }
            }
            Ok(None) | Err(_) => return,
        }
    }
}

// ------------------------------------------------------------------ status

#[derive(Default)]
struct Status {
    phase: &'static str,
    detail: String,
    restarts: u64,
    failures: VecDeque<Instant>,
    paused_until: Option<Instant>,
    last_exit: Option<Value>,
    last_error: Option<String>,
    launcher_pid: Option<u32>,
    started_at: Option<Instant>,
    enforced: Value,
    stats: Value,
    log: VecDeque<String>,
}

struct Shared {
    key: ServiceKey,
    version: String,
    spec: Spec,
    status: Mutex<Status>,
    last_output_ms: AtomicU64,
    epoch: Instant,
    broker: Arc<NetBroker>,
}

#[derive(Clone)]
struct Spec {
    decl: ServiceDecl,
    argv: Vec<String>,
    targets: Vec<NetTarget>,
    root_dir: PathBuf,
    app_dir: PathBuf,
    /// Phase 5: binary stdout of an on-demand instance goes to this frame hub instead of the log.
    sink: Option<Arc<super::camera::FrameHub>>,
}

/// Phase 5: an on-demand instance of a service component whose argv and network targets the HOST built (the
/// camera relay).  Its key is `<component>@<name>`; `reconcile` keeps it while the add-on stays active, at the
/// same digest and approved, and stops it otherwise.
pub struct Instance {
    pub name: String,
    pub argv: Vec<String>,
    pub targets: Vec<NetTarget>,
    pub sink: Option<Arc<super::camera::FrameHub>>,
}

impl Shared {
    fn set_phase(&self, phase: &'static str, detail: impl Into<String>) {
        let mut s = self.status.lock().unwrap_or_else(|e| e.into_inner());
        s.phase = phase;
        s.detail = detail.into();
    }

    fn push_log(&self, line: &str) {
        let mut s = self.status.lock().unwrap_or_else(|e| e.into_inner());
        if s.log.len() >= 50 {
            s.log.pop_front();
        }
        s.log.push_back(line.chars().take(1024).collect());
    }

    fn touch_output(&self) {
        self.last_output_ms.store(self.epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    fn to_json(&self) -> Value {
        let s = self.status.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        json!({
            "addon": self.key.addon_id, "component": self.key.component, "version": self.version,
            "phase": s.phase, "detail": s.detail, "restarts": s.restarts,
            "failures_in_window": s.failures.len(),
            "paused_for_s": s.paused_until.map(|t| t.saturating_duration_since(now).as_secs()),
            "last_exit": s.last_exit, "last_error": s.last_error, "launcher_pid": s.launcher_pid,
            "running_for_s": s.started_at.map(|t| now.duration_since(t).as_secs()),
            "enforced": s.enforced, "stats": s.stats,
            "network": { "targets": self.spec.targets.iter().map(|t| &t.name).collect::<Vec<_>>(),
                         "connects_ok": self.broker.ok.load(Ordering::Relaxed), "connects_refused": self.broker.denied.load(Ordering::Relaxed) },
            "log_tail": s.log.iter().rev().take(10).rev().collect::<Vec<_>>(),
        })
    }
}

// ------------------------------------------------------------------ supervisor

struct Handle {
    shared: Arc<Shared>,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
    stage_dir: PathBuf,
}

pub struct Supervisor {
    cfg: ServiceConfig,
    cgroups: &'static CgroupManager,
    run_root: PathBuf,
    services: Mutex<HashMap<ServiceKey, Handle>>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub started: Vec<String>,
    pub stopped: Vec<String>,
    pub errors: Vec<String>,
}

enum Outcome {
    /// Run finished; `clean` = exit code 0.
    Exited { clean: bool, detail: String },
    StartFailed(String),
    Stopped,
}

impl Supervisor {
    pub fn new(cfg: ServiceConfig, cgroups: &'static CgroupManager) -> Supervisor {
        use std::os::unix::fs::DirBuilderExt;
        // One staging directory per server process; leftovers of dead servers are removed.
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&cfg.run_dir);
        if let Ok(rd) = std::fs::read_dir(&cfg.run_dir) {
            for e in rd.flatten() {
                if let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) {
                    if pid != std::process::id() && !std::path::Path::new(&format!("/proc/{pid}")).exists() {
                        let _ = std::fs::remove_dir_all(e.path());
                    }
                }
            }
        }
        let run_root = cfg.run_dir.join(std::process::id().to_string());
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&run_root);
        Supervisor { cfg, cgroups, run_root, services: Mutex::new(HashMap::new()) }
    }

    pub fn config(&self) -> &ServiceConfig {
        &self.cfg
    }

    pub fn live(&self) -> usize {
        self.services.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn keys(&self) -> Vec<ServiceKey> {
        self.services.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect()
    }

    pub fn status(&self) -> Value {
        let list: Vec<Value> = self.services.lock().unwrap_or_else(|e| e.into_inner()).values().map(|h| h.shared.to_json()).collect();
        json!({
            "cgroups": self.cgroups.status().to_json(),
            "limits": { "max_memory_mb": self.cfg.max_memory_mb, "max_pids": self.cfg.max_pids, "max_cpu_percent": self.cfg.max_cpu_percent, "max_services": self.cfg.max_services },
            "services": list,
        })
    }

    /// Start supervising one service component of an active, approved add-on (idempotent).
    pub fn ensure(&self, addon: &ActiveAddon, component: &str) -> Result<(), String> {
        self.ensure_inner(addon, component, None)
    }

    /// Start (or keep) a host-built instance of `component`; requires the `services` approval like `ensure`.
    pub fn ensure_instance(&self, addon: &ActiveAddon, component: &str, inst: Instance) -> Result<ServiceKey, String> {
        if !addon.grant.has_approval(APPROVAL_SERVICES) {
            return Err("the services approval is not given".into());
        }
        let name_ok = !inst.name.is_empty() && inst.name.len() <= 40 && inst.name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !name_ok || inst.argv.is_empty() || !inst.argv[0].starts_with("/usr/bin/") || inst.targets.len() > 4 {
            return Err("invalid instance".into());
        }
        let key = ServiceKey { addon_id: addon.id.clone(), digest: addon.record.manifest_sha256.clone(), component: format!("{component}@{}", inst.name) };
        self.ensure_inner(addon, component, Some(inst))?;
        Ok(key)
    }

    pub fn hub(&self, key: &ServiceKey) -> Option<Arc<super::camera::FrameHub>> {
        self.services.lock().unwrap_or_else(|e| e.into_inner()).get(key).and_then(|h| h.shared.spec.sink.clone())
    }

    fn ensure_inner(&self, addon: &ActiveAddon, component: &str, inst: Option<Instance>) -> Result<(), String> {
        let key_component = match &inst { Some(i) => format!("{component}@{}", i.name), None => component.to_string() };
        let key = ServiceKey { addon_id: addon.id.clone(), digest: addon.record.manifest_sha256.clone(), component: key_component };
        let mut map = self.services.lock().unwrap_or_else(|e| e.into_inner());
        if map.contains_key(&key) {
            return Ok(());
        }
        if map.len() >= self.cfg.max_services {
            return Err("too many services running".into());
        }
        let comp = addon.manifest.components.iter().find(|c| c.kind == "service" && c.id == component).ok_or("not a service component")?;
        let decl = parse_services(&addon.manifest.capabilities)
            .map_err(|e| e.message)?
            .into_iter()
            .find(|d| d.component == component)
            .unwrap_or_else(|| ServiceDecl::defaults_for(component));
        let targets: Vec<NetTarget> = match &inst {
            Some(i) => i.targets.clone(),
            None => parse_targets(&addon.manifest.capabilities).map_err(|e| e.message)?.into_iter().filter(|t| t.component == component).collect(),
        };
        let stage_dir = self.run_root.join(format!("{}-{}-{}", addon.id, &addon.record.manifest_sha256[..12.min(addon.record.manifest_sha256.len())], key.component.replace('@', "-")));
        let _ = std::fs::remove_dir_all(&stage_dir);
        let app_dir = stage_dir.join("app");
        let root_dir = stage_dir.join("root");
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&stage_dir).map_err(|e| format!("stage: {e}"))?;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&root_dir).map_err(|e| format!("stage: {e}"))?;
            std::fs::DirBuilder::new().recursive(true).mode(0o755).create(&app_dir).map_err(|e| format!("stage: {e}"))?;
        }
        let (argv, sink) = match inst {
            Some(i) => (i.argv, i.sink),
            None => {
                addon.stage_to(&app_dir, &comp.exec[..1]).map_err(|e| format!("stage: {}", e.message))?;
                let mut argv = vec![format!("/app/{}", comp.exec[0])];
                argv.extend(comp.exec[1..].iter().cloned());
                (argv, None)
            }
        };
        let spec = Spec { decl, argv, targets: targets.clone(), root_dir, app_dir, sink };
        let broker = Arc::new(NetBroker {
            targets,
            allow_loopback: self.cfg.allow_loopback_targets,
            ok: AtomicU64::new(0),
            denied: AtomicU64::new(0),
            recent: Mutex::new(VecDeque::new()),
            label: key.label(),
        });
        let shared = Arc::new(Shared {
            key: key.clone(),
            version: addon.record.version.clone(),
            spec,
            status: Mutex::new(Status { phase: "starting", ..Default::default() }),
            last_output_ms: AtomicU64::new(0),
            epoch: Instant::now(),
            broker,
        });
        let (stop_tx, stop_rx) = watch::channel(false);
        let cfg = self.cfg.clone();
        let cgroups = self.cgroups;
        let sh = shared.clone();
        let task = tokio::spawn(async move { drive(cfg, cgroups, sh, stop_rx).await });
        map.insert(key, Handle { shared, stop: stop_tx, task, stage_dir });
        Ok(())
    }

    async fn stop_handle(handle: Handle, grace: Duration) {
        let _ = handle.stop.send(true);
        let _ = tokio::time::timeout(grace + Duration::from_secs(8), handle.task).await;
        let _ = std::fs::remove_dir_all(&handle.stage_dir);
    }

    pub async fn stop_key(&self, key: &ServiceKey) -> bool {
        let handle = self.services.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
        match handle {
            Some(h) => {
                Self::stop_handle(h, self.cfg.stop_grace).await;
                true
            }
            None => false,
        }
    }

    pub async fn stop_addon(&self, addon_id: &str) {
        let keys: Vec<ServiceKey> = self.keys().into_iter().filter(|k| k.addon_id == addon_id).collect();
        for k in keys {
            self.stop_key(&k).await;
        }
    }

    pub async fn stop_all(&self) {
        for k in self.keys() {
            self.stop_key(&k).await;
        }
    }

    /// Stop (only stop) every service whose add-on is inactive, was updated to a different digest or lost its
    /// `services` approval.  Cheap; used right after admin changes.
    pub async fn prune(&self, loader: &AddonLoader, now: DateTime<Utc>) -> Vec<String> {
        let mut stopped = Vec::new();
        for key in self.keys() {
            let keep = match loader.load_active(&key.addon_id, now) {
                Ok(a) => a.record.manifest_sha256 == key.digest && a.grant.has_approval(APPROVAL_SERVICES),
                Err(_) => false,
            };
            if !keep && self.stop_key(&key).await {
                stopped.push(key.label());
            }
        }
        stopped
    }

    /// Make reality match the installed add-ons: start the service components of every active add-on that holds
    /// the `services` approval, stop everything else (inactive, updated to a different digest, approval gone).
    pub async fn reconcile(&self, loader: &AddonLoader, now: DateTime<Utc>) -> Reconciled {
        let mut report = Reconciled::default();
        let mut desired: HashSet<ServiceKey> = HashSet::new();
        for id in loader.installed_ids() {
            let Ok(addon) = loader.load_active(&id, now) else { continue };
            if !addon.grant.has_approval(APPROVAL_SERVICES) {
                continue;
            }
            // A component named `relay` is on-demand only (Phase 5): the host starts host-built instances of it.
            for c in addon.manifest.components.iter().filter(|c| c.kind == "service" && c.id != super::camera::RELAY_COMPONENT) {
                let key = ServiceKey { addon_id: addon.id.clone(), digest: addon.record.manifest_sha256.clone(), component: c.id.clone() };
                desired.insert(key.clone());
                let had = self.services.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&key);
                match self.ensure(&addon, &c.id) {
                    Ok(()) if !had => report.started.push(key.label()),
                    Ok(()) => {}
                    Err(e) => report.errors.push(format!("{}: {e}", key.label())),
                }
            }
        }
        for key in self.keys() {
            if key.component.contains('@') {
                let keep = match loader.load_active(&key.addon_id, now) {
                    Ok(a) => a.record.manifest_sha256 == key.digest && a.grant.has_approval(APPROVAL_SERVICES),
                    Err(_) => false,
                };
                if !keep && self.stop_key(&key).await {
                    report.stopped.push(key.label());
                }
                continue;
            }
            if !desired.contains(&key) && self.stop_key(&key).await {
                report.stopped.push(key.label());
            }
        }
        report
    }
}

// ------------------------------------------------------------------ one service's lifetime

/// Resolves once stop was requested (the borrow guard of `wait_for` must not live inside a spawned future).
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

async fn sleep_or_stop(d: Duration, stop: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(d) => false,
        _ = stopped(stop) => true,
    }
}

async fn drive(cfg: ServiceConfig, cgroups: &'static CgroupManager, shared: Arc<Shared>, mut stop: watch::Receiver<bool>) {
    let mut consecutive = 0u32;
    loop {
        if *stop.borrow() {
            break;
        }
        // Circuit breaker (same numbers as the WASM providers).
        let pause = {
            let mut s = shared.status.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            while s.failures.front().is_some_and(|t| now.duration_since(*t) > cfg.failure_window) {
                s.failures.pop_front();
            }
            if s.failures.len() >= cfg.failure_limit {
                s.failures.clear();
                s.paused_until = Some(now + cfg.cooldown);
                s.phase = "paused";
                s.detail = format!("{} failures within {} s", cfg.failure_limit, cfg.failure_window.as_secs());
                Some(cfg.cooldown)
            } else {
                None
            }
        };
        if let Some(d) = pause {
            log::warn!("add-on service {} paused for {} s after repeated failures", shared.key.label(), d.as_secs());
            if sleep_or_stop(d, &mut stop).await {
                break;
            }
            shared.status.lock().unwrap_or_else(|e| e.into_inner()).paused_until = None;
        }

        let started = Instant::now();
        let outcome = run_once(&cfg, cgroups, &shared, &mut stop).await;
        let ran = started.elapsed();
        {
            let mut s = shared.status.lock().unwrap_or_else(|e| e.into_inner());
            s.launcher_pid = None;
            s.started_at = None;
        }
        let restart = shared.spec.decl.restart;
        let failure = match outcome {
            Outcome::Stopped => break,
            Outcome::StartFailed(e) => {
                shared.status.lock().unwrap_or_else(|e| e.into_inner()).last_error = Some(e.clone());
                log::warn!("add-on service {} did not start: {e}", shared.key.label());
                true
            }
            Outcome::Exited { clean, detail } => {
                shared.status.lock().unwrap_or_else(|e| e.into_inner()).last_exit = Some(json!({ "detail": detail, "clean": clean, "ran_s": ran.as_secs_f32() }));
                !clean || ran < Duration::from_secs(2)
            }
        };
        if restart == Restart::Never || (restart == Restart::OnFailure && !failure) {
            shared.set_phase("exited", "finished; restart policy says leave it");
            stopped(&mut stop).await;
            break;
        }
        if ran >= cfg.stable_after {
            consecutive = 0;
        }
        if failure {
            consecutive += 1;
            shared.status.lock().unwrap_or_else(|e| e.into_inner()).failures.push_back(Instant::now());
        }
        let backoff = if failure { (cfg.backoff_initial * 2u32.saturating_pow(consecutive.saturating_sub(1))).min(cfg.backoff_max) } else { cfg.backoff_initial };
        {
            let mut s = shared.status.lock().unwrap_or_else(|e| e.into_inner());
            s.restarts += 1;
            s.phase = "backoff";
            s.detail = format!("restarting in {} ms", backoff.as_millis());
        }
        if sleep_or_stop(backoff, &mut stop).await {
            break;
        }
    }
    shared.set_phase("stopped", "");
}

async fn read_stream(mut r: impl tokio::io::AsyncRead + Unpin, shared: Arc<Shared>) {
    let mut buf = vec![0u8; 4096];
    let mut pending = String::new();
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                shared.touch_output();
                pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                while let Some(pos) = pending.find('\n') {
                    let line: String = pending.drain(..=pos).collect();
                    shared.push_log(line.trim_end());
                }
                if pending.len() > 2048 {
                    shared.push_log(&pending);
                    pending.clear();
                }
            }
        }
    }
    if !pending.is_empty() {
        shared.push_log(&pending);
    }
}

async fn read_frames(mut r: impl tokio::io::AsyncRead + Unpin, shared: Arc<Shared>, hub: Arc<super::camera::FrameHub>) {
    let mut buf = vec![0u8; 64 * 1024];
    let mut split = super::camera::MjpegSplitter::default();
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                shared.touch_output();
                for f in split.push(&buf[..n]) {
                    hub.publish(f);
                }
            }
        }
    }
}

fn launcher_config(cfg: &ServiceConfig, shared: &Shared, cg: Option<&ServiceCgroup>) -> (Value, Limits) {
    let d = &shared.spec.decl;
    let memory_mb = d.memory_mb.min(cfg.max_memory_mb);
    let pids = d.pids.min(cfg.max_pids);
    let cpu = d.cpu_percent.min(cfg.max_cpu_percent);
    let tmp_mb = d.tmp_mb.min(cfg.max_tmp_mb);
    let mut env = serde_json::Map::new();
    env.insert("PATH".into(), json!("/usr/bin:/bin"));
    env.insert("HOME".into(), json!("/tmp"));
    env.insert("LANG".into(), json!("C.UTF-8"));
    env.insert("SCREENTRA_SERVICE".into(), json!(shared.key.component));
    let mut targets = Vec::new();
    for (i, t) in shared.spec.targets.iter().enumerate() {
        let port = RELAY_BASE_PORT + i as u16;
        targets.push(json!({ "port": port }));
        env.insert(format!("SCREENTRA_NET_{}", t.name.to_ascii_uppercase().replace('-', "_")), json!(format!("127.0.0.1:{port}")));
    }
    // With a cgroup the kernel enforces memory; without it the heap limit (RLIMIT_DATA) is the nearest thing.
    let data_mb = if cg.is_some() { 0 } else { memory_mb };
    let config = json!({
        "t": "config",
        "root": shared.spec.root_dir, "app": shared.spec.app_dir, "argv": shared.spec.argv, "env": env,
        "cgroup": cg.map(|c| c.path.display().to_string()),
        "limits": { "nofile": d.nofile, "nproc": pids + LAUNCHER_PIDS, "fsize_mb": 512, "tmp_mb": tmp_mb, "data_mb": data_mb, "cpu_seconds": 0 },
        "targets": targets, "grace_ms": cfg.stop_grace.as_millis() as u64, "nice": cfg.nice, "seccomp": cfg.seccomp,
    });
    (config, Limits { memory_mb, pids: pids + LAUNCHER_PIDS, cpu_percent: cpu })
}

async fn run_once(cfg: &ServiceConfig, cgroups: &'static CgroupManager, shared: &Arc<Shared>, stop: &mut watch::Receiver<bool>) -> Outcome {
    shared.set_phase("starting", "");
    let (_, limits) = launcher_config(cfg, shared, None);
    let (cg, cg_error): (Option<ServiceCgroup>, Option<String>) = if cgroups.enforced() {
        match cgroups.create(&format!("{}-{}", shared.key.addon_id, shared.key.component), &limits) {
            Ok(c) => (Some(c), None),
            Err(e) => (None, Some(e)),
        }
    } else {
        (None, Some(cgroups.status().reason.clone()))
    };
    let (config, _) = launcher_config(cfg, shared, cg.as_ref());

    let cleanup = |cg: &Option<ServiceCgroup>| {
        if let Some(c) = cg {
            c.kill();
            c.remove();
        }
    };

    let (mine, theirs) = match ctl::socketpair() {
        Ok(p) => p,
        Err(e) => return Outcome::StartFailed(format!("socketpair: {e}")),
    };
    let theirs_fd = theirs.as_raw_fd();
    let mut cmd = tokio::process::Command::new(&cfg.launch_bin);
    cmd.env_clear().current_dir("/").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    unsafe {
        cmd.pre_exec(move || {
            if theirs_fd == 3 {
                let fl = libc::fcntl(3, libc::F_GETFD);
                libc::fcntl(3, libc::F_SETFD, fl & !libc::FD_CLOEXEC);
            } else if libc::dup2(theirs_fd, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            cleanup(&cg);
            return Outcome::StartFailed(format!("cannot spawn the launcher {}: {e}", cfg.launch_bin.display()));
        }
    };
    drop(theirs);
    let mut tasks = Vec::new();
    if let Some(o) = child.stdout.take() {
        match shared.spec.sink.clone() {
            Some(hub) => tasks.push(tokio::spawn(read_frames(o, shared.clone(), hub))),
            None => tasks.push(tokio::spawn(read_stream(o, shared.clone()))),
        }
    }
    if let Some(e) = child.stderr.take() {
        tasks.push(tokio::spawn(read_stream(e, shared.clone())));
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    match mine.try_clone() {
        Ok(reader) => {
            let broker = shared.broker.clone();
            std::thread::spawn(move || ctl_reader(reader, tx, broker));
        }
        Err(e) => {
            cleanup(&cg);
            return Outcome::StartFailed(format!("dup: {e}"));
        }
    }

    let finish = |out: Outcome, tasks: Vec<tokio::task::JoinHandle<()>>| async move {
        for t in tasks {
            t.abort();
        }
        out
    };

    // --- handshake
    let fail_start = |e: String| Outcome::StartFailed(e);
    let hello = tokio::time::timeout(cfg.start_timeout, rx.recv()).await;
    let launcher_pid = match hello {
        Ok(Some(m)) if m["t"] == "hello" => m["pid"].as_u64().unwrap_or(0) as u32,
        _ => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            cleanup(&cg);
            return finish(fail_start("the launcher did not say hello".into()), tasks).await;
        }
    };
    shared.status.lock().unwrap_or_else(|e| e.into_inner()).launcher_pid = Some(launcher_pid);
    if ctl::send(mine.as_raw_fd(), &config, None).is_err() {
        let _ = child.start_kill();
        let _ = child.wait().await;
        cleanup(&cg);
        return finish(fail_start("cannot send the configuration".into()), tasks).await;
    }
    let ready = tokio::time::timeout(cfg.start_timeout, rx.recv()).await;
    let report = match ready {
        Ok(Some(m)) if m["t"] == "ready" => m["report"].clone(),
        Ok(Some(m)) if m["t"] == "error" => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            cleanup(&cg);
            return finish(fail_start(m["msg"].as_str().unwrap_or("launcher error").to_string()), tasks).await;
        }
        Ok(Some(m)) if m["t"] == "exit" => {
            // A component that exits immediately still counts as a (very short) run.
            let _ = child.wait().await;
            cleanup(&cg);
            let code = m["code"].as_i64().unwrap_or(-1);
            return finish(Outcome::Exited { clean: code == 0, detail: m.to_string() }, tasks).await;
        }
        _ => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            cleanup(&cg);
            return finish(fail_start("the launcher did not become ready".into()), tasks).await;
        }
    };

    // --- verify what the launcher claims against the kernel's view
    let sb = &report["sandbox"];
    let weak: Vec<&str> = ["fs_confined", "caps_dropped", "no_new_privs", "seccomp"].into_iter().filter(|k| sb[*k] != true).collect();
    let cgroup_joined = report["cgroup"]["joined"] == true;
    let mut cgroup_verified = false;
    if let Some(c) = &cg {
        let line = std::fs::read_to_string(format!("/proc/{launcher_pid}/cgroup")).unwrap_or_default();
        let leaf = c.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        cgroup_verified = cgroup_joined && !leaf.is_empty() && line.contains(&leaf);
    }
    let mut problems: Vec<String> = Vec::new();
    if cfg.require_sandbox && !weak.is_empty() {
        problems.push(format!("sandbox weaker than required: {}", weak.join(", ")));
    }
    if cg.is_some() && !cgroup_verified {
        problems.push("the launcher is not in its service cgroup".into());
    }
    {
        let mut s = shared.status.lock().unwrap_or_else(|e| e.into_inner());
        s.enforced = json!({
            "sandbox": report["sandbox"], "namespaces": report["namespaces"], "launcher": report["launcher"], "listening": report["listening"],
            "cgroup": { "used": cg.is_some(), "verified": cgroup_verified, "path": cg.as_ref().map(|c| c.path.display().to_string()), "applied": cg.as_ref().map(|c| c.applied.clone()), "fallback_reason": cg_error },
            "memory": if cg.is_some() { "cgroup memory.max" } else { "RLIMIT_DATA (heap/anonymous mappings only)" },
            "cpu": if cg.as_ref().is_some_and(|c| c.applied.iter().any(|a| a == "cpu.max")) { "cgroup cpu.max" } else { "NOT enforced (nice only)" },
            "pids": if cg.is_some() { "cgroup pids.max + RLIMIT_NPROC" } else { "RLIMIT_NPROC" },
            "limits": { "memory_mb": limits.memory_mb, "pids": limits.pids, "cpu_percent": limits.cpu_percent },
        });
    }
    if !problems.is_empty() {
        let _ = ctl::send(mine.as_raw_fd(), &json!({ "t": "stop" }), None);
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        cleanup(&cg);
        return finish(fail_start(problems.join("; ")), tasks).await;
    }

    // --- running
    let run_started = Instant::now();
    shared.touch_output();
    {
        let mut s = shared.status.lock().unwrap_or_else(|e| e.into_inner());
        s.phase = "running";
        s.detail = String::new();
        s.started_at = Some(run_started);
        s.last_error = None;
    }
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut last_sample = Instant::now() - cfg.sample_every;
    let outcome = loop {
        tokio::select! {
            m = rx.recv() => match m {
                Some(m) if m["t"] == "exit" => {
                    let code = m["code"].as_i64().unwrap_or(-1);
                    let sig = m["signal"].as_i64().unwrap_or(0);
                    break Outcome::Exited { clean: code == 0, detail: format!("code={code} signal={sig}") };
                }
                Some(_) => {}
                None => break Outcome::Exited { clean: false, detail: "control channel closed".into() },
            },
            st = child.wait() => {
                // The launcher sends `exit` just before it exits; prefer that (it carries the component's real
                // status) over the bare launcher status when both are ready.
                let mut real = None;
                let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
                while let Ok(Some(m)) = tokio::time::timeout_at(deadline, rx.recv()).await {
                    if m["t"] == "exit" {
                        real = Some(m);
                        break;
                    }
                }
                break match real {
                    Some(m) => {
                        let code = m["code"].as_i64().unwrap_or(-1);
                        let sig = m["signal"].as_i64().unwrap_or(0);
                        Outcome::Exited { clean: code == 0, detail: format!("code={code} signal={sig}") }
                    }
                    None => Outcome::Exited { clean: false, detail: format!("launcher exited: {}", st.map(|s| s.to_string()).unwrap_or_default()) },
                };
            }
            _ = stopped(stop) => {
                let _ = ctl::send(mine.as_raw_fd(), &json!({ "t": "stop" }), None);
                let _ = tokio::time::timeout(cfg.stop_grace + Duration::from_secs(2), async {
                    while let Some(m) = rx.recv().await { if m["t"] == "exit" { break; } }
                }).await;
                break Outcome::Stopped;
            }
            _ = tick.tick() => {
                if shared.spec.decl.health_silence_s > 0 {
                    let silent_ms = (shared.epoch.elapsed().as_millis() as u64).saturating_sub(shared.last_output_ms.load(Ordering::Relaxed));
                    if silent_ms > shared.spec.decl.health_silence_s * 1000 {
                        shared.push_log("[supervisor] no output for too long: restarting");
                        break Outcome::Exited { clean: false, detail: format!("watchdog: silent for {} s", silent_ms / 1000) };
                    }
                }
                if last_sample.elapsed() >= cfg.sample_every {
                    last_sample = Instant::now();
                    if let Some(c) = &cg {
                        shared.status.lock().unwrap_or_else(|e| e.into_inner()).stats = c.stats();
                    }
                }
            }
        }
    };
    // Final numbers (peak memory, OOM kills) before the group is torn down.
    if let Some(c) = &cg {
        shared.status.lock().unwrap_or_else(|e| e.into_inner()).stats = c.stats();
    }
    // Make sure nothing is left: the cgroup kill takes every process (also ones that escaped the PID namespace
    // accounting), the launcher goes with the control channel.
    cleanup(&cg);
    drop(mine);
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
    finish(outcome, tasks).await
}

