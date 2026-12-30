//! Phase 2c tests: the cgroup manager, the supervisor and the hostile service fixtures.
//!
//! Tests that run real components need the launcher binary (`SCREENTRA_CAST_ADDON_LAUNCH_BIN`) and
//! `/usr/bin/python3` (the harmless fixture is a Python script); without them they print `SKIP` and return.
//! Tests that need real cgroup delegation print `NOTE` and exercise the rlimit fallback instead — so the same
//! suite is meaningful both inside a delegated scope (`systemd-run --user --scope`) and outside one.
//! Nothing here touches the network beyond 127.0.0.1, the real service, sudo or systemctl.

use super::super::cgroup::{CgroupManager, Limits};
use super::super::service::*;
use super::*;
use crate::addon_pkg::manifest::PackageManifest;
use serde_json::{json, Value};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

const PY: &str = "/usr/bin/python3";

fn launch_bin() -> Option<PathBuf> {
    std::env::var(ENV_LAUNCH_BIN).ok().map(PathBuf::from).filter(|p| p.is_file())
}

macro_rules! need_launcher {
    () => {
        match launch_bin() {
            Some(p) if Path::new(PY).exists() => p,
            _ => {
                eprintln!("SKIP (not run): set SCREENTRA_CAST_ADDON_LAUNCH_BIN to screentra-addon-launch (and have {PY})");
                return;
            }
        }
    };
}

const SCRIPT: &str = r#"#!/usr/bin/python3
import os, sys, time, json, socket
mode = sys.argv[1]
def out(**k):
    print(json.dumps(k), flush=True)
if mode == "ok":
    out(event="up", pid=os.getpid(), uid=os.getuid(), cwd=os.getcwd())
    while True:
        time.sleep(0.3)
        out(event="beat")
elif mode == "crash":
    out(event="crash")
    sys.exit(3)
elif mode == "silent":
    out(event="up")
    time.sleep(3600)
elif mode == "forkbomb":
    kids = 0
    err = None
    for i in range(5000):
        try:
            pid = os.fork()
        except OSError as e:
            err = e.errno
            break
        if pid == 0:
            os.execv("/usr/bin/sleep", ["sleep", "3600", sys.argv[2]])
        kids += 1
    out(event="forkbomb", forked=kids, errno=err)
    time.sleep(3600)
elif mode == "membomb":
    chunks = []
    err = None
    try:
        for i in range(4096):
            b = bytearray(4 * 1024 * 1024)
            b[::4096] = b"x" * len(b[::4096])
            chunks.append(b)
            if i % 8 == 0:
                out(event="mem", mib=len(chunks) * 4)
    except MemoryError:
        err = "MemoryError"
    out(event="membomb", mib=len(chunks) * 4, err=err)
    time.sleep(3600)
elif mode == "cpuspin":
    out(event="spin")
    while True:
        pass
elif mode == "net":
    addr = os.environ["SCREENTRA_NET_ECHO"]
    host, port = addr.split(":")
    res = {}
    try:
        s = socket.create_connection((host, int(port)), timeout=5)
        s.sendall(b"ping-from-service")
        res["echo"] = s.recv(100).decode()
    except OSError as e:
        res["error"] = e.errno or str(e)
    try:
        socket.create_connection(("1.1.1.1", 443), timeout=3)
        res["internet"] = True
    except OSError as e:
        res["internet"] = False
        res["internet_errno"] = e.errno
    out(event="net", **res)
    time.sleep(3600)
"#;

struct SW {
    store: TestStore,
    key: SigningKey,
    trust: Arc<TrustStore>,
    loader: Arc<AddonLoader>,
    sup: Arc<Supervisor>,
    run_dir: PathBuf,
}

impl Drop for SW {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.run_dir);
    }
}

static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn test_cfg(bin: PathBuf) -> ServiceConfig {
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let run = std::env::temp_dir().join(format!("addon-svc-test-{}-{n}", std::process::id()));
    let mut c = ServiceConfig::new(bin, run);
    c.backoff_initial = Duration::from_millis(100);
    c.backoff_max = Duration::from_millis(400);
    c.cooldown = Duration::from_millis(1500);
    c.failure_window = Duration::from_secs(60);
    c.sample_every = Duration::from_millis(200);
    c.stop_grace = Duration::from_secs(1);
    c.start_timeout = Duration::from_secs(20);
    c
}

fn sw(bin: PathBuf, tweak: impl FnOnce(&mut ServiceConfig)) -> SW {
    let mut cfg = test_cfg(bin);
    tweak(&mut cfg);
    let run_dir = cfg.run_dir.clone();
    let key = key();
    let trust = Arc::new(store_with(vec![trust_key(&key, Tier::Local, &["acme"])]));
    let store = TestStore::new("svc");
    let loader = Arc::new(AddonLoader::new(
        PackageStore::new(store.root().to_path_buf()),
        Arc::new(StaticTrust(trust.clone())),
    ));
    let sup = Arc::new(Supervisor::new(cfg, CgroupManager::global()));
    SW { store, key, trust, loader, sup, run_dir }
}

impl SW {
    fn install(&self, id: &str, mode: &str, marker: &str, decl: Value, targets: Value) {
        let mut caps = vec![];
        if !decl.is_null() {
            caps.push(json!({ "kind": "service_runtime", "services": [decl] }));
        }
        if !targets.is_null() {
            caps.push(json!({ "kind": "network_connect", "targets": targets }));
        }
        let manifest: PackageManifest = serde_json::from_value(json!({
            "schema_version": 2, "id": id, "name": "Svc", "version": "1.0.0",
            "components": [{ "type": "service", "id": "svc", "exec": ["bin/svc.py", mode, marker] }],
            "capabilities": caps
        }))
        .unwrap();
        let files = BTreeMap::from([("bin/svc.py".to_string(), SCRIPT.as_bytes().to_vec())]);
        let bytes = build_signed_package(manifest, &files, &self.key, signed_at()).unwrap();
        let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "upload", seed: false };
        self.store.install(&raw(&bytes), &self.trust, &opts).map_err(|f| f.error).unwrap();
    }

    fn approve(&self, id: &str) {
        self.store.set_approval(id, "services", true, "test-admin", now()).map_err(|f| f.error).unwrap();
        let (state, _) = self.store.set_enabled(id, true, now()).map_err(|f| f.error).unwrap();
        assert!(state.is_active());
    }

    async fn reconcile(&self) -> Reconciled {
        self.sup.reconcile(&self.loader, now()).await
    }

    fn entry(&self, id: &str) -> Option<Value> {
        self.sup.status()["services"].as_array().unwrap().iter().find(|s| s["addon"] == id).cloned()
    }

    /// Poll until `pred(entry)` or panic with the last status.
    async fn wait(&self, id: &str, secs: u64, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(e) = self.entry(id) {
                if pred(&e) {
                    return e;
                }
            }
            if Instant::now() > deadline {
                panic!("timed out waiting for {what}; status: {}", serde_json::to_string_pretty(&self.sup.status()).unwrap());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn log_event(entry: &Value, event: &str) -> Option<Value> {
    entry["log_tail"].as_array()?.iter().rev().filter_map(|l| serde_json::from_str::<Value>(l.as_str()?).ok()).find(|v| v["event"] == event)
}

fn pids_with_marker(marker: &str) -> Vec<u32> {
    let mut v = vec![];
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if pid == std::process::id() {
            continue;
        }
        if let Ok(c) = std::fs::read(format!("/proc/{pid}/cmdline")) {
            if String::from_utf8_lossy(&c).contains(marker) {
                v.push(pid);
            }
        }
    }
    v
}

async fn wait_gone(marker: &str, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if pids_with_marker(marker).is_empty() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

async fn wait_present(marker: &str, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if !pids_with_marker(marker).is_empty() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

// ---- pure tests ---------------------------------------------------------------

#[test]
fn address_policy_allows_the_lan_but_never_this_machine_or_metadata() {
    for ok in ["192.168.1.20", "10.0.0.5", "172.16.3.4", "8.8.8.8", "2001:db8::5", "fd00::1", "::ffff:192.168.1.5"] {
        assert!(addr_allowed(ok.parse().unwrap(), false), "{ok}");
    }
    for no in ["127.0.0.1", "127.9.9.9", "::1", "0.0.0.0", "::", "169.254.169.254", "fe80::1", "224.0.0.1", "ff02::1", "255.255.255.255", "240.0.0.1", "::ffff:127.0.0.1", "0.1.2.3"] {
        assert!(!addr_allowed(no.parse().unwrap(), false), "{no}");
    }
    assert!(addr_allowed("127.0.0.1".parse().unwrap(), true));
    assert!(!addr_allowed("169.254.169.254".parse().unwrap(), true));
}

fn fake_cgroup_tree(controllers: &str, procs: &str) -> (PathBuf, PathBuf, PathBuf) {
    let d = std::env::temp_dir().join(format!("fake-cg-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    let root = d.join("cg");
    std::fs::create_dir_all(root.join("a")).unwrap();
    std::fs::write(root.join("cgroup.controllers"), "cpu memory pids").unwrap();
    std::fs::write(root.join("a/cgroup.controllers"), controllers).unwrap();
    std::fs::write(root.join("a/cgroup.procs"), procs).unwrap();
    std::fs::write(root.join("a/cgroup.subtree_control"), "").unwrap();
    let own = d.join("self");
    std::fs::write(&own, "0::/a\n").unwrap();
    (d, root, own)
}

#[test]
fn cgroup_manager_moves_only_its_own_lineage_creates_limited_groups_and_reports_why_not() {
    // Happy path on a fake tree (plain files): limits are written exactly, the manager leaf gets our pid.
    let pid = std::process::id();
    let (d, root, own) = fake_cgroup_tree("cpu memory pids", &format!("{pid}\n"));
    let m = CgroupManager::detect_at(&root, &own, None);
    assert!(m.enforced(), "{}", m.status().reason);
    assert!(m.status().moved_manager);
    assert_eq!(std::fs::read_to_string(root.join("a/addon-mgr/cgroup.procs")).unwrap().trim(), pid.to_string());
    assert_eq!(std::fs::read_to_string(root.join("a/cgroup.subtree_control")).unwrap().trim(), "+cpu +memory +pids".replace("+cpu +memory +pids", "+memory +pids +cpu"));
    let cg = m.create("my svc/../x!", &Limits { memory_mb: 64, pids: 10, cpu_percent: 150 }).unwrap();
    let name = cg.path.file_name().unwrap().to_string_lossy().to_string();
    assert!(name.starts_with("my-svc----x-"), "{name}");
    let read = |f: &str| std::fs::read_to_string(cg.path.join(f)).unwrap();
    assert_eq!(read("memory.max"), (64u64 * 1024 * 1024).to_string());
    assert_eq!(read("pids.max"), "10");
    assert_eq!(read("cpu.max"), "150000 100000");
    assert_eq!(read("memory.swap.max"), "0");
    assert_eq!(read("memory.oom.group"), "1");
    assert!(cg.applied.contains(&"cpu.max".to_string()));
    let _ = std::fs::remove_dir_all(&d);

    // No cpu controller: the CPU limit is simply not applied (and not claimed).
    let (d, root, own) = fake_cgroup_tree("memory pids", &format!("{pid}\n"));
    let m = CgroupManager::detect_at(&root, &own, None);
    assert!(m.enforced());
    let cg = m.create("x", &Limits { memory_mb: 64, pids: 10, cpu_percent: 50 }).unwrap();
    assert!(!cg.applied.contains(&"cpu.max".to_string()) && !cg.path.join("cpu.max").exists());
    let _ = std::fs::remove_dir_all(&d);

    // Refusals, each with a reason an administrator can act on.
    let (d, root, own) = fake_cgroup_tree("cpu pids", "");
    let m = CgroupManager::detect_at(&root, &own, None);
    assert!(!m.enforced() && m.status().reason.contains("memory controller is not delegated"), "{}", m.status().reason);
    let _ = std::fs::remove_dir_all(&d);
    let (d, root, own) = fake_cgroup_tree("cpu memory pids", "1\n");
    let m = CgroupManager::detect_at(&root, &own, None);
    assert!(!m.enforced() && m.status().reason.contains("unrelated process"), "{}", m.status().reason);
    assert!(!root.join("a/addon-mgr/cgroup.procs").exists(), "must not have moved a stranger");
    let _ = std::fs::remove_dir_all(&d);
    let (d, root, own) = fake_cgroup_tree("cpu memory pids", &format!("{pid}\n"));
    let m = CgroupManager::detect_at(&root, &own, Some(&root.join("a")));
    assert!(!m.enforced() && m.status().reason.contains("holds processes"), "{}", m.status().reason);
    let _ = std::fs::remove_dir_all(&d);
    let m = CgroupManager::detect_at(Path::new("/nonexistent-cgroup-root"), Path::new("/proc/self/cgroup"), None);
    assert!(!m.enforced() && m.status().reason.contains("not mounted"));
    assert!(m.create("x", &Limits { memory_mb: 16, pids: 8, cpu_percent: 10 }).is_err());
}

#[test]
fn the_real_cgroup_manager_limits_and_kills_a_real_process_when_delegation_is_available() {
    let m = CgroupManager::global();
    if !m.enforced() {
        eprintln!("NOTE: cgroup v2 limits are NOT available here ({}); the rlimit fallback is what the service tests exercise", m.status().reason);
        return;
    }
    let cg = m.create("unit", &Limits { memory_mb: 32, pids: 5, cpu_percent: 20 }).unwrap();
    for f in ["memory.max", "pids.max", "cpu.max"] {
        assert!(cg.applied.contains(&f.to_string()) || f == "cpu.max", "{f} not applied: {:?}", cg.applied);
    }
    let mut child = std::process::Command::new("/usr/bin/sleep").arg("3000.77").spawn().unwrap();
    std::fs::write(cg.path.join("cgroup.procs"), child.id().to_string()).expect("moving a child into its limited cgroup");
    assert_eq!(cg.pids_current(), 1);
    let stats = cg.stats();
    assert_eq!(stats["memory_max"], (32u64 * 1024 * 1024).to_string());
    assert_eq!(stats["pids_max"], "5");
    cg.kill();
    let status = child.wait().unwrap();
    assert!(!status.success(), "cgroup.kill must SIGKILL the member: {status:?}");
    cg.remove();
    assert!(!cg.path.exists());
    eprintln!("MEASURED real cgroup: limits applied {:?}, member killed with cgroup.kill, group removed", stats["applied"]);
}

// ---- supervisor, real components ----------------------------------------------

#[tokio::test]
async fn e2e_a_service_needs_the_approval_runs_confined_and_dies_when_it_is_revoked() {
    let bin = need_launcher!();
    let w = sw(bin, |_| {});
    let marker = "mk-approve-9101";
    w.install("acme.svc-a", "ok", marker, Value::Null, Value::Null);
    // Installed but not approved/enabled: nothing starts.
    assert_eq!(w.reconcile().await, Reconciled::default());
    assert!(pids_with_marker(marker).is_empty());
    w.approve("acme.svc-a");
    let t_start = Instant::now();
    let r = w.reconcile().await;
    assert_eq!(r.started, vec!["acme.svc-a/svc".to_string()], "{r:?}");
    let e = w.wait("acme.svc-a", 30, "the service to run", |e| e["phase"] == "running" && log_event(e, "beat").is_some()).await;
    eprintln!("MEASURED service start: reconcile -> running (staged, cgroup, 6 namespaces, pivot_root, seccomp, first output) in {:?}", t_start.elapsed());
    // What the component sees of itself: pid 2 of its own PID namespace, our uid, /tmp as home.
    let up = log_event(&e, "up").unwrap();
    assert_eq!(up["pid"], 2, "{up}");
    assert_eq!(up["cwd"], "/tmp");
    assert_eq!(up["uid"].as_u64().unwrap() as u32, unsafe { libc::getuid() });
    // What the supervisor verified.
    let enf = &e["enforced"];
    for k in ["fs_confined", "caps_dropped", "no_new_privs", "seccomp"] {
        assert_eq!(enf["sandbox"][k], true, "{k}: {enf}");
    }
    assert_eq!(enf["namespaces"]["pid"], true);
    assert_eq!(enf["launcher"], json!({ "caps_dropped": true, "seccomp": true }));
    let cg_on = CgroupManager::global().enforced();
    assert_eq!(enf["cgroup"]["used"], cg_on);
    if cg_on {
        assert_eq!(enf["cgroup"]["verified"], true, "{enf}");
        assert_eq!(enf["memory"], "cgroup memory.max");
    } else {
        eprintln!("NOTE: cgroup fallback in use: {}", enf["cgroup"]["fallback_reason"]);
        assert_eq!(enf["memory"], "RLIMIT_DATA (heap/anonymous mappings only)");
        assert_eq!(enf["cpu"], "NOT enforced (nice only)");
    }
    assert!(wait_present(marker, 5).await);
    // Revoke the approval: pruned at once, process tree gone.
    w.store.set_approval("acme.svc-a", "services", false, "test-admin", now()).map_err(|f| f.error).unwrap();
    let stopped = w.sup.prune(&w.loader, now()).await;
    assert_eq!(stopped, vec!["acme.svc-a/svc".to_string()]);
    assert!(wait_gone(marker, 5).await, "service survived revocation");
    assert!(w.entry("acme.svc-a").is_none());
    assert_eq!(w.reconcile().await, Reconciled::default(), "revoked: must not restart");
}

#[tokio::test]
async fn e2e_disable_stops_the_service_through_the_runtime_hooks() {
    let bin = need_launcher!();
    let w = sw(bin, |_| {});
    let marker = "mk-disable-9102";
    w.install("acme.svc-b", "ok", marker, Value::Null, Value::Null);
    w.approve("acme.svc-b");
    w.reconcile().await;
    w.wait("acme.svc-b", 30, "running", |e| e["phase"] == "running").await;
    assert!(wait_present(marker, 5).await);
    let resolver = Arc::new(MockResolver::default());
    let gateway = Gateway::new(w.loader.clone(), Fetcher::new(resolver, Arc::new(MockTransport::default())), Arc::new(MemorySecrets::default()), GatewayConfig::default());
    let rt = Runtime::new(gateway, PathBuf::from("/nonexistent/kill-file")).with_services(w.sup.clone());
    // Disable → the sweep notices the add-on is inactive and stops the service.
    w.store.set_enabled("acme.svc-b", false, now()).map_err(|f| f.error).unwrap();
    assert_eq!(rt.enforce(now()).await, 1);
    assert!(wait_gone(marker, 5).await);
    // Direct hook as well (what the admin handlers call).
    w.approve("acme.svc-b");
    w.reconcile().await;
    w.wait("acme.svc-b", 30, "running again", |e| e["phase"] == "running").await;
    rt.stop_addon("acme.svc-b").await;
    assert!(wait_gone(marker, 5).await);
    assert_eq!(w.sup.live(), 0);
}

#[tokio::test]
async fn e2e_crashing_service_backs_off_then_trips_the_breaker_pauses_and_resumes() {
    let bin = need_launcher!();
    let w = sw(bin, |_| {});
    w.install("acme.svc-c", "crash", "mk-crash-9103", Value::Null, Value::Null);
    w.approve("acme.svc-c");
    w.reconcile().await;
    let t0 = Instant::now();
    let e = w.wait("acme.svc-c", 30, "the breaker to open", |e| e["phase"] == "paused").await;
    let to_pause = t0.elapsed();
    let restarts_at_pause = e["restarts"].as_u64().unwrap();
    assert!(restarts_at_pause >= 3, "{e}");
    assert!(e["paused_for_s"].as_u64().is_some());
    // While paused nothing is started.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let e2 = w.entry("acme.svc-c").unwrap();
    assert_eq!(e2["phase"], "paused");
    assert_eq!(e2["restarts"].as_u64().unwrap(), restarts_at_pause, "a paused service must not be started");
    // After the cooldown it is tried again (half-open) and fails again.
    let e3 = w.wait("acme.svc-c", 20, "the retry after the cooldown", |e| e["restarts"].as_u64().unwrap() > restarts_at_pause).await;
    assert!(e3["last_exit"]["detail"].as_str().unwrap().contains("code=3"), "{e3}");
    eprintln!("MEASURED breaker: opened after {:?} ({} restarts, backoff 100/200/400 ms), cooldown 1.5 s then retried", to_pause, restarts_at_pause);
    w.sup.stop_all().await;
}

#[tokio::test]
async fn e2e_silent_service_is_restarted_by_the_output_watchdog() {
    let bin = need_launcher!();
    let w = sw(bin, |_| {});
    let marker = "mk-silent-9104";
    w.install("acme.svc-d", "silent", marker, json!({ "component": "svc", "health_silence_s": 5 }), Value::Null);
    w.approve("acme.svc-d");
    w.reconcile().await;
    let t0 = Instant::now();
    let e = w.wait("acme.svc-d", 40, "the watchdog restart", |e| e["restarts"].as_u64().unwrap() >= 1).await;
    assert!(e["last_exit"]["detail"].as_str().unwrap().contains("watchdog"), "{e}");
    eprintln!("MEASURED watchdog: silent service restarted after {:?} (health_silence_s=5)", t0.elapsed());
    w.sup.stop_all().await;
    assert!(wait_gone(marker, 5).await);
}

#[tokio::test]
async fn e2e_fork_bomb_is_capped_and_cleaned_up() {
    let bin = need_launcher!();
    let w = sw(bin, |_| {});
    let marker = "mk-fork-9105";
    w.install("acme.svc-e", "forkbomb", marker, json!({ "component": "svc", "pids": 16, "restart": "never" }), Value::Null);
    w.approve("acme.svc-e");
    w.reconcile().await;
    let t0 = Instant::now();
    let e = w.wait("acme.svc-e", 40, "the fork bomb report", |e| log_event(e, "forkbomb").is_some()).await;
    let fb = log_event(&e, "forkbomb").unwrap();
    let forked = fb["forked"].as_u64().unwrap();
    assert!(forked < 16, "limit pids=16 must hold, forked {forked}");
    assert_eq!(fb["errno"], 11, "EAGAIN expected: {fb}");
    if CgroupManager::global().enforced() {
        let stats = w.wait("acme.svc-e", 5, "stats", |e| e["stats"]["pids_max"] != Value::Null).await["stats"].clone();
        assert_eq!(stats["pids_max"], "19", "{stats}");
        assert!(stats["pids_current"].as_u64().unwrap() <= 19);
    }
    eprintln!("MEASURED fork bomb in a service: stopped at {forked} extra processes (pids=16) after {:?}, cgroup={}", t0.elapsed(), CgroupManager::global().enforced());
    w.sup.stop_all().await;
    assert!(wait_gone(marker, 5).await, "fork bomb children survived: {:?}", pids_with_marker(marker));
}

#[tokio::test]
async fn e2e_memory_bomb_is_stopped_by_the_memory_limit() {
    let bin = need_launcher!();
    let w = sw(bin, |_| {});
    w.install("acme.svc-f", "membomb", "mk-mem-9106", json!({ "component": "svc", "memory_mb": 64, "restart": "never" }), Value::Null);
    w.approve("acme.svc-f");
    w.reconcile().await;
    let cg = CgroupManager::global().enforced();
    if cg {
        // The kernel OOM-kills the whole group: the supervisor sees a non-clean exit and the group's counters.
        let e = w.wait("acme.svc-f", 40, "the OOM kill", |e| e["phase"] == "exited").await;
        assert_eq!(e["last_exit"]["clean"], false, "{e}");
        assert!(e["stats"]["oom_kills"].as_u64().unwrap_or(0) >= 1, "no OOM kill recorded: {}", e["stats"]);
        let peak = e["stats"]["memory_peak"].as_u64().unwrap_or(0);
        assert!(peak <= 64 * 1024 * 1024, "peak {peak} above the limit");
        eprintln!("MEASURED memory bomb (cgroup memory.max=64 MiB): OOM-killed, peak {} MiB, oom_kills={}", peak / 1048576, e["stats"]["oom_kills"]);
    } else {
        let e = w.wait("acme.svc-f", 40, "MemoryError", |e| log_event(e, "membomb").is_some()).await;
        let mb = log_event(&e, "membomb").unwrap();
        assert_eq!(mb["err"], "MemoryError");
        assert!(mb["mib"].as_u64().unwrap() <= 64, "{mb}");
        eprintln!("MEASURED memory bomb (RLIMIT_DATA fallback, 64 MiB): MemoryError after {} MiB", mb["mib"]);
    }
    w.sup.stop_all().await;
}

#[tokio::test]
async fn e2e_cpu_spin_is_throttled_by_the_cpu_limit_where_cgroups_allow_it() {
    let bin = need_launcher!();
    let w = sw(bin, |_| {});
    w.install("acme.svc-g", "cpuspin", "mk-cpu-9107", json!({ "component": "svc", "cpu_percent": 10, "restart": "never" }), Value::Null);
    w.approve("acme.svc-g");
    w.reconcile().await;
    let e = w.wait("acme.svc-g", 30, "running", |e| e["phase"] == "running" && e["stats"]["cpu_usage_usec"].is_u64() || e["phase"] == "running" && !CgroupManager::global().enforced()).await;
    if e["enforced"]["cpu"] != "cgroup cpu.max" {
        eprintln!("NOTE: CPU limit NOT enforced here (reported as: {}) — only `nice`", e["enforced"]["cpu"]);
        assert_eq!(e["enforced"]["cpu"], "NOT enforced (nice only)");
        w.sup.stop_all().await;
        return;
    }
    let u1 = e["stats"]["cpu_usage_usec"].as_u64().unwrap();
    let t1 = Instant::now();
    tokio::time::sleep(Duration::from_secs(4)).await;
    let e2 = w.entry("acme.svc-g").unwrap();
    let u2 = e2["stats"]["cpu_usage_usec"].as_u64().unwrap();
    let wall = t1.elapsed().as_micros() as f64;
    let used = (u2 - u1) as f64 / wall;
    eprintln!("MEASURED cpu spin with cpu.max=10%: used {:.1}% of one CPU over {:.1} s (throttled_usec={})", used * 100.0, wall / 1e6, e2["stats"]["cpu_throttled_usec"]);
    assert!(used < 0.25, "a spinning service used {:.0}% of a CPU despite a 10% limit", used * 100.0);
    w.sup.stop_all().await;
}

fn echo_server() -> (u16, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        if let Ok((mut c, _)) = l.accept() {
            let mut buf = [0u8; 256];
            while let Ok(n) = c.read(&mut buf) {
                if n == 0 || c.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    });
    (port, h)
}

#[tokio::test]
async fn e2e_network_reaches_only_the_declared_target_and_only_through_the_policy() {
    let bin = need_launcher!();
    // Loopback targets allowed (test knob): the declared echo server answers, the internet does not.
    let (port, h) = echo_server();
    let w = sw(bin.clone(), |c| c.allow_loopback_targets = true);
    w.install("acme.svc-h", "net", "mk-net-9108", json!({ "component": "svc", "restart": "never" }),
        json!([{ "name": "echo", "component": "svc", "host": "127.0.0.1", "port": port }]));
    w.approve("acme.svc-h");
    w.reconcile().await;
    let e = w.wait("acme.svc-h", 30, "the net report", |e| log_event(e, "net").is_some()).await;
    let n = log_event(&e, "net").unwrap();
    assert_eq!(n["echo"], "ping-from-service", "{n}");
    assert_eq!(n["internet"], false, "{n}");
    assert!([101, 113].contains(&n["internet_errno"].as_i64().unwrap()), "{n}");
    assert_eq!(e["network"]["connects_ok"], 1);
    w.sup.stop_all().await;
    let _ = h.join();

    // Default policy: the same manifest cannot reach loopback (this machine's own services).
    let (port2, _h2) = echo_server();
    let w2 = sw(bin, |_| {});
    w2.install("acme.svc-i", "net", "mk-net-9109", json!({ "component": "svc", "restart": "never" }),
        json!([{ "name": "echo", "component": "svc", "host": "127.0.0.1", "port": port2 }]));
    w2.approve("acme.svc-i");
    w2.reconcile().await;
    let e = w2.wait("acme.svc-i", 30, "the net report", |e| log_event(e, "net").is_some()).await;
    let n = log_event(&e, "net").unwrap();
    assert_ne!(n["echo"], "ping-from-service", "{n}");
    assert!(e["network"]["connects_refused"].as_u64().unwrap() >= 1, "{e}");
    assert_eq!(e["network"]["connects_ok"], 0);
    w2.sup.stop_all().await;
}

#[test]
fn e2e_nothing_survives_the_server_runtime_going_away() {
    let bin = need_launcher!();
    let marker = "mk-orphan-9110";
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let w = sw(bin, |_| {});
    rt.block_on(async {
        w.install("acme.svc-j", "ok", marker, Value::Null, Value::Null);
        w.approve("acme.svc-j");
        w.reconcile().await;
        w.wait("acme.svc-j", 30, "running", |e| e["phase"] == "running").await;
        assert!(wait_present(marker, 5).await);
    });
    // The runtime (and every supervisor task and child handle with it) is dropped without any graceful stop —
    // what a crashing server looks like from the service's side.
    drop(rt);
    let t = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline && !pids_with_marker(marker).is_empty() {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(pids_with_marker(marker).is_empty(), "orphans: {:?}", pids_with_marker(marker));
    eprintln!("MEASURED orphan cleanup after the supervisor was dropped without stop: all gone after {:?}", t.elapsed());
}

#[tokio::test]
async fn e2e_updating_the_package_replaces_the_running_service() {
    let bin = need_launcher!();
    let w = sw(bin, |_| {});
    let marker = "mk-upd-9111";
    w.install("acme.svc-k", "ok", marker, Value::Null, Value::Null);
    w.approve("acme.svc-k");
    w.reconcile().await;
    w.wait("acme.svc-k", 30, "running", |e| e["phase"] == "running").await;
    // Same id, new version: a fresh grant (so no approval) — the old service must stop and the new one stay off.
    let manifest: PackageManifest = serde_json::from_value(json!({
        "schema_version": 2, "id": "acme.svc-k", "name": "Svc", "version": "1.1.0",
        "components": [{ "type": "service", "id": "svc", "exec": ["bin/svc.py", "ok", marker] }]
    }))
    .unwrap();
    let files = BTreeMap::from([("bin/svc.py".to_string(), SCRIPT.as_bytes().to_vec())]);
    let bytes = build_signed_package(manifest, &files, &w.key, signed_at()).unwrap();
    let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "upload", seed: false };
    w.store.install(&raw(&bytes), &w.trust, &opts).map_err(|f| f.error).unwrap();
    let r = w.reconcile().await;
    assert_eq!(r.stopped, vec!["acme.svc-k/svc".to_string()], "{r:?}");
    assert!(r.started.is_empty());
    assert!(wait_gone(marker, 5).await);
}

// ------------------------------------------------------------------ Phase 5: camera relay instances

mod camera_relay {
    use super::*;
    use crate::addon_runtime::camera::*;

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rtsp_testsrc_server.py");

    impl SW {
        fn install_camera(&self, id: &str) {
            let manifest: PackageManifest = serde_json::from_value(json!({
                "schema_version": 2, "id": id, "name": "Cam", "version": "1.0.0",
                "components": [{ "type": "service", "id": "relay", "exec": ["bin/svc.py", "ok", "unused"] }],
                "capabilities": [{ "kind": "service_runtime", "services": [{ "component": "relay", "memory_mb": 256, "pids": 32 }] }]
            }))
            .unwrap();
            let files = BTreeMap::from([("bin/svc.py".to_string(), SCRIPT.as_bytes().to_vec())]);
            let bytes = build_signed_package(manifest, &files, &self.key, signed_at()).unwrap();
            let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "upload", seed: false };
            self.store.install(&raw(&bytes), &self.trust, &opts).map_err(|f| f.error).unwrap();
        }
    }

    /// The player mounts a widget through `/api/addons/{id}/public`.  The camera add-on has a widget but no
    /// channels: the descriptor must exist for the first-party signed package (regression: it answered 404 and
    /// the player slot stayed blank), still not for a local-key copy, and an add-on whose only channels are
    /// private stays hidden.
    #[test]
    fn channel_less_first_party_widget_has_a_public_descriptor() {
        let key = key();
        let widget_manifest = |id: &str, channels: bool| -> PackageManifest {
            let mut caps = vec![json!({ "kind": "service_runtime", "services": [{ "component": "relay", "memory_mb": 256, "pids": 32 }] })];
            if channels {
                caps.push(json!({ "kind": "network_egress", "channels": [{ "name": "ch", "url": "https://example.com/x", "params": {}, "content_types": ["application/json"], "cache_s": 1, "min_interval_s": 0, "max_bytes": 1024, "redirects": "none" }] }));
            }
            serde_json::from_value(json!({
                "schema_version": 2, "id": id, "name": "Cam", "version": "1.0.0",
                "components": [{ "type": "service", "id": "relay", "exec": ["bin/svc.py", "ok", "m"] }, { "type": "widget", "id": "view", "entry": "web/index.html" }],
                "capabilities": caps
            })).unwrap()
        };
        let files = BTreeMap::from([("bin/svc.py".to_string(), SCRIPT.as_bytes().to_vec()), ("web/index.html".to_string(), b"<html></html>".to_vec())]);
        let check = |tier: Tier, id: &str, channels: bool| -> Option<Value> {
            let trust = Arc::new(store_with(vec![trust_key(&key, tier, &["screentra", "acme"])]));
            let store = TestStore::new("pubdesc");
            let bytes = build_signed_package(widget_manifest(id, channels), &files, &key, signed_at()).unwrap();
            let seeded = tier == Tier::FirstParty;
            let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: if seeded { "seed" } else { "upload" }, seed: seeded };
            store.install(&raw(&bytes), &trust, &opts).map_err(|f| f.error).unwrap();
            if !seeded {
                // A non-seeded service add-on needs an execution approval before it can be enabled (high risk).
                store.set_approval(id, "services", true, "test-admin", now()).map_err(|f| f.error).unwrap();
                store.set_enabled(id, true, now()).map_err(|f| f.error).unwrap();
            }
            let loader = AddonLoader::new(PackageStore::new(store.root().to_path_buf()), Arc::new(StaticTrust(trust)));
            loader.load_active(id, now()).unwrap().public_descriptor()
        };
        let d = check(Tier::FirstParty, "screentra.camera", false).expect("first-party widget add-on without channels");
        assert_eq!(d["components"][0]["id"], "view");
        assert_eq!(d["channels"].as_array().unwrap().len(), 0);
        assert_eq!(d["public"], true);
        assert_eq!(d["player_cache"], "live-only");
        assert!(check(Tier::Local, "acme.camera", false).is_none(), "local-key copy is never public");
        assert!(check(Tier::FirstParty, "screentra.other", true).is_none(), "private channels only: still hidden");
    }

    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    struct Fake(std::process::Child);
    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn fake_camera(port: u16, user: &str, pass: &str) -> Fake {
        let mut c = std::process::Command::new(PY);
        c.arg(FIXTURE).arg(port.to_string()).args(["--user", user, "--password", pass]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
        let mut child = c.spawn().unwrap();
        let mut out = child.stdout.take().unwrap();
        let mut b = [0u8; 6];
        use std::io::Read;
        let _ = out.read_exact(&mut b);
        assert_eq!(&b, b"READY\n");
        Fake(child)
    }

    fn cam(port: u16) -> CameraDef {
        CameraDef { scheme: "rtsp".into(), host: "127.0.0.1".into(), port, path: "/cam".into(), fps: 5, width: 320, transport: "tcp".into(), clients: vec!["client-a".into()] }
    }

    async fn wait_frames(hub: &FrameHub, n: usize, secs: u64) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if hub.frames.load(std::sync::atomic::Ordering::Relaxed) >= n {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    /// End to end with the synthetic camera: sandboxed ffmpeg reaches the camera only through the relayed target,
    /// with the host-injected credential, and publishes JPEG frames; without the approval nothing starts; a wrong
    /// credential yields no frame; reconcile does not auto-start the relay but stops instances when approval goes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn relay_instance_streams_the_synthetic_camera() {
        let bin = need_launcher!();
        if !Path::new(FFMPEG).exists() {
            eprintln!("SKIP (not run): {FFMPEG} missing");
            return;
        }
        let w = sw(bin, |c| c.allow_loopback_targets = true);
        w.install_camera("acme.camera");
        let port = free_port();
        let _cam = fake_camera(port, "cam", "pw:with@odd/chars");
        let def = cam(port);

        // not approved: refused
        let loaded = w.loader.load_active("acme.camera", now());
        if let Ok(a) = &loaded {
            let r = w.sup.ensure_instance(a, RELAY_COMPONENT, Instance { name: "front".into(), argv: ffmpeg_argv(&def, Some("cam:pw:with@odd/chars")), targets: vec![def.target("front")], sink: Some(Arc::new(FrameHub::default())) });
            assert!(r.is_err(), "no services approval, no relay");
        }
        w.approve("acme.camera");
        let rec = w.reconcile().await;
        assert!(rec.started.is_empty(), "the relay component is on-demand only: {:?}", rec.started);
        let a = w.loader.load_active("acme.camera", now()).unwrap();

        // hostile instance shapes
        for bad in [
            Instance { name: "x".into(), argv: vec!["/app/bin/svc.py".into()], targets: vec![], sink: None },
            Instance { name: "Bad Name".into(), argv: vec![FFMPEG.into()], targets: vec![], sink: None },
        ] {
            assert!(w.sup.ensure_instance(&a, RELAY_COMPONENT, bad).is_err());
        }

        let hub = Arc::new(FrameHub::default());
        let key = w.sup.ensure_instance(&a, RELAY_COMPONENT, Instance { name: "front".into(), argv: ffmpeg_argv(&def, Some("cam:pw:with@odd/chars")), targets: vec![def.target("front")], sink: Some(hub.clone()) }).unwrap();
        assert!(wait_frames(&hub, 3, 30).await, "frames from the synthetic camera; status {}", serde_json::to_string_pretty(&w.sup.status()).unwrap());
        let f = hub.latest().unwrap();
        assert_eq!(&f[..2], &[0xFF, 0xD8]);
        assert_eq!(&f[f.len() - 2..], &[0xFF, 0xD9]);
        let st = w.sup.status().to_string();
        assert!(!st.contains("pw:with") && !st.contains("odd%2Fchars"), "status never shows the credential");

        // wrong credential: the instance runs but never gets a frame
        let hub2 = Arc::new(FrameHub::default());
        w.sup.ensure_instance(&a, RELAY_COMPONENT, Instance { name: "wrong".into(), argv: ffmpeg_argv(&def, Some("cam:nope")), targets: vec![def.target("wrong")], sink: Some(hub2.clone()) }).unwrap();
        assert!(!wait_frames(&hub2, 1, 4).await, "401 from the camera, no frames");

        // revoking the approval stops the instances
        w.store.set_approval("acme.camera", "services", false, "test-admin", now()).map_err(|f| f.error).unwrap();
        let rec = w.reconcile().await;
        assert!(rec.stopped.iter().any(|s| s.contains("relay@front")), "{:?}", rec.stopped);
        assert!(w.sup.hub(&key).is_none());
        w.sup.stop_all().await;
    }

    /// The relay's network namespace has no route to anything but its one target: a camera definition pointing at a
    /// different port is reached through the relay listener only if it is the target (target = allow-list).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn relay_cannot_reach_a_port_outside_its_target() {
        let bin = need_launcher!();
        if !Path::new(FFMPEG).exists() {
            eprintln!("SKIP (not run): {FFMPEG} missing");
            return;
        }
        let w = sw(bin, |c| c.allow_loopback_targets = true);
        w.install_camera("acme.camera");
        w.approve("acme.camera");
        let a = w.loader.load_active("acme.camera", now()).unwrap();
        let port = free_port();
        let _cam = fake_camera(port, "cam", "pw");
        // argv for the real camera, but the only target is an unused port: no frame can arrive
        let def = cam(port);
        let mut decoy = def.clone();
        decoy.port = free_port();
        let hub = Arc::new(FrameHub::default());
        w.sup.ensure_instance(&a, RELAY_COMPONENT, Instance { name: "decoy".into(), argv: ffmpeg_argv(&def, Some("cam:pw")), targets: vec![decoy.target("decoy")], sink: Some(hub.clone()) }).unwrap();
        assert!(!wait_frames(&hub, 1, 5).await);
        w.sup.stop_all().await;
    }
}
