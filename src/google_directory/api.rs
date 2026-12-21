//! Admin settings for the Google Workspace directory, and the player typeahead.
//!
//! Settings routes are admin-only (middleware `server_admin`, checked again here).
//! The key JSON and the OAuth client secret are write-only: responses never
//! contain them. The search route is open at the middleware so a kiosk can call
//! it, and this handler accepts only an adopted client's player capability or
//! device token.

use super::{
    check_redirect_host, load_settings, policy_from_snapshot, public_settings, save_settings, seal,
    suggest, sync_now, test_connection, valid_admin_email, LookupPolicy, Settings,
    SEARCH_DEFAULT_LIMIT, SEARCH_MAX_LIMIT, SEARCH_MIN_CHARS,
};
use crate::api::ClientRepository;
use crate::interactive_data::{audit_stmt, tx};
use axum::extract::FromRef;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub fn router<S>() -> Router<S>
where
    ClientRepository: FromRef<S>,
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/google-directory", get(get_settings).put(put_settings))
        .route("/api/google-directory/test", post(test_settings))
        .route("/api/google-directory/sync", post(sync_settings))
        .route("/api/directory/search", get(search))
        .route("/api/checkin/lookup", get(checkin_lookup))
        .route("/api/data/options", get(dropdown_options))
        .route("/api/data/options/preview", get(dropdown_options_preview))
}

fn admin_only(principal: &crate::middleware::AuthenticatedPrincipal) -> Result<(), Response> {
    if principal.role == "admin" {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            Json(
                json!({"error": "Only an administrator can manage the Google Workspace directory"}),
            ),
        )
            .into_response())
    }
}

fn json_err(status: StatusCode, message: String) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

async fn get_settings(
    State(repo): State<ClientRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<Json<Value>, Response> {
    admin_only(&principal)?;
    let settings = load_settings(&repo).await.map_err(|e| {
        log::error!("google directory settings: {e}");
        json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read Google Workspace settings".into(),
        )
    })?;
    Ok(Json(public_settings(&settings)))
}

#[derive(Deserialize)]
struct PutSettings {
    #[serde(default)]
    admin_email: Option<String>,
    #[serde(default)]
    customer: Option<String>,
    #[serde(default)]
    sync_interval_secs: Option<i64>,
    #[serde(default)]
    service_account_json: Option<String>,
    #[serde(default)]
    clear_key: bool,
    #[serde(default)]
    oauth_client_id: Option<String>,
    #[serde(default)]
    oauth_client_secret: Option<String>,
    #[serde(default)]
    clear_oauth_secret: bool,
    #[serde(default)]
    oauth_redirect_host: Option<String>,
}

async fn put_settings(
    State(repo): State<ClientRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Json(body): Json<PutSettings>,
) -> Result<Json<Value>, Response> {
    admin_only(&principal)?;
    let mut settings = load_settings(&repo).await.map_err(|e| {
        log::error!("google directory settings: {e}");
        json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read Google Workspace settings".into(),
        )
    })?;
    apply_put(&mut settings, &body).map_err(|m| json_err(StatusCode::BAD_REQUEST, m))?;
    save_settings(&repo, &settings).await.map_err(|e| {
        log::error!("google directory settings save: {e}");
        json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save Google Workspace settings".into(),
        )
    })?;
    let _ = tx(
        &repo,
        &[audit_stmt(
            Some(&principal.username),
            "google_directory.save",
            None,
            None,
            &json!({
                "client_email": settings.client_email,
                "admin_email": settings.admin_email,
                "customer": settings.customer,
                "key_set": settings.key_ciphertext.is_some(),
                "oauth_client_id_set": settings.oauth_client_id.is_some(),
                "oauth_secret_set": settings.oauth_secret_ciphertext.is_some(),
                "redirect_host": settings.oauth_redirect_host,
            }),
        )],
    )
    .await;
    Ok(Json(public_settings(&settings)))
}

fn apply_put(settings: &mut Settings, body: &PutSettings) -> Result<(), String> {
    if let Some(email) = body.admin_email.as_deref() {
        let email = email.trim();
        if email.is_empty() {
            settings.admin_email = None;
        } else if valid_admin_email(email) {
            settings.admin_email = Some(email.to_string());
        } else {
            return Err("Enter the Workspace admin email address to impersonate".into());
        }
    }
    if let Some(customer) = body.customer.as_deref() {
        let customer = customer.trim();
        if customer.is_empty() {
            settings.customer = None;
        } else {
            let _ = super::client::customer_query(Some(customer))?;
            settings.customer = Some(customer.to_string());
        }
    }
    if let Some(interval) = body.sync_interval_secs {
        settings.sync_interval_secs = interval.clamp(60, 86_400);
    }
    if body.clear_key {
        settings.key_ciphertext = None;
        settings.client_email = None;
    }
    if let Some(json_key) = body
        .service_account_json
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let account = super::client::parse_service_account(json_key)?;
        settings.key_ciphertext = Some(seal(json_key)?);
        settings.client_email = Some(account.client_email);
    }
    if let Some(id) = body.oauth_client_id.as_deref() {
        let id = id.trim();
        if id.len() > 256 || id.chars().any(char::is_control) {
            return Err("The OAuth client id is not valid".into());
        }
        settings.oauth_client_id = if id.is_empty() {
            None
        } else {
            Some(id.to_string())
        };
    }
    if body.clear_oauth_secret {
        settings.oauth_secret_ciphertext = None;
    }
    if let Some(secret) = body
        .oauth_client_secret
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        if secret.len() > 512 || secret.chars().any(char::is_control) {
            return Err("The OAuth client secret is not valid".into());
        }
        settings.oauth_secret_ciphertext = Some(seal(secret)?);
    }
    if let Some(host) = body.oauth_redirect_host.as_deref() {
        check_redirect_host(host)?;
        let host = host.trim();
        settings.oauth_redirect_host = if host.is_empty() {
            None
        } else {
            Some(host.to_string())
        };
    }
    Ok(())
}

async fn test_settings(
    State(repo): State<ClientRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<Json<Value>, Response> {
    admin_only(&principal)?;
    match test_connection(&repo).await {
        Ok(count) => {
            let settings = load_settings(&repo)
                .await
                .unwrap_or_else(|_| Settings::empty());
            Ok(Json(
                json!({"ok": true, "users": count, "settings": public_settings(&settings)}),
            ))
        }
        Err(message) => Err(json_err(StatusCode::UNPROCESSABLE_ENTITY, message)),
    }
}

async fn sync_settings(
    State(repo): State<ClientRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<Json<Value>, Response> {
    admin_only(&principal)?;
    match sync_now(&repo).await {
        Ok(count) => {
            let settings = load_settings(&repo)
                .await
                .unwrap_or_else(|_| Settings::empty());
            Ok(Json(
                json!({"ok": true, "users": count, "settings": public_settings(&settings)}),
            ))
        }
        Err(message) => Err(json_err(StatusCode::UNPROCESSABLE_ENTITY, message)),
    }
}

#[derive(Deserialize)]
struct SearchParams {
    client_id: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    limit: Option<i64>,
    /// Published layout. Its field map decides which attributes may be returned.
    #[serde(default)]
    layout_id: Option<String>,
    #[serde(default)]
    field: Option<String>,
}

async fn search(
    State(repo): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    Query(params): Query<SearchParams>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize_player(&repo, &auth, &params.client_id, &headers).await {
        return response;
    }
    if !allow_lookup(&params.client_id) {
        return json_err(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many directory lookups. Wait a moment and try again.".into(),
        );
    }
    let query = params.q.trim();
    if query.chars().count() > 80 || query.chars().any(char::is_control) {
        return json_err(StatusCode::BAD_REQUEST, "Search text is too long".into());
    }
    let policy = match params.layout_id.as_deref().filter(|id| !id.is_empty()) {
        Some(layout_id) => {
            match crate::interactive_data::revision_snapshot(&repo, layout_id, None).await {
                Ok(Some((_, snapshot))) => policy_from_snapshot(&snapshot, params.field.as_deref()),
                Ok(None) => LookupPolicy {
                    sources: "directory".into(),
                    fills: super::Fills {
                        email: false,
                        department: false,
                    },
                    department: String::new(),
                    org_unit: String::new(),
                    min_chars: SEARCH_MIN_CHARS,
                    open_table_id: None,
                    open_name_key: String::new(),
                    close_open: false,
                    include_email: false,
                    table: None,
                },
                Err(e) => {
                    log::error!("google directory layout: {e}");
                    return json_err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "The staff directory is not available right now".into(),
                    );
                }
            }
        }
        None => LookupPolicy {
            sources: "directory".into(),
            fills: super::Fills {
                email: false,
                department: false,
            },
            department: String::new(),
            org_unit: String::new(),
            min_chars: SEARCH_MIN_CHARS,
            open_table_id: None,
            open_name_key: String::new(),
            close_open: false,
            include_email: false,
            table: None,
        },
    };
    if query.chars().count() < policy.min_chars.max(SEARCH_MIN_CHARS) {
        return Json(json!({"matches": []})).into_response();
    }
    let limit = params
        .limit
        .unwrap_or(SEARCH_DEFAULT_LIMIT)
        .clamp(1, SEARCH_MAX_LIMIT);
    if let Some(table) = &policy.table {
        return match crate::interactive_data::search_table(&repo, table, query, limit).await {
            Ok(matches) => Json(json!({"matches": matches})).into_response(),
            Err(e) => {
                log::error!("directory table search: {e}");
                json_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "The directory is not available right now".into(),
                )
            }
        };
    }
    match suggest(&repo, &policy, query, limit).await {
        Ok(people) => {
            let matches: Vec<Value> = people.iter().map(|p| p.to_json(policy.fills)).collect();
            Json(json!({"matches": matches})).into_response()
        }
        Err(e) => {
            log::error!("google directory search: {e}");
            json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The staff directory is not available right now".into(),
            )
        }
    }
}

#[derive(Deserialize)]
struct CheckinParams {
    client_id: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    layout_id: Option<String>,
    #[serde(default)]
    widget: Option<String>,
}

async fn checkin_lookup(
    State(repo): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    Query(params): Query<CheckinParams>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize_player(&repo, &auth, &params.client_id, &headers).await {
        return response;
    }
    if !allow_lookup(&params.client_id) {
        return json_err(StatusCode::TOO_MANY_REQUESTS, "Too many lookups. Wait a moment and try again.".into());
    }
    let code = params.q.trim();
    if code.chars().count() > 80 || code.chars().any(char::is_control) {
        return json_err(StatusCode::BAD_REQUEST, "That scan is too long".into());
    }
    let Some(layout_id) = params.layout_id.as_deref().filter(|id| !id.is_empty()) else {
        return Json(json!({"status": "unknown"})).into_response();
    };
    let snapshot = match crate::interactive_data::revision_snapshot(&repo, layout_id, None).await {
        Ok(Some((_, snapshot))) => snapshot,
        Ok(None) => return Json(json!({"status": "unknown"})).into_response(),
        Err(e) => {
            log::error!("check-in layout: {e}");
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, "Device lookup is not available right now".into());
        }
    };
    let wanted = params.widget.as_deref().filter(|id| !id.is_empty());
    let widget = snapshot.get("widgets").and_then(|v| v.as_array()).and_then(|widgets| {
        widgets.iter().find(|w| {
            w.get("widget_type").or_else(|| w.get("type")).and_then(|v| v.as_str()) == Some("checkin-lookup")
                && wanted.map(|id| w.get("id").and_then(|v| v.as_str()) == Some(id)).unwrap_or(true)
        })
    });
    let Some(widget) = widget else {
        return Json(json!({"status": "unknown"})).into_response();
    };
    let Some(spec) = crate::interactive_data::checkin_spec_from_widget(widget) else {
        return Json(json!({"status": "unknown"})).into_response();
    };
    match crate::interactive_data::lookup_checkin(&repo, &spec, code).await {
        Ok(value) => Json(value).into_response(),
        Err(e) => {
            log::error!("check-in lookup: {e}");
            json_err(StatusCode::INTERNAL_SERVER_ERROR, "Device lookup is not available right now".into())
        }
    }
}

#[derive(Deserialize)]
struct OptionsParams {
    client_id: String,
    #[serde(default)]
    layout_id: String,
    #[serde(default)]
    widget: String,
}

async fn dropdown_options(
    State(repo): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    Query(params): Query<OptionsParams>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize_player(&repo, &auth, &params.client_id, &headers).await {
        return response;
    }
    if !allow_lookup(&params.client_id) {
        return json_err(StatusCode::TOO_MANY_REQUESTS, "Too many lookups. Wait a moment and try again.".into());
    }
    if params.layout_id.is_empty() || params.widget.is_empty() {
        return Json(json!({"options": []})).into_response();
    }
    live_dropdown_options_response(&repo, &params.layout_id, &params.widget).await
}

#[derive(Deserialize)]
struct PreviewOptionsParams {
    #[serde(default)]
    layout_id: String,
    #[serde(default)]
    widget: String,
}

/// Editor Preview reads the same live saved dropdown the kiosk renders.
/// Middleware requires a signed-in editor with permission to view data tables.
async fn dropdown_options_preview(
    State(repo): State<ClientRepository>,
    Extension(_principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Query(params): Query<PreviewOptionsParams>,
) -> Response {
    if params.layout_id.is_empty() || params.widget.is_empty() {
        return Json(json!({"options": []})).into_response();
    }
    live_dropdown_options_response(&repo, &params.layout_id, &params.widget).await
}

/// Resolve a table-backed dropdown from the live saved layout the player and
/// Editor Preview already render. Published revisions stay the source of truth
/// for data-table display widgets, which `get_player_layout` also takes from
/// the latest snapshot.
async fn live_dropdown_options_response(
    repo: &ClientRepository,
    layout_id: &str,
    widget_id: &str,
) -> Response {
    let layout = match repo.get_layout(layout_id).await {
        Ok(Some(layout)) => layout,
        Ok(None) => return Json(json!({"options": []})).into_response(),
        Err(e) => {
            log::error!("dropdown options layout: {e}");
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, "The list is not available right now".into());
        }
    };
    let Some(widget) = layout.widgets.iter().find(|widget| {
        widget.id == widget_id && widget.widget_type == crate::models::WidgetType::Dropdown
    }) else {
        return Json(json!({"options": []})).into_response();
    };
    let widget = match serde_json::to_value(widget) {
        Ok(widget) => widget,
        Err(e) => {
            log::error!("dropdown options widget: {e}");
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, "The list is not available right now".into());
        }
    };
    let Some(spec) = crate::interactive_data::dropdown_options_from_widget(&widget) else {
        return Json(json!({"options": []})).into_response();
    };
    match crate::interactive_data::dropdown_options(repo, &spec).await {
        Ok(options) => Json(json!({"options": options})).into_response(),
        Err(e) => {
            log::error!("dropdown options: {e}");
            json_err(StatusCode::INTERNAL_SERVER_ERROR, "The list is not available right now".into())
        }
    }
}

async fn authorize_player(
    repo: &ClientRepository,
    auth: &crate::auth::AuthState,
    client_id: &str,
    headers: &HeaderMap,
) -> Result<(), Response> {
    if let Err((status, message)) = crate::api::validate_client_identifier(client_id) {
        return Err(json_err(status, message));
    }
    if let Some(capability) = headers
        .get("X-SCREENTRA-PLAYER-CAPABILITY")
        .and_then(|v| v.to_str().ok())
    {
        if !auth.verify_player_capability(capability, client_id, None) {
            return Err(json_err(
                StatusCode::UNAUTHORIZED,
                "invalid player capability".into(),
            ));
        }
    } else if let Err((status, message)) =
        crate::api::require_client_command_token(repo, client_id, headers).await
    {
        return Err(json_err(status, message));
    }
    let rows = crate::interactive_data::q(
        repo,
        "SELECT enrolled::text, is_virtual::text FROM clients WHERE id = ?1",
        &[crate::interactive_data::DVal::t(client_id)],
    )
    .await
    .map_err(|e| {
        log::error!("google directory client lookup: {e}");
        json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not check this display".into(),
        )
    })?;
    let Some(row) = rows.first() else {
        return Err(json_err(
            StatusCode::UNAUTHORIZED,
            "This display is not enrolled".into(),
        ));
    };
    if row[0].s() != "true" || row[1].s() == "true" {
        return Err(json_err(
            StatusCode::FORBIDDEN,
            "This display has not been adopted".into(),
        ));
    }
    Ok(())
}

fn allow_lookup(client_id: &str) -> bool {
    use std::collections::HashMap;
    use std::sync::Mutex;
    struct Window {
        start: Instant,
        count: u32,
    }
    static WINDOWS: Mutex<Option<HashMap<String, Window>>> = Mutex::new(None);
    let mut guard = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    let now = Instant::now();
    if map.len() > 10_000 {
        map.retain(|_, w| now.duration_since(w.start) < Duration::from_secs(60));
    }
    let window = map.entry(client_id.to_string()).or_insert(Window {
        start: now,
        count: 0,
    });
    if now.duration_since(window.start) >= Duration::from_secs(60) {
        *window = Window {
            start: now,
            count: 0,
        };
    }
    window.count += 1;
    window.count <= 120
}
