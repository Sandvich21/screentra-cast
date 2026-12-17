Screentra Cast

Self-hosted digital signage for physical screens. Design layouts in a browser, schedule them from your own server, and run up to four displays from one Linux player. Players keep showing cached content when the server is unreachable.

Releases · First display · Documentation · Report an issue · Security

From a blank screen to a published layout

Design a layout with media, widgets, and custom fonts. Save it as a reusable template directly in the editor, without editing JSON.

Publish when the layout is ready. You can keep editing while displays show the latest published revision.

Assign the layout to a display in one click, or schedule it for a specific time in three clicks.

Verify playback. Open Connected Clients and select the player to view its proof-of-play report. Request a remote screenshot to inspect what the player is rendering.

What you can do today

Area

Capabilities

Layouts

Visual editing, reusable widgets, custom templates, revision history, and font synchronization

Live information

Google Workspace integration, calendars, news, weather, traffic, and RTSP camera feeds

Interactive displays

Touchscreen kiosks, data tables, offline forms, and a bridge to a separate Screentra E-sign server

Playback

Per-display layout assignments, scheduled content, offline playback, and display sleep

Player management

LAN discovery, six-digit pairing, heartbeats, remote screenshots using Grim, and per-player proof of play

Maintenance

Signed server and player updates, automated backups, and restoration onto a fresh installation

Extensions

Signed add-on packages, including first-party weather, traffic, and camera providers

Planning a deployment? Dashboard accounts currently have administrator access. Assignments are per display. A single device can drive up to four physical displays, but synchronized video walls and virtual displays are unsupported.

How it works

The management server runs the Rust application, serves the web dashboard over HTTPS, and stores application data in PostgreSQL. Uploaded media lives on the server's filesystem.

The Linux player connects to the server, downloads the assigned content, and renders it on the attached displays. Cached content remains available during an outage. Live feeds still depend on their data sources.

For example, one player can show a welcome layout on a lobby screen and a calendar on a second screen. You can schedule a special event on the lobby screen while the calendar stays in place.

Set up your first display

1. Choose a release and hardware

Component

Starting point

Server

Debian 13 on amd64 is the validated platform. Test Ubuntu Server on amd64 in your environment before deployment.

Player

A physical Debian device with a compatible Wayland/DRM graphics stack, Python 3, curl, OpenSSL, and sudo

Displays

One to four physical outputs per player. Start with one connected screen.

Open GitHub Releases and choose a stable release with published installation assets. Read its release notes before installing or upgrading. Reserve nightly builds for testing.

Use the installer commands supplied with your release. For the 0.1.20 series, see the archived server installation and player installation examples. Set RELEASE to the tag you selected before running any download commands. Older examples may pin a different version.

2. Install the management server

Run the release installer on a fresh server with network access, apt, systemd, curl, and sudo. The installer provisions PostgreSQL, a dedicated service account, local TLS certificates, and the screentra-cast-server.service systemd unit.

Open the HTTPS address printed by the installer and create the first administrator account. There is no default administrator password.

To check the service or inspect recent startup messages, run these commands on the server.

sudo systemctl status screentra-cast-server.service
sudo journalctl -u screentra-cast-server.service -n 50 --no-pager

3. Install and pair the player

Use the signed player installer supplied by your server or the matching release bundle. For HTTPS setup, obtain the server's public CA certificate through a trusted channel. Keep the CA private key on the server.

Run the player installer on the device connected to the display. With LAN discovery, select the intended server. On a routed network, set SCREENTRA_SERVER_URL to the server's HTTPS address during installation.

Open Connected Clients in the dashboard. The new player appears as a pending client after its first heartbeat.

Match the six-digit code on the physical screen to the code on the pending client card. If the codes match, select Adopt Client.

Publish a layout and assign it to the display. Check the physical screen, then request a screenshot from the dashboard.

4. Check the installation

Confirm that the player reports a recent heartbeat and that the correct layout appears on each output.

Select the player in Connected Clients and check its proof-of-play report.

Edit a layout without publishing it. Confirm that the display keeps showing the published revision.

During a maintenance window, test cached playback with the server temporarily unreachable. Reconnect and verify that new publications arrive.

Common questions

Where can I see what played yesterday?

Select the player in Connected Clients to open its proof-of-play report. A screenshot shows the current rendered image. It cannot confirm whether the physical panel is powered on.

Can I reuse a design across screens?

Yes. Create a template in the editor and use it as the starting point for new layouts. A library of ready-made templates is planned.

Can I restore a server from backup?

Yes. Automated backups support restoration onto a fresh installation. Before replacing a server, verify that you have the database, uploaded media, client identities, and TLS material needed for recovery. Test the restore before retiring the original server.

Can I turn screens off overnight?

Display sleep is available. Sleep for the player device itself is in development.

Roadmap

These items describe development plans and carry no release dates.

In development — Player device sleep and a bootable installation ISO.

Planned — Email notifications, Microsoft integration, a ready-made template library, and a marketplace for add-ons and integrations.

Under consideration — Android player support.

The current player targets Linux. Windows players and audience analytics are outside the current scope. Content approval workflows and display groups are unavailable today.

Development and support

Path

Contents

src/

Rust management server

static/

Dashboard, previews, player pages, and shared assets

player-client/

Linux player scripts and installer source

addon-host/ and addon-packages/

Add-on runtime and first-party packages

migrations/postgres/

Database migrations

tests/ and tools/

Integration tests, contract tests, and utilities

iso/

Appliance image build materials

docs/

Technical documentation, runbooks, and release notes

For upgrade details, see the changelog and release notes. For a bug report, include the server and player versions, operating system, display configuration, and steps to reproduce. Remove credentials and private data from logs and screenshots.

Report vulnerabilities through the security policy.

License

Screentra Cast is licensed under the GNU General Public License v3.0.
