//! How a layout's "E-signature form" destination points at a form on the paired
//! e-sign server (`LayoutBinding.esign`). Signage only stores and forwards this;
//! the e-sign server checks it (`/api/v1/bindings/check`) and owns the forms.
//!
//! The JSON shape is unchanged from the removed built-in add-on, so bindings
//! saved by earlier releases still deserialize.

use serde::{Deserialize, Serialize};

fn d_mode() -> String { "entry".into() }
fn d_period() -> String { "none".into() }
fn d_identity() -> String { "pin".into() }
fn d_anchor() -> String { "start".into() }
fn yes() -> bool { true }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct EsignBinding {
    pub template_id: String,
    /// `entry` (a new entry per submission) or `append_row` (a row added to the person's draft).
    #[serde(default = "d_mode")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// `none`, `day`, `week` or `month`.
    #[serde(default = "d_period")]
    pub period: String,
    /// `pin`, `kiosk`, `anonymous` or `external`.
    #[serde(default = "d_identity")]
    pub identity: String,
    #[serde(default = "yes")]
    pub signature_required: bool,
    /// The form's period field is filled with the first ("start") or last ("end") day of the period.
    #[serde(default = "d_anchor")]
    pub period_anchor: String,
}

#[cfg(test)]
mod tests {
    use super::EsignBinding;
    use serde_json::json;

    #[test]
    fn bindings_saved_by_earlier_releases_still_load_with_defaults() {
        let b: EsignBinding = serde_json::from_value(json!({"template_id": "timesheet"})).unwrap();
        assert_eq!((b.mode.as_str(), b.period.as_str(), b.identity.as_str(), b.signature_required, b.period_anchor.as_str()), ("entry", "none", "pin", true, "start"));
        assert!(b.section.is_none());
        let full = json!({"template_id": "t1", "mode": "append_row", "section": "entries", "period": "week", "identity": "kiosk", "signature_required": false, "period_anchor": "end"});
        let b: EsignBinding = serde_json::from_value(full.clone()).unwrap();
        assert_eq!(serde_json::to_value(&b).unwrap(), full);
    }
}
