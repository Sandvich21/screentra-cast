//! Core emergency alerts: model, templates, targeting, delivery, and acks.
//!
//! All emergency alerting lives in core. Delivery is on the next player
//! check-in (register or config). `source` is `manual`, `webhook`, or `cap`.
//! `target_scope` is `all` or `clients`. Site and building tags resolve to
//! client ids at trigger time and keep the existing clients shape.

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Json as AxumJson,
    Extension,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::api::{require_client_or_admin_or_player, ClientRepository};
use crate::checkin::{jittered_interval, CheckinPolicy};
use crate::content_expiry::parse_timestamp_utc;
use crate::middleware::AuthenticatedPrincipal;

pub const SOURCE_MANUAL: &str = "manual";
pub const SOURCE_WEBHOOK: &str = "webhook";
pub const SOURCE_CAP: &str = "cap";
pub const SCOPE_ALL: &str = "all";
pub const SCOPE_CLIENTS: &str = "clients";
pub const SCOPE_SITE: &str = "site";
pub const SCOPE_BUILDING: &str = "building";
pub const ACK_RECEIVED: &str = "received";
pub const ACK_DISPLAYED: &str = "displayed";
pub const ACK_CLEARED: &str = "cleared";
pub const EMERGENCY_CHECKIN_MIN: u64 = 5;
pub const EMERGENCY_CHECKIN_MAX: u64 = 10;
pub const RECENT_ALERT_LIMIT: i64 = 25;

const ALLOWED_SEVERITIES: &[&str] = &["info", "warning", "high", "critical"];
const ALLOWED_SCOPES: &[&str] = &[SCOPE_ALL, SCOPE_CLIENTS, SCOPE_SITE, SCOPE_BUILDING, "tags"];
const ALLOWED_SOURCES: &[&str] = &["manual", "webhook", "cap", "nws"];
const ALLOWED_ACK_STATES: &[&str] = &[ACK_RECEIVED, ACK_DISPLAYED, ACK_CLEARED];

/// Built-in overlay template shown when no layout_id content is available.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EmergencyTemplate {
    pub id: String,
    pub title: String,
    pub message: String,
    pub severity: String,
    pub priority: i32,
    pub colors: EmergencyColors,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EmergencyColors {
    pub background: String,
    pub foreground: String,
    pub accent: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmergencyMessage {
    pub text: String,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub colors: Option<EmergencyColors>,
}

#[derive(Debug, Clone)]
pub struct EmergencyAlertRow {
    pub id: String,
    pub title: String,
    pub severity: String,
    pub message_json: String,
    pub layout_id: Option<String>,
    pub target_scope: String,
    pub target_value: Option<String>,
    pub source: String,
    pub triggered_by: Option<String>,
    pub triggered_at: String,
    pub expires_at: Option<String>,
    pub cleared_at: Option<String>,
    pub cleared_by: Option<String>,
    pub priority: i32,
    pub version: i32,
    pub external_id: Option<String>,
    pub webhook_id: Option<String>,
    pub cap_feed_id: Option<String>,
}

/// Shared create payload used by the admin trigger and webhook ingest.
#[derive(Debug, Clone)]
pub struct CreateAlertSpec {
    pub title: String,
    pub message: String,
    pub severity: String,
    pub template: Option<EmergencyTemplate>,
    pub layout_id: Option<String>,
    pub target_scope: String,
    pub client_ids: Vec<String>,
    pub display_index: Option<i64>,
    pub expires_at: Option<String>,
    pub priority: i32,
    pub source: String,
    pub triggered_by: String,
    pub external_id: Option<String>,
    pub webhook_id: Option<String>,
    pub cap_feed_id: Option<String>,
    pub target_value: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EmergencyDelivery {
    pub id: String,
    pub version: i32,
    pub title: String,
    pub message: String,
    pub severity: String,
    pub template: Option<String>,
    pub colors: EmergencyColors,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TriggerAlertRequest {
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub layout_id: Option<String>,
    #[serde(default)]
    pub target_scope: Option<String>,
    #[serde(default)]
    pub client_ids: Vec<String>,
    #[serde(default)]
    pub target_value: Option<String>,
    #[serde(default)]
    pub display_index: Option<i64>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub priority: Option<i32>,
    /// Reserved for webhook/CAP/NWS. Manual triggers always store `manual`.
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EmergencyAckRequest {
    pub alert_id: String,
    pub version: i32,
    pub display_index: i64,
    pub state: String,
}

pub fn builtin_templates() -> Vec<EmergencyTemplate> {
    vec![
        EmergencyTemplate {
            id: "lockdown".into(),
            title: "LOCKDOWN".into(),
            message: "Lockdown is in effect. Remain where you are, stay quiet, and wait for further instructions.".into(),
            severity: "critical".into(),
            priority: 100,
            colors: EmergencyColors {
                background: "#7f1d1d".into(),
                foreground: "#ffffff".into(),
                accent: "#fecaca".into(),
            },
        },
        EmergencyTemplate {
            id: "severe_weather".into(),
            title: "SEVERE WEATHER".into(),
            message: "Severe weather is affecting this site. Move away from windows and follow staff instructions.".into(),
            severity: "high".into(),
            priority: 70,
            colors: EmergencyColors {
                background: "#1e3a8a".into(),
                foreground: "#ffffff".into(),
                accent: "#bfdbfe".into(),
            },
        },
        EmergencyTemplate {
            id: "evacuation".into(),
            title: "EVACUATE".into(),
            message: "Evacuate the building now. Use the nearest safe exit and proceed to the assembly area.".into(),
            severity: "critical".into(),
            priority: 90,
            colors: EmergencyColors {
                background: "#9a3412".into(),
                foreground: "#ffffff".into(),
                accent: "#fed7aa".into(),
            },
        },
        EmergencyTemplate {
            id: "shelter_in_place".into(),
            title: "SHELTER IN PLACE".into(),
            message: "Shelter in place. Stay indoors, close windows, and wait for the all-clear.".into(),
            severity: "high".into(),
            priority: 80,
            colors: EmergencyColors {
                background: "#854d0e".into(),
                foreground: "#ffffff".into(),
                accent: "#fde68a".into(),
            },
        },
        EmergencyTemplate {
            id: "all_clear".into(),
            title: "ALL CLEAR".into(),
            message: "The emergency is over. Resume normal activity and follow staff instructions.".into(),
            severity: "info".into(),
            priority: 10,
            colors: EmergencyColors {
                background: "#14532d".into(),
                foreground: "#ffffff".into(),
                accent: "#bbf7d0".into(),
            },
        },
    ]
}

pub fn template_by_id(id: &str) -> Option<EmergencyTemplate> {
    builtin_templates().into_iter().find(|item| item.id == id)
}

pub fn emergency_checkin_seconds() -> u64 {
    jittered_interval(8, EMERGENCY_CHECKIN_MIN, EMERGENCY_CHECKIN_MAX)
}

pub fn alert_is_active(alert: &EmergencyAlertRow, now: &str) -> bool {
    if alert.cleared_at.is_some() {
        return false;
    }
    match alert.expires_at.as_deref() {
        Some(expires) => !timestamp_reached(expires, now),
        None => true,
    }
}

fn timestamp_reached(expires_at: &str, now: &str) -> bool {
    match (parse_timestamp_utc(expires_at), parse_timestamp_utc(now)) {
        (Ok(expires), Ok(now)) => expires <= now,
        _ => expires_at <= now,
    }
}

pub fn pick_winning_alert<'a>(
    alerts: &'a [EmergencyAlertRow],
    now: &str,
) -> Option<&'a EmergencyAlertRow> {
    alerts
        .iter()
        .filter(|alert| alert_is_active(alert, now))
        .max_by(|left, right| {
            left.priority
                .cmp(&right.priority)
                .then_with(|| left.triggered_at.cmp(&right.triggered_at))
                .then_with(|| left.id.cmp(&right.id))
        })
}

pub fn target_matches(
    alert: &EmergencyAlertRow,
    targets: &[(String, Option<i32>)],
    client_id: &str,
    display_index: Option<i64>,
) -> bool {
    match alert.target_scope.as_str() {
        SCOPE_ALL => true,
        SCOPE_CLIENTS => targets.iter().any(|(target_client, target_display)| {
            if target_client != client_id {
                return false;
            }
            match (target_display, display_index) {
                (None, _) => true,
                (Some(_), None) => true,
                (Some(wanted), Some(actual)) => i64::from(*wanted) == actual,
            }
        }),
        // Tags and future scopes are stored but not delivered until implemented.
        _ => false,
    }
}

pub fn delivery_from_alert(alert: &EmergencyAlertRow) -> EmergencyDelivery {
    let parsed: EmergencyMessage =
        serde_json::from_str(&alert.message_json).unwrap_or(EmergencyMessage {
            text: alert.message_json.clone(),
            template: None,
            colors: None,
        });
    let fallback = parsed
        .template
        .as_deref()
        .and_then(template_by_id)
        .unwrap_or_else(|| builtin_templates()[0].clone());
    EmergencyDelivery {
        id: alert.id.clone(),
        version: alert.version,
        title: alert.title.clone(),
        message: parsed.text,
        severity: alert.severity.clone(),
        template: parsed.template,
        colors: parsed.colors.unwrap_or(fallback.colors),
        layout_id: alert.layout_id.clone(),
        expires_at: alert.expires_at.clone(),
    }
}

pub(crate) fn store(
    repository: &ClientRepository,
) -> std::sync::Arc<crate::postgres::PostgresStore> {
    repository.postgres_store()
}

pub async fn persist_emergency_capable(
    repository: &ClientRepository,
    client_id: &str,
    capable: bool,
) -> Result<(), String> {
    store(repository)
        .db()
        .await?
        .execute(
            "UPDATE clients SET emergency_capable=$1 WHERE id=$2",
            &[&capable, &client_id],
        )
        .await
        .map_err(|error| format!("persist emergency capability: {error}"))?;
    Ok(())
}

pub(crate) async fn load_alert_rows(
    repository: &ClientRepository,
) -> Result<Vec<EmergencyAlertRow>, String> {
    let rows = store(repository)
        .db()
        .await?
        .query(
            "SELECT id, title, severity, message_json, layout_id, target_scope, target_value, source, triggered_by, triggered_at, expires_at, cleared_at, cleared_by, priority, version, external_id, webhook_id, cap_feed_id FROM emergency_alerts ORDER BY triggered_at DESC LIMIT 200",
            &[],
        )
        .await
        .map_err(|error| format!("list emergency alerts: {error}"))?;
    rows.into_iter()
        .map(|row| {
            Ok(EmergencyAlertRow {
                id: row.try_get(0).map_err(|e| e.to_string())?,
                title: row.try_get(1).map_err(|e| e.to_string())?,
                severity: row.try_get(2).map_err(|e| e.to_string())?,
                message_json: row.try_get(3).map_err(|e| e.to_string())?,
                layout_id: row.try_get(4).map_err(|e| e.to_string())?,
                target_scope: row.try_get(5).map_err(|e| e.to_string())?,
                target_value: row.try_get(6).map_err(|e| e.to_string())?,
                source: row.try_get(7).map_err(|e| e.to_string())?,
                triggered_by: row.try_get(8).map_err(|e| e.to_string())?,
                triggered_at: row.try_get(9).map_err(|e| e.to_string())?,
                expires_at: row.try_get(10).map_err(|e| e.to_string())?,
                cleared_at: row.try_get(11).map_err(|e| e.to_string())?,
                cleared_by: row.try_get(12).map_err(|e| e.to_string())?,
                priority: row.try_get(13).map_err(|e| e.to_string())?,
                version: row.try_get(14).map_err(|e| e.to_string())?,
                external_id: row.try_get(15).map_err(|e| e.to_string())?,
                webhook_id: row.try_get(16).map_err(|e| e.to_string())?,
                cap_feed_id: row.try_get(17).map_err(|e| e.to_string())?,
            })
        })
        .collect()
}

async fn load_targets(
    repository: &ClientRepository,
    alert_id: &str,
) -> Result<Vec<(String, Option<i32>)>, String> {
    let rows = store(repository)
        .db()
        .await?
        .query(
            "SELECT client_id, display_index FROM emergency_alert_targets WHERE alert_id=$1",
            &[&alert_id],
        )
        .await
        .map_err(|error| format!("list emergency targets: {error}"))?;
    rows.into_iter()
        .map(|row| {
            Ok((
                row.try_get(0).map_err(|e| e.to_string())?,
                row.try_get(1).map_err(|e| e.to_string())?,
            ))
        })
        .collect()
}

pub async fn winning_delivery_for(
    repository: &ClientRepository,
    client_id: &str,
    display_index: Option<i64>,
) -> Result<Option<EmergencyDelivery>, String> {
    let now = Utc::now().to_rfc3339();
    let alerts = load_alert_rows(repository).await?;
    let mut matching = Vec::new();
    for alert in alerts {
        if !alert_is_active(&alert, &now) {
            continue;
        }
        let targets = if alert.target_scope == SCOPE_CLIENTS {
            load_targets(repository, &alert.id).await?
        } else {
            Vec::new()
        };
        if target_matches(&alert, &targets, client_id, display_index) {
            matching.push(alert);
        }
    }
    Ok(pick_winning_alert(&matching, &now).map(delivery_from_alert))
}

pub async fn insert_emergency_field(
    repository: &ClientRepository,
    client_id: &str,
    display_index: Option<i64>,
    payload: &mut Value,
) -> Result<bool, String> {
    let delivery = winning_delivery_for(repository, client_id, display_index).await?;
    let active = delivery.is_some();
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            "emergency".to_string(),
            match delivery {
                Some(item) => serde_json::to_value(item).unwrap_or(Value::Null),
                None => Value::Null,
            },
        );
    }
    Ok(active)
}

pub fn next_checkin_for_emergency(policy: &CheckinPolicy, emergency_active: bool) -> u64 {
    if emergency_active {
        emergency_checkin_seconds()
    } else {
        policy.next_checkin_seconds()
    }
}

pub(crate) fn alert_to_json(alert: &EmergencyAlertRow, now: &str) -> Value {
    let delivery = delivery_from_alert(alert);
    json!({
        "id": alert.id,
        "title": alert.title,
        "severity": alert.severity,
        "message": delivery.message,
        "message_json": serde_json::from_str::<Value>(&alert.message_json).unwrap_or(Value::Null),
        "template": delivery.template,
        "colors": delivery.colors,
        "layout_id": alert.layout_id,
        "target_scope": alert.target_scope,
        "target_value": alert.target_value,
        "source": alert.source,
        "triggered_by": alert.triggered_by,
        "triggered_at": alert.triggered_at,
        "expires_at": alert.expires_at,
        "cleared_at": alert.cleared_at,
        "cleared_by": alert.cleared_by,
        "priority": alert.priority,
        "version": alert.version,
        "external_id": alert.external_id,
        "webhook_id": alert.webhook_id,
        "cap_feed_id": alert.cap_feed_id,
        "active": alert_is_active(alert, now),
    })
}

pub(crate) fn http_error(status: StatusCode, message: impl Into<String>) -> (StatusCode, String) {
    (status, message.into())
}

pub(crate) fn internal() -> (StatusCode, String) {
    http_error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
}

async fn audit(
    repository: &ClientRepository,
    principal: &AuthenticatedPrincipal,
    event: &str,
    target: &str,
    detail: Value,
) {
    let _ = repository
        .record_audit_event(
            Some(&principal.username),
            Some(&principal.role),
            event,
            Some(target),
            "ok",
            Some(&detail.to_string()),
            &Utc::now().to_rfc3339(),
        )
        .await;
}

pub async fn list_alerts(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<AuthenticatedPrincipal>>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let now = Utc::now().to_rfc3339();
    let alerts = load_alert_rows(&repository).await.map_err(|_| internal())?;
    let filter =
        crate::scope::filter_from_principal(&repository, principal.as_ref().map(|Extension(p)| p))
            .await?;
    let mut active = Vec::new();
    let mut recent = Vec::new();
    for alert in &alerts {
        if !alert_visible_to_scope(&repository, &filter, alert).await? {
            continue;
        }
        let item = alert_to_json(alert, &now);
        if alert_is_active(alert, &now) {
            active.push(item);
        } else if recent.len() < RECENT_ALERT_LIMIT as usize {
            recent.push(item);
        }
    }
    let winning = pick_winning_alert(&alerts, &now)
        .filter(|alert| {
            // Winning is recomputed below if the global winner is out of scope.
            filter.is_unrestricted() || alert.target_scope != SCOPE_ALL
        })
        .map(|alert| alert_to_json(alert, &now));
    let winning = if winning.is_some() || filter.is_unrestricted() {
        winning
    } else {
        let visible: Vec<_> = alerts
            .iter()
            .filter(|alert| alert_is_active(alert, &now))
            .cloned()
            .collect();
        pick_winning_alert(&visible, &now).map(|alert| alert_to_json(alert, &now))
    };
    Ok(AxumJson(json!({
        "active": active,
        "recent": recent,
        "winning": winning,
        "templates": builtin_templates(),
    })))
}

async fn alert_visible_to_scope(
    repository: &ClientRepository,
    filter: &crate::scope::ScopeFilter,
    alert: &EmergencyAlertRow,
) -> Result<bool, (StatusCode, String)> {
    if filter.is_unrestricted() {
        return Ok(true);
    }
    if alert.target_scope == SCOPE_ALL {
        return Ok(true);
    }
    let targets = load_targets(repository, &alert.id)
        .await
        .map_err(|_| internal())?;
    for (client_id, _) in targets {
        let tags = repository
            .get_client_site_tags(&client_id)
            .await
            .map_err(|_| internal())?;
        if tags.is_some_and(|(site, building)| {
            filter.allows_client(&client_id, site.as_deref(), building.as_deref())
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub async fn list_templates() -> AxumJson<Value> {
    AxumJson(json!({ "templates": builtin_templates() }))
}

pub async fn trigger_alert(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<AuthenticatedPrincipal>,
    axum::Json(payload): axum::Json<TriggerAlertRequest>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let template = payload
        .template
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(template_by_id);
    let title = payload
        .title
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| template.as_ref().map(|item| item.title.clone()))
        .ok_or_else(|| http_error(StatusCode::BAD_REQUEST, "title is required"))?;
    if title.len() > 200 {
        return Err(http_error(StatusCode::BAD_REQUEST, "title is too long"));
    }
    let message = payload
        .message
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| template.as_ref().map(|item| item.message.clone()))
        .ok_or_else(|| http_error(StatusCode::BAD_REQUEST, "message is required"))?;
    if message.len() > 4000 {
        return Err(http_error(StatusCode::BAD_REQUEST, "message is too long"));
    }
    let severity = payload
        .severity
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| template.as_ref().map(|item| item.severity.clone()))
        .unwrap_or_else(|| "critical".to_string());
    if !ALLOWED_SEVERITIES.contains(&severity.as_str()) {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid severity"));
    }
    let target_scope = payload
        .target_scope
        .as_deref()
        .unwrap_or(SCOPE_ALL)
        .trim()
        .to_string();
    if !ALLOWED_SCOPES.contains(&target_scope.as_str()) {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid target_scope"));
    }
    if target_scope == "tags" {
        return Err(http_error(
            StatusCode::BAD_REQUEST,
            "use target_scope site or building",
        ));
    }
    if target_scope == SCOPE_CLIENTS && payload.client_ids.is_empty() {
        return Err(http_error(
            StatusCode::BAD_REQUEST,
            "client_ids is required when target_scope is clients",
        ));
    }
    if (target_scope == SCOPE_SITE || target_scope == SCOPE_BUILDING)
        && payload
            .target_value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_none()
    {
        return Err(http_error(
            StatusCode::BAD_REQUEST,
            "target_value is required when target_scope is site or building",
        ));
    }
    let source = payload
        .source
        .as_deref()
        .unwrap_or(SOURCE_MANUAL)
        .trim()
        .to_string();
    if !ALLOWED_SOURCES.contains(&source.as_str()) {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid source"));
    }
    // This PR only accepts manual triggers; later ingest paths will set source.
    if source != SOURCE_MANUAL {
        return Err(http_error(
            StatusCode::BAD_REQUEST,
            "only manual emergency triggers are enabled",
        ));
    }
    let expires_at = match payload.expires_at.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            let parsed = parse_timestamp_utc(raw)
                .map_err(|error| http_error(StatusCode::BAD_REQUEST, error))?;
            Some(parsed.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        }
        _ => None,
    };
    let layout_id = payload
        .layout_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    if let Some(ref layout_id) = layout_id {
        if layout_id.len() > 128 {
            return Err(http_error(StatusCode::BAD_REQUEST, "invalid layout_id"));
        }
    }
    let priority = payload
        .priority
        .or_else(|| template.as_ref().map(|item| item.priority))
        .unwrap_or(50)
        .clamp(0, 1000);
    if target_scope == SCOPE_CLIENTS {
        for client_id in &payload.client_ids {
            let client_id = client_id.trim();
            if client_id.is_empty() || client_id.len() > 128 {
                return Err(http_error(StatusCode::BAD_REQUEST, "invalid client_id"));
            }
        }
    }
    let filter = crate::scope::load_filter(&repository, &principal)
        .await
        .map_err(|_| internal())?;
    let (resolved_scope, resolved_ids, stored_value) = resolve_alert_targets(
        &repository,
        &target_scope,
        &payload.client_ids,
        payload.target_value.as_deref(),
    )
    .await?;
    let (target_scope, client_ids) =
        apply_emergency_scope(&repository, &filter, &resolved_scope, &resolved_ids).await?;
    let created = create_alert_record(
        &repository,
        CreateAlertSpec {
            title: title.clone(),
            message,
            severity: severity.clone(),
            template: template.clone(),
            layout_id,
            target_scope: target_scope.clone(),
            client_ids: client_ids.clone(),
            display_index: payload.display_index,
            expires_at,
            priority,
            source: source.clone(),
            triggered_by: principal.username.clone(),
            external_id: None,
            webhook_id: None,
            cap_feed_id: None,
            target_value: stored_value,
        },
    )
    .await?;
    audit(
        &repository,
        &principal,
        "emergency.trigger",
        &created.id,
        json!({
            "title": title,
            "severity": severity,
            "target_scope": target_scope,
            "source": source,
            "template": payload.template,
        }),
    )
    .await;
    let now = Utc::now().to_rfc3339();
    Ok(AxumJson(alert_to_json(&created, &now)))
}

async fn apply_emergency_scope(
    repository: &ClientRepository,
    filter: &crate::scope::ScopeFilter,
    target_scope: &str,
    client_ids: &[String],
) -> Result<(String, Vec<String>), (StatusCode, String)> {
    if filter.is_unrestricted() {
        return Ok((target_scope.to_string(), client_ids.to_vec()));
    }
    if target_scope == SCOPE_ALL {
        let ids = crate::scope::in_scope_client_ids(repository, filter)
            .await
            .map_err(|_| internal())?;
        if ids.is_empty() {
            return Err(http_error(
                StatusCode::FORBIDDEN,
                "no in-scope clients for this emergency target",
            ));
        }
        return Ok((SCOPE_CLIENTS.to_string(), ids));
    }
    for client_id in client_ids {
        crate::scope::require_client_in_scope(
            repository,
            Some(&AuthenticatedPrincipal {
                username: filter.username.clone(),
                role: filter.role.clone(),
            }),
            client_id.trim(),
        )
        .await?;
    }
    Ok((target_scope.to_string(), client_ids.to_vec()))
}

pub(crate) async fn resolve_alert_targets(
    repository: &ClientRepository,
    target_scope: &str,
    client_ids: &[String],
    target_value: Option<&str>,
) -> Result<(String, Vec<String>, Option<String>), (StatusCode, String)> {
    match target_scope {
        SCOPE_ALL => Ok((SCOPE_ALL.to_string(), Vec::new(), None)),
        SCOPE_CLIENTS => Ok((
            SCOPE_CLIENTS.to_string(),
            client_ids.to_vec(),
            target_value.map(ToOwned::to_owned),
        )),
        SCOPE_SITE | SCOPE_BUILDING => {
            let value = target_value
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .ok_or_else(|| {
                    http_error(
                        StatusCode::BAD_REQUEST,
                        "target_value is required when target_scope is site or building",
                    )
                })?;
            let ids = clients_for_tag(repository, target_scope, value).await?;
            if ids.is_empty() {
                return Err(http_error(
                    StatusCode::BAD_REQUEST,
                    "no clients match that site or building tag",
                ));
            }
            Ok((SCOPE_CLIENTS.to_string(), ids, Some(value.to_string())))
        }
        _ => Err(http_error(StatusCode::BAD_REQUEST, "invalid target_scope")),
    }
}

pub(crate) async fn clients_for_tag(
    repository: &ClientRepository,
    scope: &str,
    value: &str,
) -> Result<Vec<String>, (StatusCode, String)> {
    let column = if scope == SCOPE_BUILDING {
        "building"
    } else {
        "site"
    };
    let sql = format!("SELECT id FROM clients WHERE {column}=$1 ORDER BY id LIMIT 10000");
    let rows = store(repository)
        .db()
        .await
        .map_err(|_| internal())?
        .query(&sql, &[&value])
        .await
        .map_err(|_| internal())?;
    rows.into_iter()
        .map(|row| row.try_get(0).map_err(|_| internal()))
        .collect()
}

pub(crate) async fn create_alert_record(
    repository: &ClientRepository,
    spec: CreateAlertSpec,
) -> Result<EmergencyAlertRow, (StatusCode, String)> {
    if spec.target_scope == SCOPE_CLIENTS {
        for client_id in &spec.client_ids {
            let client_id = client_id.trim();
            if client_id.is_empty() || client_id.len() > 128 {
                return Err(http_error(StatusCode::BAD_REQUEST, "invalid client_id"));
            }
        }
    }
    if let (Some(webhook_id), Some(external_id)) =
        (spec.webhook_id.as_deref(), spec.external_id.as_deref())
    {
        if let Some(existing) =
            find_alert_by_external_id(repository, webhook_id, external_id).await?
        {
            return Ok(existing);
        }
    }
    if let (Some(feed_id), Some(external_id)) =
        (spec.cap_feed_id.as_deref(), spec.external_id.as_deref())
    {
        if let Some(existing) =
            find_alert_by_cap_external_id(repository, feed_id, external_id).await?
        {
            return Ok(existing);
        }
    }
    let colors = spec
        .template
        .as_ref()
        .map(|item| item.colors.clone())
        .unwrap_or(EmergencyColors {
            background: "#7f1d1d".into(),
            foreground: "#ffffff".into(),
            accent: "#fecaca".into(),
        });
    let message_json = serde_json::to_string(&EmergencyMessage {
        text: spec.message.clone(),
        template: spec.template.as_ref().map(|item| item.id.clone()),
        colors: Some(colors),
    })
    .map_err(|_| internal())?;
    let id = format!("emg-{}", Uuid::new_v4().simple());
    let now = Utc::now().to_rfc3339();
    let db = store(repository).db().await.map_err(|_| internal())?;
    let insert = db
        .execute(
            "INSERT INTO emergency_alerts (id, title, severity, message_json, layout_id, target_scope, target_value, source, triggered_by, triggered_at, expires_at, cleared_at, cleared_by, priority, version, external_id, webhook_id, cap_feed_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,NULL,NULL,$12,1,$13,$14,$15)",
            &[
                &id,
                &spec.title,
                &spec.severity,
                &message_json,
                &spec.layout_id,
                &spec.target_scope,
                &spec.target_value,
                &spec.source,
                &spec.triggered_by,
                &now,
                &spec.expires_at,
                &spec.priority,
                &spec.external_id,
                &spec.webhook_id,
                &spec.cap_feed_id,
            ],
        )
        .await;
    if let Err(error) = insert {
        if let (Some(webhook_id), Some(external_id)) =
            (spec.webhook_id.as_deref(), spec.external_id.as_deref())
        {
            if is_unique_violation(&error) {
                if let Some(existing) =
                    find_alert_by_external_id(repository, webhook_id, external_id).await?
                {
                    return Ok(existing);
                }
            }
        }
        if let (Some(feed_id), Some(external_id)) =
            (spec.cap_feed_id.as_deref(), spec.external_id.as_deref())
        {
            if is_unique_violation(&error) {
                if let Some(existing) =
                    find_alert_by_cap_external_id(repository, feed_id, external_id).await?
                {
                    return Ok(existing);
                }
            }
        }
        return Err(internal());
    }
    if spec.target_scope == SCOPE_CLIENTS {
        for client_id in &spec.client_ids {
            let client_id = client_id.trim();
            let display_index = spec.display_index.map(|value| value as i32);
            db.execute(
                "INSERT INTO emergency_alert_targets (alert_id, client_id, display_index) VALUES ($1,$2,$3)",
                &[&id, &client_id, &display_index],
            )
            .await
            .map_err(|_| internal())?;
        }
    }
    crate::pg_notify::invalidate_all().await;
    let alerts = load_alert_rows(repository).await.map_err(|_| internal())?;
    alerts
        .into_iter()
        .find(|alert| alert.id == id)
        .ok_or_else(internal)
}

async fn find_alert_by_external_id(
    repository: &ClientRepository,
    webhook_id: &str,
    external_id: &str,
) -> Result<Option<EmergencyAlertRow>, (StatusCode, String)> {
    let alerts = load_alert_rows(repository).await.map_err(|_| internal())?;
    Ok(alerts.into_iter().find(|alert| {
        alert.webhook_id.as_deref() == Some(webhook_id)
            && alert.external_id.as_deref() == Some(external_id)
    }))
}

pub(crate) async fn find_alert_by_cap_external_id(
    repository: &ClientRepository,
    feed_id: &str,
    external_id: &str,
) -> Result<Option<EmergencyAlertRow>, (StatusCode, String)> {
    let alerts = load_alert_rows(repository).await.map_err(|_| internal())?;
    Ok(alerts.into_iter().find(|alert| {
        alert.cap_feed_id.as_deref() == Some(feed_id)
            && alert.external_id.as_deref() == Some(external_id)
    }))
}

pub(crate) async fn find_active_cap_alert(
    repository: &ClientRepository,
    feed_id: &str,
    identifiers: &[String],
) -> Result<Option<EmergencyAlertRow>, (StatusCode, String)> {
    let now = Utc::now().to_rfc3339();
    let alerts = load_alert_rows(repository).await.map_err(|_| internal())?;
    Ok(alerts.into_iter().find(|alert| {
        alert.cap_feed_id.as_deref() == Some(feed_id)
            && alert_is_active(alert, &now)
            && alert
                .external_id
                .as_deref()
                .is_some_and(|id| identifiers.iter().any(|wanted| wanted == id))
    }))
}

pub(crate) async fn update_alert_record(
    repository: &ClientRepository,
    id: &str,
    spec: &CreateAlertSpec,
) -> Result<EmergencyAlertRow, (StatusCode, String)> {
    if id.trim().is_empty() || id.len() > 128 {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid alert id"));
    }
    let colors = spec
        .template
        .as_ref()
        .map(|item| item.colors.clone())
        .unwrap_or(EmergencyColors {
            background: "#7f1d1d".into(),
            foreground: "#ffffff".into(),
            accent: "#fecaca".into(),
        });
    let message_json = serde_json::to_string(&EmergencyMessage {
        text: spec.message.clone(),
        template: spec.template.as_ref().map(|item| item.id.clone()),
        colors: Some(colors),
    })
    .map_err(|_| internal())?;
    let db = store(repository).db().await.map_err(|_| internal())?;
    let updated = db
        .execute(
            "UPDATE emergency_alerts SET title=$1, severity=$2, message_json=$3, layout_id=$4, target_scope=$5, target_value=$6, expires_at=$7, priority=$8, external_id=$9, version=version+1 WHERE id=$10 AND cleared_at IS NULL",
            &[
                &spec.title,
                &spec.severity,
                &message_json,
                &spec.layout_id,
                &spec.target_scope,
                &spec.target_value,
                &spec.expires_at,
                &spec.priority,
                &spec.external_id,
                &id,
            ],
        )
        .await
        .map_err(|_| internal())?;
    if updated == 0 {
        return Err(http_error(StatusCode::NOT_FOUND, "active alert not found"));
    }
    db.execute(
        "DELETE FROM emergency_alert_targets WHERE alert_id=$1",
        &[&id],
    )
    .await
    .map_err(|_| internal())?;
    if spec.target_scope == SCOPE_CLIENTS {
        for client_id in &spec.client_ids {
            let client_id = client_id.trim();
            let display_index = spec.display_index.map(|value| value as i32);
            db.execute(
                "INSERT INTO emergency_alert_targets (alert_id, client_id, display_index) VALUES ($1,$2,$3)",
                &[&id, &client_id, &display_index],
            )
            .await
            .map_err(|_| internal())?;
        }
    }
    crate::pg_notify::invalidate_all().await;
    let alerts = load_alert_rows(repository).await.map_err(|_| internal())?;
    alerts
        .into_iter()
        .find(|alert| alert.id == id)
        .ok_or_else(internal)
}

fn is_unique_violation(error: &tokio_postgres::Error) -> bool {
    error.code().is_some_and(|code| code.code() == "23505")
}

pub(crate) async fn clear_alert_record(
    repository: &ClientRepository,
    id: &str,
    cleared_by: &str,
) -> Result<EmergencyAlertRow, (StatusCode, String)> {
    if id.trim().is_empty() || id.len() > 128 {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid alert id"));
    }
    let now = Utc::now().to_rfc3339();
    let db = store(repository).db().await.map_err(|_| internal())?;
    let updated = db
        .execute(
            "UPDATE emergency_alerts SET cleared_at=$1, cleared_by=$2, version=version+1 WHERE id=$3 AND cleared_at IS NULL",
            &[&now, &cleared_by, &id],
        )
        .await
        .map_err(|_| internal())?;
    if updated == 0 {
        return Err(http_error(StatusCode::NOT_FOUND, "active alert not found"));
    }
    crate::pg_notify::invalidate_all().await;
    let alerts = load_alert_rows(repository).await.map_err(|_| internal())?;
    alerts
        .into_iter()
        .find(|alert| alert.id == id)
        .ok_or_else(internal)
}

pub async fn clear_alert(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let filter = crate::scope::load_filter(&repository, &principal)
        .await
        .map_err(|_| internal())?;
    if !filter.is_unrestricted() {
        let alerts = load_alert_rows(&repository).await.map_err(|_| internal())?;
        let alert = alerts
            .iter()
            .find(|item| item.id == id)
            .ok_or_else(|| http_error(StatusCode::NOT_FOUND, "active alert not found"))?;
        if alert.target_scope == SCOPE_ALL {
            return Err(http_error(
                StatusCode::FORBIDDEN,
                "scoped operators cannot clear an alert targeted at all clients",
            ));
        }
        let targets = load_targets(&repository, &id)
            .await
            .map_err(|_| internal())?;
        for (client_id, _) in &targets {
            crate::scope::require_client_in_scope(&repository, Some(&principal), client_id).await?;
        }
    }
    let cleared = clear_alert_record(&repository, &id, &principal.username).await?;
    audit(
        &repository,
        &principal,
        "emergency.clear",
        &id,
        json!({ "cleared_by": principal.username }),
    )
    .await;
    let now = Utc::now().to_rfc3339();
    Ok(AxumJson(alert_to_json(&cleared, &now)))
}

fn client_is_online(last_seen: &str) -> bool {
    let parsed = chrono::DateTime::parse_from_rfc3339(last_seen).map(|dt| dt.with_timezone(&Utc));
    if let Ok(seen) = parsed {
        let age = Utc::now().signed_duration_since(seen).num_seconds();
        age <= crate::checkin::online_threshold_secs()
    } else {
        false
    }
}

fn screen_status(
    capable: Option<bool>,
    online: bool,
    ack_state: Option<&str>,
    alert_active: bool,
) -> &'static str {
    if !alert_active {
        return "cleared";
    }
    if capable != Some(true) {
        return "unsupported";
    }
    if !online {
        return "offline";
    }
    match ack_state {
        Some(ACK_DISPLAYED) => "displayed",
        Some(ACK_RECEIVED) => "received",
        Some(ACK_CLEARED) => "pending",
        _ => "pending",
    }
}

pub async fn alert_status(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<AuthenticatedPrincipal>>,
    Path(id): Path<String>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let filter =
        crate::scope::filter_from_principal(&repository, principal.as_ref().map(|Extension(p)| p))
            .await?;
    let now = Utc::now().to_rfc3339();
    let alerts = load_alert_rows(&repository).await.map_err(|_| internal())?;
    let alert = alerts
        .iter()
        .find(|item| item.id == id)
        .ok_or_else(|| http_error(StatusCode::NOT_FOUND, "alert not found"))?;
    let targets = load_targets(&repository, &id)
        .await
        .map_err(|_| internal())?;
    let db = store(&repository).db().await.map_err(|_| internal())?;
    let clients = db
        .query(
            "SELECT id, name, last_seen, emergency_capable, COALESCE(max_displays, installer_detected_max_displays, 1) FROM clients ORDER BY name, id LIMIT 10000",
            &[],
        )
        .await
        .map_err(|_| internal())?;
    let displays = db
        .query(
            "SELECT client_id, display_index, COALESCE(label, connector, ''), enabled FROM client_displays ORDER BY client_id, display_index LIMIT 20000",
            &[],
        )
        .await
        .map_err(|_| internal())?;
    let acks = db
        .query(
            "SELECT client_id, display_index, version, state, displayed_at, received_at FROM emergency_alert_acks WHERE alert_id=$1",
            &[&id],
        )
        .await
        .map_err(|_| internal())?;
    let active = alert_is_active(alert, &now);
    let mut screens = Vec::new();
    for client in clients {
        let client_id: String = client.try_get(0).map_err(|_| internal())?;
        let name: String = client.try_get(1).map_err(|_| internal())?;
        let last_seen: String = client.try_get(2).map_err(|_| internal())?;
        let capable: Option<bool> = client.try_get(3).map_err(|_| internal())?;
        let online = client_is_online(&last_seen);
        let client_displays: Vec<(i32, String, bool)> = displays
            .iter()
            .filter(|row| row.get::<_, String>(0) == client_id)
            .map(|row| {
                (
                    row.get::<_, i32>(1),
                    row.get::<_, String>(2),
                    row.get::<_, bool>(3),
                )
            })
            .collect();
        let display_rows = if client_displays.is_empty() {
            vec![(0, "Display 0".to_string(), true)]
        } else {
            client_displays
        };
        for (display_index, label, enabled) in display_rows {
            if !enabled {
                continue;
            }
            if !target_matches(alert, &targets, &client_id, Some(i64::from(display_index))) {
                continue;
            }
            if !filter.is_unrestricted() {
                let tags = repository
                    .get_client_site_tags(&client_id)
                    .await
                    .map_err(|_| internal())?;
                if !tags.is_some_and(|(site, building)| {
                    filter.allows_client(&client_id, site.as_deref(), building.as_deref())
                }) {
                    continue;
                }
            }
            let ack = acks.iter().find(|row| {
                row.get::<_, String>(0) == client_id && row.get::<_, i32>(1) == display_index
            });
            let ack_state = ack.map(|row| row.get::<_, String>(3));
            screens.push(json!({
                "client_id": client_id,
                "client_name": name,
                "display_index": display_index,
                "display_label": label,
                "status": screen_status(capable, online, ack_state.as_deref(), active),
                "ack_state": ack_state,
                "ack_version": ack.map(|row| row.get::<_, i32>(2)),
                "displayed_at": ack.and_then(|row| row.get::<_, Option<String>>(4)),
                "received_at": ack.and_then(|row| row.get::<_, Option<String>>(5)),
                "emergency_capable": capable.unwrap_or(false),
                "online": online,
            }));
        }
    }
    Ok(AxumJson(json!({
        "alert": alert_to_json(alert, &now),
        "screens": screens,
    })))
}

pub async fn post_ack(
    State(repository): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::Json(payload): axum::Json<EmergencyAckRequest>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    require_client_or_admin_or_player(
        &repository,
        &auth,
        &id,
        Some(payload.display_index),
        &headers,
    )
    .await?;
    if payload.alert_id.trim().is_empty() || payload.alert_id.len() > 128 {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid alert_id"));
    }
    if payload.display_index < 0 || payload.display_index > 64 {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid display_index"));
    }
    if !ALLOWED_ACK_STATES.contains(&payload.state.as_str()) {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid ack state"));
    }
    let now = Utc::now().to_rfc3339();
    let displayed_at = if payload.state == ACK_DISPLAYED {
        Some(now.clone())
    } else {
        None
    };
    let db = store(&repository).db().await.map_err(|_| internal())?;
    db.execute(
        "INSERT INTO emergency_alert_acks (alert_id, client_id, display_index, version, state, displayed_at, received_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7)
         ON CONFLICT (alert_id, client_id, display_index) DO UPDATE SET
            version=EXCLUDED.version,
            state=CASE
                WHEN emergency_alert_acks.state='displayed' AND EXCLUDED.state='received' THEN emergency_alert_acks.state
                ELSE EXCLUDED.state
            END,
            displayed_at=COALESCE(EXCLUDED.displayed_at, emergency_alert_acks.displayed_at),
            received_at=COALESCE(emergency_alert_acks.received_at, EXCLUDED.received_at)",
        &[
            &payload.alert_id,
            &id,
            &(payload.display_index as i32),
            &payload.version,
            &payload.state,
            &displayed_at,
            &now,
        ],
    )
    .await
    .map_err(|_| internal())?;
    Ok(AxumJson(json!({
        "ok": true,
        "alert_id": payload.alert_id,
        "client_id": id,
        "display_index": payload.display_index,
        "state": payload.state,
        "version": payload.version,
    })))
}

pub fn payload_emergency_active(canonical_bytes: &[u8]) -> bool {
    serde_json::from_slice::<Value>(canonical_bytes)
        .ok()
        .and_then(|value| value.get("emergency").cloned())
        .is_some_and(|value| !value.is_null())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_alert(id: &str, priority: i32, triggered_at: &str) -> EmergencyAlertRow {
        EmergencyAlertRow {
            id: id.into(),
            title: id.into(),
            severity: "critical".into(),
            message_json: json!({"text":"go","template":"lockdown","colors":{"background":"#000","foreground":"#fff","accent":"#f00"}}).to_string(),
            layout_id: None,
            target_scope: SCOPE_ALL.into(),
            target_value: None,
            source: SOURCE_MANUAL.into(),
            triggered_by: Some("admin".into()),
            triggered_at: triggered_at.into(),
            expires_at: None,
            cleared_at: None,
            cleared_by: None,
            priority,
            version: 1,
            external_id: None,
            webhook_id: None,
            cap_feed_id: None,
        }
    }

    #[test]
    fn builtin_templates_cover_required_ids() {
        let ids: Vec<_> = builtin_templates()
            .into_iter()
            .map(|item| item.id)
            .collect();
        for needed in [
            "lockdown",
            "severe_weather",
            "evacuation",
            "shelter_in_place",
            "all_clear",
        ] {
            assert!(ids.iter().any(|id| id == needed), "missing {needed}");
        }
    }

    #[test]
    fn highest_priority_then_most_recent_wins() {
        let now = "2026-12-28T00:00:00Z";
        let alerts = vec![
            sample_alert("older-high", 90, "2026-12-28T00:00:00Z"),
            sample_alert("newer-low", 10, "2026-12-28T01:00:00Z"),
            sample_alert("newer-high", 90, "2026-12-28T02:00:00Z"),
        ];
        let winner = pick_winning_alert(&alerts, now).unwrap();
        assert_eq!(winner.id, "newer-high");
    }

    #[test]
    fn expired_and_cleared_alerts_are_inactive() {
        let now = "2026-12-28T03:00:00Z";
        let mut expired = sample_alert("expired", 100, "2026-12-28T00:00:00Z");
        expired.expires_at = Some("2026-12-28T02:00:00Z".into());
        let mut cleared = sample_alert("cleared", 100, "2026-12-28T00:00:00Z");
        cleared.cleared_at = Some("2026-12-28T01:00:00Z".into());
        assert!(!alert_is_active(&expired, now));
        assert!(!alert_is_active(&cleared, now));
        assert!(pick_winning_alert(&[expired, cleared], now).is_none());
    }

    #[test]
    fn client_targeting_and_all_displays() {
        let mut alert = sample_alert("t", 50, "2026-12-28T00:00:00Z");
        alert.target_scope = SCOPE_CLIENTS.into();
        let targets = vec![("player-a".into(), None), ("player-b".into(), Some(1))];
        assert!(target_matches(&alert, &targets, "player-a", Some(0)));
        assert!(target_matches(&alert, &targets, "player-a", Some(3)));
        assert!(!target_matches(&alert, &targets, "player-c", Some(0)));
        assert!(target_matches(&alert, &targets, "player-b", Some(1)));
        assert!(!target_matches(&alert, &targets, "player-b", Some(0)));
    }

    #[test]
    fn tags_scope_is_reserved_and_does_not_deliver() {
        let mut alert = sample_alert("t", 50, "2026-12-28T00:00:00Z");
        alert.target_scope = "tags".into();
        assert!(!target_matches(&alert, &[], "player-a", Some(0)));
    }

    #[test]
    fn screen_status_covers_board_states() {
        assert_eq!(
            screen_status(Some(true), true, Some("displayed"), true),
            "displayed"
        );
        assert_eq!(
            screen_status(Some(true), true, Some("received"), true),
            "received"
        );
        assert_eq!(screen_status(Some(true), true, None, true), "pending");
        assert_eq!(screen_status(Some(true), false, None, true), "offline");
        assert_eq!(screen_status(Some(false), true, None, true), "unsupported");
        assert_eq!(screen_status(None, true, None, true), "unsupported");
    }
}

#[cfg(test)]
mod integration {
    use super::*;
    use crate::api::{register_client, ClientRegisterRequest, RuntimeState};
    use crate::middleware::AuthenticatedPrincipal;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, Uri};
    use axum::Json;

    fn admin() -> AuthenticatedPrincipal {
        AuthenticatedPrincipal {
            username: "ada.admin".into(),
            role: "admin".into(),
        }
    }

    async fn register(
        repository: &ClientRepository,
        client_id: &str,
        token: &str,
        emergency: bool,
    ) {
        std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
        let payload: ClientRegisterRequest = serde_json::from_value(json!({
            "client_id": client_id,
            "hostname": client_id,
            "client_agent": true,
            "client_auth_token": token,
            "emergency": emergency,
            "displays": [{"display_index": 0, "enabled": true, "connector": "HDMI-1"}],
        }))
        .expect("register payload");
        let state = RuntimeState::postgres(repository.postgres_store());
        let _ = register_client(
            State(state),
            HeaderMap::new(),
            Uri::from_static("/api/clients/register"),
            Json(payload),
        )
        .await
        .expect("register");
    }

    #[tokio::test]
    async fn migration_creates_emergency_tables() {
        let repository = crate::test_db::repo().await;
        let db = repository.postgres_store();
        let tables: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query(
                "SELECT table_name FROM information_schema.tables WHERE table_name LIKE 'emergency_%' ORDER BY table_name",
                &[],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(
            tables,
            vec![
                "emergency_alert_acks".to_string(),
                "emergency_alert_targets".to_string(),
                "emergency_alerts".to_string(),
                "emergency_cap_area_mappings".to_string(),
                "emergency_cap_feeds".to_string(),
                "emergency_webhook_nonces".to_string(),
                "emergency_webhooks".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn trigger_delivery_priority_expiry_ack_and_clear() {
        let repository = crate::test_db::repo().await;
        let token_a = "a".repeat(32);
        let token_b = "b".repeat(32);
        register(&repository, "player-a", &token_a, true).await;
        register(&repository, "player-b", &token_b, false).await;

        let created = trigger_alert(
            State(repository.clone()),
            Extension(admin()),
            Json(TriggerAlertRequest {
                template: Some("lockdown".into()),
                title: None,
                message: None,
                severity: None,
                layout_id: None,
                target_scope: Some("all".into()),
                client_ids: vec![],
                target_value: None,
                display_index: None,
                expires_at: None,
                priority: None,
                source: None,
            }),
        )
        .await
        .expect("trigger")
        .0;
        assert_eq!(created["title"], "LOCKDOWN");
        assert_eq!(created["source"], "manual");
        let alert_id = created["id"].as_str().unwrap().to_string();

        let delivery = winning_delivery_for(&repository, "player-a", Some(0))
            .await
            .unwrap()
            .expect("delivery");
        assert_eq!(delivery.title, "LOCKDOWN");

        let targeted = trigger_alert(
            State(repository.clone()),
            Extension(admin()),
            Json(TriggerAlertRequest {
                template: Some("severe_weather".into()),
                title: None,
                message: None,
                severity: None,
                layout_id: None,
                target_scope: Some("clients".into()),
                client_ids: vec!["player-b".into()],
                target_value: None,
                display_index: None,
                expires_at: None,
                priority: Some(10),
                source: None,
            }),
        )
        .await
        .expect("targeted")
        .0;
        assert_eq!(targeted["target_scope"], "clients");
        let still = winning_delivery_for(&repository, "player-a", Some(0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(still.title, "LOCKDOWN");
        let for_b = winning_delivery_for(&repository, "player-b", Some(0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(for_b.title, "LOCKDOWN");

        let mut headers = HeaderMap::new();
        headers.insert("X-SCREENTRA-CLIENT-TOKEN", token_a.parse().unwrap());
        let auth = crate::auth::AuthState::from_env();
        std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
        let _ = post_ack(
            State(repository.clone()),
            Extension(auth),
            headers,
            Path("player-a".into()),
            Json(EmergencyAckRequest {
                alert_id: alert_id.clone(),
                version: 1,
                display_index: 0,
                state: "received".into(),
            }),
        )
        .await
        .expect("ack received");
        let mut headers = HeaderMap::new();
        headers.insert("X-SCREENTRA-CLIENT-TOKEN", token_a.parse().unwrap());
        let _ = post_ack(
            State(repository.clone()),
            Extension(crate::auth::AuthState::from_env()),
            headers,
            Path("player-a".into()),
            Json(EmergencyAckRequest {
                alert_id: alert_id.clone(),
                version: 1,
                display_index: 0,
                state: "displayed".into(),
            }),
        )
        .await
        .expect("ack displayed");

        let status = alert_status(State(repository.clone()), None, Path(alert_id.clone()))
            .await
            .expect("status")
            .0;
        let screens = status["screens"].as_array().unwrap();
        let a = screens
            .iter()
            .find(|row| row["client_id"] == "player-a")
            .unwrap();
        assert_eq!(a["status"], "displayed");
        let b = screens
            .iter()
            .find(|row| row["client_id"] == "player-b")
            .unwrap();
        assert_eq!(b["status"], "unsupported");

        let _ = clear_alert(
            State(repository.clone()),
            Extension(admin()),
            Path(alert_id.clone()),
        )
        .await
        .expect("clear");
        let after = winning_delivery_for(&repository, "player-a", Some(0))
            .await
            .unwrap();
        assert!(after.is_none());
        let only_b = winning_delivery_for(&repository, "player-b", Some(0))
            .await
            .unwrap()
            .expect("player-b still targeted by weather");
        assert_eq!(only_b.title, "SEVERE WEATHER");
        assert!(winning_delivery_for(&repository, "player-a", Some(0))
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn expired_alert_is_not_delivered() {
        let repository = crate::test_db::repo().await;
        register(&repository, "player-exp", &"c".repeat(32), true).await;
        let past = (Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let _ = trigger_alert(
            State(repository.clone()),
            Extension(admin()),
            Json(TriggerAlertRequest {
                template: Some("evacuation".into()),
                title: None,
                message: None,
                severity: None,
                layout_id: None,
                target_scope: Some("all".into()),
                client_ids: vec![],
                target_value: None,
                display_index: None,
                expires_at: Some(past),
                priority: None,
                source: None,
            }),
        )
        .await
        .expect("trigger expired");
        let delivery = winning_delivery_for(&repository, "player-exp", Some(0))
            .await
            .unwrap();
        assert!(delivery.is_none());
    }

    #[tokio::test]
    async fn register_includes_emergency_and_legacy_clients_still_parse() {
        let repository = crate::test_db::repo().await;
        let token = "d".repeat(32);
        register(&repository, "player-reg", &token, true).await;
        std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
        let _ = trigger_alert(
            State(repository.clone()),
            Extension(admin()),
            Json(TriggerAlertRequest {
                template: Some("shelter_in_place".into()),
                title: None,
                message: None,
                severity: None,
                layout_id: None,
                target_scope: Some("all".into()),
                client_ids: vec![],
                target_value: None,
                display_index: None,
                expires_at: None,
                priority: None,
                source: None,
            }),
        )
        .await
        .unwrap();
        std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
        let payload: ClientRegisterRequest = serde_json::from_value(json!({
            "client_id": "player-reg",
            "hostname": "player-reg",
            "client_agent": true,
            "client_auth_token": token,
            "emergency": true,
        }))
        .unwrap();
        let state = RuntimeState::postgres(repository.postgres_store());
        let value = register_client(
            State(state),
            HeaderMap::new(),
            Uri::from_static("/api/clients/register"),
            Json(payload),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(value["emergency"]["title"], "SHELTER IN PLACE");
        let seconds = value["next_checkin_seconds"].as_u64().unwrap();
        assert!((5..=10).contains(&seconds), "{seconds}");

        let legacy: ClientRegisterRequest = serde_json::from_value(json!({
            "client_id": "legacy-player",
            "hostname": "legacy-player",
            "client_agent": true
        }))
        .unwrap();
        assert!(legacy.emergency.is_none());
    }
}
