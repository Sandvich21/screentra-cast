//! Layout approval workflow (Phase 4 F13).
//!
//! Approvals stay in core. Matching is OR: a layout needs approval when any
//! matching setting has `require_approval = true`. Settings match `global`,
//! the layout folder or any ancestor folder, or a client/display the layout
//! is assigned to (client id, site tag, or building tag).
//!
//! A contributor publish always becomes an approval request, even when no
//! setting requires one. Other non-admin publishers queue only when a setting
//! matches. Admin publishes directly unless `request_approval` is set.
//!
//! A new submit supersedes every pending request for that layout, so the
//! queue holds one candidate snapshot. Submitters may withdraw their own
//! pending request. Layout-managers cannot approve their own request; admin
//! can. Approve publishes the submitted snapshot through
//! `publish_layout_revision` (`published_by` is the approver). If the draft
//! changed after submit, the snapshot is still published as submitted.

use std::collections::{HashMap, HashSet};

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json as AxumJson, Response},
    Extension,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::api::ClientRepository;
use crate::middleware::AuthenticatedPrincipal;
use crate::models::{Layout, LayoutFolder};
use crate::scope::{self, ScopeFilter};

pub const APPROVAL_SCOPE_TYPES: &[&str] =
    &["global", "site", "building", "layout_folder", "client"];
pub const GLOBAL_SCOPE_VALUE: &str = "*";
pub const STATUSES: &[&str] = &["pending", "approved", "rejected", "withdrawn", "superseded"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalSetting {
    pub scope_type: String,
    pub scope_value: String,
    pub require_approval: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub layout_id: String,
    pub revision_snapshot: Value,
    pub note: Option<String>,
    pub submitted_by: String,
    pub submitted_at: String,
    pub status: String,
    pub decided_by: Option<String>,
    pub decided_at: Option<String>,
    pub comment: Option<String>,
    pub published_revision_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct ApprovalListQuery {
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ApprovalSettingsPayload {
    #[serde(default)]
    pub settings: Vec<ApprovalSetting>,
}

#[derive(Debug, Deserialize)]
pub struct DecisionPayload {
    #[serde(default)]
    pub comment: Option<String>,
}

pub fn reserved_layout_segment(segment: &str) -> bool {
    matches!(segment, "approvals" | "approval-settings")
}

pub fn can_approve(role: &str) -> bool {
    role == "admin" || role == "layout-manager"
}

/// Roles that already see the Approvals nav item.
pub fn can_use_approvals_page(role: &str) -> bool {
    crate::middleware::role_has_capability(role, "approve_layouts")
        || crate::middleware::role_has_capability(role, "submit_layout_approval")
        || crate::middleware::role_has_capability(role, "manage_layouts")
}

/// True when any setting requires approval, or any pending request exists.
pub async fn approvals_enabled(repository: &ClientRepository) -> Result<bool, String> {
    let store = repository.postgres_store();
    if store.any_layout_approval_required().await? {
        return Ok(true);
    }
    Ok(!store.list_pending_layout_approval_layout_ids().await?.is_empty())
}

/// Whether this caller should see the Approvals page.
///
/// Settings that require approval make the page visible to every role that
/// can use it. Pending requests stay visible to callers who can see that
/// layout, even when no setting requires approval.
pub async fn approvals_visible(
    repository: &ClientRepository,
    principal: &AuthenticatedPrincipal,
) -> Result<bool, String> {
    if !can_use_approvals_page(&principal.role) {
        return Ok(false);
    }
    let store = repository.postgres_store();
    if store.any_layout_approval_required().await? {
        return Ok(true);
    }
    let pending = store.list_pending_layout_approval_layout_ids().await?;
    if pending.is_empty() {
        return Ok(false);
    }
    let filter = scope::load_filter(repository, principal).await?;
    for layout_id in pending {
        if layout_visible(repository, &filter, &layout_id).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

fn internal() -> (StatusCode, String) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Internal server error".to_string(),
    )
}

pub fn normalize_setting(setting: &ApprovalSetting) -> Result<ApprovalSetting, String> {
    let scope_type = setting.scope_type.trim().to_ascii_lowercase();
    if !APPROVAL_SCOPE_TYPES.contains(&scope_type.as_str()) {
        return Err("scope type must be global, site, building, layout_folder, or client".into());
    }
    let mut scope_value = setting.scope_value.trim().to_string();
    if scope_type == "global" {
        if scope_value.is_empty() {
            scope_value = GLOBAL_SCOPE_VALUE.to_string();
        }
    } else if scope_value.is_empty()
        || scope_value.len() > 128
        || scope_value.chars().any(|ch| ch.is_control())
    {
        return Err("scope value is invalid".into());
    }
    if scope_value.len() > 128 || scope_value.chars().any(|ch| ch.is_control()) {
        return Err("scope value is invalid".into());
    }
    Ok(ApprovalSetting {
        scope_type,
        scope_value,
        require_approval: setting.require_approval,
    })
}

pub fn normalize_settings(settings: &[ApprovalSetting]) -> Result<Vec<ApprovalSetting>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for setting in settings {
        let normalized = normalize_setting(setting)?;
        let key = (
            normalized.scope_type.clone(),
            normalized.scope_value.clone(),
        );
        if seen.insert(key) {
            out.push(normalized);
        }
    }
    if out.len() > 512 {
        return Err("too many approval settings".into());
    }
    Ok(out)
}

fn folder_lineage(folder_id: Option<&str>, folders: &[LayoutFolder]) -> HashSet<String> {
    let mut by_id: HashMap<&str, &LayoutFolder> = HashMap::new();
    for folder in folders {
        by_id.insert(folder.id.as_str(), folder);
    }
    let mut lineage = HashSet::new();
    let mut current = folder_id.map(str::to_string);
    while let Some(id) = current {
        if !lineage.insert(id.clone()) {
            break;
        }
        current = by_id
            .get(id.as_str())
            .and_then(|folder| folder.parent_id.clone());
    }
    lineage
}

/// True when any matching setting requires approval for this layout.
pub async fn approval_required_for_layout(
    repository: &ClientRepository,
    layout: &Layout,
) -> Result<bool, String> {
    let store = repository.postgres_store();
    let settings = store.list_layout_approval_settings().await?;
    if settings.iter().all(|setting| !setting.require_approval) {
        return Ok(false);
    }
    let folders = store.list_layout_folders().await?;
    let lineage = folder_lineage(layout.folder_id.as_deref(), &folders);
    let assigned = store.list_layout_assignment_targets(&layout.id).await?;
    for setting in settings.iter().filter(|setting| setting.require_approval) {
        match setting.scope_type.as_str() {
            "global" => return Ok(true),
            "layout_folder" if lineage.contains(&setting.scope_value) => return Ok(true),
            "client"
                if assigned
                    .iter()
                    .any(|(client_id, _, _)| client_id == &setting.scope_value) =>
            {
                return Ok(true)
            }
            "site"
                if assigned
                    .iter()
                    .any(|(_, site, _)| site.as_deref() == Some(setting.scope_value.as_str())) =>
            {
                return Ok(true)
            }
            "building"
                if assigned.iter().any(|(_, _, building)| {
                    building.as_deref() == Some(setting.scope_value.as_str())
                }) =>
            {
                return Ok(true)
            }
            _ => {}
        }
    }
    Ok(false)
}

pub fn should_queue_publish(role: &str, required: bool, request_approval: bool) -> bool {
    if role == "contributor" {
        return true;
    }
    if role == "admin" {
        return request_approval;
    }
    required
}

fn snapshot_value(layout: &Layout) -> Result<Value, String> {
    serde_json::to_value(layout).map_err(|error| format!("encode approval snapshot: {error}"))
}

fn layout_from_snapshot(snapshot: &Value) -> Result<Layout, String> {
    serde_json::from_value(snapshot.clone())
        .map_err(|error| format!("decode approval snapshot: {error}"))
}

fn comparable_layout(layout: &Layout) -> Value {
    let mut value = serde_json::to_value(layout).unwrap_or(Value::Null);
    if let Some(object) = value.as_object_mut() {
        object.remove("updated_at");
        object.remove("created_at");
    }
    value
}

pub fn draft_changed_since_snapshot(current: &Layout, snapshot: &Layout) -> bool {
    comparable_layout(current) != comparable_layout(snapshot)
}

async fn audit(
    repository: &ClientRepository,
    principal: Option<&AuthenticatedPrincipal>,
    event_type: &str,
    target: &str,
    outcome: &str,
    detail: Value,
) {
    let actor = principal.map(|p| p.username.as_str());
    let role = principal.map(|p| p.role.as_str());
    let _ = repository
        .record_audit_event(
            actor,
            role,
            event_type,
            Some(target),
            outcome,
            Some(&detail.to_string()),
            &now(),
        )
        .await;
}

async fn layout_visible(
    repository: &ClientRepository,
    filter: &ScopeFilter,
    layout_id: &str,
) -> Result<bool, String> {
    if filter.is_unrestricted() {
        return Ok(true);
    }
    let layout = repository.get_layout(layout_id).await?;
    let Some(layout) = layout else {
        return Ok(false);
    };
    let created_by = repository
        .postgres_store()
        .get_layout_created_by(layout_id)
        .await?;
    Ok(filter.allows_layout(
        layout_id,
        layout.folder_id.as_deref(),
        created_by.as_deref(),
    ))
}

pub async fn queue_publish(
    repository: &ClientRepository,
    principal: Option<&AuthenticatedPrincipal>,
    layout: &Layout,
    note: Option<&str>,
) -> Result<Response, (StatusCode, String)> {
    let submitted_by = principal
        .map(|p| p.username.clone())
        .unwrap_or_else(|| "unknown".to_string());
    let snapshot = snapshot_value(layout).map_err(|_| internal())?;
    let store = repository.postgres_store();
    let superseded = store
        .supersede_pending_layout_approvals(&layout.id, &submitted_by, &now())
        .await
        .map_err(|_| internal())?;
    let request = ApprovalRequest {
        id: Uuid::new_v4().to_string(),
        layout_id: layout.id.clone(),
        revision_snapshot: snapshot,
        note: note.map(str::to_string),
        submitted_by: submitted_by.clone(),
        submitted_at: now(),
        status: "pending".into(),
        decided_by: None,
        decided_at: None,
        comment: None,
        published_revision_id: None,
    };
    store
        .insert_layout_approval_request(&request)
        .await
        .map_err(|_| internal())?;
    audit(
        repository,
        principal,
        "layout.approval.submit",
        &request.id,
        "success",
        json!({
            "layout_id": layout.id,
            "submitted_by": submitted_by,
            "superseded": superseded,
            "note": note,
        }),
    )
    .await;
    Ok((
        StatusCode::ACCEPTED,
        AxumJson(json!({
            "queued": true,
            "request": request,
            "superseded": superseded,
        })),
    )
        .into_response())
}

pub async fn list_approvals(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<AuthenticatedPrincipal>>,
    Query(query): Query<ApprovalListQuery>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    if let Some(status) = query.status.as_deref() {
        if !STATUSES.contains(&status) {
            return Err((
                StatusCode::BAD_REQUEST,
                "status must be pending, approved, rejected, withdrawn, or superseded".into(),
            ));
        }
    }
    let filter =
        scope::filter_from_principal(&repository, principal.as_ref().map(|Extension(p)| p)).await?;
    let requests = repository
        .postgres_store()
        .list_layout_approval_requests(query.status.as_deref())
        .await
        .map_err(|_| internal())?;
    let mut visible = Vec::new();
    for request in requests {
        if layout_visible(&repository, &filter, &request.layout_id)
            .await
            .map_err(|_| internal())?
        {
            visible.push(request);
        }
    }
    let pending_count = visible
        .iter()
        .filter(|request| request.status == "pending")
        .count();
    Ok(AxumJson(json!({
        "requests": visible,
        "pending_count": pending_count,
    })))
}

pub async fn get_approval(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<AuthenticatedPrincipal>>,
    Path(id): Path<String>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let request = repository
        .postgres_store()
        .get_layout_approval_request(&id)
        .await
        .map_err(|_| internal())?
        .ok_or((StatusCode::NOT_FOUND, "Approval request not found".into()))?;
    let filter =
        scope::filter_from_principal(&repository, principal.as_ref().map(|Extension(p)| p)).await?;
    if !layout_visible(&repository, &filter, &request.layout_id)
        .await
        .map_err(|_| internal())?
    {
        return Err(scope::deny_out_of_scope());
    }
    let snapshot_layout = layout_from_snapshot(&request.revision_snapshot).ok();
    let published = repository
        .get_published_layout(&request.layout_id)
        .await
        .map_err(|_| internal())?;
    let published_value = published
        .as_ref()
        .and_then(|layout| serde_json::to_value(layout).ok())
        .unwrap_or(Value::Null);
    let diff = crate::interactive_data::diff_layouts(&published_value, &request.revision_snapshot);
    let current = repository
        .get_layout(&request.layout_id)
        .await
        .map_err(|_| internal())?;
    let layout_changed = match (current.as_ref(), snapshot_layout.as_ref()) {
        (Some(current), Some(snapshot)) => draft_changed_since_snapshot(current, snapshot),
        _ => false,
    };
    Ok(AxumJson(json!({
        "request": request,
        "snapshot": request.revision_snapshot,
        "published": published,
        "diff": diff,
        "layout_changed": layout_changed,
        "summary": {
            "layout_id": request.layout_id,
            "submitted_by": request.submitted_by,
            "status": request.status,
            "widget_count": request.revision_snapshot.get("widgets").and_then(Value::as_array).map(|w| w.len()).unwrap_or(0),
            "publish_at": request.revision_snapshot.get("publish_at"),
            "expires_at": request.revision_snapshot.get("expires_at"),
        }
    })))
}

async fn load_pending_for_decision(
    repository: &ClientRepository,
    principal: Option<&AuthenticatedPrincipal>,
    id: &str,
) -> Result<(ApprovalRequest, ScopeFilter), (StatusCode, String)> {
    let Some(principal) = principal else {
        return Err((StatusCode::UNAUTHORIZED, "auth required".into()));
    };
    if !can_approve(&principal.role) {
        return Err((
            StatusCode::FORBIDDEN,
            "approve_layouts capability required".into(),
        ));
    }
    let request = repository
        .postgres_store()
        .get_layout_approval_request(id)
        .await
        .map_err(|_| internal())?
        .ok_or((StatusCode::NOT_FOUND, "Approval request not found".into()))?;
    if request.status != "pending" {
        return Err((
            StatusCode::CONFLICT,
            "Approval request is no longer pending".into(),
        ));
    }
    let filter = scope::filter_from_principal(repository, Some(principal)).await?;
    if !layout_visible(repository, &filter, &request.layout_id)
        .await
        .map_err(|_| internal())?
    {
        return Err(scope::deny_out_of_scope());
    }
    Ok((request, filter))
}

pub async fn approve_approval(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<AuthenticatedPrincipal>>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<Response, (StatusCode, String)> {
    let principal_ref = principal.as_ref().map(|Extension(p)| p);
    let (request, _) = load_pending_for_decision(&repository, principal_ref, &id).await?;
    let actor = principal_ref.ok_or((StatusCode::UNAUTHORIZED, "auth required".into()))?;
    if actor.role != "admin" && actor.username == request.submitted_by {
        audit(
            &repository,
            Some(actor),
            "layout.approval.approve",
            &id,
            "failure",
            json!({"reason": "self-approval denied", "layout_id": request.layout_id}),
        )
        .await;
        return Err((
            StatusCode::FORBIDDEN,
            "Layout-managers cannot approve their own request".into(),
        ));
    }
    let comment = parse_optional_comment(&body)?;
    let snapshot = layout_from_snapshot(&request.revision_snapshot).map_err(|_| internal())?;
    if let Err(error) = crate::interactive_data::display::validate_publish(
        &repository,
        &snapshot,
        Some(actor.role.as_str()),
    )
    .await
    {
        return Ok(error.into_response());
    }
    if let Err(error) = crate::interactive_data::lookup::validate_publish(
        &repository,
        &snapshot,
        Some(actor.role.as_str()),
    )
    .await
    {
        return Ok(error.into_response());
    }
    let current = repository
        .get_layout(&request.layout_id)
        .await
        .map_err(|_| internal())?;
    let layout_changed = current
        .as_ref()
        .map(|layout| draft_changed_since_snapshot(layout, &snapshot))
        .unwrap_or(false);
    let note = format!(
        "Approved request {} submitted by {}{}",
        request.id,
        request.submitted_by,
        request
            .note
            .as_deref()
            .map(|note| format!(": {note}"))
            .unwrap_or_default()
    );
    let mut result = crate::api::publish_snapshot(
        &repository,
        &request.layout_id,
        &snapshot,
        Some(actor.username.as_str()),
        Some(&note),
        None,
    )
    .await?;
    repository
        .postgres_store()
        .set_layout_publish_window(
            &request.layout_id,
            snapshot.publish_at.as_deref(),
            snapshot.expires_at.as_deref(),
        )
        .await
        .map_err(|_| internal())?;
    let revision = result
        .get("revision")
        .and_then(Value::as_i64)
        .ok_or_else(internal)?;
    repository
        .postgres_store()
        .decide_layout_approval_request(
            &id,
            "approved",
            &actor.username,
            &now(),
            comment.as_deref(),
            Some(revision),
        )
        .await
        .map_err(|_| internal())?;
    audit(
        &repository,
        Some(actor),
        "layout.approval.approve",
        &id,
        "success",
        json!({
            "layout_id": request.layout_id,
            "submitted_by": request.submitted_by,
            "published_revision_id": revision,
            "layout_changed": layout_changed,
        }),
    )
    .await;
    result["queued"] = json!(false);
    result["request_id"] = json!(id);
    result["layout_changed"] = json!(layout_changed);
    result["published_snapshot"] = json!(true);
    if layout_changed {
        result["message"] = json!(
            "The layout changed after this request was submitted. The submitted snapshot was published."
        );
    }
    Ok(AxumJson(result).into_response())
}

pub async fn reject_approval(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<AuthenticatedPrincipal>>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let principal_ref = principal.as_ref().map(|Extension(p)| p);
    let (request, _) = load_pending_for_decision(&repository, principal_ref, &id).await?;
    let actor = principal_ref.ok_or((StatusCode::UNAUTHORIZED, "auth required".into()))?;
    let comment = parse_required_comment(&body)?;
    repository
        .postgres_store()
        .decide_layout_approval_request(
            &id,
            "rejected",
            &actor.username,
            &now(),
            Some(&comment),
            None,
        )
        .await
        .map_err(|_| internal())?;
    audit(
        &repository,
        Some(actor),
        "layout.approval.reject",
        &id,
        "success",
        json!({
            "layout_id": request.layout_id,
            "submitted_by": request.submitted_by,
            "comment": comment,
        }),
    )
    .await;
    let updated = repository
        .postgres_store()
        .get_layout_approval_request(&id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(internal)?;
    Ok(AxumJson(json!({ "request": updated })))
}

pub async fn withdraw_approval(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<AuthenticatedPrincipal>>,
    Path(id): Path<String>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let Some(Extension(actor)) = principal else {
        return Err((StatusCode::UNAUTHORIZED, "auth required".into()));
    };
    let request = repository
        .postgres_store()
        .get_layout_approval_request(&id)
        .await
        .map_err(|_| internal())?
        .ok_or((StatusCode::NOT_FOUND, "Approval request not found".into()))?;
    if request.status != "pending" {
        return Err((
            StatusCode::CONFLICT,
            "Approval request is no longer pending".into(),
        ));
    }
    if request.submitted_by != actor.username && actor.role != "admin" {
        return Err((
            StatusCode::FORBIDDEN,
            "Only the submitter can withdraw this request".into(),
        ));
    }
    let filter = scope::filter_from_principal(&repository, Some(&actor)).await?;
    if !layout_visible(&repository, &filter, &request.layout_id)
        .await
        .map_err(|_| internal())?
    {
        return Err(scope::deny_out_of_scope());
    }
    repository
        .postgres_store()
        .decide_layout_approval_request(&id, "withdrawn", &actor.username, &now(), None, None)
        .await
        .map_err(|_| internal())?;
    audit(
        &repository,
        Some(&actor),
        "layout.approval.withdraw",
        &id,
        "success",
        json!({
            "layout_id": request.layout_id,
            "submitted_by": request.submitted_by,
        }),
    )
    .await;
    let updated = repository
        .postgres_store()
        .get_layout_approval_request(&id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(internal)?;
    Ok(AxumJson(json!({ "request": updated })))
}

pub async fn get_approval_settings(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<AuthenticatedPrincipal>>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    require_admin(principal.as_ref().map(|Extension(p)| p))?;
    let settings = repository
        .postgres_store()
        .list_layout_approval_settings()
        .await
        .map_err(|_| internal())?;
    Ok(AxumJson(json!({ "settings": settings })))
}

pub async fn put_approval_settings(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<AuthenticatedPrincipal>>,
    AxumJson(payload): AxumJson<ApprovalSettingsPayload>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let actor = require_admin(principal.as_ref().map(|Extension(p)| p))?;
    let settings =
        normalize_settings(&payload.settings).map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    repository
        .postgres_store()
        .replace_layout_approval_settings(&settings)
        .await
        .map_err(|_| internal())?;
    audit(
        &repository,
        Some(actor),
        "layout.approval.settings",
        "layout_approval_settings",
        "success",
        json!({ "settings": settings }),
    )
    .await;
    Ok(AxumJson(json!({ "settings": settings })))
}

fn require_admin(
    principal: Option<&AuthenticatedPrincipal>,
) -> Result<&AuthenticatedPrincipal, (StatusCode, String)> {
    let Some(principal) = principal else {
        return Err((StatusCode::UNAUTHORIZED, "auth required".into()));
    };
    if principal.role != "admin" {
        return Err((StatusCode::FORBIDDEN, "Admin role required".into()));
    }
    Ok(principal)
}

fn parse_optional_comment(body: &[u8]) -> Result<Option<String>, (StatusCode, String)> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(None);
    }
    let payload: DecisionPayload = serde_json::from_slice(body)
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid approval request".into()))?;
    Ok(payload
        .comment
        .map(|comment| comment.trim().to_string())
        .filter(|comment| !comment.is_empty()))
}

fn parse_required_comment(body: &[u8]) -> Result<String, (StatusCode, String)> {
    let comment = parse_optional_comment(body)?;
    let Some(comment) = comment else {
        return Err((StatusCode::BAD_REQUEST, "Reject requires a comment".into()));
    };
    if comment.len() > 500 || comment.chars().any(|ch| ch.is_control()) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Comment must be 1-500 printable characters".into(),
        ));
    }
    Ok(comment)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ClientRepository;
    use crate::models::Widget;
    use crate::scope::UserScope;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use ring::rand::SecureRandom;
    use serde_json::Value;
    use tower::ServiceExt;

    fn pin_test_auth() {
        static PIN: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        PIN.get_or_init(|| {
            let path = std::env::temp_dir().join(format!(
                "screentra-approvals-test-signing-{}",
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
            std::env::set_var("SIGNAGE_SIGNING_KEY_FILE", path);
            std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
        });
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
            widgets: vec![Widget {
                id: format!("{id}-w1"),
                widget_type: crate::models::WidgetType::Text,
                x: 10.0,
                y: 10.0,
                w: 40.0,
                h: 20.0,
                z: 1,
                props: json!({"text": name}),
            }],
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
            publish_at: Some("2026-12-01T00:00:00Z".into()),
            expires_at: Some("2026-12-31T00:00:00Z".into()),
        }
    }

    async fn seed(repo: &ClientRepository) {
        let store = repo.postgres_store();
        store
            .save_layout_folder(&LayoutFolder {
                id: "folder-root".into(),
                name: "Root".into(),
                parent_id: None,
                created_at: "2026-01-01T00:00:00Z".into(),
                updated_at: "2026-01-01T00:00:00Z".into(),
            })
            .await
            .unwrap();
        store
            .save_layout_folder(&LayoutFolder {
                id: "folder-child".into(),
                name: "Child".into(),
                parent_id: Some("folder-root".into()),
                created_at: "2026-01-01T00:00:00Z".into(),
                updated_at: "2026-01-01T00:00:00Z".into(),
            })
            .await
            .unwrap();
        store
            .save_layout_folder(&LayoutFolder {
                id: "folder-other".into(),
                name: "Other".into(),
                parent_id: None,
                created_at: "2026-01-01T00:00:00Z".into(),
                updated_at: "2026-01-01T00:00:00Z".into(),
            })
            .await
            .unwrap();
        store
            .save_layout(&sample_layout(
                "layout-child",
                "Child Board",
                Some("folder-child"),
            ))
            .await
            .unwrap();
        store
            .save_layout(&sample_layout(
                "layout-other",
                "Other Board",
                Some("folder-other"),
            ))
            .await
            .unwrap();
        store
            .save_layout(&sample_layout("layout-free", "Free Board", None))
            .await
            .unwrap();
        store
            .set_layout_created_by_if_empty("layout-child", "casey")
            .await
            .unwrap();
        store
            .set_layout_created_by_if_empty("layout-other", "other")
            .await
            .unwrap();
        store
            .set_layout_created_by_if_empty("layout-free", "casey")
            .await
            .unwrap();
        let db = store.db().await.unwrap();
        db.execute(
            "INSERT INTO clients (id, name, address, role, last_seen, enrolled, site, building, assigned_layout_id) VALUES ('kiosk-hq','HQ Kiosk','127.0.0.1','player','2026-01-01T00:00:00Z', true, 'HQ', 'West', 'layout-child')",
            &[],
        )
        .await
        .unwrap();
        db.execute(
            "INSERT INTO clients (id, name, address, role, last_seen, enrolled, site, building, assigned_layout_id) VALUES ('kiosk-annex','Annex Kiosk','127.0.0.1','player','2026-01-01T00:00:00Z', true, 'Annex', 'East', 'layout-other')",
            &[],
        )
        .await
        .unwrap();
    }

    async fn set_required(repo: &ClientRepository, scope_type: &str, scope_value: &str) {
        repo.postgres_store()
            .replace_layout_approval_settings(&[ApprovalSetting {
                scope_type: scope_type.into(),
                scope_value: scope_value.into(),
                require_approval: true,
            }])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn migration_creates_layout_approval_tables() {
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
        assert!(versions
            .iter()
            .any(|version| version == "0043_layout_approvals"));
        let tables: i64 = db
            .db()
            .await
            .unwrap()
            .query_one(
                "SELECT count(*) FROM information_schema.tables WHERE table_name IN ('layout_approval_settings','layout_approval_requests')",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(tables, 2);
        let indexes: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query(
                "SELECT indexname FROM pg_indexes WHERE tablename='layout_approval_requests' ORDER BY indexname",
                &[],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert!(indexes.iter().any(|name| name.contains("status")));
        assert!(indexes.iter().any(|name| name.contains("layout_id")));
    }

    #[tokio::test]
    async fn matching_covers_folder_ancestors_clients_and_global() {
        let repo = crate::test_db::repo().await;
        seed(&repo).await;
        let child = repo.get_layout("layout-child").await.unwrap().unwrap();
        let other = repo.get_layout("layout-other").await.unwrap().unwrap();
        let free = repo.get_layout("layout-free").await.unwrap().unwrap();

        assert!(!approval_required_for_layout(&repo, &child).await.unwrap());

        set_required(&repo, "layout_folder", "folder-root").await;
        assert!(approval_required_for_layout(&repo, &child).await.unwrap());
        assert!(!approval_required_for_layout(&repo, &other).await.unwrap());

        set_required(&repo, "client", "kiosk-hq").await;
        assert!(approval_required_for_layout(&repo, &child).await.unwrap());
        assert!(!approval_required_for_layout(&repo, &other).await.unwrap());

        set_required(&repo, "site", "HQ").await;
        assert!(approval_required_for_layout(&repo, &child).await.unwrap());
        assert!(!approval_required_for_layout(&repo, &free).await.unwrap());

        set_required(&repo, "building", "West").await;
        assert!(approval_required_for_layout(&repo, &child).await.unwrap());
        assert!(!approval_required_for_layout(&repo, &other).await.unwrap());

        set_required(&repo, "global", "*").await;
        assert!(approval_required_for_layout(&repo, &free).await.unwrap());
        assert!(approval_required_for_layout(&repo, &other).await.unwrap());
    }

    #[tokio::test]
    async fn contributor_publish_creates_request_and_admin_bypasses() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed(&repo).await;
        let contributor = session(&repo, "casey", "contributor").await;
        let admin = session(&repo, "ada.admin", "admin").await;
        let manager = session(&repo, "morgan", "layout-manager").await;
        let app = crate::api::router(state);

        let (status, body, text) = http(
            &app,
            "POST",
            "/api/layouts/layout-free/publish",
            Some(&contributor),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        assert_eq!(body["queued"], true);
        assert_eq!(body["request"]["status"], "pending");
        assert_eq!(body["request"]["submitted_by"], "casey");
        assert_eq!(
            body["request"]["revision_snapshot"]["publish_at"],
            "2026-12-01T00:00:00Z"
        );
        assert!(repo
            .list_layout_revisions("layout-free")
            .await
            .unwrap()
            .is_empty());

        let (status, published, text) = http(
            &app,
            "POST",
            "/api/layouts/layout-other/publish",
            Some(&admin),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(published["revision"], 1);

        let (status, published, text) = http(
            &app,
            "POST",
            "/api/layouts/layout-child/publish",
            Some(&manager),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(published["revision"], 1);
    }

    #[tokio::test]
    async fn required_setting_queues_layout_manager_publish() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed(&repo).await;
        set_required(&repo, "global", "*").await;
        let manager = session(&repo, "morgan", "layout-manager").await;
        let admin = session(&repo, "ada.admin", "admin").await;
        let app = crate::api::router(state);

        let (status, body, text) = http(
            &app,
            "POST",
            "/api/layouts/layout-free/publish",
            Some(&manager),
            Some(r#"{"note":"please review"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        assert_eq!(body["request"]["note"], "please review");

        let (status, published, text) = http(
            &app,
            "POST",
            "/api/layouts/layout-other/publish",
            Some(&admin),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(published["revision"], 1);

        let (status, queued, text) = http(
            &app,
            "POST",
            "/api/layouts/layout-child/publish",
            Some(&admin),
            Some(r#"{"request_approval":true}"#),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        assert_eq!(queued["queued"], true);
    }

    #[tokio::test]
    async fn approve_publishes_snapshot_with_audit_and_expiry() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed(&repo).await;
        let contributor = session(&repo, "casey", "contributor").await;
        let admin = session(&repo, "ada.admin", "admin").await;
        let app = crate::api::router(state.clone());

        let (status, queued, text) = http(
            &app,
            "POST",
            "/api/layouts/layout-free/publish",
            Some(&contributor),
            Some(r#"{"note":"first cut"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        let request_id = queued["request"]["id"].as_str().unwrap().to_string();

        let mut changed = repo.get_layout("layout-free").await.unwrap().unwrap();
        changed.name = "Changed after submit".into();
        changed.widgets[0].props = json!({"text": "changed"});
        changed.updated_at = "2026-12-28T00:00:00Z".into();
        repo.save_layout(&changed).await.unwrap();

        let (status, approved, text) = http(
            &app,
            "POST",
            &format!("/api/layouts/approvals/{request_id}/approve"),
            Some(&admin),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(approved["layout_changed"], true);
        assert_eq!(approved["revision"], 1);
        let revisions = repo.list_layout_revisions("layout-free").await.unwrap();
        assert_eq!(revisions.len(), 1);
        assert_eq!(revisions[0].snapshot.name, "Free Board");
        assert_eq!(revisions[0].snapshot.widgets[0].props["text"], "Free Board");
        assert_eq!(
            revisions[0].snapshot.publish_at.as_deref(),
            Some("2026-12-01T00:00:00Z")
        );
        assert_eq!(
            revisions[0].snapshot.expires_at.as_deref(),
            Some("2026-12-31T00:00:00Z")
        );
        assert_eq!(revisions[0].published_by.as_deref(), Some("ada.admin"));
        let stored = repo.get_layout("layout-free").await.unwrap().unwrap();
        assert_eq!(stored.publish_at.as_deref(), Some("2026-12-01T00:00:00Z"));
        assert_eq!(stored.expires_at.as_deref(), Some("2026-12-31T00:00:00Z"));
        let request = repo
            .postgres_store()
            .get_layout_approval_request(&request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request.status, "approved");
        assert_eq!(request.published_revision_id, Some(1));
        let events = repo.list_audit_events(20).await.unwrap();
        assert!(events
            .iter()
            .any(|event| event.event_type == "layout.approval.submit"));
        assert!(events
            .iter()
            .any(|event| event.event_type == "layout.approval.approve"));
    }

    #[tokio::test]
    async fn reject_requires_comment_and_withdraw_works() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed(&repo).await;
        let contributor = session(&repo, "casey", "contributor").await;
        let admin = session(&repo, "ada.admin", "admin").await;
        let app = crate::api::router(state);

        let (_, queued, _) = http(
            &app,
            "POST",
            "/api/layouts/layout-free/publish",
            Some(&contributor),
            Some("{}"),
        )
        .await;
        let request_id = queued["request"]["id"].as_str().unwrap().to_string();
        let (status, _, text) = http(
            &app,
            "POST",
            &format!("/api/layouts/approvals/{request_id}/reject"),
            Some(&admin),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("comment"), "{text}");
        let (status, rejected, text) = http(
            &app,
            "POST",
            &format!("/api/layouts/approvals/{request_id}/reject"),
            Some(&admin),
            Some(r#"{"comment":"needs a title"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(rejected["request"]["status"], "rejected");

        let (_, queued, _) = http(
            &app,
            "POST",
            "/api/layouts/layout-free/publish",
            Some(&contributor),
            Some("{}"),
        )
        .await;
        let request_id = queued["request"]["id"].as_str().unwrap().to_string();
        let (status, withdrawn, text) = http(
            &app,
            "POST",
            &format!("/api/layouts/approvals/{request_id}/withdraw"),
            Some(&contributor),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(withdrawn["request"]["status"], "withdrawn");
        let events = repo.list_audit_events(20).await.unwrap();
        assert!(events
            .iter()
            .any(|event| event.event_type == "layout.approval.reject"));
        assert!(events
            .iter()
            .any(|event| event.event_type == "layout.approval.withdraw"));
    }

    #[tokio::test]
    async fn new_submit_supersedes_pending_requests_for_the_layout() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed(&repo).await;
        let contributor = session(&repo, "casey", "contributor").await;
        let other = scoped_user(
            &repo,
            "riley",
            "contributor",
            &[UserScope {
                scope_type: "layout_folder".into(),
                value: "folder-child".into(),
            }],
        )
        .await;
        let app = crate::api::router(state);

        let (status, first, text) = http(
            &app,
            "POST",
            "/api/layouts/layout-child/publish",
            Some(&contributor),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        let first_id = first["request"]["id"].as_str().unwrap().to_string();
        let (status, second, text) = http(
            &app,
            "POST",
            "/api/layouts/layout-child/publish",
            Some(&other),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        assert_eq!(second["superseded"], 1);
        let first_row = repo
            .postgres_store()
            .get_layout_approval_request(&first_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first_row.status, "superseded");
        assert_eq!(second["request"]["status"], "pending");
    }

    #[tokio::test]
    async fn layout_manager_cannot_self_approve_but_admin_can() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed(&repo).await;
        set_required(&repo, "global", "*").await;
        let manager = session(&repo, "morgan", "layout-manager").await;
        let other_manager = session(&repo, "quinn", "layout-manager").await;
        let admin = session(&repo, "ada.admin", "admin").await;
        let app = crate::api::router(state);

        let (_, queued, _) = http(
            &app,
            "POST",
            "/api/layouts/layout-free/publish",
            Some(&manager),
            Some("{}"),
        )
        .await;
        let request_id = queued["request"]["id"].as_str().unwrap().to_string();
        let (status, _, text) = http(
            &app,
            "POST",
            &format!("/api/layouts/approvals/{request_id}/approve"),
            Some(&manager),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
        let (status, _, text) = http(
            &app,
            "POST",
            &format!("/api/layouts/approvals/{request_id}/approve"),
            Some(&other_manager),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");

        let (_, queued, _) = http(
            &app,
            "POST",
            "/api/layouts/layout-other/publish",
            Some(&admin),
            Some(r#"{"request_approval":true}"#),
        )
        .await;
        let request_id = queued["request"]["id"].as_str().unwrap().to_string();
        let (status, _, text) = http(
            &app,
            "POST",
            &format!("/api/layouts/approvals/{request_id}/approve"),
            Some(&admin),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
    }

    #[tokio::test]
    async fn list_and_decisions_respect_scopes() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed(&repo).await;
        let admin = session(&repo, "ada.admin", "admin").await;
        let hq_manager = scoped_user(
            &repo,
            "hq-manager",
            "layout-manager",
            &[UserScope {
                scope_type: "layout_folder".into(),
                value: "folder-root".into(),
            }],
        )
        .await;
        let annex_manager = scoped_user(
            &repo,
            "annex-manager",
            "layout-manager",
            &[UserScope {
                scope_type: "layout_folder".into(),
                value: "folder-other".into(),
            }],
        )
        .await;
        let contributor = session(&repo, "casey", "contributor").await;
        let app = crate::api::router(state);

        let (_, queued, _) = http(
            &app,
            "POST",
            "/api/layouts/layout-child/publish",
            Some(&contributor),
            Some("{}"),
        )
        .await;
        let request_id = queued["request"]["id"].as_str().unwrap().to_string();

        let (status, list, text) = http(
            &app,
            "GET",
            "/api/layouts/approvals?status=pending",
            Some(&hq_manager),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(list["requests"].as_array().unwrap().len(), 1);

        let (status, list, text) = http(
            &app,
            "GET",
            "/api/layouts/approvals?status=pending",
            Some(&annex_manager),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(list["requests"].as_array().unwrap().is_empty());

        let (status, _, text) = http(
            &app,
            "POST",
            &format!("/api/layouts/approvals/{request_id}/approve"),
            Some(&annex_manager),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");

        let (status, _, text) = http(
            &app,
            "GET",
            "/api/layouts/approval-settings",
            Some(&hq_manager),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");

        let (status, _, text) = http(
            &app,
            "PUT",
            "/api/layouts/approval-settings",
            Some(&admin),
            Some(r#"{"settings":[{"scope_type":"site","scope_value":"HQ","require_approval":true}]}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
    }

    #[tokio::test]
    async fn no_settings_keeps_non_contributor_publish_and_me_capabilities() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed(&repo).await;
        let manager = session(&repo, "morgan", "layout-manager").await;
        let contributor = session(&repo, "casey", "contributor").await;
        let admin = session(&repo, "ada.admin", "admin").await;
        let app = crate::api::router(state);

        let (status, published, text) = http(
            &app,
            "POST",
            "/api/layouts/layout-other/publish",
            Some(&manager),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(published["revision"], 1);

        let (status, me, text) = http(&app, "GET", "/api/me", Some(&contributor), None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let caps = me["capabilities"].as_array().unwrap();
        assert!(!caps.iter().any(|item| item == "publish_layout"));
        assert!(caps.iter().any(|item| item == "submit_layout_approval"));
        assert!(!caps.iter().any(|item| item == "approve_layouts"));

        let (status, me, _) = http(&app, "GET", "/api/me", Some(&manager), None).await;
        assert_eq!(status, StatusCode::OK);
        let caps = me["capabilities"].as_array().unwrap();
        assert!(caps.iter().any(|item| item == "approve_layouts"));
        assert!(caps.iter().any(|item| item == "publish_layout"));

        let (status, me, _) = http(&app, "GET", "/api/me", Some(&admin), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(me["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "approve_layouts"));

        let (status, detail, text) = http(
            &app,
            "GET",
            "/api/layouts/approvals",
            Some(&contributor),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(detail["requests"].as_array().unwrap().is_empty());
    }

    #[test]
    fn queue_rules_and_normalization() {
        assert!(should_queue_publish("contributor", false, false));
        assert!(!should_queue_publish("admin", true, false));
        assert!(should_queue_publish("admin", false, true));
        assert!(should_queue_publish("layout-manager", true, false));
        assert!(!should_queue_publish("layout-manager", false, false));
        let global = normalize_setting(&ApprovalSetting {
            scope_type: "global".into(),
            scope_value: "".into(),
            require_approval: true,
        })
        .unwrap();
        assert_eq!(global.scope_value, "*");
        assert!(reserved_layout_segment("approvals"));
        assert!(can_approve("layout-manager"));
        assert!(!can_approve("contributor"));
        assert!(can_use_approvals_page("admin"));
        assert!(can_use_approvals_page("layout-manager"));
        assert!(can_use_approvals_page("contributor"));
        assert!(!can_use_approvals_page("viewer"));
        assert!(!can_use_approvals_page("operator"));
    }

    #[tokio::test]
    async fn approvals_visible_follows_settings_pending_requests_and_scope() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed(&repo).await;
        let admin = session(&repo, "ada.admin", "admin").await;
        let manager = session(&repo, "morgan", "layout-manager").await;
        let contributor = session(&repo, "casey", "contributor").await;
        let viewer = session(&repo, "vic.view", "viewer").await;
        let hq_manager = scoped_user(
            &repo,
            "hq-manager",
            "layout-manager",
            &[UserScope {
                scope_type: "layout_folder".into(),
                value: "folder-root".into(),
            }],
        )
        .await;
        let annex_manager = scoped_user(
            &repo,
            "annex-manager",
            "layout-manager",
            &[UserScope {
                scope_type: "layout_folder".into(),
                value: "folder-other".into(),
            }],
        )
        .await;
        let app = crate::api::router(state);

        let (status, me, text) = http(&app, "GET", "/api/me", Some(&admin), None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(me["approvals_enabled"], false);
        assert_eq!(me["approvals_visible"], false);

        let (status, me, text) = http(&app, "GET", "/api/me", Some(&viewer), None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(me["approvals_enabled"], false);
        assert_eq!(me["approvals_visible"], false);

        let (status, _, text) = http(
            &app,
            "PUT",
            "/api/layouts/approval-settings",
            Some(&admin),
            Some(r#"{"settings":[{"scope_type":"global","scope_value":"*","require_approval":false}]}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let (_, me, _) = http(&app, "GET", "/api/me", Some(&manager), None).await;
        assert_eq!(me["approvals_enabled"], false);
        assert_eq!(me["approvals_visible"], false);

        let (status, _, text) = http(
            &app,
            "PUT",
            "/api/layouts/approval-settings",
            Some(&admin),
            Some(r#"{"settings":[{"scope_type":"site","scope_value":"HQ","require_approval":true}]}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let (_, me, _) = http(&app, "GET", "/api/me", Some(&admin), None).await;
        assert_eq!(me["approvals_enabled"], true);
        assert_eq!(me["approvals_visible"], true);
        let (_, me, _) = http(&app, "GET", "/api/me", Some(&contributor), None).await;
        assert_eq!(me["approvals_visible"], true);
        let (_, me, _) = http(&app, "GET", "/api/me", Some(&viewer), None).await;
        assert_eq!(me["approvals_enabled"], true);
        assert_eq!(me["approvals_visible"], false);

        let (status, _, text) = http(
            &app,
            "PUT",
            "/api/layouts/approval-settings",
            Some(&admin),
            Some(r#"{"settings":[]}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");

        let (status, queued, text) = http(
            &app,
            "POST",
            "/api/layouts/layout-child/publish",
            Some(&contributor),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        let request_id = queued["request"]["id"].as_str().unwrap().to_string();

        let (_, me, _) = http(&app, "GET", "/api/me", Some(&admin), None).await;
        assert_eq!(me["approvals_enabled"], true);
        assert_eq!(me["approvals_visible"], true);
        let (_, me, _) = http(&app, "GET", "/api/me", Some(&contributor), None).await;
        assert_eq!(me["approvals_visible"], true);
        let (_, me, _) = http(&app, "GET", "/api/me", Some(&hq_manager), None).await;
        assert_eq!(me["approvals_visible"], true);
        let (_, me, _) = http(&app, "GET", "/api/me", Some(&annex_manager), None).await;
        assert_eq!(me["approvals_enabled"], true);
        assert_eq!(me["approvals_visible"], false);
        let (_, me, _) = http(&app, "GET", "/api/me", Some(&viewer), None).await;
        assert_eq!(me["approvals_visible"], false);

        let (status, _, text) = http(
            &app,
            "POST",
            &format!("/api/layouts/approvals/{request_id}/withdraw"),
            Some(&contributor),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let (_, me, _) = http(&app, "GET", "/api/me", Some(&admin), None).await;
        assert_eq!(me["approvals_enabled"], false);
        assert_eq!(me["approvals_visible"], false);
        let (_, me, _) = http(&app, "GET", "/api/me", Some(&contributor), None).await;
        assert_eq!(me["approvals_visible"], false);
    }
}
