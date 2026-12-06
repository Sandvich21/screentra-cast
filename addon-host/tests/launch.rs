//! Hostile-fixture tests for the service launcher (`screentra-addon-launch`): each test plays the server
//! (control socket, config, relay of allowed network targets) against the real binary and a small Python
//! fixture that tries something it must not be able to do, then asserts on what the KERNEL says happened.
//! Nothing here touches the network beyond 127.0.0.1 and nothing needs root.
#[path = "../src/ctl.rs"]
#[allow(dead_code)]
mod ctl;

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LAUNCH: &str = env!("CARGO_BIN_EXE_screentra-addon-launch");
const PY: &str = "/usr/bin/python3";

fn have_python() -> bool {
    std::path::Path::new(PY).exists()
}

macro_rules! need_python {
    () => {
        if !have_python() {
            eprintln!("SKIP: {PY} missing");
            return;
        }
    };
}

struct Svc {
    child: Child,
    ctl: OwnedFd,
    rx: Receiver<Value>,
    dir: PathBuf,
    out: PathBuf,
    ready: Value,
    exit: Option<Value>,
}

static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn default_config(dir: &PathBuf) -> Value {
    json!({
        "root": dir.join("root"), "app": dir.join("app"),
        "argv": [PY, "/app/main.py"],
        "env": { "PATH": "/usr/bin:/bin", "HOME": "/tmp", "LANG": "C" },
        "limits": { "nofile": 128, "nproc": 32, "fsize_mb": 16, "tmp_mb": 8 },
        "targets": [], "grace_ms": 500, "nice": 5, "seccomp": std::env::var("LAUNCH_TEST_NO_SECCOMP").is_err(),
    })
}

/// Start a fixture.  `targets` are what the "server" will agree to connect to (index = target index).
fn start_with(files: &[(&str, &str)], tweak: impl FnOnce(&mut Value), targets: Vec<Option<SocketAddr>>) -> Result<Svc, String> {
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("addon-launch-test-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("root")).unwrap();
    std::fs::create_dir_all(dir.join("app")).unwrap();
    for (name, content) in files {
        std::fs::write(dir.join("app").join(name), content).unwrap();
    }
    let mut cfg = default_config(&dir);
    tweak(&mut cfg);
    let (mine, theirs) = ctl::socketpair().unwrap();
    let out = dir.join("out.txt");
    let outf = std::fs::File::create(&out).unwrap();
    let theirs_fd = theirs.as_raw_fd();
    let mut cmd = Command::new(LAUNCH);
    cmd.env_clear().current_dir("/").stdin(Stdio::null()).stdout(Stdio::from(outf.try_clone().unwrap())).stderr(Stdio::from(outf));
    unsafe {
        cmd.pre_exec(move || {
            if libc::dup2(theirs_fd, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    drop(theirs);

    let (tx, rx) = channel();
    let reader_fd = unsafe { libc::dup(mine.as_raw_fd()) };
    let reader = unsafe { OwnedFd::from_raw_fd(reader_fd) };
    let sender_fd = mine.as_raw_fd();
    let targets = Arc::new(Mutex::new(targets));
    std::thread::spawn(move || {
        while let Ok(Some((msg, _))) = ctl::recv(reader.as_raw_fd()) {
            if msg["t"] == "connect" {
                let id = msg["id"].as_u64().unwrap();
                let idx = msg["target"].as_u64().unwrap() as usize;
                let addr = targets.lock().unwrap().get(idx).cloned().flatten();
                match addr.and_then(|a| TcpStream::connect_timeout(&a, Duration::from_secs(2)).ok()) {
                    Some(s) => {
                        let _ = ctl::send(sender_fd_dup(&reader), &json!({ "t": "conn", "id": id, "ok": true }), Some(s.as_raw_fd()));
                    }
                    None => {
                        let _ = ctl::send(sender_fd_dup(&reader), &json!({ "t": "conn", "id": id, "ok": false, "err": "denied" }), None);
                    }
                }
            } else {
                let _ = tx.send(msg);
            }
        }
    });
    let _ = sender_fd;
    let mut svc = Svc { child, ctl: mine, rx, dir, out, ready: Value::Null, exit: None };
    let hello = svc.recv(5).ok_or("no hello")?;
    assert_eq!(hello["t"], "hello");
    ctl::send(svc.ctl.as_raw_fd(), &json!({ "t": "config", "root": cfg["root"], "app": cfg["app"], "argv": cfg["argv"], "env": cfg["env"],
        "limits": cfg["limits"], "targets": cfg["targets"], "grace_ms": cfg["grace_ms"], "nice": cfg["nice"], "seccomp": cfg["seccomp"],
        "cgroup": cfg.get("cgroup").cloned().unwrap_or(Value::Null) }), None)
        .unwrap();
    let m = svc.recv(15).ok_or("no ready/error")?;
    match m["t"].as_str() {
        Some("ready") => {
            svc.ready = m["report"].clone();
            Ok(svc)
        }
        Some("error") => Err(m["msg"].as_str().unwrap_or("?").to_string()),
        Some("exit") => {
            svc.exit = Some(m);
            Ok(svc)
        }
        other => Err(format!("unexpected {other:?}")),
    }
}

// The reader thread answers on the same socket; it only needs a raw fd that outlives it.
fn sender_fd_dup(reader: &OwnedFd) -> i32 {
    reader.as_raw_fd()
}

fn start(files: &[(&str, &str)], tweak: impl FnOnce(&mut Value)) -> Svc {
    start_with(files, tweak, vec![]).expect("service starts")
}

impl Svc {
    fn recv(&mut self, secs: u64) -> Option<Value> {
        self.rx.recv_timeout(Duration::from_secs(secs)).ok()
    }
    fn wait_exit(&mut self, secs: u64) -> Value {
        if let Some(e) = self.exit.clone() {
            return e;
        }
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if let Some(m) = self.recv(1) {
                if m["t"] == "exit" {
                    self.exit = Some(m.clone());
                    return m;
                }
            }
        }
        panic!("component did not exit in {secs}s; output:\n{}", self.output());
    }
    fn output(&self) -> String {
        std::fs::read_to_string(&self.out).unwrap_or_default()
    }
    fn json_output(&self) -> Value {
        let o = self.output();
        let line = o.lines().rev().find(|l| l.starts_with('{')).unwrap_or_else(|| panic!("no JSON in output: {o}"));
        serde_json::from_str(line).unwrap()
    }
}

impl Drop for Svc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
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

fn wait_gone(marker: &str, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if pids_with_marker(marker).is_empty() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn wait_present(marker: &str, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if !pids_with_marker(marker).is_empty() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

const FACTS: &str = r#"
import os, json, sys
def tryit(f):
    try:
        return {"ok": True, "v": f()}
    except OSError as e:
        return {"ok": False, "errno": e.errno}
    except Exception as e:
        return {"ok": False, "err": type(e).__name__}
status = dict(l.split(":", 1) for l in open("/proc/self/status").read().splitlines() if ":" in l)
def write(p):
    with open(p, "w") as f: f.write("x")
out = {
  "pid": os.getpid(), "uid": os.getuid(),
  "root": sorted(os.listdir("/")),
  "pids": sorted(int(p) for p in os.listdir("/proc") if p.isdigit()),
  "cap_eff": status["CapEff"].strip(), "cap_bnd": status["CapBnd"].strip(),
  "nnp": status["NoNewPrivs"].strip(), "seccomp": status["Seccomp"].strip(),
  "write_tmp": tryit(lambda: write("/tmp/x")),
  "write_app": tryit(lambda: write("/app/x")),
  "write_usr": tryit(lambda: write("/usr/x")),
  "write_root": tryit(lambda: write("/x")),
  "read_home": tryit(lambda: os.listdir("/home")),
  "read_workspace": tryit(lambda: os.listdir("/workspace")),
  "read_old": tryit(lambda: os.listdir("/.oldroot")),
  "read_shadow": tryit(lambda: open("/etc/shadow").read()),
  "mknod": tryit(lambda: os.mknod("/tmp/dev", 0o600 | 0o020000, os.makedev(1, 3))),
  "tmp_exec": tryit(lambda: (os.chmod("/tmp/x", 0o755), os.execv("/tmp/x", ["/tmp/x"]))),
  "hostname": tryit(lambda: open("/proc/sys/kernel/hostname", "w").write("pwn")),
}
print(json.dumps(out))
"#;

#[test]
fn the_component_sees_a_tiny_private_world_and_nothing_of_the_host() {
    need_python!();
    let mut s = start(&[("main.py", FACTS)], |_| {});
    let sb = &s.ready["sandbox"];
    assert_eq!(sb["fs_confined"], true, "{}", s.ready);
    assert_eq!(sb["caps_dropped"], true);
    assert_eq!(sb["no_new_privs"], true);
    assert_eq!(sb["seccomp"], true);
    assert_eq!(s.ready["namespaces"], json!({ "user": true, "mount": true, "pid": true, "net": true, "ipc": true, "uts": true }));
    assert_eq!(s.ready["launcher"], json!({ "caps_dropped": true, "seccomp": true }));
    let exit = s.wait_exit(20);
    assert_eq!(exit["code"], 0, "{}", s.output());
    let o = s.json_output();
    // PID namespace: init is 1, the component is 2, nothing else exists.
    assert_eq!(o["pid"], 2);
    assert_eq!(o["pids"], json!([1, 2]));
    // Mount namespace: only the minimal root.
    let root: Vec<String> = serde_json::from_value(o["root"].clone()).unwrap();
    for must in ["app", "dev", "proc", "tmp", "usr"] {
        assert!(root.contains(&must.to_string()), "{root:?}");
    }
    for must_not in ["home", "workspace", "var", "root", "opt", "srv", "mnt", "media", "run", "sys", ".oldroot"] {
        assert!(!root.contains(&must_not.to_string()), "{must_not} visible in {root:?}");
    }
    // Capabilities / privileges.
    assert!(o["cap_eff"].as_str().unwrap().chars().all(|c| c == '0'), "{o}");
    assert!(o["cap_bnd"].as_str().unwrap().chars().all(|c| c == '0'), "{o}");
    assert_eq!(o["nnp"], "1");
    assert_eq!(o["seccomp"], "2");
    // Filesystem writes: /tmp only.
    assert_eq!(o["write_tmp"]["ok"], true);
    for p in ["write_app", "write_usr", "write_root"] {
        assert_eq!(o[p]["ok"], false, "{p}: {o}");
        assert_eq!(o[p]["errno"], 30, "{p} should be EROFS: {o}");
    }
    for p in ["read_home", "read_workspace", "read_old", "read_shadow"] {
        assert_eq!(o[p]["ok"], false, "{p}: {o}");
        assert_eq!(o[p]["errno"], 2, "{p} should be ENOENT: {o}");
    }
    assert_eq!(o["mknod"]["ok"], false);
    assert_eq!(o["tmp_exec"]["ok"], false, "/tmp is noexec: {o}");
    assert_eq!(o["hostname"]["ok"], false);
}

const ESCAPES: &str = r#"
import os, json, ctypes, errno, socket
libc = ctypes.CDLL(None, use_errno=True)
def call(name, *args, restype=ctypes.c_long):
    f = getattr(libc, name)
    f.restype = restype
    r = f(*args)
    return {"rc": r, "errno": ctypes.get_errno()}
SYS = {"x86_64": dict(ptrace=101, mount=165, unshare=272, setns=308, pivot_root=155, chroot=161, bpf=321, io_uring_setup=425, userfaultfd=323, keyctl=250, perf_event_open=298, clone3=435, reboot=169, kexec_load=246, init_module=175, open_by_handle_at=304)}
import platform
sys = SYS.get(platform.machine(), {})
def sc(n, *a):
    libc.syscall.restype = ctypes.c_long
    r = libc.syscall(ctypes.c_long(sys[n]), *[ctypes.c_long(x) for x in a])
    return {"rc": r, "errno": ctypes.get_errno()}
out = {}
for n in sys:
    if n == "clone3":
        out[n] = sc(n, 0, 0)
    else:
        out[n] = sc(n, 0, 0, 0, 0, 0)
out["unshare_user"] = sc("unshare", 0x10000000)
out["unshare_net"] = sc("unshare", 0x40000000)
out["setuid0"] = call("setuid", 0, restype=ctypes.c_int)
def conn(host, port):
    s = socket.socket(); s.settimeout(3)
    try:
        s.connect((host, port)); return {"ok": True}
    except OSError as e:
        return {"ok": False, "errno": e.errno}
out["net_public"] = conn("1.1.1.1", 443)
out["net_lan"] = conn("192.168.1.1", 80)
out["net_loopback_closed"] = conn("127.0.0.1", 9)
print(json.dumps(out))
"#;

#[test]
fn escape_attempts_are_refused_by_the_kernel() {
    need_python!();
    if std::env::consts::ARCH != "x86_64" {
        eprintln!("SKIP: syscall numbers in the fixture are x86_64");
        return;
    }
    let mut s = start(&[("main.py", ESCAPES)], |_| {});
    assert_eq!(s.wait_exit(30)["code"], 0, "{}", s.output());
    let o = s.json_output();
    // seccomp deny list → EPERM (1); clone3 → ENOSYS (38).
    for n in ["ptrace", "mount", "unshare", "setns", "pivot_root", "chroot", "bpf", "io_uring_setup", "userfaultfd", "keyctl", "perf_event_open", "reboot", "kexec_load", "init_module", "open_by_handle_at", "unshare_user", "unshare_net"] {
        assert_eq!(o[n]["rc"], -1, "{n}: {o}");
        assert_eq!(o[n]["errno"], 1, "{n} should be EPERM: {o}");
    }
    assert_eq!(o["clone3"]["errno"], 38, "{o}");
    assert_eq!(o["setuid0"]["rc"], -1);
    // Network: no route anywhere; loopback is the component's own empty one.
    for n in ["net_public", "net_lan"] {
        assert_eq!(o[n]["ok"], false, "{n}: {o}");
        assert!([101, 113].contains(&o[n]["errno"].as_i64().unwrap()), "{n} should be ENETUNREACH/EHOSTUNREACH: {o}");
    }
    assert_eq!(o["net_loopback_closed"]["errno"], 111);
}

#[test]
fn fork_bomb_is_capped_by_the_process_limit_and_leaves_nothing_behind() {
    need_python!();
    let script = r#"
import os, sys, json, time
kids = []
err = None
for i in range(2000):
    try:
        pid = os.fork()
    except OSError as e:
        err = e.errno
        break
    if pid == 0:
        os.execv("/usr/bin/sleep", ["sleep", "1357.9"])
    kids.append(pid)
print(json.dumps({"forked": len(kids), "errno": err}))
sys.stdout.flush()
time.sleep(0.5)
"#;
    let mut s = start(&[("main.py", script)], |c| c["limits"]["nproc"] = json!(20));
    let t = Instant::now();
    assert_eq!(s.wait_exit(30)["code"], 0, "{}", s.output());
    let o = s.json_output();
    let forked = o["forked"].as_u64().unwrap();
    assert!(forked < 20, "the fork limit must hold, forked {forked}: {o}");
    assert_eq!(o["errno"], 11, "EAGAIN expected: {o}");
    // Every child died with the namespace.
    assert!(wait_gone("1357.9", 5), "leftover processes: {:?}", pids_with_marker("1357.9"));
    eprintln!("MEASURED fork bomb: capped at {forked} extra processes with nproc=20 in {:?}", t.elapsed());
}

#[test]
fn memory_bomb_hits_the_data_limit_fallback() {
    need_python!();
    let script = r#"
import json
chunks = []
err = None
try:
    for i in range(4096):
        chunks.append(bytearray(8 * 1024 * 1024))
        chunks[-1][::4096] = b"x" * (len(chunks[-1][::4096]))
except MemoryError:
    err = "MemoryError"
print(json.dumps({"mib": len(chunks) * 8, "err": err}))
"#;
    let mut s = start(&[("main.py", script)], |c| c["limits"]["data_mb"] = json!(96));
    assert_eq!(s.wait_exit(30)["code"], 0, "{}", s.output());
    let o = s.json_output();
    assert_eq!(o["err"], "MemoryError", "{o}");
    let mib = o["mib"].as_u64().unwrap();
    assert!(mib <= 96, "{o}");
    eprintln!("MEASURED memory bomb: stopped at {mib} MiB with RLIMIT_DATA=96 MiB (fallback mode)");
}

#[test]
fn runaway_cpu_is_killed_by_the_cpu_limit_fallback() {
    need_python!();
    let script = "while True:\n    pass\n";
    let mut s = start(&[("main.py", script)], |c| c["limits"]["cpu_seconds"] = json!(1));
    let t = Instant::now();
    let exit = s.wait_exit(30);
    // soft == hard limit, so the kernel goes straight to SIGKILL (init reports 128+9).
    assert_eq!(exit["code"], 137, "{exit}");
    eprintln!("MEASURED cpu spin: killed after {:?} with RLIMIT_CPU=1s", t.elapsed());
}

#[test]
fn output_flood_and_disk_fill_are_bounded() {
    need_python!();
    let script = r#"
import json
err = None
n = 0
try:
    with open("/tmp/fill", "wb") as f:
        while True:
            f.write(b"x" * 65536); f.flush(); n += 65536
except OSError as e:
    err = e.errno
print(json.dumps({"written": n, "errno": err}))
"#;
    let mut s = start(&[("main.py", script)], |c| c["limits"]["tmp_mb"] = json!(4));
    assert_eq!(s.wait_exit(30)["code"], 0, "{}", s.output());
    let o = s.json_output();
    assert_eq!(o["errno"], 28, "ENOSPC expected: {o}");
    assert!(o["written"].as_u64().unwrap() <= 4 * 1024 * 1024);
}

#[test]
fn orphans_die_with_the_component_with_the_launcher_and_with_the_server() {
    need_python!();
    // (1) a daemonising child must not outlive the component.
    let daemon = r#"
import os, time
if os.fork() == 0:
    os.setsid()
    os.execv("/usr/bin/sleep", ["sleep", "2468.1"])
print("main exiting")
time.sleep(0.3)
"#;
    let mut s = start(&[("main.py", daemon)], |_| {});
    s.wait_exit(20);
    assert!(wait_gone("2468.1", 5), "daemonised child survived");

    // (2) SIGKILL on the launcher (what a crash looks like): the whole namespace goes.
    let forever = "import os\nos.execv('/usr/bin/sleep', ['sleep', '3579.2'])\n";
    let s = start(&[("main.py", forever)], |_| {});
    assert!(wait_present("3579.2", 5));
    unsafe { libc::kill(s.child.id() as i32, libc::SIGKILL) };
    assert!(wait_gone("3579.2", 5), "component survived the launcher");
    drop(s);

    // (3) The server vanishing (control socket EOF) kills the component and the launcher exits.
    let mut s = start(&[("main.py", forever.replace("3579.2", "4680.3").as_str())], |_| {});
    assert!(wait_present("4680.3", 5));
    let Svc { ctl, .. } = &mut s;
    unsafe { libc::shutdown(ctl.as_raw_fd(), libc::SHUT_RDWR) };
    assert!(wait_gone("4680.3", 5), "component survived the server");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && s.child.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(s.child.try_wait().unwrap().is_some(), "launcher still running after the server went away");
}

#[test]
fn stop_is_graceful_then_forceful() {
    need_python!();
    let graceful = "import signal, sys, time\nsignal.signal(signal.SIGTERM, lambda *a: (print('term', flush=True), sys.exit(0)))\nprint('up', flush=True)\ntime.sleep(60)\n";
    let mut s = start(&[("main.py", graceful)], |_| {});
    std::thread::sleep(Duration::from_millis(800));
    ctl::send(s.ctl.as_raw_fd(), &json!({ "t": "stop" }), None).unwrap();
    let e = s.wait_exit(10);
    assert_eq!(e["code"], 0, "{}", s.output());
    assert!(s.output().contains("term"));

    let stubborn = "import signal, time\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\nprint('up', flush=True)\ntime.sleep(60)\n";
    let mut s = start(&[("main.py", stubborn)], |_| {});
    std::thread::sleep(Duration::from_millis(800));
    let t = Instant::now();
    ctl::send(s.ctl.as_raw_fd(), &json!({ "t": "stop" }), None).unwrap();
    let e = s.wait_exit(10);
    assert_eq!(e["code"], -1, "{e}");
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    eprintln!("MEASURED stop: stubborn component force-killed after {:?} (grace 500 ms)", t.elapsed());
}

fn echo_server() -> (SocketAddr, std::thread::JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let h = std::thread::spawn(move || {
        l.set_nonblocking(false).unwrap();
        if let Ok((mut c, _)) = l.accept() {
            let mut buf = [0u8; 256];
            while let Ok(n) = c.read(&mut buf) {
                if n == 0 || c.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    });
    (addr, h)
}

#[test]
fn network_is_a_loopback_relay_to_the_servers_allow_list_and_nothing_else() {
    need_python!();
    let (addr, h) = echo_server();
    let script = format!(
        r#"
import socket, json
def talk(port, msg):
    s = socket.socket(); s.settimeout(5)
    try:
        s.connect(("127.0.0.1", port)); s.sendall(msg); s.shutdown(socket.SHUT_WR)
        return {{"ok": True, "echo": s.recv(100).decode()}}
    except OSError as e:
        return {{"ok": False, "errno": e.errno}}
out = {{}}
out["allowed"] = talk(20000, b"hello rtsp")
out["denied_by_server"] = talk(20001, b"x")
out["direct_to_real_port"] = talk({real}, b"x")
print(json.dumps(out))
"#,
        real = addr.port()
    );
    let mut s = start_with(
        &[("main.py", script.as_str())],
        |c| c["targets"] = json!([{ "port": 20000 }, { "port": 20001 }]),
        vec![Some(addr), None],
    )
    .expect("starts");
    assert_eq!(s.ready["listening"], json!([20000, 20001]));
    assert_eq!(s.wait_exit(30)["code"], 0, "{}", s.output());
    let o = s.json_output();
    assert_eq!(o["allowed"], json!({ "ok": true, "echo": "hello rtsp" }), "{o}");
    // The server refused target 1: the connection is accepted locally and then closed with nothing relayed.
    assert!(o["denied_by_server"]["ok"] == false || o["denied_by_server"]["echo"] == "", "{o}");
    // The real listener on the host's loopback is NOT reachable from the private namespace.
    assert_eq!(o["direct_to_real_port"]["ok"], false, "{o}");
    assert_eq!(o["direct_to_real_port"]["errno"], 111, "{o}");
    let _ = h.join();
}

#[test]
fn a_real_ffmpeg_runs_inside_the_sandbox_against_a_synthetic_source() {
    if !std::path::Path::new("/usr/bin/ffmpeg").exists() {
        eprintln!("SKIP: /usr/bin/ffmpeg missing");
        return;
    }
    let mut s = start(&[("main.py", "")], |c| {
        c["argv"] = json!(["/usr/bin/ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=duration=2:size=160x120:rate=10", "-f", "null", "-"]);
        c["limits"]["nproc"] = json!(256);
    });
    let t = Instant::now();
    let e = s.wait_exit(60);
    assert_eq!(e["code"], 0, "{}", s.output());
    eprintln!("MEASURED ffmpeg testsrc 2 s inside the sandbox: exit 0 in {:?}", t.elapsed());
}

#[test]
fn a_bad_environment_fails_closed_with_a_clear_error() {
    need_python!();
    let r = start_with(&[("main.py", "print(1)")], |c| c["argv"] = json!(["/app/does-not-exist"]), vec![]);
    let msg = r.err().expect("must fail");
    assert!(msg.contains("exec"), "{msg}");
}
