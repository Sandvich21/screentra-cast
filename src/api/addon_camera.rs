//! Phase 5: HTTP surface of the camera add-on (`screentra.camera`).
//!
//! * `GET/PUT/DELETE /api/addons/_v2/_cameras[/{camera}]` — admin only; definitions and per-client `camera.view`
//!   grants; the credential is write-only (`credential` in a PUT; never in an answer).  Every change is audited
//!   (`addon.camera.update` / `addon.camera.delete`, with grant changes spelled out, never the credential).
//! * `GET /api/addons/{addon}/media/{camera}` — the constrained media channel for widget frames: multipart MJPEG
//!   (or one JPEG with `?snapshot=1`) from the camera's supervised relay.  Allowed for a signed-in administrator
//!   or for a player (`client_id` + `player_capability`) whose client holds the camera's `camera.view` grant.
//!   Needs `SCREENTRA_CAST_ADDON_SERVICES`, the add-on active and its `services` approval.  Opens and denials are
//!   audited (`addon.camera.stream`).  At most `MAX_VIEWERS` concurrent streams; unwatched relays stop after
//!   `IDLE_STOP`.
use super::*;
use crate::addon_pkg::AuditEvent;
use crate::addon_runtime::camera::{self, CameraDef, CameraRegistry, FrameHub, CAMERA_ADDON, RELAY_COMPONENT};
use crate::addon_runtime::service::Instance;
use std::sync::atomic::Ordering;

const MAX_VIEWERS: usize = 8;
const IDLE_STOP: std::time::Duration = std::time::Duration::from_secs(60);

static REGISTRY: OnceLock<CameraRegistry> = OnceLock::new();
static VIEWERS: OnceLock<Arc<Semaphore>> = OnceLock::new();

pub(crate) fn registry() -> &'static CameraRegistry {
    REGISTRY.get_or_init(|| CameraRegistry::open(&crate::addons::data_dir()))
}

fn viewers() -> Arc<Semaphore> {
    VIEWERS.get_or_init(|| Arc::new(Semaphore::new(MAX_VIEWERS))).clone()
}

// ------------------------------------------------------------------ media tickets
//
// A widget frame never sees the player capability or the camera credential.  The host page (which holds the
// capability) asks `.../media/{camera}/ticket`; the answer is a URL with a ticket bound to one camera and one
// client, valid TICKET_TTL, signed with a per-process random key (so a restart invalidates every ticket).
const TICKET_TTL_S: u64 = 300;
static TICKET_KEY: OnceLock<[u8; 32]> = OnceLock::new();

fn ticket_key() -> &'static [u8; 32] {
    TICKET_KEY.get_or_init(|| {
        let mut k = [0u8; 32];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut k);
        k
    })
}

fn ticket_mac(exp: u64, camera_id: &str, client: &str) -> hmac::Hmac<sha2::Sha256> {
    use hmac::Mac;
    let mut m = <hmac::Hmac<sha2::Sha256> as Mac>::new_from_slice(ticket_key()).expect("hmac key");
    m.update(format!("screentra.camera.media.v1|{exp}|{camera_id}|{client}").as_bytes());
    m
}

fn now_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub(crate) fn issue_ticket(camera_id: &str, client: &str, now: u64) -> String {
    use hmac::Mac;
    let exp = now + TICKET_TTL_S;
    let sig = ticket_mac(exp, camera_id, client).finalize().into_bytes();
    let hex: String = sig.iter().map(|b| format!("{b:02x}")).collect();
    format!("{exp}.{client}.{hex}")
}

/// The client a ticket was issued to, if it is valid for `camera_id` at `now`.
pub(crate) fn verify_ticket(ticket: &str, camera_id: &str, now: u64) -> Option<String> {
    use hmac::Mac;
    if ticket.len() > 256 {
        return None;
    }
    let mut parts = ticket.splitn(3, '.');
    let exp: u64 = parts.next()?.parse().ok()?;
    let client = parts.next()?;
    let hex = parts.next()?;
    if exp < now || exp > now + TICKET_TTL_S || !camera::validate_client_id(client) || hex.len() != 64 {
        return None;
    }
    let sig: Vec<u8> = (0..32).map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()).collect::<Option<_>>()?;
    ticket_mac(exp, camera_id, client).verify_slice(&sig).ok()?;
    Some(client.to_string())
}

fn require_admin(principal: &crate::middleware::AuthenticatedPrincipal) -> Result<(), (StatusCode, String)> {
    if principal.role == "admin" { Ok(()) } else { Err((StatusCode::FORBIDDEN, "administrator role required".into())) }
}

pub(super) async fn cameras_list_v2(
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_admin(&principal)?;
    Ok(AxumJson(registry().list()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CameraPut {
    #[serde(flatten)]
    camera: CameraDef,
    #[serde(default)]
    credential: Option<String>,
}

pub(super) async fn camera_put_v2(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(camera_id): Path<String>,
    AxumJson(body): AxumJson<serde_json::Value>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_admin(&principal)?;
    // `flatten` and `deny_unknown_fields` do not combine in serde; check the keys by hand.
    const KEYS: [&str; 9] = ["scheme", "host", "port", "path", "fps", "width", "transport", "clients", "credential"];
    if let Some(obj) = body.as_object() {
        if let Some(k) = obj.keys().find(|k| !KEYS.contains(&k.as_str())) {
            return Err((StatusCode::BAD_REQUEST, format!("unknown field {k}")));
        }
    }
    let put: CameraPut = serde_json::from_value(body).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let before = registry().get(&camera_id);
    let reg = registry();
    let id = camera_id.clone();
    let def = put.camera.clone();
    let cred = put.credential.clone();
    tokio::task::spawn_blocking(move || reg.put(&id, def, cred.as_deref()))
        .await
        .map_err(|_| internal_server_error())?
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let old_clients: Vec<String> = before.as_ref().map(|b| b.clients.clone()).unwrap_or_default();
    let granted: Vec<&String> = put.camera.clients.iter().filter(|c| !old_clients.contains(c)).collect();
    let revoked: Vec<&String> = old_clients.iter().filter(|c| !put.camera.clients.contains(c)).collect();
    let detail = format!(
        "{} {}://{}:{}{}; camera.view granted {:?} revoked {:?}; credential {}",
        if before.is_some() { "updated" } else { "created" },
        put.camera.scheme, put.camera.host, put.camera.port, put.camera.path, granted, revoked,
        match put.credential.as_deref() { None => "unchanged", Some("") => "removed", Some(_) => "set" }
    );
    crate::addon_pkg_host::record_events(&state, &principal.username, &[AuditEvent::success("addon.camera.update", &format!("{CAMERA_ADDON}/{camera_id}"), detail)]).await;
    // A changed definition or credential must not keep the old relay running.
    stop_relay(&camera_id).await;
    Ok(AxumJson(registry().list()))
}

pub(super) async fn camera_delete_v2(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(camera_id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_admin(&principal)?;
    let reg = registry();
    let id = camera_id.clone();
    let had = tokio::task::spawn_blocking(move || reg.delete(&id)).await.map_err(|_| internal_server_error())?.map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if !had {
        return Err((StatusCode::NOT_FOUND, "no such camera".into()));
    }
    stop_relay(&camera_id).await;
    crate::addon_pkg_host::record_events(&state, &principal.username, &[AuditEvent::success("addon.camera.delete", &format!("{CAMERA_ADDON}/{camera_id}"), "deleted with its credential and grants".into())]).await;
    Ok(AxumJson(registry().list()))
}

async fn stop_relay(camera_id: &str) {
    if let Some(sup) = crate::addon_runtime::http::global().and_then(|rt| rt.services()) {
        let wanted = format!("{RELAY_COMPONENT}@{camera_id}");
        for k in sup.keys().into_iter().filter(|k| k.addon_id == CAMERA_ADDON && k.component == wanted) {
            sup.stop_key(&k).await;
        }
    }
    udp_hubs().lock().unwrap_or_else(|e| e.into_inner()).remove(camera_id);
}

#[derive(Deserialize)]
pub(super) struct MediaQuery {
    client_id: Option<String>,
    player_capability: Option<String>,
    snapshot: Option<String>,
    ticket: Option<String>,
}

async fn deny(state: &RuntimeState, who: &str, camera_id: &str, code: StatusCode, why: &str) -> (StatusCode, String) {
    crate::addon_pkg_host::record_events(state, who, &[AuditEvent::failure("addon.camera.stream", &format!("{CAMERA_ADDON}/{camera_id}"), why.to_string())]).await;
    (code, why.to_string())
}

static UDP_HUBS: OnceLock<Mutex<std::collections::HashMap<String, Arc<FrameHub>>>> = OnceLock::new();

fn udp_hubs() -> &'static Mutex<std::collections::HashMap<String, Arc<FrameHub>>> {
    UDP_HUBS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn require_camera_addon() -> Result<(), (StatusCode, String)> {
    let rt = crate::addon_runtime::http::global().ok_or((StatusCode::SERVICE_UNAVAILABLE, "add-on runtime off".to_string()))?;
    rt.loader().load_active(CAMERA_ADDON, chrono::Utc::now()).map_err(|_| (StatusCode::NOT_FOUND, "camera add-on not active".to_string()))?;
    Ok(())
}

/// UDP cannot traverse the sandboxed TCP relay, so the host runs ffmpeg and
/// publishes MJPEG frames. The camera add-on must still be active.
fn udp_relay_hub(camera_id: &str, def: &CameraDef) -> Result<Arc<FrameHub>, (StatusCode, String)> {
    require_camera_addon()?;
    let mut hubs = udp_hubs().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hub) = hubs.get(camera_id) {
        return Ok(hub.clone());
    }
    let hub = Arc::new(FrameHub::default());
    hubs.insert(camera_id.to_string(), hub.clone());
    drop(hubs);
    let camera_id = camera_id.to_string();
    let def = def.clone();
    let watch_hub = hub.clone();
    tokio::spawn(async move {
        let mut backoff = 1u64;
        loop {
            if watch_hub.viewers.load(Ordering::Relaxed) == 0 && watch_hub.frames.load(Ordering::Relaxed) > 0 {
                tokio::time::sleep(IDLE_STOP).await;
                if watch_hub.viewers.load(Ordering::Relaxed) == 0 {
                    udp_hubs().lock().unwrap_or_else(|e| e.into_inner()).remove(&camera_id);
                    return;
                }
            }
            let credential = registry().credential(&camera_id);
            let argv = camera::ffmpeg_argv_direct(&def, credential.as_deref());
            let mut child = match tokio::process::Command::new(&argv[0])
                .args(&argv[1..])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
            {
                Ok(child) => child,
                Err(_) => {
                    tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(30);
                    continue;
                }
            };
            let Some(mut stdout) = child.stdout.take() else { break };
            let mut splitter = camera::MjpegSplitter::default();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match tokio::io::AsyncReadExt::read(&mut stdout, &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        for frame in splitter.push(&buf[..n]) {
                            watch_hub.publish(frame);
                            backoff = 1;
                        }
                    }
                }
            }
            let _ = child.kill().await;
            tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(30);
        }
    });
    Ok(hub)
}

/// Starts (or reuses) the relay of `camera_id` and returns its frame hub.
fn relay_hub(camera_id: &str, def: &CameraDef) -> Result<Arc<FrameHub>, (StatusCode, String)> {
    if def.transport == "udp" {
        return udp_relay_hub(camera_id, def);
    }
    let rt = crate::addon_runtime::http::global().ok_or((StatusCode::SERVICE_UNAVAILABLE, "add-on runtime off".to_string()))?;
    let sup = rt.services().ok_or((StatusCode::SERVICE_UNAVAILABLE, "add-on services are off".to_string()))?;
    let addon = rt.loader().load_active(CAMERA_ADDON, chrono::Utc::now()).map_err(|_| (StatusCode::NOT_FOUND, "camera add-on not active".to_string()))?;
    let credential = registry().credential(camera_id);
    let hub = Arc::new(FrameHub::default());
    let inst = Instance { name: camera_id.to_string(), argv: camera::ffmpeg_argv(def, credential.as_deref()), targets: vec![def.target(camera_id)], sink: Some(hub.clone()) };
    let key = sup.ensure_instance(&addon, RELAY_COMPONENT, inst).map_err(|e| (StatusCode::FORBIDDEN, e))?;
    let hub = sup.hub(&key).ok_or((StatusCode::SERVICE_UNAVAILABLE, "relay not running".to_string()))?;
    // idle stop: once nobody watched for IDLE_STOP
    let watch_hub = hub.clone();
    let sup2 = sup.clone();
    if watch_hub.viewers.load(Ordering::Relaxed) == 0 && watch_hub.frames.load(Ordering::Relaxed) == 0 {
        tokio::spawn(async move {
            let mut idle_for = std::time::Duration::ZERO;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                if sup2.hub(&key).is_none_or(|h| !Arc::ptr_eq(&h, &watch_hub)) {
                    return;
                }
                if watch_hub.viewers.load(Ordering::Relaxed) == 0 {
                    idle_for += std::time::Duration::from_secs(5);
                    if idle_for >= IDLE_STOP {
                        sup2.stop_key(&key).await;
                        return;
                    }
                } else {
                    idle_for = std::time::Duration::ZERO;
                }
            }
        });
    }
    Ok(hub)
}

/// Holds the viewer slot (`_permit`) for as long as the stream lives.
struct ViewerGuard {
    hub: Arc<FrameHub>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}
impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.hub.viewers.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) async fn media_handler(
    State(state): State<RuntimeState>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Path((addon_id, camera_id)): Path<(String, String)>,
    Query(q): Query<MediaQuery>,
) -> Result<Response, (StatusCode, String)> {
    if addon_id != CAMERA_ADDON || camera::validate_camera_id(&camera_id).is_err() {
        return Err((StatusCode::NOT_FOUND, "not found".into()));
    }
    // who is asking
    let header_cap = headers.get("X-SCREENTRA-PLAYER-CAPABILITY").and_then(|v| v.to_str().ok()).map(str::to_string);
    let cap = q.player_capability.clone().or(header_cap);
    if let Some(t) = q.ticket.as_deref() {
        return match verify_ticket(t, &camera_id, now_s()) {
            Some(c) => serve(&state, &camera_id, format!("client:{c}"), false, Some(c), q.snapshot.is_some()).await,
            None => Err(deny(&state, "ticket", &camera_id, StatusCode::UNAUTHORIZED, "invalid or expired media ticket").await),
        };
    }
    let (who, admin, client) = match (q.client_id.as_deref(), cap.as_deref()) {
        (Some(c), Some(cap)) if camera::validate_client_id(c) => match auth.player_capability_display_index(cap, c) {
            Some(i) if auth.verify_player_capability(cap, c, Some(i)) => (format!("client:{c}"), false, Some(c.to_string())),
            _ => return Err(deny(&state, &format!("client:{c}"), &camera_id, StatusCode::UNAUTHORIZED, "invalid player capability").await),
        },
        _ => match crate::auth::extract_token(&headers) {
            Some(t) => match auth.token_payload(&t).await {
                Some(p) if p.get("role").and_then(|r| r.as_str()) == Some("admin") => (p.get("sub").and_then(|s| s.as_str()).unwrap_or("admin").to_string(), true, None),
                Some(_) => return Err(deny(&state, "user", &camera_id, StatusCode::FORBIDDEN, "administrator role required").await),
                None => return Err((StatusCode::UNAUTHORIZED, "camera stream authorization required".into())),
            },
            None => return Err((StatusCode::UNAUTHORIZED, "camera stream authorization required".into())),
        },
    };
    serve(&state, &camera_id, who, admin, client, q.snapshot.is_some()).await
}

/// `GET /api/addons/{addon}/media/{camera}/ticket?client_id=` with the player capability (header or query): a
/// media URL for the widget frame.  Same grant check as the stream itself.
pub(super) async fn media_ticket_handler(
    State(state): State<RuntimeState>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Path((addon_id, camera_id)): Path<(String, String)>,
    Query(q): Query<MediaQuery>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    if addon_id != CAMERA_ADDON || camera::validate_camera_id(&camera_id).is_err() {
        return Err((StatusCode::NOT_FOUND, "not found".into()));
    }
    let header_cap = headers.get("X-SCREENTRA-PLAYER-CAPABILITY").and_then(|v| v.to_str().ok()).map(str::to_string);
    let cap = q.player_capability.clone().or(header_cap);
    let client = match (q.client_id.as_deref(), cap.as_deref()) {
        (Some(c), Some(cap)) if camera::validate_client_id(c) => match auth.player_capability_display_index(cap, c) {
            Some(i) if auth.verify_player_capability(cap, c, Some(i)) => c.to_string(),
            _ => return Err(deny(&state, &format!("client:{c}"), &camera_id, StatusCode::UNAUTHORIZED, "invalid player capability").await),
        },
        _ => return Err((StatusCode::UNAUTHORIZED, "player capability required".into())),
    };
    if registry().get(&camera_id).is_none() {
        return Err((StatusCode::NOT_FOUND, "no such camera".into()));
    }
    if !registry().can_view(&camera_id, Some(&client), false)
        && !crate::camera_rtsp::client_may_view_widget_camera(&state.client_repository(), &client, &camera_id).await
    {
        return Err(deny(&state, &format!("client:{client}"), &camera_id, StatusCode::FORBIDDEN, "camera.view not granted to this client").await);
    }
    let t = issue_ticket(&camera_id, &client, now_s());
    Ok(AxumJson(serde_json::json!({
        "url": format!("/api/addons/{CAMERA_ADDON}/media/{camera_id}?ticket={t}"),
        "snapshot_url": format!("/api/addons/{CAMERA_ADDON}/media/{camera_id}?ticket={t}&snapshot=1"),
        "expires_in": TICKET_TTL_S,
    })))
}

async fn serve(state: &RuntimeState, camera_id: &str, who: String, admin: bool, client: Option<String>, snapshot: bool) -> Result<Response, (StatusCode, String)> {
    let state = state.clone();
    let camera_id = camera_id.to_string();
    let Some(def) = registry().get(&camera_id) else { return Err((StatusCode::NOT_FOUND, "no such camera".into())) };
    let widget_grant = match client.as_deref() {
        Some(c) => crate::camera_rtsp::client_may_view_widget_camera(&state.client_repository(), c, &camera_id).await,
        None => false,
    };
    if !registry().can_view(&camera_id, client.as_deref(), admin) && !widget_grant {
        return Err(deny(&state, &who, &camera_id, StatusCode::FORBIDDEN, "camera.view not granted to this client").await);
    }
    let permit = viewers().try_acquire_owned().map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "camera stream capacity exhausted".to_string()))?;
    let hub = match relay_hub(&camera_id, &def) {
        Ok(h) => h,
        Err((code, why)) => return Err(deny(&state, &who, &camera_id, code, &why).await),
    };
    hub.viewers.fetch_add(1, Ordering::Relaxed);
    let guard = ViewerGuard { hub: hub.clone(), _permit: permit };
    let mut rx = hub.subscribe();
    crate::addon_pkg_host::record_events(&state, &who, &[AuditEvent::success("addon.camera.stream", &format!("{CAMERA_ADDON}/{camera_id}"), if snapshot { "snapshot".into() } else { "stream opened".into() })]).await;
    if snapshot {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                if let Some(f) = rx.borrow_and_update().clone() { return Some(f); }
                if rx.changed().await.is_err() { return None; }
            }
        }).await.ok().flatten();
        drop(guard);
        let f = frame.ok_or((StatusCode::GATEWAY_TIMEOUT, "no frame from the camera".to_string()))?;
        return Response::builder()
            .header("Content-Type", "image/jpeg")
            .header("Cache-Control", "no-store")
            .header("X-Content-Type-Options", "nosniff")
            .body(Body::from(f.as_ref().clone()))
            .map_err(|_| internal_server_error());
    }
    Ok(mjpeg_response(rx, guard))
}

fn mjpeg_response(rx: tokio::sync::watch::Receiver<Option<Arc<Vec<u8>>>>, guard: ViewerGuard) -> Response {
    let stream = futures_util::stream::unfold((rx, guard), |(mut rx, guard)| async move {
        if rx.changed().await.is_err() {
            return None;
        }
        let frame = rx.borrow_and_update().clone()?;
        let mut part = format!("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", frame.len()).into_bytes();
        part.extend_from_slice(&frame);
        part.extend_from_slice(b"\r\n");
        Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(part)), (rx, guard)))
    });
    Response::builder()
        .header("Content-Type", "multipart/x-mixed-replace; boundary=frame")
        .header("Cache-Control", "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

// ------------------------------------------------------------------ Phase 6: one-time layout migration

/// Camera id for a legacy `rtsp-stream` widget: stable per layout + widget (length-prefixed, so no two pairs share
/// an input).
pub(crate) fn legacy_camera_id(layout_id: &str, widget_id: &str) -> String {
    use sha2::Digest;
    let h = sha2::Sha256::digest(format!("{}:{layout_id}|{widget_id}", layout_id.len()).as_bytes());
    let hex: String = h.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("legacy-{hex}")
}

/// A camera widget from before Phase 6: the v1 `rtsp-stream` type or any camera widget holding a `stream_url`.
fn is_legacy_camera(w: &crate::models::Widget) -> bool {
    w.widget_type == WidgetType::Camera
        && (w.props.get("_addon_type").and_then(serde_json::Value::as_str) == Some("rtsp-stream") || w.props.get("stream_url").is_some())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct LegacyCameraReport {
    pub layouts: usize,
    pub migrated: usize,
    pub refused: usize,
}

/// Converts the legacy camera widgets of one layout in place.  A parseable URL becomes camera `legacy-<hash>`
/// (definition + credential secret; `camera.view` granted to `clients`, the clients the layout is assigned to) and
/// the widget gets `props.addon_camera`.  Anything else is refused with `props.addon_camera_error` (shown by the
/// player and the editor) and the URL is parked for the administrator.  `stream_url` never stays in the layout.
pub(crate) fn convert_layout(layout: &mut Layout, clients: &[String], reg: &CameraRegistry) -> LegacyCameraReport {
    let mut report = LegacyCameraReport::default();
    let layout_id = layout.id.clone();
    for w in layout.widgets.iter_mut().filter(|w| is_legacy_camera(w)) {
        let Some(props) = w.props.as_object_mut() else { continue };
        let url = props.remove("stream_url").and_then(|v| v.as_str().map(|s| s.trim().to_string())).unwrap_or_default();
        if props.get("_addon_type").and_then(serde_json::Value::as_str) == Some("rtsp-stream") {
            props.remove("_addon_type");
        }
        let id = legacy_camera_id(&layout_id, &w.id);
        let num = |k: &str, d: u64, lo: u64, hi: u64| props.get(k).and_then(serde_json::Value::as_u64).unwrap_or(d).clamp(lo, hi) as u32;
        let (fps, width) = (num("output_fps", 5, 1, 30), (num("output_width", 960, 320, 1920) / 2) * 2);
        let outcome = if url.is_empty() {
            Err("this camera widget had no stream URL".to_string())
        } else {
            camera::parse_legacy_url(&url).and_then(|(mut def, credential)| {
                def.fps = fps;
                def.width = width;
                let mut granted: Vec<String> = clients.iter().filter(|c| camera::validate_client_id(c)).cloned().collect();
                granted.sort();
                granted.dedup();
                def.clients = granted;
                reg.put(&id, def, Some(credential.as_deref().unwrap_or("")))
            })
        };
        match outcome {
            Ok(()) => {
                props.insert("addon_camera".into(), serde_json::Value::String(id.clone()));
                props.remove("addon_camera_error");
                report.migrated += 1;
                log::info!("camera migration: widget {} of layout {layout_id} now uses {CAMERA_ADDON}/{id}", w.id);
            }
            Err(why) => {
                let parked = if url.is_empty() { None } else { reg.park_unmigrated(&id, &url).ok() };
                let message = match parked {
                    Some(_) => format!("Camera not migrated ({why}); the old URL was saved for the administrator as addon-secrets/{CAMERA_ADDON}/unmigrated/{id}. Add the camera in the Camera add-on and select it."),
                    None => format!("Camera not migrated ({why}). Add the camera in the Camera add-on and select it."),
                };
                props.insert("addon_camera_error".into(), serde_json::Value::String(message));
                report.refused += 1;
                log::warn!("camera migration: widget {} of layout {layout_id} was not migrated ({why})", w.id);
            }
        }
    }
    report
}

/// Phase 6 (0.1.12), run once at every start before the server listens (idempotent: a converted layout has no
/// legacy widget left).  Layouts from before 0.1.12 (or restored from an older backup and the server restarted)
/// are rewritten; nothing else is touched.
pub(crate) async fn migrate_legacy_camera_widgets(repository: &ClientRepository) -> Result<LegacyCameraReport, String> {
    migrate_legacy_camera_widgets_into(repository, registry()).await
}

pub(crate) async fn migrate_legacy_camera_widgets_into(repository: &ClientRepository, reg: &CameraRegistry) -> Result<LegacyCameraReport, String> {
    let layouts = repository.list_layouts().await?;
    let mut total = LegacyCameraReport::default();
    if !layouts.iter().any(|l| l.widgets.iter().any(is_legacy_camera)) {
        return Ok(total);
    }
    // Which clients show which layout (client-level assignment or any display), for the initial camera.view grants:
    // before 0.1.12 the stream was open to any player the layout was assigned to.
    let mut assigned: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for row in repository.list_registered_clients().await? {
        let client = row.0.clone();
        let mut ids: Vec<String> = repository.get_client_assignment(&client).await.ok().flatten().into_iter().collect();
        if let Ok((_, _, displays)) = repository.list_client_displays(&client).await {
            ids.extend(displays.into_iter().filter_map(|d| d.assigned_layout_id));
        }
        for id in ids {
            assigned.entry(id).or_default().push(client.clone());
        }
    }
    for mut layout in layouts.into_iter().filter(|l| l.widgets.iter().any(is_legacy_camera)) {
        let clients = assigned.get(&layout.id).cloned().unwrap_or_default();
        let report = convert_layout(&mut layout, &clients, reg);
        repository.save_layout(&layout).await?;
        total.layouts += 1;
        total.migrated += report.migrated;
        total.refused += report.refused;
    }
    log::info!("camera migration: {} layout(s), {} widget(s) migrated, {} refused", total.layouts, total.migrated, total.refused);
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_tickets_are_bound_to_camera_client_and_time() {
        let now = 1_800_000_000;
        let t = issue_ticket("front", "client-a", now);
        assert_eq!(verify_ticket(&t, "front", now).as_deref(), Some("client-a"));
        assert_eq!(verify_ticket(&t, "front", now + TICKET_TTL_S).as_deref(), Some("client-a"));
        assert!(verify_ticket(&t, "front", now + TICKET_TTL_S + 1).is_none(), "expired");
        assert!(verify_ticket(&t, "back", now).is_none(), "other camera");
        let swapped = t.replacen("client-a", "client-b", 1);
        assert!(verify_ticket(&swapped, "front", now).is_none(), "other client");
        let mut flipped = t.clone();
        let last = flipped.pop().unwrap();
        flipped.push(if last == '0' { '1' } else { '0' });
        assert!(verify_ticket(&flipped, "front", now).is_none(), "tampered signature");
        let exp: u64 = t.split('.').next().unwrap().parse().unwrap();
        let longer = t.replacen(&exp.to_string(), &(exp + 3600).to_string(), 1);
        assert!(verify_ticket(&longer, "front", now).is_none(), "extended expiry");
        for junk in ["", "x", "1.2.3", &"9".repeat(300), "18000003000.client a.00"] {
            assert!(verify_ticket(junk, "front", now).is_none(), "{junk}");
        }
        assert!(!t.contains("front"), "the ticket carries no camera details");
    }

    #[test]
    fn legacy_ids_are_stable_valid_and_distinct() {
        let a = legacy_camera_id("layout-1", "cam-1");
        assert_eq!(a, legacy_camera_id("layout-1", "cam-1"));
        assert_ne!(a, legacy_camera_id("layout-1", "cam-2"));
        assert_ne!(legacy_camera_id("a\nb", "c"), legacy_camera_id("a", "b\nc"));
        camera::validate_camera_id(&a).unwrap();
    }
}
