Test fixture for offline seeding (`src/addon_pkg/tests_seed.rs`).

* `trust.json` — a trust store with one throw-away first-party key (tests only; the private key was discarded and is not in the repository).
* `screentra.fixture-clock.scpkg` — a signed package built from `../addon-seed-src` with `screentra-addon pack`.

To regenerate: `screentra-addon keygen --out-dir K --name fixture-root`, `screentra-addon trust-entry ... --tier first_party --prefix screentra` into a new `trust.json`, then `screentra-addon pack ../addon-seed-src -o screentra.fixture-clock.scpkg --key K/fixture-root.key --signed-at 2026-12-02T12:00:00Z`.
