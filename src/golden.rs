//! Test-only helper for golden (characterization) files.
//!
//! Goldens live in `tests/golden/<name>.json`.  Run the suite with
//! `GOLDEN_UPDATE=1` to (re)write them; otherwise any difference fails.
//! They pin the current behaviour of the built-in weather, traffic and camera
//! features so the add-on extraction cannot silently change it.

use serde_json::Value;
use std::path::PathBuf;

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(format!("{name}.json"))
}

/// Replace the value at `pointer` (RFC 6901) with the string `"<masked>"`.
pub(crate) fn mask(value: &mut Value, pointer: &str) {
    if let Some(slot) = value.pointer_mut(pointer) {
        *slot = Value::String("<masked>".to_string());
    }
}

pub(crate) fn assert_golden(name: &str, actual: &Value) {
    let path = golden_path(name);
    let mut rendered = serde_json::to_string_pretty(actual).expect("render golden");
    rendered.push('\n');
    if std::env::var_os("GOLDEN_UPDATE").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).expect("create golden dir");
        std::fs::write(&path, &rendered).expect("write golden");
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("missing golden {}: {error}", path.display()));
    assert_eq!(
        expected, rendered,
        "golden {name} differs (rerun with GOLDEN_UPDATE=1 only for an intentional change)"
    );
}
