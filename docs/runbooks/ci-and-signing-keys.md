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

## The player installer is stamped and signed at build time (0.1.18)

The served installer (`static/install/player-client.sh`), its copy under `player-client/static/install/`, their
detached `player-client.sh.sig`, and `static/install/player-client-bundle.tar.gz(.json)` are build outputs. They are
git-ignored and never committed, so a checkout can no longer carry a stale stamp or a signature for old sources.
`tools/stamp-player-installer.py` produces them:

| Command | Used by | Result |
| --- | --- | --- |
| `tools/stamp-player-installer.py` | tests (`tests/conftest.py`), the JS test job, `iso/build-iso.sh`, local runs | Generated and stamped from `release-tag.txt`; unsigned. |
| `tools/stamp-player-installer.py --ephemeral-key --bundle` | CI (Rust and Python jobs) | Signed with a throwaway key; player bundle built; a dry-run server update bundle is built and checked. Nothing is published. |
| `tools/stamp-player-installer.py --sign-key KEY --pinned-pub static/install/screentra-cast-client-update.pub --bundle` | release and nightly workflows | Signed with the `SCREENTRA_CAST_CLIENT_UPDATE_SIGNING_KEY` secret; refuses a key that does not match the pinned public key; the server update bundle then ships the fresh installer, signature and player bundle. |

`tools/build-player-client-bundle.py` also refuses a signing key that does not match an existing pinned
`screentra-cast-client-update.pub` (players would reject the installer) unless `SCREENTRA_CAST_ALLOW_UNPINNED_CLIENT_KEY=1`
is set for a dry run, and it never overwrites the pinned key file. `tests/client-update-signature.integration.py`
checks a signed build.

A server run straight from a git checkout serves an installer only after `tools/stamp-player-installer.py` has run,
and that installer is unsigned unless it was signed with the client-update key; players refuse unsigned updates.
Test servers deployed from a dev build (not a release bundle) are in the same position.
