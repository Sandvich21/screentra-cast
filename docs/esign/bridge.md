# E-sign bridge

For Screentra Cast administrators. The add-on package is `screentra.esign-bridge`; its code is built into the signage server.


## Where it lives in the UI (0.1.21)

The bridge has no page or sidebar entry. On **System → Add-ons → Signed add-on packages** the `screentra.esign-bridge`
card shows a **Manage** button while the package is on. It opens the bridge's panel in a window on the same page, with
the same four tabs as before: **Connection** (pairing, health, custom CA, the waiting queue, test connection, send
waiting entries, unpair), **Entries**, **Forms** and **Tools**. Close it with **Close**, Esc, or a click outside it.
While it is open the connection health refreshes every 15 seconds. The `/api/esign-bridge/*` routes are unchanged.

"Manage" is a generic hook: the server lists a panel for an add-on in `GET /api/addons/_v2` (`manage: { panel, title }`,
host-declared in `HOST_MANAGE_PANELS`, never taken from a package manifest), and the panel script registers itself with
`window.AddonManage.register(panelId, { mount(el, api), unmount() })` (`static/js/addon-manage.js`). Other first-party
add-ons can use it the same way.

## What it is

Layouts and their published form bindings stay on the signage server. Forms, drafts, entries, signed documents and PDF verification live on a separate Screentra E-sign server. Signage sends submissions to that server through the bridge.

The package ships disabled. It is the only provider of the E-signature form destination: the built-in `screentra.esign` add-on was removed in 0.1.20 (see "Upgrading from the built-in add-on" below).

## Pairing

1. On E-sign, open **Signage bridge** and create a one-time pairing code. It expires after 15 minutes and can be used once.
2. In Cast, open **System → Add-ons → Signed add-on packages**, turn on **E-sign bridge** and click **Manage** (it opens in a window on that page). On **Connection**, enter the E-sign base URL, and check the server. For a private CA, paste or upload its PEM certificate (for example, the Caddy local root certificate from the quick start).
3. Compare and confirm the CA certificate fingerprint when using a custom CA, and always compare and confirm the E-sign server key fingerprint. Enter the pairing code and pair.
4. For plain `http://`, explicitly confirm that this is a trusted LAN. Requests are authenticated but not encrypted; names, form values and PINs can be exposed in transit.

With a custom CA PEM, that CA is the only trusted root; normal public roots are not also trusted. Hostname/IP certificate checking still applies. Without a custom CA, public WebPKI roots are used.

The signage server generates an Ed25519 key pair. Its private key is a 0600 file under the data directory at `addon-secrets/screentra.esign-bridge/`; it is not stored in the database. The containing directory is mode 0700. The database stores pairing/configuration data, including the public keys and key-file name.

## Request security

Every call after discovery/pairing is signed with Ed25519 over a canonical string containing the protocol prefix, peer ID, uppercase method, exact path, timestamp, fresh nonce and SHA-256 of the raw body. E-sign checks the signature, rejects reused nonces, and allows a clock difference of at most ±300 seconds. E-sign signs each response using its pinned key over the request nonce, HTTP status and response-body hash.

A response without a valid signature—including a proxy error page, forged response, replay, or an answer signed by the wrong key—is treated as unavailable, not trusted. An unsigned 401 is retried once with a fresh nonce.

## Offline entries

Anonymous and external-identity submissions can be durably queued in the existing PostgreSQL `layout_deliveries` queue. PIN values are stripped before storing queued entries. Retry backoff is 20 seconds, 1 minute, 3 minutes, 10 minutes, 30 minutes, 1 hour, 3 hours, then 6 hours (and repeats at 6 hours). The monitor pings every 30 seconds and brings queued work forward when E-sign recovers. **Send waiting entries now** (Drain now) is also available on the Connection page.

Entries requiring live signer identity—PIN or kiosk identity—are never queued. If E-sign cannot be reached, the kiosk receives HTTP 424 `signing_unavailable` and displays a signing-unavailable message. Kiosks poll `GET /api/esign-bridge/available` for availability.

## Status page

Connection shows reachability and last error/answer, clock skew, queued/delivered/failed counts, server version, trusted CA and server-key fingerprints. The Entries tab shows recent delivery status and links to inspect drafts/documents. The Tools tab includes PDF verification, linked kiosks and local-server setup instructions.

## Routes and permissions

All routes below are under `/api/esign-bridge`. Except for `GET /available`, routes require authentication and the indicated capability. Separately, **probe, pair and unpair also require the admin role** in their handlers.

| Route | Capability / access |
|---|---|
| `GET /available` | Open; only open bridge route; returns a bare availability boolean |
| `GET /status`, `GET /entries` | `esign_view` |
| `POST /probe`, `POST /pair`, `POST /unpair` | `esign_manage` plus admin role |
| `POST /ping`, `POST /drain`, `POST /sync-displays` | `esign_manage` |
| `GET /templates`, `GET /templates/{id}` | `manage_layouts` (template reads for layout editing) |
| `POST /templates/{id}/starter-layout` | `esign_manage` |
| `GET /drafts/{id}`, `GET /documents/{id}`, `POST /verify`, `GET /kiosks`, `GET /local-deploy` | `esign_view` |

`/available` is the sole open route; for example, `/status` is not open. Unpairing removes the local pairing and key; also revoke the peer on E-sign. Waiting entries remain queued after unpairing.

## I don't have an e-sign server

Run the E-sign quick start on this host or another Debian 12/13 or Ubuntu 22.04+ machine. It requires Docker Engine with the Compose plugin, 2 GB RAM and 5 GB disk. The signage server does not run the stack and never gets Docker access.

On the E-sign host, following the quick-start Docker installation prerequisites:

```sh
sudo git clone https://github.com/Sandvich21/screentra-esign.git /opt/screentra-esign
cd /opt/screentra-esign
sudo ADMIN_USER=admin deploy/install.sh
openssl x509 -in deploy/caddy-root.crt -noout -fingerprint -sha256
```

The installer starts E-sign and its separate PostgreSQL container/volume. Read the admin credentials with `sudo cat deploy/secrets/admin-credentials`, sign in, and create a pairing code under **Signage bridge**. Then pair from Cast, using `deploy/caddy-root.crt` as the CA PEM and checking its fingerprint against the OpenSSL output.

If Cast already uses ports 80/443 on the same host, configure the E-sign Caddy service to publish `8443:443` and `8080:80` using `docker-compose.override.yml` (`services.caddy.ports`, with `!override`), then use `https://<host>:8443`. See the E-sign repository's `docs/quick-start.md` for Docker installation, service, backup and update details.

## Troubleshooting

| Symptom | What to check |
|---|---|
| CA fingerprint mismatch | Check that the uploaded PEM is the intended CA root and compare its SHA-256 fingerprint on the E-sign host. Probe again; do not confirm a different fingerprint without checking it. |
| Clock skew | Keep both servers' clocks synchronized. Requests outside the ±300-second window are rejected; the status page reports skew after a successful ping. |
| 401 / unsigned answer | An unsigned 401 can mean a revoked pairing, clock difference over five minutes, or reused nonce. The client retries once with a fresh nonce. Check pairing/revocation and clocks; an unsigned or invalidly signed answer is never accepted. |
| 502 while E-sign is down | 502 means the bridge could not get a trustworthy answer. Check E-sign health, URL, network and TLS trust. Eligible anonymous/external entries queue; PIN/kiosk entries receive 424 and are not saved for retry. |
| Queue stuck | Check E-sign reachability and the entry's last error/next attempt in **Entries**. Fix pairing or server availability, then use **Send waiting entries now**. Invalid/refused entries may be marked failed rather than retried. |

## Not done yet

- Google sign-in, once E-sign has a domain.

## Upgrading from the built-in add-on (0.1.20)

Screentra Cast 0.1.20 removed the built-in E-Signatures add-on (`screentra.esign`): its admin page, kiosk, signer
portal, `/esign-test`, the `/api/esign` routes, the bundled forms and the seal key handling.

* A stored `screentra.esign` add-on record (enabled or not) is removed when the server starts; nothing else is needed.
* The legacy `esign_*` tables and their migration records stay as they were. Nothing reads or writes them, and they are
  not dropped, so a server that kept signed documents keeps them in its database and backups. Export anything you need
  with `pg_dump -t 'esign_*'` before you retire that data yourself.
* A layout revision that was published for the built-in add-on is refused with HTTP 409 (`This layout was published
  for the built-in E-signatures add-on…`) and nothing is stored. Turn on this bridge, bind the layout to a form on the
  E-sign server and publish it again.
* The Google service-account key stays at `$SIGNAGE_DATA_DIR/esign/google-service-account.json`.
