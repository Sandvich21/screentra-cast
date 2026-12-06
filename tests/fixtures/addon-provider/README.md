Phase 2b test fixture: a signed v2 package with one WASM provider component (`src/addon_runtime/provider_tests.rs`).

* `trust.json` — one throw-away first-party key restricted to the `acme` prefix (tests only; the private key was discarded).
* `acme.quote-provider.scpkg` — built from `../addon-provider-src` (`manifest.json` + `wasm/provider.wasm`, which is compiled from `../addon-provider-wat/provider.wat`).

To regenerate: compile the WAT (see `../addon-provider-wat/README.md`), then `screentra-addon keygen`, `trust-add ... --prefix acme --root`, `pack ../addon-provider-src -o acme.quote-provider.scpkg --key ... --signed-at 2026-12-02T12:00:00Z`, and delete the private key.
