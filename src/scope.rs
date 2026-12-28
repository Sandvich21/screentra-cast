//! Scoped permissions for dashboard users.
//!
//! Admin is unrestricted and ignores `user_scopes`. For layout-manager,
//! operator, and viewer, no scopes means today's global behavior. One or more
//! scopes limits the user to clients (and their displays) that match any
//! scope: client id, site tag, or building tag. Layouts are visible when they
//! sit in a scoped folder (including descendant folders) or are assigned to an
//! in-scope client or display. A scoped layout-manager or contributor may also
//! open layouts they created, so a newly saved layout is editable before it is
//! assigned.
//!
//! Contributor can upload media and create or edit in-scope layouts. Publish
//! stays 403 until F13 turns that into an approval request. A contributor with
//! no scopes can only work on layouts they created.
//!
//! Emergency target `all` from a scoped operator is expanded to that
//! operator's in-scope clients rather than rejected, so a site operator can
//! still raise an alert for their site. Clearing an alert is allowed only when
//! every targeted client is in scope.

use std::collections::{HashMap, HashSet};

use axum::{extract::Request, http::StatusCode, middleware::Next, response::Response};
use serde::{Deserialize, Serialize};

use crate::api::ClientRepository;
use crate::middleware::{role_has_capability, AuthenticatedPrincipal};

pub const SCOPE_TYPES: &[&str] = &["site", "building", "layout_folder", "client"];
pub const CONTRIBUTOR_PUBLISH_DENIED: &str =
    "Contributors cannot publish layouts. Layout approvals in F13 will turn this into an approval request.";
pub const OUT_OF_SCOPE: &str = "out of scope";

const ALL_CAPABILITIES: &[&str] = &[
    "viewer",
    "manage_users",
    "manage_backups",
    "view_audit",
    "server_update",
    "server_admin",
    "manage_submissions",
    "manage_layouts",
    "publish_layout",
    "manage_presets",
    "manage_files",
    "manage_fonts",
    "manage_schedules",
    "control_displays",
    "manage_clients",
    "assign_clients",
    "control_clients",
    "control_system",
    "manage_addons",
    "esign_view",
    "esign_manage",
    "data_view",
    "data_schema",
    "data_export",
    "data_delete",
    "data_pii_view",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserScope {
    #[serde(rename = "type")]
    pub scope_type: String,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct ScopeFilter {
    pub username: String,
    pub role: String,
    pub scopes: Vec<UserScope>,
    folder_ids: HashSet<String>,
    client_ids: HashSet<String>,
    sites: HashSet<String>,
    buildings: HashSet<String>,
    assigned_layout_ids: HashSet<String>,
    owned_layout_ids: HashSet<String>,
}

impl ScopeFilter {
    pub fn unrestricted(username: impl Into<String>, role: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            role: role.into(),
            scopes: Vec::new(),
            folder_ids: HashSet::new(),
            client_ids: HashSet::new(),
            sites: HashSet::new(),
            buildings: HashSet::new(),
            assigned_layout_ids: HashSet::new(),
            owned_layout_ids: HashSet::new(),
        }
    }

    pub fn is_unrestricted(&self) -> bool {
        self.role == "admin" || (self.role != "contributor" && self.scopes.is_empty())
    }

    pub fn allows_client(
        &self,
        client_id: &str,
        site: Option<&str>,
        building: Option<&str>,
    ) -> bool {
        if self.is_unrestricted() {
            return true;
        }
        if self.role == "contributor" && self.scopes.is_empty() {
            return false;
        }
        if self.client_ids.contains(client_id) {
            return true;
        }
        if site.is_some_and(|value| self.sites.contains(value)) {
            return true;
        }
        if building.is_some_and(|value| self.buildings.contains(value)) {
            return true;
        }
        false
    }

    pub fn allows_layout(
        &self,
        layout_id: &str,
        folder_id: Option<&str>,
        created_by: Option<&str>,
    ) -> bool {
        if self.is_unrestricted() {
            return true;
        }
        if created_by.is_some_and(|owner| owner == self.username)
            && (self.role == "contributor" || self.role == "layout-manager")
        {
            return true;
        }
        if self.role == "contributor" && self.scopes.is_empty() {
            return false;
        }
        if folder_id.is_some_and(|id| self.folder_ids.contains(id)) {
            return true;
        }
        self.assigned_layout_ids.contains(layout_id)
    }

    pub fn allows_folder(&self, folder_id: &str) -> bool {
        if self.is_unrestricted() {
            return true;
        }
        if self.role == "contributor" && self.scopes.is_empty() {
            return false;
        }
        if self.folder_ids.is_empty() {
            // Site, building, and client scopes do not hide the folder tree.
            // Layout visibility is decided per layout.
            return true;
        }
        self.folder_ids.contains(folder_id)
    }

    pub fn capabilities(&self) -> Vec<String> {
        ALL_CAPABILITIES
            .iter()
            .filter(|capability| role_has_capability(&self.role, capability))
            .map(|capability| (*capability).to_string())
            .collect()
    }
}

pub fn normalize_scope(scope: &UserScope) -> Result<UserScope, String> {
    let scope_type = scope.scope_type.trim().to_ascii_lowercase();
    if !SCOPE_TYPES.contains(&scope_type.as_str()) {
        return Err("scope type must be site, building, layout_folder, or client".into());
    }
    let value = scope.value.trim().to_string();
    if value.is_empty() || value.len() > 128 || value.chars().any(|ch| ch.is_control()) {
        return Err("scope value is invalid".into());
    }
    Ok(UserScope { scope_type, value })
}

pub fn normalize_scopes(scopes: &[UserScope]) -> Result<Vec<UserScope>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for scope in scopes {
        let normalized = normalize_scope(scope)?;
        let key = (normalized.scope_type.clone(), normalized.value.clone());
        if seen.insert(key) {
            out.push(normalized);
        }
    }
    if out.len() > 256 {
        return Err("too many scopes".into());
    }
    Ok(out)
}

pub async fn load_filter(
    repository: &ClientRepository,
    principal: &AuthenticatedPrincipal,
) -> Result<ScopeFilter, String> {
    let store = repository.postgres_store();
    let scopes = store.list_user_scopes(&principal.username).await?;
    let mut filter = ScopeFilter::unrestricted(principal.username.clone(), principal.role.clone());
    filter.scopes = scopes.clone();
    if filter.is_unrestricted() {
        return Ok(filter);
    }
    for scope in &scopes {
        match scope.scope_type.as_str() {
            "client" => {
                filter.client_ids.insert(scope.value.clone());
            }
            "site" => {
                filter.sites.insert(scope.value.clone());
            }
            "building" => {
                filter.buildings.insert(scope.value.clone());
            }
            "layout_folder" => {
                filter.folder_ids.insert(scope.value.clone());
            }
            _ => {}
        }
    }
    if !filter.folder_ids.is_empty() {
        let folders = store.list_layout_folders().await?;
        expand_folder_ids(&mut filter.folder_ids, &folders);
    }
    let clients = repository.list_registered_clients_from_db().await?;
    let mut in_scope_clients = HashSet::new();
    for row in &clients {
        let site = row.22.as_deref();
        let building = row.23.as_deref();
        if filter.allows_client(&row.0, site, building) {
            in_scope_clients.insert(row.0.clone());
            if let Some(layout_id) = row.12.as_deref().filter(|id| !id.is_empty()) {
                filter.assigned_layout_ids.insert(layout_id.to_string());
            }
            if let Some(layout_id) = row.11.as_deref().filter(|id| !id.is_empty()) {
                filter.assigned_layout_ids.insert(layout_id.to_string());
            }
        }
    }
    let assigned = store.list_display_assigned_layouts().await?;
    for (client_id, layout_id) in assigned {
        if in_scope_clients.contains(&client_id) && !layout_id.is_empty() {
            filter.assigned_layout_ids.insert(layout_id);
        }
    }
    if filter.role == "contributor" || filter.role == "layout-manager" {
        filter.owned_layout_ids = store
            .list_layout_ids_created_by(&principal.username)
            .await?;
        for id in &filter.owned_layout_ids {
            filter.assigned_layout_ids.insert(id.clone());
        }
    }
    Ok(filter)
}

fn expand_folder_ids(folder_ids: &mut HashSet<String>, folders: &[crate::models::LayoutFolder]) {
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    for folder in folders {
        if let Some(parent) = folder.parent_id.as_deref() {
            children
                .entry(parent.to_string())
                .or_default()
                .push(folder.id.clone());
        }
    }
    let mut stack: Vec<String> = folder_ids.iter().cloned().collect();
    while let Some(id) = stack.pop() {
        if let Some(kids) = children.get(&id) {
            for kid in kids {
                if folder_ids.insert(kid.clone()) {
                    stack.push(kid.clone());
                }
            }
        }
    }
}

pub async fn filter_from_principal(
    repository: &ClientRepository,
    principal: Option<&AuthenticatedPrincipal>,
) -> Result<ScopeFilter, (StatusCode, String)> {
    let Some(principal) = principal else {
        return Ok(ScopeFilter::unrestricted("", "admin"));
    };
    load_filter(repository, principal).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })
}

pub fn deny_out_of_scope() -> (StatusCode, String) {
    (StatusCode::FORBIDDEN, OUT_OF_SCOPE.to_string())
}

pub async fn require_client_in_scope(
    repository: &ClientRepository,
    principal: Option<&AuthenticatedPrincipal>,
    client_id: &str,
) -> Result<ScopeFilter, (StatusCode, String)> {
    let filter = filter_from_principal(repository, principal).await?;
    if filter.is_unrestricted() {
        return Ok(filter);
    }
    let tags = repository
        .get_client_site_tags(client_id)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?;
    let Some((site, building)) = tags else {
        return Err((StatusCode::NOT_FOUND, "client not found".to_string()));
    };
    if filter.allows_client(client_id, site.as_deref(), building.as_deref()) {
        Ok(filter)
    } else {
        Err(deny_out_of_scope())
    }
}

pub async fn require_layout_in_scope(
    repository: &ClientRepository,
    principal: Option<&AuthenticatedPrincipal>,
    layout_id: &str,
) -> Result<ScopeFilter, (StatusCode, String)> {
    let filter = filter_from_principal(repository, principal).await?;
    if filter.is_unrestricted() {
        return Ok(filter);
    }
    let layout = repository.get_layout(layout_id).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    let Some(layout) = layout else {
        return Err((StatusCode::NOT_FOUND, "Layout not found".to_string()));
    };
    let created_by = repository
        .postgres_store()
        .get_layout_created_by(layout_id)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?;
    if filter.allows_layout(
        layout_id,
        layout.folder_id.as_deref(),
        created_by.as_deref(),
    ) {
        Ok(filter)
    } else {
        Err(deny_out_of_scope())
    }
}

fn reserved_client_segment(segment: &str) -> bool {
    matches!(
        segment,
        "discovered" | "virtual" | "search" | "register" | "assign-bulk" | "update-ring-bulk"
    )
}

fn client_id_from_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/api/clients/")?;
    let id = rest.split('/').next().unwrap_or("");
    if id.is_empty() || reserved_client_segment(id) {
        None
    } else {
        Some(id)
    }
}

fn layout_id_from_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/api/layouts/")?;
    let id = rest.split('/').next().unwrap_or("");
    if id.is_empty() {
        None
    } else {
        Some(id)
    }
}

fn is_player_layout_read(path: &str, method: &str) -> bool {
    if method != "GET" {
        return false;
    }
    if path.ends_with("/player") {
        return true;
    }
    if let Some(id) = layout_id_from_path(path) {
        return path == format!("/api/layouts/{id}");
    }
    false
}

/// After authentication, reject item and mutation requests that fall outside
/// the caller's scopes. List handlers still filter their own results.
pub async fn scope_guard(
    axum::extract::State(repository): axum::extract::State<ClientRepository>,
    req: Request,
    next: Next,
) -> Result<Response, (StatusCode, String)> {
    let path = req.uri().path().to_string();
    let method = req.method().as_str().to_string();
    let principal = req.extensions().get::<AuthenticatedPrincipal>().cloned();
    let Some(principal) = principal else {
        return Ok(next.run(req).await);
    };
    if principal.role == "admin" {
        return Ok(next.run(req).await);
    }
    if is_player_layout_read(&path, &method) {
        return Ok(next.run(req).await);
    }
    // Player config and command polls authenticate with the client token.
    if method == "GET"
        && (path.ends_with("/config")
            || path.ends_with("/command")
            || path.contains("/player-capability/")
            || path.ends_with("/displays")
            || path.ends_with("/addons")
            || path.contains("/addons/")
            || path.ends_with("/update-check")
            || path.ends_with("/admin-users"))
        && path.starts_with("/api/clients/")
    {
        return Ok(next.run(req).await);
    }

    if let Some(client_id) = client_id_from_path(&path) {
        require_client_in_scope(&repository, Some(&principal), client_id).await?;
    }
    if let Some(layout_id) = layout_id_from_path(&path) {
        if path.contains("/publish")
            || path.contains("/rollback")
            || method != "GET"
            || path.ends_with("/edit")
        {
            require_layout_in_scope(&repository, Some(&principal), layout_id).await?;
        } else if method == "GET" {
            require_layout_in_scope(&repository, Some(&principal), layout_id).await?;
        }
    }
    if path.starts_with("/api/schedules/") {
        let id = path.trim_start_matches("/api/schedules/");
        if !id.is_empty() && !id.contains('/') {
            let filter = filter_from_principal(&repository, Some(&principal)).await?;
            if !filter.is_unrestricted() {
                if let Ok(Some(entry)) = repository.postgres_store().get_schedule(id).await {
                    if !schedule_entry_in_scope(&repository, &filter, &entry).await? {
                        return Err(deny_out_of_scope());
                    }
                }
            }
        }
    }
    Ok(next.run(req).await)
}

pub async fn schedule_entry_in_scope(
    repository: &ClientRepository,
    filter: &ScopeFilter,
    entry: &crate::schedule::ScheduleEntry,
) -> Result<bool, (StatusCode, String)> {
    if filter.is_unrestricted() {
        return Ok(true);
    }
    if let Some(client_id) = entry
        .target_client
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return client_id_in_scope(repository, filter, client_id).await;
    }
    if let Some((client_id, _)) = entry.display.split_once(':') {
        return client_id_in_scope(repository, filter, client_id).await;
    }
    // Server-local display names are visible only to unrestricted users.
    Ok(false)
}

async fn client_id_in_scope(
    repository: &ClientRepository,
    filter: &ScopeFilter,
    client_id: &str,
) -> Result<bool, (StatusCode, String)> {
    let tags = repository
        .get_client_site_tags(client_id)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?;
    Ok(tags.is_some_and(|(site, building)| {
        filter.allows_client(client_id, site.as_deref(), building.as_deref())
    }))
}

pub async fn in_scope_client_ids(
    repository: &ClientRepository,
    filter: &ScopeFilter,
) -> Result<Vec<String>, String> {
    let rows = repository.list_registered_clients_from_db().await?;
    Ok(rows
        .into_iter()
        .filter(|row| filter.allows_client(&row.0, row.22.as_deref(), row.23.as_deref()))
        .map(|row| row.0)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scoped(role: &str, scopes: Vec<UserScope>) -> ScopeFilter {
        let mut filter = ScopeFilter::unrestricted("pat", role);
        filter.scopes = scopes.clone();
        for scope in scopes {
            match scope.scope_type.as_str() {
                "client" => {
                    filter.client_ids.insert(scope.value);
                }
                "site" => {
                    filter.sites.insert(scope.value);
                }
                "building" => {
                    filter.buildings.insert(scope.value);
                }
                "layout_folder" => {
                    filter.folder_ids.insert(scope.value);
                }
                _ => {}
            }
        }
        filter
    }

    #[test]
    fn unscoped_non_contributor_roles_stay_global() {
        for role in ["layout-manager", "operator", "viewer"] {
            let filter = ScopeFilter::unrestricted("pat", role);
            assert!(filter.is_unrestricted(), "{role}");
            assert!(filter.allows_client("any", Some("HQ"), Some("A")));
            assert!(filter.allows_layout("lay", None, None));
        }
    }

    #[test]
    fn admin_ignores_scopes() {
        let mut filter = scoped(
            "admin",
            vec![UserScope {
                scope_type: "site".into(),
                value: "HQ".into(),
            }],
        );
        filter.role = "admin".into();
        assert!(filter.is_unrestricted());
        assert!(filter.allows_client("other", Some("Annex"), None));
    }

    #[test]
    fn client_site_and_building_scopes_match_any() {
        let filter = scoped(
            "operator",
            vec![
                UserScope {
                    scope_type: "site".into(),
                    value: "HQ".into(),
                },
                UserScope {
                    scope_type: "client".into(),
                    value: "kiosk-9".into(),
                },
            ],
        );
        assert!(filter.allows_client("lobby", Some("HQ"), Some("A")));
        assert!(filter.allows_client("kiosk-9", Some("Annex"), None));
        assert!(!filter.allows_client("other", Some("Annex"), Some("B")));
        let building = scoped(
            "viewer",
            vec![UserScope {
                scope_type: "building".into(),
                value: "West".into(),
            }],
        );
        assert!(building.allows_client("c1", Some("HQ"), Some("West")));
        assert!(!building.allows_client("c1", Some("HQ"), Some("East")));
    }

    #[test]
    fn unscoped_contributor_only_sees_own_layouts() {
        let filter = ScopeFilter::unrestricted("casey", "contributor");
        assert!(!filter.is_unrestricted());
        assert!(!filter.allows_client("kiosk-1", Some("HQ"), None));
        assert!(filter.allows_layout("mine", None, Some("casey")));
        assert!(!filter.allows_layout("theirs", None, Some("other")));
    }

    #[test]
    fn folder_scope_and_assignment_open_layouts() {
        let mut filter = scoped(
            "layout-manager",
            vec![UserScope {
                scope_type: "layout_folder".into(),
                value: "folder-a".into(),
            }],
        );
        assert!(filter.allows_layout("in-folder", Some("folder-a"), None));
        assert!(!filter.allows_layout("elsewhere", Some("folder-b"), None));
        filter.assigned_layout_ids.insert("on-screen".into());
        assert!(filter.allows_layout("on-screen", Some("folder-b"), None));
        assert!(filter.allows_layout("draft", None, Some("pat")));
    }

    #[test]
    fn normalize_rejects_unknown_scope_types() {
        assert!(normalize_scope(&UserScope {
            scope_type: "region".into(),
            value: "x".into(),
        })
        .is_err());
        let ok = normalize_scope(&UserScope {
            scope_type: "Site".into(),
            value: " HQ ".into(),
        })
        .unwrap();
        assert_eq!(ok.scope_type, "site");
        assert_eq!(ok.value, "HQ");
    }
}

#[cfg(test)]
mod http_tests {
    use super::*;
    use crate::models::Layout;
    use crate::schedule::ScheduleEntry;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use ring::rand::SecureRandom;
    use serde_json::Value;
    use tower::ServiceExt;

    fn pin_test_auth() {
        static PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        let path = PATH.get_or_init(|| {
            let path = std::env::temp_dir().join(format!(
                "screentra-scope-signing-{}.key",
                std::process::id()
            ));
            if !path.exists() {
                let mut bytes = [0u8; 32];
                ring::rand::SystemRandom::new().fill(&mut bytes).unwrap();
                std::fs::write(
                    &path,
                    format!(
                        "{}\n",
                        base64::Engine::encode(
                            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                            bytes
                        )
                    ),
                )
                .unwrap();
            }
            path
        });
        std::env::set_var("SIGNAGE_SIGNING_KEY_FILE", path);
        std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
    }

    async fn session(repo: &ClientRepository, username: &str, role: &str) -> String {
        let auth = crate::auth::AuthState::from_env();
        let token = auth.issue_for(username, role);
        let now = chrono::Utc::now().to_rfc3339();
        crate::interactive_data::x(
            repo,
            "INSERT INTO users (id, username, display_name, role, password_hash, active, created_at, updated_at) VALUES (?1, ?2, ?2, ?3, 'x', true, ?4, ?4)",
            &[
                crate::interactive_data::DVal::t(username),
                crate::interactive_data::DVal::t(username),
                crate::interactive_data::DVal::t(role),
                crate::interactive_data::DVal::t(&now),
            ],
        )
        .await
        .unwrap();
        crate::interactive_data::x(
            repo,
            "INSERT INTO sessions (token, username, expires_at, revoked) VALUES (?1, ?2, ?3, false)",
            &[
                crate::interactive_data::DVal::t(&token),
                crate::interactive_data::DVal::t(username),
                crate::interactive_data::DVal::i(chrono::Utc::now().timestamp() + 3600),
            ],
        )
        .await
        .unwrap();
        token
    }

    async fn http(
        app: &axum::Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<&str>,
    ) -> (StatusCode, Value, String) {
        let mut req = Request::builder().method(method).uri(uri);
        if token.is_some() || body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let res = app
            .clone()
            .oneshot(
                req.body(Body::from(body.unwrap_or("").to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value, text)
    }

    fn sample_layout(id: &str, name: &str, folder_id: Option<&str>) -> Layout {
        Layout {
            id: id.into(),
            name: name.into(),
            widgets: vec![],
            interactive: false,
            canvas_orientation: "landscape".into(),
            folder_id: folder_id.map(str::to_string),
            page_type: "single".into(),
            timing_mode: "global".into(),
            duration: 15,
            shuffle: false,
            items: vec![],
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
            data_capture: None,
            interactive_theme: None,
            kind: "signage".into(),
            publish_at: None,
            expires_at: None,
        }
    }

    async fn seed_fleet(repo: &ClientRepository) {
        let store = repo.postgres_store();
        store
            .save_layout_folder(&crate::models::LayoutFolder {
                id: "folder-hq".into(),
                name: "HQ".into(),
                parent_id: None,
                created_at: "2026-01-01T00:00:00Z".into(),
                updated_at: "2026-01-01T00:00:00Z".into(),
            })
            .await
            .unwrap();
        store
            .save_layout_folder(&crate::models::LayoutFolder {
                id: "folder-annex".into(),
                name: "Annex".into(),
                parent_id: None,
                created_at: "2026-01-01T00:00:00Z".into(),
                updated_at: "2026-01-01T00:00:00Z".into(),
            })
            .await
            .unwrap();
        store
            .save_layout(&sample_layout("layout-hq", "HQ Board", Some("folder-hq")))
            .await
            .unwrap();
        store
            .save_layout(&sample_layout(
                "layout-annex",
                "Annex Board",
                Some("folder-annex"),
            ))
            .await
            .unwrap();
        store
            .set_layout_created_by_if_empty("layout-hq", "other")
            .await
            .unwrap();
        store
            .set_layout_created_by_if_empty("layout-annex", "other")
            .await
            .unwrap();
        let db = store.db().await.unwrap();
        db.execute(
            "INSERT INTO clients (id, name, address, role, last_seen, enrolled, site, building, assigned_layout_id) VALUES ('kiosk-hq','HQ Kiosk','127.0.0.1','player','2026-01-01T00:00:00Z', true, 'HQ', 'West', 'layout-hq')",
            &[],
        )
        .await
        .unwrap();
        db.execute(
            "INSERT INTO clients (id, name, address, role, last_seen, enrolled, site, building, assigned_layout_id) VALUES ('kiosk-annex','Annex Kiosk','127.0.0.1','player','2026-01-01T00:00:00Z', true, 'Annex', 'East', 'layout-annex')",
            &[],
        )
        .await
        .unwrap();
        store
            .create_schedule(&ScheduleEntry {
                id: "sched-hq".into(),
                display: "kiosk-hq:HDMI-1".into(),
                layout_id: "layout-hq".into(),
                layout_set_id: None,
                day_of_week: -1,
                day_windows: vec![],
                start_time: "08:00".into(),
                end_time: "17:00".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
                action: "switch_layout".into(),
                target_client: Some("kiosk-hq".into()),
                power_state: None,
                display_name: None,
                control_method: None,
                display_index: Some(0),
                brightness: None,
                contrast: None,
                end_action: "none".into(),
            })
            .await
            .unwrap();
        store
            .create_schedule(&ScheduleEntry {
                id: "sched-annex".into(),
                display: "kiosk-annex:HDMI-1".into(),
                layout_id: "layout-annex".into(),
                layout_set_id: None,
                day_of_week: -1,
                day_windows: vec![],
                start_time: "08:00".into(),
                end_time: "17:00".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
                action: "switch_layout".into(),
                target_client: Some("kiosk-annex".into()),
                power_state: None,
                display_name: None,
                control_method: None,
                display_index: Some(0),
                brightness: None,
                contrast: None,
                end_action: "none".into(),
            })
            .await
            .unwrap();
    }

    async fn scoped_user(
        repo: &ClientRepository,
        username: &str,
        role: &str,
        scopes: &[UserScope],
    ) -> String {
        let token = session(repo, username, role).await;
        repo.postgres_store()
            .replace_user_scopes(username, scopes)
            .await
            .unwrap();
        token
    }

    fn ids(value: &Value) -> Vec<String> {
        value
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|item| {
                item.get("id")
                    .and_then(|id| id.as_str())
                    .map(str::to_string)
            })
            .collect()
    }

    #[tokio::test]
    async fn migration_creates_user_scopes_and_layout_created_by() {
        let repo = crate::test_db::repo().await;
        let db = repo.postgres_store();
        let versions: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query(
                "SELECT version FROM schema_migrations ORDER BY version",
                &[],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert!(versions.iter().any(|version| version == "0042_user_scopes"));
        let tables: i64 = db
            .db()
            .await
            .unwrap()
            .query_one(
                "SELECT count(*) FROM information_schema.tables WHERE table_name='user_scopes'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(tables, 1);
        let columns: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query(
                "SELECT column_name FROM information_schema.columns WHERE table_name='layouts' AND column_name='created_by'",
                &[],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(columns, vec!["created_by".to_string()]);
    }

    #[tokio::test]
    async fn unscoped_users_keep_global_lists() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed_fleet(&repo).await;
        let token = session(&repo, "global-viewer", "viewer").await;
        let app = crate::api::router(state);
        let (status, clients, _) = http(&app, "GET", "/api/clients", Some(&token), None).await;
        assert_eq!(status, StatusCode::OK);
        let client_ids = ids(&clients);
        assert!(client_ids.contains(&"kiosk-hq".into()));
        assert!(client_ids.contains(&"kiosk-annex".into()));
        let (status, layouts, _) = http(&app, "GET", "/api/layouts", Some(&token), None).await;
        assert_eq!(status, StatusCode::OK);
        let layout_ids = ids(&layouts);
        assert!(layout_ids.contains(&"layout-hq".into()));
        assert!(layout_ids.contains(&"layout-annex".into()));
    }

    #[tokio::test]
    async fn scoped_roles_filter_lists_items_and_mutations() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed_fleet(&repo).await;
        let app = crate::api::router(state);

        let cases = [
            (
                "lm-site",
                "layout-manager",
                UserScope {
                    scope_type: "site".into(),
                    value: "HQ".into(),
                },
            ),
            (
                "op-building",
                "operator",
                UserScope {
                    scope_type: "building".into(),
                    value: "West".into(),
                },
            ),
            (
                "view-client",
                "viewer",
                UserScope {
                    scope_type: "client".into(),
                    value: "kiosk-hq".into(),
                },
            ),
            (
                "lm-folder",
                "layout-manager",
                UserScope {
                    scope_type: "layout_folder".into(),
                    value: "folder-hq".into(),
                },
            ),
        ];

        for (username, role, scope) in cases {
            let token = scoped_user(&repo, username, role, &[scope.clone()]).await;
            let (status, clients, text) =
                http(&app, "GET", "/api/clients", Some(&token), None).await;
            assert_eq!(status, StatusCode::OK, "{username} {text}");
            let client_ids = ids(&clients);
            if scope.scope_type == "layout_folder" {
                // Folder scopes do not hide clients; layout visibility is separate.
            } else {
                assert!(
                    client_ids.contains(&"kiosk-hq".into()),
                    "{username} {client_ids:?}"
                );
                assert!(
                    !client_ids.contains(&"kiosk-annex".into()),
                    "{username} {client_ids:?}"
                );
                let (status, _, _) = http(
                    &app,
                    "GET",
                    "/api/clients/kiosk-annex/prefetch",
                    Some(&token),
                    None,
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{username} prefetch");
            }

            let (status, layouts, text) =
                http(&app, "GET", "/api/layouts", Some(&token), None).await;
            assert_eq!(status, StatusCode::OK, "{username} {text}");
            let layout_ids = ids(&layouts);
            if scope.scope_type == "layout_folder" {
                assert!(
                    layout_ids.contains(&"layout-hq".into()),
                    "{username} {layout_ids:?}"
                );
                assert!(
                    !layout_ids.contains(&"layout-annex".into()),
                    "{username} {layout_ids:?}"
                );
            } else {
                assert!(
                    layout_ids.contains(&"layout-hq".into()),
                    "{username} {layout_ids:?}"
                );
                assert!(
                    !layout_ids.contains(&"layout-annex".into()),
                    "{username} {layout_ids:?}"
                );
            }
            let (status, _, _) = http(
                &app,
                "GET",
                "/api/layouts/layout-annex/edit",
                Some(&token),
                None,
            )
            .await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{username} edit out of scope"
            );

            if role == "operator" {
                let (status, _, _) = http(
                    &app,
                    "POST",
                    "/api/clients/kiosk-annex/command",
                    Some(&token),
                    Some(r#"{"action":"nudge"}"#),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{username} command");
                let (status, _, _) = http(
                    &app,
                    "PUT",
                    "/api/clients/kiosk-annex/assignment",
                    Some(&token),
                    Some(r#"{"layout_id":"layout-hq"}"#),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{username} assign");
                let (status, schedules, _) =
                    http(&app, "GET", "/api/schedules", Some(&token), None).await;
                assert_eq!(status, StatusCode::OK);
                let schedule_ids = ids(&schedules);
                assert!(
                    schedule_ids.contains(&"sched-hq".into()),
                    "{schedule_ids:?}"
                );
                assert!(
                    !schedule_ids.contains(&"sched-annex".into()),
                    "{schedule_ids:?}"
                );
                let (status, _, _) = http(
                    &app,
                    "GET",
                    "/api/schedules/sched-annex",
                    Some(&token),
                    None,
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN);
            }
            if role == "layout-manager" {
                let (status, _, text) = http(
                    &app,
                    "PUT",
                    "/api/layouts/layout-annex",
                    Some(&token),
                    Some(r#"{"id":"layout-annex","name":"Nope","widgets":[]}"#),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
            }
        }
    }

    #[tokio::test]
    async fn contributor_restrictions_and_publish_message() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed_fleet(&repo).await;
        let unscoped = session(&repo, "casey", "contributor").await;
        let scoped = scoped_user(
            &repo,
            "riley",
            "contributor",
            &[UserScope {
                scope_type: "layout_folder".into(),
                value: "folder-hq".into(),
            }],
        )
        .await;
        let app = crate::api::router(state);

        let (status, layouts, _) = http(&app, "GET", "/api/layouts", Some(&unscoped), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            ids(&layouts).is_empty(),
            "unscoped contributor starts with no owned layouts"
        );

        let (status, created, text) = http(
            &app,
            "POST",
            "/api/layouts",
            Some(&unscoped),
            Some(r#"{"id":"casey-draft","name":"Casey Draft","widgets":[],"kind":"signage"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(created["id"], "casey-draft");
        let (status, layouts, _) = http(&app, "GET", "/api/layouts", Some(&unscoped), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ids(&layouts), vec!["casey-draft".to_string()]);

        let (status, _, text) = http(
            &app,
            "POST",
            "/api/layouts/casey-draft/publish",
            Some(&unscoped),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
        assert!(text.contains("F13"), "{text}");

        let (status, _, _) = http(
            &app,
            "PUT",
            "/api/clients/kiosk-hq/assignment",
            Some(&unscoped),
            Some(r#"{"layout_id":"casey-draft"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, layouts, _) = http(&app, "GET", "/api/layouts", Some(&scoped), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(ids(&layouts).contains(&"layout-hq".into()));
        assert!(!ids(&layouts).contains(&"layout-annex".into()));
        let (status, _, _) = http(
            &app,
            "PUT",
            "/api/layouts/layout-hq",
            Some(&scoped),
            Some(r#"{"id":"layout-hq","name":"HQ Board","widgets":[],"folder_id":"folder-hq"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn scoped_operator_emergency_all_expands_to_in_scope_clients() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed_fleet(&repo).await;
        let token = scoped_user(
            &repo,
            "site-op",
            "operator",
            &[UserScope {
                scope_type: "site".into(),
                value: "HQ".into(),
            }],
        )
        .await;
        let app = crate::api::router(state);
        let (status, created, text) = http(
            &app,
            "POST",
            "/api/emergency/alerts",
            Some(&token),
            Some(r#"{"template":"lockdown","target_scope":"all"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(created["target_scope"], "clients");
        let alert_id = created["id"].as_str().unwrap();
        let (status, board, text) = http(
            &app,
            "GET",
            &format!("/api/emergency/alerts/{alert_id}/status"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let screens = board["screens"].as_array().cloned().unwrap_or_default();
        assert!(screens
            .iter()
            .all(|screen| screen["client_id"] == "kiosk-hq"));
        let (status, _, text) = http(
            &app,
            "POST",
            "/api/emergency/alerts",
            Some(&token),
            Some(
                r#"{"template":"lockdown","target_scope":"clients","client_ids":["kiosk-annex"]}"#,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
        let (status, _, text) = http(
            &app,
            "POST",
            &format!("/api/emergency/alerts/{alert_id}/clear"),
            Some(&token),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
    }

    #[tokio::test]
    async fn me_payload_and_scope_audit() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        let admin = session(&repo, "ada.admin", "admin").await;
        let viewer = scoped_user(
            &repo,
            "site-view",
            "viewer",
            &[UserScope {
                scope_type: "site".into(),
                value: "HQ".into(),
            }],
        )
        .await;
        let app = crate::api::router(state.clone());
        let (status, me, text) = http(&app, "GET", "/api/me", Some(&viewer), None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(me["username"], "site-view");
        assert_eq!(me["role"], "viewer");
        assert_eq!(me["unrestricted"], false);
        assert_eq!(me["scopes"][0]["type"], "site");
        assert_eq!(me["scopes"][0]["value"], "HQ");
        assert!(me["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "viewer"));
        assert!(!me["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "manage_users"));

        let (status, created, text) = http(
            &app,
            "POST",
            "/api/users",
            Some(&admin),
            Some(r#"{"username":"pat.scope","role":"operator","password":"password1","scopes":[{"type":"client","value":"kiosk-hq"}]}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(created["scopes"][0]["type"], "client");
        let events = repo.list_audit_events(20).await.unwrap();
        assert!(
            events.iter().any(|event| event.event_type == "user.scopes"
                && event.target.as_deref() == Some("pat.scope")),
            "{events:?}"
        );
        let (status, admin_me, _) = http(&app, "GET", "/api/me", Some(&admin), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(admin_me["unrestricted"], true);
        assert!(admin_me["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "manage_users"));
    }
}
