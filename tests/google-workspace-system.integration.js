#!/usr/bin/env node
'use strict';
// Google Workspace directory settings moved from a standalone sidebar page into
// System. Legacy hashes and page= query values still open that section.
const fs = require('fs');
const path = require('path');
const root = path.join(__dirname, '..');
function read(rel) { return fs.readFileSync(path.join(root, rel), 'utf8'); }
function assert(cond, msg) { if (!cond) { console.error(msg); process.exit(1); } }

const index = read('static/index.html');
assert(!index.includes('data-page="google-directory"'), 'Google Workspace sidebar item should be removed');
assert(!index.includes('id="page-google-directory"'), 'standalone Google Workspace page should be removed');
assert(index.includes('data-page="system"'), 'System nav remains');
assert(index.includes('id="vars-google-workspace"'), 'System page has a Google Workspace section');
assert(index.includes('id="google-directory-root"'), 'Google Workspace controls still mount on a root node');
assert(index.includes('google-directory-admin.js?v=20261226-gdir-system'), 'google directory cache bust');
assert(index.includes('app.js?v=20261231-line-shape-safe-snap-label-code'), 'app.js cache bust');
assert(index.includes('data-tables.js?v=20261226-gdir-system'), 'data tables cache bust');
assert(index.includes('main.css?v=20261230-emergency-page'), 'main.css cache bust');

const admin = read('static/js/google-directory-admin.js');
assert(admin.includes("document.getElementById('google-directory-root')"), 'admin UI still targets google-directory-root');
assert(admin.includes('/api/google-directory'), 'directory settings API unchanged');
assert(admin.includes('/api/google-directory/test'), 'test connection API unchanged');
assert(admin.includes('/api/google-directory/sync'), 'sync API unchanged');
assert(admin.includes('id="gd-save"'), 'save control remains');
assert(admin.includes('id="gd-test"'), 'test connection control remains');
assert(admin.includes('id="gd-sync"'), 'sync now control remains');
assert(admin.includes('id="gd-oauth-id"'), 'OAuth client id remains');
assert(admin.includes('id="gd-oauth-secret"'), 'OAuth client secret remains');
assert(admin.includes('id="gd-oauth-host"'), 'OAuth redirect hostname remains');
assert(admin.includes('Last sync'), 'sync status remains');
assert(admin.includes('isLoaded'), 'reload guard keeps unsaved System form edits');

const app = read('static/js/app.js');
assert(app.includes("hash === 'labels'"), 'legacy labels hash redirect stays');
assert(app.includes("page === 'labels'"), 'legacy labels page redirect stays');
assert(app.includes("isGoogleWorkspaceRoute"), 'legacy Google Workspace route helper');
assert(app.includes("'google-directory'"), 'legacy google-directory key');
assert(app.includes("'google-workspace'"), 'legacy google-workspace key');
assert(app.includes('openGoogleWorkspaceSettings'), 'legacy links open System Google Workspace');
assert(app.includes('applyLegacyDashboardRoutes'), 'legacy Google Workspace links reapply after sign-in');
assert(app.includes('vars-google-workspace'), 'System Google Workspace section is revealed');
assert(!app.includes("page === 'google-directory' && window.GoogleDirectoryAdmin"), 'standalone Google Workspace page load is gone');
assert(app.includes('wireGoogleWorkspaceSection'), 'System page wires the Google Workspace section');

const tables = read('static/js/data-tables.js');
assert(tables.includes('System → Google Workspace'), 'directory field help points at System');

console.log('google-workspace-system.integration.js ok');
