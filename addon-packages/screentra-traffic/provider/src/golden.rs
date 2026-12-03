//! Read-only access to the core's goldens (`tests/golden/*.json` at the repository root): the provider must
//! reproduce what the core recorded before the code moved.  Never rewritten from here.

use serde_json::Value;
use std::path::PathBuf;

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../tests/golden").join(format!("{name}.json"))
}

pub(crate) fn mask(value: &mut Value, pointer: &str) {
    if let Some(slot) = value.pointer_mut(pointer) {
        *slot = Value::String("<masked>".to_string());
    }
}

pub(crate) fn assert_golden(name: &str, actual: &Value) {
    let path = golden_path(name);
    let mut rendered = serde_json::to_string_pretty(actual).expect("render golden");
    rendered.push('\n');
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("missing golden {}: {error}", path.display()));
    assert_eq!(expected, rendered, "golden {name} differs from the core's recording");
}
