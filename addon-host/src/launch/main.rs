//! `screentra-addon-launch` — confines and supervises ONE service-tier add-on component (ffmpeg/RTSP class).
//!
//! The server (`src/addon_runtime/service.rs`) spawns this binary with the control socket (`ctl.rs`) on fd 3,
//! sends a `config`, and from then on only talks to it over that socket.  What this process builds around the
//! component, in order (each step is read back and REPORTED in the `ready` message, never assumed):
//!
//!  1. `no_new_privs`, non-dumpable; fd 3 close-on-exec.
//!  2. joins the cgroup the server prepared (memory/pids/cpu limits live there), if one was given.
//!  3. new user namespace (own uid mapped to itself, `setgroups` denied), then new mount, PID, network, IPC
//!     and UTS namespaces; loopback brought up inside the empty network namespace.
//!  4. forks PID 1 of the new PID namespace.  PID 1 builds a root on a fresh tmpfs: read-only binds of the
//!     system directories (`/usr`, `/lib*`, `/bin`, `/sbin`), the staged package at `/app` (read-only), a
//!     size-limited `/tmp`, a private `/dev` (null, zero, urandom, random), `/proc` of the new PID namespace
//!     and a minimal `/etc`; `pivot_root`s into it and detaches the old root; drops every capability and the
//!     whole bounding set; sets rlimits; installs the seccomp deny list; then forks the component (PID 2) and
//!     stays as a minimal init (reaps, forwards SIGTERM, kills the namespace when the component exits).
//!  5. back in the launcher (empty netns, caps dropped, seccomp on): one loopback listener per allowed network
//!     target; every connection is relayed through a descriptor the SERVER opens after checking its own
//!     allow-list (`connect` → `conn` + SCM_RIGHTS).  The component therefore has no route anywhere: the only
//!     thing it can reach is `127.0.0.1:<port>` inside its private namespace.
//!
//! Orphan safety: PID 1 has `PDEATHSIG=SIGKILL` on the launcher (killing the launcher kills the whole PID
//! namespace); the launcher kills the component when the control socket reaches EOF (the server died).
#[path = "../ctl.rs"]
mod ctl;
#[path = "../seccomp.rs"]
mod seccomp;

use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::CString;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CTL_FD: RawFd = 3;
const MAX_RELAYS: usize = 16;

type R<T> = Result<T, String>;

fn errno() -> String {
    std::io::Error::last_os_error().to_string()
}

fn cs(s: &str) -> R<CString> {
    CString::new(s).map_err(|_| format!("path with NUL: {s:?}"))
}

fn get_u64(v: &Value, k: &str, default: u64) -> u64 {
    v.get(k).and_then(|x| x.as_u64()).unwrap_or(default)
}

// ------------------------------------------------------------------ mounts

fn mount(src: Option<&str>, dst: &str, fstype: Option<&str>, flags: libc::c_ulong, data: Option<&str>) -> R<()> {
    let src_c = src.map(cs).transpose()?;
    let dst_c = cs(dst)?;
    let fs_c = fstype.map(cs).transpose()?;
    let data_c = data.map(cs).transpose()?;
    let rc = unsafe {
        libc::mount(
            src_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
            dst_c.as_ptr(),
            fs_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
            flags,
            data_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr() as *const libc::c_void),
        )
    };
    if rc != 0 {
        return Err(format!("mount {} -> {dst}: {}", src.unwrap_or(fstype.unwrap_or("-")), errno()));
    }
    Ok(())
}

/// Flags the source mount already carries (a user-namespace remount may not clear them).
fn host_mount_flags(path: &str) -> libc::c_ulong {
    let Ok(c) = cs(path) else { return 0 };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return 0;
    }
    // ST_NOSUID/NODEV/NOEXEC/NOATIME/NODIRATIME/RELATIME have the same values as the MS_* flags.
    st.f_flag & (libc::MS_NODEV | libc::MS_NOEXEC | libc::MS_NOATIME | libc::MS_NODIRATIME | libc::MS_RELATIME)
}

fn bind(src: &str, dst: &str, read_only: bool, allow_dev: bool) -> R<()> {
    mount(Some(src), dst, None, libc::MS_BIND, None)?;
    let mut flags = libc::MS_BIND | libc::MS_REMOUNT | libc::MS_NOSUID | host_mount_flags(src);
    if read_only {
        flags |= libc::MS_RDONLY;
    }
    if allow_dev {
        flags &= !libc::MS_NODEV;
    } else {
        flags |= libc::MS_NODEV;
    }
    mount(None, dst, None, flags, None)
}

fn mkdir(path: &str) -> R<()> {
    std::fs::create_dir_all(path).map_err(|e| format!("mkdir {path}: {e}"))
}

fn touch(path: &str) -> R<()> {
    std::fs::File::create(path).map(|_| ()).map_err(|e| format!("create {path}: {e}"))
}

// ------------------------------------------------------------------ process hardening

fn drop_capabilities() -> R<()> {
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
    // Bounding set first (needs CAP_SETPCAP, which we still hold), then ambient, then the sets themselves.
    for cap in 0..64 {
        if unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap as libc::c_ulong, 0, 0, 0) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINVAL) {
                break;
            }
            return Err(format!("PR_CAPBSET_DROP({cap}): {e}"));
        }
    }
    unsafe { libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong, 0, 0, 0) };
    let header = Header { version: 0x2008_0522, pid: 0 };
    let data = [Data { effective: 0, permitted: 0, inheritable: 0 }; 2];
    if unsafe { libc::syscall(libc::SYS_capset, &header as *const Header, data.as_ptr()) } != 0 {
        return Err(format!("capset: {}", errno()));
    }
    Ok(())
}

fn proc_status_field(name: &str) -> Option<String> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    s.lines().find_map(|l| l.strip_prefix(name).map(|v| v.trim_start_matches(':').trim().to_string()))
}

fn set_limit(resource: libc::__rlimit_resource_t, value: u64) -> R<()> {
    let lim = libc::rlimit { rlim_cur: value as libc::rlim_t, rlim_max: value as libc::rlim_t };
    if unsafe { libc::setrlimit(resource, &lim) } != 0 {
        return Err(format!("setrlimit({resource}, {value}): {}", errno()));
    }
    let mut back = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    unsafe { libc::getrlimit(resource, &mut back) };
    if back.rlim_cur as u64 != value || back.rlim_max as u64 != value {
        return Err(format!("setrlimit({resource}) did not stick"));
    }
    Ok(())
}

fn close_fds_above(keep: &[RawFd]) {
    if let Ok(dir) = std::fs::read_dir("/proc/self/fd") {
        let fds: Vec<RawFd> = dir.filter_map(|e| e.ok()).filter_map(|e| e.file_name().to_str()?.parse().ok()).collect();
        for fd in fds {
            if fd > 2 && !keep.contains(&fd) {
                unsafe { libc::close(fd) };
            }
        }
    }
}

// ------------------------------------------------------------------ PID 1 (inside the sandbox)

static COMPONENT_PID: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward_term(sig: libc::c_int) {
    let pid = COMPONENT_PID.load(Ordering::Relaxed);
    if pid > 0 {
        unsafe { libc::kill(pid, sig) };
    }
}

fn write_status(fd: RawFd, v: &Value) {
    let mut line = serde_json::to_vec(v).unwrap_or_default();
    line.push(b'\n');
    unsafe { libc::write(fd, line.as_ptr() as *const libc::c_void, line.len()) };
}

/// The process that owns the PID namespace: it cannot be the launcher (a process that has called
/// `unshare(CLONE_NEWPID)` may not create threads).  It enters the namespace, forks PID 1, tells the launcher
/// PID 1's pid as the launcher sees it, and mirrors PID 1's exit status.
fn pidns_parent_main(cfg: &Value, status_fd: RawFd, launcher_pid: i32) -> ! {
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) };
    if unsafe { libc::unshare(libc::CLONE_NEWPID) } != 0 {
        write_status(status_fd, &json!({ "ok": false, "error": format!("isolation unavailable: unshare(pid): {}", errno()) }));
        unsafe { libc::_exit(110) };
    }
    let init = unsafe { libc::fork() };
    if init < 0 {
        write_status(status_fd, &json!({ "ok": false, "error": format!("fork init: {}", errno()) }));
        unsafe { libc::_exit(110) };
    }
    if init == 0 {
        if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
            write_status(status_fd, &json!({ "ok": false, "error": format!("isolation unavailable: unshare(mount): {}", errno()) }));
            unsafe { libc::_exit(110) };
        }
        init_main(cfg, status_fd, launcher_pid);
    }
    write_status(status_fd, &json!({ "init_pid": init }));
    unsafe { libc::close(status_fd) };
    let mut st: libc::c_int = 0;
    loop {
        let w = unsafe { libc::waitpid(init, &mut st, 0) };
        if w == init {
            break;
        }
        if w < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            unsafe { libc::_exit(110) };
        }
    }
    if libc::WIFEXITED(st) {
        unsafe { libc::_exit(libc::WEXITSTATUS(st)) };
    }
    let sig = libc::WTERMSIG(st);
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
        libc::_exit(128 + sig)
    }
}

/// PID 1 of the sandbox: builds the filesystem, locks itself down, forks the component, then reaps.
fn init_main(cfg: &Value, status_fd: RawFd, launcher_pid: i32) -> ! {
    // Die with the launcher (kills the whole PID namespace).  If the launcher is already gone, the first
    // write to the status pipe raises SIGPIPE (getppid() is useless here: the parent is outside our PID
    // namespace, so it reads 0).
    let _ = launcher_pid;
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) };
    match init_setup(cfg, status_fd) {
        Ok(status) => {
            write_status(status_fd, &json!({ "ok": true, "sandbox": status }));
            run_component(cfg, status_fd)
        }
        Err(e) => {
            write_status(status_fd, &json!({ "ok": false, "error": e }));
            unsafe { libc::_exit(112) }
        }
    }
}

fn init_setup(cfg: &Value, status_fd: RawFd) -> R<Value> {
    let root = cfg["root"].as_str().ok_or("config.root missing")?.to_string();
    let app = cfg["app"].as_str().ok_or("config.app missing")?.to_string();
    let limits = &cfg["limits"];
    let tmp_mb = get_u64(limits, "tmp_mb", 64).clamp(1, 4096);

    mount(None, "/", None, libc::MS_REC | libc::MS_PRIVATE, None)?;
    mount(Some("tmpfs"), &root, Some("tmpfs"), libc::MS_NOSUID | libc::MS_NODEV, Some("size=4m,nr_inodes=512,mode=0755"))?;
    for d in ["usr", "lib", "lib64", "lib32", "bin", "sbin"] {
        let host = format!("/{d}");
        let target = format!("{root}/{d}");
        match std::fs::symlink_metadata(&host) {
            Ok(m) if m.file_type().is_symlink() => {
                let link = std::fs::read_link(&host).map_err(|e| format!("readlink {host}: {e}"))?;
                std::os::unix::fs::symlink(&link, &target).map_err(|e| format!("symlink {target}: {e}"))?;
            }
            Ok(m) if m.is_dir() => {
                mkdir(&target)?;
                bind(&host, &target, true, false)?;
            }
            _ => {}
        }
    }
    mkdir(&format!("{root}/etc"))?;
    std::fs::write(format!("{root}/etc/passwd"), "service:x:65534:65534:service:/tmp:/usr/sbin/nologin\n").map_err(|e| e.to_string())?;
    std::fs::write(format!("{root}/etc/group"), "service:x:65534:\n").map_err(|e| e.to_string())?;
    std::fs::write(format!("{root}/etc/hosts"), "127.0.0.1 localhost\n").map_err(|e| e.to_string())?;
    if std::path::Path::new("/etc/ld.so.cache").is_file() {
        touch(&format!("{root}/etc/ld.so.cache"))?;
        bind("/etc/ld.so.cache", &format!("{root}/etc/ld.so.cache"), true, false)?;
    }
    if std::path::Path::new("/etc/alternatives").is_dir() {
        // Debian resolves e.g. libblas.so.3 through /etc/alternatives symlinks.
        mkdir(&format!("{root}/etc/alternatives"))?;
        bind("/etc/alternatives", &format!("{root}/etc/alternatives"), true, false)?;
    }
    mkdir(&format!("{root}/app"))?;
    bind(&app, &format!("{root}/app"), true, false)?;
    mkdir(&format!("{root}/tmp"))?;
    mount(
        Some("tmpfs"),
        &format!("{root}/tmp"),
        Some("tmpfs"),
        libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
        Some(&format!("size={tmp_mb}m,nr_inodes=4096,mode=1777")),
    )?;
    mkdir(&format!("{root}/dev"))?;
    mount(Some("tmpfs"), &format!("{root}/dev"), Some("tmpfs"), libc::MS_NOSUID | libc::MS_NOEXEC, Some("size=64k,nr_inodes=32,mode=0755"))?;
    for n in ["null", "zero", "urandom", "random"] {
        let target = format!("{root}/dev/{n}");
        touch(&target)?;
        bind(&format!("/dev/{n}"), &target, false, true)?;
    }
    mkdir(&format!("{root}/proc"))?;
    mount(Some("proc"), &format!("{root}/proc"), Some("proc"), libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None)?;
    mount(None, &root, None, libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV, None)?;

    // pivot_root(".", ".") onto the new root, then detach the old root that is stacked underneath: no old-root
    // directory is needed (the root tmpfs is read-only by now), and nothing of the host stays reachable.
    if unsafe { libc::chdir(cs(&root)?.as_ptr()) } != 0 {
        return Err(format!("chdir new root: {}", errno()));
    }
    if unsafe { libc::syscall(libc::SYS_pivot_root, c".".as_ptr(), c".".as_ptr()) } != 0 {
        return Err(format!("pivot_root: {}", errno()));
    }
    if unsafe { libc::umount2(c".".as_ptr(), libc::MNT_DETACH) } != 0 {
        return Err(format!("umount old root: {}", errno()));
    }
    if unsafe { libc::chdir(c"/".as_ptr()) } != 0 {
        return Err(format!("chdir /: {}", errno()));
    }
    close_fds_above(&[status_fd]);

    // From here on: no capabilities, no new privileges, limits, seccomp.
    drop_capabilities()?;
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(format!("no_new_privs: {}", errno()));
    }
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, get_u64(cfg, "nice", 5) as libc::c_int) };
    let mut applied: Vec<&str> = Vec::new();
    let mut set = |name: &'static str, res: libc::__rlimit_resource_t, v: u64| -> R<()> {
        set_limit(res, v)?;
        applied.push(name);
        Ok(())
    };
    set("nofile", libc::RLIMIT_NOFILE, get_u64(limits, "nofile", 256))?;
    set("nproc", libc::RLIMIT_NPROC, get_u64(limits, "nproc", 64))?;
    set("fsize", libc::RLIMIT_FSIZE, get_u64(limits, "fsize_mb", 256) * 1024 * 1024)?;
    set("core", libc::RLIMIT_CORE, 0)?;
    set("memlock", libc::RLIMIT_MEMLOCK, 0)?;
    if get_u64(limits, "cpu_seconds", 0) > 0 {
        set("cpu", libc::RLIMIT_CPU, get_u64(limits, "cpu_seconds", 0))?;
    }
    if get_u64(limits, "data_mb", 0) > 0 {
        set("data", libc::RLIMIT_DATA, get_u64(limits, "data_mb", 0) * 1024 * 1024)?;
    }
    if cfg["seccomp"].as_bool().unwrap_or(true) {
        seccomp::apply().map_err(|e| format!("seccomp: {e}"))?;
    }

    // Read everything back from the kernel instead of trusting our own return codes.
    let cap_eff = proc_status_field("CapEff").unwrap_or_default();
    let cap_bnd = proc_status_field("CapBnd").unwrap_or_default();
    let cap_prm = proc_status_field("CapPrm").unwrap_or_default();
    let zero = |s: &str| !s.is_empty() && s.chars().all(|c| c == '0');
    Ok(json!({
        "fs_confined": true,
        "caps_dropped": zero(&cap_eff) && zero(&cap_bnd) && zero(&cap_prm),
        "no_new_privs": proc_status_field("NoNewPrivs").as_deref() == Some("1"),
        "seccomp": proc_status_field("Seccomp").as_deref() == Some("2"),
        "pid_in_ns": std::process::id(),
        "rlimits": applied,
        "cgroup_line": std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default().trim().to_string(),
    }))
}

fn run_component(cfg: &Value, status_fd: RawFd) -> ! {
    let argv: Vec<CString> = cfg["argv"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).filter_map(|s| CString::new(s).ok()).collect()).unwrap_or_default();
    let envp: Vec<CString> = cfg["env"]
        .as_object()
        .map(|o| o.iter().filter_map(|(k, v)| CString::new(format!("{k}={}", v.as_str().unwrap_or(""))).ok()).collect())
        .unwrap_or_default();
    if argv.is_empty() {
        write_status(status_fd, &json!({ "ok": false, "error": "empty argv" }));
        unsafe { libc::_exit(113) };
    }
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        write_status(status_fd, &json!({ "ok": false, "error": format!("fork component: {}", errno()) }));
        unsafe { libc::_exit(114) };
    }
    if pid == 0 {
        // The component: stdin from /dev/null, working directory /tmp, a clean environment, then exec.
        unsafe {
            let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
            if null >= 0 {
                libc::dup2(null, 0);
                if null > 2 {
                    libc::close(null);
                }
            }
            libc::chdir(c"/tmp".as_ptr());
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGINT, libc::SIG_DFL);
        }
        let mut av: Vec<*const libc::c_char> = argv.iter().map(|c| c.as_ptr()).collect();
        av.push(std::ptr::null());
        let mut ev: Vec<*const libc::c_char> = envp.iter().map(|c| c.as_ptr()).collect();
        ev.push(std::ptr::null());
        unsafe { libc::execve(argv[0].as_ptr(), av.as_ptr(), ev.as_ptr()) };
        write_status(status_fd, &json!({ "ok": false, "error": format!("exec {:?}: {}", argv[0], errno()) }));
        unsafe { libc::_exit(127) };
    }
    // Init side: close our copy of the status pipe so the launcher sees EOF when the component execs.
    unsafe { libc::close(status_fd) };
    COMPONENT_PID.store(pid, Ordering::Relaxed);
    unsafe {
        libc::signal(libc::SIGTERM, forward_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, forward_term as *const () as libc::sighandler_t);
    }
    loop {
        let mut st: libc::c_int = 0;
        let w = unsafe { libc::waitpid(-1, &mut st, 0) };
        if w < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            unsafe { libc::_exit(0) };
        }
        if w == pid {
            // The component is gone: take everything else in the namespace with it.
            unsafe { libc::kill(-1, libc::SIGKILL) };
            let code = if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 + libc::WTERMSIG(st) };
            unsafe { libc::_exit(code) };
        }
    }
}

// ------------------------------------------------------------------ launcher

struct Relay {
    ctl: RawFd,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, Sender<(bool, Option<OwnedFd>, String)>>>,
    active: AtomicUsize,
}

fn lo_up() -> R<()> {
    #[repr(C)]
    struct IfReq {
        name: [u8; 16],
        flags: libc::c_short,
        pad: [u8; 22],
    }
    let s = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if s < 0 {
        return Err(format!("socket: {}", errno()));
    }
    let mut req = IfReq { name: [0; 16], flags: 0, pad: [0; 22] };
    req.name[..2].copy_from_slice(b"lo");
    let rc = unsafe { libc::ioctl(s, 0x8913, &mut req as *mut IfReq) };
    if rc == 0 {
        req.flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
        let rc2 = unsafe { libc::ioctl(s, 0x8914, &mut req as *mut IfReq) };
        unsafe { libc::close(s) };
        if rc2 != 0 {
            return Err(format!("SIOCSIFFLAGS lo: {}", errno()));
        }
        return Ok(());
    }
    unsafe { libc::close(s) };
    Err(format!("SIOCGIFFLAGS lo: {}", errno()))
}

fn write_file(path: &str, content: &str) -> R<()> {
    std::fs::write(path, content).map_err(|e| format!("write {path}: {e}"))
}

fn relay_connection(relay: Arc<Relay>, mut local: TcpStream, target: usize) {
    if relay.active.fetch_add(1, Ordering::SeqCst) >= MAX_RELAYS {
        relay.active.fetch_sub(1, Ordering::SeqCst);
        return;
    }
    let done = || {
        relay.active.fetch_sub(1, Ordering::SeqCst);
    };
    let id = relay.next_id.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = channel();
    relay.pending.lock().unwrap().insert(id, tx);
    if ctl::send(relay.ctl, &json!({ "t": "connect", "id": id, "target": target }), None).is_err() {
        relay.pending.lock().unwrap().remove(&id);
        return done();
    }
    let answer = rx.recv_timeout(Duration::from_secs(12));
    relay.pending.lock().unwrap().remove(&id);
    let Ok((true, Some(fd), _)) = answer else { return done() };
    let remote = TcpStream::from(fd);
    let (mut r_read, mut r_write) = (remote.try_clone().unwrap(), remote);
    let mut l_read = local.try_clone().unwrap();
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut l_read, &mut r_write);
        let _ = r_write.shutdown(std::net::Shutdown::Write);
    });
    let _ = std::io::copy(&mut r_read, &mut local);
    let _ = local.shutdown(std::net::Shutdown::Write);
    let _ = up.join();
    done();
}

fn fail(msg: &str) -> ! {
    let _ = ctl::send(CTL_FD, &json!({ "t": "error", "msg": msg }), None);
    std::process::exit(2);
}

fn main() {
    // fd 3 must not leak into the component.
    unsafe {
        let fl = libc::fcntl(CTL_FD, libc::F_GETFD);
        if fl < 0 {
            eprintln!("screentra-addon-launch: control socket (fd 3) missing");
            std::process::exit(2);
        }
        libc::fcntl(CTL_FD, libc::F_SETFD, fl | libc::FD_CLOEXEC);
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
    }
    let launcher_pid = std::process::id() as i32;
    let _ = ctl::send(CTL_FD, &json!({ "t": "hello", "pid": launcher_pid }), None);
    // The config must arrive promptly.
    let mut pfd = libc::pollfd { fd: CTL_FD, events: libc::POLLIN, revents: 0 };
    if unsafe { libc::poll(&mut pfd, 1, 5000) } <= 0 {
        fail("no config received");
    }
    let cfg = match ctl::recv(CTL_FD) {
        Ok(Some((v, _))) if v["t"] == "config" => v,
        _ => fail("bad config message"),
    };
    let mut report = json!({ "launcher_pid": launcher_pid });

    // 1. cgroup
    let mut cgroup = json!({ "requested": false, "joined": false });
    if let Some(path) = cfg["cgroup"].as_str() {
        cgroup["requested"] = json!(true);
        match write_file(&format!("{path}/cgroup.procs"), &format!("{launcher_pid}\n")) {
            Ok(()) => cgroup["joined"] = json!(true),
            Err(e) => cgroup["error"] = json!(e),
        }
    }
    report["cgroup"] = cgroup;

    // 2. namespaces
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    if unsafe { libc::unshare(libc::CLONE_NEWUSER) } != 0 {
        fail(&format!("isolation unavailable: unshare(user): {}", errno()));
    }
    let maps = write_file("/proc/self/setgroups", "deny")
        .and_then(|_| write_file("/proc/self/uid_map", &format!("{uid} {uid} 1\n")))
        .and_then(|_| write_file("/proc/self/gid_map", &format!("{gid} {gid} 1\n")));
    if let Err(e) = maps {
        fail(&format!("isolation unavailable: {e}"));
    }
    // Only now: a non-dumpable process's /proc/self files belong to root and could not be written above.
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    // The launcher joins the new network/IPC/UTS namespaces itself (so its loopback listeners live in the
    // component's network).  PID and mount namespaces are entered by the processes that build the sandbox:
    // after `unshare(CLONE_NEWPID)` a process can no longer create threads, and `pivot_root` must not move the
    // launcher's own root.
    let ns = libc::CLONE_NEWNET | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS;
    if unsafe { libc::unshare(ns) } != 0 {
        fail(&format!("isolation unavailable: unshare(net,ipc,uts): {}", errno()));
    }
    if let Err(e) = lo_up() {
        fail(&format!("loopback: {e}"));
    }
    report["namespaces"] = json!({ "user": true, "mount": true, "pid": true, "net": true, "ipc": true, "uts": true });

    // 3. PID 1 of the sandbox
    let mut pipefd = [0 as libc::c_int; 2];
    if unsafe { libc::pipe2(pipefd.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        fail(&format!("pipe: {}", errno()));
    }
    let child = unsafe { libc::fork() };
    if child < 0 {
        fail(&format!("fork: {}", errno()));
    }
    if child == 0 {
        unsafe { libc::close(pipefd[0]) };
        pidns_parent_main(&cfg, pipefd[1], launcher_pid);
    }
    unsafe { libc::close(pipefd[1]) };

    // Collect PID 1's status lines until the component has exec'd (EOF) or failed.
    let mut reader = unsafe { std::fs::File::from_raw_fd(pipefd[0]) };
    let mut raw = Vec::new();
    let _ = reader.read_to_end(&mut raw);
    let mut sandbox = Value::Null;
    let mut err: Option<String> = None;
    let mut init_pid = child;
    for line in String::from_utf8_lossy(&raw).lines() {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if let Some(p) = v["init_pid"].as_i64() {
                init_pid = p as i32;
            } else if v["ok"] == true {
                sandbox = v["sandbox"].clone();
            } else if let Some(e) = v["error"].as_str() {
                err = Some(e.to_string());
            }
        }
    }
    if sandbox.is_null() && err.is_none() {
        err = Some("sandbox init died before reporting".into());
    }
    if let Some(e) = err {
        unsafe { libc::kill(init_pid, libc::SIGKILL) };
        unsafe { libc::kill(child, libc::SIGKILL) };
        let mut st = 0;
        unsafe { libc::waitpid(child, &mut st, 0) };
        fail(&e);
    }
    report["sandbox"] = sandbox;
    report["init_pid"] = json!(init_pid);

    // 4. the launcher itself: caps off, seccomp on, then only sockets
    let launcher_caps = drop_capabilities().is_ok();
    let launcher_seccomp = cfg["seccomp"].as_bool().unwrap_or(true) && seccomp::apply().is_ok();
    report["launcher"] = json!({ "caps_dropped": launcher_caps, "seccomp": launcher_seccomp });

    let relay = Arc::new(Relay { ctl: CTL_FD, next_id: AtomicU64::new(1), pending: Mutex::new(HashMap::new()), active: AtomicUsize::new(0) });
    let mut listening = Vec::new();
    if let Some(targets) = cfg["targets"].as_array() {
        for (idx, t) in targets.iter().enumerate() {
            let port = t["port"].as_u64().unwrap_or(0) as u16;
            match TcpListener::bind(("127.0.0.1", port)) {
                Ok(l) => {
                    listening.push(port);
                    let relay = relay.clone();
                    std::thread::spawn(move || {
                        for conn in l.incoming().flatten() {
                            let relay = relay.clone();
                            std::thread::spawn(move || relay_connection(relay, conn, idx));
                        }
                    });
                }
                Err(e) => fail(&format!("listen 127.0.0.1:{port}: {e}")),
            }
        }
    }
    report["listening"] = json!(listening);
    let _ = ctl::send(CTL_FD, &json!({ "t": "ready", "report": report }), None);

    // 5. control reader: conn answers, stop, and EOF (server gone) → kill everything
    let relay2 = relay.clone();
    let grace = get_u64(&cfg, "grace_ms", 2000);
    std::thread::spawn(move || loop {
        match ctl::recv(CTL_FD) {
            Ok(Some((v, fd))) => match v["t"].as_str() {
                Some("conn") => {
                    let id = v["id"].as_u64().unwrap_or(0);
                    if let Some(tx) = relay2.pending.lock().unwrap().remove(&id) {
                        let _ = tx.send((v["ok"].as_bool().unwrap_or(false), fd, v["err"].as_str().unwrap_or("").to_string()));
                    }
                }
                Some("stop") => {
                    unsafe { libc::kill(init_pid, libc::SIGTERM) };
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(grace));
                        unsafe { libc::kill(init_pid, libc::SIGKILL) };
                        unsafe { libc::kill(child, libc::SIGKILL) };
                    });
                }
                _ => {}
            },
            Ok(None) | Err(_) => {
                unsafe { libc::kill(init_pid, libc::SIGKILL) };
                unsafe { libc::kill(child, libc::SIGKILL) };
                std::thread::sleep(Duration::from_millis(200));
                std::process::exit(3);
            }
        }
    });

    let mut st: libc::c_int = 0;
    loop {
        let w = unsafe { libc::waitpid(child, &mut st, 0) };
        if w == child {
            break;
        }
        if w < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            break;
        }
    }
    let (code, signal) = if libc::WIFEXITED(st) { (libc::WEXITSTATUS(st), 0) } else { (-1, libc::WTERMSIG(st)) };
    let _ = ctl::send(CTL_FD, &json!({ "t": "exit", "code": code, "signal": signal }), None);
    let _ = std::io::stdout().flush();
    std::process::exit(0);
}

#[allow(dead_code)]
fn _unused(_: &dyn AsRawFd) {}
