# Security policy

## Supported versions

| Version | Status |
|---|---|
| `v0.1.8` (latest stable) | supported |
| `v0.1.12-rc.N` (release candidates) | testing only; fixes go into the next candidate |
| `nightly` | untested, not supported |
| older releases | upgrade to the latest stable release |

## Reporting a vulnerability

Please report security problems **privately** through GitHub's
[private vulnerability reporting](https://github.com/Sandvich21/screentra-cast/security/advisories/new)
(Security tab → "Report a vulnerability"). Do not open a public issue for a
vulnerability.

Include the affected version, how to reproduce it, and the impact you expect.
Do not include real credentials, client identities, or private keys in a report.

## Signing keys and trust

- Server update bundles are signed with the server update key; servers verify
  them with `/etc/screentra-cast/server-update-signing.pub`.
- Player client bundles are signed with the client update key.
- First-party add-ons (`screentra.*`) are signed with the first-party add-on
  release key `ed25519:1f9011325d03ccdc`, published in
  [`addon-packages/first-party-trust.json`](addon-packages/first-party-trust.json)
  and compiled into the server.

Private signing keys are kept outside this repository (GitHub Actions secrets
and an offline backup). If a key is ever suspected to be compromised, a new
release rotates it and the old key id is revoked.
