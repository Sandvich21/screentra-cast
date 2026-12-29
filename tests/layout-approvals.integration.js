#!/usr/bin/env node
const fs = require('fs');
const vm = require('vm');

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

const html = fs.readFileSync('static/index.html', 'utf8');
const editor = fs.readFileSync('static/js/editor.js', 'utf8');
const permissions = fs.readFileSync('static/js/permissions.js', 'utf8');
const approvals = fs.readFileSync('static/js/approvals.js', 'utf8');
const preview = fs.readFileSync('static/js/preview.js', 'utf8');
const api = fs.readFileSync('static/js/api.js', 'utf8');
const app = fs.readFileSync('static/js/app.js', 'utf8');

assert(html.includes('data-page="approvals"'), 'nav includes Approvals');
assert(html.includes('id="page-approvals"'), 'Approvals page exists');
assert(html.includes('id="approvals-list"'), 'Approvals list mount exists');
assert(html.includes('id="approvals-detail"'), 'Approvals detail mount exists');
assert(html.includes('id="layout-approval-settings"'), 'approval settings section exists');
assert(html.includes('id="btn-editor-withdraw-approval"'), 'editor has withdraw control');
assert(html.includes('/js/approvals.js'), 'approvals helper is loaded');
assert(editor.includes('Submit for approval'), 'editor can show Submit for approval');
assert(editor.includes('Pending approval'), 'layout list shows pending approval status');
assert(editor.includes('withdrawCurrentApproval'), 'editor can withdraw a pending request');
assert(api.includes('request_approval') || api.includes('publishLayout'), 'publish API is wired');
assert(preview.includes("params.get('approval')"), 'preview can render an approval snapshot');
assert(preview.includes('signage.adminToken'), 'approval preview sends the admin bearer token');
assert(app.includes("page === 'approvals'"), 'opening Approvals loads the page');
assert(approvals.includes('/api/layouts/approvals'), 'Approvals page reads the approvals API');
assert(approvals.includes('approve_layouts'), 'Approvals page gates on approve_layouts');
assert(approvals.includes('Require approval'), 'settings UI can toggle Require approval');

const sandbox = {
  window: {},
  document: {
    readyState: 'complete',
    querySelector() { return null; },
    querySelectorAll() { return []; },
    getElementById() { return null; },
    addEventListener() {},
  },
  fetch: async () => ({ ok: false }),
  globalThis: {},
};
sandbox.window = sandbox;
sandbox.globalThis = sandbox;
vm.runInNewContext(permissions, sandbox);
vm.runInNewContext(approvals, sandbox);

const perms = sandbox.ScreentraPermissions;
const ui = sandbox.ScreentraApprovals;
assert(ui && typeof ui.canApprove === 'function', 'approvals helper exports canApprove()');

perms.state.role = 'contributor';
perms.state.username = 'casey';
perms.state.capabilities = ['viewer', 'manage_layouts', 'manage_files', 'manage_fonts', 'submit_layout_approval'];
perms.state.loaded = true;
assert(!ui.canApprove(), 'contributor cannot approve');
assert(ui.isContributor(), 'contributor role is detected');

perms.state.role = 'layout-manager';
perms.state.capabilities = ['viewer', 'manage_layouts', 'publish_layout', 'approve_layouts'];
assert(ui.canApprove(), 'layout-manager can approve');

perms.state.role = 'admin';
assert(perms.can('approve_layouts'), 'admin can approve');

const publishBtn = { hidden: true, disabled: true, title: '', textContent: 'Publish' };
sandbox.document.getElementById = (id) => (id === 'btn-editor-publish' ? publishBtn : null);
sandbox.document.querySelector = () => ({ hidden: false, style: {}, querySelector() { return null; }, insertAdjacentHTML() {} });
perms.state.role = 'contributor';
perms.state.capabilities = ['viewer', 'manage_layouts', 'submit_layout_approval'];
perms.applyNav(sandbox.document);
assert(publishBtn.hidden === false, 'contributor sees the submit control');
assert(publishBtn.textContent === 'Submit for approval', 'contributor button label is Submit for approval');

perms.state.role = 'layout-manager';
perms.state.capabilities = ['viewer', 'manage_layouts', 'publish_layout', 'approve_layouts'];
perms.applyNav(sandbox.document);
assert(publishBtn.textContent === 'Publish', 'layout-manager still sees Publish');

console.log('layout approvals UI gating: ok');
