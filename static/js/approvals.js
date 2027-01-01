(function (root) {
  'use strict';

  var state = {
    requests: [],
    selectedId: null,
    detail: null,
    pendingCount: 0,
    settings: [],
    catalog: { sites: [], buildings: [], clients: [], folders: [] },
  };

  function esc(value) {
    return String(value == null ? '' : value).replace(/[&<>"']/g, function (ch) {
      return ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[ch];
    });
  }

  function canApprove() {
    return !!(root.ScreentraPermissions && ScreentraPermissions.can('approve_layouts'));
  }

  function isContributor() {
    return !!(root.ScreentraPermissions && ScreentraPermissions.state.role === 'contributor');
  }

  async function readJson(res) {
    var body = {};
    try { body = await res.json(); } catch (_e) { body = {}; }
    if (!res.ok) {
      var message = body.error || body.message || ('Request failed (HTTP ' + res.status + ')');
      throw new Error(typeof message === 'string' ? message : JSON.stringify(message));
    }
    return body;
  }

  async function listApprovals(status) {
    var url = '/api/layouts/approvals' + (status ? ('?status=' + encodeURIComponent(status)) : '');
    var res = await fetch(url, { credentials: 'same-origin' });
    return readJson(res);
  }

  async function getApproval(id) {
    var res = await fetch('/api/layouts/approvals/' + encodeURIComponent(id), { credentials: 'same-origin' });
    return readJson(res);
  }

  async function postApproval(id, action, payload) {
    var res = await fetch('/api/layouts/approvals/' + encodeURIComponent(id) + '/' + action, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(payload || {}),
    });
    return readJson(res);
  }

  function badgeHtml(count) {
    if (!count) return '';
    return '<span class="nav-badge" id="approvals-nav-badge">' + esc(count) + '</span>';
  }

  function updateNavBadge(count) {
    state.pendingCount = count || 0;
    var link = document.querySelector('.nav-link[data-page="approvals"]');
    if (!link) return;
    var existing = link.querySelector('.nav-badge');
    if (existing) existing.remove();
    if (canApprove() && state.pendingCount > 0) {
      link.insertAdjacentHTML('beforeend', badgeHtml(state.pendingCount));
    }
  }

  function pageVisible() {
    return !(root.ApprovalsPageSettings && root.ApprovalsPageSettings.visible === false);
  }

  function fallbackPage(currentPage) {
    if (currentPage === 'approvals' && !pageVisible()) return 'editor';
    return currentPage;
  }

  function applyNav() {
    var link = document.querySelector('.nav-link[data-page="approvals"]');
    if (!link) return;
    var allowed = pageVisible() && (canApprove() || isContributor() || (root.ScreentraPermissions && ScreentraPermissions.can('manage_layouts')));
    link.hidden = !allowed;
    link.style.display = allowed ? '' : 'none';
  }

  function applyVisibility(payload) {
    var enabled = !!(payload && (payload.approvals_enabled === true || payload.enabled === true));
    var visible = !(payload && (payload.approvals_visible === false || payload.visible === false));
    root.ApprovalsPageSettings = {
      enabled: enabled,
      visible: visible,
      approvals_enabled: enabled,
      approvals_visible: visible,
    };
    if (root.ScreentraPermissions && ScreentraPermissions.state) {
      ScreentraPermissions.state.approvalsEnabled = enabled;
      ScreentraPermissions.state.approvalsVisible = visible;
    }
    applyNav();
    if (root.ScreentraPermissions && typeof ScreentraPermissions.applyNav === 'function') {
      ScreentraPermissions.applyNav();
    }
    if (!visible) {
      var approvalsPane = typeof document !== 'undefined' ? document.getElementById('page-approvals') : null;
      var approvalsNav = typeof document !== 'undefined' ? document.querySelector('.nav-link[data-page="approvals"]') : null;
      var onApprovals = (approvalsPane && approvalsPane.classList.contains('active'))
        || (approvalsNav && approvalsNav.classList.contains('active'));
      if (onApprovals) {
        var home = document.querySelector('.nav-link[data-page="editor"]');
        if (home) home.click();
      }
    }
    return root.ApprovalsPageSettings;
  }

  async function refreshVisibility() {
    try {
      var res = await fetch('/api/me', { credentials: 'same-origin' });
      if (!res.ok) return root.ApprovalsPageSettings || null;
      var payload = await res.json();
      return applyVisibility(payload);
    } catch (_e) {
      return root.ApprovalsPageSettings || null;
    }
  }

  function statusLabel(status) {
    return String(status || '').replace(/^\w/, function (ch) { return ch.toUpperCase(); });
  }

  function renderList() {
    var list = document.getElementById('approvals-list');
    if (!list) return;
    if (!state.requests.length) {
      list.innerHTML = '<p class="approvals-empty">No approval requests in this view.</p>';
      return;
    }
    list.innerHTML = state.requests.map(function (request) {
      var active = request.id === state.selectedId ? ' active' : '';
      return '<button type="button" class="approvals-row' + active + '" data-approval-id="' + esc(request.id) + '">'
        + '<strong>' + esc(request.layout_id) + '</strong>'
        + '<span>' + esc(request.submitted_by) + ' · ' + esc(statusLabel(request.status)) + '</span>'
        + '<small>' + esc(request.submitted_at || '') + '</small>'
        + '</button>';
    }).join('');
    list.querySelectorAll('[data-approval-id]').forEach(function (button) {
      button.onclick = function () { openDetail(button.getAttribute('data-approval-id')); };
    });
  }

  function diffSummary(diff) {
    if (!diff) return 'No published revision yet.';
    var added = (diff.added || []).length;
    var removed = (diff.removed || []).length;
    var changed = (diff.changed || []).length;
    var settings = (diff.settings || []).join(', ');
    return added + ' added, ' + removed + ' removed, ' + changed + ' changed'
      + (settings ? ('; settings: ' + settings) : '');
  }

  function renderDetail() {
    var panel = document.getElementById('approvals-detail');
    if (!panel) return;
    var detail = state.detail;
    if (!detail || !detail.request) {
      panel.innerHTML = '<p class="approvals-empty">Select a request to review the submitted snapshot.</p>';
      return;
    }
    var request = detail.request;
    var pending = request.status === 'pending';
    var self = root.ScreentraPermissions && ScreentraPermissions.state.username === request.submitted_by;
    var admin = root.ScreentraPermissions && ScreentraPermissions.state.role === 'admin';
    var canDecide = pending && canApprove() && (admin || !self);
    var canWithdraw = pending && root.ScreentraPermissions && ScreentraPermissions.state.username === request.submitted_by;
    panel.innerHTML = ''
      + '<div class="approvals-detail-header">'
      + '<h3>' + esc(request.layout_id) + '</h3>'
      + '<span class="approval-status-pill">' + esc(statusLabel(request.status)) + '</span>'
      + '</div>'
      + '<p>Submitted by <strong>' + esc(request.submitted_by) + '</strong> at ' + esc(request.submitted_at) + '</p>'
      + (request.note ? ('<p>Note: ' + esc(request.note) + '</p>') : '')
      + (detail.layout_changed ? '<p class="approvals-warning">The draft changed after this request was submitted. Approving publishes the submitted snapshot.</p>' : '')
      + '<p>Versus published: ' + esc(diffSummary(detail.diff)) + '</p>'
      + '<p>Publish window: ' + esc((detail.summary && detail.summary.publish_at) || 'none')
      + ' → ' + esc((detail.summary && detail.summary.expires_at) || 'none') + '</p>'
      + '<iframe class="approvals-preview" title="Snapshot preview" src="/preview.html?approval=' + encodeURIComponent(request.id) + '&preview=1"></iframe>'
      + (canDecide
        ? ('<div class="approvals-actions">'
          + '<button type="button" class="btn btn-primary" id="btn-approval-approve">Approve and publish</button>'
          + '<label>Reject comment<textarea id="approval-reject-comment" class="text-input" rows="3" placeholder="Required to reject"></textarea></label>'
          + '<button type="button" class="btn btn-danger" id="btn-approval-reject">Reject</button>'
          + '</div>')
        : '')
      + (pending && canApprove() && self && !admin
        ? '<p class="approvals-warning">You cannot approve your own request.</p>'
        : '')
      + (canWithdraw ? '<button type="button" class="btn btn-secondary" id="btn-approval-withdraw">Withdraw request</button>' : '')
      + (request.comment ? ('<p>Decision comment: ' + esc(request.comment) + '</p>') : '')
      + '<div id="approvals-detail-status" class="approvals-status" role="status"></div>';
    var approveBtn = document.getElementById('btn-approval-approve');
    if (approveBtn) approveBtn.onclick = function () { decide('approve'); };
    var rejectBtn = document.getElementById('btn-approval-reject');
    if (rejectBtn) rejectBtn.onclick = function () { decide('reject'); };
    var withdrawBtn = document.getElementById('btn-approval-withdraw');
    if (withdrawBtn) withdrawBtn.onclick = function () { decide('withdraw'); };
  }

  async function openDetail(id) {
    state.selectedId = id;
    renderList();
    try {
      state.detail = await getApproval(id);
      renderDetail();
    } catch (error) {
      var panel = document.getElementById('approvals-detail');
      if (panel) panel.innerHTML = '<p class="approvals-empty">' + esc(error.message) + '</p>';
    }
  }

  async function decide(action) {
    var statusEl = document.getElementById('approvals-detail-status');
    try {
      if (action === 'reject') {
        var comment = (document.getElementById('approval-reject-comment') || {}).value || '';
        if (!comment.trim()) throw new Error('Reject requires a comment');
        await postApproval(state.selectedId, 'reject', { comment: comment.trim() });
      } else if (action === 'withdraw') {
        await postApproval(state.selectedId, 'withdraw', {});
      } else {
        await postApproval(state.selectedId, 'approve', {});
      }
      if (statusEl) statusEl.textContent = action === 'approve' ? 'Approved and published.' : (action === 'reject' ? 'Rejected.' : 'Withdrawn.');
      await loadPage();
    } catch (error) {
      if (statusEl) statusEl.textContent = error.message;
    }
  }

  async function loadPage() {
    await refreshVisibility();
    applyNav();
    var filter = document.getElementById('approvals-status-filter');
    var status = filter ? filter.value : 'pending';
    try {
      var payload = await listApprovals(status === 'all' ? '' : status);
      state.requests = payload.requests || [];
      updateNavBadge(payload.pending_count || state.requests.filter(function (item) { return item.status === 'pending'; }).length);
      if (state.selectedId && !state.requests.some(function (item) { return item.id === state.selectedId; })) {
        state.selectedId = state.requests[0] ? state.requests[0].id : null;
      }
      if (!state.selectedId && state.requests[0]) state.selectedId = state.requests[0].id;
      renderList();
      if (state.selectedId) await openDetail(state.selectedId);
      else renderDetail();
    } catch (error) {
      var list = document.getElementById('approvals-list');
      if (list) list.innerHTML = '<p class="approvals-empty">' + esc(error.message) + '</p>';
    }
  }

  async function refreshBadge() {
    await refreshVisibility();
    if (!canApprove() && !isContributor()) return;
    try {
      var payload = await listApprovals('pending');
      updateNavBadge(payload.pending_count || 0);
    } catch (_e) { /* signed out */ }
  }

  function settingRow(setting, index) {
    return '<div class="approval-setting-row" data-setting-index="' + index + '">'
      + '<select class="select approval-setting-type">'
      + ['global', 'site', 'building', 'layout_folder', 'client'].map(function (type) {
        return '<option value="' + type + '"' + (setting.scope_type === type ? ' selected' : '') + '>' + type + '</option>';
      }).join('')
      + '</select>'
      + '<input class="text-input approval-setting-value" value="' + esc(setting.scope_value || '') + '" placeholder="value or * for global">'
      + '<label><input type="checkbox" class="approval-setting-required"' + (setting.require_approval ? ' checked' : '') + '> Require approval</label>'
      + '<button type="button" class="btn btn-secondary btn-sm approval-setting-remove">Remove</button>'
      + '</div>';
  }

  function renderSettings() {
    var mount = document.getElementById('layout-approval-settings');
    if (!mount) return;
    var admin = root.ScreentraPermissions && ScreentraPermissions.state.role === 'admin';
    mount.hidden = !admin;
    if (!admin) return;
    var rows = state.settings.length ? state.settings : [{ scope_type: 'global', scope_value: '*', require_approval: false }];
    mount.innerHTML = '<h3>Layout approvals</h3>'
      + '<p>Require approval globally, or for a site, building, folder, or client. Matching is OR: any matching rule queues publish for non-admin publishers. Contributors always submit for approval.</p>'
      + '<div id="layout-approval-settings-rows">' + rows.map(settingRow).join('') + '</div>'
      + '<div class="approvals-actions">'
      + '<button type="button" class="btn btn-secondary" id="btn-approval-setting-add">Add rule</button>'
      + '<button type="button" class="btn btn-primary" id="btn-approval-settings-save">Save approval settings</button>'
      + '<span id="layout-approval-settings-status"></span>'
      + '</div>';
    mount.querySelector('#btn-approval-setting-add').onclick = function () {
      state.settings = readSettingsFromDom();
      state.settings.push({ scope_type: 'site', scope_value: '', require_approval: true });
      renderSettings();
    };
    mount.querySelector('#btn-approval-settings-save').onclick = saveSettings;
    mount.querySelectorAll('.approval-setting-remove').forEach(function (button) {
      button.onclick = function () {
        var row = button.closest('[data-setting-index]');
        var index = Number(row.getAttribute('data-setting-index'));
        state.settings = readSettingsFromDom().filter(function (_item, i) { return i !== index; });
        renderSettings();
      };
    });
  }

  function readSettingsFromDom() {
    return Array.prototype.map.call(document.querySelectorAll('#layout-approval-settings-rows .approval-setting-row'), function (row) {
      return {
        scope_type: row.querySelector('.approval-setting-type').value,
        scope_value: row.querySelector('.approval-setting-value').value,
        require_approval: row.querySelector('.approval-setting-required').checked,
      };
    });
  }

  async function loadSettings() {
    var mount = document.getElementById('layout-approval-settings');
    if (!mount) return;
    if (!(root.ScreentraPermissions && ScreentraPermissions.state.role === 'admin')) {
      mount.hidden = true;
      return;
    }
    try {
      var res = await fetch('/api/layouts/approval-settings', { credentials: 'same-origin' });
      var payload = await readJson(res);
      state.settings = payload.settings || [];
      renderSettings();
    } catch (error) {
      mount.hidden = false;
      mount.innerHTML = '<p>' + esc(error.message) + '</p>';
    }
  }

  async function saveSettings() {
    var statusEl = document.getElementById('layout-approval-settings-status');
    try {
      var res = await fetch('/api/layouts/approval-settings', {
        method: 'PUT',
        credentials: 'same-origin',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ settings: readSettingsFromDom() }),
      });
      var payload = await readJson(res);
      state.settings = payload.settings || [];
      if (statusEl) statusEl.textContent = 'Saved.';
      renderSettings();
      await refreshVisibility();
    } catch (error) {
      if (statusEl) statusEl.textContent = error.message;
    }
  }

  async function pendingByLayout() {
    try {
      var payload = await listApprovals('pending');
      var map = {};
      (payload.requests || []).forEach(function (request) {
        map[request.layout_id] = request;
      });
      return map;
    } catch (_e) {
      return {};
    }
  }

  var api = {
    state: state,
    loadPage: loadPage,
    loadSettings: loadSettings,
    refreshBadge: refreshBadge,
    applyNav: applyNav,
    applyVisibility: applyVisibility,
    refreshVisibility: refreshVisibility,
    pageVisible: pageVisible,
    fallbackPage: fallbackPage,
    pendingByLayout: pendingByLayout,
    canApprove: canApprove,
    isContributor: isContributor,
  };
  root.ScreentraApprovals = api;
})(typeof window !== 'undefined' ? window : globalThis);
