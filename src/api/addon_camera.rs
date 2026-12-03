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
    const KEYS: [&str; 8] = ["scheme", "host", "port", "path", "fps", "width", "clients", "credential"];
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
}

#[derive(Deserialize)]
pub(super) struct MediaQuery {
    client_id: Option<String>,
    player_capability: Option<String>,
    snapshot: Option<String>,
}

async fn deny(state: &RuntimeState, who: &str, camera_id: &str, code: StatusCode, why: &str) -> (StatusCode, String) {
    crate::addon_pkg_host::record_events(state, who, &[AuditEvent::failure("addon.camera.stream", &format!("{CAMERA_ADDON}/{camera_id}"), why.to_string())]).await;
    (code, why.to_string())
}

/// Starts (or reuses) the relay of `camera_id` and returns its frame hub.
fn relay_hub(camera_id: &str, def: &CameraDef) -> Result<Arc<FrameHub>, (StatusCode, String)> {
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

struct ViewerGuard(Arc<FrameHub>, tokio::sync::OwnedSemaphorePermit);
impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.0.viewers.fetch_sub(1, Ordering::Relaxed);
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
    let (who, admin, client) = match (q.client_id.as_deref(), q.player_capability.as_deref()) {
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
    let Some(def) = registry().get(&camera_id) else { return Err((StatusCode::NOT_FOUND, "no such camera".into())) };
    if !registry().can_view(&camera_id, client.as_deref(), admin) {
        return Err(deny(&state, &who, &camera_id, StatusCode::FORBIDDEN, "camera.view not granted to this client").await);
    }
    let permit = viewers().try_acquire_owned().map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "camera stream capacity exhausted".to_string()))?;
    let hub = match relay_hub(&camera_id, &def) {
        Ok(h) => h,
        Err((code, why)) => return Err(deny(&state, &who, &camera_id, code, &why).await),
    };
    hub.viewers.fetch_add(1, Ordering::Relaxed);
    let guard = ViewerGuard(hub.clone(), permit);
    let mut rx = hub.subscribe();
    crate::addon_pkg_host::record_events(&state, &who, &[AuditEvent::success("addon.camera.stream", &format!("{CAMERA_ADDON}/{camera_id}"), if q.snapshot.is_some() { "snapshot".into() } else { "stream opened".into() })]).await;
    if q.snapshot.is_some() {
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
        .map_err(|_| internal_server_error())
}
