# E-signature forms add-on

Add-on id `screentra.esign`, version 0.2.0. People fill in and sign forms on a
touch kiosk or in the admin console. The server checks every calculation, writes
a flattened PDF, seals it, and keeps an append-only history.

## Turning it on

The add-on ships in `addon-packages/screentra-esign/manifest.json` and is installed **disabled**.
Turn it on in **System › Add-ons**. While it is on:

* the **E-Signatures** page appears in the sidebar (the manifest declares it under `admin_pages`; only host pages on an allowlist can be declared)
* `/api/esign/*` and `/esign-kiosk.html` answer

While it is off, those routes return 404 and the sidebar item is hidden.
Layout submissions bound to a form get 503, so displays keep them in their offline spool and retry. No data is deleted.

## Form builder (Forms tab)

* Forms are cards (name, version, last edited). Each has **Fill**, **Edit**, **Make a layout**, **Duplicate** and **Archive**. Create, edit, duplicate, archive and restore forms. The weekly timesheet and purchase requisition are editable starting points.
* Field types: text, long text, number, whole number, date, time, email, choice, checkbox, hyperlink, formula and signature (where the signature block goes; one per form).
* Tables with typed columns, row limits, subtotals by group and row checks. Totals and form checks use the same formula language.
* Formula editor:
  * Insert-field picker lists only the names the server accepts at that position: fields above, columns to the left, `table.column` in totals.
  * Syntax and reference errors show live.
  * Shows the value calculated from the fill preview.
* Required fields, signature label, and **Who signs**: groups and/or named people (chips). Set a person's groups on the People tab. In the form this is the signer role's `groups` and `people` (employee codes); empty means anyone with an active code and PIN.
* The editor has three panes: a field palette (click or drag), the form drawn as people will fill it (click a part to select it, drag its grip or use the arrows to reorder), and a properties panel for the selected part. Keys are generated from labels and live under *Advanced*.
* A PDF preview rendered by the server opens from the **Preview PDF** button (`POST /templates/preview` returns a short-lived `/preview/<random>.pdf`).
* **Save** stores your changes as an unpublished draft (`esign_template_drafts`, `PUT /templates/{id}/draft`); kiosks, layouts and filling only ever use published versions. A brand-new form is saved hidden until its first **Publish**. **Publish** validates the form and makes the next version (`esign_template_versions`; the first publish of a new form is version 1). Signed documents and open drafts stay on the version they started with. *Discard unpublished changes* (`DELETE /templates/{id}/draft`) returns to the published version, and removes a form that was never published.
* The ⋯ menu has the version history (with signed revisions per version) and an Advanced JSON editor to copy a form between servers.
* **Make a layout** creates an interactive layout already mapped to the form.

## Interactive layouts → forms

In the layout editor, **Data capture › Send submissions to › An e-sign form**:

* **Each submission** either creates a new form, or adds a row to the person's open form for the week, day or month. Weeks run Monday to Sunday.
  The form's period field gets the first or last day of the period.
* **Who is submitting:** employee code and PIN widgets, the person signed in on the device linked to that display (Settings › Devices › Edit › Linked display), or anyone.
* **Signature:** signed later (the entry becomes a draft), or not required (sealed right away, or finalized by an admin for row-per-entry forms).
* Map each widget to a form field (`f.<field>`), a column of the added row (`r.<column>`), or `$code` / `$pin`.
  The PIN box is masked on the display and never stored. Publishing checks the mapping: unknown fields and unmapped required fields block publish.

Players send entries through the normal interactive-data submit endpoint, with the display's client UUID as an idempotency key, so offline replays are counted once.
The server validates and recalculates every entry against the pinned form version.
Drafts are listed under **E-Signatures › Drafts**: open, sign here, finalize (no signature), or discard. People sign their own drafts at a kiosk under **My forms to sign**.
Signing checks the draft version, so rows that arrive while someone is signing are never lost silently.

## What's in phase 1

* **Built-in forms**
  * **Weekly timesheet.** One row per shift: date, time in, time out, break minutes, task.
    Hours per row are `ROUND(MAX(HOURS(time_in, time_out) - break_min/60, 0), 2)` and handle overnight shifts.
    Totals per day, a weekly total, regular hours (up to 40) and overtime.
    Checks that each date falls in the week and that the break is shorter than the shift.
  * **Purchase requisition.** Department, needed-by date, vendor, account, justification, tax %.
    One row per item: description, product link, qty, unit price, and line total `ROUND(qty*unit_price, 2)`.
    Subtotal, tax and grand total.
* **Custom forms** (admin, JSON definition). Field types: text, long_text, number, integer, date, time, email, select, bool, link, calc.
  Definitions are validated: keys, types, expressions, and no references to later fields.
  Each edit makes a new template version, and documents stay pinned to the version they were signed on.
* **Calculations** come from a small expression language (`src/esign/expr.rs`, with its twin `static/js/esign-expr.js`).
  * It has numbers, strings, `+ - * / %`, comparisons, `AND OR NOT`, and the functions
    `SUM MIN MAX AVG COUNT ROUND FLOOR CEIL ABS IF HOURS MINUTES DAYS COALESCE`.
  * There's no `eval`, no property access and no JavaScript in PDFs. Input is limited to 512 characters and 32 levels of nesting.
  * Blank counts as 0 in arithmetic, and dividing by 0 gives blank.
  * The browser recalculates live. The server recalculates on submit and refuses with HTTP 422 if a value the client sent disagrees (tolerance 0.005 for money and hours).
* **Hyperlink fields** accept http and https only, with no user name or password, no spaces, and at most 2048 characters.
  In the admin UI they open with `target=_blank rel="noopener noreferrer"`; the kiosk shows only the host and doesn't navigate.
  In the PDF they're blue, clickable URI links.
* **Identity**
  * Each person (a *signer*) has an employee code and a 4–8 digit PIN, hashed with argon2id. PINs like 1111 and 1234 are refused.
  * Five wrong PINs lock the person out for 5 minutes. Each further lockout within 24 hours doubles the time (10, 20, 40 minutes, ... up to 24 hours), counted from the audit log; an admin unlock or a PIN reset starts the count over. On top of that there's a rate limit of 12 tries per minute per kiosk and per IP address.
  * **Card identify step (untested):** a USB NFC reader that types the card UID like a keyboard can be enrolled per signer. The kiosk detects a burst of fast keystrokes ending in Enter and still asks for the PIN.
    This has **not been tested with real hardware**.
* **Kiosk** (`/esign-kiosk.html#k=<kiosk key>`)
  * An admin creates a kiosk and gets a one-time link. The key sits in the URL fragment, so it's never sent in a request line or logged, and the page keeps it in localStorage.
  * The kiosk shows a "Signed in as …" banner. It signs out after 60 s idle (configurable from 20 to 600 s) and warns at 10 s. The server enforces the same timeout.
  * Only one person can be signed in per kiosk at a time.
  * People can see their own documents and sign corrections. Corrections need a reason.
  * Revoking a kiosk takes effect immediately.
* **Signing:** a drawn signature (strokes on a pad, bounded in size) or a typed name, plus an explicit consent checkbox.
  The consent text is stored with each template version and printed in the audit trail.
* **Sealed PDF** (generated by a dependency-free PDF 1.4 writer in `src/esign/pdf.rs`)
  * It's flat: no form fields, no JavaScript, no embedded files.
  * It contains the form, a signature block, and an **Audit trail and seal** page. That page shows who signed, their code, when, the client IP, the user agent, the kiosk or console, the template version, the consent text, the document's events, the content SHA-256 and the server key fingerprint.
  * The seal is built from:
    * `content_sha256`: SHA-256 of the canonical JSON (sorted keys) of what was signed
    * `pdf_sha256`: SHA-256 of the exact PDF bytes
    * an Ed25519 signature over `screentra-esign-seal-v1|doc|rev|content_sha256|pdf_sha256`
  * The key is a PKCS#8 file at `$SCREENTRA_ESIGN_KEY_PATH`, or `$SIGNAGE_DATA_DIR/esign/seal-ed25519.pk8` (mode 0600, created on first use). Public keys are kept in `esign_keys`, so old seals still verify after the key changes.
* **Verify:** `POST /api/esign/verify` with the raw PDF (also available in the UI under *Verify a PDF*).
  It finds the revision by file hash and re-checks the file hash, the content hash and the server signature. It also reports when a newer revision supersedes that one.
  If one byte changes, the file is "not a sealed document". A per-revision check also exists.
* **Immutable records.** Revisions are only ever INSERTed. A correction becomes revision N+1, linked to the earlier one, and only the original signer can sign it.
  The document row keeps a pointer to the current revision, updated with a compare-and-swap so concurrent corrections can't both win.
  A unit test checks that the code never issues UPDATE or DELETE against `esign_revisions` or `esign_audit`.
* **Audit log** (`esign_audit`): sign-ins, failed PINs, lockouts, signing, revisions, PDF downloads, verifications, and kiosk and signer changes.
* **Lists and export:** document list with filters (kind, person, date range), per-person timesheet summary, PDF download per revision, and CSV export per form type (one line per row item).
  Cells that start with `= + - @` are neutralised.

## Phase 2: staff portal, Google sign-in, email, signature steps, outsiders

### Staff portal (`/esign/`)
People open `/esign/` on their own phone or computer and sign in with Google or with their employee code and PIN.
They see only their own work: forms waiting for their signature, drafts from displays that are theirs to check and sign, forms they may start, and what they signed.
Signing records how the person was identified: `google:<email>`, `portal:code+pin`, `email-link:<email>`, or the kiosk as before.
The session cookie `esign_portal` is HttpOnly and SameSite=Lax, and Secure on HTTPS. It ends after 30 idle minutes or 12 hours.
Every POST needs the header `X-Esign-Portal: 1` (CSRF guard).

### Google sign-in (OpenID Connect)
This replaces the old userinfo flow for admin sign-in and binding, and also serves the portal.
* Uses the authorization-code flow with PKCE (S256), a nonce, and a one-time `state`. The state is bound to the browser by the `screentra_oidc` cookie (10 min, HttpOnly).
* Verifies the ID token signature against Google's JWKS (RS256, cached), plus `iss`, `aud`, `azp`, `exp`, `iat` and `nonce`.
* Uses an email only when `email_verified` is true.
* Can limit sign-in to some domains with `SIGNAGE_GOOGLE_ALLOWED_DOMAINS`, matched on `hd` or the email domain.
* Fixes the redirect URI from `SIGNAGE_PUBLIC_URL` instead of the request's Host header.
* Settings: `SIGNAGE_GOOGLE_CLIENT_ID`, `SIGNAGE_GOOGLE_CLIENT_SECRET`, `SIGNAGE_PUBLIC_URL` (required), and `SIGNAGE_GOOGLE_ALLOWED_DOMAINS` (optional).
  In Google Cloud Console, create an OAuth client of type "Web application" with these two authorized redirect URIs:
  `{SIGNAGE_PUBLIC_URL}/api/auth/google/callback` and `{SIGNAGE_PUBLIC_URL}/api/esign/portal/google/callback`.
  Google needs a real host name over HTTPS. A bare IP address is refused (only `localhost` is allowed).
* A portal sign-in matches the verified email to a person in People. You can also turn on automatic creation of people for chosen domains.
* Tests (`src/oidc.rs`) run against a mock Google token and JWKS server. They cover a bad signature, wrong audience, wrong issuer, expired token, wrong nonce, unverified email, disallowed domain, a reused state, and a missing browser binding.

### Email
Configure it under Settings → Email: SMTP host, port, STARTTLS/TLS/none, user, password, and sender.
* The password is stored in `smtp-password` next to the seal key (mode 0600) and is never returned by the API.
* AUTH without TLS is refused except to localhost.
* Use "Send test email" to check the settings. Sent mail and failures are listed (`esign_mail_log`).
* Emailed links have the form `/esign/#link=<token>`. Only the SHA-256 of the token is stored, and each token is single-use with an expiry.
  Signing links last 7 days and confirmation links 48 hours. A failed signature gives the use back.

### Signature steps (countersigning)
A form can have up to 4 signer roles (Form settings → "Then signed by"). Each field or table can be marked "Filled in by" a role.
* Step 1 fills its own fields and signs. The document is then `in_progress` and waits for the next role.
* The next role signs on the portal, or through an emailed link sent automatically (Staff portal → "Email the next person") or with "Email signing link" in the document drawer.
* A role is limited to its fixed email, its groups or its people. Nobody signs two steps of the same document.
* Every step creates a new sealed revision. The PDF prints one signature block per role, and unsigned blocks read "Waiting for this signature".
* Once anyone countersigns, the first signer can no longer correct the document.
* Forms with several steps can't also use a Signature field.

### People outside the organization (display layouts)
A layout entry binding can use the identity "Person outside the organization (name + email)". The display asks for name and email.
* The entry is stored as *pending* only. It doesn't count anywhere until the person opens the link emailed to them (48 hours, single use).
* Opening the link turns the entry into a sealed record, or into a draft that they then sign through the same link.
* Outsiders get an external person record (code `X-…`). They never get a PIN, the portal or kiosk access.
* Limits: entries per display per hour (default 10) and per email per hour (default 3), set under Settings → Staff portal.
* A display never shows earlier entries or other people's data. The submit response carries only status and ids.

### When to use which
* **Kiosk or display layouts:** shared screens, many people, quick entries (maintenance logs, sign-in sheets), and visitors or contractors who confirm by email.
* **Staff portal:** anything personal (timesheets, requests), and any approval or countersign step.
  Google sign-in tells you who signed without managing PINs, provided each person's Google email is on file in People.

## Test form

A **Test form** button on each form card and in the builder toolbar opens `/esign-test.html`, the same kind of preview window the layout editor uses (`preview.html`).
You pick a screen size (display 1920×1080 / 1280×720, portrait 1080×1920 / 540×960, or phone/portal) and, when both exist, the saved draft or the published version.
The form is shown the way a kiosk, display or phone would show it. You can fill it in, watch calculations, walk through each signature step, and sign.
Everything is checked and recalculated on the server exactly as a real submission would be, but nothing is stored, emailed, sealed or counted in the Inbox. The result includes a PDF stamped **TEST – NOT VALID**.
If the form has a bound interactive layout, **Test with layout** opens that layout in the same Layout Preview renderer; submissions go to the sandbox instead of `/api/data/submit`.

## Admin UI

**E-Signatures** in the sidebar (only while the add-on is on), admin only. Four tabs under a short title and subtitle:

* **Inbox:** three overview cards (Waiting for signature, Recently signed, Fill out a form), then one list that merges signed documents, unsigned drafts and timesheets. Filter chips (All, Waiting, Signed, Timesheets, Requisitions, plus one per custom form type), a search box and a date range narrow it. Timesheets also has a *By person* summary. Click a row to open a side panel with its form, status, and actions: download PDF, check seal, correct it (new revision), sign here, finalize without a signature, discard, and the revisions and history. CSV export per form type is in the *Export CSV* menu. *Fill out a form* (also on each form card) is the console fill-and-sign flow.
* **Forms:** cards and the builder above.
* **People:** the people who can sign, with their groups as chips; add, edit, reset PIN, unlock, deactivate, badge card.
* **Settings:** Devices (kiosk links), Verify a PDF, Audit log and the seal key details.

## API

All routes are under `/api/esign`. Admin routes need the admin role. Capability names are `esign_view`, `esign_sign`, `esign_manage` and `esign_export`, and only admin has them today.

| Method | Path | Purpose |
|---|---|---|
| GET | `/status` | version, seal key fingerprint, libraries, counts |
| GET/POST | `/templates` | list / create a form |
| GET/PUT | `/templates/{id}` | read / new version (`archived` to archive or restore) |
| POST | `/templates/preview` | PDF preview of an unsaved definition, returns a 10-minute URL |
| POST | `/templates/{id}/duplicate` | copy as a new form |
| GET | `/templates/{id}/versions` | versions and signed revisions per version |
| PUT, DELETE | `/templates/{id}/draft` | save or discard unpublished edits (Save vs Publish); a new form is created hidden with `unpublished: true` |
| POST | `/templates/{id}/layout` | create an interactive layout mapped to the form |
| GET/POST | `/drafts`, `/drafts/{id}`, `/drafts/{id}/finalize`, `/drafts/{id}/discard` | layout drafts |
| GET/POST | `/signers` | list / add a person (code, name, PIN, optional card UID) |
| PATCH | `/signers/{id}` | rename, new PIN, card, deactivate, unlock |
| GET/POST | `/kiosks` | list / create (returns the link once) |
| PUT/DELETE | `/kiosks/{id}` | edit (name, idle, forms, linked display) / revoke |
| POST | `/identify`, `/logout` | console signer session (`X-Esign-Session`) |
| POST | `/compute` | dry-run calculations |
| GET/POST | `/documents` | list (kind, signer, from, to) / sign a new document |
| GET | `/documents/{id}` | document, revisions and events |
| POST | `/documents/{id}/revisions` | signed correction (reason required) |
| GET | `/documents/{id}/revisions/{rev}/pdf` | sealed PDF |
| GET | `/documents/{id}/revisions/{rev}/verify` | re-check a stored revision |
| GET | `/timesheets` | per-person totals |
| GET | `/export.csv?kind=` | CSV |
| POST | `/verify` | verify an uploaded PDF (raw body, 20 MB max) |
| GET | `/audit` | audit log (document, signer, limit) |

Kiosk routes (`/api/esign/kiosk/...`) authenticate with the `X-Esign-Kiosk` key and, once someone has signed in, with `X-Esign-Session`:
`config`, `identify`, `ping`, `logout`, `compute`, `documents` (GET own / POST sign, with `draft_id` and `draft_version` to sign a draft), `documents/{id}`, `documents/{id}/revisions`, `drafts`, `drafts/{id}`.

## Storage

Tables: `esign_templates`, `esign_template_versions`, `esign_signers`, `esign_kiosks`, `esign_sessions`,
`esign_documents`, `esign_revisions`, `esign_keys`, `esign_audit`, `esign_drafts`, `esign_layout_entries`.
The PostgreSQL migrations are `migrations/postgres/0010_esign.sql` through `0013_esign_phase2.sql`, plus `0015_esign_signer_email_lower.sql` and `0016_esign_pdf_files.sql` (PostgreSQL is the only supported database).

**Sealed PDF files (0.1.17).** New revisions store the sealed PDF as `<pdf_sha256>.pdf` (mode 0600) in
`$SCREENTRA_ESIGN_PDF_DIR`, or by default in `pdfs/` next to the seal key (`$SIGNAGE_DATA_DIR/esign/pdfs`). The row
keeps the file name in `pdf_path` and leaves `pdf_b64` empty. Revisions written before 0.1.17 keep their `pdf_b64`
copy and are read from it; nothing is rewritten, so revisions stay append-only. Server backups archive the whole data
directory, so the default location is backed up and restored with the database dump. If you point
`SCREENTRA_ESIGN_PDF_DIR` or `SCREENTRA_ESIGN_KEY_PATH` outside the data directory, back that directory up yourself.
A missing or changed file shows up in verification as a failed file-hash check.
The add-on doesn't touch the other tables.

## Libraries and licenses

There are no new dependencies. Everything below was already in `Cargo.lock`, and nothing is AGPL or GPL. DocuSeal and OpenSign are not used.

| Library | Version | Used for | License |
|---|---|---|---|
| ring | 0.17.14 | Ed25519 seal, random tokens | Apache-2.0 AND ISC |
| sha2 | 0.10.9 | SHA-256 | MIT OR Apache-2.0 |
| argon2 (with password-hash, rand_core, subtle) | 0.5.3 | PIN hashing | MIT OR Apache-2.0 (subtle: BSD-3-Clause) |
| base64 | 0.22.1 | encodings | MIT OR Apache-2.0 |
| url | 2.5.8 | link validation | MIT OR Apache-2.0 |
| chrono | 0.4.45 | dates and times | MIT OR Apache-2.0 |
| serde_json | 1.0.154 | JSON | MIT OR Apache-2.0 |
| uuid | 1.28.0 | ids | Apache-2.0 OR MIT |
| Helvetica AFM widths | — | text measurement (numbers only, `src/esign/widths.rs`) | Adobe Core14 AFM metrics, freely redistributable |

The PDF writer, the expression evaluator and the signature pad were written for this add-on.

## Tests

* Rust (`src/esign/tests.rs`, 24 tests) covers the evaluator, both templates, rule checks, link validation, PDF structure and determinism, the seal, the key file, the signature, PIN and card rules, and append-only code.
  It also covers full HTTP flows on PostgreSQL (run with `tools/test-postgres.sh`): kiosk sign, wrong totals refused, verify and tamper, correction, lockout, idle timeout, revoked kiosk, CSV safety, console signing, and template versions.
  The middleware test `esign_routes_are_admin_only_except_the_kiosk` is also new.
* Add-on, builder and layout tests: gating (routes 404 when off, data kept, manifest page allowlist), builder rules, duplicate/versions/archive/preview, weekly drafts from layout rows with replay idempotency and kiosk signing (including a stale draft version), anonymous no-signature entries sealed once, kiosk identity, groups, finalize/discard, and publish-time mapping checks.
* Phase 2 (`src/esign/tests_p2.rs`, `src/oidc.rs`): roles and merging, countersign order, portal isolation and CSRF, Google identity matching, SMTP settings and a test send to a local sink, single-use emailed links, and outsider entries that count only after confirmation.
* JS (`tests/esign-builder.integration.js`) checks the builder's key and formula rules.
* JS (`tests/esign-expr.integration.js`) checks that the browser evaluator matches the server on `tests/fixtures/esign-parity.json`, which a Rust test generates (rerun with `ESIGN_UPDATE_FIXTURE=1` after changing the templates or the evaluator).

## Known gaps and next phases

* Card (NFC keyboard-wedge) sign-in is untested until a reader is available.
* The admin console loads the existing `static/js/ripley-link-guard.js`, which turns every `<a href>` into a plain "was link" label.
  So product links in the admin document view show the URL but aren't clickable there. They are clickable in the sealed PDF and present in the CSV.
  The add-on doesn't override that guard.
* Records aren't mirrored into interactive-data tables. Use the CSV export or the API.
* The PIN typed on a display sits in that display's offline spool until it is sent (never stored on the server).
* "Person signed in at the kiosk" needs a kiosk linked to the display, and uses the kiosk session active when the entry was collected.
* Anonymous drafts that need a signature can be signed only in the admin console, not from a kiosk's "My forms to sign".
* Phase 3, uploading arbitrary PDFs to sign, isn't started.
* Google sign-in is tested only against a mock Google. A real test needs your own OAuth client and a host name over HTTPS.
* The kiosk fills step 1 of multi-step forms only. Later steps sign on the portal or by email.
* Seal keys can't be rotated from the UI. To rotate one, replace the key file; old keys stay in `esign_keys`.

## Sending layout entries to a form and other places

A layout can send to this form, to a data table, to a Google Sheet, or to several of these at once. See [docs/destinations.md](../destinations.md).
