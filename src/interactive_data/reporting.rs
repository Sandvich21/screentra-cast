//! Per-column data reporting: capture value events, aggregate reports, prune, and clear.
//!
//! Events live in the internal `data_report_events` table. Capture never fails a
//! kiosk submission: insert errors are logged and the write path continues.

use super::{
    audit_stmt, csv_cell, is_blank, load_fields, now, q, table_or_404, tx, tx_err, x, DVal, FieldSpec,
    OpError, Principal, TableRow,
};
use crate::api::ClientRepository;
use axum::{
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{Duration, NaiveDate, TimeZone, Utc};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const DEFAULT_RANGE_DAYS: i64 = 30;
const FREQUENT_LIMIT: usize = 50;
const PRUNE_BATCH: i64 = 5_000;
const EXPORT_LIMIT: i64 = 100_000;

pub fn field_reports(field: &FieldSpec) -> bool {
    field.config.get("reporting").and_then(Value::as_bool).unwrap_or(false)
}

fn display_text(field: &FieldSpec, value: &Value) -> String {
    if is_blank(value) {
        return String::new();
    }
    match value {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(true) => "Yes".into(),
        Value::Bool(false) => "No".into(),
        Value::Array(items) => items.iter().map(|item| display_text(field, item)).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("; "),
        Value::Object(map) => {
            let name = map.get("name").and_then(Value::as_str).unwrap_or("").trim();
            let email = map.get("email").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            match (name.is_empty(), email) {
                (false, Some(email)) if field.field_type == "directory_person" => format!("{name} <{email}>"),
                (false, _) => name.to_string(),
                (true, Some(email)) => email.to_string(),
                _ => String::new(),
            }
        }
        _ => String::new(),
    }
}

fn directory_email(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => map
            .get("email")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase()),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.contains('@') && !trimmed.contains(' ') {
                Some(trimmed.to_ascii_lowercase())
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn normalize_value(field: &FieldSpec, value: &Value) -> Option<String> {
    if is_blank(value) {
        return None;
    }
    if field.field_type == "directory_person" {
        if let Some(email) = directory_email(value) {
            return Some(email);
        }
    }
    let text = display_text(field, value);
    if text.is_empty() {
        None
    } else {
        Some(text.to_lowercase())
    }
}

pub fn parse_numeric(field: &FieldSpec, value: &Value) -> Option<f64> {
    if is_blank(value) {
        return None;
    }
    let parsed = match value {
        Value::Number(n) => n.as_f64(),
        Value::Bool(_) => None,
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }?;
    if !parsed.is_finite() {
        return None;
    }
    if matches!(field.field_type.as_str(), "integer" | "number") || value.as_f64().is_some() || value.as_str().is_some() {
        Some(parsed)
    } else {
        None
    }
}

fn values_equal(field: &FieldSpec, left: &Value, right: &Value) -> bool {
    match (normalize_value(field, left), normalize_value(field, right)) {
        (None, None) => true,
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

struct PendingEvent {
    field_id: String,
    field_key: String,
    event_kind: &'static str,
    value_text: Option<String>,
    value_norm: Option<String>,
    value_num: Option<f64>,
    prev_text: Option<String>,
}

fn insert_events_for(fields: &[FieldSpec], values: &Map<String, Value>) -> Vec<PendingEvent> {
    let mut out = Vec::new();
    for field in fields.iter().filter(|f| f.visible() && field_reports(f)) {
        let value = values.get(&field.key).cloned().unwrap_or(Value::Null);
        if is_blank(&value) {
            continue;
        }
        out.push(PendingEvent {
            field_id: field.id.clone(),
            field_key: field.key.clone(),
            event_kind: "set",
            value_text: Some(display_text(field, &value)),
            value_norm: normalize_value(field, &value),
            value_num: parse_numeric(field, &value),
            prev_text: None,
        });
    }
    out
}

fn update_events_for(
    fields: &[FieldSpec],
    before: &Map<String, Value>,
    after: &Map<String, Value>,
    touched: Option<&[String]>,
) -> Vec<PendingEvent> {
    let mut out = Vec::new();
    for field in fields.iter().filter(|f| f.visible() && field_reports(f)) {
        if let Some(keys) = touched {
            if !keys.iter().any(|key| key == &field.key) {
                continue;
            }
        }
        let old = before.get(&field.key).cloned().unwrap_or(Value::Null);
        let new = after.get(&field.key).cloned().unwrap_or(Value::Null);
        let old_blank = is_blank(&old);
        let new_blank = is_blank(&new);
        if old_blank && new_blank {
            continue;
        }
        if values_equal(field, &old, &new) {
            continue;
        }
        if old_blank && !new_blank {
            out.push(PendingEvent {
                field_id: field.id.clone(),
                field_key: field.key.clone(),
                event_kind: "set",
                value_text: Some(display_text(field, &new)),
                value_norm: normalize_value(field, &new),
                value_num: parse_numeric(field, &new),
                prev_text: None,
            });
        } else if !old_blank && new_blank {
            out.push(PendingEvent {
                field_id: field.id.clone(),
                field_key: field.key.clone(),
                event_kind: "cleared",
                value_text: None,
                value_norm: None,
                value_num: None,
                prev_text: Some(display_text(field, &old)),
            });
        } else {
            out.push(PendingEvent {
                field_id: field.id.clone(),
                field_key: field.key.clone(),
                event_kind: "changed",
                value_text: Some(display_text(field, &new)),
                value_norm: normalize_value(field, &new),
                value_num: parse_numeric(field, &new),
                prev_text: Some(display_text(field, &old)),
            });
        }
    }
    out
}

async fn write_events(
    repo: &ClientRepository,
    table_id: &str,
    record_id: Option<&str>,
    submission_id: Option<&str>,
    source: &str,
    events: &[PendingEvent],
) -> Result<(), String> {
    for event in events {
        let num = event.value_num.map(|n| n.to_string()).unwrap_or_default();
        x(
            repo,
            "INSERT INTO data_report_events (id, table_id, field_id, field_key, record_id, submission_id, source, event_kind, value_text, value_norm, value_num, prev_text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, CASE WHEN ?11 = '' THEN NULL ELSE CAST(?11 AS DOUBLE PRECISION) END, ?12) \
             ON CONFLICT (table_id, field_id, submission_id) WHERE submission_id IS NOT NULL DO NOTHING",
            &[
                DVal::t(Uuid::new_v4().to_string()),
                DVal::t(table_id),
                DVal::t(&event.field_id),
                DVal::t(&event.field_key),
                DVal::ot(record_id),
                DVal::ot(submission_id),
                DVal::t(source),
                DVal::t(event.event_kind),
                DVal::ot(event.value_text.as_deref()),
                DVal::ot(event.value_norm.as_deref()),
                DVal::t(&num),
                DVal::ot(event.prev_text.as_deref()),
            ],
        )
        .await?;
    }
    Ok(())
}

pub async fn capture_insert_best_effort(
    repo: &ClientRepository,
    table: &TableRow,
    fields: &[FieldSpec],
    record_id: &str,
    submission_id: Option<&str>,
    source: &str,
    values: &Map<String, Value>,
) {
    let events = insert_events_for(fields, values);
    if events.is_empty() {
        return;
    }
    if let Err(error) = write_events(repo, &table.id, Some(record_id), submission_id, source, &events).await {
        log::warn!("data reporting capture ({source}) failed for table {}: {error}", table.id);
    }
}

pub async fn capture_update_best_effort(
    repo: &ClientRepository,
    table: &TableRow,
    fields: &[FieldSpec],
    record_id: &str,
    submission_id: Option<&str>,
    source: &str,
    before: &Map<String, Value>,
    after: &Map<String, Value>,
    touched: Option<&[String]>,
) {
    let events = update_events_for(fields, before, after, touched);
    if events.is_empty() {
        return;
    }
    if let Err(error) = write_events(repo, &table.id, Some(record_id), submission_id, source, &events).await {
        log::warn!("data reporting capture ({source}) failed for table {}: {error}", table.id);
    }
}

pub async fn prune_expired_events(repo: &ClientRepository) -> Result<u64, String> {
    let mut total = 0u64;
    loop {
        let deleted = x(
            repo,
            "DELETE FROM data_report_events WHERE id IN ( \
                SELECT e.id FROM data_report_events e \
                INNER JOIN data_tables t ON t.id = e.table_id \
                WHERE t.report_retention_days > 0 \
                  AND e.occurred_at < NOW() - make_interval(days => t.report_retention_days::int) \
                LIMIT ?1 \
             )",
            &[DVal::i(PRUNE_BATCH)],
        )
        .await?;
        total += deleted;
        if deleted < PRUNE_BATCH as u64 {
            break;
        }
    }
    Ok(total)
}

fn parse_bound(raw: Option<&str>, end_of_day: bool) -> Result<Option<chrono::DateTime<Utc>>, OpError> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else { return Ok(None) };
    if text.len() > 64 || text.chars().any(char::is_control) {
        return Err(OpError::Invalid("Invalid date range".into()));
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(text) {
        return Ok(Some(dt.with_timezone(&Utc)));
    }
    let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| OpError::Invalid("Use dates as YYYY-MM-DD".into()))?;
    let naive = if end_of_day {
        date.and_hms_opt(23, 59, 59).unwrap()
    } else {
        date.and_hms_opt(0, 0, 0).unwrap()
    };
    Ok(Some(Utc.from_utc_datetime(&naive)))
}

#[derive(Debug, Deserialize, Default)]
pub struct ReportQuery {
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub bucket: Option<String>,
    #[serde(default)]
    pub field_id: Option<String>,
}

struct ResolvedRange {
    from: chrono::DateTime<Utc>,
    to: chrono::DateTime<Utc>,
    bucket: String,
    field_id: Option<String>,
}

fn resolve_query(query: &ReportQuery) -> Result<ResolvedRange, OpError> {
    let to = parse_bound(query.to.as_deref(), true)?.unwrap_or_else(Utc::now);
    let from = parse_bound(query.from.as_deref(), false)?.unwrap_or_else(|| to - Duration::days(DEFAULT_RANGE_DAYS));
    if from > to {
        return Err(OpError::Invalid("The start date must be on or before the end date".into()));
    }
    let bucket = match query.bucket.as_deref().unwrap_or("day") {
        "day" | "week" | "month" => query.bucket.clone().unwrap_or_else(|| "day".into()),
        _ => return Err(OpError::Invalid("bucket must be day, week, or month".into())),
    };
    let field_id = query
        .field_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.len() > 64 || s.chars().any(char::is_control) {
                Err(OpError::Invalid("Invalid field".into()))
            } else {
                Ok(s.to_string())
            }
        })
        .transpose()?;
    Ok(ResolvedRange { from, to, bucket, field_id })
}

fn rfc3339(dt: chrono::DateTime<Utc>) -> String {
    dt.to_rfc3339()
}

async fn reported_columns(repo: &ClientRepository, table_id: &str) -> Result<Vec<Value>, OpError> {
    let fields = load_fields(repo, table_id).await?;
    let history = q(
        repo,
        "SELECT DISTINCT field_id, field_key FROM data_report_events WHERE table_id = ?1",
        &[DVal::t(table_id)],
    )
    .await?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut columns = Vec::new();
    for field in &fields {
        let reporting = field_reports(field);
        let has_events = history.iter().any(|row| row[0].s() == field.id);
        if reporting || has_events {
            seen.insert(field.id.clone());
            columns.push(json!({
                "field_id": field.id,
                "field_key": field.key,
                "label": field.label,
                "type": field.field_type,
                "reporting": reporting,
                "hidden": !field.visible(),
                "has_events": has_events,
            }));
        }
    }
    for row in history {
        if seen.insert(row[0].s()) {
            columns.push(json!({
                "field_id": row[0].s(),
                "field_key": row[1].s(),
                "label": row[1].s(),
                "type": "text",
                "reporting": false,
                "hidden": true,
                "has_events": true,
            }));
        }
    }
    Ok(columns)
}

fn event_filters(range: &ResolvedRange, table_id: &str) -> (String, Vec<DVal>) {
    let mut sql = " table_id = ?1 AND occurred_at >= (?2::text)::timestamptz AND occurred_at <= (?3::text)::timestamptz".to_string();
    let mut params = vec![DVal::t(table_id), DVal::t(rfc3339(range.from)), DVal::t(rfc3339(range.to))];
    if let Some(field_id) = &range.field_id {
        params.push(DVal::t(field_id));
        sql.push_str(&format!(" AND field_id = ?{}", params.len()));
    }
    (sql, params)
}

fn parse_i64(value: &DVal) -> i64 {
    value.int().unwrap_or(0)
}

fn parse_f64(value: &DVal) -> Option<f64> {
    value.text().and_then(|s| s.parse().ok()).or_else(|| value.int().map(|n| n as f64))
}

async fn summary_for(repo: &ClientRepository, filters: &str, params: &[DVal]) -> Result<Value, OpError> {
    let rows = q(
        repo,
        &format!(
            "SELECT COUNT(*), \
                    COUNT(*) FILTER (WHERE event_kind = 'set'), \
                    COUNT(*) FILTER (WHERE event_kind = 'changed'), \
                    COUNT(*) FILTER (WHERE event_kind = 'cleared'), \
                    COUNT(DISTINCT value_norm) FILTER (WHERE event_kind <> 'cleared' AND value_norm IS NOT NULL) \
             FROM data_report_events WHERE {filters}"
        ),
        params,
    )
    .await?;
    let row = rows.first();
    Ok(json!({
        "total_events": row.map(|r| parse_i64(&r[0])).unwrap_or(0),
        "set_count": row.map(|r| parse_i64(&r[1])).unwrap_or(0),
        "changed_count": row.map(|r| parse_i64(&r[2])).unwrap_or(0),
        "cleared_count": row.map(|r| parse_i64(&r[3])).unwrap_or(0),
        "unique_values": row.map(|r| parse_i64(&r[4])).unwrap_or(0),
    }))
}

async fn frequent_for(repo: &ClientRepository, filters: &str, params: &[DVal]) -> Result<(Vec<Value>, i64), OpError> {
    let totals = q(
        repo,
        &format!("SELECT COUNT(*) FROM data_report_events WHERE {filters} AND event_kind <> 'cleared' AND value_norm IS NOT NULL"),
        params,
    )
    .await?;
    let denom = totals.first().map(|r| parse_i64(&r[0])).unwrap_or(0).max(0);
    let rows = q(
        repo,
        &format!(
            "SELECT value_norm, \
                    (ARRAY_AGG(value_text ORDER BY occurred_at DESC))[1], \
                    COUNT(*), \
                    CAST(MAX(occurred_at) AS TEXT) \
             FROM data_report_events \
             WHERE {filters} AND event_kind <> 'cleared' AND value_norm IS NOT NULL \
             GROUP BY value_norm \
             ORDER BY COUNT(*) DESC, MAX(occurred_at) DESC \
             LIMIT {FREQUENT_LIMIT}"
        ),
        params,
    )
    .await?;
    let items = rows
        .iter()
        .map(|row| {
            let count = parse_i64(&row[2]);
            let percent = if denom > 0 { (count as f64) * 100.0 / (denom as f64) } else { 0.0 };
            json!({
                "value": row[0].s(),
                "label": row[1].text().filter(|s| !s.is_empty()).unwrap_or_else(|| row[0].s()),
                "count": count,
                "percent": (percent * 10.0).round() / 10.0,
                "returning": count >= 2,
                "last_seen": row[3].text(),
            })
        })
        .collect();
    let cleared = q(
        repo,
        &format!("SELECT COUNT(*) FROM data_report_events WHERE {filters} AND event_kind = 'cleared'"),
        params,
    )
    .await?;
    Ok((items, cleared.first().map(|r| parse_i64(&r[0])).unwrap_or(0)))
}

async fn trend_for(repo: &ClientRepository, filters: &str, params: &[DVal], bucket: &str) -> Result<Vec<Value>, OpError> {
    let trunc = match bucket {
        "week" => "week",
        "month" => "month",
        _ => "day",
    };
    let rows = q(
        repo,
        &format!(
            "SELECT CAST(date_trunc('{trunc}', occurred_at) AS TEXT), \
                    COUNT(*), \
                    COUNT(*) FILTER (WHERE event_kind = 'set'), \
                    COUNT(*) FILTER (WHERE event_kind = 'changed'), \
                    COUNT(*) FILTER (WHERE event_kind = 'cleared'), \
                    CAST(SUM(value_num) AS TEXT), \
                    CAST(AVG(value_num) AS TEXT) \
             FROM data_report_events WHERE {filters} \
             GROUP BY 1 ORDER BY 1"
        ),
        params,
    )
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            json!({
                "bucket": row[0].s(),
                "total": parse_i64(&row[1]),
                "sets": parse_i64(&row[2]),
                "changes": parse_i64(&row[3]),
                "clears": parse_i64(&row[4]),
                "sum": parse_f64(&row[5]),
                "avg": parse_f64(&row[6]),
            })
        })
        .collect())
}

async fn numeric_for(repo: &ClientRepository, filters: &str, params: &[DVal]) -> Result<Option<Value>, OpError> {
    let rows = q(
        repo,
        &format!(
            "SELECT COUNT(value_num), CAST(SUM(value_num) AS TEXT), CAST(AVG(value_num) AS TEXT), CAST(MIN(value_num) AS TEXT), CAST(MAX(value_num) AS TEXT) \
             FROM data_report_events WHERE {filters} AND value_num IS NOT NULL AND event_kind <> 'cleared'"
        ),
        params,
    )
    .await?;
    let Some(row) = rows.first() else { return Ok(None) };
    let count = parse_i64(&row[0]);
    if count == 0 {
        return Ok(None);
    }
    Ok(Some(json!({
        "count": count,
        "sum": parse_f64(&row[1]),
        "avg": parse_f64(&row[2]),
        "min": parse_f64(&row[3]),
        "max": parse_f64(&row[4]),
    })))
}

pub async fn build_report(repo: &ClientRepository, table: &TableRow, query: &ReportQuery) -> Result<Value, OpError> {
    let range = resolve_query(query)?;
    let columns = reported_columns(repo, &table.id).await?;
    let (filters, params) = event_filters(&range, &table.id);
    let summary = summary_for(repo, &filters, &params).await?;
    let selected: Vec<Value> = if let Some(field_id) = &range.field_id {
        columns.iter().filter(|c| c["field_id"] == json!(field_id)).cloned().collect()
    } else {
        columns.clone()
    };
    let mut fields = Vec::new();
    for column in selected {
        let field_id = column["field_id"].as_str().unwrap_or("").to_string();
        let mut field_params = params.clone();
        let field_filters = if range.field_id.is_some() {
            filters.clone()
        } else {
            field_params.push(DVal::t(&field_id));
            format!("{filters} AND field_id = ?{}", field_params.len())
        };
        let field_summary = summary_for(repo, &field_filters, &field_params).await?;
        let (frequent, cleared_count) = frequent_for(repo, &field_filters, &field_params).await?;
        let trend = trend_for(repo, &field_filters, &field_params, &range.bucket).await?;
        let numeric = numeric_for(repo, &field_filters, &field_params).await?;
        fields.push(json!({
            "field_id": field_id,
            "field_key": column["field_key"],
            "label": column["label"],
            "type": column["type"],
            "reporting": column["reporting"],
            "summary": field_summary,
            "frequent": frequent,
            "cleared_count": cleared_count,
            "trend": trend,
            "numeric": numeric,
        }));
    }
    Ok(json!({
        "table_id": table.id,
        "report_retention_days": table.report_retention_days,
        "report_include_admin": table.report_include_admin,
        "from": rfc3339(range.from),
        "to": rfc3339(range.to),
        "bucket": range.bucket,
        "field_id": range.field_id,
        "columns": columns,
        "summary": summary,
        "fields": fields,
    }))
}

pub async fn build_report_csv(repo: &ClientRepository, table: &TableRow, query: &ReportQuery) -> Result<String, OpError> {
    let range = resolve_query(query)?;
    let (filters, params) = event_filters(&range, &table.id);
    let fields = load_fields(repo, &table.id).await?;
    let labels: HashMap<String, String> = fields.iter().map(|f| (f.id.clone(), f.label.clone())).collect();
    let rows = q(
        repo,
        &format!(
            "SELECT CAST(occurred_at AS TEXT), field_id, field_key, event_kind, source, value_text, prev_text, record_id, submission_id, CAST(value_num AS TEXT) \
             FROM data_report_events WHERE {filters} ORDER BY occurred_at DESC, id DESC LIMIT {EXPORT_LIMIT}"
        ),
        &params,
    )
    .await?;
    let mut out = String::from("occurred_at,field_id,field_key,field_label,event_kind,source,value_text,prev_text,record_id,submission_id,value_num\n");
    for row in rows {
        let field_id = row[1].s();
        let label = labels.get(&field_id).cloned().unwrap_or_else(|| row[2].s());
        let cells = [
            csv_cell(&row[0].s()),
            csv_cell(&field_id),
            csv_cell(&row[2].s()),
            csv_cell(&label),
            csv_cell(&row[3].s()),
            csv_cell(&row[4].s()),
            csv_cell(&row[5].s()),
            csv_cell(&row[6].s()),
            csv_cell(&row[7].s()),
            csv_cell(&row[8].s()),
            csv_cell(&row[9].s()),
        ];
        out.push_str(&cells.join(","));
        out.push('\n');
    }
    Ok(out)
}

pub async fn clear_report_events(repo: &ClientRepository, table_id: &str, field_id: Option<&str>) -> Result<u64, OpError> {
    if let Some(field_id) = field_id {
        x(repo, "DELETE FROM data_report_events WHERE table_id = ?1 AND field_id = ?2", &[DVal::t(table_id), DVal::t(field_id)])
            .await
            .map_err(OpError::Internal)
    } else {
        x(repo, "DELETE FROM data_report_events WHERE table_id = ?1", &[DVal::t(table_id)])
            .await
            .map_err(OpError::Internal)
    }
}

#[derive(Debug, Deserialize)]
pub struct ReportingSettingsPayload {
    #[serde(default)]
    pub report_retention_days: Option<i64>,
    #[serde(default)]
    pub report_include_admin: Option<bool>,
}

pub(crate) async fn reporting_settings_handler(
    State(repo): State<ClientRepository>,
    Extension(principal): Principal,
    Path(id): Path<String>,
    Json(body): Json<ReportingSettingsPayload>,
) -> Result<Json<Value>, OpError> {
    let table = table_or_404(&repo, &id).await?;
    let retention = match body.report_retention_days {
        Some(days) if days == 0 || (1..=3650).contains(&days) => days,
        Some(_) => return Err(OpError::Invalid("Reporting retention must be 0 (keep until cleared) or 1 to 3650 days".into())),
        None => table.report_retention_days,
    };
    let include_admin = body.report_include_admin.unwrap_or(table.report_include_admin);
    tx(
        &repo,
        &[
            super::st(
                "UPDATE data_tables SET report_retention_days = ?1, report_include_admin = ?2, updated_at = ?3 WHERE id = ?4",
                vec![DVal::i(retention), DVal::i(include_admin as i64), DVal::t(now()), DVal::t(&id)],
            ),
            audit_stmt(
                Some(&principal.username),
                "table.reporting_settings",
                Some(&id),
                Some(&table.name),
                &json!({
                    "from": {"report_retention_days": table.report_retention_days, "report_include_admin": table.report_include_admin},
                    "to": {"report_retention_days": retention, "report_include_admin": include_admin},
                }),
            ),
        ],
    )
    .await
    .map_err(|e| tx_err(e, "Table"))?;
    Ok(Json(json!({
        "report_retention_days": retention,
        "report_include_admin": include_admin,
    })))
}

pub(crate) async fn reports_handler(
    State(repo): State<ClientRepository>,
    Path(id): Path<String>,
    Query(query): Query<ReportQuery>,
) -> Result<Json<Value>, OpError> {
    let table = table_or_404(&repo, &id).await?;
    Ok(Json(build_report(&repo, &table, &query).await?))
}

pub(crate) async fn reports_export_handler(
    State(repo): State<ClientRepository>,
    Extension(principal): Principal,
    Path(id): Path<String>,
    Query(query): Query<ReportQuery>,
) -> Result<Response, OpError> {
    let table = table_or_404(&repo, &id).await?;
    let csv = build_report_csv(&repo, &table, &query).await?;
    let _ = tx(
        &repo,
        &[audit_stmt(
            Some(&principal.username),
            "reports.export",
            Some(&id),
            Some(&table.name),
            &json!({"bytes": csv.len(), "field_id": query.field_id}),
        )],
    )
    .await;
    let filename = format!("{}-reports-{}.csv", table.slug, Utc::now().format("%Y%m%d-%H%M%S"));
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{filename}\"")),
        ],
        format!("\u{feff}{csv}"),
    )
        .into_response())
}

#[derive(Debug, Deserialize, Default)]
pub struct ClearReportsQuery {
    #[serde(default)]
    pub field_id: Option<String>,
}

pub(crate) async fn clear_reports_handler(
    State(repo): State<ClientRepository>,
    Extension(principal): Principal,
    Path(id): Path<String>,
    Query(query): Query<ClearReportsQuery>,
) -> Result<Json<Value>, OpError> {
    let table = table_or_404(&repo, &id).await?;
    let field_id = query.field_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if let Some(field_id) = field_id {
        if field_id.len() > 64 || field_id.chars().any(char::is_control) {
            return Err(OpError::Invalid("Invalid field".into()));
        }
    }
    let deleted = clear_report_events(&repo, &id, field_id).await?;
    tx(
        &repo,
        &[audit_stmt(
            Some(&principal.username),
            "reports.clear",
            Some(&id),
            field_id.or(Some(table.name.as_str())),
            &json!({"deleted": deleted, "field_id": field_id}),
        )],
    )
    .await
    .map_err(|e| tx_err(e, "Report"))?;
    Ok(Json(json!({ "deleted": deleted })))
}

use axum::Extension;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interactive_data::{
        attach_data_capture, commit_schema, convert_field, create_table, load_table, set_binding, submit_record,
        version_fields, ConvertPayload, FieldInput, LayoutBinding, NewTable, RowUpdate, SubmitOutcome, SubmitPayload,
    };
    use std::collections::BTreeMap;

    fn text_field(label: &str, key: &str, reporting: bool) -> FieldInput {
        FieldInput {
            label: Some(label.into()),
            key: Some(key.into()),
            field_type: Some("text".into()),
            config: Some(json!({ "reporting": reporting })),
            ..Default::default()
        }
    }

    async fn event_rows(repo: &ClientRepository, table_id: &str) -> Vec<Vec<DVal>> {
        q(
            repo,
            "SELECT field_key, event_kind, value_text, value_norm, prev_text, source, submission_id FROM data_report_events WHERE table_id = ?1 ORDER BY occurred_at, id",
            &[DVal::t(table_id)],
        )
        .await
        .unwrap()
    }

    #[test]
    fn reporting_flag_survives_clean_and_omitted_patch() {
        let cleaned = crate::interactive_data::clean_field_config("text", &json!({"reporting": true, "max_len": 40})).unwrap();
        assert_eq!(cleaned["reporting"], json!(true));
        assert_eq!(cleaned["max_len"], json!(40));
        let mut next = crate::interactive_data::clean_field_config("text", &json!({"max_len": 12})).unwrap();
        crate::interactive_data::keep_reporting_flag(&mut next, &cleaned, Some(&json!({"max_len": 12})));
        assert_eq!(next["reporting"], json!(true));
        crate::interactive_data::keep_reporting_flag(&mut next, &cleaned, Some(&json!({"reporting": false})));
        assert!(next.get("reporting").is_none());
    }

    #[test]
    fn directory_person_normalizes_by_email() {
        let mut field = FieldSpec {
            id: "p".into(),
            key: "person".into(),
            label: "Person".into(),
            field_type: "directory_person".into(),
            required: false,
            unique: false,
            default: None,
            config: json!({"include_email": true, "reporting": true}),
            pii: true,
            position: 0,
            added_in_version: 1,
            hidden_in_version: None,
        };
        let value = json!({"name": "Jane Doe", "email": "Jane@Example.COM"});
        assert_eq!(normalize_value(&field, &value).as_deref(), Some("jane@example.com"));
        field.field_type = "text".into();
        assert_eq!(normalize_value(&field, &json!("  Jane  ")).as_deref(), Some("jane"));
    }

    #[tokio::test]
    async fn migration_adds_reporting_table_and_settings() {
        let repo = crate::test_db::repo().await;
        let tables = q(&repo, "SELECT COUNT(*) FROM information_schema.tables WHERE table_name = 'data_report_events'", &[])
            .await
            .unwrap();
        assert_eq!(tables[0][0].int(), Some(1));
        let (table, _) = create_table(
            &repo,
            NewTable {
                name: "Report settings",
                description: None,
                fields: vec![text_field("Name", "name", false)],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "directory",
                key_field: None,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(table.report_retention_days, 90);
        assert!(!table.report_include_admin);
        let listed = load_table(&repo, &table.id).await.unwrap().unwrap();
        assert_eq!(listed.report_retention_days, 90);
    }

    #[tokio::test]
    async fn field_edit_and_conversion_keep_reporting_and_migrate_events() {
        let repo = crate::test_db::repo().await;
        let (table, fields) = create_table(
            &repo,
            NewTable {
                name: "Convert reporting",
                description: None,
                fields: vec![
                    FieldInput {
                        label: Some("Qty".into()),
                        field_type: Some("text".into()),
                        config: Some(json!({"reporting": true})),
                        ..Default::default()
                    },
                ],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "directory",
                key_field: None,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(fields[0].config["reporting"], json!(true));
        let mut values = Map::new();
        values.insert(fields[0].key.clone(), json!("4"));
        crate::interactive_data::directory::save_directory_record(&repo, &table.id, None, values, false, Some("ada"))
            .await
            .unwrap();
        // Admin capture is off by default; write a kiosk-style event directly through capture.
        capture_insert_best_effort(&repo, &table, &load_fields(&repo, &table.id).await.unwrap(), "rec-1", Some("sub-1"), "kiosk_insert", &{
            let mut map = Map::new();
            map.insert(fields[0].key.clone(), json!("4"));
            map
        })
        .await;
        let patched = crate::interactive_data::clean_field_config("text", &json!({"max_len": 20})).unwrap();
        let mut kept = patched;
        crate::interactive_data::keep_reporting_flag(&mut kept, &fields[0].config, Some(&json!({"max_len": 20})));
        assert_eq!(kept["reporting"], json!(true));

        let converted = convert_field(
            &repo,
            Some("ada"),
            &table.id,
            &fields[0].id,
            &ConvertPayload { field_type: "integer".into(), config: Some(json!({})) },
        )
        .await
        .unwrap();
        assert_eq!(converted["field"]["config"]["reporting"], json!(true));
        let new_id = converted["field"]["id"].as_str().unwrap();
        assert_ne!(new_id, fields[0].id);
        let events = q(&repo, "SELECT field_id FROM data_report_events WHERE table_id = ?1", &[DVal::t(&table.id)]).await.unwrap();
        assert!(!events.is_empty());
        assert!(events.iter().all(|row| row[0].s() == new_id));
    }

    fn submit(id: &str, layout_id: &str, revision: i64, values: Value) -> SubmitPayload {
        SubmitPayload {
            id: id.into(),
            client_id: "kiosk-1".into(),
            display_index: None,
            layout_id: layout_id.into(),
            layout_revision: Some(revision),
            values: values.as_object().cloned().unwrap_or_default(),
            collected_at: Some("2026-12-06T12:00:00Z".into()),
            consent: None,
            session_id: None,
            widget_values: Default::default(),
            close_record_id: None,
        }
    }

    async fn publish_insert_layout(repo: &ClientRepository, table: &TableRow, fields: &[FieldSpec]) -> (String, i64) {
        let layout_id = Uuid::new_v4().to_string();
        let mut layout: crate::models::Layout = serde_json::from_value(crate::interactive_data::form_layout_for(table, fields, &layout_id, "Report form")).unwrap();
        repo.save_layout(&layout).await.unwrap();
        set_binding(repo, &layout_id, &LayoutBinding { table_id: Some(table.id.clone()), ..Default::default() }).await.unwrap();
        attach_data_capture(repo, &mut layout).await.unwrap();
        let rev = repo.publish_layout_revision(&layout, Some("tester")).await.unwrap().revision;
        (layout_id, rev)
    }

    #[tokio::test]
    async fn kiosk_insert_captures_reported_columns_only() {
        let repo = crate::test_db::repo().await;
        let (table, fields) = create_table(
            &repo,
            NewTable {
                name: "Kiosk insert reports",
                description: None,
                fields: vec![text_field("Name", "name", true), text_field("Note", "note", false)],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "submissions",
                key_field: None,
            },
            None,
        )
        .await
        .unwrap();
        let (layout_id, rev) = publish_insert_layout(&repo, &table, &fields).await;
        let id = Uuid::new_v4().to_string();
        let saved = submit_record(&repo, submit(&id, &layout_id, rev, json!({"name": "Ada", "note": "hello"})), true, None).await.unwrap();
        assert!(matches!(saved, SubmitOutcome::Saved(_)));
        let events = event_rows(&repo, &table.id).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0][0].s(), "name");
        assert_eq!(events[0][1].s(), "set");
        assert_eq!(events[0][2].s(), "Ada");
        assert_eq!(events[0][5].s(), "kiosk_insert");
        let replay = submit_record(&repo, submit(&id, &layout_id, rev, json!({"name": "Ada", "note": "hello"})), true, None).await.unwrap();
        assert!(matches!(replay, SubmitOutcome::Duplicate(_)));
        assert_eq!(event_rows(&repo, &table.id).await.len(), 1);
        capture_insert_best_effort(
            &repo,
            &table,
            &load_fields(&repo, &table.id).await.unwrap(),
            "other",
            Some(&id),
            "kiosk_insert",
            &{
                let mut map = Map::new();
                map.insert("name".into(), json!("Ada"));
                map
            },
        )
        .await;
        assert_eq!(event_rows(&repo, &table.id).await.len(), 1, "duplicate submission_id is not counted twice");
    }

    async fn laptop_table(repo: &ClientRepository) -> (TableRow, Vec<FieldSpec>) {
        create_table(
            repo,
            NewTable {
                name: "Laptops",
                description: None,
                fields: vec![
                    text_field("Laptop number", "laptop_number", false),
                    text_field("Checked-OUT Name", "checked_out_name", true),
                    FieldInput {
                        label: Some("Bay".into()),
                        key: Some("bay".into()),
                        field_type: Some("integer".into()),
                        config: Some(json!({"reporting": true})),
                        ..Default::default()
                    },
                ],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "directory",
                key_field: Some("laptop_number"),
            },
            Some("ada"),
        )
        .await
        .unwrap()
    }

    async fn publish_update(repo: &ClientRepository, table: &TableRow, fields: &[FieldSpec], update: RowUpdate) -> (String, i64) {
        let layout_id = Uuid::new_v4().to_string();
        let mut layout: crate::models::Layout = serde_json::from_value(json!({
            "id": layout_id, "name": "Checkout", "interactive": true, "canvas_orientation": "landscape",
            "widgets": [
                {"id": "laptop-drop", "widget_type": "dropdown", "x": 8.0, "y": 10.0, "w": 30.0, "h": 10.0, "z": 1, "props": {"label": "Laptop", "options_from": "table", "data_field_id": fields[0].id}},
                {"id": "name-box", "widget_type": "textbox", "x": 8.0, "y": 24.0, "w": 40.0, "h": 10.0, "z": 2, "props": {"label": "Name", "data_field_id": fields[1].id}},
                {"id": "go", "widget_type": "button", "x": 8.0, "y": 40.0, "w": 20.0, "h": 8.0, "z": 3, "props": {"label": "Submit", "action": "submit_page"}}
            ]
        })).unwrap();
        repo.save_layout(&layout).await.unwrap();
        set_binding(repo, &layout_id, &LayoutBinding { table_id: Some(table.id.clone()), row_update: Some(update), ..Default::default() }).await.unwrap();
        attach_data_capture(repo, &mut layout).await.unwrap();
        let rev = repo.publish_layout_revision(&layout, Some("tester")).await.unwrap().revision;
        (layout_id, rev)
    }

    async fn republish_update(repo: &ClientRepository, layout_id: &str, table: &TableRow, update: RowUpdate) -> i64 {
        let mut layout = repo.get_layout(layout_id).await.unwrap().unwrap();
        set_binding(repo, layout_id, &LayoutBinding { table_id: Some(table.id.clone()), row_update: Some(update), ..Default::default() }).await.unwrap();
        attach_data_capture(repo, &mut layout).await.unwrap();
        repo.publish_layout_revision(&layout, Some("tester")).await.unwrap().revision
    }

    #[tokio::test]
    async fn kiosk_update_diffs_set_changed_cleared_and_returning_user() {
        let repo = crate::test_db::repo().await;
        let (table, fields) = laptop_table(&repo).await;
        let mut seed = Map::new();
        seed.insert("laptop_number".into(), json!("3"));
        seed.insert("checked_out_name".into(), json!(""));
        crate::interactive_data::directory::save_directory_record(&repo, &table.id, None, seed, false, Some("ada")).await.unwrap();
        let (log, _) = create_table(
            &repo,
            NewTable {
                name: "Laptop log",
                description: None,
                fields: vec![text_field("Laptop number", "laptop_number", true), text_field("Checked-OUT Name", "checked_out_name", true)],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "submissions",
                key_field: None,
            },
            Some("ada"),
        )
        .await
        .unwrap();

        let checkout = RowUpdate {
            mode: "update".into(),
            match_key: "laptop_number".into(),
            match_widget_id: "laptop-drop".into(),
            on_occupied: "overwrite".into(),
            guard_key: String::new(),
            clear_keys: vec![],
            log_table_id: Some(log.id.clone()),
            set_values: BTreeMap::from([("bay".into(), json!(4))]),
            stamp_key: String::new(),
            ..Default::default()
        };
        let (layout_id, rev) = publish_update(&repo, &table, &fields, checkout).await;
        let mut first = submit(&Uuid::new_v4().to_string(), &layout_id, rev, json!({"laptop_number": "3", "checked_out_name": "Jane"}));
        first.widget_values.insert("laptop-drop".into(), json!("3"));
        assert!(matches!(submit_record(&repo, first, true, None).await.unwrap(), SubmitOutcome::Saved(_)));

        let mut rename = submit(&Uuid::new_v4().to_string(), &layout_id, rev, json!({"laptop_number": "3", "checked_out_name": "Janet"}));
        rename.widget_values.insert("laptop-drop".into(), json!("3"));
        assert!(matches!(submit_record(&repo, rename, true, None).await.unwrap(), SubmitOutcome::Saved(_)));

        let mut same = submit(&Uuid::new_v4().to_string(), &layout_id, rev, json!({"laptop_number": "3", "checked_out_name": "Janet"}));
        same.widget_values.insert("laptop-drop".into(), json!("3"));
        assert!(matches!(submit_record(&repo, same, true, None).await.unwrap(), SubmitOutcome::Saved(_)));

        let returned = RowUpdate {
            mode: "update".into(),
            match_key: "laptop_number".into(),
            match_widget_id: "laptop-drop".into(),
            on_occupied: "overwrite".into(),
            clear_keys: vec!["checked_out_name".into()],
            set_values: BTreeMap::from([("bay".into(), json!(0))]),
            ..Default::default()
        };
        let return_rev = republish_update(&repo, &layout_id, &table, returned).await;
        let mut clear = submit(&Uuid::new_v4().to_string(), &layout_id, return_rev, json!({"laptop_number": "3"}));
        clear.widget_values.insert("laptop-drop".into(), json!("3"));
        assert!(matches!(submit_record(&repo, clear, true, None).await.unwrap(), SubmitOutcome::Saved(_)));

        let checkout_again = RowUpdate {
            mode: "update".into(),
            match_key: "laptop_number".into(),
            match_widget_id: "laptop-drop".into(),
            on_occupied: "overwrite".into(),
            ..Default::default()
        };
        let again_rev = republish_update(&repo, &layout_id, &table, checkout_again).await;
        let mut again = submit(&Uuid::new_v4().to_string(), &layout_id, again_rev, json!({"laptop_number": "3", "checked_out_name": "Jane"}));
        again.widget_values.insert("laptop-drop".into(), json!("3"));
        assert!(matches!(submit_record(&repo, again, true, None).await.unwrap(), SubmitOutcome::Saved(_)));

        let events = event_rows(&repo, &table.id).await;
        let name_events: Vec<_> = events.iter().filter(|row| row[0].s() == "checked_out_name").collect();
        let kinds: Vec<String> = name_events.iter().map(|row| row[1].s()).collect();
        assert_eq!(kinds, vec!["set", "changed", "cleared", "set"]);
        assert_eq!(name_events[2][4].s(), "Janet");
        assert!(name_events[2][2].text().unwrap_or_default().is_empty());
        let jane_sets = name_events.iter().filter(|row| row[1].s() == "set" && row[3].s() == "jane").count();
        assert_eq!(jane_sets, 2, "returning Jane after a clear is counted twice");
        let log_events = event_rows(&repo, &log.id).await;
        assert!(log_events.iter().any(|row| row[5].s() == "kiosk_log" && row[0].s() == "checked_out_name"));
        let bay_events: Vec<_> = events.iter().filter(|row| row[0].s() == "bay").collect();
        assert!(bay_events.iter().any(|row| row[1].s() == "set" && row[2].s() == "4"));
        assert!(bay_events.iter().any(|row| row[1].s() == "changed" && row[2].s() == "0"));
        assert!(events.iter().all(|row| row[5].s() == "kiosk_update"));
    }

    async fn patch_live_field(
        repo: &ClientRepository,
        table_id: &str,
        key: &str,
        edit: impl FnOnce(&mut FieldSpec, i64),
    ) {
        let table = load_table(repo, table_id).await.unwrap().unwrap();
        let old = load_fields(repo, table_id).await.unwrap();
        let mut new_fields = old.clone();
        let field = new_fields.iter_mut().find(|field| field.key == key).expect("live field");
        edit(field, table.schema_version);
        commit_schema(repo, &table, &old, new_fields, "field.update", Some("tester"), vec![])
            .await
            .unwrap();
    }

    async fn set_live_reporting(repo: &ClientRepository, table_id: &str, key: &str, reporting: bool) {
        patch_live_field(repo, table_id, key, |field, _| {
            let mut config = field.config.as_object().cloned().unwrap_or_default();
            if reporting {
                config.insert("reporting".into(), json!(true));
            } else {
                config.remove("reporting");
            }
            field.config = Value::Object(config);
        })
        .await;
    }

    #[tokio::test]
    async fn kiosk_reporting_follows_live_column_flags_without_republish() {
        let repo = crate::test_db::repo().await;

        // Inserts: publish with reporting off, then flip the live flag.
        let (insert_table, insert_fields) = create_table(
            &repo,
            NewTable {
                name: "Live insert reports",
                description: None,
                fields: vec![text_field("Name", "name", false), text_field("Note", "note", true)],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "submissions",
                key_field: None,
            },
            None,
        )
        .await
        .unwrap();
        let published_insert_version = insert_table.schema_version;
        let (insert_layout, insert_rev) = publish_insert_layout(&repo, &insert_table, &insert_fields).await;
        let first_insert = Uuid::new_v4().to_string();
        assert!(matches!(
            submit_record(&repo, submit(&first_insert, &insert_layout, insert_rev, json!({"name": "Ada", "note": "one"})), true, None)
                .await
                .unwrap(),
            SubmitOutcome::Saved(_)
        ));
        let before_enable = event_rows(&repo, &insert_table.id).await;
        assert_eq!(before_enable.len(), 1);
        assert_eq!(before_enable[0][0].s(), "note");

        set_live_reporting(&repo, &insert_table.id, "name", true).await;
        set_live_reporting(&repo, &insert_table.id, "note", false).await;
        let frozen_insert = version_fields(&repo, &insert_table.id, published_insert_version).await.unwrap().unwrap();
        assert!(!field_reports(frozen_insert.iter().find(|field| field.key == "name").unwrap()));
        assert!(field_reports(frozen_insert.iter().find(|field| field.key == "note").unwrap()));
        let live_insert = load_fields(&repo, &insert_table.id).await.unwrap();
        assert!(field_reports(live_insert.iter().find(|field| field.key == "name").unwrap()));
        assert!(!field_reports(live_insert.iter().find(|field| field.key == "note").unwrap()));

        let enabled_insert = Uuid::new_v4().to_string();
        assert!(matches!(
            submit_record(&repo, submit(&enabled_insert, &insert_layout, insert_rev, json!({"name": "Grace", "note": "two"})), true, None)
                .await
                .unwrap(),
            SubmitOutcome::Saved(_)
        ));
        let after_enable = event_rows(&repo, &insert_table.id).await;
        assert_eq!(after_enable.len(), 2);
        assert_eq!(after_enable[1][0].s(), "name");
        assert_eq!(after_enable[1][2].s(), "Grace");
        assert_eq!(after_enable[1][5].s(), "kiosk_insert");

        patch_live_field(&repo, &insert_table.id, "name", |field, _| {
            field.label = "Visitor name".into();
        })
        .await;
        let renamed_insert = Uuid::new_v4().to_string();
        assert!(matches!(
            submit_record(&repo, submit(&renamed_insert, &insert_layout, insert_rev, json!({"name": "Alan", "note": "three"})), true, None)
                .await
                .unwrap(),
            SubmitOutcome::Saved(_)
        ));
        let after_rename = event_rows(&repo, &insert_table.id).await;
        assert_eq!(after_rename.len(), 3);
        assert_eq!(after_rename[2][0].s(), "name");
        assert_eq!(after_rename[2][2].s(), "Alan");

        set_live_reporting(&repo, &insert_table.id, "name", false).await;
        let disabled_insert = Uuid::new_v4().to_string();
        assert!(matches!(
            submit_record(&repo, submit(&disabled_insert, &insert_layout, insert_rev, json!({"name": "Edsger", "note": "four"})), true, None)
                .await
                .unwrap(),
            SubmitOutcome::Saved(_)
        ));
        assert_eq!(event_rows(&repo, &insert_table.id).await.len(), 3, "disabling reporting stops kiosk inserts immediately");

        set_live_reporting(&repo, &insert_table.id, "name", true).await;
        patch_live_field(&repo, &insert_table.id, "name", |field, version| {
            field.hidden_in_version = Some(version + 1);
        })
        .await;
        let hidden_insert = Uuid::new_v4().to_string();
        assert!(matches!(
            submit_record(&repo, submit(&hidden_insert, &insert_layout, insert_rev, json!({"name": "Hidden", "note": "five"})), true, None)
                .await
                .unwrap(),
            SubmitOutcome::Saved(_)
        ));
        assert_eq!(event_rows(&repo, &insert_table.id).await.len(), 3, "a hidden live column is skipped without failing the submit");

        // Updates: same live-flag behavior on a published row-update layout.
        let (update_table, update_fields) = create_table(
            &repo,
            NewTable {
                name: "Live update reports",
                description: None,
                fields: vec![
                    text_field("Laptop number", "laptop_number", false),
                    text_field("Checked-OUT Name", "checked_out_name", false),
                ],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "directory",
                key_field: Some("laptop_number"),
            },
            Some("ada"),
        )
        .await
        .unwrap();
        let mut seed = Map::new();
        seed.insert("laptop_number".into(), json!("3"));
        seed.insert("checked_out_name".into(), json!(""));
        crate::interactive_data::directory::save_directory_record(&repo, &update_table.id, None, seed, false, Some("ada"))
            .await
            .unwrap();
        let published_update_version = update_table.schema_version;
        let checkout = RowUpdate {
            mode: "update".into(),
            match_key: "laptop_number".into(),
            match_widget_id: "laptop-drop".into(),
            on_occupied: "overwrite".into(),
            ..Default::default()
        };
        let (update_layout, update_rev) = publish_update(&repo, &update_table, &update_fields, checkout).await;
        let mut first_update = submit(&Uuid::new_v4().to_string(), &update_layout, update_rev, json!({"laptop_number": "3", "checked_out_name": "Jane"}));
        first_update.widget_values.insert("laptop-drop".into(), json!("3"));
        assert!(matches!(submit_record(&repo, first_update, true, None).await.unwrap(), SubmitOutcome::Saved(_)));
        assert!(event_rows(&repo, &update_table.id).await.is_empty());

        set_live_reporting(&repo, &update_table.id, "checked_out_name", true).await;
        let frozen_update = version_fields(&repo, &update_table.id, published_update_version).await.unwrap().unwrap();
        assert!(!field_reports(frozen_update.iter().find(|field| field.key == "checked_out_name").unwrap()));
        let mut enabled_update = submit(&Uuid::new_v4().to_string(), &update_layout, update_rev, json!({"laptop_number": "3", "checked_out_name": "Janet"}));
        enabled_update.widget_values.insert("laptop-drop".into(), json!("3"));
        assert!(matches!(submit_record(&repo, enabled_update, true, None).await.unwrap(), SubmitOutcome::Saved(_)));
        let update_events = event_rows(&repo, &update_table.id).await;
        assert_eq!(update_events.len(), 1);
        assert_eq!(update_events[0][0].s(), "checked_out_name");
        assert_eq!(update_events[0][1].s(), "changed");
        assert_eq!(update_events[0][2].s(), "Janet");
        assert_eq!(update_events[0][5].s(), "kiosk_update");

        patch_live_field(&repo, &update_table.id, "checked_out_name", |field, _| {
            field.label = "Borrower".into();
        })
        .await;
        let mut renamed_update = submit(&Uuid::new_v4().to_string(), &update_layout, update_rev, json!({"laptop_number": "3", "checked_out_name": "Joan"}));
        renamed_update.widget_values.insert("laptop-drop".into(), json!("3"));
        assert!(matches!(submit_record(&repo, renamed_update, true, None).await.unwrap(), SubmitOutcome::Saved(_)));
        assert_eq!(event_rows(&repo, &update_table.id).await.len(), 2);

        set_live_reporting(&repo, &update_table.id, "checked_out_name", false).await;
        let mut disabled_update = submit(&Uuid::new_v4().to_string(), &update_layout, update_rev, json!({"laptop_number": "3", "checked_out_name": "Jill"}));
        disabled_update.widget_values.insert("laptop-drop".into(), json!("3"));
        assert!(matches!(submit_record(&repo, disabled_update, true, None).await.unwrap(), SubmitOutcome::Saved(_)));
        assert_eq!(event_rows(&repo, &update_table.id).await.len(), 2, "disabling reporting stops kiosk updates immediately");

        set_live_reporting(&repo, &update_table.id, "checked_out_name", true).await;
        patch_live_field(&repo, &update_table.id, "checked_out_name", |field, version| {
            field.hidden_in_version = Some(version + 1);
        })
        .await;
        let mut hidden_update = submit(&Uuid::new_v4().to_string(), &update_layout, update_rev, json!({"laptop_number": "3", "checked_out_name": "Hidden"}));
        hidden_update.widget_values.insert("laptop-drop".into(), json!("3"));
        assert!(matches!(submit_record(&repo, hidden_update, true, None).await.unwrap(), SubmitOutcome::Saved(_)));
        assert_eq!(event_rows(&repo, &update_table.id).await.len(), 2, "a hidden live column is skipped without failing the update");
    }

    #[tokio::test]
    async fn admin_edits_count_only_when_enabled() {
        let repo = crate::test_db::repo().await;
        let (table, fields) = create_table(
            &repo,
            NewTable {
                name: "Admin reports",
                description: None,
                fields: vec![text_field("Name", "name", true)],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "directory",
                key_field: None,
            },
            None,
        )
        .await
        .unwrap();
        let mut values = Map::new();
        values.insert("name".into(), json!("Ada"));
        crate::interactive_data::directory::save_directory_record(&repo, &table.id, None, values.clone(), false, Some("ada")).await.unwrap();
        assert!(event_rows(&repo, &table.id).await.is_empty());

        x(&repo, "UPDATE data_tables SET report_include_admin = 1 WHERE id = ?1", &[DVal::t(&table.id)]).await.unwrap();
        crate::interactive_data::directory::save_directory_record(&repo, &table.id, None, values, false, Some("ada")).await.unwrap();
        let events = event_rows(&repo, &table.id).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0][5].s(), "admin");
        let _ = fields;
    }

    #[tokio::test]
    async fn reports_aggregate_frequent_trend_numeric_and_csv() {
        let repo = crate::test_db::repo().await;
        let (table, fields) = create_table(
            &repo,
            NewTable {
                name: "Aggregate reports",
                description: None,
                fields: vec![
                    text_field("Name", "name", true),
                    FieldInput { label: Some("Qty".into()), key: Some("qty".into()), field_type: Some("integer".into()), config: Some(json!({"reporting": true})), ..Default::default() },
                ],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "directory",
                key_field: None,
            },
            None,
        )
        .await
        .unwrap();
        let live = load_fields(&repo, &table.id).await.unwrap();
        for (name, qty) in [("Jane", 2), ("Jane", 3), ("Ada", 5)] {
            let mut values = Map::new();
            values.insert("name".into(), json!(name));
            values.insert("qty".into(), json!(qty));
            capture_insert_best_effort(&repo, &table, &live, &Uuid::new_v4().to_string(), None, "kiosk_insert", &values).await;
        }
        capture_update_best_effort(
            &repo, &table, &live, "rec", None, "kiosk_update",
            &{
                let mut before = Map::new();
                before.insert("name".into(), json!("Ada"));
                before
            },
            &{
                let mut after = Map::new();
                after.insert("name".into(), json!(""));
                after
            },
            Some(&["name".into()]),
        )
        .await;
        let report = build_report(&repo, &load_table(&repo, &table.id).await.unwrap().unwrap(), &ReportQuery {
            from: Some("2020-01-01".into()),
            to: Some("2099-01-01".into()),
            bucket: Some("day".into()),
            field_id: None,
        }).await.unwrap();
        assert_eq!(report["summary"]["cleared_count"], json!(1));
        let name = report["fields"].as_array().unwrap().iter().find(|f| f["field_key"] == "name").unwrap();
        let jane = name["frequent"].as_array().unwrap().iter().find(|row| row["value"] == "jane").unwrap();
        assert_eq!(jane["count"], json!(2));
        assert_eq!(jane["returning"], json!(true));
        assert!(name["frequent"].as_array().unwrap().iter().all(|row| row["label"] != ""));
        assert_eq!(name["cleared_count"], json!(1));
        assert!(!name["trend"].as_array().unwrap().is_empty());
        let qty = report["fields"].as_array().unwrap().iter().find(|f| f["field_key"] == "qty").unwrap();
        assert_eq!(qty["numeric"]["count"], json!(3));
        assert_eq!(qty["numeric"]["sum"], json!(10.0));
        assert_eq!(qty["numeric"]["min"], json!(2.0));
        assert_eq!(qty["numeric"]["max"], json!(5.0));
        let csv = build_report_csv(&repo, &table, &ReportQuery { from: Some("2020-01-01".into()), to: Some("2099-01-01".into()), bucket: None, field_id: Some(fields[0].id.clone()) }).await.unwrap();
        assert!(csv.contains("event_kind"));
        assert!(csv.contains("Jane") || csv.contains("jane") || csv.contains("Ada"));
        assert!(!csv.lines().skip(1).any(|line| line.contains(",qty,")));
    }

    #[tokio::test]
    async fn retention_prune_and_manual_clear_leave_records() {
        let repo = crate::test_db::repo().await;
        let (table, fields) = create_table(
            &repo,
            NewTable {
                name: "Retention reports",
                description: None,
                fields: vec![text_field("Name", "name", true), text_field("Note", "note", true)],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "directory",
                key_field: None,
            },
            None,
        )
        .await
        .unwrap();
        let mut values = Map::new();
        values.insert("name".into(), json!("Ada"));
        values.insert("note".into(), json!("keep"));
        let record = crate::interactive_data::directory::save_directory_record(&repo, &table.id, None, values.clone(), false, Some("ada")).await.unwrap();
        let live = load_fields(&repo, &table.id).await.unwrap();
        capture_insert_best_effort(&repo, &table, &live, record["id"].as_str().unwrap(), None, "kiosk_insert", &values).await;
        x(&repo, "UPDATE data_report_events SET occurred_at = NOW() - INTERVAL '120 days' WHERE table_id = ?1 AND field_key = 'name'", &[DVal::t(&table.id)]).await.unwrap();
        x(&repo, "UPDATE data_tables SET report_retention_days = 90 WHERE id = ?1", &[DVal::t(&table.id)]).await.unwrap();
        let pruned = prune_expired_events(&repo).await.unwrap();
        assert!(pruned >= 1);
        let remaining = event_rows(&repo, &table.id).await;
        assert!(remaining.iter().all(|row| row[0].s() != "name"));
        assert!(remaining.iter().any(|row| row[0].s() == "note"));

        let deleted = clear_report_events(&repo, &table.id, Some(&fields[1].id)).await.unwrap();
        assert!(deleted >= 1);
        capture_insert_best_effort(&repo, &table, &live, record["id"].as_str().unwrap(), None, "kiosk_insert", &values).await;
        let cleared_all = clear_report_events(&repo, &table.id, None).await.unwrap();
        assert!(cleared_all >= 1);
        let records = q(&repo, "SELECT COUNT(*) FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL", &[DVal::t(&table.id)]).await.unwrap();
        assert_eq!(records[0][0].int(), Some(1));
        let tables = q(&repo, "SELECT COUNT(*) FROM data_tables WHERE id = ?1", &[DVal::t(&table.id)]).await.unwrap();
        assert_eq!(tables[0][0].int(), Some(1));
    }

    #[tokio::test]
    async fn csv_import_does_not_capture_and_purge_removes_events() {
        let repo = crate::test_db::repo().await;
        let (table, _) = create_table(
            &repo,
            NewTable {
                name: "Import skip",
                description: None,
                fields: vec![text_field("Name", "name", true)],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "directory",
                key_field: None,
            },
            None,
        )
        .await
        .unwrap();
        let live = load_fields(&repo, &table.id).await.unwrap();
        let mut values = Map::new();
        values.insert("name".into(), json!("Imported"));
        crate::interactive_data::directory::save_directory_record(&repo, &table.id, None, values.clone(), false, Some("ada")).await.unwrap();
        assert!(event_rows(&repo, &table.id).await.is_empty());
        capture_insert_best_effort(&repo, &table, &live, "rec", None, "kiosk_insert", &values).await;
        assert_eq!(event_rows(&repo, &table.id).await.len(), 1);
        x(&repo, "UPDATE data_tables SET archived_at = ?1, deletion_requested_at = ?2 WHERE id = ?3", &[
            DVal::t("2020-01-01T00:00:00Z"),
            DVal::t("2020-01-01T00:00:00Z"),
            DVal::t(&table.id),
        ]).await.unwrap();
        crate::interactive_data::directory::purge_table(&repo, &table.id, "Import skip", Some("ada"), "admin").await.unwrap();
        let leftover = q(&repo, "SELECT COUNT(*) FROM data_report_events WHERE table_id = ?1", &[DVal::t(&table.id)]).await.unwrap();
        assert_eq!(leftover[0][0].int(), Some(0));
    }
}
