//! `screentra-addon-host`: runs one signed add-on WASM provider per process.
//!
//! The server spawns this binary with a cleared environment and talks to it over stdin/stdout
//! (see `protocol.rs`).  The very first thing `main` does is confine the process (`sandbox.rs`);
//! only then does it say `hello`.  It exits on any protocol violation, on EOF, on `shutdown`, and
//! after an idle period, and never touches the filesystem or network.

mod engine;
mod protocol;
mod sandbox;
mod seccomp;

use engine::{Bridge, Limits, Provider};
use protocol::{read_frame, write_json, Frame, PROTOCOL_VERSION};
use serde_json::{json, Value};
use std::fs::File;

use std::os::unix::io::FromRawFd;
use std::time::{SystemTime, UNIX_EPOCH};

// Hard ceilings: whatever the server asks for is clamped to these.
const HARD_MEMORY_BYTES: u64 = 256 * 1024 * 1024;
const HARD_FUEL: u64 = 2_000_000_000;
const HARD_RESPONSE_BYTES: u64 = 1024 * 1024;
/// Phase 4: one host answer copied into the guest (a raw upstream body of ≤ 4 MiB as base64 plus envelope).
const HARD_ANSWER_BYTES: u64 = 6 * 1024 * 1024;
const DEFAULT_IDLE_SECONDS: i32 = 120;

struct StdioBridge {
    input: File,
    output: File,
    next_id: u64,
}

impl Bridge for StdioBridge {
    fn host(&mut self, call: u64, op: &str, request: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        if write_json(&mut self.output, &json!({ "type": "host", "id": id, "call": call, "op": op, "request": request })).is_err() {
            std::process::exit(2);
        }
        match read_frame(&mut self.input) {
            Ok(Some(Frame::Json(v))) if v["type"] == "host_result" && v["id"] == id => v.get("response").cloned().unwrap_or(Value::Null),
            _ => std::process::exit(3), // only a matching host_result is acceptable here
        }
    }

    fn log(&mut self, level: &str, msg: &str) {
        let _ = write_json(&mut self.output, &json!({ "type": "log", "level": level, "msg": msg }));
    }

    fn now(&self) -> i64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
    }
}

fn wait_readable(fd: i32, timeout_ms: i32) -> bool {
    let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    rc > 0
}

fn arg_value(args: &[String], name: &str) -> Option<u64> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok())
}

fn limits_from(value: &Value) -> Limits {
    let mut limits = Limits::default();
    let get = |k: &str| value.get(k).and_then(|v| v.as_u64());
    if let Some(v) = get("memory_bytes") {
        limits.memory_bytes = v.clamp(64 * 1024, HARD_MEMORY_BYTES) as usize;
    }
    if let Some(v) = get("fuel") {
        limits.fuel = v.clamp(1_000, HARD_FUEL);
    }
    if let Some(v) = get("max_fetches") {
        limits.max_fetches = v.min(32) as u32;
    }
    if let Some(v) = get("max_publishes") {
        limits.max_publishes = v.min(16) as u32;
    }
    if let Some(v) = get("response_bytes") {
        limits.response_bytes = v.clamp(1024, HARD_RESPONSE_BYTES) as usize;
    }
    // Older servers do not send `answer_bytes`: host answers keep the provider response cap then.
    limits.answer_bytes = match get("answer_bytes") {
        Some(v) => v.clamp(1024, HARD_ANSWER_BYTES) as usize,
        None => limits.response_bytes,
    };
    if let Some(v) = get("stack_bytes") {
        limits.stack_bytes = v.clamp(64 * 1024, 2 * 1024 * 1024) as usize;
    }
    limits
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let defaults = sandbox::SandboxConfig::default();
    let config = sandbox::SandboxConfig {
        address_space_bytes: arg_value(&args, "--address-space-mb").map(|m| m * 1024 * 1024).unwrap_or(defaults.address_space_bytes),
        cpu_seconds: arg_value(&args, "--cpu-seconds").unwrap_or(defaults.cpu_seconds),
        nofile: arg_value(&args, "--nofile").unwrap_or(defaults.nofile),
        isolate_network: !args.iter().any(|a| a == "--no-netns"),
    };
    let idle_ms = arg_value(&args, "--idle-seconds").map(|s| s as i32).unwrap_or(DEFAULT_IDLE_SECONDS).saturating_mul(1000);

    // Confine ourselves first.  After this point the process cannot fork, open many files,
    // write files, or (when the namespace is available) reach any network.
    let status = sandbox::apply(&config);

    // SAFETY: fds 0 and 1 are the pipes the server gave us; each File below owns its own dup.
    let mut input = unsafe { File::from_raw_fd(0) };
    let mut output = unsafe { File::from_raw_fd(1) };
    let bridge_in = input.try_clone().unwrap_or_else(|_| std::process::exit(2));
    let bridge_out = output.try_clone().unwrap_or_else(|_| std::process::exit(2));
    let pid = std::process::id();
    if write_json(&mut output, &json!({ "type": "hello", "protocol": PROTOCOL_VERSION, "pid": pid, "sandbox": status.to_json() })).is_err() {
        std::process::exit(2);
    }

    let mut provider: Option<Provider> = None;
    let mut bridge_slot = Some(StdioBridge { input: bridge_in, output: bridge_out, next_id: 0 });
    loop {
        if !wait_readable(0, idle_ms) {
            std::process::exit(0); // idle (or error): nothing to do, free the memory
        }
        let frame = match read_frame(&mut input) {
            Ok(Some(f)) => f,
            Ok(None) => std::process::exit(0),
            Err(_) => std::process::exit(4),
        };
        let Frame::Json(msg) = frame else { std::process::exit(4) };
        match msg["type"].as_str() {
            Some("load") if provider.is_none() => {
                let limits = limits_from(&msg["limits"]);
                let module = match read_frame(&mut input) {
                    Ok(Some(Frame::Bin(bytes))) => bytes,
                    _ => std::process::exit(4),
                };
                let bridge = match bridge_slot.take() {
                    Some(b) => b,
                    None => std::process::exit(4),
                };
                match Provider::load(&module, &limits, Box::new(bridge)) {
                    Ok(p) => {
                        provider = Some(p);
                        let _ = write_json(&mut output, &json!({ "type": "loaded", "ok": true }));
                    }
                    Err(e) => {
                        let _ = write_json(&mut output, &json!({ "type": "loaded", "ok": false, "code": e.code, "message": e.message }));
                        std::process::exit(0);
                    }
                }
            }
            Some("call") => {
                let (Some(p), Some(id)) = (provider.as_mut(), msg["id"].as_u64()) else { std::process::exit(4) };
                let reply = match p.call(id, &msg["request"]) {
                    Ok((response, fuel_used)) => json!({ "type": "result", "id": id, "ok": true, "response": response, "fuel_used": fuel_used, "memory_bytes": p.memory_bytes() }),
                    Err(e) => json!({ "type": "result", "id": id, "ok": false, "code": e.code, "message": e.message }),
                };
                if write_json(&mut output, &reply).is_err() {
                    std::process::exit(2);
                }
            }
            Some("shutdown") => std::process::exit(0),
            _ => std::process::exit(4),
        }
    }
}

