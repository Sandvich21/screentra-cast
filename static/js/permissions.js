(function (root) {
  'use strict';

  var state = {
    username: '',
    role: '',
    scopes: [],
    capabilities: [],
    unrestricted: false,
    loaded: false,
  };

  function can(capability) {
    if (!capability) return false;
    if (state.role === 'admin') return true;
    return state.capabilities.indexOf(capability) !== -1;
  }

  function applyNav(doc) {
    var documentRef = doc || (typeof document !== 'undefined' ? document : null);
    if (!documentRef) return;
    var pages = {
      editor: 'viewer',
      approvals: 'viewer',
      'interactive-data': 'data_view',
      'widget-templates': 'viewer',
      schedules: 'viewer',
      displays: 'viewer',
      emergency: 'viewer',
      printers: 'server_admin',
      system: 'viewer',
    };
    Object.keys(pages).forEach(function (page) {
      var link = documentRef.querySelector('.nav-link[data-page="' + page + '"]');
      if (!link) return;
      var allowed = can(pages[page]);
      if (page === 'system' && state.role === 'contributor') allowed = false;
      if (page === 'schedules' && !can('manage_schedules') && state.role === 'contributor') allowed = false;
      if (page === 'approvals') allowed = can('approve_layouts') || can('submit_layout_approval') || can('manage_layouts');
      if (page === 'approvals' && root.ApprovalsPageSettings && root.ApprovalsPageSettings.visible === false) allowed = false;
      if (page === 'emergency' && root.EmergencyPageSettings && root.EmergencyPageSettings.enabled === false) allowed = false;
      link.hidden = !allowed;
      link.style.display = allowed ? '' : 'none';
    });
    var publish = documentRef.getElementById('btn-editor-publish');
    if (publish) {
      var canSubmit = can('publish_layout') || can('submit_layout_approval');
      publish.hidden = !canSubmit;
      publish.disabled = publish.disabled || !canSubmit;
      if (state.role === 'contributor') {
        publish.textContent = 'Submit for approval';
        publish.title = 'Submit this layout for approval. A layout-manager or admin must approve it before players refresh.';
      } else {
        publish.textContent = 'Publish';
        publish.title = 'Save the current layout and tell players to refresh';
      }
    }
    if (typeof root.ScreentraApprovals !== 'undefined' && ScreentraApprovals.applyNav) {
      ScreentraApprovals.applyNav();
    }
    documentRef.querySelectorAll('#btn-assign-layout, [data-assign-layout], button').forEach(function (el) {
      var label = (el.textContent || '').trim();
      if (el.id === 'btn-assign-layout' || label === 'Assign Layout' || label.indexOf('Assign Layout') === 0) {
        var canAssign = can('assign_clients');
        el.hidden = !canAssign;
        if (!canAssign && 'disabled' in el) el.disabled = true;
      }
    });
    documentRef.querySelectorAll('[data-capability]').forEach(function (el) {
      var needed = el.getAttribute('data-capability');
      var allowed = can(needed);
      el.hidden = !allowed;
      if (!allowed && 'disabled' in el) el.disabled = true;
    });
  }

  async function load() {
    try {
      var res = await fetch('/api/me', { credentials: 'same-origin' });
      if (!res.ok) return state;
      var payload = await res.json();
      state.username = payload.username || '';
      state.role = payload.role || '';
      state.scopes = Array.isArray(payload.scopes) ? payload.scopes : [];
      state.capabilities = Array.isArray(payload.capabilities) ? payload.capabilities : [];
      state.unrestricted = !!payload.unrestricted;
      state.approvalsEnabled = payload.approvals_enabled === true;
      state.approvalsVisible = payload.approvals_visible !== false;
      state.loaded = true;
      if (typeof window !== 'undefined') {
        window.ApprovalsPageSettings = {
          enabled: payload.approvals_enabled === true,
          visible: payload.approvals_visible !== false,
          approvals_enabled: payload.approvals_enabled === true,
          approvals_visible: payload.approvals_visible !== false,
        };
      }
      if (typeof window !== 'undefined') {
        window.Auth = window.Auth || {};
        window.Auth.role = state.role;
        window.Auth.capabilities = state.capabilities;
        window.Auth.scopes = state.scopes;
      }
      applyNav();
      if (typeof Editor !== 'undefined' && typeof Editor.refreshApprovalUi === 'function') {
        Editor.refreshApprovalUi();
      }
    } catch (_e) { /* login page or offline */ }
    return state;
  }

  function scopeBadge(scopes) {
    if (!scopes || !scopes.length) return '';
    var text = scopes.map(function (scope) {
      return (scope.type || scope.scope_type) + ':' + (scope.value || '');
    }).join(', ');
    return '<span class="scope-badge" title="Scoped permissions">Scoped: ' + text.replace(/[&<>"']/g, function (c) {
      return ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c];
    }) + '</span>';
  }

  var api = {
    state: state,
    can: can,
    applyNav: applyNav,
    load: load,
    scopeBadge: scopeBadge,
  };
  root.ScreentraPermissions = api;
  if (typeof document !== 'undefined') {
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', function () { load(); });
    } else {
      load();
    }
  }
})(typeof window !== 'undefined' ? window : globalThis);
