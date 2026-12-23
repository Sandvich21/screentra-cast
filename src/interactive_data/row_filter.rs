//! Shared row-filter matching for table-backed widgets.
//!
//! Dropdowns, directory search, and Data-table display all use this predicate so
//! equals / contains / filled / empty, boolean Yes/No, blank cells, and invert stay
//! identical. Values are always bound parameters; keys are validated by callers.

use serde::Deserialize;

/// How a stored cell is compared with the filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterOp {
    #[default]
    Equals,
    Contains,
    Filled,
    Empty,
}

impl FilterOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Equals => "equals",
            Self::Contains => "contains",
            Self::Filled => "filled",
            Self::Empty => "empty",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "contains" => Self::Contains,
            "filled" => Self::Filled,
            "empty" | "none" | "blank" => Self::Empty,
            _ => Self::Equals,
        }
    }

    pub fn needs_value(self) -> bool {
        !matches!(self, Self::Filled | Self::Empty)
    }
}

/// Trim and reject over-long or control-character filter values.
pub fn sanitize_filter_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.chars().count() > 200 || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_string())
}

/// JSON document stored in `data_records.values_json`.
pub fn values_json_doc() -> &'static str {
    "(CASE WHEN left(ltrim(values_json), 1) = '{' THEN values_json::jsonb ELSE '{}'::jsonb END)"
}

const BOOL_TRUE: &str = "('true','yes','y','1','on','checked')";
const BOOL_FALSE: &str = "('false','no','n','0','off')";

/// TRUE/FALSE match for one cell.
///
/// `empty` matches NULL, missing, JSON null, empty string, and whitespace-only
/// text. JSON `false` / `No` is a stored value, so it does **not** match empty.
/// `filled` keeps its historical rule: boolean true, or non-blank text.
/// Equals / contains never treat a blank cell as a Yes/No or text match.
pub fn sql_match(doc_sql: &str, key_idx: usize, value_idx: usize, op_idx: usize) -> String {
    format!(
        "(CASE \
            WHEN ?{op_idx}::text = 'filled' THEN ( \
                CASE WHEN jsonb_typeof({doc_sql} -> ?{key_idx}::text) = 'boolean' \
                    THEN ({doc_sql} -> ?{key_idx}::text) = 'true'::jsonb \
                    ELSE trim(coalesce({doc_sql} ->> ?{key_idx}::text, '')) <> '' \
                END \
            ) \
            WHEN ?{op_idx}::text = 'empty' THEN ( \
                CASE WHEN jsonb_typeof({doc_sql} -> ?{key_idx}::text) = 'boolean' THEN FALSE \
                    ELSE trim(coalesce({doc_sql} ->> ?{key_idx}::text, '')) = '' \
                END \
            ) \
            WHEN ?{op_idx}::text = 'contains' THEN ( \
                CASE WHEN jsonb_typeof({doc_sql} -> ?{key_idx}::text) = 'boolean' THEN ( \
                    CASE \
                        WHEN lower(trim(?{value_idx}::text)) IN {BOOL_TRUE} THEN ({doc_sql} -> ?{key_idx}::text) = 'true'::jsonb \
                        WHEN lower(trim(?{value_idx}::text)) IN {BOOL_FALSE} THEN ({doc_sql} -> ?{key_idx}::text) = 'false'::jsonb \
                        ELSE FALSE \
                    END \
                ) ELSE ( \
                    trim(?{value_idx}::text) <> '' \
                    AND strpos(lower(trim(coalesce({doc_sql} ->> ?{key_idx}::text, ''))), lower(trim(?{value_idx}::text))) > 0 \
                ) END \
            ) \
            ELSE ( \
                CASE WHEN jsonb_typeof({doc_sql} -> ?{key_idx}::text) = 'boolean' THEN ( \
                    CASE \
                        WHEN lower(trim(?{value_idx}::text)) IN {BOOL_TRUE} THEN ({doc_sql} -> ?{key_idx}::text) = 'true'::jsonb \
                        WHEN lower(trim(?{value_idx}::text)) IN {BOOL_FALSE} THEN ({doc_sql} -> ?{key_idx}::text) = 'false'::jsonb \
                        ELSE FALSE \
                    END \
                ) WHEN lower(trim(?{value_idx}::text)) IN {BOOL_TRUE} \
                    THEN lower(trim(coalesce({doc_sql} ->> ?{key_idx}::text, ''))) IN {BOOL_TRUE} \
                WHEN lower(trim(?{value_idx}::text)) IN {BOOL_FALSE} \
                    THEN lower(trim(coalesce({doc_sql} ->> ?{key_idx}::text, ''))) IN {BOOL_FALSE} \
                ELSE lower(trim(coalesce({doc_sql} ->> ?{key_idx}::text, ''))) = lower(trim(?{value_idx}::text)) \
                END \
            ) \
        END)"
    )
}

/// Invert is always `NOT (matched)`. A blank cell does not match equals/contains,
/// so invert keeps it. Invert of `empty` keeps rows that have a stored value,
/// including boolean false.
pub fn sql_predicate(doc_sql: &str, key_idx: usize, value_idx: usize, op_idx: usize, invert_idx: usize) -> String {
    let matched = sql_match(doc_sql, key_idx, value_idx, op_idx);
    format!("(CASE WHEN ?{invert_idx}::text = '1' THEN NOT COALESCE({matched}, FALSE) ELSE COALESCE({matched}, FALSE) END)")
}

pub fn invert_flag(invert: bool) -> &'static str {
    if invert { "1" } else { "0" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_keeps_legacy_ops_and_accepts_empty_aliases() {
        assert_eq!(FilterOp::parse("equals"), FilterOp::Equals);
        assert_eq!(FilterOp::parse("contains"), FilterOp::Contains);
        assert_eq!(FilterOp::parse("filled"), FilterOp::Filled);
        assert_eq!(FilterOp::parse("empty"), FilterOp::Empty);
        assert_eq!(FilterOp::parse("none"), FilterOp::Empty);
        assert_eq!(FilterOp::parse("blank"), FilterOp::Empty);
        assert_eq!(FilterOp::parse(""), FilterOp::Equals);
        assert_eq!(FilterOp::parse("unknown"), FilterOp::Equals);
        assert!(!FilterOp::Filled.needs_value());
        assert!(!FilterOp::Empty.needs_value());
        assert!(FilterOp::Equals.needs_value());
        assert!(FilterOp::Contains.needs_value());
        assert_eq!(FilterOp::Empty.as_str(), "empty");
    }

    #[test]
    fn sanitize_trims_and_allows_blank_for_empty_op() {
        assert_eq!(sanitize_filter_value("  No  ").as_deref(), Some("No"));
        assert_eq!(sanitize_filter_value("").as_deref(), Some(""));
        assert_eq!(sanitize_filter_value("   ").as_deref(), Some(""));
        assert!(sanitize_filter_value("bad\nvalue").is_none());
    }

    #[test]
    fn sql_match_treats_empty_as_blank_not_boolean_false() {
        let sql = sql_match("doc", 1, 2, 3);
        assert!(sql.contains("= 'empty'"), "{sql}");
        assert!(sql.contains("jsonb_typeof(doc -> ?1::text) = 'boolean' THEN FALSE"), "{sql}");
        assert!(sql.contains("trim(coalesce(doc ->> ?1::text, '')) = ''"), "{sql}");
        let inverted = sql_predicate("doc", 1, 2, 3, 4);
        assert!(inverted.contains("NOT COALESCE"), "{inverted}");
    }
}
