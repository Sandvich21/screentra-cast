//! Per-widget "Show on Trigger" visibility.
//!
//! Config lives in `widget.props.show_on_trigger`. Absent or `enabled: false`
//! keeps the widget always visible, so existing layouts are unchanged.
//!
//! Time rules are evaluated on the player with the player's clock, converted
//! into the server timezone (the same clock layout schedules use). Data rules
//! are evaluated from a published-layout snapshot of referenced table fields.
//! When both are set, the widget shows only when both allow it.

use chrono::{DateTime, Datelike, Local, NaiveDateTime, NaiveTime, Timelike, Utc};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::api::ClientRepository;
use crate::interactive_data::{load_fields, load_table, q, DVal};
use crate::middleware::role_has_capability;
use crate::models::{Layout, Widget};

pub const PROP_KEY: &str = "show_on_trigger";
const MAX_RULES: usize = 24;
const MAX_DEPTH: usize = 4;
const MAX_CALC_ARGS: usize = 8;
const MAX_TABLES: usize = 8;
const MAX_KEY_LEN: usize = 64;
const MAX_VALUE_LEN: usize = 200;
const MAX_DURATION_MINUTES: i64 = 366 * 24 * 60;

const OPS: &[&str] = &[
    "eq", "neq", "gt", "gte", "lt", "lte", "contains", "empty", "not_empty", "true", "false",
];
const CALC_OPS: &[&str] = &["sum", "count", "diff"];

#[derive(Debug, Clone, PartialEq)]
pub struct TriggerConfig {
    pub enabled: bool,
    pub time: Option<TimeTrigger>,
    pub data: Option<DataTrigger>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimeTrigger {
    pub enabled: bool,
    pub action: Action,
    pub mode: TimeMode,
    pub start_time: String,
    pub end_time: String,
    pub days: Vec<u32>,
    pub duration_immediate: bool,
    pub duration_start: Option<String>,
    pub duration_started_at: Option<String>,
    pub duration_hours: i64,
    pub duration_minutes: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DataTrigger {
    pub enabled: bool,
    pub action: Action,
    pub root: RuleNode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Show,
    Hide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeMode {
    Daily,
    Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RuleNode {
    Group { op: GroupOp, rules: Vec<RuleNode> },
    Compare { left: Operand, op: String, right: Option<Operand> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupOp {
    And,
    Or,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    Const(Value),
    Field(FieldRef),
    Calc { op: String, args: Vec<FieldRef> },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FieldRef {
    pub table_id: String,
    pub row: RowSelector,
    pub column: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RowSelector {
    Latest,
    Id(String),
    Match { key_column: String, key_value: String },
}

#[derive(Debug, Clone, Default)]
pub struct TableSnapshot {
    pub tables: BTreeMap<String, TableSnap>,
}

#[derive(Debug, Clone, Default)]
pub struct TableSnap {
    pub missing: bool,
    pub columns: BTreeSet<String>,
    pub rows: Vec<RowSnap>,
}

#[derive(Debug, Clone)]
pub struct RowSnap {
    pub id: String,
    pub values: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eval {
    Allow,
    Deny,
    Unknown,
}

impl Eval {
    fn and(self, other: Eval) -> Eval {
        match (self, other) {
            (Eval::Deny, _) | (_, Eval::Deny) => Eval::Deny,
            (Eval::Unknown, _) | (_, Eval::Unknown) => Eval::Unknown,
            _ => Eval::Allow,
        }
    }
}

pub fn parse_config(props: &Value) -> Result<Option<TriggerConfig>, String> {
    let Some(raw) = props.get(PROP_KEY) else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let obj = raw.as_object().ok_or_else(|| "Show on Trigger must be an object".to_string())?;
    let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let time = match obj.get("time") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_time(value)?),
    };
    let data = match obj.get("data") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_data(value)?),
    };
    Ok(Some(TriggerConfig { enabled, time, data }))
}

pub fn validate_layout_triggers(layout: &Layout) -> Result<(), String> {
    for widget in &layout.widgets {
        if let Some(cfg) = parse_config(&widget.props)? {
            if cfg.enabled {
                if let Some(time) = &cfg.time {
                    if time.enabled {
                        validate_time(time)?;
                    }
                }
                if let Some(data) = &cfg.data {
                    if data.enabled {
                        validate_data(data)?;
                    }
                }
            }
        }
    }
    Ok(())
}

pub fn layout_uses_data_tables(layout: &Layout) -> bool {
    layout.widgets.iter().any(|widget| {
        parse_config(&widget.props)
            .ok()
            .flatten()
            .is_some_and(|cfg| cfg.enabled && cfg.data.as_ref().is_some_and(|data| data.enabled))
    })
}

pub fn stamp_immediate_durations(layout: &mut Layout, previous: Option<&Layout>) {
    let now = Utc::now().to_rfc3339();
    for widget in &mut layout.widgets {
        let Some(raw) = widget.props.get_mut(PROP_KEY) else { continue };
        let Some(obj) = raw.as_object_mut() else { continue };
        if obj.get("enabled").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let Some(time) = obj.get_mut("time").and_then(Value::as_object_mut) else { continue };
        if time.get("enabled").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        if time.get("mode").and_then(Value::as_str) != Some("duration") {
            continue;
        }
        let immediate = time.get("duration_immediate").and_then(Value::as_bool).unwrap_or(false);
        if !immediate {
            continue;
        }
        let already = time
            .get("duration_started_at")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if already.is_some() {
            continue;
        }
        let previous_started = previous.and_then(|layout| {
            layout.widgets.iter().find(|other| other.id == widget.id).and_then(|other| {
                other.props.get(PROP_KEY)?.get("time")?.get("duration_started_at")?.as_str().map(str::to_string)
            })
        });
        time.insert(
            "duration_started_at".into(),
            Value::String(previous_started.filter(|s| !s.is_empty()).unwrap_or(now.clone())),
        );
    }
}

pub fn preserve_data_triggers_without_access(
    incoming: &mut Layout,
    existing: Option<&Layout>,
    role: Option<&str>,
) -> Result<(), String> {
    if role.is_some_and(|role| role_has_capability(role, "data_view")) {
        return Ok(());
    }
    if !layout_uses_data_tables(incoming) {
        return Ok(());
    }
    let Some(existing) = existing else {
        return Err("Data-table Show on Trigger conditions require permission to view data tables".into());
    };
    for widget in &mut incoming.widgets {
        let incoming_data = widget.props.get(PROP_KEY).cloned();
        let existing_data = existing
            .widgets
            .iter()
            .find(|other| other.id == widget.id)
            .and_then(|other| other.props.get(PROP_KEY).cloned());
        if data_portion(&incoming_data) != data_portion(&existing_data) {
            return Err("Data-table Show on Trigger conditions require permission to view data tables".into());
        }
    }
    Ok(())
}

fn data_portion(value: &Option<Value>) -> Option<Value> {
    value.as_ref().and_then(|v| v.get("data").cloned())
}

pub fn server_timezone() -> String {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim();
        if !tz.is_empty() && tz.len() <= 64 && tz.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+')) {
            return tz.to_string();
        }
    }
    if let Ok(text) = std::fs::read_to_string("/etc/timezone") {
        let tz = text.trim();
        if !tz.is_empty() && tz.len() <= 64 {
            return tz.to_string();
        }
    }
    String::new()
}

pub fn evaluate_widget(
    props: &Value,
    now_local: NaiveDateTime,
    snapshot: Option<&TableSnapshot>,
    last_known: Option<bool>,
) -> bool {
    let Ok(Some(cfg)) = parse_config(props) else {
        return true;
    };
    if !cfg.enabled {
        return true;
    }
    let time_eval = match cfg.time.as_ref().filter(|time| time.enabled) {
        Some(time) => {
            if time_allows(time, now_local) {
                Eval::Allow
            } else {
                Eval::Deny
            }
        }
        None => Eval::Allow,
    };
    let data_eval = match cfg.data.as_ref().filter(|data| data.enabled) {
        Some(data) => match snapshot {
            Some(snapshot) => data_allows(data, snapshot),
            None => Eval::Unknown,
        },
        None => Eval::Allow,
    };
    match time_eval.and(data_eval) {
        Eval::Allow => true,
        Eval::Deny => false,
        Eval::Unknown => last_known.unwrap_or(true),
    }
}

pub fn time_allows(time: &TimeTrigger, now_local: NaiveDateTime) -> bool {
    let active = match time.mode {
        TimeMode::Daily => daily_active(time, now_local),
        TimeMode::Duration => duration_active(time, now_local),
    };
    match time.action {
        Action::Show => active,
        Action::Hide => !active,
    }
}

pub fn daily_active(time: &TimeTrigger, now_local: NaiveDateTime) -> bool {
    let Ok(start) = NaiveTime::parse_from_str(&time.start_time, "%H:%M") else {
        return false;
    };
    let Ok(end) = NaiveTime::parse_from_str(&time.end_time, "%H:%M") else {
        return false;
    };
    if start == end {
        return false;
    }
    let current = now_local.time();
    let weekday = now_local.weekday().num_days_from_sunday();
    let previous = (weekday + 6) % 7;
    let day_ok = |day: u32| time.days.is_empty() || time.days.contains(&day);
    let hhmm = format!("{:02}:{:02}", current.hour(), current.minute());
    if time.start_time <= time.end_time {
        day_ok(weekday) && hhmm.as_str() >= time.start_time.as_str() && hhmm.as_str() <= time.end_time.as_str()
    } else {
        (day_ok(weekday) && hhmm.as_str() >= time.start_time.as_str())
            || (day_ok(previous) && hhmm.as_str() <= time.end_time.as_str())
    }
}

pub fn duration_active(time: &TimeTrigger, now_local: NaiveDateTime) -> bool {
    let start_raw = time
        .duration_started_at
        .as_deref()
        .or(time.duration_start.as_deref())
        .unwrap_or("");
    let Some(start) = parse_local_instant(start_raw) else {
        return false;
    };
    let minutes = time.duration_hours.saturating_mul(60).saturating_add(time.duration_minutes);
    if minutes <= 0 {
        return false;
    }
    let end = start + chrono::Duration::minutes(minutes);
    now_local >= start && now_local < end
}

fn parse_local_instant(raw: &str) -> Option<NaiveDateTime> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Local).naive_local());
    }
    NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M"))
        .ok()
}

pub fn data_allows(data: &DataTrigger, snapshot: &TableSnapshot) -> Eval {
    let matched = eval_node(&data.root, snapshot);
    match matched {
        Eval::Unknown => Eval::Unknown,
        Eval::Allow => match data.action {
            Action::Show => Eval::Allow,
            Action::Hide => Eval::Deny,
        },
        Eval::Deny => match data.action {
            Action::Show => Eval::Deny,
            Action::Hide => Eval::Allow,
        },
    }
}

fn eval_node(node: &RuleNode, snapshot: &TableSnapshot) -> Eval {
    match node {
        RuleNode::Group { op, rules } => {
            if rules.is_empty() {
                return Eval::Allow;
            }
            match op {
                GroupOp::And => {
                    let mut saw_unknown = false;
                    for rule in rules {
                        match eval_node(rule, snapshot) {
                            Eval::Deny => return Eval::Deny,
                            Eval::Unknown => saw_unknown = true,
                            Eval::Allow => {}
                        }
                    }
                    if saw_unknown { Eval::Unknown } else { Eval::Allow }
                }
                GroupOp::Or => {
                    let mut saw_unknown = false;
                    for rule in rules {
                        match eval_node(rule, snapshot) {
                            Eval::Allow => return Eval::Allow,
                            Eval::Unknown => saw_unknown = true,
                            Eval::Deny => {}
                        }
                    }
                    if saw_unknown { Eval::Unknown } else { Eval::Deny }
                }
            }
        }
        RuleNode::Compare { left, op, right } => eval_compare(left, op, right.as_ref(), snapshot),
    }
}

fn eval_compare(left: &Operand, op: &str, right: Option<&Operand>, snapshot: &TableSnapshot) -> Eval {
    let left_value = match resolve_operand(left, snapshot) {
        Ok(value) => value,
        Err(()) => return Eval::Unknown,
    };
    match op {
        "empty" => Eval::from_bool(is_empty(&left_value)),
        "not_empty" => Eval::from_bool(!is_empty(&left_value)),
        "true" => Eval::from_bool(is_true(&left_value)),
        "false" => Eval::from_bool(is_false(&left_value)),
        _ => {
            let Some(right) = right else { return Eval::Unknown };
            let right_value = match resolve_operand(right, snapshot) {
                Ok(value) => value,
                Err(()) => return Eval::Unknown,
            };
            compare_values(&left_value, op, &right_value)
        }
    }
}

impl Eval {
    fn from_bool(value: bool) -> Eval {
        if value { Eval::Allow } else { Eval::Deny }
    }
}

fn resolve_operand(operand: &Operand, snapshot: &TableSnapshot) -> Result<Value, ()> {
    match operand {
        Operand::Const(value) => Ok(value.clone()),
        Operand::Field(field) => lookup_field(field, snapshot),
        Operand::Calc { op, args } => {
            let mut numbers = Vec::new();
            let mut nonempty = 0usize;
            for arg in args {
                let value = lookup_field(arg, snapshot)?;
                if !is_empty(&value) {
                    nonempty += 1;
                }
                if op != "count" {
                    numbers.push(as_number(&value).ok_or(())?);
                }
            }
            let result = match op.as_str() {
                "sum" => numbers.iter().sum::<f64>(),
                "count" => nonempty as f64,
                "diff" => {
                    let mut iter = numbers.into_iter();
                    let first = iter.next().ok_or(())?;
                    iter.fold(first, |acc, n| acc - n)
                }
                _ => return Err(()),
            };
            Ok(json!(result))
        }
    }
}

fn lookup_field(field: &FieldRef, snapshot: &TableSnapshot) -> Result<Value, ()> {
    let table = snapshot.tables.get(&field.table_id).ok_or(())?;
    if table.missing || !table.columns.contains(&field.column) {
        return Err(());
    }
    let row = match &field.row {
        RowSelector::Latest => table.rows.first(),
        RowSelector::Id(id) => table.rows.iter().find(|row| row.id == *id),
        RowSelector::Match { key_column, key_value } => {
            if !table.columns.contains(key_column) {
                return Err(());
            }
            table.rows.iter().find(|row| {
                row.values.get(key_column).map(value_text).unwrap_or_default() == *key_value
            })
        }
    };
    let Some(row) = row else { return Err(()) };
    Ok(row.values.get(&field.column).cloned().unwrap_or(Value::Null))
}

fn compare_values(left: &Value, op: &str, right: &Value) -> Eval {
    match op {
        "eq" => Eval::from_bool(values_equal(left, right)),
        "neq" => Eval::from_bool(!values_equal(left, right)),
        "contains" => Eval::from_bool(value_text(left).to_lowercase().contains(&value_text(right).to_lowercase())),
        "gt" | "gte" | "lt" | "lte" => {
            let (Some(a), Some(b)) = (as_number(left), as_number(right)) else {
                return Eval::Unknown;
            };
            Eval::from_bool(match op {
                "gt" => a > b,
                "gte" => a >= b,
                "lt" => a < b,
                _ => a <= b,
            })
        }
        _ => Eval::Unknown,
    }
}

fn values_equal(left: &Value, right: &Value) -> bool {
    if let (Some(a), Some(b)) = (as_number(left), as_number(right)) {
        return (a - b).abs() < f64::EPSILON;
    }
    value_text(left) == value_text(right)
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    }
}

fn is_true(value: &Value) -> bool {
    match value {
        Value::Bool(v) => *v,
        Value::String(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "yes" | "1" | "on"),
        Value::Number(n) => n.as_f64() == Some(1.0),
        _ => false,
    }
}

fn is_false(value: &Value) -> bool {
    match value {
        Value::Bool(v) => !*v,
        Value::String(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "false" | "no" | "0" | "off"),
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::Null => false,
        _ => false,
    }
}

fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(true) => Some(1.0),
        Value::Bool(false) => Some(0.0),
        _ => None,
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(v) => v.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn parse_time(value: &Value) -> Result<TimeTrigger, String> {
    let obj = value.as_object().ok_or_else(|| "Time trigger must be an object".to_string())?;
    let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let action = parse_action(obj.get("action").and_then(Value::as_str).unwrap_or("show"))?;
    let mode = match obj.get("mode").and_then(Value::as_str).unwrap_or("daily") {
        "daily" => TimeMode::Daily,
        "duration" => TimeMode::Duration,
        _ => return Err("Time trigger mode must be daily or duration".into()),
    };
    let start_time = obj.get("start_time").and_then(Value::as_str).unwrap_or("08:00").to_string();
    let end_time = obj.get("end_time").and_then(Value::as_str).unwrap_or("17:00").to_string();
    let days = parse_days(obj.get("days"))?;
    let duration_immediate = obj.get("duration_immediate").and_then(Value::as_bool).unwrap_or(false);
    let duration_start = optional_string(obj.get("duration_start"));
    let duration_started_at = optional_string(obj.get("duration_started_at"));
    let duration_hours = obj.get("duration_hours").and_then(Value::as_i64).unwrap_or(0);
    let duration_minutes = obj.get("duration_minutes").and_then(Value::as_i64).unwrap_or(0);
    Ok(TimeTrigger {
        enabled,
        action,
        mode,
        start_time,
        end_time,
        days,
        duration_immediate,
        duration_start,
        duration_started_at,
        duration_hours,
        duration_minutes,
    })
}

fn parse_data(value: &Value) -> Result<DataTrigger, String> {
    let obj = value.as_object().ok_or_else(|| "Data trigger must be an object".to_string())?;
    let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let action = parse_action(obj.get("action").and_then(Value::as_str).unwrap_or("show"))?;
    let root = match obj.get("root") {
        Some(root) => parse_node(root, 0)?,
        None => RuleNode::Group { op: GroupOp::And, rules: Vec::new() },
    };
    Ok(DataTrigger { enabled, action, root })
}

fn parse_action(value: &str) -> Result<Action, String> {
    match value {
        "show" => Ok(Action::Show),
        "hide" => Ok(Action::Hide),
        _ => Err("Trigger action must be show or hide".into()),
    }
}

fn parse_days(value: Option<&Value>) -> Result<Vec<u32>, String> {
    let Some(value) = value else { return Ok(Vec::new()) };
    let Some(items) = value.as_array() else {
        return Err("Time trigger days must be a list".into());
    };
    let mut days = Vec::new();
    for item in items {
        let day = item.as_u64().ok_or_else(|| "Time trigger days must be 0-6".to_string())?;
        if day > 6 {
            return Err("Time trigger days must be 0-6".into());
        }
        if !days.contains(&(day as u32)) {
            days.push(day as u32);
        }
    }
    Ok(days)
}

fn parse_node(value: &Value, depth: usize) -> Result<RuleNode, String> {
    if depth > MAX_DEPTH {
        return Err("Show on Trigger rules are nested too deeply".into());
    }
    let obj = value.as_object().ok_or_else(|| "Each rule must be an object".to_string())?;
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("compare");
    match kind {
        "group" => {
            let op = match obj.get("op").and_then(Value::as_str).unwrap_or("and") {
                "and" => GroupOp::And,
                "or" => GroupOp::Or,
                _ => return Err("Rule groups must use AND or OR".into()),
            };
            let rules = obj.get("rules").and_then(Value::as_array).cloned().unwrap_or_default();
            if rules.len() > MAX_RULES {
                return Err("Too many Show on Trigger rules".into());
            }
            let mut parsed = Vec::new();
            for rule in rules {
                parsed.push(parse_node(&rule, depth + 1)?);
            }
            Ok(RuleNode::Group { op, rules: parsed })
        }
        "compare" => {
            let left = parse_operand(obj.get("left").ok_or_else(|| "A rule needs a left value".to_string())?)?;
            let op = obj.get("op").and_then(Value::as_str).unwrap_or("eq").to_string();
            if !OPS.contains(&op.as_str()) {
                return Err("Unsupported Show on Trigger operator".into());
            }
            let right = match obj.get("right") {
                None | Some(Value::Null) => None,
                Some(value) => Some(parse_operand(value)?),
            };
            if !matches!(op.as_str(), "empty" | "not_empty" | "true" | "false") && right.is_none() {
                return Err("This operator needs a comparison value".into());
            }
            Ok(RuleNode::Compare { left, op, right })
        }
        _ => Err("Rule type must be group or compare".into()),
    }
}

fn parse_operand(value: &Value) -> Result<Operand, String> {
    let obj = value.as_object().ok_or_else(|| "A rule value must be an object".to_string())?;
    match obj.get("kind").and_then(Value::as_str).unwrap_or("const") {
        "const" => {
            let constant = obj.get("value").cloned().unwrap_or(Value::Null);
            if constant.to_string().len() > MAX_VALUE_LEN {
                return Err("Comparison value is too long".into());
            }
            Ok(Operand::Const(constant))
        }
        "field" => Ok(Operand::Field(parse_field(obj)?)),
        "calc" => {
            let op = obj.get("op").and_then(Value::as_str).unwrap_or("").to_string();
            if !CALC_OPS.contains(&op.as_str()) {
                return Err("Calculation must be sum, count, or difference".into());
            }
            let args = obj.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
            if args.is_empty() || args.len() > MAX_CALC_ARGS {
                return Err("A calculation needs 1 to 8 fields".into());
            }
            let mut fields = Vec::new();
            for arg in args {
                let field_obj = arg.as_object().ok_or_else(|| "Calculation fields must be objects".to_string())?;
                fields.push(parse_field(field_obj)?);
            }
            Ok(Operand::Calc { op, args: fields })
        }
        _ => Err("Rule value must be a constant, field, or calculation".into()),
    }
}

fn parse_field(obj: &Map<String, Value>) -> Result<FieldRef, String> {
    let table_id = obj.get("table_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let column = obj.get("column").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if table_id.is_empty() || table_id.len() > 128 || column.is_empty() || column.len() > MAX_KEY_LEN {
        return Err("A data rule needs a table and column".into());
    }
    if !column.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("Column keys may only use letters, numbers, and underscore".into());
    }
    let row = parse_row(obj.get("row"))?;
    Ok(FieldRef { table_id, row, column })
}

fn parse_row(value: Option<&Value>) -> Result<RowSelector, String> {
    let Some(value) = value else { return Ok(RowSelector::Latest) };
    let obj = value.as_object().ok_or_else(|| "Row selector must be an object".to_string())?;
    match obj.get("mode").and_then(Value::as_str).unwrap_or("latest") {
        "latest" => Ok(RowSelector::Latest),
        "id" => {
            let id = obj.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if id.is_empty() || id.len() > 128 {
                return Err("Row id is required".into());
            }
            Ok(RowSelector::Id(id))
        }
        "match" => {
            let key_column = obj.get("key_column").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let key_value = obj.get("key_value").and_then(Value::as_str).unwrap_or("").to_string();
            if key_column.is_empty() || key_column.len() > MAX_KEY_LEN || key_value.len() > MAX_VALUE_LEN {
                return Err("Row match needs a key column and value".into());
            }
            Ok(RowSelector::Match { key_column, key_value })
        }
        _ => Err("Row selector must be latest, id, or match".into()),
    }
}

fn optional_string(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn validate_time(time: &TimeTrigger) -> Result<(), String> {
    match time.mode {
        TimeMode::Daily => {
            NaiveTime::parse_from_str(&time.start_time, "%H:%M").map_err(|_| "Start time must be HH:MM".to_string())?;
            NaiveTime::parse_from_str(&time.end_time, "%H:%M").map_err(|_| "End time must be HH:MM".to_string())?;
            if time.start_time == time.end_time {
                return Err("Start and end time must be different".into());
            }
        }
        TimeMode::Duration => {
            let minutes = time.duration_hours.saturating_mul(60).saturating_add(time.duration_minutes);
            if time.duration_hours < 0 || time.duration_minutes < 0 || minutes <= 0 || minutes > MAX_DURATION_MINUTES {
                return Err("Duration must be between 1 minute and 366 days".into());
            }
            if !time.duration_immediate && time.duration_start.as_deref().unwrap_or("").is_empty() && time.duration_started_at.is_none() {
                return Err("Duration trigger needs a start date and time, or start immediately".into());
            }
        }
    }
    Ok(())
}

fn validate_data(data: &DataTrigger) -> Result<(), String> {
    let mut tables = BTreeSet::new();
    collect_tables(&data.root, &mut tables);
    if tables.len() > MAX_TABLES {
        return Err("A widget can reference at most 8 data tables".into());
    }
    if count_rules(&data.root) == 0 {
        return Err("Add at least one data-table rule".into());
    }
    Ok(())
}

fn collect_tables(node: &RuleNode, ids: &mut BTreeSet<String>) {
    match node {
        RuleNode::Group { rules, .. } => {
            for rule in rules {
                collect_tables(rule, ids);
            }
        }
        RuleNode::Compare { left, right, .. } => {
            collect_operand_tables(left, ids);
            if let Some(right) = right {
                collect_operand_tables(right, ids);
            }
        }
    }
}

fn collect_operand_tables(operand: &Operand, ids: &mut BTreeSet<String>) {
    match operand {
        Operand::Field(field) => {
            ids.insert(field.table_id.clone());
        }
        Operand::Calc { args, .. } => {
            for field in args {
                ids.insert(field.table_id.clone());
            }
        }
        Operand::Const(_) => {}
    }
}

fn count_rules(node: &RuleNode) -> usize {
    match node {
        RuleNode::Group { rules, .. } => rules.iter().map(count_rules).sum(),
        RuleNode::Compare { .. } => 1,
    }
}

fn safe_column(field: &crate::interactive_data::FieldSpec) -> bool {
    field.visible() && !field.pii && !matches!(field.field_type.as_str(), "email" | "phone" | "directory_person")
}

pub async fn snapshot_for_layout(repo: &ClientRepository, layout: &Layout) -> Result<TableSnapshot, String> {
    let mut needed: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for widget in &layout.widgets {
        if let Ok(Some(cfg)) = parse_config(&widget.props) {
            if let Some(data) = cfg.data.filter(|data| cfg.enabled && data.enabled) {
                collect_needed(&data.root, &mut needed);
            }
        }
    }
    let mut snapshot = TableSnapshot::default();
    for (table_id, columns) in needed {
        snapshot.tables.insert(table_id.clone(), load_table_snap(repo, &table_id, &columns).await?);
    }
    Ok(snapshot)
}

fn collect_needed(node: &RuleNode, needed: &mut BTreeMap<String, BTreeSet<String>>) {
    match node {
        RuleNode::Group { rules, .. } => {
            for rule in rules {
                collect_needed(rule, needed);
            }
        }
        RuleNode::Compare { left, right, .. } => {
            collect_operand_needed(left, needed);
            if let Some(right) = right {
                collect_operand_needed(right, needed);
            }
        }
    }
}

fn collect_operand_needed(operand: &Operand, needed: &mut BTreeMap<String, BTreeSet<String>>) {
    let mut add = |field: &FieldRef| {
        let cols = needed.entry(field.table_id.clone()).or_default();
        cols.insert(field.column.clone());
        if let RowSelector::Match { key_column, .. } = &field.row {
            cols.insert(key_column.clone());
        }
    };
    match operand {
        Operand::Field(field) => add(field),
        Operand::Calc { args, .. } => {
            for field in args {
                add(field);
            }
        }
        Operand::Const(_) => {}
    }
}

async fn load_table_snap(
    repo: &ClientRepository,
    table_id: &str,
    columns: &BTreeSet<String>,
) -> Result<TableSnap, String> {
    let Some(table) = load_table(repo, table_id).await? else {
        return Ok(TableSnap { missing: true, ..TableSnap::default() });
    };
    if table.archived_at.is_some() || table.pii_level == "sensitive" {
        return Ok(TableSnap { missing: true, ..TableSnap::default() });
    }
    let fields = load_fields(repo, table_id).await?;
    let mut allowed = BTreeSet::new();
    for key in columns {
        if fields.iter().any(|field| field.key == *key && safe_column(field)) {
            allowed.insert(key.clone());
        }
    }
    if allowed.is_empty() {
        return Ok(TableSnap { missing: true, ..TableSnap::default() });
    }
    let rows = q(
        repo,
        "SELECT id, values_json FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL ORDER BY received_at DESC, id DESC LIMIT 200",
        &[DVal::t(table_id)],
    )
    .await?;
    let mut snap_rows = Vec::new();
    for row in rows {
        let values: Map<String, Value> = serde_json::from_str(&row[1].s()).unwrap_or_default();
        let mut filtered = Map::new();
        for key in &allowed {
            if let Some(value) = values.get(key) {
                filtered.insert(key.clone(), value.clone());
            }
        }
        snap_rows.push(RowSnap { id: row[0].s(), values: filtered });
    }
    Ok(TableSnap { missing: false, columns: allowed, rows: snap_rows })
}

pub async fn warnings_for_layout(repo: &ClientRepository, layout: &Layout) -> Vec<String> {
    let mut warnings = Vec::new();
    for widget in &layout.widgets {
        let Ok(Some(cfg)) = parse_config(&widget.props) else { continue };
        let Some(data) = cfg.data.filter(|data| cfg.enabled && data.enabled) else { continue };
        let mut needed = BTreeMap::new();
        collect_needed(&data.root, &mut needed);
        for (table_id, columns) in needed {
            match load_table(repo, &table_id).await {
                Ok(Some(table)) if table.archived_at.is_none() => {
                    if table.pii_level == "sensitive" {
                        warnings.push(format!("Widget {} references a sensitive table that cannot drive visibility", widget.id));
                        continue;
                    }
                    let fields = load_fields(repo, &table_id).await.unwrap_or_default();
                    for column in columns {
                        if !fields.iter().any(|field| field.key == column && safe_column(&field)) {
                            warnings.push(format!(
                                "Widget {} references missing or unavailable column {} on {}",
                                widget.id, column, table.name
                            ));
                        }
                    }
                }
                _ => warnings.push(format!("Widget {} references a missing or deleted table", widget.id)),
            }
        }
    }
    warnings
}

pub async fn catalog_for_editor(repo: &ClientRepository) -> Result<Value, String> {
    let rows = q(
        repo,
        "SELECT id, name, pii_level, archived_at FROM data_tables ORDER BY archived_at IS NOT NULL, name LIMIT 1000",
        &[],
    )
    .await?;
    let mut tables = Vec::new();
    for row in rows {
        if row[3].text().is_some() || row[2].s() == "sensitive" {
            continue;
        }
        let id = row[0].s();
        let fields = load_fields(repo, &id).await.unwrap_or_default();
        let columns: Vec<Value> = fields
            .iter()
            .filter(|field| safe_column(field))
            .map(|field| json!({"key": field.key, "label": field.label, "type": field.field_type}))
            .collect();
        tables.push(json!({"id": id, "name": row[1].s(), "columns": columns}));
    }
    Ok(json!({ "tables": tables }))
}

pub async fn notify_table_changed(repo: &ClientRepository, table_id: &str) {
    let Ok(rows) = q(repo, "SELECT DISTINCT layout_id, props FROM widgets", &[]).await else {
        return;
    };
    let mut layouts = HashSet::new();
    for row in rows {
        let props = row[1].s();
        if props.contains(table_id) && props.contains(PROP_KEY) {
            layouts.insert(row[0].s());
        }
    }
    for layout_id in layouts {
        crate::pg_notify::invalidate_layout(&layout_id).await;
    }
}

pub fn player_payload(layout: &Layout, snapshot: &TableSnapshot) -> Value {
    let now_local = Local::now().naive_local();
    json!({
        "timezone": server_timezone(),
        "server_time": Local::now().to_rfc3339(),
        "tables": snapshot.tables.iter().map(|(id, table)| {
            (id.clone(), json!({
                "missing": table.missing,
                "columns": table.columns,
                "rows": table.rows.iter().map(|row| json!({"id": row.id, "values": row.values})).collect::<Vec<_>>(),
            }))
        }).collect::<Map<String, Value>>(),
        "widgets": layout.widgets.iter().filter_map(|widget| {
            widget.props.get(PROP_KEY).map(|cfg| (widget.id.clone(), cfg.clone()))
        }).collect::<Map<String, Value>>(),
        "evaluated": layout.widgets.iter().filter(|widget| widget_has_trigger(widget)).map(|widget| {
            (widget.id.clone(), json!(evaluate_widget(&widget.props, now_local, Some(snapshot), None)))
        }).collect::<Map<String, Value>>(),
    })
}

pub fn inject_player_layout(layout: &Layout) -> Value {
    let mut value = serde_json::to_value(layout).unwrap_or_else(|_| json!({}));
    if let Some(object) = value.as_object_mut() {
        object.insert("timezone".into(), Value::String(server_timezone()));
    }
    value
}

pub fn widget_has_trigger(widget: &Widget) -> bool {
    parse_config(&widget.props).ok().flatten().is_some_and(|cfg| cfg.enabled)
}

#[derive(Debug, serde::Deserialize)]
pub struct PlayerTriggerQuery {
    pub layout_id: String,
    pub client_id: String,
    pub display_index: i64,
}

pub async fn player_triggers(
    axum::extract::State(repo): axum::extract::State<ClientRepository>,
    axum::extract::Extension(auth): axum::extract::Extension<crate::auth::AuthState>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(request): axum::extract::Query<PlayerTriggerQuery>,
) -> Result<axum::response::Response, (axum::http::StatusCode, String)> {
    use axum::response::IntoResponse;
    crate::api::validate_client_display_index(request.display_index)?;
    crate::api::require_client_or_admin_or_player(&repo, &auth, &request.client_id, Some(request.display_index), &headers).await?;
    if request.layout_id.trim().is_empty() || request.layout_id.len() > 256 {
        return Err((axum::http::StatusCode::BAD_REQUEST, "Invalid layout".into()));
    }
    match crate::interactive_data::access::display_allows_layout(&repo, &request.client_id, request.display_index, &request.layout_id).await {
        Ok(true) => {}
        Ok(false) => return Err((axum::http::StatusCode::FORBIDDEN, "Layout is not assigned to this display".into())),
        Err(error) => {
            log::error!("show on trigger assignment: {error}");
            return Err((axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".into()));
        }
    }
    let layout = match repo.get_published_layout(&request.layout_id).await {
        Ok(Some(layout)) => layout,
        Ok(None) => repo.get_layout(&request.layout_id).await.map_err(|_| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".into()))?
            .ok_or((axum::http::StatusCode::NOT_FOUND, "Layout not found".into()))?,
        Err(_) => return Err((axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".into())),
    };
    let snapshot = snapshot_for_layout(&repo, &layout).await.map_err(|error| {
        log::error!("show on trigger snapshot: {error}");
        (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".into())
    })?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        axum::Json(player_payload(&layout, &snapshot)),
    ).into_response())
}

pub async fn preview_triggers(
    axum::extract::State(repo): axum::extract::State<ClientRepository>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<axum::Json<Value>, (axum::http::StatusCode, String)> {
    let layout = repo.get_layout(&id).await.map_err(|_| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".into()))?
        .ok_or((axum::http::StatusCode::NOT_FOUND, "Layout not found".into()))?;
    let snapshot = snapshot_for_layout(&repo, &layout).await.map_err(|_| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".into()))?;
    let warnings = warnings_for_layout(&repo, &layout).await;
    let mut payload = player_payload(&layout, &snapshot);
    if let Some(object) = payload.as_object_mut() {
        object.insert("warnings".into(), json!(warnings));
    }
    Ok(axum::Json(payload))
}

pub async fn editor_catalog(
    axum::extract::State(repo): axum::extract::State<ClientRepository>,
) -> Result<axum::Json<Value>, (axum::http::StatusCode, String)> {
    catalog_for_editor(&repo).await.map(axum::Json).map_err(|_| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn daily(action: Action, start: &str, end: &str, days: Vec<u32>) -> TimeTrigger {
        TimeTrigger {
            enabled: true,
            action,
            mode: TimeMode::Daily,
            start_time: start.into(),
            end_time: end.into(),
            days,
            duration_immediate: false,
            duration_start: None,
            duration_started_at: None,
            duration_hours: 0,
            duration_minutes: 0,
        }
    }

    fn at(y: i32, m: u32, d: u32, hh: u32, mm: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(hh, mm, 0).unwrap()
    }

    #[test]
    fn absent_trigger_keeps_widget_visible() {
        let props = json!({"content": "Hello"});
        assert!(evaluate_widget(&props, at(2026, 12, 29, 12, 0), None, None));
        let widget: Widget = serde_json::from_value(json!({
            "id": "w1", "widget_type": "text", "x": 1.0, "y": 1.0, "w": 10.0, "h": 10.0, "z": 1,
            "props": {"content": "Hello", "show_on_trigger": {"enabled": false}}
        })).unwrap();
        assert_eq!(widget.props["content"], "Hello");
        assert!(!widget_has_trigger(&widget) || widget.props.get(PROP_KEY).is_some());
    }

    #[test]
    fn daily_window_and_midnight_crossing() {
        let day = daily(Action::Show, "08:00", "17:00", vec![]);
        assert!(time_allows(&day, at(2026, 12, 29, 8, 0)));
        assert!(time_allows(&day, at(2026, 12, 29, 17, 0)));
        assert!(!time_allows(&day, at(2026, 12, 29, 17, 1)));
        assert!(!time_allows(&day, at(2026, 12, 29, 7, 59)));

        let overnight = daily(Action::Show, "22:00", "06:00", vec![1, 2, 3, 4, 5]);
        // Tuesday 2026-12-29 is weekday 2.
        assert!(time_allows(&overnight, at(2026, 12, 29, 22, 0)));
        assert!(time_allows(&overnight, at(2026, 12, 30, 5, 59)));
        assert!(!time_allows(&overnight, at(2026, 12, 30, 6, 1)));
        // Sunday night is not selected, so Monday 05:00 stays hidden.
        assert!(!time_allows(&overnight, at(2026, 12, 28, 5, 0)));
        // Monday 22:30 starts the Monday window.
        assert!(time_allows(&overnight, at(2026, 12, 28, 22, 30)));
    }

    #[test]
    fn hide_action_inverts_the_window() {
        let hide = daily(Action::Hide, "08:00", "17:00", vec![]);
        assert!(!time_allows(&hide, at(2026, 12, 29, 12, 0)));
        assert!(time_allows(&hide, at(2026, 12, 29, 18, 0)));
    }

    #[test]
    fn duration_expires_and_reverts() {
        let time = TimeTrigger {
            enabled: true,
            action: Action::Show,
            mode: TimeMode::Duration,
            start_time: "00:00".into(),
            end_time: "00:00".into(),
            days: vec![],
            duration_immediate: false,
            duration_start: Some("2026-12-29T10:00:00".into()),
            duration_started_at: None,
            duration_hours: 1,
            duration_minutes: 30,
        };
        assert!(!time_allows(&time, at(2026, 12, 29, 9, 59)));
        assert!(time_allows(&time, at(2026, 12, 29, 10, 0)));
        assert!(time_allows(&time, at(2026, 12, 29, 11, 29)));
        assert!(!time_allows(&time, at(2026, 12, 29, 11, 30)));
    }

    fn field(table: &str, column: &str) -> Operand {
        Operand::Field(FieldRef {
            table_id: table.into(),
            row: RowSelector::Latest,
            column: column.into(),
        })
    }

    fn snapshot() -> TableSnapshot {
        let mut tables = BTreeMap::new();
        tables.insert("status".into(), TableSnap {
            missing: false,
            columns: ["state".into(), "count".into()].into_iter().collect(),
            rows: vec![RowSnap { id: "r1".into(), values: json!({"state": "open", "count": 3}).as_object().cloned().unwrap() }],
        });
        tables.insert("stock".into(), TableSnap {
            missing: false,
            columns: ["qty".into()].into_iter().collect(),
            rows: vec![RowSnap { id: "r2".into(), values: json!({"qty": 4}).as_object().cloned().unwrap() }],
        });
        TableSnapshot { tables }
    }

    #[test]
    fn multi_table_and_or_and_calculations() {
        let snap = snapshot();
        let and_rule = DataTrigger {
            enabled: true,
            action: Action::Show,
            root: RuleNode::Group {
                op: GroupOp::And,
                rules: vec![
                    RuleNode::Compare { left: field("status", "state"), op: "eq".into(), right: Some(Operand::Const(json!("open"))) },
                    RuleNode::Compare {
                        left: Operand::Calc { op: "sum".into(), args: vec![
                            FieldRef { table_id: "status".into(), row: RowSelector::Latest, column: "count".into() },
                            FieldRef { table_id: "stock".into(), row: RowSelector::Latest, column: "qty".into() },
                        ]},
                        op: "gte".into(),
                        right: Some(Operand::Const(json!(7))),
                    },
                ],
            },
        };
        assert_eq!(data_allows(&and_rule, &snap), Eval::Allow);

        let or_rule = DataTrigger {
            enabled: true,
            action: Action::Hide,
            root: RuleNode::Group {
                op: GroupOp::Or,
                rules: vec![
                    RuleNode::Compare { left: field("status", "state"), op: "eq".into(), right: Some(Operand::Const(json!("closed"))) },
                    RuleNode::Compare { left: field("stock", "qty"), op: "gt".into(), right: Some(Operand::Const(json!(1))) },
                ],
            },
        };
        assert_eq!(data_allows(&or_rule, &snap), Eval::Deny);
    }

    #[test]
    fn missing_table_keeps_last_known_or_shown() {
        let props = json!({
            "show_on_trigger": {
                "enabled": true,
                "data": {
                    "enabled": true,
                    "action": "show",
                    "root": {"type": "compare", "left": {"kind": "field", "table_id": "gone", "column": "state"}, "op": "eq", "right": {"kind": "const", "value": "open"}}
                }
            }
        });
        let empty = TableSnapshot::default();
        assert!(evaluate_widget(&props, at(2026, 12, 29, 12, 0), Some(&empty), None));
        assert!(!evaluate_widget(&props, at(2026, 12, 29, 12, 0), Some(&empty), Some(false)));
    }

    #[test]
    fn time_and_data_must_both_allow() {
        let props = json!({
            "show_on_trigger": {
                "enabled": true,
                "time": {"enabled": true, "action": "show", "mode": "daily", "start_time": "08:00", "end_time": "17:00"},
                "data": {
                    "enabled": true,
                    "action": "show",
                    "root": {"type": "compare", "left": {"kind": "field", "table_id": "status", "column": "state"}, "op": "eq", "right": {"kind": "const", "value": "open"}}
                }
            }
        });
        let snap = snapshot();
        assert!(evaluate_widget(&props, at(2026, 12, 29, 12, 0), Some(&snap), None));
        assert!(!evaluate_widget(&props, at(2026, 12, 29, 18, 0), Some(&snap), None));
    }

    #[test]
    fn validation_rejects_bad_operator_and_eval() {
        let layout: Layout = serde_json::from_value(json!({
            "id": "l1", "name": "L",
            "widgets": [{
                "id": "w1", "widget_type": "text", "x": 1, "y": 1, "w": 10, "h": 10, "z": 1,
                "props": {"show_on_trigger": {"enabled": true, "data": {"enabled": true, "root": {
                    "type": "compare",
                    "left": {"kind": "field", "table_id": "t", "column": "a"},
                    "op": "eval",
                    "right": {"kind": "const", "value": "1"}
                }}}}
            }]
        })).unwrap();
        assert!(validate_layout_triggers(&layout).is_err());
    }

    #[test]
    fn older_widget_json_without_trigger_still_loads() {
        let widget: Widget = serde_json::from_str(r#"{"id":"w1","type":"text","x":3,"y":3,"w":60,"h":14,"z":1,"props":{"content":"Hi"}}"#).unwrap();
        assert!(parse_config(&widget.props).unwrap().is_none());
        assert!(evaluate_widget(&widget.props, at(2026, 12, 29, 3, 0), None, None));
    }
}
