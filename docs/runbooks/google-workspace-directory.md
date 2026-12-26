# Google Workspace directory sync

Kiosk sign-out forms can offer a name from the organization's Google Workspace
user list instead of asking the visitor to type it. The list is synced by the
Screentra Cast server. Players never call Google.

This is a core setting (**System → Google Workspace**), not a signed add-on.
Weather, traffic and the e-sign bridge are packages because they are optional
client widgets or a bridge to another product. Directory lookup is a field type
on the existing interactive forms, and the player route has to live on the
server the kiosk already trusts. Shipping it as a package would also mean it
could not be installed until a release signed it with the add-on key.

## What an administrator configures

1. Open **System**, then expand **Google Workspace**.
2. Enter the Workspace admin email the server will impersonate (domain-wide delegation).
3. Optionally enter a domain (`example.com`) or a customer id. Leave it blank to use the impersonated admin's own customer (`my_customer`).
4. Choose a sync interval. The default is 15 minutes.
5. Upload the service-account JSON key and press **Save**.
6. Press **Test connection**. The page reports how many people were found, or the error Google returned.

The JSON key is encrypted before it is stored (AES-256-GCM). The wrapping key
is `google-directory.key` in the data directory (mode 0600), created the first
time a secret is saved, the same way `signing.key` is created. It is a
different file from the token-signing key, so `--rotate-signing-key` does not
make the Google key unreadable. The API never returns the JSON, or the OAuth
client secret, after they are saved. Only administrators can call
`/api/google-directory`.

Keep `google-directory.key` with the database. A restored database without that
file cannot decrypt the key; upload the JSON again. The file is not an
environment variable and does not belong in a unit file.

**Sign in with Google** in the same System section is not implemented. The client id,
secret and redirect hostname can be saved for later. Google will not accept a
bare IP as an OAuth redirect: the hostname must be a DNS name served over HTTPS.

## Google Cloud and the Admin console

Use a Google Workspace admin account. A consumer Gmail account cannot grant domain-wide delegation.

1. Open [Google Cloud Console](https://console.cloud.google.com/) and create or select a project.
2. **APIs & Services → Library**. Enable **Admin SDK API**.
3. **IAM & Admin → Service accounts → Create service account**. No extra project roles are required for a read-only directory sync.
4. Open the service account → **Keys → Add key → Create new key → JSON**. Download the file. This is the file you upload in Screentra Cast. Do not commit it or paste it into a unit file.
5. Copy the service account's **client id** (a number, on the service account details page; it is also `client_id` inside the JSON). This is not the same as `client_email`.
6. In the Google Admin console go to **Security → Access and data control → API controls → Domain-wide delegation → Add new**.
   - Client ID: the service account client id from the previous step.
   - OAuth scopes: `https://www.googleapis.com/auth/admin.directory.user.readonly`
7. Authorize. Changes can take a few minutes.
8. The admin email you enter in Screentra Cast must be a real Workspace admin (or another user who can list users). The server signs a JWT as the service account and sets that email as the subject.

**Test connection** lists users with that scope, skips suspended and archived accounts, and follows Google's page tokens. It does not write the local list. **Sync now** (and the background job) replaces the local list, so people deleted in Google disappear locally.

If Google returns 403, the usual cause is a missing or mistyped domain-wide delegation scope, or an admin email that cannot read the directory.

## Kiosk forms

1. In **Data Tables**, add a field of type **Directory search box** (the Staff sign-out template already has one), or drop a **Directory search box** widget on an interactive layout and bind it to that field.
2. Optional field settings: include the email in the submission, limit matches to a department or org unit, and require 2 or 3 characters before suggestions appear (the server never returns matches for fewer than 2 characters, and it returns at most 10).
3. Put an **On-screen Keyboard** on the layout. The directory field is a normal text input, so the keyboard types into it and suggestions update as the name grows.
4. Publish the layout and assign it to an adopted player.

The player calls `GET /api/directory/search`. That route accepts only an adopted client's player capability or device token. It returns `name`, plus `email` only when the field is set to include it. A browser without that credential gets 401; a client that has not been adopted gets 403.

Submissions are checked against the synced list. A name that is not in the directory is rejected when the field's suggestions come from the directory. When the field includes email and several people share a display name, the person has to pick a row so the email is unambiguous.

On any other text field, **Fill from directory** can be Email or Department. Those values are filled in only when a person is picked, and only the attributes you mapped are sent to the player. A form whose only field is the name receives nothing else.

**Suggestions from** on the directory field can be the Google directory, today's open entries, or both. Open entries are submissions of this form, or of the sign-in table id you enter, that were collected today and have not been closed. Each suggestion is labelled Directory or Signed in today. Picking an open entry and submitting the form closes that sign-in (turn the checkbox off to keep it open). This source works when Google is not configured.

## Deploying onto an existing 0.1.21-rc.1 server

No release tag and no add-on package are required. There is nothing to sign with the add-on signing key.

1. Build this branch (`cargo build --release --locked --bin screentra-cast`).
2. Install the new `screentra-cast` binary **and** the `static/` tree (the admin page, editor and `player.js` are served from disk, not embedded in the binary).
3. Restart the service. On startup the server applies migration `0017_google_directory` if it is not already recorded. The migration only creates `google_directory_settings` and `google_directory_users`. It does not alter existing tables, so a database that has been migrated can still be opened by 0.1.21-rc.1 (that older binary ignores the new tables).
4. Sign in as an administrator, open **System → Google Workspace**, and run **Test connection**.

Players pick up the new `player.js` from the server (the file is served with `Cache-Control: no-cache`). You do not need to rebuild the player image for the typeahead itself. Do not overwrite uncommitted device-local patches for the "Waiting for display" retry or the client actor wake path; this change does not touch those files.
