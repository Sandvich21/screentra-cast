//! The checked-in `.wasm` test providers must be exactly what their `.wat` sources compile to.

use std::path::Path;

fn check(wat_path: &Path, wasm_path: &Path) {
    let wat = std::fs::read_to_string(wat_path).unwrap();
    let compiled = wat::parse_str(&wat).unwrap_or_else(|e| panic!("{}: {e}", wat_path.display()));
    let checked_in = std::fs::read(wasm_path).unwrap_or_else(|e| panic!("{}: {e}", wasm_path.display()));
    assert!(compiled == checked_in, "{} is stale: recompile {}", wasm_path.display(), wat_path.display());
}

#[test]
fn checked_in_wasm_matches_wat_sources() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures");
    check(&root.join("addon-provider-wat/provider.wat"), &root.join("addon-provider-src/wasm/provider.wasm"));
    let mut seen = 0;
    for entry in std::fs::read_dir(root.join("addon-provider-wat/hostile")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "wat") {
            check(&path, &path.with_extension("wasm"));
            seen += 1;
        }
    }
    assert!(seen >= 10, "hostile fixtures found: {seen}");
}
