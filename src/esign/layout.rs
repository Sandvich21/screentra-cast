//! Interactive layouts that fill an e-sign form without opening it.
//!
//! A layout's data binding can point at an e-sign form instead of a data
//! table (`LayoutBinding.esign`). Form widgets are mapped field by field in
//! the layout editor (`props.data_field_id`):
//!
//! * `f.<key>`  a header field of the form,
//! * `r.<col>`  a column of the bound repeating section (one row per entry),
//! * `$code` / `$pin`  the person's employee code and PIN.
//!
//! At publish the binding is pinned into the layout revision as an ordinary
//! `data_capture` (kind `esign`), so the player's submit path, offline spool
//! and client UUIDs work unchanged. `interactive_data::submit_record` hands
//! those submissions to [`submit`], which validates, recomputes every
//! calculation on the server, and either
//!
//! * `entry`: starts a new unsigned draft (or, when the binding says no
//!   signature is needed, seals the document at once), or
//! * `append_row`: appends the row to the person's open draft for the period
//!   (for example this week's timesheet), creating it when needed.
//!
//! Drafts are signed later at a kiosk ("My drafts") or in the admin console.
//! Every entry is stored once under the player's UUID, so an offline replay
//! of the same submission is reported as a duplicate and changes nothing.

use super::*;
use crate::interactive_data::{SubmitOutcome, SubmitPayload};
use chrono::{Datelike, NaiveDate};
use serde::Serialize;
use serde_json::Map;

pub const MODES: &[&str] = &["entry", "append_row"];
pub const PERIODS: &[&str] = &["none", "day", "week", "month"];
pub const IDENTITIES: &[&str] = &["pin", "kiosk", "anonymous", "external"];
const MAX_ATTEMPTS: usize = 4;

fn d_mode() -> String { "entry".into() }
fn d_period() -> String { "none".into() }
fn d_identity() -> String { "pin".into() }
fn yes() -> bool { true }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct EsignBinding {
    pub template_id: String,
    #[serde(default = "d_mode")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(default = "d_period")]
    pub period: String,
    #[serde(default = "d_identity")]
    pub identity: String,
    #[serde(default = "yes")]
    pub signature_required: bool,
    /// The form's period field (summary.period, e.g. "Week starting") is
    /// filled with the first ("start") or last ("end") day of the period.
    #[serde(default = "d_anchor")]
    pub period_anchor: String,
}

fn d_anchor() -> String { "start".into() }

impl EsignBinding {
    /// Check the binding against the form and store the form's id (not slug).
    pub async fn clean(mut self, repo: &ClientRepository) -> Result<Self, String> {
        ensure_templates(repo).await.map_err(|e| format!("{e:?}"))?;
        let t = load_template(repo, self.template_id.trim()).await.map_err(|e| format!("{e:?}"))?
            .filter(|t| !t.archived)
            .ok_or("Choose an e-sign form that exists and is not archived")?;
        self.template_id = t.id.clone();
        if !MODES.contains(&self.mode.as_str()) { return Err("Mode must be entry or append_row".into()); }
        if !PERIODS.contains(&self.period.as_str()) { return Err("Period must be none, day, week or month".into()); }
        if !IDENTITIES.contains(&self.identity.as_str()) { return Err("Identity must be pin, kiosk, anonymous or external".into()); }
        if self.identity == "external" && self.mode != "entry" {
            return Err("People outside the organization send single entries (not rows added to a person's draft)".into());
        }
        if !["start", "end"].contains(&self.period_anchor.as_str()) { return Err("Period anchor must be start or end".into()); }
        self.section = self.section.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if self.section.is_none() && self.mode == "append_row" {
            self.section = t.def.sections.first().map(|s| s.key.clone());
        }
        // A single entry of a form that needs at least one table row carries that row.
        if self.section.is_none() && self.mode == "entry" {
            self.section = t.def.sections.iter().find(|s| s.min_rows > 0).map(|s| s.key.clone());
        }
        if let Some(sk) = &self.section {
            if t.def.section(sk).is_none() { return Err(format!("The form has no table '{sk}'")); }
        }
        if self.mode == "append_row" && self.section.is_none() {
            return Err("Adding rows needs a form with a table (repeating rows)".into());
        }
        if self.identity == "anonymous" && self.mode == "append_row" {
            return Err("Adding rows to a person's draft needs to know who the person is (PIN or kiosk sign-in)".into());
        }
        Ok(self)
    }

    /// First and last day of the period containing `day`. Weeks run Monday to Sunday.
    pub fn period_bounds(&self, day: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
        match self.period.as_str() {
            "day" => Some((day, day)),
            "week" => {
                let start = day - chrono::Duration::days(day.weekday().num_days_from_monday() as i64);
                Some((start, start + chrono::Duration::days(6)))
            }
            "month" => {
                let start = NaiveDate::from_ymd_opt(day.year(), day.month(), 1)?;
                let (y, m) = if day.month() == 12 { (day.year() + 1, 1) } else { (day.year(), day.month() + 1) };
                Some((start, NaiveDate::from_ymd_opt(y, m, 1)? - chrono::Duration::days(1)))
            }
            _ => None,
        }
    }

    fn identity_text(&self) -> &'static str {
        match self.identity.as_str() {
            "anonymous" => "entered anonymously on a display",
            "kiosk" => "person signed in at the linked kiosk",
            "external" => "email address confirmed by a single-use link",
            _ => "identity confirmed by employee code and PIN on a display",
        }
    }
}

fn input_type(t: &str) -> &str {
    match t { "time" | "link" => "text", other => other }
}

/// Fields a layout can bind, in the shape of an interactive-data capture.
pub fn capture_fields(def: &Definition, b: &EsignBinding) -> Vec<Value> {
    let mut out = Vec::new();
    // Filled in by the server when left blank: the period field (week ending)
    // and date columns of the row (the day the entry was made).
    let period_key = def.summary.period.as_deref().filter(|_| b.period != "none");
    let header_required = |f: &template::FieldDef| f.required && b.mode == "entry" && !b.signature_required && Some(f.key.as_str()) != period_key;
    for f in def.fields.iter().filter(|f| f.field_type != "calc" && f.field_type != "signature") {
        let key = format!("f.{}", f.key);
        out.push(json!({"id": key, "key": key, "label": f.label, "type": input_type(&f.field_type), "required": header_required(f), "config": if f.config.is_null() { json!({}) } else { f.config.clone() }, "default": f.default, "esign_type": f.field_type}));
    }
    if let Some(s) = b.section.as_deref().and_then(|k| def.section(k)) {
        for c in s.columns.iter().filter(|c| c.field_type != "calc") {
            let key = format!("r.{}", c.key);
            out.push(json!({"id": key, "key": key, "label": format!("{} – {}", s.label, c.label), "type": input_type(&c.field_type), "required": c.required && c.field_type != "date", "config": if c.config.is_null() { json!({}) } else { c.config.clone() }, "default": c.default, "esign_type": c.field_type}));
        }
    }
    if b.identity == "external" {
        out.push(json!({"id": "$name", "key": "$name", "label": "Your name", "type": "text", "required": true, "config": {}, "default": null, "esign_type": "identity"}));
        out.push(json!({"id": "$email", "key": "$email", "label": "Your email", "type": "email", "required": true, "config": {}, "default": null, "esign_type": "identity"}));
    } else if b.identity != "anonymous" {
        let need = b.identity == "pin";
        out.push(json!({"id": "$code", "key": "$code", "label": "Employee code", "type": "text", "required": need, "config": {}, "default": null, "esign_type": "identity"}));
        out.push(json!({"id": "$pin", "key": "$pin", "label": "PIN", "type": "text", "required": need, "config": {"masked": true}, "default": null, "esign_type": "identity"}));
    }
    out
}

/// Publish-time checks for a layout bound to a form (errors block publish).
pub async fn report(repo: &ClientRepository, b: &EsignBinding, widgets: &[(String, Option<String>)], has_submit: bool) -> (Vec<String>, Vec<String>, Option<(TemplateRow, Vec<Value>)>) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    if !gate::enabled() {
        errors.push("The E-signatures add-on is turned off (System > Add-ons), so this layout cannot send entries to a form.".into());
    }
    let t = match load_template(repo, &b.template_id).await {
        Ok(Some(t)) if !t.archived => t,
        Ok(Some(t)) => { errors.push(format!("The form '{}' is archived.", t.name)); return (errors, warnings, None); }
        _ => { errors.push("The bound e-sign form no longer exists.".into()); return (errors, warnings, None); }
    };
    let fields = capture_fields(&t.def, b);
    let key_of = |v: &Value| v["key"].as_str().unwrap_or("").to_string();
    let mut seen: Vec<String> = Vec::new();
    for (label, fid) in widgets {
        match fid {
            None => warnings.push(format!("'{label}' is not mapped to a form field; its value is ignored.")),
            Some(f) if !fields.iter().any(|x| key_of(x) == *f) => errors.push(format!("'{label}' is mapped to '{f}', which is not on the form '{}' any more.", t.name)),
            Some(f) => {
                if seen.contains(f) { warnings.push(format!("'{label}' shares its form field with another widget.")); }
                seen.push(f.clone());
            }
        }
    }
    for f in &fields {
        if f["required"] == json!(true) && f["default"].is_null() && !seen.contains(&key_of(f)) {
            errors.push(format!("Required '{}' has no widget on this layout, so no entry could pass.", f["label"].as_str().unwrap_or("")));
        }
    }
    if b.mode == "append_row" && !seen.iter().any(|k| k.starts_with("r.")) {
        errors.push("Adding rows needs at least one widget mapped to a table column.".into());
    }
    if b.identity == "kiosk" && !(seen.contains(&"$code".to_string()) && seen.contains(&"$pin".to_string())) {
        warnings.push("Entries need someone signed in at the e-sign kiosk linked to the display (E-signatures > Kiosks); add code and PIN boxes as a fallback.".into());
    }
    if !has_submit {
        warnings.push("No Submit button on this layout.".into());
    }
    (errors, warnings, Some((t, fields)))
}

// ── Drafts ──────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Draft {
    pub id: String,
    pub template_id: String,
    pub template_version: i64,
    pub kind: String,
    pub title: String,
    pub signer_id: String,
    pub period: Option<String>,
    pub status: String,
    pub values: Value,
    pub data: Value,
    pub signature_required: bool,
    pub source_layout_id: Option<String>,
    pub source: Value,
    pub version: i64,
    pub document_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub entries: i64,
}

const DRAFT_COLS: &str = "id, template_id, template_version, kind, title, signer_id, period, status, content_json, signature_required, source_layout_id, source_json, version, document_id, created_at, updated_at";

fn draft_from(r: &[DVal]) -> Draft {
    let content: Value = r[8].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    Draft {
        id: r[0].s(), template_id: r[1].s(), template_version: r[2].int().unwrap_or(1), kind: r[3].s(), title: r[4].s(),
        signer_id: r[5].s(), period: r[6].text(), status: r[7].s(),
        values: content.get("values").cloned().unwrap_or_else(|| json!({"fields": {}, "sections": {}})),
        data: content.get("data").cloned().unwrap_or(Value::Null),
        signature_required: r[9].int().unwrap_or(1) == 1, source_layout_id: r[10].text(),
        source: r[11].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null),
        version: r[12].int().unwrap_or(1), document_id: r[13].text(), created_at: r[14].s(), updated_at: r[15].s(), entries: 0,
    }
}

pub async fn load_draft(repo: &ClientRepository, id: &str) -> Result<Option<Draft>, OpError> {
    let rows = q(repo, &format!("SELECT {DRAFT_COLS} FROM esign_drafts WHERE id = ?1"), &[DVal::t(id)]).await?;
    let Some(mut d) = rows.first().map(|r| draft_from(r)) else { return Ok(None) };
    d.entries = q(repo, "SELECT COUNT(*) FROM esign_layout_entries WHERE draft_id = ?1", &[DVal::t(id)]).await?.first().and_then(|r| r[0].int()).unwrap_or(0);
    Ok(Some(d))
}

async fn draft_definition(repo: &ClientRepository, d: &Draft) -> Result<(TemplateRow, Definition), OpError> {
    let t = load_template(repo, &d.template_id).await?.ok_or_else(|| OpError::NotFound("Form not found".into()))?;
    let def = if d.template_version == t.version { t.def.clone() } else { template_version(repo, &t.id, d.template_version).await?.unwrap_or_else(|| t.def.clone()) };
    Ok((t, def))
}

fn open_key(template_id: &str, signer_id: &str, period: Option<&str>) -> String {
    format!("{template_id}|{signer_id}|{}", period.unwrap_or("-"))
}

async fn ensure_anonymous_signer(repo: &ClientRepository) -> Result<SignerRow, OpError> {
    if let Some(s) = load_signer(repo, ANONYMOUS_SIGNER_ID).await? { return Ok(s); }
    let ts = now();
    x(repo, "INSERT INTO esign_signers (id, code, display_name, email, pin_hash, card_hash, active, failed_attempts, created_at, updated_at) VALUES (?1, '~ANONYMOUS', 'Anonymous (display entry)', NULL, NULL, NULL, 0, 0, ?2, ?2) ON CONFLICT (id) DO NOTHING", &[DVal::t(ANONYMOUS_SIGNER_ID), DVal::t(&ts)]).await?;
    load_signer(repo, ANONYMOUS_SIGNER_ID).await?.ok_or_else(|| OpError::Internal("anonymous signer missing".into()))
}

/// The person signed in at the kiosk linked to this display when the entry
/// was collected (sessions that ended later still count, for offline replays).
async fn kiosk_session_signer(repo: &ClientRepository, client_id: &str, at: &DateTime<Utc>) -> Result<Option<SignerRow>, OpError> {
    let kiosks = q(repo, "SELECT id FROM esign_kiosks WHERE client_id = ?1 AND revoked_at IS NULL", &[DVal::t(client_id)]).await?;
    for k in kiosks {
        let origin = format!("kiosk:{}", k[0].s());
        let rows = q(repo, "SELECT signer_id, created_at, last_seen_at, idle_seconds, ended_at FROM esign_sessions WHERE origin = ?1 ORDER BY created_at DESC LIMIT 20", &[DVal::t(&origin)]).await?;
        for r in rows {
            let (Some(created), Some(seen)) = (parse_time(&r[1].s()), parse_time(&r[2].s())) else { continue };
            let idle = r[3].int().unwrap_or(DEFAULT_KIOSK_IDLE_SECONDS);
            let ended = r[4].text().and_then(|s| parse_time(&s));
            let live_at = created <= *at + chrono::Duration::seconds(2)
                && ended.map(|e| e >= *at).unwrap_or(true)
                && *at <= seen + chrono::Duration::seconds(idle + 5);
            if live_at {
                if let Some(s) = load_signer(repo, &r[0].s()).await?.filter(|s| s.active) { return Ok(Some(s)); }
            }
        }
    }
    Ok(None)
}

// ── Submission from a player ────────────────────────────────────────────────

pub(super) fn field_errors(message: &str, errors: Vec<FieldError>) -> Response {
    let general = errors.iter().find(|e| e.key == "_form").map(|e| e.message.clone());
    (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": general.unwrap_or_else(|| message.to_string()), "errors": errors}))).into_response()
}

pub(super) fn fe(key: &str, label: &str, message: impl Into<String>) -> FieldError {
    FieldError { key: key.into(), label: label.into(), message: message.into() }
}

/// Map calculation errors (form keys) back to the layout's keys.
pub(super) fn map_errors(errors: Vec<FieldError>, section: Option<&str>, row_index: Option<usize>, sent: &[String]) -> Vec<FieldError> {
    errors.into_iter().map(|e| {
        let parts: Vec<&str> = e.key.split('.').collect();
        let mapped = match (parts.as_slice(), section, row_index) {
            ([s, i, col], Some(sec), Some(ri)) if *s == sec && i.parse::<usize>().ok() == Some(ri) => Some(format!("r.{col}")),
            ([k], _, _) => Some(format!("f.{k}")),
            _ => None,
        };
        match mapped.filter(|k| sent.contains(k)) {
            Some(k) => FieldError { key: k, label: e.label, message: e.message },
            None => FieldError { key: "_form".into(), label: e.label.clone(), message: format!("{}: {}", e.label, e.message) },
        }
    }).collect()
}

pub(super) fn blank(v: &Value) -> bool { v.is_null() || v.as_str().map(|s| s.trim().is_empty()).unwrap_or(false) }

pub async fn submit(repo: &ClientRepository, p: &SubmitPayload, revision: i64, capture: &Value, client_address: Option<&str>) -> Result<SubmitOutcome, Response> {
    let bad = |code: StatusCode, msg: &str| (code, Json(json!({"error": msg}))).into_response();
    let internal = |e: OpError| e.into_response();
    let table_id = capture.get("table_id").cloned().unwrap_or(Value::Null);
    if !gate::enabled() {
        // Transient on purpose: players keep the entry (offline spool) until the add-on is back.
        return Err(bad(StatusCode::SERVICE_UNAVAILABLE, "E-sign forms are turned off on the server. The entry is kept on the display and sent again later."));
    }
    let b: EsignBinding = serde_json::from_value(capture.get("esign").cloned().unwrap_or(Value::Null)).map_err(|_| bad(StatusCode::CONFLICT, "This layout's form binding is damaged; publish it again"))?;
    let duplicate = |draft: Option<String>, doc: Option<String>| SubmitOutcome::Duplicate(json!({"status": "duplicate", "id": p.id, "table_id": table_id, "draft_id": draft, "document_id": doc}));
    let find = |repo: ClientRepository, id: String| async move { q(&repo, "SELECT draft_id, document_id, layout_id FROM esign_layout_entries WHERE id = ?1", &[DVal::t(id)]).await };
    if let Some(r) = find(repo.clone(), p.id.clone()).await.map_err(|e| internal(OpError::Internal(e)))?.first() {
        if r[2].s() != p.layout_id { return Err(bad(StatusCode::CONFLICT, "id already used")); }
        return Ok(duplicate(r[0].text(), r[1].text()));
    }
    let t = load_template(repo, &b.template_id).await.map_err(internal)?.filter(|t| !t.archived).ok_or_else(|| bad(StatusCode::CONFLICT, "The form for this layout is not available any more"))?;
    let pinned = capture.get("schema_version").and_then(Value::as_i64).unwrap_or(t.version);
    let def = if pinned == t.version { t.def.clone() } else { template_version(repo, &t.id, pinned).await.map_err(internal)?.unwrap_or_else(|| t.def.clone()) };
    let section = b.section.as_deref().and_then(|k| def.section(k)).cloned();

    // Split the submitted values into header fields, one row, and identity.
    let mut fields = Map::new();
    let mut row = Map::new();
    let (mut code, mut pin) = (None::<String>, None::<String>);
    let (mut ext_name, mut ext_email) = (None::<String>, None::<String>);
    let mut sent: Vec<String> = capture.get("fields").and_then(Value::as_array).map(|f| f.iter().filter_map(|x| x["key"].as_str().map(str::to_string)).collect()).unwrap_or_default();
    for (k, v) in &p.values {
        if k == "$code" { code = v.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()); sent.push(k.clone()); continue; }
        if k == "$pin" { pin = v.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()); sent.push(k.clone()); continue; }
        if k == "$name" { ext_name = v.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()); sent.push(k.clone()); continue; }
        if k == "$email" { ext_email = v.as_str().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()); sent.push(k.clone()); continue; }
        if let Some(f) = k.strip_prefix("f.") {
            if def.fields.iter().any(|d| d.key == f && d.field_type != "calc" && d.field_type != "signature") { fields.insert(f.to_string(), v.clone()); sent.push(k.clone()); }
        } else if let (Some(c), Some(s)) = (k.strip_prefix("r."), section.as_ref()) {
            if s.columns.iter().any(|d| d.key == c && d.field_type != "calc") { row.insert(c.to_string(), v.clone()); sent.push(k.clone()); }
        }
    }
    let row_has_values = row.values().any(|v| !blank(v));
    let collected = p.collected_at.as_deref().filter(|s| s.len() <= 64).and_then(parse_time).map(|t| t.min(Utc::now() + chrono::Duration::minutes(5))).unwrap_or_else(Utc::now);

    // Who is this?
    let origin = format!("layout:{}", p.client_id);
    let ip = client_address.unwrap_or("unknown").to_string();
    let by_pin = |code: Option<String>, pin: Option<String>| {
        let repo = repo.clone();
        let origin = origin.clone();
        let ip = ip.clone();
        async move {
            let mut missing = Vec::new();
            if code.is_none() { missing.push(fe("$code", "Employee code", "Required")); }
            if pin.is_none() { missing.push(fe("$pin", "PIN", "Required")); }
            if !missing.is_empty() { return Err(field_errors("Enter your employee code and PIN", missing)); }
            if !identify_allowed(&origin) {
                return Err(deny(StatusCode::TOO_MANY_REQUESTS, "Too many attempts; wait a minute"));
            }
            match verify_identity(&repo, &Identifier::Code(code.unwrap_or_default()), &pin.unwrap_or_default(), &origin, &ip).await {
                Ok(s) => Ok((s, "layout:code+pin")),
                Err((StatusCode::TOO_MANY_REQUESTS, m)) => Err(deny(StatusCode::TOO_MANY_REQUESTS, &m)),
                Err((StatusCode::INTERNAL_SERVER_ERROR, m)) => Err(OpError::Internal(m).into_response()),
                Err((StatusCode::BAD_REQUEST, m)) => Err(field_errors(&m, vec![fe("$code", "Employee code", m.clone())])),
                // Wrong PIN is a field error (422), which an offline spool sets aside instead of retrying forever.
                Err((_, m)) => Err(field_errors(&m, vec![fe("$pin", "PIN", m.clone())])),
            }
        }
    };
    if b.identity == "external" {
        return super::portal::external_entry(repo, super::portal::ExternalEntry {
            entry_id: &p.id, layout_id: &p.layout_id, layout_revision: revision, client_id: &p.client_id, display_index: p.display_index,
            template: &t, def: &def, pinned, binding: &b, fields, row: if row_has_values { Some(row) } else { None }, section: section.as_ref().map(|s| s.key.clone()),
            name: ext_name, email: ext_email, collected, ip: &ip, sent: &sent, table_id: &table_id,
        }).await;
    }
    let (signer, method): (SignerRow, &str) = match b.identity.as_str() {
        "anonymous" => (ensure_anonymous_signer(repo).await.map_err(internal)?, "anonymous"),
        "kiosk" => match kiosk_session_signer(repo, &p.client_id, &collected).await.map_err(internal)? {
            Some(s) => (s, "layout:kiosk-session"),
            None if code.is_some() || pin.is_some() => by_pin(code.clone(), pin.clone()).await?,
            None => return Err(field_errors("Sign in at the e-sign kiosk first, or enter your employee code and PIN", vec![fe("_form", "Identity", "Sign in at the e-sign kiosk first, or enter your employee code and PIN")])),
        },
        _ => by_pin(code.clone(), pin.clone()).await?,
    };
    if method != "anonymous" && !signer.may_sign_def(&def) {
        return Err(field_errors("You are not on the list of people who fill in this form", vec![fe("_form", "Identity", "You are not on the list of people who fill in this form")]));
    }

    // Period (this week's timesheet) and dates the layout did not ask for.
    let day = collected.with_timezone(&Local).date_naive();
    let bounds = b.period_bounds(day);
    let period = bounds.map(|(start, _)| start.to_string());
    let anchor = bounds.map(|(start, end)| if b.period_anchor == "end" { end } else { start });
    if let (Some(pe), Some(pk)) = (anchor, def.summary.period.as_deref()) {
        if def.fields.iter().any(|f| f.key == pk && f.field_type == "date") && fields.get(pk).map(blank).unwrap_or(true) {
            fields.insert(pk.to_string(), json!(pe.to_string()));
        }
    }
    if row_has_values {
        if let Some(s) = &section {
            for c in s.columns.iter().filter(|c| c.field_type == "date") {
                if row.get(&c.key).map(blank).unwrap_or(true) { row.insert(c.key.clone(), json!(day.to_string())); }
            }
        }
    }
    let mut stored_values = Map::new();
    for (k, v) in &p.values { if !k.starts_with('$') { stored_values.insert(k.clone(), v.clone()); } }
    let source = json!({"layout_id": p.layout_id, "layout_revision": revision, "client_id": p.client_id, "display_index": p.display_index, "mode": b.mode, "identity": method, "label": format!("Interactive layout {} (revision {revision}) on display {}", p.layout_id, p.client_id)});
    let ts = now();
    let entry_stmt = |draft_id: Option<&str>, doc_id: Option<&str>, row_index: Option<i64>| st_expect(
        "INSERT INTO esign_layout_entries (id, draft_id, document_id, template_id, layout_id, layout_revision, client_id, signer_id, identity_method, row_index, values_json, collected_at, received_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) ON CONFLICT (id) DO NOTHING",
        vec![DVal::t(&p.id), DVal::ot(draft_id), DVal::ot(doc_id), DVal::t(&t.id), DVal::t(&p.layout_id), DVal::i(revision), DVal::t(&p.client_id), DVal::t(&signer.id), DVal::t(method), DVal::oi(row_index), DVal::t(Value::Object(stored_values.clone()).to_string()), DVal::t(collected.to_rfc3339()), DVal::t(&ts)],
    );

    if b.mode == "entry" {
        let mut input = json!({"fields": Value::Object(fields.clone()), "sections": {}});
        if let (true, Some(s)) = (row_has_values, &section) { input["sections"][&s.key] = json!([Value::Object(row.clone())]); }
        let row_index = if row_has_values { Some(0) } else { None };
        if !b.signature_required {
            // Seal now. The entry row is written first so a replay can never make a second document.
            let computed = template::compute(&def, &input).map_err(|e| field_errors("Please check the highlighted fields", map_errors(e, section.as_ref().map(|s| s.key.as_str()), row_index, &sent)))?;
            let _ = computed;
            match tx(repo, &[entry_stmt(None, None, row_index.map(|i| i as i64))]).await {
                Ok(_) => {}
                Err(TxError::Expectation(_)) => {
                    let r = find(repo.clone(), p.id.clone()).await.map_err(|e| internal(OpError::Internal(e)))?;
                    return Ok(duplicate(r.first().and_then(|r| r[0].text()), r.first().and_then(|r| r[1].text())));
                }
                Err(TxError::Other(m)) => return Err(internal(OpError::Internal(m))),
            }
            let payload = SignPayload { template_id: Some(t.id.clone()), values: input, consent: true, unsigned: Some(b.identity_text().to_string()), pinned_version: Some(pinned), source: Some(source.clone()), ..Default::default() };
            let kiosk_label = format!("display {}", p.client_id);
            let ctx = SignContext { origin: &origin, actor: &origin, ip: &ip, user_agent: "player", kiosk_name: Some(&kiosk_label) };
            return match sign(repo, &ctx, &signer, method, &payload, None).await {
                Ok(v) => {
                    let doc = v["document_id"].as_str().unwrap_or("").to_string();
                    let _ = x(repo, "UPDATE esign_layout_entries SET document_id = ?1 WHERE id = ?2", &[DVal::t(&doc), DVal::t(&p.id)]).await;
                    Ok(SubmitOutcome::Saved(json!({"status": "saved", "id": p.id, "table_id": table_id, "schema_version": pinned, "layout_revision": revision, "document_id": doc, "signed": false, "sealed": true})))
                }
                Err(r) => {
                    let _ = x(repo, "DELETE FROM esign_layout_entries WHERE id = ?1 AND document_id IS NULL", &[DVal::t(&p.id)]).await;
                    Err(r)
                }
            };
        }
        let computed = template::compute_draft(&def, &input).map_err(|e| field_errors("Please check the highlighted fields", map_errors(e, section.as_ref().map(|s| s.key.as_str()), row_index, &sent)))?;
        let draft_id = Uuid::new_v4().to_string();
        let title = default_title(&def, &computed.data, &signer);
        let content = json!({"values": input, "data": computed.data});
        let stmts = vec![
            entry_stmt(Some(&draft_id), None, row_index.map(|i| i as i64)),
            st("INSERT INTO esign_drafts (id, template_id, template_version, kind, title, signer_id, period, status, open_key, content_json, signature_required, source_layout_id, source_json, version, document_id, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'open', NULL, ?8, 1, ?9, ?10, 1, NULL, ?11, ?11)",
                vec![DVal::t(&draft_id), DVal::t(&t.id), DVal::i(pinned), DVal::t(&def.kind), DVal::t(&title), DVal::t(&signer.id), DVal::ot(period.as_deref()), DVal::t(content.to_string()), DVal::t(&p.layout_id), DVal::t(source.to_string()), DVal::t(&ts)]),
            audit_stmt(&origin, "draft_started", None, Some(&signer.id), Some(&origin), Some(&ip), &json!({"draft": draft_id, "entry": p.id, "template": t.slug, "layout": p.layout_id})),
        ];
        return match tx(repo, &stmts).await {
            Ok(_) => Ok(SubmitOutcome::Saved(json!({"status": "saved", "id": p.id, "table_id": table_id, "schema_version": pinned, "layout_revision": revision, "draft_id": draft_id, "signed": false}))),
            Err(TxError::Expectation(_)) => {
                let r = find(repo.clone(), p.id.clone()).await.map_err(|e| internal(OpError::Internal(e)))?;
                Ok(duplicate(r.first().and_then(|r| r[0].text()), r.first().and_then(|r| r[1].text())))
            }
            Err(TxError::Other(m)) => Err(internal(OpError::Internal(m))),
        };
    }

    // append_row: add to the person's open draft for the period.
    let Some(sec) = section.clone() else { return Err(bad(StatusCode::CONFLICT, "This layout's form binding has no table; publish it again")) };
    if !row_has_values {
        return Err(field_errors("Fill in the row first", vec![fe("_form", &sec.label, "Fill in the row first")]));
    }
    let key = open_key(&t.id, &signer.id, period.as_deref());
    let mut last_error = String::new();
    for _ in 0..MAX_ATTEMPTS {
        let open = q(repo, &format!("SELECT {DRAFT_COLS} FROM esign_drafts WHERE open_key = ?1"), &[DVal::t(&key)]).await.map_err(|e| internal(OpError::Internal(e)))?;
        let existing = open.first().map(|r| draft_from(r));
        let (draft_def, mut input) = match &existing {
            Some(d) => {
                let dd = if d.template_version == pinned { def.clone() } else { template_version(repo, &t.id, d.template_version).await.map_err(internal)?.unwrap_or_else(|| def.clone()) };
                (dd, d.values.clone())
            }
            None => (def.clone(), json!({"fields": {}, "sections": {}})),
        };
        if !input.get("fields").map(Value::is_object).unwrap_or(false) { input["fields"] = json!({}); }
        if !input.get("sections").map(Value::is_object).unwrap_or(false) { input["sections"] = json!({}); }
        for (k, v) in &fields { if !blank(v) { input["fields"][k] = v.clone(); } }
        let rows = input["sections"].get(&sec.key).and_then(Value::as_array).cloned().unwrap_or_default();
        // compute() drops all-blank rows; count kept rows so the index matches.
        let kept = rows.iter().filter(|r| sec.columns.iter().any(|c| c.field_type != "calc" && r.get(&c.key).map(|v| !blank(v)).unwrap_or(false))).count();
        if kept >= sec.max_rows {
            return Err(bad(StatusCode::CONFLICT, &format!("{} is full ({} rows). Sign it, or ask an administrator.", existing.as_ref().map(|d| d.title.clone()).unwrap_or_else(|| def.name.clone()), sec.max_rows)));
        }
        let mut rows = rows;
        rows.push(Value::Object(row.clone()));
        input["sections"][&sec.key] = Value::Array(rows);
        let computed = template::compute_draft(&draft_def, &input).map_err(|e| field_errors("Please check the highlighted fields", map_errors(e, Some(&sec.key), Some(kept), &sent)))?;
        let title = default_title(&draft_def, &computed.data, &signer);
        let content = json!({"values": input, "data": computed.data});
        let (draft_id, stmt, action) = match &existing {
            Some(d) => (d.id.clone(), st_expect(
                "UPDATE esign_drafts SET content_json = ?1, title = ?2, version = version + 1, updated_at = ?3 WHERE id = ?4 AND version = ?5 AND status = 'open'",
                vec![DVal::t(content.to_string()), DVal::t(&title), DVal::t(&ts), DVal::t(&d.id), DVal::i(d.version)],
            ), "draft_entry"),
            None => {
                let id = Uuid::new_v4().to_string();
                (id.clone(), st(
                    "INSERT INTO esign_drafts (id, template_id, template_version, kind, title, signer_id, period, status, open_key, content_json, signature_required, source_layout_id, source_json, version, document_id, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'open', ?8, ?9, ?10, ?11, ?12, 1, NULL, ?13, ?13)",
                    vec![DVal::t(&id), DVal::t(&t.id), DVal::i(pinned), DVal::t(&def.kind), DVal::t(&title), DVal::t(&signer.id), DVal::ot(period.as_deref()), DVal::t(&key), DVal::t(content.to_string()), DVal::i(b.signature_required as i64), DVal::t(&p.layout_id), DVal::t(source.to_string()), DVal::t(&ts)],
                ), "draft_started")
            }
        };
        let stmts = vec![
            entry_stmt(Some(&draft_id), None, Some(kept as i64)),
            stmt,
            audit_stmt(&origin, action, None, Some(&signer.id), Some(&origin), Some(&ip), &json!({"draft": draft_id, "entry": p.id, "row": kept, "template": t.slug, "layout": p.layout_id})),
        ];
        match tx(repo, &stmts).await {
            Ok(_) => return Ok(SubmitOutcome::Saved(json!({"status": "saved", "id": p.id, "table_id": table_id, "schema_version": pinned, "layout_revision": revision, "draft_id": draft_id, "row": kept + 1, "period": period, "signed": false}))),
            Err(TxError::Expectation(0)) => {
                let r = find(repo.clone(), p.id.clone()).await.map_err(|e| internal(OpError::Internal(e)))?;
                return Ok(duplicate(r.first().and_then(|r| r[0].text()), r.first().and_then(|r| r[1].text())));
            }
            // The draft changed (another entry, or it was signed) or another
            // entry just opened it: read it again and retry.
            Err(TxError::Expectation(_)) => last_error = "draft changed".into(),
            Err(TxError::Other(m)) => {
                if let Some(r) = find(repo.clone(), p.id.clone()).await.map_err(|e| internal(OpError::Internal(e)))?.first() {
                    return Ok(duplicate(r[0].text(), r[1].text()));
                }
                last_error = m;
            }
        }
    }
    Err(internal(OpError::Internal(format!("could not add the row: {last_error}"))))
}

// ── Admin: drafts ───────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, Default)]
pub(super) struct DraftQuery {
    #[serde(default)] pub(super) status: Option<String>,
    #[serde(default)] pub(super) template: Option<String>,
    #[serde(default)] pub(super) signer: Option<String>,
    #[serde(default)] pub(super) limit: Option<i64>,
}

pub(super) async fn list_drafts(repo: &ClientRepository, f: &DraftQuery, only_signer: Option<&str>) -> Result<Vec<Value>, OpError> {
    let mut sql = "SELECT d.id, d.template_id, d.template_version, d.kind, d.title, d.signer_id, d.period, d.status, d.signature_required, d.source_layout_id, d.version, d.document_id, d.created_at, d.updated_at, s.display_name, s.code, t.name, l.name, (SELECT COUNT(*) FROM esign_layout_entries e WHERE e.draft_id = d.id) FROM esign_drafts d LEFT JOIN esign_signers s ON s.id = d.signer_id LEFT JOIN esign_templates t ON t.id = d.template_id LEFT JOIN layouts l ON l.id = d.source_layout_id WHERE 1 = 1".to_string();
    let mut params = Vec::new();
    let status = f.status.clone().unwrap_or_else(|| "open".into());
    if status != "all" {
        if !["open", "signed", "discarded"].contains(&status.as_str()) { return Err(OpError::Invalid("Unknown status".into())); }
        params.push(DVal::t(status));
        sql.push_str(&format!(" AND d.status = ?{}", params.len()));
    }
    if let Some(t) = bounded(&f.template, 100)? { params.push(DVal::t(t)); sql.push_str(&format!(" AND d.template_id = ?{}", params.len())); }
    if let Some(s) = only_signer.map(str::to_string).or(bounded(&f.signer, 100)?) { params.push(DVal::t(s)); sql.push_str(&format!(" AND d.signer_id = ?{}", params.len())); }
    sql.push_str(&format!(" ORDER BY d.updated_at DESC LIMIT {}", f.limit.unwrap_or(200).clamp(1, 500)));
    let rows = q(repo, &sql, &params).await?;
    Ok(rows.iter().map(|r| json!({
        "id": r[0].s(), "template_id": r[1].s(), "template_version": r[2].int(), "kind": r[3].s(), "title": r[4].s(),
        "signer": {"id": r[5].s(), "name": r[14].text(), "code": r[15].text(), "anonymous": r[5].s() == ANONYMOUS_SIGNER_ID},
        "period": r[6].text(), "status": r[7].s(), "signature_required": r[8].int().unwrap_or(1) == 1,
        "layout": {"id": r[9].text(), "name": r[17].text()}, "version": r[10].int(), "document_id": r[11].text(),
        "created_at": r[12].s(), "updated_at": r[13].s(), "template_name": r[16].text(), "entries": r[18].int().unwrap_or(0),
    })).collect())
}

pub(super) async fn draft_json(repo: &ClientRepository, d: &Draft) -> Result<Value, OpError> {
    let (t, def) = draft_definition(repo, d).await?;
    let signer = load_signer(repo, &d.signer_id).await?;
    // What still blocks signing (required values, minimum rows, form checks).
    let missing = match template::compute(&def, &d.values) { Ok(_) => vec![], Err(e) => e };
    let entries = q(repo, "SELECT id, layout_id, layout_revision, client_id, identity_method, row_index, collected_at, received_at FROM esign_layout_entries WHERE draft_id = ?1 ORDER BY received_at LIMIT 500", &[DVal::t(&d.id)]).await?;
    let ids: Vec<String> = entries.iter().map(|r| r[0].s()).collect();
    let mut deliveries = crate::destinations::deliveries_for(repo, &ids).await;
    Ok(json!({
        "id": d.id, "template": {"id": t.id, "slug": t.slug, "name": t.name, "current_version": t.version}, "template_version": d.template_version,
        "definition": def, "title": d.title, "period": d.period, "status": d.status, "signature_required": d.signature_required,
        "signer": signer.map(|s| json!({"id": s.id, "name": s.name, "code": s.code, "anonymous": s.id == ANONYMOUS_SIGNER_ID})),
        "values": d.values, "data": d.data, "missing": missing, "version": d.version, "document_id": d.document_id,
        "created_at": d.created_at, "updated_at": d.updated_at, "source": d.source,
        "entries": entries.iter().map(|r| json!({"id": r[0].s(), "layout_id": r[1].s(), "layout_revision": r[2].int(), "client_id": r[3].s(), "identity": r[4].s(), "row": r[5].int(), "collected_at": r[6].s(), "received_at": r[7].s(), "deliveries": deliveries.remove(&r[0].s()).unwrap_or_default()})).collect::<Vec<_>>(),
    }))
}

pub(super) async fn drafts_handler(State(repo): State<ClientRepository>, Query(f): Query<DraftQuery>) -> Result<Json<Value>, OpError> {
    Ok(Json(json!({"drafts": list_drafts(&repo, &f, None).await?})))
}

pub(super) async fn draft_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let d = load_draft(&repo, &id).await?.ok_or_else(|| OpError::NotFound("Draft not found".into()))?;
    Ok(Json(draft_json(&repo, &d).await?))
}

/// Seal a draft whose layout binding does not need a signature.
pub(super) async fn finalize_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, conn: Conn, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let d = match load_draft(&repo, &id).await { Ok(Some(d)) => d, Ok(None) => return deny(StatusCode::NOT_FOUND, "Draft not found"), Err(e) => return e.into_response() };
    if d.signature_required { return deny(StatusCode::CONFLICT, "This draft needs a signature; sign it at a kiosk or here after signing in"); }
    let signer = match load_signer(&repo, &d.signer_id).await { Ok(Some(s)) => s, Ok(None) => return deny(StatusCode::NOT_FOUND, "Signer not found"), Err(e) => return e.into_response() };
    let origin = admin_origin(&principal);
    let ip = client_ip(&headers, conn_ref(&conn));
    let ua = user_agent(&headers);
    let ctx = SignContext { origin: &origin, actor: &principal.username, ip: &ip, user_agent: &ua, kiosk_name: None };
    let identity = d.source.get("identity").and_then(Value::as_str).unwrap_or("layout").to_string();
    let payload = SignPayload { template_id: Some(d.template_id.clone()), values: d.values.clone(), consent: true, draft_id: Some(d.id.clone()), unsigned: Some(format!("finalized by {} without a signature", principal.username)), source: Some(d.source.clone()), ..Default::default() };
    match sign(&repo, &ctx, &signer, &identity, &payload, None).await { Ok(v) => Json(v).into_response(), Err(r) => r }
}

pub(super) async fn discard_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let ts = now();
    tx(&repo, &[
        st_expect("UPDATE esign_drafts SET status = 'discarded', open_key = NULL, version = version + 1, updated_at = ?1 WHERE id = ?2 AND status = 'open'", vec![DVal::t(&ts), DVal::t(&id)]),
        audit_stmt(&principal.username, "draft_discarded", None, None, None, None, &json!({"draft": id})),
    ]).await.map_err(|e| match e { TxError::Expectation(_) => OpError::NotFound("Draft not found or not open".into()), TxError::Other(m) => OpError::Internal(m) })?;
    Ok(Json(json!({"discarded": true})))
}

// ── Kiosk: the signed-in person's drafts ────────────────────────────────────

pub(super) async fn kiosk_drafts_handler(State(repo): State<ClientRepository>, headers: HeaderMap) -> Response {
    let k = match kiosk_from_headers(&repo, &headers).await { Ok(k) => k, Err(r) => return r };
    let s = match session(&repo, &headers, &kiosk_origin(&k)).await { Ok(s) => s, Err(r) => return r };
    match list_drafts(&repo, &DraftQuery { limit: Some(50), ..Default::default() }, Some(&s.signer.id)).await {
        Ok(list) => Json(json!({"drafts": list})).into_response(),
        Err(e) => e.into_response(),
    }
}

pub(super) async fn kiosk_draft_handler(State(repo): State<ClientRepository>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let k = match kiosk_from_headers(&repo, &headers).await { Ok(k) => k, Err(r) => return r };
    let s = match session(&repo, &headers, &kiosk_origin(&k)).await { Ok(s) => s, Err(r) => return r };
    match load_draft(&repo, &id).await {
        Ok(Some(d)) if d.signer_id == s.signer.id && d.status == "open" => match draft_json(&repo, &d).await {
            Ok(mut v) => { if let Some(o) = v.as_object_mut() { o.remove("entries"); o.remove("source"); } Json(v).into_response() }
            Err(e) => e.into_response(),
        },
        Ok(_) => deny(StatusCode::NOT_FOUND, "Draft not found"),
        Err(e) => e.into_response(),
    }
}

// ── Starter layout for a form ───────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub(super) struct StarterLayoutPayload {
    #[serde(default)]
    binding: EsignBindingInput,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EsignBindingInput {
    #[serde(default = "d_mode")] mode: String,
    #[serde(default)] section: Option<String>,
    #[serde(default = "d_period")] period: String,
    #[serde(default = "d_identity")] identity: String,
    #[serde(default = "yes")] signature_required: bool,
    #[serde(default = "d_anchor")] period_anchor: String,
}

impl Default for EsignBindingInput {
    fn default() -> Self {
        Self { mode: d_mode(), section: None, period: d_period(), identity: d_identity(), signature_required: true, period_anchor: d_anchor() }
    }
}

/// A ready-to-edit interactive layout whose widgets are mapped to the form:
/// the admin can move and restyle them in the layout editor, then publish.
pub fn starter_layout(def: &Definition, b: &EsignBinding, layout_id: &str, name: &str) -> Value {
    let fields = capture_fields(def, b);
    // Header fields that the period fills in are left out of the layout.
    let auto = def.summary.period.as_deref().filter(|_| b.period != "none").map(|k| format!("f.{k}"));
    let shown: Vec<&Value> = fields.iter().filter(|f| {
        let key = f["key"].as_str().unwrap_or("");
        Some(key.to_string()) != auto && (b.mode == "entry" || !key.starts_with("f.") || f["required"] == json!(true))
            && !(f["esign_type"] == json!("date") && key.starts_with("r."))
    }).collect();
    let mut widgets: Vec<Value> = vec![json!({"id": Uuid::new_v4().to_string(), "widget_type": "text", "x": 5.0, "y": 3.0, "w": 90.0, "h": 9.0, "z": 1,
        "props": {"content": def.name, "font_size": 40, "color": "#ffffff", "align": "center"}})];
    let columns = if shown.len() > 4 { 2 } else { 1 };
    let col_w = if columns == 2 { 42.0 } else { 60.0 };
    let rows_per_col = shown.len().div_ceil(columns).max(1);
    let row_h = (44.0 / rows_per_col as f64 - 1.0).clamp(7.0, 14.0);
    for (i, f) in shown.iter().enumerate() {
        let (col, row) = (i / rows_per_col, i % rows_per_col);
        let x = if columns == 2 { 5.0 + col as f64 * 47.0 } else { 20.0 };
        let y = 14.0 + row as f64 * (row_h + 1.0);
        let label = f["label"].as_str().unwrap_or("").to_string();
        let options: Vec<Value> = f["config"].get("options").and_then(Value::as_array).cloned().unwrap_or_default();
        let (wt, mut props) = match (f["type"].as_str().unwrap_or("text"), f["esign_type"].as_str().unwrap_or("")) {
            ("bool", _) => ("checkbox", json!({"label": label, "checked": false})),
            ("select", _) if options.len() <= 4 => ("radio", json!({"label": label, "options": options, "selected": ""})),
            ("select", _) => ("dropdown", json!({"label": label, "options": options})),
            ("long_text", _) => ("textbox", json!({"label": label, "placeholder": "", "value": "", "multiline": true})),
            (_, "time") => ("textbox", json!({"label": label, "placeholder": "HH:MM", "value": ""})),
            (_, "link") => ("textbox", json!({"label": label, "placeholder": "https://", "value": ""})),
            _ => ("textbox", json!({"label": label, "placeholder": "", "value": ""})),
        };
        if f["key"] == json!("$pin") { props["masked"] = json!(true); }
        props["data_field_id"] = f["key"].clone();
        widgets.push(json!({"id": Uuid::new_v4().to_string(), "widget_type": wt, "x": x, "y": y, "w": col_w, "h": row_h, "z": 2, "props": props}));
    }
    let bottom = 14.0 + rows_per_col as f64 * (row_h + 1.0);
    widgets.push(json!({"id": Uuid::new_v4().to_string(), "widget_type": "button", "x": 38.0, "y": (bottom + 1.0).min(59.0), "w": 24.0, "h": 8.0, "z": 3,
        "props": {"label": if b.mode == "append_row" { "Add entry" } else { "Submit" }, "action": "submit_page", "style": "primary", "targetPageId": ""}}));
    widgets.push(json!({"id": Uuid::new_v4().to_string(), "widget_type": "keyboard", "x": 10.0, "y": 69.0, "w": 80.0, "h": 30.0, "z": 5,
        "props": {"label": "Keyboard", "mode": "full", "visibility": "on_focus"}}));
    let at = now();
    json!({"id": layout_id, "name": name, "widgets": widgets, "interactive": true, "canvas_orientation": "landscape", "folder_id": null,
        "page_type": "single", "timing_mode": "global", "duration": 15, "shuffle": false, "items": [], "created_at": at, "updated_at": at})
}

pub(super) async fn starter_layout_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(p): Json<StarterLayoutPayload>) -> Result<Json<Value>, OpError> {
    let t = load_template(&repo, &id).await?.filter(|t| !t.archived).ok_or_else(|| OpError::NotFound("Form not found".into()))?;
    let b = EsignBinding { template_id: t.id.clone(), mode: p.binding.mode, section: p.binding.section, period: p.binding.period, identity: p.binding.identity, signature_required: p.binding.signature_required, period_anchor: p.binding.period_anchor }
        .clean(&repo).await.map_err(OpError::Invalid)?;
    let name = match p.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) { Some(n) => clean_text(n, 120, "Layout name")?, None => format!("{} entry", t.name) };
    let layout_id = Uuid::new_v4().to_string();
    let mut layout: crate::models::Layout = serde_json::from_value(starter_layout(&t.def, &b, &layout_id, &name)).map_err(|e| OpError::Internal(e.to_string()))?;
    crate::layout_normalize::normalize_layout(&mut layout);
    repo.save_layout(&layout).await.map_err(OpError::Internal)?;
    let binding = crate::interactive_data::LayoutBinding {
        thank_you_message: Some(if b.signature_required { "Saved. Sign it later at the e-sign kiosk.".into() } else { "Thank you!".into() }),
        thank_you_seconds: Some(4), idle_seconds: Some(60), esign: Some(b.clone()), ..Default::default()
    };
    crate::interactive_data::set_binding(&repo, &layout.id, &binding).await.map_err(OpError::Internal)?;
    audit(&repo, &principal.username, "starter_layout_created", None, None, None, None, json!({"template": t.slug, "layout": layout.id})).await;
    Ok(Json(json!({"layout": {"id": layout.id, "name": layout.name}, "binding": binding})))
}
