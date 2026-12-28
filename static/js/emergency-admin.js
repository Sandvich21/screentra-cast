(function () {
  'use strict';

  function escapeHtml(value) {
    return String(value == null ? '' : value).replace(/[&<>"']/g, function (c) {
      return ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c];
    });
  }

  function canControl() {
    var role = (window.Auth && Auth.role) || (document.getElementById('account-menu-role') || {}).textContent || '';
    role = String(role).toLowerCase();
    return role.indexOf('admin') !== -1 || role.indexOf('operator') !== -1;
  }

  var EmergencyAdmin = {
    templates: [],
    alerts: { active: [], recent: [], winning: null },
    status: null,
    selectedAlertId: null,

    async load() {
      await this.refresh();
      this.wire();
    },

    wire() {
      var form = document.getElementById('emergency-trigger-form');
      if (form && !form.dataset.wired) {
        form.dataset.wired = '1';
        form.addEventListener('submit', (event) => {
          event.preventDefault();
          this.trigger();
        });
      }
      var picker = document.getElementById('emergency-template');
      if (picker && !picker.dataset.wired) {
        picker.dataset.wired = '1';
        picker.addEventListener('change', () => this.applyTemplate());
      }
      var scope = document.getElementById('emergency-target-scope');
      if (scope && !scope.dataset.wired) {
        scope.dataset.wired = '1';
        scope.addEventListener('change', () => this.syncTargetUi());
      }
      var clearBtn = document.getElementById('emergency-clear-btn');
      if (clearBtn && !clearBtn.dataset.wired) {
        clearBtn.dataset.wired = '1';
        clearBtn.addEventListener('click', () => this.clearSelected());
      }
    },

    async refresh() {
      try {
        this.alerts = await API.listEmergencyAlerts();
        this.templates = this.alerts.templates || [];
        this.renderTemplates();
        this.renderBanner(this.alerts.winning);
        var winning = this.alerts.winning;
        this.selectedAlertId = winning && winning.id ? winning.id : (this.alerts.active[0] && this.alerts.active[0].id) || null;
        if (this.selectedAlertId) {
          this.status = await API.getEmergencyAlertStatus(this.selectedAlertId);
        } else {
          this.status = null;
        }
        this.renderActive();
        this.renderStatus();
        this.syncTargetUi();
        await this.fillClients();
      } catch (error) {
        var el = document.getElementById('emergency-page-error');
        if (el) el.textContent = error.message || 'Could not load emergency alerts';
      }
    },

    renderTemplates() {
      var picker = document.getElementById('emergency-template');
      if (!picker) return;
      var current = picker.value;
      picker.innerHTML = this.templates.map(function (item) {
        return '<option value="' + escapeHtml(item.id) + '">' + escapeHtml(item.title) + '</option>';
      }).join('');
      if (current) picker.value = current;
      this.applyTemplate();
    },

    applyTemplate() {
      var picker = document.getElementById('emergency-template');
      if (!picker) return;
      var template = this.templates.find(function (item) { return item.id === picker.value; });
      if (!template) return;
      var title = document.getElementById('emergency-title');
      var message = document.getElementById('emergency-message');
      var severity = document.getElementById('emergency-severity');
      if (title && !title.dataset.dirty) title.value = template.title;
      if (message && !message.dataset.dirty) message.value = template.message;
      if (severity) severity.value = template.severity;
    },

    syncTargetUi() {
      var scope = document.getElementById('emergency-target-scope');
      var box = document.getElementById('emergency-client-picker');
      if (box) box.hidden = !(scope && scope.value === 'clients');
    },

    async fillClients() {
      var box = document.getElementById('emergency-client-picker');
      if (!box) return;
      try {
        var clients = await API.getClients();
        var list = Array.isArray(clients) ? clients : (clients.clients || []);
        box.innerHTML = list.map(function (client) {
          return '<label class="emergency-client-option"><input type="checkbox" value="' + escapeHtml(client.id) + '"> ' + escapeHtml(client.name || client.id) + '</label>';
        }).join('') || '<span class="text-dim">No clients yet.</span>';
      } catch (_e) {
        box.innerHTML = '<span class="text-dim">Could not load clients.</span>';
      }
    },

    renderBanner(alert) {
      var banner = document.getElementById('emergency-active-banner');
      var text = document.getElementById('emergency-active-banner-text');
      if (!banner) return;
      var on = !!(alert && alert.active !== false && alert.id);
      banner.hidden = !on;
      if (text && on) {
        text.textContent = (alert.title || 'Emergency') + ' is active. Displays show the overlay on the next check-in.';
      }
    },

    renderActive() {
      var host = document.getElementById('emergency-active-summary');
      if (!host) return;
      var winning = this.alerts.winning;
      if (!winning) {
        host.innerHTML = '<p>No emergency alert is active.</p>';
        return;
      }
      host.innerHTML = '<p><strong>' + escapeHtml(winning.title) + '</strong> · ' + escapeHtml(winning.severity) +
        ' · priority ' + escapeHtml(winning.priority) + ' · triggered by ' + escapeHtml(winning.triggered_by || 'unknown') +
        '</p><p>' + escapeHtml(winning.message || '') + '</p>';
    },

    renderStatus() {
      var table = document.getElementById('emergency-status-table');
      if (!table) return;
      var screens = (this.status && this.status.screens) || [];
      if (!screens.length) {
        table.innerHTML = '<p>No targeted screens to show.</p>';
        return;
      }
      table.innerHTML = '<table class="emergency-status-table"><thead><tr><th>Client</th><th>Display</th><th>Status</th><th>Ack</th></tr></thead><tbody>' +
        screens.map(function (row) {
          return '<tr><td>' + escapeHtml(row.client_name || row.client_id) + '</td><td>' + escapeHtml(row.display_label || ('Display ' + row.display_index)) +
            '</td><td><span class="emergency-status-pill emergency-status-' + escapeHtml(row.status) + '">' + escapeHtml(row.status) +
            '</span></td><td>' + escapeHtml(row.ack_state || '—') + '</td></tr>';
        }).join('') + '</tbody></table>';
    },

    async trigger() {
      if (!canControl()) {
        alert('Only admin and operator roles can trigger an emergency alert.');
        return;
      }
      var scope = document.getElementById('emergency-target-scope').value;
      var clientIds = [];
      if (scope === 'clients') {
        document.querySelectorAll('#emergency-client-picker input[type=checkbox]:checked').forEach(function (input) {
          clientIds.push(input.value);
        });
      }
      var expires = document.getElementById('emergency-expires').value;
      var payload = {
        template: document.getElementById('emergency-template').value,
        title: document.getElementById('emergency-title').value,
        message: document.getElementById('emergency-message').value,
        severity: document.getElementById('emergency-severity').value,
        target_scope: scope,
        client_ids: clientIds,
        expires_at: expires ? new Date(expires).toISOString() : null,
      };
      try {
        await API.triggerEmergencyAlert(payload);
        await this.refresh();
      } catch (error) {
        alert('Could not trigger alert: ' + error.message);
      }
    },

    async clearSelected() {
      if (!this.selectedAlertId) return;
      if (!canControl()) {
        alert('Only admin and operator roles can clear an emergency alert.');
        return;
      }
      if (!window.confirm('Clear the active emergency alert? Displays will remove the overlay on the next check-in.')) {
        return;
      }
      try {
        await API.clearEmergencyAlert(this.selectedAlertId);
        await this.refresh();
      } catch (error) {
        alert('Could not clear alert: ' + error.message);
      }
    },
  };

  window.EmergencyAdmin = EmergencyAdmin;
  window.emergencyStatusPill = function (status) {
    return '<span class="emergency-status-pill emergency-status-' + escapeHtml(status) + '">' + escapeHtml(status) + '</span>';
  };
})();
