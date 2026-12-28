#!/usr/bin/env node
const fs = require('fs');
const vm = require('vm');

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

const html = fs.readFileSync('static/index.html', 'utf8');
const app = fs.readFileSync('static/js/app.js', 'utf8');
const api = fs.readFileSync('static/js/api.js', 'utf8');
const editor = fs.readFileSync('static/js/editor.js', 'utf8');
const permissions = fs.readFileSync('static/js/permissions.js', 'utf8');
const emergency = fs.readFileSync('static/js/emergency-admin.js', 'utf8');

assert(html.includes('value="contributor"'), 'user editor role dropdown includes contributor');
assert(html.includes('user-new-scopes'), 'create-user form has a scope picker mount');
assert(html.includes('/js/permissions.js'), 'permissions helper is loaded');
assert(app.includes("'contributor'"), 'user list role dropdown includes contributor');
assert(app.includes('scopePickerHtml'), 'user editor renders a scope picker');
assert(app.includes('Scoped:'), 'users list shows a Scoped badge');
assert(app.includes('scopes: readScopes'), 'user save sends scopes');
assert(api.includes('/api/me'), 'UI reads /api/me');
assert(api.includes('/api/scope-catalog'), 'UI reads the scope catalog');
assert(editor.includes("can('publish_layout')"), 'editor hides publish without capability');
assert(emergency.includes("can('control_displays')"), 'emergency controls follow /api/me capabilities');
assert(permissions.includes('/api/me'), 'permissions helper fetches /api/me');
assert(app.includes('ScreentraPermissions.load()'), 'login reloads /api/me so nav gating applies immediately');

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
const perms = sandbox.ScreentraPermissions;
assert(perms && typeof perms.can === 'function', 'permissions helper exports can()');
perms.state.role = 'contributor';
perms.state.capabilities = ['viewer', 'manage_layouts', 'manage_files', 'manage_fonts', 'submit_layout_approval'];
perms.state.loaded = true;
assert(perms.can('manage_layouts'), 'contributor can edit layouts');
assert(!perms.can('publish_layout'), 'contributor cannot publish');
assert(perms.can('submit_layout_approval'), 'contributor can submit layouts for approval');
assert(!perms.can('approve_layouts'), 'contributor cannot approve layouts');
assert(!perms.can('assign_clients'), 'contributor cannot assign layouts');
assert(!perms.can('manage_schedules'), 'contributor cannot change schedules');
assert(!perms.can('control_displays'), 'contributor cannot trigger emergency alerts');
assert(!perms.can('manage_users'), 'contributor cannot manage users');
perms.state.role = 'admin';
assert(perms.can('publish_layout'), 'admin can publish');
const badge = perms.scopeBadge([{ type: 'site', value: 'HQ' }]);
assert(badge.includes('Scoped: site:HQ'), 'scope badge text');

const hidden = [];
const publishBtn = { hidden: false, disabled: false, title: '', textContent: 'Publish' };
sandbox.document.querySelector = (sel) => {
  if (sel.includes('data-page="system"') || sel.includes('data-page="printers"') || sel.includes('data-page="interactive-data"') || sel.includes('data-page="schedules"')) {
    return { hidden: false, style: {}, set hidden(v) { hidden.push(sel); }, get hidden() { return false; } };
  }
  return { hidden: false, style: {} };
};
sandbox.document.getElementById = (id) => (id === 'btn-editor-publish' ? publishBtn : null);
perms.state.role = 'contributor';
perms.state.capabilities = ['viewer', 'manage_layouts', 'manage_files', 'manage_fonts', 'submit_layout_approval'];
perms.applyNav(sandbox.document);
assert(publishBtn.hidden === false, 'contributor submit button stays visible');
assert(publishBtn.textContent === 'Submit for approval', 'contributor sees Submit for approval');
assert(hidden.length >= 1, 'contributor nav hides pages they cannot use');

console.log('scoped permissions UI gating: ok');
