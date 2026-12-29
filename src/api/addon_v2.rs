//! Admin API for v2 add-on packages (`.scpkg`): upload/update, list, enable,
//! disable, rollback, remove and a read-only view of the trust store.
//!
//! The routes live under `/api/addons/_v2` — a segment no add-on id can take —
//! so they can never shadow a v1 route such as `/api/addons/{id}/enable`.
//! Every operation is admin-only and audited (successes and rejections), and
//! none of them executes add-on code.

use super::*;
use crate::addon_pkg::container::{read_package_bytes, Limits};
use crate::addon_pkg::store::{AddonState, InstallFailure, InstallKind, InstallOptions, InstallOutcome};
use crate::addon_pkg::trust::{Tier, TrustStore};
use crate::addon_pkg::{AuditEvent, PkgError};
use axum::extract::Query;

const MAX_PACKAGE_UPLOAD_BYTES: usize = 64 * 1024 * 1024;

/// Body limit for the upload route (a little above the package cap for multipart framing).
pub(super) const UPLOAD_BODY_LIMIT: usize = MAX_PACKAGE_UPLOAD_BYTES + 1024 * 1024;

fn status_for(error: &PkgError) -> StatusCode {
    match error.code {
        "version_conflict" | "downgrade" | "revocation_rollback" => StatusCode::CONFLICT,
        "not_found" => StatusCode::NOT_FOUND,
        "approval_required" => StatusCode::FORBIDDEN,
        "io" | "corrupt_state" => StatusCode::INTERNAL_SERVER_ERROR,
        "invalid_trust" | "invalid_revocations" | "insecure_trust" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    }
}

fn response_error(error: &PkgError) -> (StatusCode, String) {
    let status = status_for(error);
    if status == StatusCode::INTERNAL_SERVER_ERROR {
        log::error!("addon package storage failure: {error}");
        return internal_server_error();
    }
    (status, format!("{}: {}", error.code, error.message))
}

async fn record(state: &RuntimeState, principal: &crate::middleware::AuthenticatedPrincipal, events: &[AuditEvent]) {
    // Any package change may switch the e-sign bridge or hall pass on or off.
    crate::esign_bridge::invalidate();
    crate::hall_pass::invalidate();
    for event in events {
        audit_addon_event(state, principal, event.event_type, &event.target, event.outcome, &event.detail).await;
    }
}

/// Signed packages whose management UI ships with the host: (add-on id, panel id, title). The list is host-declared on
/// purpose: a package manifest cannot make the admin page load a script. The panel registers itself with
/// `window.AddonManage` (static/js/addon-manage.js) and opens in a modal on the add-ons page.
pub(crate) const HOST_MANAGE_PANELS: &[(&str, &str, &str)] = &[(crate::esign_bridge::ADDON_ID, crate::esign_bridge::MANAGE_PANEL, "E-sign bridge")];

fn view(state: &AddonState) -> serde_json::Value {
    let mut value = serde_json::to_value(state).unwrap_or_default();
    value["active"] = serde_json::json!(state.is_active());
    if let Some((_, panel, title)) = HOST_MANAGE_PANELS.iter().find(|(id, _, _)| *id == state.id) {
        // The "Manage" button on System > Add-ons > Signed add-on packages (static/js/addon-manage.js).
        value["manage"] = serde_json::json!({ "panel": panel, "title": title });
    }
    value
}

/// Load the trust store and apply any newer revocations before a mutation.
async fn prepare(
    state: &RuntimeState,
    principal: &crate::middleware::AuthenticatedPrincipal,
) -> Result<TrustStore, (StatusCode, String)> {
    let now = Utc::now();
    let result = tokio::task::spawn_blocking(move || {
        let trust = crate::addon_pkg_host::load_trust(now)?;
        let events = crate::addon_pkg_host::store().reconcile_revocations(&trust)?;
        Ok::<_, PkgError>((trust, events))
    })
    .await
    .map_err(|_| internal_server_error())?;
    match result {
        Ok((trust, events)) => {
            record(state, principal, &events).await;
            if !events.is_empty() {
                crate::addon_runtime::http::enforce_now().await; // a revocation just landed
            }
            Ok(trust)
        }
        Err(error) => {
            log::error!("addon trust store unavailable: {error}");
            Err((
                StatusCode::SERVICE_UNAVAILABLE,
                format!("{}: the add-on trust store is unavailable; see the server log", error.code),
            ))
        }
    }
}

pub(super) async fn list_v2(
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let states = tokio::task::spawn_blocking(|| crate::addon_pkg_host::store().list())
        .await
        .map_err(|_| internal_server_error())?
        .map_err(|e| response_error(&e))?;
    Ok(AxumJson(serde_json::json!({
        "addons": states.iter().map(view).collect::<Vec<_>>(),
    })))
}

pub(super) async fn trust_v2(
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let now = Utc::now();
    let trust = tokio::task::spawn_blocking(move || crate::addon_pkg_host::load_trust(now))
        .await
        .map_err(|_| internal_server_error())?
        .map_err(|e| response_error(&e))?;
    let keys: Vec<_> = trust
        .keys()
        .map(|k| {
            serde_json::json!({
                "id": k.id, "label": k.label, "tier": k.tier.as_str(),
                "allowed_id_prefixes": k.allowed_id_prefixes,
                "not_before": k.not_before, "not_after": k.not_after,
                "can_sign_revocations": k.can_sign_revocations, "legacy": k.legacy,
                "revoked": trust.is_key_revoked(&k.id),
            })
        })
        .collect();
    Ok(AxumJson(serde_json::json!({
        "keys": keys,
        "revocation_serial": trust.revocations.serial,
    })))
}

#[derive(Debug, Deserialize)]
pub(super) struct UploadQuery {
    #[serde(default)]
    allow_downgrade: bool,
}

pub(super) async fn upload_v2(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Query(query): Query<UploadQuery>,
    mut multipart: Multipart,
) -> Result<(StatusCode, AxumJson<serde_json::Value>), (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let mut bytes: Vec<u8> = Vec::new();
    let mut received = false;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| (StatusCode::BAD_REQUEST, "Unable to read addon package upload".to_string()))?
    {
        if received {
            return Err((StatusCode::BAD_REQUEST, "Addon package upload must contain exactly one file".to_string()));
        }
        received = true;
        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|_| (StatusCode::BAD_REQUEST, "Unable to read addon package upload".to_string()))?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_PACKAGE_UPLOAD_BYTES {
                return Err((StatusCode::BAD_REQUEST, "Addon package upload is too large".to_string()));
            }
            bytes.extend_from_slice(&chunk);
        }
    }
    if !received || bytes.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Addon package upload is empty".to_string()));
    }
    let trust = prepare(&state, &principal).await?;
    let now = Utc::now();
    let allow_downgrade = query.allow_downgrade;
    let result = tokio::task::spawn_blocking(move || -> Result<InstallOutcome, InstallFailure> {
        let raw = read_package_bytes(&bytes, &Limits::default()).map_err(|error| InstallFailure {
            events: vec![AuditEvent::failure(
                "addon.install.rejected",
                "unknown",
                format!("source=upload code={}", error.code),
            )],
            error,
        })?;
        let options = InstallOptions {
            server_version: crate::version::VERSION,
            now,
            allowed_tiers: &Tier::ALL,
            allow_downgrade,
            source: "upload",
            seed: false,
        };
        crate::addon_pkg_host::store().install(&raw, &trust, &options)
    })
    .await
    .map_err(|_| internal_server_error())?;
    crate::addon_runtime::http::enforce_now().await; // an update changes the digest: old helpers must not linger
    match result {
        Ok(outcome) => {
            record(&state, &principal, &outcome.events).await;
            let status = match outcome.kind {
                InstallKind::Install => StatusCode::CREATED,
                _ => StatusCode::OK,
            };
            let kind = format!("{:?}", outcome.kind).to_ascii_lowercase();
            let addon = outcome.state.as_ref().map(view);
            Ok((status, AxumJson(serde_json::json!({ "result": kind, "addon": addon }))))
        }
        Err(failure) => {
            record(&state, &principal, &failure.events).await;
            Err(response_error(&failure.error))
        }
    }
}

async fn finish(
    state: &RuntimeState,
    principal: &crate::middleware::AuthenticatedPrincipal,
    result: Result<(AddonState, Vec<AuditEvent>), InstallFailure>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    match result {
        Ok((addon, events)) => {
            record(state, principal, &events).await;
            crate::pg_notify::invalidate_addon(&addon.id).await;
            Ok(AxumJson(view(&addon)))
        }
        Err(failure) => {
            record(state, principal, &failure.events).await;
            Err(response_error(&failure.error))
        }
    }
}

async fn toggle(
    state: RuntimeState,
    principal: crate::middleware::AuthenticatedPrincipal,
    id: String,
    enable: bool,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    if enable {
        prepare(&state, &principal).await?;
    }
    let now = Utc::now();
    let stop_id = id.clone();
    let result = tokio::task::spawn_blocking(move || crate::addon_pkg_host::store().set_enabled(&id, enable, now))
        .await
        .map_err(|_| internal_server_error())?;
    crate::esign_bridge::invalidate();
    crate::hall_pass::invalidate();
    if !enable {
        // Take effect at once: kill provider helpers / service processes instead of waiting for the sweep.
        crate::addon_runtime::http::stop_addon(&stop_id).await;
    }
    finish(&state, &principal, result).await
}

#[derive(Debug, Deserialize)]
pub(super) struct ApprovalPath {
    id: String,
    kind: String,
}

async fn change_approval(
    state: RuntimeState,
    principal: crate::middleware::AuthenticatedPrincipal,
    path: ApprovalPath,
    grant: bool,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let now = Utc::now();
    let actor = principal.username.clone();
    let (id, kind) = (path.id.clone(), path.kind.clone());
    let result = tokio::task::spawn_blocking(move || crate::addon_pkg_host::store().set_approval(&id, &kind, grant, &actor, now))
        .await
        .map_err(|_| internal_server_error())?;
    if !grant {
        crate::addon_runtime::http::stop_addon(&path.id).await;
    }
    finish(&state, &principal, result).await
}

/// `GET /api/addons/_v2/_services` — what the service tier is doing and what is (and is not) enforced for it:
/// per component the phase, restarts, breaker state, the verified sandbox report, cgroup mode and live counters.
/// Admin only; `{"enabled": false}` while `SCREENTRA_CAST_ADDON_SERVICES` is off.
pub(super) async fn services_status_v2(
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let body = match crate::addon_runtime::http::global().and_then(|rt| rt.services()) {
        Some(s) => {
            let mut v = s.status();
            v["enabled"] = serde_json::json!(true);
            v
        }
        None => serde_json::json!({ "enabled": false, "services": [] }),
    };
    Ok(AxumJson(body))
}

/// `POST /api/addons/_v2/{id}/approvals/{kind}` — give an explicit approval (`providers` / `services`).
pub(super) async fn grant_approval_v2(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(path): Path<ApprovalPath>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    change_approval(state, principal, path, true).await
}

/// `DELETE /api/addons/_v2/{id}/approvals/{kind}` — take it back; running helpers/services are stopped at once.
pub(super) async fn revoke_approval_v2(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(path): Path<ApprovalPath>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    change_approval(state, principal, path, false).await
}

pub(super) async fn enable_v2(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    toggle(state, principal, id, true).await
}

pub(super) async fn disable_v2(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    toggle(state, principal, id, false).await
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct RollbackBody {
    #[serde(default)]
    version: Option<String>,
}

pub(super) async fn rollback_v2(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
    body: Option<AxumJson<RollbackBody>>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let trust = prepare(&state, &principal).await?;
    let target = body.and_then(|b| b.0.version);
    let now = Utc::now();
    let result = tokio::task::spawn_blocking(move || {
        crate::addon_pkg_host::store().rollback(&id, target.as_deref(), &trust, crate::version::VERSION, now)
    })
    .await
    .map_err(|_| internal_server_error())?;
    crate::addon_runtime::http::enforce_now().await;
    finish(&state, &principal, result).await
}

pub(super) async fn remove_v2(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let stop_id = id.clone();
    let result = tokio::task::spawn_blocking(move || crate::addon_pkg_host::store().remove(&id))
        .await
        .map_err(|_| internal_server_error())?;
    crate::addon_runtime::http::stop_addon(&stop_id).await;
    crate::pg_notify::invalidate_addon(&stop_id).await;
    match result {
        Ok(events) => {
            record(&state, &principal, &events).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(failure) => {
            record(&state, &principal, &failure.events).await;
            Err(response_error(&failure.error))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addon_pkg::testkit::{archive, files, key, template, trust_key};
    use crate::addon_pkg::trust::{TrustFile, TRUST_FILE, TRUST_FORMAT};
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use axum::routing::{delete, get, post};
    use tower::ServiceExt;

    fn app(role: &str, state: RuntimeState) -> Router {
        Router::new()
            .route("/api/addons/_v2", get(list_v2))
            .route("/api/addons/_v2/trust", get(trust_v2))
            .route("/api/addons/_v2/package", post(upload_v2).layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)))
            .route("/api/addons/_v2/{id}/enable", post(enable_v2))
            .route("/api/addons/_v2/{id}/disable", post(disable_v2))
            .route("/api/addons/_v2/{id}/rollback", post(rollback_v2))
            .route("/api/addons/_v2/{id}/approvals/{kind}", post(grant_approval_v2).delete(revoke_approval_v2))
            .route("/api/addons/_v2/_services", get(services_status_v2))
            .route("/api/addons/_v2/{id}", delete(remove_v2))
            .layer(Extension(crate::middleware::AuthenticatedPrincipal {
                username: "test-user".to_string(),
                role: role.to_string(),
            }))
            .with_state(state)
    }

    fn bare_state(id: &str) -> AddonState {
        AddonState {
            id: id.to_string(),
            current: "0.1.0".to_string(),
            history: vec!["0.1.0".to_string()],
            enabled: true,
            installed_at: "2026-12-08T00:00:00Z".to_string(),
            versions: Default::default(),
        }
    }

    #[test]
    fn the_bridge_declares_a_manage_panel_and_no_admin_page() {
        let v = view(&bare_state(crate::esign_bridge::ADDON_ID));
        assert_eq!(v["manage"]["panel"], serde_json::json!("esign-bridge"));
        assert_eq!(v["manage"]["title"], serde_json::json!("E-sign bridge"));
        assert!(v.get("admin_page").is_none(), "the bridge has no page of its own any more: {v}");
        // Other packages get no panel: the list is host-declared, a manifest cannot add one.
        assert!(view(&bare_state("acme.air")).get("manage").is_none());
        assert!(HOST_MANAGE_PANELS.iter().all(|(id, _, _)| id.contains('.')), "panel owners are add-on ids");
    }

    fn multipart(bytes: &[u8]) -> (String, Vec<u8>) {
        let boundary = "XBOUNDARYX";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"package\"; filename=\"a.scpkg\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={boundary}"), body)
    }

    async fn call(app: &Router, method: &str, uri: &str, body: Option<&[u8]>) -> (StatusCode, String) {
        let mut builder = Request::builder().method(method).uri(uri);
        let request = match body {
            Some(bytes) => {
                let (content_type, payload) = multipart(bytes);
                builder = builder.header("content-type", content_type);
                builder.body(Body::from(payload)).unwrap()
            }
            None => builder.body(Body::empty()).unwrap(),
        };
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).to_string())
    }

    struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>, std::path::PathBuf);
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (name, value) in self.0.drain(..) {
                match value {
                    Some(v) => unsafe { std::env::set_var(name, v) },
                    None => unsafe { std::env::remove_var(name) },
                }
            }
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    fn isolate(trusted: &[crate::addon_pkg::trust::TrustedKey]) -> EnvGuard {
        let root = std::env::temp_dir().join(format!("screentra-v2-http-{}", Uuid::new_v4()));
        let trust_dir = root.join("trust");
        std::fs::create_dir_all(&trust_dir).unwrap();
        let file = TrustFile { format: TRUST_FORMAT.into(), keys: trusted.to_vec() };
        std::fs::write(trust_dir.join(TRUST_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
        let saved = vec![
            ("SIGNAGE_DATA_DIR", std::env::var_os("SIGNAGE_DATA_DIR")),
            (crate::addon_pkg_host::ENV_TRUST_DIR, std::env::var_os(crate::addon_pkg_host::ENV_TRUST_DIR)),
            ("SCREENTRA_CAST_ADDON_SIGNING_PUBKEY", std::env::var_os("SCREENTRA_CAST_ADDON_SIGNING_PUBKEY")),
        ];
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", root.join("data"));
            std::env::set_var(crate::addon_pkg_host::ENV_TRUST_DIR, &trust_dir);
            std::env::set_var("SCREENTRA_CAST_ADDON_SIGNING_PUBKEY", root.join("absent.pub"));
        }
        EnvGuard(saved, root)
    }

    #[tokio::test]
    async fn v2_lifecycle_over_http_is_admin_only_and_fully_audited() {
        let _lock = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        let signer = key();
        let _env = isolate(&[trust_key(&signer, Tier::ThirdParty, &["acme"])]);
        let state = crate::test_db::runtime_state().await;
        let admin = app("admin", state.clone());
        let operator = app("operator", state.clone());
        let v1 = archive("acme.http", "1.0.0", &signer);
        let v2 = archive("acme.http", "1.1.0", &signer);

        // Non-admins are refused everywhere.
        for (method, uri, body) in [
            ("GET", "/api/addons/_v2", None),
            ("GET", "/api/addons/_v2/trust", None),
            ("POST", "/api/addons/_v2/package", Some(&v1[..])),
            ("POST", "/api/addons/_v2/acme.http/enable", None),
            ("DELETE", "/api/addons/_v2/acme.http", None),
        ] {
            assert_eq!(call(&operator, method, uri, body).await.0, StatusCode::FORBIDDEN, "{uri}");
        }
        // Untrusted key: rejected with a reason and audited.
        let stranger = archive("acme.http", "1.0.0", &key());
        let (status, body) = call(&admin, "POST", "/api/addons/_v2/package", Some(&stranger)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("unknown_key"));
        // Garbage upload.
        let (status, _) = call(&admin, "POST", "/api/addons/_v2/package", Some(b"not an archive")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, body) = call(&admin, "POST", "/api/addons/_v2/package", Some(&v1)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert!(body.contains("\"active\":false"));
        let (status, body) = call(&admin, "POST", "/api/addons/_v2/acme.http/enable", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("\"active\":true"));
        let (status, _) = call(&admin, "POST", "/api/addons/_v2/package", Some(&v2)).await;
        assert_eq!(status, StatusCode::OK);
        // Downgrade is refused unless explicitly allowed.
        let (status, body) = call(&admin, "POST", "/api/addons/_v2/package", Some(&v1)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let (status, body) = call(&admin, "POST", "/api/addons/_v2/package?allow_downgrade=true", Some(&v1)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = call(&admin, "POST", "/api/addons/_v2/acme.http/rollback", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = call(&admin, "GET", "/api/addons/_v2", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("acme.http") && body.contains("\"current\":\"1.1.0\""), "{body}");
        let (_, body) = call(&admin, "GET", "/api/addons/_v2/trust", None).await;
        assert!(body.contains("third_party") && !body.contains("private"));
        assert_eq!(call(&admin, "POST", "/api/addons/_v2/acme.http/disable", None).await.0, StatusCode::OK);
        assert_eq!(call(&admin, "DELETE", "/api/addons/_v2/acme.http", None).await.0, StatusCode::NO_CONTENT);
        assert_eq!(call(&admin, "DELETE", "/api/addons/_v2/acme.http", None).await.0, StatusCode::NOT_FOUND);

        let events = state.client_repository().list_audit_events(100).await.unwrap();
        let mut seen: Vec<(String, String)> = events
            .iter()
            .map(|e| (e.event_type.clone(), e.outcome.clone()))
            .collect();
        seen.sort();
        seen.dedup();
        for expected in [
            ("addon.install", "success"),
            ("addon.update", "success"),
            ("addon.downgrade", "success"),
            ("addon.enable", "success"),
            ("addon.disable", "success"),
            ("addon.rollback", "success"),
            ("addon.remove", "success"),
            ("addon.remove", "failure"),
            ("addon.install.rejected", "failure"),
        ] {
            assert!(seen.contains(&(expected.0.to_string(), expected.1.to_string())), "missing {expected:?} in {seen:?}");
        }
        assert!(events.iter().all(|e| e.actor.as_deref() == Some("test-user")));
        let _ = (files(), template("a.b", "1.0.0"));
    }

    #[tokio::test]
    async fn provider_approval_is_admin_only_off_by_default_audited_and_revocable_over_http() {
        let _lock = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        let signer = key();
        let _env = isolate(&[trust_key(&signer, Tier::ThirdParty, &["acme"])]);
        let state = crate::test_db::runtime_state().await;
        let admin = app("admin", state.clone());
        let operator = app("operator", state.clone());
        let manifest: crate::addon_pkg::manifest::PackageManifest = serde_json::from_value(serde_json::json!({
            "schema_version": 2, "id": "acme.prov", "name": "P", "version": "1.0.0",
            "components": [{ "type": "provider", "id": "quote", "entry": "wasm/p.wasm" }],
            "capabilities": [{ "kind": "widget_provide", "channels": [{ "name": "s", "component": "quote" }] }]
        }))
        .unwrap();
        let files = std::collections::BTreeMap::from([("wasm/p.wasm".to_string(), b"\0asm\x01\0\0\0".to_vec())]);
        let bytes = crate::addon_pkg::builder::build_signed_package(manifest, &files, &signer, crate::addon_pkg::testkit::signed_at()).unwrap();
        assert_eq!(call(&admin, "POST", "/api/addons/_v2/package", Some(&bytes)).await.0, StatusCode::CREATED);
        assert_eq!(call(&admin, "POST", "/api/addons/_v2/acme.prov/enable", None).await.0, StatusCode::OK);

        // Not approved by default (enabling is not approving), and the view says so.
        let (_, body) = call(&admin, "GET", "/api/addons/_v2", None).await;
        assert!(!body.contains("approvals"), "{body}");
        // Non-admins cannot give or take it.
        for method in ["POST", "DELETE"] {
            assert_eq!(call(&operator, method, "/api/addons/_v2/acme.prov/approvals/providers", None).await.0, StatusCode::FORBIDDEN);
        }
        // Unknown approval / nothing to approve / unknown add-on.
        assert_eq!(call(&admin, "POST", "/api/addons/_v2/acme.prov/approvals/root", None).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(call(&admin, "POST", "/api/addons/_v2/acme.prov/approvals/services", None).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(call(&admin, "POST", "/api/addons/_v2/acme.none/approvals/providers", None).await.0, StatusCode::NOT_FOUND);
        // Give, see it, take it back.
        let (status, body) = call(&admin, "POST", "/api/addons/_v2/acme.prov/approvals/providers", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("\"approvals\":[\"providers\"]"), "{body}");
        let (status, body) = call(&admin, "DELETE", "/api/addons/_v2/acme.prov/approvals/providers", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("approvals"), "{body}");

        // The service-tier status is admin-only and says "off" while the runtime flag is off.
        assert_eq!(call(&operator, "GET", "/api/addons/_v2/_services", None).await.0, StatusCode::FORBIDDEN);
        let (status, body) = call(&admin, "GET", "/api/addons/_v2/_services", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("\"enabled\":false"), "{body}");

        let events = state.client_repository().list_audit_events(100).await.unwrap();
        let seen: Vec<(String, String)> = events.iter().map(|e| (e.event_type.clone(), e.outcome.clone())).collect();
        for expected in [("addon.approval.grant", "success"), ("addon.approval.grant", "failure"), ("addon.approval.revoke", "success")] {
            assert!(seen.contains(&(expected.0.to_string(), expected.1.to_string())), "missing {expected:?} in {seen:?}");
        }
        let grant = events.iter().find(|e| e.event_type == "addon.approval.grant" && e.outcome == "success").unwrap();
        assert!(grant.actor.as_deref() == Some("test-user"));
    }

    #[tokio::test]
    async fn v2_routes_do_not_touch_disk_when_unused() {
        let _lock = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        let env = isolate(&[]);
        let state = crate::test_db::runtime_state().await;
        let admin = app("admin", state);
        let (status, body) = call(&admin, "GET", "/api/addons/_v2", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "{\"addons\":[]}");
        assert!(!env.1.join("data/addons-v2").exists());
    }
}
