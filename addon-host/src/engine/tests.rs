//! Engine tests: hostile modules written in WAT.
use super::*;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
struct Seen {
    host: Vec<(String, Value)>,
    logs: Vec<(String, String)>,
}

struct Mock {
    seen: Rc<RefCell<Seen>>,
}

impl Bridge for Mock {
    fn host(&mut self, _call: u64, op: &str, request: Value) -> Value {
        self.seen.borrow_mut().host.push((op.to_string(), request));
        if op == "fetch" {
            json!({ "ok": true, "status": 200, "payload": { "quote": 42 } })
        } else {
            json!({ "ok": true })
        }
    }
    fn log(&mut self, level: &str, msg: &str) {
        self.seen.borrow_mut().logs.push((level.into(), msg.into()));
    }
    fn now(&self) -> i64 {
        1_700_000_000
    }
}

fn wasm(src: &str) -> Vec<u8> {
    wat::parse_str(src).unwrap_or_else(|e| panic!("bad test WAT: {e}"))
}

fn load(src: &str, limits: &Limits) -> (Result<Provider, ProviderError>, Rc<RefCell<Seen>>) {
    let seen = Rc::new(RefCell::new(Seen::default()));
    let provider = Provider::load(&wasm(src), limits, Box::new(Mock { seen: seen.clone() }));
    (provider, seen)
}

fn small() -> Limits {
    Limits { fuel: 200_000, memory_bytes: 4 * 1024 * 1024, ..Limits::default() }
}

/// A complete, well-behaved provider: logs, reads the clock, fetches `quote`, publishes `latest`,
/// and answers `{"echo":<request>,"fetched":<fetch response>}`.
pub const GOOD: &str = include_str!("../../../tests/fixtures/addon-provider-wat/provider.wat");

#[test]
fn a_well_behaved_provider_round_trips_requests_fetches_and_publishes() {
    let (p, seen) = load(GOOD, &Limits::default());
    let mut p = p.unwrap();
    for i in 0..3 {
        let (resp, used) = p.call(i, &json!({ "name": "Ada" })).unwrap();
        assert_eq!(resp["echo"], json!({ "name": "Ada" }));
        assert_eq!(resp["fetched"], json!({ "ok": true, "status": 200, "payload": { "quote": 42 } }));
        assert!(used > 0 && used < 200_000, "fuel used {used}");
    }
    let seen = seen.borrow();
    assert_eq!(seen.host.len(), 6, "one fetch and one publish per call");
    assert_eq!(seen.host[0].0, "fetch");
    assert_eq!(seen.host[0].1, json!({ "channel": "quote", "params": {} }));
    assert_eq!(seen.host[1], ("publish".to_string(), json!({ "channel": "latest", "value": { "seen": 1 } })));
    assert_eq!(seen.logs[0], ("info".to_string(), "provider ran".to_string()));
}

#[test]
fn an_infinite_loop_runs_out_of_fuel_and_the_provider_stays_usable_for_a_fresh_load() {
    let src = r#"(module
      (memory (export "memory") 1)
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 1024)
      (func (export "provide") (param i32 i32) (result i64) (loop $l (br $l)) i64.const 0))"#;
    let (p, _) = load(src, &small());
    let mut p = p.unwrap();
    let started = std::time::Instant::now();
    let e = p.call(1, &json!({})).unwrap_err();
    assert_eq!(e.code, "out_of_fuel", "{e:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    // The fuel budget is per call: the next call gets a full budget (and also runs out, deterministically).
    assert_eq!(p.call(2, &json!({})).unwrap_err().code, "out_of_fuel");
}

#[test]
fn memory_bombs_are_refused_at_load_or_denied_at_grow_time() {
    // Declares more memory than the limit.
    let big = r#"(module (memory (export "memory") 5000)
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 8)
      (func (export "provide") (param i32 i32) (result i64) i64.const 0))"#;
    assert_eq!(load(big, &small()).0.err().unwrap().code, "bad_module");
    // Grows until the host says no, then answers normally.
    let grow = r#"(module (memory (export "memory") 1)
      (data (i32.const 0) "{\"grown\":true}")
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 4096)
      (func (export "provide") (param i32 i32) (result i64)
        (loop $again (br_if $again (i32.ne (memory.grow (i32.const 16)) (i32.const -1))))
        i64.const 14))"#;
    let (p, _) = load(grow, &Limits { fuel: 5_000_000, memory_bytes: 4 * 1024 * 1024, ..Limits::default() });
    let mut p = p.unwrap();
    let (resp, _) = p.call(1, &json!({})).unwrap();
    assert_eq!(resp, json!({ "grown": true }));
    assert!(p.memory_bytes() <= 4 * 1024 * 1024, "memory is capped at {} bytes", p.memory_bytes());
    // A huge table is refused too.
    let table = r#"(module (memory (export "memory") 1) (table 5000000 funcref)
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 8)
      (func (export "provide") (param i32 i32) (result i64) i64.const 0))"#;
    assert_eq!(load(table, &small()).0.err().unwrap().code, "bad_module");
}

fn module_returning(ret: &str) -> String {
    format!(
        r#"(module (memory (export "memory") 1)
      (data (i32.const 0) "not json at all")
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 512)
      (func (export "provide") (param i32 i32) (result i64) {ret}))"#
    )
}

#[test]
fn oversized_malformed_and_out_of_bounds_outputs_are_rejected() {
    let cases = [
        ("i64.const 15", "bad_output"),                             // not JSON
        ("i64.const 4294967296", "bad_output"),                     // ptr 1, len 0: empty is not JSON
        ("i64.const 0x00000000_ffffffff", "too_large"),             // 4 GiB length
        ("i64.const 0x0001_0000_0000_0010", "bad_output"),          // ptr 65536 len 16: outside memory
        ("i64.const 0x0000_ffff_0000_0100", "bad_output"),          // starts inside, ends outside
        ("i64.const 0x7fffffff_00000010", "bad_output"),            // wild pointer
        ("unreachable", "trap"),                                    // trap
    ];
    for (ret, code) in cases {
        let (p, _) = load(&module_returning(ret), &small());
        let e = p.unwrap().call(1, &json!({})).unwrap_err();
        assert_eq!(e.code, code, "{ret}: {e:?}");
    }
    // A response just over the cap is refused even if it is valid JSON.
    let limits = Limits { response_bytes: 1024, ..small() };
    let big = r#"(module (memory (export "memory") 4)
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 8)
      (func (export "provide") (param i32 i32) (result i64) i64.const 2000))"#;
    assert_eq!(load(big, &limits).0.unwrap().call(1, &json!({})).unwrap_err().code, "too_large");
}

#[test]
fn only_the_four_declared_host_functions_can_be_imported() {
    let import = |module: &str, name: &str, sig: &str| {
        format!(
            r#"(module (import "{module}" "{name}" (func {sig}))
          (memory (export "memory") 1)
          (func (export "abi_version") (result i32) i32.const 1)
          (func (export "alloc") (param i32) (result i32) i32.const 8)
          (func (export "provide") (param i32 i32) (result i64) i64.const 0))"#
        )
    };
    for (module, name, sig) in [
        ("env", "system", "(param i32) (result i32)"),
        ("env", "abort", ""),
        ("wasi_snapshot_preview1", "fd_write", "(param i32 i32 i32 i32) (result i32)"),
        ("wasi_snapshot_preview1", "environ_get", "(param i32 i32) (result i32)"),
        ("wasi_snapshot_preview1", "random_get", "(param i32 i32) (result i32)"),
        ("wasi_snapshot_preview1", "clock_time_get", "(param i32 i64 i32) (result i32)"),
        ("screentra_host_v1", "host_exec", "(param i32 i32) (result i64)"),
        ("screentra_host_v1", "host_read_file", "(param i32 i32) (result i64)"),
        ("screentra_host_v1", "host_random", "(result i64)"),
        ("screentra_host_v1", "host_now_ns", "(result i64)"),
        // right name, wrong signature
        ("screentra_host_v1", "host_fetch", "(param i32) (result i32)"),
    ] {
        let e = load(&import(module, name, sig), &small()).0.err().unwrap_or_else(|| panic!("{module}.{name} linked"));
        assert_eq!(e.code, "bad_module", "{module}.{name}: {e:?}");
    }
    // The declared ones link.
    assert!(load(&import("screentra_host_v1", "host_now", "(result i64)"), &small()).0.is_ok());
}

#[test]
fn bad_abi_missing_exports_and_start_functions_are_refused() {
    let wrong_abi = r#"(module (memory (export "memory") 1)
      (func (export "abi_version") (result i32) i32.const 2)
      (func (export "alloc") (param i32) (result i32) i32.const 8)
      (func (export "provide") (param i32 i32) (result i64) i64.const 0))"#;
    assert_eq!(load(wrong_abi, &small()).0.err().unwrap().code, "bad_module");
    let no_alloc = r#"(module (memory (export "memory") 1)
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "provide") (param i32 i32) (result i64) i64.const 0))"#;
    assert_eq!(load(no_alloc, &small()).0.err().unwrap().code, "bad_module");
    let no_memory = r#"(module (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 8)
      (func (export "provide") (param i32 i32) (result i64) i64.const 0))"#;
    assert_eq!(load(no_memory, &small()).0.err().unwrap().code, "bad_module");
    let start = r#"(module (memory (export "memory") 1)
      (func $s (loop $l (br $l))) (start $s)
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 8)
      (func (export "provide") (param i32 i32) (result i64) i64.const 0))"#;
    assert_eq!(load(start, &small()).0.err().unwrap().code, "bad_module", "start functions would run before fuel accounting");
    assert_eq!(load("(module)", &small()).0.err().unwrap().code, "bad_module");
    let (p, _) = (Provider::load(b"\0asm\x01\0\0\0garbage", &small(), Box::new(Mock { seen: Default::default() })), ());
    assert_eq!(p.err().unwrap().code, "bad_module");
    assert_eq!(Provider::load(&[], &small(), Box::new(Mock { seen: Default::default() })).err().unwrap().code, "bad_module");
}

#[test]
fn runaway_recursion_is_a_stack_overflow_not_a_crash() {
    let src = r#"(module (memory (export "memory") 1)
      (func $r (param i32) (result i32) (call $r (i32.add (local.get 0) (i32.const 1))))
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 8)
      (func (export "provide") (param i32 i32) (result i64) (drop (call $r (i32.const 0))) i64.const 0))"#;
    let e = load(src, &Limits { fuel: 50_000_000, ..small() }).0.unwrap().call(1, &json!({})).unwrap_err();
    assert!(e.code == "stack_overflow" || e.code == "trap", "{e:?}");
}

#[test]
fn host_calls_beyond_the_per_call_limit_get_an_error_not_the_host() {
    let src = r#"(module
      (import "screentra_host_v1" "host_fetch" (func $fetch (param i32 i32) (result i64)))
      (memory (export "memory") 4)
      (data (i32.const 0) "{\"channel\":\"quote\",\"params\":{}}")
      (data (i32.const 64) "{\"done\":true}")
      (global $bump (mut i32) (i32.const 8192))
      (func (export "reset") (global.set $bump (i32.const 8192)))
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param $n i32) (result i32) (local $p i32)
        (local.set $p (global.get $bump)) (global.set $bump (i32.add (local.get $p) (i32.and (i32.add (local.get $n) (i32.const 7)) (i32.const -8)))) (local.get $p))
      (func (export "provide") (param i32 i32) (result i64) (local $i i32)
        (loop $l (drop (call $fetch (i32.const 0) (i32.const 31)))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $l (i32.lt_u (local.get $i) (i32.const 100))))
        i64.const 0x400000000d))"#;
    let (p, seen) = load(src, &Limits { max_fetches: 4, ..Limits::default() });
    let mut p = p.unwrap();
    let (resp, _) = p.call(1, &json!({})).unwrap();
    assert_eq!(resp, json!({ "done": true }));
    assert_eq!(seen.borrow().host.len(), 4, "only max_fetches reached the host");
    // The budget resets on the next call.
    p.call(2, &json!({})).unwrap();
    assert_eq!(seen.borrow().host.len(), 8);
}

#[test]
fn guest_pointers_handed_to_host_functions_are_bounds_checked() {
    for (ptr, len) in [(0x7fff_ffffi32, 16), (65_000, 4096), (-1, 8), (0, -5), (0, 1_000_000)] {
        let src = format!(
            r#"(module (import "screentra_host_v1" "host_fetch" (func $fetch (param i32 i32) (result i64)))
          (memory (export "memory") 1)
          (func (export "abi_version") (result i32) i32.const 1)
          (func (export "alloc") (param i32) (result i32) i32.const 8)
          (func (export "provide") (param i32 i32) (result i64) (call $fetch (i32.const {ptr}) (i32.const {len}))))"#
        );
        let (p, seen) = load(&src, &small());
        let e = p.unwrap().call(1, &json!({})).unwrap_err();
        assert_eq!(e.code, "bad_pointer", "{ptr},{len}: {e:?}");
        assert!(seen.borrow().host.is_empty());
    }
    // A hostile `alloc` that returns a pointer outside memory while the host writes a fetch response.
    let src = r#"(module (import "screentra_host_v1" "host_fetch" (func $fetch (param i32 i32) (result i64)))
      (memory (export "memory") 1)
      (data (i32.const 0) "{\"channel\":\"quote\"}")
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 70000)
      (func (export "provide") (param i32 i32) (result i64) (call $fetch (i32.const 0) (i32.const 19))))"#;
    let e = load(src, &small()).0.unwrap().call(1, &json!({})).unwrap_err();
    assert!(e.code == "bad_pointer" || e.code == "bad_output" || e.code == "trap", "{e:?}");
}

#[test]
fn logs_are_capped_sanitised_and_bounded() {
    let src = r#"(module (import "screentra_host_v1" "host_log" (func $log (param i32 i32 i32)))
      (memory (export "memory") 1)
      (data (i32.const 0) "line1\0aline2\00x")
      (data (i32.const 64) "{}")
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 128)
      (func (export "provide") (param i32 i32) (result i64) (local $i i32)
        (loop $l (call $log (i32.const 3) (i32.const 0) (i32.const 13))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $l (i32.lt_u (local.get $i) (i32.const 1000))))
        i64.const 0x4000000002))"#;
    let (p, seen) = load(src, &Limits { max_logs: 16, ..Limits::default() });
    p.unwrap().call(1, &json!({})).unwrap();
    let seen = seen.borrow();
    assert_eq!(seen.logs.len(), 16);
    assert_eq!(seen.logs[0], ("error".to_string(), "line1 line2 x".to_string()), "control characters become spaces");
}

#[test]
fn oversized_requests_are_refused_before_they_reach_the_guest() {
    let (p, _) = load(GOOD, &Limits::default());
    let big = json!({ "x": "a".repeat(MAX_REQUEST_BYTES) });
    assert_eq!(p.unwrap().call(1, &big).unwrap_err().code, "bad_request");
}

#[test]
fn execution_uses_constant_native_stack_so_a_long_loop_cannot_overflow_it() {
    // Regression: with wasmi's tail-call dispatch in an unoptimised/unlucky build the NATIVE stack grew with
    // every executed instruction (a 200k-fuel loop overflowed 6 MiB).  `portable-dispatch` must stay enabled.
    let src = r#"(module
      (memory (export "memory") 1)
      (func (export "abi_version") (result i32) i32.const 1)
      (func (export "alloc") (param i32) (result i32) i32.const 1024)
      (func (export "provide") (param i32 i32) (result i64) (loop $l (br $l)) i64.const 0))"#;
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || {
            let (p, _) = load(src, &Limits { fuel: 20_000_000, ..Limits::default() });
            p.unwrap().call(1, &json!({})).unwrap_err().code
        })
        .unwrap();
    assert_eq!(handle.join().unwrap(), "out_of_fuel");
}
