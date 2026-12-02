# screentra-addon-host

Sandboxed WASM provider helper for the Screentra Cast add-on runtime (Phase 2b). Not part of the server's cargo
dependency graph on purpose: own `Cargo.lock`, empty `[workspace]`, own target directory.

    cd addon-host && cargo build --release      # needs network once for the wasmi/wat crates (or `cargo vendor`)
    cargo test                                  # 14 engine unit tests + 11 process-level tests (limits, netns, protocol abuse) + fixture-sync check

The server finds it through `SCREENTRA_CAST_ADDON_HOST_BIN` (default: next to the server binary) and only starts it
when `SCREENTRA_CAST_ADDON_PROVIDERS=1`. Protocol, ABI and sandbox are described in `docs/ADDON_REVAMP.md` (Phase 2b)
and in the module docs of `src/protocol.rs`, `src/engine.rs` and `src/sandbox.rs`.
