//! Phase 5: RTSP cameras as the first-party add-on `screentra.camera` (design: docs/ADDON_REVAMP.md, Phase 5).
//!
//! The host, never the add-on, decides everything security relevant:
//! * a camera is `{scheme, host, port, path, fps, width, clients}`; there is no free-form URL and no userinfo;
//! * the ffmpeg argv is built here from those validated fields (fixed binary, TCP-interleaved RTSP only, no
//!   audio/subtitles/data, MJPEG to stdout); the package cannot add options;
//! * the relay runs as a service-tier instance of the package's `relay` component under the Phase 2c supervisor
//!   (launcher sandbox, cgroup limits) whose only network target is that camera's `host:port` (allow-list);
//! * the camera credential is a host secret (`<data>/addon-secrets/screentra.camera/camera.<id>`, 0600); it is
//!   added to the URL the relay is given and is never part of any API answer, widget prop or audit event;
//! * viewers are per client: a client sees a camera only if its id is listed in `clients` (`camera.view` grant).
use super::service::RELAY_BASE_PORT;
use crate::addon_pkg::service::NetTarget;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

pub const CAMERA_ADDON: &str = "screentra.camera";
pub const RELAY_COMPONENT: &str = "relay";
pub const GRANT_VIEW: &str = "camera.view";
pub const FFMPEG: &str = "/usr/bin/ffmpeg";
pub const MAX_CAMERAS: usize = 32;
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_CREDENTIAL: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraDef {
    #[serde(default = "d_scheme")]
    pub scheme: String,
    pub host: String,
    #[serde(default = "d_port")]
    pub port: u16,
    #[serde(default = "d_path")]
    pub path: String,
    #[serde(default = "d_fps")]
    pub fps: u32,
    #[serde(default = "d_width")]
    pub width: u32,
    /// `tcp` (default, required by the sandboxed relay) or `udp` (host ffmpeg).
    #[serde(default = "d_transport")]
    pub transport: String,
    /// Client ids holding the `camera.view` grant for this camera.
    #[serde(default)]
    pub clients: Vec<String>,
}
fn d_scheme() -> String { "rtsp".into() }
fn d_port() -> u16 { 554 }
fn d_path() -> String { "/".into() }
fn d_fps() -> u32 { 5 }
fn d_width() -> u32 { 960 }
fn d_transport() -> String { "tcp".into() }

pub fn validate_camera_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty() && id.len() <= 40 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !id.starts_with('-');
    if ok { Ok(()) } else { Err("camera id: 1-40 of [a-z0-9-]".into()) }
}

fn host_ok(h: &str) -> bool {
    if h.is_empty() || h.len() > 253 || h.starts_with('-') || h.starts_with('.') {
        return false;
    }
    if h.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    h.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

fn path_ok(p: &str) -> bool {
    p.starts_with('/') && p.len() <= 1024 && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-~=&?%+,;:".contains(&b))
}

pub fn validate_client_id(c: &str) -> bool {
    !c.is_empty() && c.len() <= 128 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl CameraDef {
    pub fn validate(&self) -> Result<(), String> {
        if self.scheme != "rtsp" && self.scheme != "rtsps" {
            return Err("scheme must be rtsp or rtsps".into());
        }
        if !host_ok(&self.host) {
            return Err("host must be a hostname or an IP address".into());
        }
        if self.port == 0 {
            return Err("port must be 1-65535".into());
        }
        if !path_ok(&self.path) {
            return Err("path must start with / and use URL-safe characters only".into());
        }
        if !(1..=30).contains(&self.fps) {
            return Err("fps must be 1-30".into());
        }
        if !(320..=1920).contains(&self.width) || self.width % 2 != 0 {
            return Err("width must be an even number 320-1920".into());
        }
        if self.transport != "tcp" && self.transport != "udp" {
            return Err("transport must be tcp or udp".into());
        }
        if self.clients.len() > 256 || !self.clients.iter().all(|c| validate_client_id(c)) {
            return Err("clients must be client ids".into());
        }
        Ok(())
    }

    /// The camera as the relay's single network target (the per-component allow-list).
    pub fn target(&self, camera_id: &str) -> NetTarget {
        NetTarget { name: "camera".into(), component: format!("{RELAY_COMPONENT}@{camera_id}"), host: self.host.clone(), port: self.port }
    }
}

/// `user:password` (or a bare user); no control characters.
pub fn validate_credential(c: &str) -> Result<(), String> {
    if c.is_empty() || c.len() > MAX_CREDENTIAL || c.chars().any(|ch| ch.is_control()) {
        return Err("credential must be user:password, at most 512 printable characters".into());
    }
    Ok(())
}

fn pct(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

fn userinfo(credential: Option<&str>) -> String {
    match credential {
        Some(c) => match c.split_once(':') {
            Some((u, p)) => format!("{}:{}@", pct(u), pct(p)),
            None => format!("{}@", pct(c)),
        },
        None => String::new(),
    }
}

/// The URL the relay opens inside its network namespace: the camera is reached through the supervisor's loopback
/// listener for target 0, never directly.
pub fn relay_url(def: &CameraDef, credential: Option<&str>) -> String {
    format!("{}://{}127.0.0.1:{}{}", def.scheme, userinfo(credential), RELAY_BASE_PORT, def.path)
}

/// Direct camera URL for host-side UDP playback. Callers must never log the result.
pub fn relay_url_for_host(def: &CameraDef, credential: Option<&str>) -> String {
    let host = if def.host.contains(':') && !def.host.starts_with('[') {
        format!("[{}]", def.host)
    } else {
        def.host.clone()
    };
    format!("{}://{}{}:{}{}", def.scheme, userinfo(credential), host, def.port, def.path)
}

fn transport_flag(def: &CameraDef) -> &'static str {
    if def.transport == "udp" { "udp" } else { "tcp" }
}

/// Host-built ffmpeg argv.  Nothing here comes from the package; every variable part was validated above.
pub fn ffmpeg_argv(def: &CameraDef, credential: Option<&str>) -> Vec<String> {
    ffmpeg_argv_to(def, credential, &relay_url(def, credential))
}

/// Host ffmpeg argv that opens the camera directly (UDP; the sandbox relay is TCP-only).
pub fn ffmpeg_argv_direct(def: &CameraDef, credential: Option<&str>) -> Vec<String> {
    ffmpeg_argv_to(def, credential, &relay_url_for_host(def, credential))
}

fn ffmpeg_argv_to(def: &CameraDef, _credential: Option<&str>, input: &str) -> Vec<String> {
    let mut v: Vec<String> = vec![
        FFMPEG, "-nostdin", "-hide_banner", "-loglevel", "error",
        "-fflags", "nobuffer", "-flags", "low_delay",
        "-rtsp_transport", transport_flag(def),
        "-timeout", "10000000", "-i",
    ].into_iter().map(String::from).collect();
    v.push(input.to_string());
    v.extend(["-an", "-sn", "-dn", "-vf"].into_iter().map(String::from));
    v.push(format!("fps={},scale={}:-2", def.fps, def.width));
    v.extend(["-f", "mjpeg", "-q:v", "6", "pipe:1"].into_iter().map(String::from));
    v
}

/// Splits an MJPEG byte stream (concatenated JPEGs) into frames.
#[derive(Default)]
pub struct MjpegSplitter {
    buf: Vec<u8>,
}

impl MjpegSplitter {
    pub fn push(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(data);
        let mut frames = Vec::new();
        loop {
            let Some(start) = self.buf.windows(2).position(|w| w == [0xFF, 0xD8]) else {
                let keep = self.buf.last() == Some(&0xFF);
                self.buf.clear();
                if keep { self.buf.push(0xFF); }
                break;
            };
            if start > 0 {
                self.buf.drain(..start);
            }
            match self.buf[2..].windows(2).position(|w| w == [0xFF, 0xD9]) {
                Some(end) => {
                    let end = end + 4;
                    frames.push(self.buf[..end].to_vec());
                    self.buf.drain(..end);
                }
                None => {
                    if self.buf.len() > MAX_FRAME_BYTES {
                        self.buf.clear();
                    }
                    break;
                }
            }
        }
        frames
    }
}

/// Latest frame of one camera, shared by all viewers (one ffmpeg per camera, however many screens).
pub struct FrameHub {
    tx: watch::Sender<Option<Arc<Vec<u8>>>>,
    pub frames: AtomicUsize,
    pub viewers: AtomicUsize,
}

impl Default for FrameHub {
    fn default() -> Self {
        FrameHub { tx: watch::channel(None).0, frames: AtomicUsize::new(0), viewers: AtomicUsize::new(0) }
    }
}

impl FrameHub {
    pub fn publish(&self, frame: Vec<u8>) {
        self.frames.fetch_add(1, Ordering::Relaxed);
        self.tx.send_replace(Some(Arc::new(frame)));
    }
    pub fn subscribe(&self) -> watch::Receiver<Option<Arc<Vec<u8>>>> {
        self.tx.subscribe()
    }
    pub fn latest(&self) -> Option<Arc<Vec<u8>>> {
        self.tx.borrow().clone()
    }
}

/// Cameras and their grants (`<data>/addon-camera/cameras.json`, 0600) plus credentials in the secret store
/// directory.  Credentials are write-only through this type: `list` reports only whether one is set.
pub struct CameraRegistry {
    file: PathBuf,
    secrets_dir: PathBuf,
    cams: Mutex<BTreeMap<String, CameraDef>>,
}

pub fn credential_slot(camera_id: &str) -> String {
    format!("camera.{camera_id}")
}

fn write_private(path: &std::path::Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
    f.write_all(data).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

impl CameraRegistry {
    /// `data_dir` is the server data directory; secrets live where `FileSecrets` reads them.
    pub fn open(data_dir: &std::path::Path) -> CameraRegistry {
        let file = data_dir.join("addon-camera").join("cameras.json");
        let cams = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<BTreeMap<String, CameraDef>>(&b).ok()).unwrap_or_default();
        let cams = cams.into_iter().filter(|(id, d)| validate_camera_id(id).is_ok() && d.validate().is_ok()).collect();
        CameraRegistry { file, secrets_dir: data_dir.join("addon-secrets").join(CAMERA_ADDON), cams: Mutex::new(cams) }
    }

    fn save(&self, cams: &BTreeMap<String, CameraDef>) -> Result<(), String> {
        write_private(&self.file, &serde_json::to_vec_pretty(cams).map_err(|e| e.to_string())?)
    }

    pub fn get(&self, id: &str) -> Option<CameraDef> {
        self.cams.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
    }

    /// `credential`: `None` keeps the stored one, `Some("")` removes it, `Some(v)` replaces it.
    pub fn put(&self, id: &str, def: CameraDef, credential: Option<&str>) -> Result<(), String> {
        validate_camera_id(id)?;
        def.validate()?;
        let mut cams = self.cams.lock().unwrap_or_else(|e| e.into_inner());
        if !cams.contains_key(id) && cams.len() >= MAX_CAMERAS {
            return Err("too many cameras".into());
        }
        match credential {
            None => {}
            Some("") => {
                let _ = std::fs::remove_file(self.secrets_dir.join(credential_slot(id)));
            }
            Some(c) => {
                validate_credential(c)?;
                write_private(&self.secrets_dir.join(credential_slot(id)), c.as_bytes())?;
            }
        }
        let mut next = cams.clone();
        next.insert(id.to_string(), def);
        self.save(&next)?;
        *cams = next;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<bool, String> {
        let mut cams = self.cams.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = cams.clone();
        let had = next.remove(id).is_some();
        if had {
            self.save(&next)?;
            *cams = next;
            let _ = std::fs::remove_file(self.secrets_dir.join(credential_slot(id)));
        }
        Ok(had)
    }

    /// Phase 6 migration: a legacy widget URL that cannot become a camera definition is kept for the administrator
    /// (it may hold a credential) in `addon-secrets/screentra.camera/unmigrated/<id>` (0600), never in a layout.
    pub fn park_unmigrated(&self, id: &str, url: &str) -> Result<std::path::PathBuf, String> {
        validate_camera_id(id)?;
        let path = self.secrets_dir.join("unmigrated").join(id);
        write_private(&path, url.as_bytes())?;
        Ok(path)
    }

    pub fn credential(&self, id: &str) -> Option<String> {
        let path = self.secrets_dir.join(credential_slot(id));
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.file_type().is_file() || meta.len() as usize > MAX_CREDENTIAL {
            return None;
        }
        std::fs::read_to_string(path).ok().map(|s| s.trim_end_matches('\n').to_string())
    }

    /// The `camera.view` grant: an explicit per-client list; an admin always may.
    pub fn can_view(&self, id: &str, client_id: Option<&str>, admin: bool) -> bool {
        let Some(def) = self.get(id) else { return false };
        admin || client_id.is_some_and(|c| def.clients.iter().any(|x| x == c))
    }

    /// Admin view: never contains a credential.
    pub fn list(&self) -> Value {
        let cams = self.cams.lock().unwrap_or_else(|e| e.into_inner());
        let items: Vec<Value> = cams.iter().map(|(id, d)| {
            json!({ "id": id, "scheme": d.scheme, "host": d.host, "port": d.port, "path": d.path, "fps": d.fps,
                    "width": d.width, "transport": d.transport, "clients": d.clients, "has_credential": self.secrets_dir.join(credential_slot(id)).is_file() })
        }).collect();
        json!({ "cameras": items })
    }
}

/// Parses a legacy `rtsp-stream` widget URL (`rtsp://user:pass@host:port/path`) into a camera definition and a
/// credential (used by the Phase 6 one-time layout migration).
pub fn parse_legacy_url(url: &str) -> Result<(CameraDef, Option<String>), String> {
    let lower = url.to_ascii_lowercase();
    let (scheme, rest) = if lower.starts_with("rtsps://") { ("rtsps", &url[8..]) } else if lower.starts_with("rtsp://") { ("rtsp", &url[7..]) } else { return Err("not an rtsp:// URL".into()) };
    let (authority, path) = match rest.find('/') { Some(i) => (&rest[..i], &rest[i..]), None => (rest, "/") };
    let (cred, hostport) = match authority.rfind('@') { Some(i) => (Some(&authority[..i]), &authority[i + 1..]), None => (None, authority) };
    let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
        let end = h.find(']').ok_or("bad IPv6 host")?;
        let port = h[end + 1..].strip_prefix(':').map(|p| p.parse::<u16>().map_err(|_| "bad port".to_string())).transpose()?;
        (h[..end].to_string(), port.unwrap_or(554))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|_| "bad port".to_string())?),
            None => (hostport.to_string(), if scheme == "rtsps" { 322 } else { 554 }),
        }
    };
    let decode = |s: &str| -> String {
        let b = s.as_bytes();
        let mut o = Vec::new();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) { o.push(v); i += 3; continue; }
            }
            o.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&o).into_owned()
    };
    let credential = cred.map(|c| match c.split_once(':') { Some((u, p)) => format!("{}:{}", decode(u), decode(p)), None => decode(c) });
    let def = CameraDef { scheme: scheme.into(), host, port, path: path.to_string(), fps: 5, width: 960, transport: "tcp".into(), clients: vec![] };
    def.validate()?;
    Ok((def, credential))
}
