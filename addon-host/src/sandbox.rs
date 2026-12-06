//! OS-level confinement the helper applies to ITSELF before it reads a single byte from the server.
//!
//! No seccomp here: there is no seccomp crate in the dependency tree and hand-rolled BPF is not
//! something to ship unreviewed.  `PR_SET_NO_NEW_PRIVS` is set so a filter can be added later (or
//! applied by a launcher) without further changes.  Everything below is best-effort *reported*:
//! the outcome goes into the `hello` message and the server independently re-reads
//! `/proc/<pid>/limits` and refuses a helper whose limits are not the ones it asked for.

use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct SandboxConfig {
    pub address_space_bytes: u64,
    pub cpu_seconds: u64,
    pub nofile: u64,
    /// Try `unshare(CLONE_NEWUSER|CLONE_NEWNET)` (and drop every capability afterwards).
    pub isolate_network: bool,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        SandboxConfig { address_space_bytes: 768 * 1024 * 1024, cpu_seconds: 300, nofile: 16, isolate_network: true }
    }
}

#[derive(Debug, Default, Clone)]
pub struct SandboxStatus {
    pub no_new_privs: bool,
    pub dumpable_off: bool,
    pub limits_applied: bool,
    pub netns: bool,
    pub caps_dropped: bool,
    /// The seccomp deny list (`seccomp.rs`) is installed.
    pub seccomp: bool,
    pub closed_fds: u32,
    pub errors: Vec<String>,
}

impl SandboxStatus {
    pub fn to_json(&self) -> Value {
        json!({
            "no_new_privs": self.no_new_privs, "dumpable_off": self.dumpable_off,
            "limits_applied": self.limits_applied, "netns": self.netns, "caps_dropped": self.caps_dropped, "seccomp": self.seccomp,
            "closed_fds": self.closed_fds, "errors": self.errors,
        })
    }
}

fn set_limit(resource: libc::__rlimit_resource_t, value: u64) -> Result<(), String> {
    let lim = libc::rlimit { rlim_cur: value as libc::rlim_t, rlim_max: value as libc::rlim_t };
    // SAFETY: plain syscall wrapper with a valid pointer.
    if unsafe { libc::setrlimit(resource, &lim) } != 0 {
        return Err(format!("setrlimit({resource}) failed: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

/// Close every inherited descriptor above stderr.
fn close_extra_fds() -> u32 {
    let mut closed = 0;
    if let Ok(dir) = std::fs::read_dir("/proc/self/fd") {
        let fds: Vec<i32> = dir.filter_map(|e| e.ok()).filter_map(|e| e.file_name().to_str()?.parse().ok()).collect();
        for fd in fds {
            if fd > 2 {
                // SAFETY: closing a descriptor number we do not use afterwards (the read_dir handle
                // itself is already closed or harmlessly EBADF).
                if unsafe { libc::close(fd) } == 0 {
                    closed += 1;
                }
            }
        }
    }
    closed
}

fn drop_all_capabilities() -> Result<(), String> {
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    let header = Header { version: 0x2008_0522, pid: 0 };
    let data = [Data { effective: 0, permitted: 0, inheritable: 0 }; 2];
    // SAFETY: capset(2) with correctly sized, initialised structures.
    let rc = unsafe { libc::syscall(libc::SYS_capset, &header as *const Header, data.as_ptr()) };
    if rc != 0 {
        return Err(format!("capset failed: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

/// Apply the sandbox.  Must run while the process is still single-threaded.
pub fn apply(config: &SandboxConfig) -> SandboxStatus {
    let mut status = SandboxStatus { closed_fds: close_extra_fds(), ..Default::default() };

    // SAFETY: prctl with integer arguments only.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } == 0 {
        status.no_new_privs = true;
    } else {
        status.errors.push("PR_SET_NO_NEW_PRIVS failed".into());
    }
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0 {
        status.dumpable_off = true;
    } else {
        status.errors.push("PR_SET_DUMPABLE failed".into());
    }

    if config.isolate_network {
        // SAFETY: unshare(2) in a single-threaded process.
        if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } == 0 {
            status.netns = true;
            match drop_all_capabilities() {
                Ok(()) => status.caps_dropped = true,
                Err(e) => status.errors.push(e),
            }
        } else {
            status.errors.push(format!("unshare(user+net) unavailable: {}", std::io::Error::last_os_error()));
        }
    }

    let mut ok = true;
    let limits: [(libc::__rlimit_resource_t, u64); 7] = [
        (libc::RLIMIT_AS, config.address_space_bytes),
        (libc::RLIMIT_CPU, config.cpu_seconds),
        (libc::RLIMIT_NOFILE, config.nofile),
        // No fork/clone: any process-creation attempt fails (a single-threaded helper never needs one).
        (libc::RLIMIT_NPROC, 0),
        (libc::RLIMIT_FSIZE, 0),
        (libc::RLIMIT_CORE, 0),
        (libc::RLIMIT_MEMLOCK, 0),
    ];
    for (resource, value) in limits {
        if let Err(e) = set_limit(resource, value) {
            ok = false;
            status.errors.push(e);
        }
    }
    status.limits_applied = ok;
    if status.no_new_privs {
        match crate::seccomp::apply() {
            Ok(()) => status.seccomp = true,
            Err(e) => status.errors.push(format!("seccomp unavailable: {e}")),
        }
    }
    status
}
