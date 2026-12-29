(function () {
  'use strict';

  function escapeHtml(value) {
    return String(value == null ? '' : value).replace(/[&<>"']/g, function (c) {
      return ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c];
    });
  }

  function currentRole() {
    var role = (window.Auth && Auth.role) || (document.getElementById('account-menu-role') || {}).textContent || '';
    return String(role).toLowerCase();
  }

  async function resolveRole() {
    try {
      if (window.API && typeof API.getAccount === 'function') {
        var account = await API.getAccount();
        if (account && account.role) {
          var roleEl = document.getElementById('account-menu-role');
          var nameEl = document.getElementById('account-menu-name');
          if (roleEl) roleEl.textContent = account.role;
          if (nameEl && account.username) nameEl.textContent = account.username;
          return String(account.role).toLowerCase();
        }
      }
    } catch (_e) { /* fall back to the cached label */ }
    return currentRole();
  }

  function canControl() {
    if (window.ScreentraPermissions && typeof ScreentraPermissions.can === 'function' && ScreentraPermissions.state.loaded) {
      return ScreentraPermissions.can('control_displays');
    }
    var role = currentRole();
    return role.indexOf('admin') !== -1 || role.indexOf('operator') !== -1;
  }

  function isAdmin() {
    return currentRole().indexOf('admin') !== -1;
  }

  function alertSourceLabel(alert) {
    if (!alert) return 'unknown';
    if (alert.source === 'webhook') return alert.triggered_by || 'webhook';
    if (alert.source === 'manual') return 'manual';
    if (alert.source === 'cap' || alert.source === 'nws') {
      return 'CAP: ' + (alert.triggered_by || 'feed');
    }
    return alert.source || alert.triggered_by || 'unknown';
  }

  function curlExample() {
    return [
      'TIMESTAMP=$(date +%s)',
      'NONCE=$(openssl rand -hex 16)',
      'BODY=\'{"action":"trigger","template":"lockdown","external_id":"panel-1"}\'',
      'SIG=$(printf \'%s.%s.%s\' "$TIMESTAMP" "$NONCE" "$BODY" | openssl dgst -sha256 -hmac "$SECRET" | awk \'{print $2}\')',
      'curl -sS -X POST "$SERVER/api/emergency/webhook/$WEBHOOK_ID" \\',
      '  -H "Content-Type: application/json" \\',
      '  -H "X-Screentra-Timestamp: $TIMESTAMP" \\',
      '  -H "X-Screentra-Nonce: $NONCE" \\',
      '  -H "X-Screentra-Signature: sha256=$SIG" \\',
      '  --data "$BODY"',
    ].join('\n');
  }

  function pythonExample() {
    return [
      'import hashlib, hmac, json, os, time, urllib.request, uuid',
      'secret = os.environ["SECRET"].encode()',
      'webhook_id = os.environ["WEBHOOK_ID"]',
      'server = os.environ["SERVER"].rstrip("/")',
      'body = json.dumps({"action": "trigger", "template": "lockdown", "external_id": "panel-1"}, separators=(",", ":")).encode()',
      'timestamp = str(int(time.time()))',
      'nonce = uuid.uuid4().hex',
      'signed = timestamp.encode() + b"." + nonce.encode() + b"." + body',
      'signature = hmac.new(secret, signed, hashlib.sha256).hexdigest()',
      'req = urllib.request.Request(',
      '    server + "/api/emergency/webhook/" + webhook_id,',
      '    data=body,',
      '    headers={',
      '        "Content-Type": "application/json",',
      '        "X-Screentra-Timestamp": timestamp,',
      '        "X-Screentra-Nonce": nonce,',
      '        "X-Screentra-Signature": "sha256=" + signature,',
      '    },',
      '    method="POST",',
      ')',
      'print(urllib.request.urlopen(req).read().decode())',
    ].join('\n');
  }

  async function copyText(value) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(value);
      return;
    }
    var area = document.createElement('textarea');
    area.value = value;
    document.body.appendChild(area);
    area.select();
    document.execCommand('copy');
    area.remove();
  }

  var EmergencyAdmin = {
    templates: [],
    alerts: { active: [], recent: [], winning: null },
    status: null,
    selectedAlertId: null,
    webhooks: [],
    capFeeds: [],
    capStatus: null,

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
      var webhookForm = document.getElementById('emergency-webhook-form');
      if (webhookForm && !webhookForm.dataset.wired) {
        webhookForm.dataset.wired = '1';
        webhookForm.addEventListener('submit', (event) => {
          event.preventDefault();
          this.createWebhook();
        });
      }
      var webhookScope = document.getElementById('emergency-webhook-scope');
      if (webhookScope && !webhookScope.dataset.wired) {
        webhookScope.dataset.wired = '1';
        webhookScope.addEventListener('change', () => this.syncWebhookTargetUi());
      }
      var copyCurl = document.getElementById('emergency-webhook-copy-curl');
      if (copyCurl && !copyCurl.dataset.wired) {
        copyCurl.dataset.wired = '1';
        copyCurl.addEventListener('click', () => copyText(curlExample()));
      }
      var copyPython = document.getElementById('emergency-webhook-copy-python');
      if (copyPython && !copyPython.dataset.wired) {
        copyPython.dataset.wired = '1';
        copyPython.addEventListener('click', () => copyText(pythonExample()));
      }
      var copySecret = document.getElementById('emergency-webhook-secret-copy');
      if (copySecret && !copySecret.dataset.wired) {
        copySecret.dataset.wired = '1';
        copySecret.addEventListener('click', () => {
          var value = document.getElementById('emergency-webhook-secret-value');
          copyText(value ? value.textContent : '');
        });
      }
      var capForm = document.getElementById('emergency-cap-form');
      if (capForm && !capForm.dataset.wired) {
        capForm.dataset.wired = '1';
        capForm.addEventListener('submit', (event) => {
          event.preventDefault();
          this.saveCapFeed();
        });
      }
      var capKind = document.getElementById('emergency-cap-kind');
      if (capKind && !capKind.dataset.wired) {
        capKind.dataset.wired = '1';
        capKind.addEventListener('change', () => this.syncCapKindUi());
      }
      var capReset = document.getElementById('emergency-cap-reset-btn');
      if (capReset && !capReset.dataset.wired) {
        capReset.dataset.wired = '1';
        capReset.addEventListener('click', () => this.resetCapForm());
      }
      var closeSecret = document.getElementById('emergency-webhook-secret-close');
      if (closeSecret && !closeSecret.dataset.wired) {
        closeSecret.dataset.wired = '1';
        closeSecret.addEventListener('click', () => this.hideSecret());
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
        this.renderAlerts();
        this.syncTargetUi();
        await this.fillClients();
        await this.refreshWebhooks();
        await this.refreshCapFeeds();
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
      var webhookTemplates = document.getElementById('emergency-webhook-templates');
      if (webhookTemplates) {
        webhookTemplates.innerHTML = this.templates.map(function (item) {
          return '<option value="' + escapeHtml(item.id) + '">' + escapeHtml(item.title) + '</option>';
        }).join('');
      }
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
      var tagWrap = document.getElementById('emergency-tag-target-wrap');
      if (tagWrap) tagWrap.hidden = !(scope && (scope.value === 'site' || scope.value === 'building'));
    },

    syncCapKindUi() {
      var kind = document.getElementById('emergency-cap-kind');
      var nws = document.getElementById('emergency-cap-nws-fields');
      if (nws) nws.hidden = !(kind && kind.value === 'nws');
    },

    syncWebhookTargetUi() {
      var scope = document.getElementById('emergency-webhook-scope');
      var box = document.getElementById('emergency-webhook-client-picker');
      if (box) box.hidden = !(scope && scope.value === 'clients');
    },

    async fillClients() {
      var boxes = [
        document.getElementById('emergency-client-picker'),
        document.getElementById('emergency-webhook-client-picker'),
      ];
      try {
        var clients = await API.getClients();
        var list = Array.isArray(clients) ? clients : (clients.clients || []);
        var html = list.map(function (client) {
          return '<label class="emergency-client-option"><input type="checkbox" value="' + escapeHtml(client.id) + '"> ' + escapeHtml(client.name || client.id) + '</label>';
        }).join('') || '<span class="text-dim">No clients yet.</span>';
        boxes.forEach(function (box) { if (box) box.innerHTML = html; });
      } catch (_e) {
        boxes.forEach(function (box) { if (box) box.innerHTML = '<span class="text-dim">Could not load clients.</span>'; });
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
        ' · priority ' + escapeHtml(winning.priority) + ' · source <span class="emergency-source-pill">' +
        escapeHtml(alertSourceLabel(winning)) + '</span> · triggered by ' + escapeHtml(winning.triggered_by || 'unknown') +
        '</p><p>' + escapeHtml(winning.message || '') + '</p>';
    },

    renderStatus() {
      var table = document.getElementById('emergency-status-table');
      if (!table) return;
      var screens = (this.status && this.status.screens) || [];
      var alert = this.status && this.status.alert;
      var sourceLine = alert
        ? '<p>Source: <span class="emergency-source-pill">' + escapeHtml(alertSourceLabel(alert)) + '</span></p>'
        : '';
      if (!screens.length) {
        table.innerHTML = sourceLine + '<p>No targeted screens to show.</p>';
        return;
      }
      table.innerHTML = sourceLine + '<table class="emergency-status-table"><thead><tr><th>Client</th><th>Display</th><th>Status</th><th>Ack</th></tr></thead><tbody>' +
        screens.map(function (row) {
          return '<tr><td>' + escapeHtml(row.client_name || row.client_id) + '</td><td>' + escapeHtml(row.display_label || ('Display ' + row.display_index)) +
            '</td><td><span class="emergency-status-pill emergency-status-' + escapeHtml(row.status) + '">' + escapeHtml(row.status) +
            '</span></td><td>' + escapeHtml(row.ack_state || '—') + '</td></tr>';
        }).join('') + '</tbody></table>';
    },

    renderAlerts() {
      var host = document.getElementById('emergency-alerts-list');
      if (!host) return;
      var rows = [].concat(this.alerts.active || [], this.alerts.recent || []);
      if (!rows.length) {
        host.innerHTML = '<p>No emergency alerts yet.</p>';
        return;
      }
      host.innerHTML = '<table class="emergency-alerts-table"><thead><tr><th>Title</th><th>Source</th><th>Severity</th><th>Status</th><th>Triggered</th></tr></thead><tbody>' +
        rows.map(function (alert) {
          return '<tr><td>' + escapeHtml(alert.title) + '</td><td><span class="emergency-source-pill">' +
            escapeHtml(alertSourceLabel(alert)) + '</span></td><td>' + escapeHtml(alert.severity) +
            '</td><td>' + (alert.active ? 'active' : 'cleared') + '</td><td>' + escapeHtml(alert.triggered_at || '') +
            '</td></tr>';
        }).join('') + '</tbody></table>';
    },

    async refreshWebhooks() {
      var card = document.getElementById('emergency-webhooks-card');
      if (!card) return;
      var role = await resolveRole();
      var admin = role.indexOf('admin') !== -1;
      card.hidden = !admin;
      this.renderExamples();
      this.syncWebhookTargetUi();
      if (!admin) {
        this.webhooks = [];
        return;
      }
      try {
        var data = await API.listEmergencyWebhooks();
        this.webhooks = data.webhooks || [];
        this.renderWebhooks();
      } catch (error) {
        var list = document.getElementById('emergency-webhooks-list');
        if (list) list.innerHTML = '<p class="text-dim">' + escapeHtml(error.message || 'Could not load webhooks') + '</p>';
      }
    },

    renderExamples() {
      var curl = document.getElementById('emergency-webhook-curl');
      var python = document.getElementById('emergency-webhook-python');
      if (curl) curl.textContent = curlExample();
      if (python) python.textContent = pythonExample();
    },

    renderWebhooks() {
      var host = document.getElementById('emergency-webhooks-list');
      if (!host) return;
      if (!this.webhooks.length) {
        host.innerHTML = '<p>No webhook integrations yet.</p>';
        return;
      }
      var self = this;
      host.innerHTML = '<table class="emergency-webhooks-table"><thead><tr><th>Name</th><th>Status</th><th>Last used</th><th></th></tr></thead><tbody>' +
        this.webhooks.map(function (hook) {
          return '<tr data-webhook-id="' + escapeHtml(hook.id) + '"><td>' + escapeHtml(hook.name) +
            '<div class="text-dim">' + escapeHtml(hook.id) + '</div></td><td>' + (hook.enabled ? 'enabled' : 'disabled') +
            '</td><td>' + escapeHtml(hook.last_used_at || 'never') +
            '</td><td class="emergency-webhook-actions">' +
            '<button type="button" class="btn btn-secondary" data-webhook-toggle="' + escapeHtml(hook.id) + '">' + (hook.enabled ? 'Disable' : 'Enable') + '</button>' +
            '<button type="button" class="btn btn-secondary" data-webhook-rotate="' + escapeHtml(hook.id) + '">Rotate secret</button>' +
            '<button type="button" class="btn btn-secondary" data-webhook-delete="' + escapeHtml(hook.id) + '">Delete</button>' +
            '</td></tr>';
        }).join('') + '</tbody></table>';
      host.querySelectorAll('[data-webhook-toggle]').forEach(function (btn) {
        btn.addEventListener('click', function () { self.toggleWebhook(btn.getAttribute('data-webhook-toggle')); });
      });
      host.querySelectorAll('[data-webhook-rotate]').forEach(function (btn) {
        btn.addEventListener('click', function () { self.rotateWebhook(btn.getAttribute('data-webhook-rotate')); });
      });
      host.querySelectorAll('[data-webhook-delete]').forEach(function (btn) {
        btn.addEventListener('click', function () { self.deleteWebhook(btn.getAttribute('data-webhook-delete')); });
      });
    },

    showSecret(secret) {
      var dialog = document.getElementById('emergency-webhook-secret-dialog');
      var value = document.getElementById('emergency-webhook-secret-value');
      if (value) value.textContent = secret || '';
      if (dialog) dialog.hidden = false;
    },

    hideSecret() {
      var dialog = document.getElementById('emergency-webhook-secret-dialog');
      var value = document.getElementById('emergency-webhook-secret-value');
      if (value) value.textContent = '';
      if (dialog) dialog.hidden = true;
    },

    async createWebhook() {
      var role = await resolveRole();
      if (role.indexOf('admin') === -1) {
        alert('Only administrators can manage emergency webhooks.');
        return;
      }
      var templates = [];
      var picker = document.getElementById('emergency-webhook-templates');
      if (picker) {
        Array.prototype.forEach.call(picker.selectedOptions || [], function (option) {
          templates.push(option.value);
        });
      }
      var scope = document.getElementById('emergency-webhook-scope').value;
      var clientIds = [];
      if (scope === 'clients') {
        document.querySelectorAll('#emergency-webhook-client-picker input[type=checkbox]:checked').forEach(function (input) {
          clientIds.push(input.value);
        });
      }
      var actions = document.getElementById('emergency-webhook-actions').value.split(',');
      var payload = {
        name: document.getElementById('emergency-webhook-name').value,
        allowed_templates: templates.length ? templates : null,
        allowed_actions: actions,
        allow_clear_any: document.getElementById('emergency-webhook-clear-any').checked,
        default_target_scope: scope,
        default_target_value: clientIds.join(','),
        max_priority: Number(document.getElementById('emergency-webhook-priority').value || 100),
      };
      try {
        var created = await API.createEmergencyWebhook(payload);
        this.showSecret(created.secret);
        document.getElementById('emergency-webhook-form').reset();
        await this.refreshWebhooks();
      } catch (error) {
        alert('Could not create webhook: ' + error.message);
      }
    },

    async toggleWebhook(id) {
      var hook = this.webhooks.find(function (item) { return item.id === id; });
      if (!hook) return;
      try {
        await API.patchEmergencyWebhook(id, { enabled: !hook.enabled });
        await this.refreshWebhooks();
      } catch (error) {
        alert('Could not update webhook: ' + error.message);
      }
    },

    async rotateWebhook(id) {
      if (!window.confirm('Rotate this webhook secret? The previous secret will stop working immediately.')) return;
      try {
        var rotated = await API.rotateEmergencyWebhook(id);
        this.showSecret(rotated.secret);
        await this.refreshWebhooks();
      } catch (error) {
        alert('Could not rotate webhook secret: ' + error.message);
      }
    },

    async deleteWebhook(id) {
      if (!window.confirm('Delete this webhook integration?')) return;
      try {
        await API.deleteEmergencyWebhook(id);
        await this.refreshWebhooks();
      } catch (error) {
        alert('Could not delete webhook: ' + error.message);
      }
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
      var tagValue = (document.getElementById('emergency-tag-target') || {}).value || '';
      var expires = document.getElementById('emergency-expires').value;
      var payload = {
        template: document.getElementById('emergency-template').value,
        title: document.getElementById('emergency-title').value,
        message: document.getElementById('emergency-message').value,
        severity: document.getElementById('emergency-severity').value,
        target_scope: scope,
        client_ids: clientIds,
        target_value: (scope === 'site' || scope === 'building') ? tagValue : null,
        expires_at: expires ? new Date(expires).toISOString() : null,
      };
      try {
        await API.triggerEmergencyAlert(payload);
        await this.refresh();
      } catch (error) {
        alert('Could not trigger alert: ' + error.message);
      }
    },

    parseEventMapping(raw) {
      var mapping = {};
      String(raw || '').split(',').forEach(function (part) {
        var bits = part.split('=');
        if (bits.length >= 2 && bits[0].trim() && bits[1].trim()) {
          mapping[bits[0].trim()] = bits[1].trim();
        }
      });
      return mapping;
    },

    capPayloadFromForm() {
      var zones = (document.getElementById('emergency-cap-zones').value || '').trim();
      var same = (document.getElementById('emergency-cap-same').value || '').trim();
      return {
        name: document.getElementById('emergency-cap-name').value,
        kind: document.getElementById('emergency-cap-kind').value,
        url: document.getElementById('emergency-cap-url').value || null,
        nws_zones: zones,
        nws_counties: zones,
        nws_same: same,
        nws_fips: same,
        nws_area: document.getElementById('emergency-cap-area').value || null,
        nws_point: document.getElementById('emergency-cap-point').value || null,
        min_severity: document.getElementById('emergency-cap-severity').value,
        event_template_mapping: this.parseEventMapping(document.getElementById('emergency-cap-mapping').value),
        poll_interval_seconds: Number(document.getElementById('emergency-cap-interval').value || 60),
        auto_clear: document.getElementById('emergency-cap-autoclear').checked,
        enabled: document.getElementById('emergency-cap-enabled').checked,
        mappings: [{
          area_type: document.getElementById('emergency-cap-area-type').value,
          area_value: document.getElementById('emergency-cap-area-value').value || null,
          target_scope: document.getElementById('emergency-cap-target-scope').value,
          target_value: document.getElementById('emergency-cap-target-value').value || null,
        }],
      };
    },

    resetCapForm() {
      var form = document.getElementById('emergency-cap-form');
      if (form) form.reset();
      var id = document.getElementById('emergency-cap-id');
      if (id) id.value = '';
      this.syncCapKindUi();
    },

    fillCapForm(feed) {
      document.getElementById('emergency-cap-id').value = feed.id || '';
      document.getElementById('emergency-cap-name').value = feed.name || '';
      document.getElementById('emergency-cap-kind').value = feed.kind || 'nws';
      document.getElementById('emergency-cap-url').value = feed.url || '';
      document.getElementById('emergency-cap-zones').value = [].concat(feed.nws_zones || [], feed.nws_counties || []).join(',');
      document.getElementById('emergency-cap-same').value = [].concat(feed.nws_same || [], feed.nws_fips || []).join(',');
      document.getElementById('emergency-cap-area').value = feed.nws_area || '';
      document.getElementById('emergency-cap-point').value = feed.nws_point || '';
      document.getElementById('emergency-cap-severity').value = feed.min_severity || 'Severe';
      var mapping = feed.event_template_mapping || {};
      document.getElementById('emergency-cap-mapping').value = Object.keys(mapping).map(function (key) {
        return key + '=' + mapping[key];
      }).join(', ');
      document.getElementById('emergency-cap-interval').value = feed.poll_interval_seconds || 60;
      document.getElementById('emergency-cap-autoclear').checked = feed.auto_clear !== false;
      document.getElementById('emergency-cap-enabled').checked = feed.enabled !== false;
      var first = (feed.mappings && feed.mappings[0]) || {};
      document.getElementById('emergency-cap-area-type').value = first.area_type || 'ugc_county';
      document.getElementById('emergency-cap-area-value').value = first.area_value || '';
      document.getElementById('emergency-cap-target-scope').value = first.target_scope || 'all';
      document.getElementById('emergency-cap-target-value').value = first.target_value || '';
      this.syncCapKindUi();
    },

    async refreshCapFeeds() {
      var card = document.getElementById('emergency-cap-card');
      if (!card) return;
      this.syncCapKindUi();
      var role = await resolveRole();
      var admin = role.indexOf('admin') !== -1;
      var form = document.getElementById('emergency-cap-form');
      if (form) form.hidden = !admin;
      try {
        var data = await API.listEmergencyCapFeeds();
        this.capFeeds = data.feeds || [];
        this.capStatus = data.lock || null;
        this.renderCapFeeds(data);
      } catch (error) {
        var list = document.getElementById('emergency-cap-feeds-list');
        if (list) list.innerHTML = '<p class="text-dim">' + escapeHtml(error.message || 'Could not load CAP feeds') + '</p>';
      }
    },

    renderCapFeeds(data) {
      var lock = document.getElementById('emergency-cap-lock');
      if (lock) {
        var holder = (data.lock && (data.lock.lock_holder || data.lock.this_node)) || 'unknown';
        lock.textContent = 'Poller lock holder: ' + holder + (data.user_agent ? ' · User-Agent: ' + data.user_agent : '');
      }
      var host = document.getElementById('emergency-cap-feeds-list');
      if (!host) return;
      if (!this.capFeeds.length) {
        host.innerHTML = '<p>No CAP feeds yet.</p>';
        return;
      }
      var self = this;
      var admin = currentRole().indexOf('admin') !== -1;
      host.innerHTML = '<table class="emergency-webhooks-table"><thead><tr><th>Name</th><th>Kind</th><th>Status</th><th>Last poll</th><th></th></tr></thead><tbody>' +
        this.capFeeds.map(function (feed) {
          var mapping = (feed.mappings || []).map(function (item) {
            return (item.area_type || 'any') + ' ' + (item.area_value || '') + ' → ' + (item.target_scope || 'all') + (item.target_value ? ' ' + item.target_value : '');
          }).join('; ');
          return '<tr data-cap-feed-id="' + escapeHtml(feed.id) + '"><td>' + escapeHtml(feed.name) +
            '<div class="text-dim">' + escapeHtml(mapping || 'no mappings') + '</div></td><td>' + escapeHtml(feed.kind) +
            '</td><td>' + escapeHtml(feed.last_status || (feed.enabled ? 'idle' : 'disabled')) +
            (feed.last_error ? '<div class="text-dim">' + escapeHtml(feed.last_error) + '</div>' : '') +
            '</td><td>' + escapeHtml(feed.last_polled_at || 'never') +
            '</td><td class="emergency-cap-feed-actions">' +
            (admin ? '<button type="button" class="btn btn-secondary" data-cap-edit="' + escapeHtml(feed.id) + '">Edit</button>' : '') +
            (admin ? '<button type="button" class="btn btn-secondary" data-cap-toggle="' + escapeHtml(feed.id) + '">' + (feed.enabled ? 'Disable' : 'Enable') + '</button>' : '') +
            (admin ? '<button type="button" class="btn btn-secondary" data-cap-test="' + escapeHtml(feed.id) + '">Test fetch</button>' : '') +
            (admin ? '<button type="button" class="btn btn-secondary" data-cap-delete="' + escapeHtml(feed.id) + '">Delete</button>' : '') +
            '</td></tr>';
        }).join('') + '</tbody></table>';
      host.querySelectorAll('[data-cap-edit]').forEach(function (btn) {
        btn.addEventListener('click', function () {
          var feed = self.capFeeds.find(function (item) { return item.id === btn.getAttribute('data-cap-edit'); });
          if (feed) self.fillCapForm(feed);
        });
      });
      host.querySelectorAll('[data-cap-toggle]').forEach(function (btn) {
        btn.addEventListener('click', function () { self.toggleCapFeed(btn.getAttribute('data-cap-toggle')); });
      });
      host.querySelectorAll('[data-cap-test]').forEach(function (btn) {
        btn.addEventListener('click', function () { self.testCapFeed(btn.getAttribute('data-cap-test')); });
      });
      host.querySelectorAll('[data-cap-delete]').forEach(function (btn) {
        btn.addEventListener('click', function () { self.deleteCapFeed(btn.getAttribute('data-cap-delete')); });
      });
    },

    async saveCapFeed() {
      var role = await resolveRole();
      if (role.indexOf('admin') === -1) {
        alert('Only administrators can manage CAP feeds.');
        return;
      }
      var id = document.getElementById('emergency-cap-id').value;
      var payload = this.capPayloadFromForm();
      try {
        if (id) await API.patchEmergencyCapFeed(id, payload);
        else await API.createEmergencyCapFeed(payload);
        this.resetCapForm();
        await this.refreshCapFeeds();
      } catch (error) {
        alert('Could not save CAP feed: ' + error.message);
      }
    },

    async toggleCapFeed(id) {
      var feed = this.capFeeds.find(function (item) { return item.id === id; });
      if (!feed) return;
      try {
        await API.patchEmergencyCapFeed(id, { enabled: !feed.enabled });
        await this.refreshCapFeeds();
      } catch (error) {
        alert('Could not update CAP feed: ' + error.message);
      }
    },

    async testCapFeed(id) {
      var box = document.getElementById('emergency-cap-test-result');
      try {
        var result = await API.testEmergencyCapFeed(id);
        if (box) {
          box.hidden = false;
          box.textContent = JSON.stringify(result, null, 2);
        }
      } catch (error) {
        if (box) {
          box.hidden = false;
          box.textContent = error.message || 'Test fetch failed';
        }
      }
    },

    async deleteCapFeed(id) {
      if (!window.confirm('Delete this CAP feed?')) return;
      try {
        await API.deleteEmergencyCapFeed(id);
        await this.refreshCapFeeds();
      } catch (error) {
        alert('Could not delete CAP feed: ' + error.message);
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
  window.emergencyAlertSourceLabel = alertSourceLabel;
})();
