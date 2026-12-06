Sources of the Phase 2b test providers (hand-written WAT, no toolchain needed beyond the `wat2wasm` example).

* `provider.wat` → `../addon-provider-src/wasm/provider.wasm`, packaged with `../addon-provider-src/manifest.json` into `../addon-provider/acme.quote-provider.scpkg` (trust.json beside it holds a throw-away key; the private key was discarded).
* `hostile/*.wat` → `hostile/*.wasm`: tiny modules that each break one rule (infinite loop, memory bomb, oversize / malformed
  output, trap, pointer outside memory, undeclared host call, WASI import, fetch flood).  `src/addon_runtime/provider_tests.rs`
  includes the compiled bytes.

Rebuild a module: `cargo run --manifest-path addon-host/Cargo.toml --example wat2wasm -- X.wat X.wasm` (needs network once for the
`wat` crate; the helper package has its own lockfile).  `hostile/*.wat` share one skeleton: a bump allocator in 2 pages of memory
and the three required exports (`abi_version`, `alloc`, `provide`).
