#!/usr/bin/env node
'use strict';
// Approvals nav visibility, deep-link/last-page fallback, and cache bust.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const index = fs.readFileSync(path.join(root, 'static/index.html'), 'utf8');
const app = fs.readFileSync(path.join(root, 'static/js/app.js'), 'utf8');
const permissions = fs.readFileSync(path.join(root, 'static/js/permissions.js'), 'utf8');
const approvals = fs.readFileSync(path.join(root, 'static/js/approvals.js'), 'utf8');

assert(index.includes('data-page="approvals"'), 'nav includes Approvals');
assert(index.includes('id="page-approvals"'), 'Approvals page exists');
assert(index.includes('id="layout-approval-settings"'), 'approval settings card stays on System');
assert(index.includes('permissions.js?v=20270101-approvals-nav'), 'permissions.js cache bust');
assert(index.includes('approvals.js?v=20270101-approvals-nav'), 'approvals.js cache bust');
assert(index.includes('app.js?v=20270101-approvals-nav-code-aspect'), 'app.js cache bust');
assert(index.includes('editor.js?v=20270101-approvals-nav-code-aspect'), 'editor.js cache bust');

assert.match(app, /approvalsPageVisible/);
assert.match(app, /applyApprovalsPageVisibility/);
assert.match(app, /openApprovalsRoute/);
assert.match(app, /restoreApprovalsRoute/);
assert.match(app, /signage\.lastPage/);
assert.match(app, /openDefaultPage/);
assert.match(permissions, /ApprovalsPageSettings/);
assert.match(permissions, /approvals_visible/);
assert.match(approvals, /refreshVisibility/);
assert.match(approvals, /fallbackPage/);
assert.match(approvals, /\/api\/me/);

function navLink(page) {
  return {
    hidden: false,
    style: { display: '' },
    classList: { contains: () => false },
    dataset: { page },
    querySelector() { return null; },
    insertAdjacentHTML() {},
  };
}

const approvalsLink = navLink('approvals');
const sandbox = {
  window: {},
  document: {
    readyState: 'complete',
    querySelector(sel) {
      if (sel === '.nav-link[data-page="approvals"]') return approvalsLink;
      return { hidden: false, style: {}, disabled: false, textContent: '', title: '', querySelector() { return null; }, insertAdjacentHTML() {} };
    },
    querySelectorAll() { return []; },
    getElementById() { return null; },
    addEventListener() {},
  },
  fetch: async () => ({ ok: false }),
};
sandbox.window = sandbox;
vm.createContext(sandbox);
vm.runInContext(permissions, sandbox);
vm.runInContext(approvals, sandbox);

sandbox.ScreentraPermissions.state.role = 'admin';
sandbox.ScreentraPermissions.state.capabilities = [];
sandbox.ApprovalsPageSettings = { enabled: false, visible: false, approvals_enabled: false, approvals_visible: false };
sandbox.ScreentraPermissions.applyNav(sandbox.document);
assert.strictEqual(approvalsLink.hidden, true, 'nav hidden when approvals are not visible');
assert.strictEqual(approvalsLink.style.display, 'none');
assert.strictEqual(sandbox.ScreentraApprovals.pageVisible(), false);
assert.strictEqual(sandbox.ScreentraApprovals.fallbackPage('approvals'), 'editor', 'hidden approvals falls back to editor');
assert.strictEqual(sandbox.ScreentraApprovals.fallbackPage('system'), 'system', 'other pages are unchanged');

sandbox.ApprovalsPageSettings = { enabled: true, visible: true, approvals_enabled: true, approvals_visible: true };
approvalsLink.hidden = true;
approvalsLink.style.display = 'none';
sandbox.ScreentraPermissions.applyNav(sandbox.document);
assert.strictEqual(approvalsLink.hidden, false, 'nav shown when approvals are visible');
assert.strictEqual(sandbox.ScreentraApprovals.fallbackPage('approvals'), 'approvals');

sandbox.ScreentraApprovals.applyVisibility({ approvals_enabled: true, approvals_visible: false });
assert.strictEqual(sandbox.ApprovalsPageSettings.visible, false);
assert.strictEqual(approvalsLink.hidden, true, 'applyVisibility hides the nav');
assert.match(app, /window\.App = App/);
assert.match(approvals, /page-approvals/);
assert.match(approvals, /data-page="editor"/);

sandbox.ScreentraPermissions.state.role = 'viewer';
sandbox.ScreentraPermissions.state.capabilities = ['viewer'];
sandbox.ScreentraApprovals.applyVisibility({ approvals_enabled: true, approvals_visible: true });
assert.strictEqual(approvalsLink.hidden, true, 'viewer still cannot see Approvals');

console.log('approvals page visibility integration: nav hide, fallback, and cache bust are wired');
