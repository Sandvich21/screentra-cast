//! E-sign form templates: definition, validation and calculation.
//!
//! A template is JSON owned by the add-on (`esign_templates`), not a data
//! table: it has header fields, repeating sections (line items, daily
//! entries), calculated fields and checks. Plain field types reuse the
//! interactive-data validators (`interactive_data::validate_value`), so a
//! text, number, date or choice value means the same thing in both places.
//! `time`, `link` and `calc` are e-sign types.

use super::expr::{self, Val};
use crate::interactive_data::{validate_value, FieldError, FieldSpec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub const FIELD_TYPES: &[&str] = &["text", "long_text", "number", "integer", "date", "time", "email", "select", "bool", "link", "calc", "signature"];
pub const FORMATS: &[&str] = &["number", "hours", "currency", "integer"];
const MAX_FIELDS: usize = 40;
const MAX_SECTIONS: usize = 4;
const MAX_ROWS_CAP: usize = 200;
pub const MAX_URL_LEN: usize = 2048;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct FieldDef {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub field_type: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub config: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// Relative column width in the PDF and the kiosk grid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    /// Signer role that fills this field (forms with several roles). None: the first role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Check {
    pub expr: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GroupTotal {
    pub key: String,
    pub label: String,
    pub group_by: String,
    pub sum: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Section {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub min_rows: usize,
    #[serde(default = "default_max_rows")]
    pub max_rows: usize,
    pub columns: Vec<FieldDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<Check>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_totals: Vec<GroupTotal>,
    /// Signer role that fills this table. None: the first role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}
fn default_max_rows() -> usize { 50 }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct Summary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_format: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Definition {
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub consent_text: String,
    #[serde(default)]
    pub fields: Vec<FieldDef>,
    #[serde(default)]
    pub sections: Vec<Section>,
    #[serde(default)]
    pub totals: Vec<FieldDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<Check>,
    #[serde(default)]
    pub summary: Summary,
    /// Signer roles. Phase 1 has one ("signer"); phase 2 routes later roles by email.
    #[serde(default = "default_roles")]
    pub signer_roles: Vec<Value>,
}
fn default_roles() -> Vec<Value> { vec![json!({"key": "signer", "label": "Signed by"})] }

/// Signer group names: 1-40 characters, letters, digits, space, '-' and '_'.
pub fn valid_group(g: &str) -> bool {
    let t = g.trim();
    !t.is_empty() && t.len() <= 40 && t == g && t.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-' || c == '_')
}

pub fn valid_key(k: &str) -> bool {
    let mut c = k.chars();
    matches!(c.next(), Some(ch) if ch.is_ascii_lowercase()) && k.len() <= 40 && k.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

fn check_field(f: &FieldDef, ctx: &str) -> Result<(), String> {
    if !valid_key(&f.key) {
        return Err(format!("{ctx}: bad key '{}'", f.key));
    }
    if f.label.trim().is_empty() || f.label.len() > 120 {
        return Err(format!("{ctx}: field '{}' needs a label (max 120)", f.key));
    }
    if !FIELD_TYPES.contains(&f.field_type.as_str()) {
        return Err(format!("{ctx}: unknown type '{}'", f.field_type));
    }
    if let Some(fmt) = &f.format {
        if !FORMATS.contains(&fmt.as_str()) {
            return Err(format!("{ctx}: unknown format '{fmt}'"));
        }
    }
    if f.field_type == "calc" {
        let src = f.expr.as_deref().ok_or_else(|| format!("{ctx}: calc field '{}' needs an expr", f.key))?;
        expr::parse(src).map_err(|e| format!("{ctx}: '{}': {e}", f.key))?;
    } else if f.expr.is_some() {
        return Err(format!("{ctx}: only calc fields have an expr ('{}')", f.key));
    }
    if f.field_type == "select" {
        let n = f.config.get("options").and_then(Value::as_array).map(|o| o.len()).unwrap_or(0);
        if n == 0 { return Err(format!("{ctx}: choice field '{}' needs at least one option", f.key)); }
    }
    Ok(())
}

pub const MAX_ROLES: usize = 4;

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|g| g.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

impl Definition {
    pub fn section(&self, key: &str) -> Option<&Section> { self.sections.iter().find(|s| s.key == key) }

    pub fn role_keys(&self) -> Vec<String> {
        self.signer_roles.iter().map(|r| r.get("key").and_then(Value::as_str).unwrap_or("").to_string()).collect()
    }
    pub fn multi_role(&self) -> bool { self.signer_roles.len() > 1 }
    pub fn first_role(&self) -> String { self.role_keys().into_iter().next().unwrap_or_else(|| "signer".into()) }
    pub fn role(&self, key: &str) -> Option<&Value> { self.signer_roles.iter().find(|r| r.get("key").and_then(Value::as_str) == Some(key)) }
    pub fn role_index(&self, key: &str) -> Option<usize> { self.role_keys().iter().position(|k| k == key) }
    pub fn role_label(&self, key: &str) -> String {
        self.role(key).and_then(|r| r.get("label")).and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| key.to_string())
    }
    pub fn role_groups(&self, key: &str) -> Vec<String> { str_list(self.role(key).and_then(|r| r.get("groups"))) }
    pub fn role_people(&self, key: &str) -> Vec<String> { str_list(self.role(key).and_then(|r| r.get("people"))) }
    /// A fixed address the role is routed to (e.g. purchasing@...), if set.
    pub fn role_email(&self, key: &str) -> Option<String> {
        self.role(key).and_then(|r| r.get("email")).and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty())
    }
    pub fn field_role<'a>(&'a self, f: &'a FieldDef) -> String { f.role.clone().unwrap_or_else(|| self.first_role()) }
    pub fn section_role(&self, s: &Section) -> String { s.role.clone().unwrap_or_else(|| self.first_role()) }

    /// The form as it is validated when role number `stage` (0-based) signs:
    /// fields and tables of later roles are not required yet.
    pub fn for_stage(&self, stage: usize) -> Definition {
        if !self.multi_role() { return self.clone(); }
        let keys = self.role_keys();
        let later = |r: String| keys.iter().position(|k| *k == r).map(|i| i > stage).unwrap_or(false);
        let mut d = self.clone();
        let roles: Vec<String> = d.fields.iter().map(|f| self.field_role(f)).collect();
        for (f, r) in d.fields.iter_mut().zip(roles) { if later(r) { f.required = false; } }
        let sroles: Vec<String> = d.sections.iter().map(|s| self.section_role(s)).collect();
        for (s, r) in d.sections.iter_mut().zip(sroles) {
            if later(r) { s.min_rows = 0; for c in s.columns.iter_mut() { c.required = false; } }
        }
        d
    }

    /// Input for role `role`: its own fields and tables from `submitted`, every
    /// other value from `previous` (the last sealed data). Calculated values are
    /// dropped; the server works them out again.
    pub fn merge_for_role(&self, previous: &Value, submitted: &Value, role: &str) -> Value {
        let mut fields = Map::new();
        for f in self.fields.iter().filter(|f| f.field_type != "calc" && f.field_type != "signature") {
            let src = if self.field_role(f) == role { submitted } else { previous };
            if let Some(v) = src.get("fields").and_then(|x| x.get(&f.key)) { fields.insert(f.key.clone(), v.clone()); }
        }
        let mut sections = Map::new();
        for s in &self.sections {
            let src = if self.section_role(s) == role { submitted } else { previous };
            let rows: Vec<Value> = src.get("sections").and_then(|x| x.get(&s.key)).and_then(Value::as_array).map(|rows| rows.iter().map(|r| {
                let mut o = Map::new();
                for c in s.columns.iter().filter(|c| c.field_type != "calc") {
                    if let Some(v) = r.get(&c.key) { o.insert(c.key.clone(), v.clone()); }
                }
                Value::Object(o)
            }).collect()).unwrap_or_default();
            sections.insert(s.key.clone(), Value::Array(rows));
        }
        json!({"fields": fields, "sections": sections})
    }

    /// Signer groups allowed to sign this form (role 1). Empty: anyone active.
    pub fn signer_groups(&self) -> Vec<String> {
        self.signer_roles.first().and_then(|r| r.get("groups")).and_then(Value::as_array)
            .map(|g| g.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
    }

    /// People (by employee code) allowed to sign this form, besides the groups.
    pub fn signer_people(&self) -> Vec<String> {
        self.signer_roles.first().and_then(|r| r.get("people")).and_then(Value::as_array)
            .map(|g| g.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
    }

    /// The label printed over the signature ("Signed by", "Employee signature").
    pub fn signature_label(&self) -> String {
        self.fields.iter().find(|f| f.field_type == "signature").map(|f| f.label.clone())
            .or_else(|| self.signer_roles.first().and_then(|r| r.get("label")).and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| "Signature".into())
    }

    fn validate_roles(&self) -> Result<(), String> {
        if self.signer_roles.is_empty() || self.signer_roles.len() > MAX_ROLES {
            return Err(format!("A form has 1 to {MAX_ROLES} signer roles"));
        }
        let keys = self.role_keys();
        if keys.iter().enumerate().any(|(i, k)| keys[..i].contains(k)) {
            return Err("Signer role keys must be different".into());
        }
        let bad_role = |r: &Option<String>| r.as_ref().is_some_and(|k| !keys.contains(k));
        if self.fields.iter().any(|f| bad_role(&f.role)) || self.sections.iter().any(|s| bad_role(&s.role) || s.columns.iter().any(|c| c.role.is_some())) {
            return Err("A field or table names a signer role the form does not have (columns follow their table)".into());
        }
        if self.fields.iter().any(|f| f.field_type == "signature") && self.signer_roles.len() > 1 {
            return Err("Forms with several signer roles print one signature block per role; remove the signature field".into());
        }
        for r in &self.signer_roles {
            let key = r.get("key").and_then(Value::as_str).unwrap_or("");
            let label = r.get("label").and_then(Value::as_str).unwrap_or("");
            if !valid_key(key) || label.trim().is_empty() || label.len() > 80 {
                return Err("Each signer role needs a key and a label".into());
            }
            if let Some(g) = r.get("groups") {
                let list = g.as_array().ok_or("Signer groups must be a list")?;
                if list.len() > 20 || list.iter().any(|v| v.as_str().map(|s| !valid_group(s)).unwrap_or(true)) {
                    return Err("Signer groups must be short names (letters, digits, spaces, - and _)".into());
                }
            }
            if let Some(e) = r.get("email").filter(|e| !e.is_null()) {
                let e = e.as_str().ok_or("A role's email must be text")?;
                if !e.is_empty() && (e.len() > 254 || !e.contains('@') || e.chars().any(|c| c.is_whitespace() || c.is_control())) {
                    return Err(format!("Role '{label}': enter a valid email address or leave it empty"));
                }
            }
            if let Some(g) = r.get("people") {
                let list = g.as_array().ok_or("Signer people must be a list of employee codes")?;
                if list.len() > 50 || list.iter().any(|v| v.as_str().map(|s| s.trim().is_empty() || s.len() > 40 || s.chars().any(char::is_control)).unwrap_or(true)) {
                    return Err("Signer people must be employee codes (up to 50)".into());
                }
            }
        }
        Ok(())
    }

    /// Structural validation, including that every expression only refers to
    /// fields that exist and are computed before it.
    pub fn validate(&self) -> Result<(), String> {
        if !valid_key(&self.kind) {
            return Err("Template kind must be a lowercase key".into());
        }
        if self.name.trim().is_empty() || self.name.len() > 120 {
            return Err("Template name is required (max 120)".into());
        }
        if self.consent_text.trim().len() < 20 || self.consent_text.len() > 2000 {
            return Err("Consent text is required (20 to 2000 characters)".into());
        }
        if self.fields.len() > MAX_FIELDS || self.totals.len() > MAX_FIELDS || self.sections.len() > MAX_SECTIONS {
            return Err("Template is too large".into());
        }
        self.validate_roles()?;
        let mut seen: Vec<String> = Vec::new();
        let mut known: Vec<String> = Vec::new(); // names available to header-level expressions
        let mut signature_fields = 0;
        for f in &self.fields {
            check_field(f, "field")?;
            if seen.contains(&f.key) { return Err(format!("Duplicate key '{}'", f.key)); }
            seen.push(f.key.clone());
            if f.field_type == "signature" {
                // Marks where the signature block goes; it holds no value and cannot be used in formulas.
                signature_fields += 1;
                if signature_fields > 1 { return Err("A form has at most one signature field".into()); }
                continue;
            }
            if let Some(src) = &f.expr {
                for r in expr::refs(&expr::parse(src)?) {
                    if !known.contains(&r) { return Err(format!("'{}' refers to '{r}', which is not defined before it", f.key)); }
                }
            }
            known.push(f.key.clone());
        }
        for s in &self.sections {
            if !valid_key(&s.key) || seen.contains(&s.key) { return Err(format!("Bad or duplicate section key '{}'", s.key)); }
            seen.push(s.key.clone());
            if s.columns.is_empty() || s.columns.len() > MAX_FIELDS { return Err(format!("Section '{}' needs 1 to {MAX_FIELDS} columns", s.key)); }
            if s.max_rows == 0 || s.max_rows > MAX_ROWS_CAP || s.min_rows > s.max_rows { return Err(format!("Section '{}' has bad row limits", s.key)); }
            let mut row_known = known.clone();
            let mut cols: Vec<String> = Vec::new();
            for c in &s.columns {
                check_field(c, &format!("section {}", s.key))?;
                if c.field_type == "signature" { return Err(format!("Section '{}': a signature cannot be a table column", s.key)); }
                if cols.contains(&c.key) { return Err(format!("Duplicate column '{}'", c.key)); }
                if let Some(src) = &c.expr {
                    for r in expr::refs(&expr::parse(src)?) {
                        if !row_known.contains(&r) { return Err(format!("'{}.{}' refers to '{r}', which is not defined before it", s.key, c.key)); }
                    }
                }
                cols.push(c.key.clone());
                row_known.push(c.key.clone());
            }
            for chk in &s.checks {
                for r in expr::refs(&expr::parse(&chk.expr)?) {
                    if !row_known.contains(&r) { return Err(format!("Check in '{}' refers to unknown '{r}'", s.key)); }
                }
            }
            for g in &s.group_totals {
                if !valid_key(&g.key) || !cols.contains(&g.group_by) || !cols.contains(&g.sum) {
                    return Err(format!("Group total '{}' must group and sum columns of '{}'", g.key, s.key));
                }
            }
            for c in &cols { known.push(format!("{}.{}", s.key, c)); }
        }
        for t in &self.totals {
            check_field(t, "totals")?;
            if t.field_type != "calc" { return Err(format!("Total '{}' must be a calc field", t.key)); }
            if seen.contains(&t.key) { return Err(format!("Duplicate key '{}'", t.key)); }
            seen.push(t.key.clone());
            for r in expr::refs(&expr::parse(t.expr.as_deref().unwrap_or(""))?) {
                if !known.contains(&r) { return Err(format!("Total '{}' refers to '{r}', which is not defined before it", t.key)); }
            }
            known.push(t.key.clone());
        }
        for chk in &self.checks {
            for r in expr::refs(&expr::parse(&chk.expr)?) {
                if !known.contains(&r) { return Err(format!("Check refers to unknown '{r}'")); }
            }
        }
        Ok(())
    }
}

/// http(s) only, no credentials, no whitespace or control characters.
pub fn clean_link(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.len() > MAX_URL_LEN {
        return Err(format!("Links can be at most {MAX_URL_LEN} characters"));
    }
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Links cannot contain spaces".into());
    }
    let url = url::Url::parse(s).map_err(|_| "Enter a full link starting with https://".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Only http and https links are allowed".into());
    }
    if url.host_str().map(str::is_empty).unwrap_or(true) {
        return Err("The link needs a website address".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Links cannot contain a user name or password".into());
    }
    Ok(url.to_string())
}

fn spec_for(f: &FieldDef) -> FieldSpec {
    FieldSpec {
        id: f.key.clone(),
        key: f.key.clone(),
        label: f.label.clone(),
        field_type: f.field_type.clone(),
        required: f.required,
        unique: false,
        default: None,
        config: if f.config.is_null() { json!({}) } else { f.config.clone() },
        pii: false,
        position: 0,
        added_in_version: 1,
        hidden_in_version: None,
    }
}

fn blank(v: &Value) -> bool { matches!(v, Value::Null) || matches!(v, Value::String(s) if s.trim().is_empty()) }

/// Validate one input value (never a calc).
pub fn clean_value(f: &FieldDef, v: &Value) -> Result<Value, String> {
    if blank(v) {
        return Ok(Value::Null);
    }
    match f.field_type.as_str() {
        "time" => {
            let s = v.as_str().ok_or("Expected a time (HH:MM)")?;
            let m = expr::time_minutes(s).ok_or("Expected a time (HH:MM)")?;
            Ok(json!(format!("{:02}:{:02}", m / 60, m % 60)))
        }
        "link" => clean_link(v.as_str().ok_or("Expected a link")?).map(Value::String),
        "calc" | "signature" => Ok(Value::Null),
        _ => validate_value(&spec_for(f), v),
    }
}

fn fe(key: String, label: &str, message: impl Into<String>) -> FieldError {
    FieldError { key, label: label.to_string(), message: message.into() }
}

fn tolerance(format: Option<&str>) -> f64 {
    match format { Some("currency") => 0.005, Some("hours") => 0.005, _ => 1e-6 }
}

fn json_num(v: &Value) -> Option<f64> { v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())) }

/// Result of validating and calculating a submitted form.
#[derive(Clone, Debug, PartialEq)]
pub struct Computed {
    /// `{fields: {...header + totals}, sections: {key: [rows incl. calcs]}, groups: {key: [{group, value}]}}`
    pub data: Value,
    /// Calc values the client sent that do not match the server's.
    pub mismatches: Vec<FieldError>,
}

/// Validate input, run every calculation server-side, run checks, and compare
/// with the calc values the client displayed. Input shape:
/// `{fields: {k: v}, sections: {key: [{k: v}]}}`.
pub fn compute(def: &Definition, input: &Value) -> Result<Computed, Vec<FieldError>> {
    compute_mode(def, input, true)
}

/// Like `compute`, for a draft that is still being filled (from an
/// interactive layout, one row at a time): values are still validated and
/// every calculation still runs, but missing required values, minimum row
/// counts and whole-form checks wait until the draft is signed.
pub fn compute_draft(def: &Definition, input: &Value) -> Result<Computed, Vec<FieldError>> {
    compute_mode(def, input, false)
}

fn compute_mode(def: &Definition, input: &Value, strict: bool) -> Result<Computed, Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut mismatches = Vec::new();
    let empty = Map::new();
    let in_fields = input.get("fields").and_then(Value::as_object).unwrap_or(&empty);
    let in_sections = input.get("sections").and_then(Value::as_object).unwrap_or(&empty);
    let mut header: Map<String, Value> = Map::new();
    let compare = |key: String, label: &str, format: Option<&str>, client: Option<&Value>, server: &Value, mismatches: &mut Vec<FieldError>| {
        if let Some(c) = client.filter(|c| !blank(c)) {
            let ok = match (json_num(c), server.as_f64()) {
                (Some(a), Some(b)) => (a - b).abs() <= tolerance(format),
                _ => c == server,
            };
            if !ok {
                mismatches.push(fe(key, label, format!("Calculated value differs: form showed {c}, server computed {server}")));
            }
        }
    };
    let lookup_in = |scope: &[&Map<String, Value>], name: &str| -> Option<Val> {
        scope.iter().find_map(|m| m.get(name)).map(Val::from_json)
    };
    for f in &def.fields {
        if f.field_type == "signature" { continue; }
        if f.field_type == "calc" {
            let v = expr::eval_str(f.expr.as_deref().unwrap_or(""), &|n| lookup_in(&[&header], n)).map(|v| v.to_json());
            match v {
                Ok(v) => { compare(f.key.clone(), &f.label, f.format.as_deref(), in_fields.get(&f.key), &v, &mut mismatches); header.insert(f.key.clone(), v); }
                Err(e) => { errors.push(fe(f.key.clone(), &f.label, e)); header.insert(f.key.clone(), Value::Null); }
            }
            continue;
        }
        let raw = in_fields.get(&f.key).cloned().or_else(|| f.default.clone()).unwrap_or(Value::Null);
        match clean_value(f, &raw) {
            Ok(v) => {
                if strict && f.required && v.is_null() { errors.push(fe(f.key.clone(), &f.label, "Required")); }
                header.insert(f.key.clone(), v);
            }
            Err(e) => { errors.push(fe(f.key.clone(), &f.label, e)); header.insert(f.key.clone(), Value::Null); }
        }
    }
    let mut sections_out = Map::new();
    let mut groups_out = Map::new();
    let mut columns: Map<String, Value> = Map::new(); // "section.col" -> list
    for s in &def.sections {
        let rows_in: Vec<Value> = in_sections.get(&s.key).and_then(Value::as_array).cloned().unwrap_or_default();
        // Rows where every input cell is blank are dropped (an untouched spare row).
        let rows_in: Vec<Value> = rows_in
            .into_iter()
            .filter(|r| s.columns.iter().any(|c| c.field_type != "calc" && r.get(&c.key).map(|v| !blank(v)).unwrap_or(false)))
            .collect();
        if rows_in.len() > s.max_rows {
            errors.push(fe(s.key.clone(), &s.label, format!("At most {} rows", s.max_rows)));
        }
        if strict && rows_in.len() < s.min_rows {
            errors.push(fe(s.key.clone(), &s.label, format!("Add at least {} row{}", s.min_rows, if s.min_rows == 1 { "" } else { "s" })));
        }
        let mut rows_out = Vec::new();
        for (i, r) in rows_in.iter().take(s.max_rows).enumerate() {
            let mut row = Map::new();
            for c in &s.columns {
                let path = format!("{}.{}.{}", s.key, i, c.key);
                if c.field_type == "calc" {
                    let v = expr::eval_str(c.expr.as_deref().unwrap_or(""), &|n| lookup_in(&[&row, &header], n)).map(|v| v.to_json());
                    match v {
                        Ok(v) => { compare(path, &c.label, c.format.as_deref(), r.get(&c.key), &v, &mut mismatches); row.insert(c.key.clone(), v); }
                        Err(e) => { errors.push(fe(path, &c.label, e)); row.insert(c.key.clone(), Value::Null); }
                    }
                    continue;
                }
                let raw = r.get(&c.key).cloned().or_else(|| c.default.clone()).unwrap_or(Value::Null);
                match clean_value(c, &raw) {
                    Ok(v) => {
                        if c.required && v.is_null() { errors.push(fe(path, &c.label, "Required")); }
                        row.insert(c.key.clone(), v);
                    }
                    Err(e) => { errors.push(fe(path, &c.label, e)); row.insert(c.key.clone(), Value::Null); }
                }
            }
            for chk in &s.checks {
                match expr::eval_str(&chk.expr, &|n| lookup_in(&[&row, &header], n)) {
                    Ok(Val::Bool(true)) => {}
                    Ok(_) => errors.push(fe(format!("{}.{}", s.key, i), &s.label, format!("Row {}: {}", i + 1, chk.message))),
                    Err(e) => errors.push(fe(format!("{}.{}", s.key, i), &s.label, e)),
                }
            }
            rows_out.push(Value::Object(row));
        }
        for c in &s.columns {
            columns.insert(format!("{}.{}", s.key, c.key), Value::Array(rows_out.iter().map(|r| r.get(&c.key).cloned().unwrap_or(Value::Null)).collect()));
        }
        for g in &s.group_totals {
            let mut groups: Vec<(String, f64)> = Vec::new();
            for r in &rows_out {
                let k = match r.get(&g.group_by) { Some(Value::String(s)) => s.clone(), Some(Value::Null) | None => continue, Some(o) => o.to_string() };
                let v = r.get(&g.sum).and_then(Value::as_f64).unwrap_or(0.0);
                match groups.iter_mut().find(|(gk, _)| *gk == k) { Some(e) => e.1 += v, None => groups.push((k, v)) }
            }
            groups.sort_by(|a, b| a.0.cmp(&b.0));
            groups_out.insert(g.key.clone(), Value::Array(groups.into_iter().map(|(k, v)| json!({"group": k, "value": expr::clean_float(v)})).collect()));
        }
        sections_out.insert(s.key.clone(), Value::Array(rows_out));
    }
    for t in &def.totals {
        let v = expr::eval_str(t.expr.as_deref().unwrap_or(""), &|n| lookup_in(&[&header, &columns], n)).map(|v| v.to_json());
        match v {
            Ok(v) => { compare(t.key.clone(), &t.label, t.format.as_deref(), in_fields.get(&t.key), &v, &mut mismatches); header.insert(t.key.clone(), v); }
            Err(e) => { errors.push(fe(t.key.clone(), &t.label, e)); header.insert(t.key.clone(), Value::Null); }
        }
    }
    for chk in def.checks.iter().filter(|_| strict) {
        match expr::eval_str(&chk.expr, &|n| lookup_in(&[&header, &columns], n)) {
            Ok(Val::Bool(true)) => {}
            Ok(_) => errors.push(fe("_form".into(), "Form", chk.message.clone())),
            Err(e) => errors.push(fe("_form".into(), "Form", e)),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(Computed { data: json!({"fields": header, "sections": sections_out, "groups": groups_out}), mismatches })
}

/// Display text for a value in the PDF and CSV.
pub fn display(v: &Value, format: Option<&str>) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "Yes".into() } else { "No".into() },
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(0.0);
            match format {
                Some("currency") => {
                    let r = expr::round_to(f.abs(), 2);
                    let whole = r.trunc() as u64;
                    let cents = ((r - r.trunc()) * 100.0).round() as u64;
                    let mut s = whole.to_string();
                    let mut i = s.len() as isize - 3;
                    while i > 0 { s.insert(i as usize, ','); i -= 3; }
                    format!("{}${s}.{cents:02}", if f < 0.0 { "-" } else { "" })
                }
                Some("hours") => format!("{:.2}", expr::round_to(f, 2)),
                Some("integer") => format!("{}", expr::round_to(f, 0)),
                _ => { let c = expr::clean_float(f); if c.fract() == 0.0 && c.abs() < 1e15 { format!("{}", c as i64) } else { format!("{c}") } }
            }
        }
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(|x| display(x, None)).collect::<Vec<_>>().join("; "),
        Value::Object(_) => String::new(),
    }
}

// ── Built-in templates ──────────────────────────────────────────────────────

pub const CONSENT_TEXT: &str = "I agree to sign this document electronically. I confirm that the information above is true and complete to the best of my knowledge, that I am the person signed in, and that my electronic signature has the same effect as my handwritten signature.";

pub fn builtin() -> Vec<(String, Definition)> {
    let timesheet: Definition = serde_json::from_value(json!({
        "kind": "timesheet",
        "name": "Weekly timesheet",
        "description": "Hours worked for one week. Each row is a shift; daily and weekly totals are calculated.",
        "consent_text": CONSENT_TEXT,
        "fields": [
            {"key": "week_start", "label": "Week starting", "type": "date", "required": true, "help": "The first day of the pay week"},
            {"key": "department", "label": "Department", "type": "text", "config": {"max_len": 80}},
            {"key": "notes", "label": "Notes", "type": "long_text", "config": {"max_len": 1000}}
        ],
        "sections": [{
            "key": "entries", "label": "Shifts", "min_rows": 1, "max_rows": 21,
            "columns": [
                {"key": "date", "label": "Date", "type": "date", "required": true, "width": 1.3},
                {"key": "time_in", "label": "In", "type": "time", "required": true, "width": 0.8},
                {"key": "time_out", "label": "Out", "type": "time", "required": true, "width": 0.8},
                {"key": "break_min", "label": "Break (min)", "type": "integer", "config": {"min": 0, "max": 480}, "default": 0, "width": 0.9},
                {"key": "task", "label": "Work order / task", "type": "text", "config": {"max_len": 120}, "width": 2.4},
                {"key": "hours", "label": "Hours", "type": "calc", "expr": "ROUND(MAX(HOURS(time_in, time_out) - break_min / 60, 0), 2)", "format": "hours", "width": 0.8}
            ],
            "checks": [
                {"expr": "DAYS(week_start, date) >= 0 AND DAYS(week_start, date) <= 6", "message": "the date must be within the week"},
                {"expr": "break_min / 60 <= HOURS(time_in, time_out)", "message": "the break is longer than the shift"}
            ],
            "group_totals": [{"key": "daily", "label": "Daily totals", "group_by": "date", "sum": "hours", "format": "hours"}]
        }],
        "totals": [
            {"key": "total_hours", "label": "Total hours", "type": "calc", "expr": "ROUND(SUM(entries.hours), 2)", "format": "hours"},
            {"key": "regular_hours", "label": "Regular hours", "type": "calc", "expr": "MIN(total_hours, 40)", "format": "hours"},
            {"key": "overtime_hours", "label": "Overtime hours (over 40)", "type": "calc", "expr": "MAX(total_hours - 40, 0)", "format": "hours"}
        ],
        "summary": {"period": "week_start", "amount": "total_hours", "amount_format": "hours"}
    }))
    .expect("built-in timesheet template");
    let requisition: Definition = serde_json::from_value(json!({
        "kind": "requisition",
        "name": "Purchase requisition",
        "description": "Items to buy, with a product link per line so the buyer can open the item. Line and grand totals are calculated.",
        "consent_text": CONSENT_TEXT,
        "fields": [
            {"key": "department", "label": "Department", "type": "text", "required": true, "config": {"max_len": 80}},
            {"key": "needed_by", "label": "Needed by", "type": "date"},
            {"key": "vendor", "label": "Preferred vendor", "type": "text", "config": {"max_len": 120}},
            {"key": "account", "label": "Account / work order", "type": "text", "config": {"max_len": 80}},
            {"key": "justification", "label": "Justification", "type": "long_text", "config": {"max_len": 1000}},
            {"key": "tax_rate", "label": "Tax rate (%)", "type": "number", "config": {"min": 0, "max": 30}, "default": 0}
        ],
        "sections": [{
            "key": "items", "label": "Items", "min_rows": 1, "max_rows": 40,
            "columns": [
                {"key": "description", "label": "Item", "type": "text", "required": true, "config": {"max_len": 160}, "width": 2.4},
                {"key": "link", "label": "Product link", "type": "link", "width": 2.0, "help": "https:// link to the product page"},
                {"key": "qty", "label": "Qty", "type": "number", "required": true, "config": {"min": 0, "max": 100000}, "width": 0.6},
                {"key": "unit_price", "label": "Unit price", "type": "number", "required": true, "config": {"min": 0, "max": 1000000}, "format": "currency", "width": 0.9},
                {"key": "line_total", "label": "Line total", "type": "calc", "expr": "ROUND(qty * unit_price, 2)", "format": "currency", "width": 1.0}
            ],
            "checks": [{"expr": "qty > 0", "message": "quantity must be more than 0"}]
        }],
        "totals": [
            {"key": "subtotal", "label": "Subtotal", "type": "calc", "expr": "ROUND(SUM(items.line_total), 2)", "format": "currency"},
            {"key": "tax", "label": "Tax", "type": "calc", "expr": "ROUND(subtotal * tax_rate / 100, 2)", "format": "currency"},
            {"key": "grand_total", "label": "Grand total", "type": "calc", "expr": "subtotal + tax", "format": "currency"}
        ],
        "summary": {"period": "needed_by", "amount": "grand_total", "amount_format": "currency"}
    }))
    .expect("built-in requisition template");
    vec![("timesheet".into(), timesheet), ("requisition".into(), requisition)]
}
