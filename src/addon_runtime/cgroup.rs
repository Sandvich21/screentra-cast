//! cgroup v2 limits for service components (Phase 2c) — memory, pids, CPU, kill-the-whole-group.
//!
//! No root is involved.  On a systemd host the user manager delegates `memory pids cpu` to the unprivileged
//! account for the subtree below its own units, so a process that runs inside a delegated cgroup (a
//! `systemd-run --user --scope`, or a service unit with `Delegate=yes`) may create child cgroups and move its
//! own children into them.  What this module does, and refuses to do:
//!
//!  * `detect()` starts from the cgroup the server itself lives in.  The kernel's "no internal processes" rule
//!    means controllers can only be enabled for children of a cgroup that holds no processes, so the server (and
//!    only its own ancestors/descendants — anything else in the cgroup makes it refuse) is moved into a leaf
//!    `addon-mgr`.  Alternatively an administrator prepares a process-free delegated directory and names it in
//!    `SCREENTRA_CAST_ADDON_CGROUP_BASE`; then nothing is moved.
//!  * A probe cgroup is created, limited and removed before the mode is declared `enforced`.
//!  * If any step fails, the mode is `unavailable` with the reason, and the supervisor falls back to rlimits
//!    only (`RLIMIT_DATA` for memory, `RLIMIT_NPROC`, `RLIMIT_CPU`) and says so in its status.  It never claims a
//!    limit it did not set.
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

pub const ENV_CGROUP_BASE: &str = "SCREENTRA_CAST_ADDON_CGROUP_BASE";
const MANAGER_LEAF: &str = "addon-mgr";
const WANTED: [&str; 3] = ["memory", "pids", "cpu"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub memory_mb: u64,
    pub pids: u64,
    pub cpu_percent: u64,
}

#[derive(Debug, Clone)]
pub struct CgroupStatus {
    pub enforced: bool,
    /// Why not (empty when enforced).
    pub reason: String,
    pub base: Option<PathBuf>,
    pub controllers: Vec<String>,
    pub moved_manager: bool,
}

impl CgroupStatus {
    pub fn to_json(&self) -> Value {
        json!({
            "enforced": self.enforced, "reason": self.reason,
            "base": self.base.as_ref().map(|p| p.display().to_string()),
            "controllers": self.controllers, "moved_manager": self.moved_manager,
        })
    }
}

pub struct CgroupManager {
    status: CgroupStatus,
    counter: AtomicU64,
}

fn disabled(reason: impl Into<String>) -> CgroupManager {
    CgroupManager {
        status: CgroupStatus { enforced: false, reason: reason.into(), base: None, controllers: vec![], moved_manager: false },
        counter: AtomicU64::new(0),
    }
}

fn io_reason(what: &str, e: std::io::Error) -> String {
    format!("{what}: {e}")
}

fn write(path: &Path, value: &str) -> std::io::Result<()> {
    fs::write(path, value)
}

fn read_trim(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default().trim().to_string()
}

fn pid_ppid(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // "pid (comm) state ppid ..." — comm may contain spaces/parens, so split after the last ')'.
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// Our ancestors (up to init) and ourselves.
fn lineage() -> Vec<u32> {
    let mut out = vec![std::process::id()];
    let mut cur = std::process::id();
    while let Some(p) = pid_ppid(cur) {
        if p <= 1 || out.contains(&p) {
            break;
        }
        out.push(p);
        cur = p;
    }
    out
}

fn is_descendant_of_us(mut pid: u32) -> bool {
    let me = std::process::id();
    for _ in 0..64 {
        if pid == me {
            return true;
        }
        match pid_ppid(pid) {
            Some(p) if p > 1 => pid = p,
            _ => return false,
        }
    }
    false
}

static GLOBAL: OnceLock<CgroupManager> = OnceLock::new();

impl CgroupManager {
    /// Process-wide manager (detected once: detection may move the server into its manager leaf).
    pub fn global() -> &'static CgroupManager {
        GLOBAL.get_or_init(|| {
            let explicit = std::env::var(ENV_CGROUP_BASE).ok().filter(|s| !s.is_empty()).map(PathBuf::from);
            CgroupManager::detect_at(Path::new("/sys/fs/cgroup"), Path::new("/proc/self/cgroup"), explicit.as_deref())
        })
    }

    pub fn unavailable(reason: &str) -> CgroupManager {
        disabled(reason)
    }

    pub fn status(&self) -> &CgroupStatus {
        &self.status
    }

    pub fn enforced(&self) -> bool {
        self.status.enforced
    }

    pub fn detect_at(root: &Path, self_cgroup_file: &Path, explicit_base: Option<&Path>) -> CgroupManager {
        if !root.join("cgroup.controllers").is_file() {
            return disabled("cgroup v2 is not mounted");
        }
        let mut moved = false;
        let parent: PathBuf = if let Some(base) = explicit_base {
            base.to_path_buf()
        } else {
            let own = fs::read_to_string(self_cgroup_file).unwrap_or_default();
            let Some(rel) = own.lines().find_map(|l| l.strip_prefix("0::")) else {
                return disabled("this process is not in a cgroup v2 hierarchy");
            };
            let mut dir = root.join(rel.trim().trim_start_matches('/'));
            if dir.file_name().is_some_and(|n| n == MANAGER_LEAF) {
                dir.pop();
            }
            dir
        };
        if !parent.is_dir() {
            return disabled(format!("cgroup {} does not exist", parent.display()));
        }
        let available: Vec<String> = read_trim(&parent.join("cgroup.controllers")).split_whitespace().map(str::to_string).collect();
        let controllers: Vec<&str> = WANTED.iter().copied().filter(|c| available.iter().any(|a| a == c)).collect();
        for need in ["memory", "pids"] {
            if !controllers.contains(&need) {
                return disabled(format!(
                    "the {need} controller is not delegated to this cgroup ({}); run the server in a delegated scope/service (Delegate=yes)",
                    parent.display()
                ));
            }
        }
        // Make the parent process-free (explicit bases must already be).
        let procs = read_trim(&parent.join("cgroup.procs"));
        if !procs.is_empty() {
            if explicit_base.is_some() {
                return disabled(format!("{} holds processes; controllers cannot be enabled below it", parent.display()));
            }
            let ours = lineage();
            let pids: Vec<u32> = procs.lines().filter_map(|l| l.trim().parse().ok()).collect();
            if let Some(stranger) = pids.iter().find(|p| !ours.contains(p) && !is_descendant_of_us(**p)) {
                return disabled(format!(
                    "cgroup {} is shared with an unrelated process (pid {stranger}); not moving it. Run the server in its own delegated scope/service",
                    parent.display()
                ));
            }
            let leaf = parent.join(MANAGER_LEAF);
            if let Err(e) = fs::create_dir(&leaf) {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return disabled(io_reason(&format!("cannot create {}", leaf.display()), e));
                }
            }
            for pid in pids {
                if let Err(e) = write(&leaf.join("cgroup.procs"), &pid.to_string()) {
                    if e.raw_os_error() != Some(libc::ESRCH) {
                        return disabled(io_reason(&format!("cannot move pid {pid} into {}", leaf.display()), e));
                    }
                }
            }
            moved = true;
        }
        let want: String = controllers.iter().map(|c| format!("+{c} ")).collect();
        if let Err(e) = write(&parent.join("cgroup.subtree_control"), want.trim()) {
            return disabled(io_reason(&format!("cannot enable controllers in {}", parent.display()), e));
        }
        // Our own subtree: stale ones from dead servers first.
        if let Ok(rd) = fs::read_dir(&parent) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(pid) = name.strip_prefix("addon-svc-").and_then(|p| p.parse::<u32>().ok()) {
                    if pid != std::process::id() && !Path::new(&format!("/proc/{pid}")).exists() {
                        remove_tree(&e.path());
                    }
                }
            }
        }
        let base = parent.join(format!("addon-svc-{}", std::process::id()));
        if let Err(e) = fs::create_dir(&base) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return disabled(io_reason(&format!("cannot create {}", base.display()), e));
            }
        }
        if let Err(e) = write(&base.join("cgroup.subtree_control"), want.trim()) {
            return disabled(io_reason("cannot enable controllers for services", e));
        }
        let manager = CgroupManager {
            status: CgroupStatus {
                enforced: true,
                reason: String::new(),
                base: Some(base),
                controllers: controllers.iter().map(|s| s.to_string()).collect(),
                moved_manager: moved,
            },
            counter: AtomicU64::new(0),
        };
        // Probe: prove the limit files really exist and accept values before claiming enforcement.
        match manager.create("probe", &Limits { memory_mb: 16, pids: 8, cpu_percent: 50 }) {
            Ok(probe) => {
                let ok = probe.applied.contains(&"memory.max".to_string()) && probe.applied.contains(&"pids.max".to_string());
                probe.remove();
                if !ok {
                    return disabled("the probe cgroup did not accept memory/pids limits");
                }
            }
            Err(e) => return disabled(format!("probe cgroup failed: {e}")),
        }
        manager
    }

    /// Create a limited cgroup for one service run.  Fails (rather than half-limiting) when memory or pids
    /// cannot be set; a missing CPU controller only drops the CPU limit (reported in `applied`).
    pub fn create(&self, name: &str, limits: &Limits) -> Result<ServiceCgroup, String> {
        let base = self.status.base.as_ref().ok_or("cgroups are not available")?;
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).take(48).collect();
        let path = base.join(format!("{safe}-{n}"));
        fs::create_dir(&path).map_err(|e| io_reason("create cgroup", e))?;
        let cg = ServiceCgroup { path, applied: Vec::new() };
        let mut cg = cg;
        let set = |cg: &mut ServiceCgroup, file: &str, value: String, required: bool| -> Result<(), String> {
            match write(&cg.path.join(file), &value) {
                Ok(()) => {
                    cg.applied.push(file.to_string());
                    Ok(())
                }
                Err(e) if required => Err(format!("{file}: {e}")),
                Err(_) => Ok(()),
            }
        };
        let r = (|| {
            set(&mut cg, "memory.max", (limits.memory_mb * 1024 * 1024).to_string(), true)?;
            set(&mut cg, "memory.swap.max", "0".into(), false)?;
            set(&mut cg, "memory.oom.group", "1".into(), false)?;
            set(&mut cg, "pids.max", limits.pids.to_string(), true)?;
            if self.status.controllers.iter().any(|c| c == "cpu") {
                set(&mut cg, "cpu.max", format!("{} 100000", limits.cpu_percent * 1000), false)?;
            }
            Ok(())
        })();
        match r {
            Ok(()) => Ok(cg),
            Err(e) => {
                cg.remove();
                Err(e)
            }
        }
    }
}

#[derive(Debug)]
pub struct ServiceCgroup {
    pub path: PathBuf,
    /// Limit files that were written successfully.
    pub applied: Vec<String>,
}

fn remove_tree(path: &Path) {
    if let Ok(rd) = fs::read_dir(path) {
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                remove_tree(&e.path());
            }
        }
    }
    let _ = write(&path.join("cgroup.kill"), "1");
    for _ in 0..20 {
        if fs::remove_dir(path).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

impl ServiceCgroup {
    pub fn pids_current(&self) -> u64 {
        read_trim(&self.path.join("pids.current")).parse().unwrap_or(0)
    }

    /// SIGKILL every process in the group (kernel ≥ 5.14).
    pub fn kill(&self) {
        let _ = write(&self.path.join("cgroup.kill"), "1");
    }

    pub fn remove(&self) {
        remove_tree(&self.path);
    }

    pub fn stats(&self) -> Value {
        let num = |f: &str| read_trim(&self.path.join(f)).parse::<u64>().ok();
        let kv = |f: &str, k: &str| -> Option<u64> {
            read_trim(&self.path.join(f)).lines().find_map(|l| l.strip_prefix(k).and_then(|v| v.trim().parse().ok()))
        };
        json!({
            "memory_current": num("memory.current"), "memory_peak": num("memory.peak"), "memory_max": read_trim(&self.path.join("memory.max")),
            "pids_current": num("pids.current"), "pids_max": read_trim(&self.path.join("pids.max")),
            "cpu_usage_usec": kv("cpu.stat", "usage_usec "), "cpu_throttled_usec": kv("cpu.stat", "throttled_usec "),
            "oom_kills": kv("memory.events", "oom_kill "), "applied": self.applied,
        })
    }
}
