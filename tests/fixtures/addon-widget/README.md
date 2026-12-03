Phase 2a test fixture: a signed hello-world widget package (`src/addon_runtime/tests.rs`).

* `trust.json` — a trust store with one throw-away first-party key restricted to the `acme` prefix (tests only; the private key was discarded and is not in the repository).
* `acme.hello-widget.scpkg` — a signed v2 package built from `../addon-widget-src` (its `web/sdk.js` is a copy of `static/js/addon-widget-sdk.js`; a test checks both stay in sync, so rebuild the package when either changes).

To regenerate: `screentra-addon keygen --out-dir K --name widget-fixture`, `screentra-addon trust-add --trust-file trust.json --pub K/widget-fixture.pub --label "..." --tier first_party --prefix acme --root`, then `screentra-addon pack ../addon-widget-src -o acme.hello-widget.scpkg --key K/widget-fixture.key --signed-at 2026-12-02T12:00:00Z`; delete the private key afterwards.
