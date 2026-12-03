//! The provider engine: loads one WASM module with `wasmi`, exposes ONLY the four host functions
//! of ABI v1 and runs `provide` under fuel, memory, table, stack and output limits.
//!
//! Provider ABI v1 (module `screentra_host_v1`)
//!
//! exports the provider MUST have:
//!   `memory`                          linear memory
//!   `abi_version() -> i32`            must return 1
//!   `alloc(len: i32) -> i32`          returns a pointer to `len` writable bytes in `memory`
//!   `reset()`                         OPTIONAL; called before every call so a bump allocator can start over
//!   `provide(ptr: i32, len: i32) -> i64`
//!       request JSON is at `ptr..ptr+len`; the return value packs the response JSON location
//!       as `(ptr << 32) | len`
//!
//! imports the provider MAY use (anything else makes the module fail to link):
//!   `host_log(level: i32, ptr: i32, len: i32)`
//!   `host_now() -> i64`                          unix seconds (whole seconds only)
//!   `host_fetch(ptr: i32, len: i32) -> i64`      request `{"channel":"…","params":{…}}`; the response JSON
//!                                                (`{"ok":true,"status":200,"payload":…}` / `{"ok":false,"error":"…"}`)
//!                                                is placed with the provider's own `alloc` and returned packed
//!   `host_publish(ptr: i32, len: i32) -> i64`    request `{"channel":"…","value":…}`; same return convention
//!
//! No WASI, no filesystem, no environment, no sockets, no high-resolution clock, no randomness.

use crate::protocol::{ABI_VERSION, HOST_MODULE};
use serde_json::{json, Value};
use wasmi::{
    Caller, Config, Engine, Error, Extern, Instance, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
    TypedFunc,
};

pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// One host op (`fetch`, `publish`, `log`).  Phase 4: 64 KiB so a fetch batch (≤64 items, each with up to 512-char
/// string parameters) fits; was 8 KiB, which a 64-item 511PA tooltip batch could exceed (`bad_pointer`).
pub const MAX_HOST_REQUEST_BYTES: usize = 64 * 1024;
pub const MAX_LOG_BYTES: usize = 512;
pub const MAX_MODULE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Limits {
    pub memory_bytes: usize,
    pub fuel: u64,
    pub max_fetches: u32,
    pub max_publishes: u32,
    pub max_logs: u32,
    pub response_bytes: usize,
    /// Cap for one host answer (fetch/publish result) written into guest memory.
    pub answer_bytes: usize,
    pub stack_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            memory_bytes: 16 * 1024 * 1024,
            fuel: 20_000_000,
            max_fetches: 4,
            max_publishes: 4,
            max_logs: 16,
            response_bytes: 256 * 1024,
            answer_bytes: 256 * 1024,
            stack_bytes: 256 * 1024,
        }
    }
}

/// What the engine needs from the outside world.  The binary implements it over stdio; tests mock it.
pub trait Bridge {
    /// Synchronous request to the server (`fetch` / `publish`); returns the server's JSON answer.
    fn host(&mut self, call: u64, op: &str, request: Value) -> Value;
    fn log(&mut self, level: &str, msg: &str);
    fn now(&self) -> i64;
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderError {
    pub code: &'static str,
    pub message: String,
}

impl ProviderError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        ProviderError { code, message: message.into() }
    }
}

struct Host {
    limits: StoreLimits,
    bridge: Box<dyn Bridge>,
    call: u64,
    fetches_left: u32,
    publishes_left: u32,
    logs_left: u32,
    max_response: usize,
}

pub struct Provider {
    store: Store<Host>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    reset: Option<TypedFunc<(), ()>>,
    provide: TypedFunc<(i32, i32), i64>,
    limits: Limits,
}

fn host_trap(code: &'static str, message: &str) -> Error {
    Error::new(format!("{code}: {message}"))
}

fn guest_memory(caller: &Caller<'_, Host>) -> Result<Memory, Error> {
    match caller.get_export("memory") {
        Some(Extern::Memory(m)) => Ok(m),
        _ => Err(host_trap("bad_module", "no memory export")),
    }
}

fn read_guest(caller: &Caller<'_, Host>, ptr: i32, len: i32, max: usize) -> Result<Vec<u8>, Error> {
    if ptr < 0 || len < 0 || len as usize > max {
        return Err(host_trap("bad_pointer", "pointer or length out of range"));
    }
    let memory = guest_memory(caller)?;
    let data = memory.data(caller);
    let (start, end) = (ptr as usize, ptr as usize + len as usize);
    data.get(start..end).map(|s| s.to_vec()).ok_or_else(|| host_trap("bad_pointer", "pointer outside linear memory"))
}

/// Copy `bytes` into guest memory through the provider's own `alloc`; returns the packed location.
fn put_guest(caller: &mut Caller<'_, Host>, bytes: &[u8]) -> Result<i64, Error> {
    let alloc = match caller.get_export("alloc") {
        Some(Extern::Func(f)) => f.typed::<i32, i32>(&*caller).map_err(|_| host_trap("bad_module", "alloc has the wrong signature"))?,
        _ => return Err(host_trap("bad_module", "no alloc export")),
    };
    let ptr = alloc.call(&mut *caller, bytes.len() as i32)?;
    let memory = guest_memory(caller)?;
    if ptr < 0 {
        return Err(host_trap("bad_pointer", "alloc returned a negative pointer"));
    }
    memory
        .write(&mut *caller, ptr as usize, bytes)
        .map_err(|_| host_trap("bad_pointer", "alloc returned a pointer outside linear memory"))?;
    Ok(((ptr as u32 as i64) << 32) | (bytes.len() as u32 as i64))
}

fn host_request(caller: &mut Caller<'_, Host>, op: &str, ptr: i32, len: i32) -> Result<i64, Error> {
    let bytes = read_guest(caller, ptr, len, MAX_HOST_REQUEST_BYTES)?;
    let (left, call) = {
        let d = caller.data_mut();
        let slot = if op == "fetch" { &mut d.fetches_left } else { &mut d.publishes_left };
        let before = *slot;
        *slot = slot.saturating_sub(1);
        (before, d.call)
    };
    let response = if left == 0 {
        json!({ "ok": false, "error": "too_many_calls" })
    } else {
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(request) if request.is_object() => {
                let mut answer = caller.data_mut().bridge.host(call, op, request);
                if !answer.is_object() {
                    answer = json!({ "ok": false, "error": "bad_response" });
                }
                answer
            }
            _ => json!({ "ok": false, "error": "bad_request" }),
        }
    };
    let encoded = serde_json::to_vec(&response).unwrap_or_default();
    if encoded.len() > caller.data().max_response {
        return put_guest(caller, br#"{"ok":false,"error":"too_large"}"#);
    }
    put_guest(caller, &encoded)
}

impl Provider {
    pub fn load(bytes: &[u8], limits: &Limits, bridge: Box<dyn Bridge>) -> Result<Provider, ProviderError> {
        if bytes.is_empty() || bytes.len() > MAX_MODULE_BYTES {
            return Err(ProviderError::new("bad_module", "module is empty or too large"));
        }
        let mut config = Config::default();
        config.consume_fuel(true);
        config.allow_start_fn(false);
        config.wasm_multi_memory(false);
        config.set_max_recursion_depth(512);
        config.set_max_stack_height(limits.stack_bytes.max(64 * 1024));
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes).map_err(|e| ProviderError::new("bad_module", format!("module rejected: {e}")))?;
        let host = Host {
            limits: StoreLimitsBuilder::new()
                .memory_size(limits.memory_bytes)
                .table_elements(10_000)
                .instances(1)
                .memories(1)
                .tables(2)
                .trap_on_grow_failure(false)
                .build(),
            bridge,
            call: 0,
            fetches_left: 0,
            publishes_left: 0,
            logs_left: 0,
            max_response: limits.answer_bytes,
        };
        let mut store = Store::new(&engine, host);
        store.limiter(|h| &mut h.limits);
        store.set_fuel(limits.fuel).map_err(|e| ProviderError::new("internal", e.to_string()))?;

        let mut linker = <Linker<Host>>::new(&engine);
        fn link<E: std::fmt::Display>(r: Result<&mut Linker<Host>, E>) -> Result<(), ProviderError> {
            r.map(|_| ()).map_err(|e| ProviderError::new("internal", e.to_string()))
        }
        link(linker.func_wrap(HOST_MODULE, "host_log", |mut caller: Caller<'_, Host>, level: i32, ptr: i32, len: i32| -> Result<(), Error> {
            let bytes = read_guest(&caller, ptr, len, MAX_LOG_BYTES)?;
            let d = caller.data_mut();
            if d.logs_left > 0 {
                d.logs_left -= 1;
                let level = match level {
                    0 => "debug",
                    2 => "warn",
                    3 => "error",
                    _ => "info",
                };
                let text: String = String::from_utf8_lossy(&bytes).chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
                d.bridge.log(level, &text);
            }
            Ok(())
        }))?;
        link(linker.func_wrap(HOST_MODULE, "host_now", |caller: Caller<'_, Host>| -> i64 { caller.data().bridge.now() }))?;
        link(linker.func_wrap(HOST_MODULE, "host_fetch", |mut caller: Caller<'_, Host>, ptr: i32, len: i32| -> Result<i64, Error> {
            host_request(&mut caller, "fetch", ptr, len)
        }))?;
        link(linker.func_wrap(HOST_MODULE, "host_publish", |mut caller: Caller<'_, Host>, ptr: i32, len: i32| -> Result<i64, Error> {
            host_request(&mut caller, "publish", ptr, len)
        }))?;

        // Anything the module imports that is not one of the four functions above fails here.
        let instance: Instance = linker
            .instantiate_and_start(&mut store, &module)
            .map_err(|e| ProviderError::new("bad_module", format!("instantiation failed: {e}")))?;
        let memory = instance.get_memory(&store, "memory").ok_or_else(|| ProviderError::new("bad_module", "module exports no `memory`"))?;
        let version = instance
            .get_typed_func::<(), i32>(&store, "abi_version")
            .map_err(|_| ProviderError::new("bad_module", "module exports no `abi_version() -> i32`"))?
            .call(&mut store, ())
            .map_err(|e| ProviderError::new("bad_module", format!("abi_version failed: {e}")))?;
        if version != ABI_VERSION {
            return Err(ProviderError::new("bad_module", format!("unsupported provider ABI {version}")));
        }
        let alloc = instance
            .get_typed_func::<i32, i32>(&store, "alloc")
            .map_err(|_| ProviderError::new("bad_module", "module exports no `alloc(i32) -> i32`"))?;
        let provide = instance
            .get_typed_func::<(i32, i32), i64>(&store, "provide")
            .map_err(|_| ProviderError::new("bad_module", "module exports no `provide(i32, i32) -> i64`"))?;
        let reset = instance.get_typed_func::<(), ()>(&store, "reset").ok();
        Ok(Provider { store, memory, alloc, reset, provide, limits: limits.clone() })
    }

    /// One `provide` call.  Returns the parsed response JSON and the fuel consumed.
    pub fn call(&mut self, id: u64, request: &Value) -> Result<(Value, u64), ProviderError> {
        let encoded = serde_json::to_vec(request).map_err(|_| ProviderError::new("bad_request", "request is not serializable"))?;
        if encoded.len() > MAX_REQUEST_BYTES {
            return Err(ProviderError::new("bad_request", "request too large"));
        }
        {
            let d = self.store.data_mut();
            d.call = id;
            d.fetches_left = self.limits.max_fetches;
            d.publishes_left = self.limits.max_publishes;
            d.logs_left = self.limits.max_logs;
        }
        self.store.set_fuel(self.limits.fuel).map_err(|e| ProviderError::new("internal", e.to_string()))?;
        let result = self.run(&encoded);
        let used = self.limits.fuel.saturating_sub(self.store.get_fuel().unwrap_or(0));
        result.map(|v| (v, used))
    }

    fn run(&mut self, encoded: &[u8]) -> Result<Value, ProviderError> {
        if let Some(reset) = &self.reset {
            reset.call(&mut self.store, ()).map_err(classify)?;
        }
        let ptr = self.alloc.call(&mut self.store, encoded.len() as i32).map_err(classify)?;
        if ptr < 0 || self.memory.write(&mut self.store, ptr as usize, encoded).is_err() {
            return Err(ProviderError::new("bad_output", "alloc returned an unusable pointer"));
        }
        let packed = self.provide.call(&mut self.store, (ptr, encoded.len() as i32)).map_err(classify)? as u64;
        let (out_ptr, out_len) = ((packed >> 32) as usize, (packed & 0xffff_ffff) as usize);
        if out_len > self.limits.response_bytes {
            return Err(ProviderError::new("too_large", "response exceeds the output cap"));
        }
        let data = self.memory.data(&self.store);
        let slice = out_ptr
            .checked_add(out_len)
            .and_then(|end| data.get(out_ptr..end))
            .ok_or_else(|| ProviderError::new("bad_output", "response points outside linear memory"))?;
        let value: Value = serde_json::from_slice(slice).map_err(|_| ProviderError::new("bad_output", "response is not valid JSON"))?;
        Ok(value)
    }
}

/// Map a wasmi error to a stable code (no guest-controlled text beyond a bounded message).
fn classify(error: Error) -> ProviderError {
    let text = error.to_string();
    let lowered = text.to_ascii_lowercase();
    let code = if lowered.contains("fuel") {
        "out_of_fuel"
    } else if let Some(code) = ["bad_pointer", "bad_module"].into_iter().find(|c| text.contains(c)) {
        code
    } else if lowered.contains("stack") || lowered.contains("recursion") {
        "stack_overflow"
    } else {
        "trap"
    };
    let mut message: String = text.chars().filter(|c| !c.is_control()).take(200).collect();
    if message.is_empty() {
        message = "execution failed".into();
    }
    ProviderError::new(code, message)
}

impl Provider {
    /// Current linear-memory size (it only grows, so after a call this is the peak); reported per call.
    pub fn memory_bytes(&self) -> usize {
        self.memory.data(&self.store).len()
    }
}

#[cfg(test)]
mod tests;
