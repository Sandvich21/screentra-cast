# CI and signing keys

## What CI runs

`.github/workflows/ci.yml` runs on every push and pull request, and is called by the nightly and release
workflows (`needs: ci`), so nothing is signed or published from a tree whose tests fail:

- `cargo build --locked --all-targets`
- server tests against a throwaway PostgreSQL (`tools/test-postgres.sh cargo test --locked --bin screentra-cast`)
- add-on host tests (`addon-host/`)
- `cargo clippy` (correctness lints fail the build; style lints are only reported)
- `cargo audit` for the server and the add-on host (vulnerabilities fail; "unmaintained" notices are reported)
- `pytest tests`
- every `tests/*.integration.js` under Node 22

All release builds use `--locked`, so the published binary is built from the committed `Cargo.lock`.

## Nightly signing key (action needed)

Nightly builds are untested, so they are no longer signed with the production server-update key. Create a
separate Ed25519 key and add it as a repository secret before the next nightly run:

```sh
openssl genpkey -algorithm ed25519 -out nightly-update-signing.key
openssl pkey -in nightly-update-signing.key -pubout -out nightly-update-signing.pub
```

GitHub → repository → Settings → Secrets and variables → Actions → New repository secret:

| Secret | Value |
| --- | --- |
| `SCREENTRA_CAST_NIGHTLY_UPDATE_SIGNING_KEY` | the full contents of `nightly-update-signing.key` |

Keep the private key offline after that. Production servers trust only the release public key
(`/etc/screentra-cast/server-update-signing.pub`) and therefore refuse nightly bundles. A test server that should
install nightlies sets `SCREENTRA_CAST_UPDATE_VERIFY_KEY=/etc/screentra-cast/nightly-update-signing.pub`.

The release workflow keeps using `SCREENTRA_CAST_SERVER_UPDATE_SIGNING_KEY`. The add-on and client-update keys are
unchanged in both workflows: the add-on key is the one built into the binary, and players pin one client-update key.
