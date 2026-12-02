//! Declarations of service-tier components (Phase 2c): resource requests and the network allow-list.
//!
//! * `service_runtime` — `{"kind": "service_runtime", "services": [{"component": "ingest", "restart": "on_failure",
//!   "memory_mb": 512, "pids": 64, "cpu_percent": 200, "tmp_mb": 64, "nofile": 256, "health_silence_s": 60}]}`.
//!   Every field except `component` is optional.  The numbers are *requests*: the host clamps them to its own
//!   configured maxima.  A service component without a declaration runs with the conservative defaults below.
//! * `network_connect` — `{"kind": "network_connect", "targets": [{"name": "cam1", "component": "ingest",
//!   "host": "192.168.1.20", "port": 554}]}`: the only outbound TCP destinations a component may reach (through
//!   a loopback relay: the component sees `127.0.0.1:<port>` of its own private network namespace and the server
//!   opens the real connection after checking this list).  Hosts are IP literals or lower-case DNS names.
//!
//! Pure parsing; called from `PackageManifest::validate` so a bad declaration cannot be packed or installed.
use super::manifest::Capability;
use super::{PkgError, PkgResult};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::net::IpAddr;

pub const SERVICE_CAPABILITY: &str = "service_runtime";
pub const NETWORK_CAPABILITY: &str = "network_connect";
pub const MAX_TARGETS: usize = 8;
const MAX_SERVICES: usize = 16;

pub const DEFAULT_MEMORY_MB: u64 = 256;
pub const DEFAULT_PIDS: u64 = 64;
pub const DEFAULT_CPU_PERCENT: u64 = 100;
pub const DEFAULT_TMP_MB: u64 = 64;
pub const DEFAULT_NOFILE: u64 = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    Never,
    OnFailure,
    Always,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDecl {
    pub component: String,
    pub restart: Restart,
    pub memory_mb: u64,
    pub pids: u64,
    pub cpu_percent: u64,
    pub tmp_mb: u64,
    pub nofile: u64,
    /// 0 = no output watchdog; otherwise the service is restarted when it writes nothing for this long.
    pub health_silence_s: u64,
}

impl ServiceDecl {
    pub fn defaults_for(component: &str) -> ServiceDecl {
        ServiceDecl {
            component: component.to_string(),
            restart: Restart::OnFailure,
            memory_mb: DEFAULT_MEMORY_MB,
            pids: DEFAULT_PIDS,
            cpu_percent: DEFAULT_CPU_PERCENT,
            tmp_mb: DEFAULT_TMP_MB,
            nofile: DEFAULT_NOFILE,
            health_silence_s: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetTarget {
    pub name: String,
    pub component: String,
    pub host: String,
    pub port: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawService {
    component: String,
    #[serde(default)]
    restart: Option<String>,
    #[serde(default)]
    memory_mb: Option<u64>,
    #[serde(default)]
    pids: Option<u64>,
    #[serde(default)]
    cpu_percent: Option<u64>,
    #[serde(default)]
    tmp_mb: Option<u64>,
    #[serde(default)]
    nofile: Option<u64>,
    #[serde(default)]
    health_silence_s: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTarget {
    name: String,
    component: String,
    host: String,
    port: u64,
}

fn bad(m: impl Into<String>) -> PkgError {
    PkgError::new("invalid_manifest", m)
}

fn name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && n.bytes().next().is_some_and(|b| b.is_ascii_lowercase()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// An IP literal or a lower-case DNS name (labels of `[a-z0-9-]`, no leading/trailing dash, ≤ 253 chars).
pub fn host_ok(h: &str) -> bool {
    if h.parse::<IpAddr>().is_ok() {
        return true;
    }
    !h.is_empty()
        && h.len() <= 253
        && h.split('.').all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
}

pub fn parse_services(capabilities: &[Capability]) -> PkgResult<Vec<ServiceDecl>> {
    let mut out: Vec<ServiceDecl> = Vec::new();
    for capability in capabilities.iter().filter(|c| c.kind == SERVICE_CAPABILITY) {
        let Some(value) = capability.params.get("services") else { continue };
        let raws: Vec<RawService> = serde_json::from_value(value.clone()).map_err(|e| bad(format!("service_runtime is not valid: {e}")))?;
        for raw in raws {
            let fail = |m: &str| bad(format!("service '{}': {m}", raw.component));
            if out.iter().any(|s| s.component == raw.component) {
                return Err(fail("declared twice"));
            }
            let restart = match raw.restart.as_deref() {
                None | Some("on_failure") => Restart::OnFailure,
                Some("always") => Restart::Always,
                Some("never") => Restart::Never,
                Some(_) => return Err(fail("restart must be on_failure, always or never")),
            };
            let in_range = |v: Option<u64>, default: u64, lo: u64, hi: u64, what: &str| -> PkgResult<u64> {
                let v = v.unwrap_or(default);
                if !(lo..=hi).contains(&v) {
                    return Err(fail(&format!("{what} must be {lo}-{hi}")));
                }
                Ok(v)
            };
            out.push(ServiceDecl {
                restart,
                memory_mb: in_range(raw.memory_mb, DEFAULT_MEMORY_MB, 16, 4096, "memory_mb")?,
                pids: in_range(raw.pids, DEFAULT_PIDS, 4, 1024, "pids")?,
                cpu_percent: in_range(raw.cpu_percent, DEFAULT_CPU_PERCENT, 5, 800, "cpu_percent")?,
                tmp_mb: in_range(raw.tmp_mb, DEFAULT_TMP_MB, 1, 1024, "tmp_mb")?,
                nofile: in_range(raw.nofile, DEFAULT_NOFILE, 16, 4096, "nofile")?,
                health_silence_s: in_range(raw.health_silence_s, 0, 0, 3600, "health_silence_s").and_then(|v| if v != 0 && v < 5 { Err(fail("health_silence_s must be 0 or 5-3600")) } else { Ok(v) })?,
                component: raw.component,
            });
            if out.len() > MAX_SERVICES {
                return Err(bad("too many services"));
            }
        }
    }
    Ok(out)
}

pub fn parse_targets(capabilities: &[Capability]) -> PkgResult<Vec<NetTarget>> {
    let mut out: Vec<NetTarget> = Vec::new();
    for capability in capabilities.iter().filter(|c| c.kind == NETWORK_CAPABILITY) {
        let Some(value) = capability.params.get("targets") else { continue };
        let raws: Vec<RawTarget> = serde_json::from_value(value.clone()).map_err(|e| bad(format!("network_connect is not valid: {e}")))?;
        for raw in raws {
            let fail = |m: &str| bad(format!("network target '{}': {m}", raw.name));
            if !name_ok(&raw.name) {
                return Err(bad("network target names are 1-32 chars of [a-z0-9_-], starting with a letter"));
            }
            if !host_ok(&raw.host) {
                return Err(fail("host must be an IP address or a lower-case DNS name"));
            }
            if raw.port == 0 || raw.port > 65535 {
                return Err(fail("port must be 1-65535"));
            }
            out.push(NetTarget { name: raw.name, component: raw.component, host: raw.host, port: raw.port as u16 });
            if out.len() > MAX_TARGETS {
                return Err(bad("too many network targets"));
            }
        }
    }
    let names: BTreeSet<&str> = out.iter().map(|t| t.name.as_str()).collect();
    if names.len() != out.len() {
        return Err(bad("network target names must be unique"));
    }
    Ok(out)
}
