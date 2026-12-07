//! Process-level tests: spawn the real helper binary and speak the real protocol to it.
//! These also verify, through /proc, that the OS confinement is actually in force.
#[path = "../src/protocol.rs"]
#[allow(dead_code)]
mod protocol;

use protocol::{encode_frame, encode_json, read_frame, write_bin, write_json, Frame, KIND_JSON};
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

const GOOD: &str = include_str!("../../tests/fixtures/addon-provider-wat/provider.wat");
const HELPER: &str = env!("CARGO_BIN_EXE_screentra-addon-host");

struct Helper {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    hello: Value,
}

fn spawn(args: &[&str]) -> Helper {
    let mut child = Command::new(HELPER)
        .args(args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn helper");
    let stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let hello = match read_frame(&mut stdout).expect("hello") {
        Some(Frame::Json(v)) => v,
        other => panic!("expected hello, got {other:?}"),
    };
    assert_eq!(hello["type"], "hello");
    Helper { child, stdin, stdout, hello }
}

impl Helper {
    fn send(&mut self, v: Value) {
        write_json(&mut self.stdin, &v).unwrap();
    }
    fn recv(&mut self) -> Value {
        match read_frame(&mut self.stdout) {
            Ok(Some(Frame::Json(v))) => v,
            other => panic!("expected a JSON frame, got {other:?}"),
        }
    }
    fn load(&mut self, wat_src: &str, limits: Value) -> Value {
        self.send(json!({ "type": "load", "limits": limits }));
        write_bin(&mut self.stdin, &wat::parse_str(wat_src).unwrap()).unwrap();
        self.recv()
    }
    /// Run a call, answering host requests like a server would.
    fn call(&mut self, id: u64, request: Value) -> Value {
        self.send(json!({ "type": "call", "id": id, "request": request }));
        loop {
            let m = self.recv();
            match m["type"].as_str() {
                Some("host") => {
                    let response = if m["op"] == "fetch" { json!({ "ok": true, "status": 200, "payload": { "quote": 7 } }) } else { json!({ "ok": true }) };
                    self.send(json!({ "type": "host_result", "id": m["id"], "response": response }));
                }
                Some("log") => {}
                Some("result") => return m,
                other => panic!("unexpected message {other:?}"),
            }
        }
    }
    fn wait_exit(&mut self, within: Duration) -> std::process::ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                return s;
            }
            if start.elapsed() >= within {
                let pid = self.child.id();
                let keep = |text: String, keys: &[&str]| text.lines().filter(|l| keys.iter().any(|k| l.starts_with(k))).collect::<Vec<_>>().join(" | ");
                panic!(
                    "helper did not exit within {within:?}; limits: {}; status: {}; stat: {}",
                    keep(proc_file(pid, "limits"), &["Max cpu time"]),
                    keep(proc_file(pid, "status"), &["State", "Threads", "SigBlk", "SigCgt", "SigIgn", "Seccomp"]),
                    proc_file(pid, "stat").split(' ').skip(13).take(4).collect::<Vec<_>>().join(","),
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn pid(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn proc_file(pid: u32, name: &str) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/{name}")).unwrap_or_default()
}

fn limit_line(pid: u32, label: &str) -> Vec<String> {
    proc_file(pid, "limits")
        .lines()
        .find(|l| l.starts_with(label))
        .map(|l| l[label.len()..].split_whitespace().take(2).map(String::from).collect())
        .unwrap_or_default()
}

#[test]
fn the_helper_confines_itself_before_saying_hello() {
    let h = spawn(&["--address-space-mb", "700", "--cpu-seconds", "200", "--nofile", "12", "--idle-seconds", "30"]);
    let sandbox = &h.hello["sandbox"];
    assert_eq!(h.hello["protocol"], 1);
    assert_eq!(sandbox["no_new_privs"], true, "{sandbox}");
    assert_eq!(sandbox["dumpable_off"], true);
    assert_eq!(sandbox["limits_applied"], true, "{sandbox}");
    let pid = h.pid();
    assert_eq!(h.hello["pid"].as_u64().unwrap() as u32, pid);
    // The kernel's own view (what the server re-checks too).
    let want = |label: &str, v: &str| assert_eq!(limit_line(pid, label), [v, v], "{label}");
    want("Max address space", &(700u64 * 1024 * 1024).to_string());
    want("Max cpu time", "200");
    want("Max open files", "12");
    want("Max processes", "0");
    want("Max file size", "0");
    want("Max core file size", "0");
    want("Max locked memory", "0");
    let status = proc_file(pid, "status");
    assert!(status.lines().any(|l| l.starts_with("NoNewPrivs:") && l.ends_with('1')), "{status}");
    // The seccomp deny list is installed (mode 2 = filter) and the helper says so.
    assert!(status.lines().any(|l| l.starts_with("Seccomp:") && l.ends_with('2')), "{status}");
    assert_eq!(sandbox["seccomp"], true);
    // (A non-dumpable process hides /proc/<pid>/fd from everyone but root, so descriptor hygiene is
    // asserted through the helper's own report: everything above stderr that was inherited is closed.)
    assert!(sandbox["closed_fds"].as_u64().is_some());
    if let Ok(dir) = std::fs::read_dir(format!("/proc/{pid}/fd")) {
        assert!(dir.count() <= 6, "only stdio (and its dups) may be open");
    }
    if sandbox["netns"] == true {
        // Fresh network namespace: loopback only, no capabilities left.
        let dev = proc_file(pid, "net/dev");
        let ifaces: Vec<&str> = dev.lines().skip(2).filter_map(|l| l.split(':').next()).map(str::trim).collect();
        assert_eq!(ifaces, ["lo"], "{dev}");
        assert!(status.lines().any(|l| l.starts_with("CapEff:") && l.ends_with("0000000000000000")), "capabilities were not dropped:\n{status}");
        assert_eq!(sandbox["caps_dropped"], true);
    } else {
        eprintln!("NOTE: network namespace unavailable here: {}", sandbox["errors"]);
    }
}

#[test]
fn full_session_load_call_host_round_trip_shutdown() {
    let mut h = spawn(&[]);
    let loaded = h.load(GOOD, json!({ "fuel": 5_000_000 }));
    assert_eq!(loaded, json!({ "type": "loaded", "ok": true }));
    for id in [1u64, 2, 3] {
        let r = h.call(id, json!({ "name": "Ada" }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["id"], id);
        assert_eq!(r["response"]["echo"], json!({ "name": "Ada" }));
        assert_eq!(r["response"]["fetched"]["payload"], json!({ "quote": 7 }));
        assert!(r["fuel_used"].as_u64().unwrap() > 0);
    }
    h.send(json!({ "type": "shutdown" }));
    assert!(h.wait_exit(Duration::from_secs(5)).success());
}

#[test]
fn a_bad_module_is_reported_and_the_helper_exits() {
    let mut h = spawn(&[]);
    h.send(json!({ "type": "load", "limits": {} }));
    write_bin(&mut h.stdin, b"\0asm\x01\0\0\0not really").unwrap();
    let m = h.recv();
    assert_eq!((m["type"].as_str(), m["ok"].as_bool(), m["code"].as_str()), (Some("loaded"), Some(false), Some("bad_module")), "{m}");
    assert!(h.wait_exit(Duration::from_secs(5)).success());
}

#[test]
fn fuel_stops_a_loop_and_the_helper_survives_to_answer_again() {
    let spin = r#"(module (memory (export "memory") 1) (data (i32.const 0) "{}")
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 1024)
      (func (export "provide") (param i32 i32) (result i64) (loop $l (br $l)) i64.const 2))"#;
    let mut h = spawn(&[]);
    assert_eq!(h.load(spin, json!({ "fuel": 100_000 }))["ok"], true);
    let started = Instant::now();
    let r = h.call(1, json!({}));
    assert_eq!((r["ok"].as_bool(), r["code"].as_str()), (Some(false), Some("out_of_fuel")), "{r}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(h.call(2, json!({}))["code"], "out_of_fuel");
}

#[test]
fn the_os_cpu_limit_kills_a_helper_that_outruns_fuel() {
    // HARD_FUEL (addon-host/src/main.rs) against a 1 s CPU rlimit: the kernel ends it.
    // 500M fuel ran out in under 1 s on fast GitHub runners, so the helper went idle and the test failed.
    let spin = r#"(module (memory (export "memory") 1)
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 1024)
      (func (export "provide") (param i32 i32) (result i64) (loop $l (br $l)) i64.const 2))"#;
    const HARD_FUEL: u64 = 2_000_000_000; // keep in lockstep with addon-host/src/main.rs
    let mut h = spawn(&["--cpu-seconds", "1"]);
    assert_eq!(h.load(spin, json!({ "fuel": HARD_FUEL }))["ok"], true);
    h.send(json!({ "type": "call", "id": 1, "request": {} }));
    let status = h.wait_exit(Duration::from_secs(30));
    use std::os::unix::process::ExitStatusExt;
    // SIGXCPU (24) then SIGKILL (9) at the hard limit; either way the helper is gone, signalled, not exited cleanly.
    assert!(status.signal().is_some() || !status.success(), "{status:?}");
}

#[test]
fn the_os_address_space_limit_contains_an_allocation_bomb() {
    // 62 MB of initial memory is within the engine's 64 MB cap but not within a 40 MB address-space rlimit.
    let hog = r#"(module (memory (export "memory") 1000)
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 1024)
      (func (export "provide") (param i32 i32) (result i64) i64.const 2))"#;
    let mut h = spawn(&["--address-space-mb", "40", "--no-netns"]);
    h.send(json!({ "type": "load", "limits": { "memory_bytes": 64 * 1024 * 1024 } }));
    write_bin(&mut h.stdin, &wat::parse_str(hog).unwrap()).unwrap();
    let start = Instant::now();
    let exit = loop {
        if let Some(s) = h.child.try_wait().unwrap() {
            break s;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "helper hung instead of failing");
        std::thread::sleep(Duration::from_millis(20));
    };
    // Either a clean `loaded: ok=false` + exit, or an allocation-failure abort: never a success of the bomb.
    let mut buf = Vec::new();
    let _ = std::io::Read::read_to_end(&mut h.stdout, &mut buf);
    let said_ok = String::from_utf8_lossy(&buf).contains("\"ok\":true");
    assert!(!said_ok, "the module must not have loaded under a 40 MB address-space limit");
    let _ = exit;
}

#[test]
fn protocol_violations_end_the_helper() {
    // garbage bytes
    let mut h = spawn(&[]);
    h.stdin.write_all(b"this is not a frame at all").unwrap();
    assert!(!h.wait_exit(Duration::from_secs(5)).success());
    // oversized length announced
    let mut h = spawn(&[]);
    h.stdin.write_all(&[0xff, 0xff, 0xff, 0xff, KIND_JSON]).unwrap();
    assert!(!h.wait_exit(Duration::from_secs(5)).success());
    // call before load
    let mut h = spawn(&[]);
    h.send(json!({ "type": "call", "id": 1, "request": {} }));
    assert!(!h.wait_exit(Duration::from_secs(5)).success());
    // unknown message type
    let mut h = spawn(&[]);
    h.send(json!({ "type": "run_shell", "cmd": "id" }));
    assert!(!h.wait_exit(Duration::from_secs(5)).success());
    // a binary frame where JSON is expected
    let mut h = spawn(&[]);
    h.stdin.write_all(&encode_frame(protocol::KIND_BIN, b"\0asm")).unwrap();
    assert!(!h.wait_exit(Duration::from_secs(5)).success());
    // load without the module frame
    let mut h = spawn(&[]);
    h.send(json!({ "type": "load", "limits": {} }));
    h.stdin.write_all(&encode_json(&json!({ "type": "shutdown" }))).unwrap();
    assert!(!h.wait_exit(Duration::from_secs(5)).success());
    // a second load
    let mut h = spawn(&[]);
    assert_eq!(h.load(GOOD, json!({}))["ok"], true);
    h.send(json!({ "type": "load", "limits": {} }));
    assert!(!h.wait_exit(Duration::from_secs(5)).success());
}

#[test]
fn only_a_matching_host_result_may_answer_a_host_request() {
    let mut h = spawn(&[]);
    assert_eq!(h.load(GOOD, json!({}))["ok"], true);
    h.send(json!({ "type": "call", "id": 1, "request": {} }));
    let m = loop {
        let m = h.recv();
        if m["type"] == "host" {
            break m;
        }
    };
    assert_eq!(m["op"], "fetch");
    // wrong id
    h.send(json!({ "type": "host_result", "id": 999, "response": { "ok": true } }));
    assert!(!h.wait_exit(Duration::from_secs(5)).success());
}

#[test]
fn closing_stdin_or_going_idle_ends_the_helper() {
    let mut child = Command::new(HELPER)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    assert!(matches!(read_frame(&mut stdout), Ok(Some(Frame::Json(_)))));
    drop(child.stdin.take()); // EOF
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "EOF is a clean exit");
    let mut h = spawn(&["--idle-seconds", "1"]);
    assert!(h.wait_exit(Duration::from_secs(10)).success(), "idle helpers exit by themselves");
}
