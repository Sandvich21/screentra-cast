const _origFetch = window.fetch.bind(window);
let _stepUpInFlight = {};
const MAX_API_ERROR_BYTES = 64 * 1024;

async function readApiError(response) {
    if (!response || !response.body || typeof response.body.getReader !== 'function') return '';
    const reader = response.body.getReader();
    const chunks = [];
    let total = 0;
    try {
        while (true) {
            const result = await reader.read();
            if (result.done) break;
            total += result.value.byteLength;
            if (total > MAX_API_ERROR_BYTES) {
                await reader.cancel();
                return '';
            }
            chunks.push(result.value);
        }
        const bytes = new Uint8Array(total);
        let offset = 0;
        for (const chunk of chunks) {
            bytes.set(chunk, offset);
            offset += chunk.byteLength;
        }
        return new TextDecoder().decode(bytes);
    } catch (_) {
        return '';
    } finally {
        reader.releaseLock();
    }
}

async function _readApiJsonBounded(response, maximumBytes = 4 * 1024 * 1024) {
    if (!response || !response.body || typeof response.body.getReader !== 'function') throw new Error('response body streaming is unavailable');
    const reader = response.body.getReader();
    const chunks = [];
    let total = 0;
    try {
        while (true) {
            const result = await reader.read();
            if (result.done) break;
            total += result.value.byteLength;
            if (total > maximumBytes) {
                try { await reader.cancel(); } catch (_) {}
                throw new Error('response exceeds its size limit');
            }
            chunks.push(result.value);
        }
        const bytes = new Uint8Array(total);
        let offset = 0;
        for (const chunk of chunks) { bytes.set(chunk, offset); offset += chunk.byteLength; }
        return JSON.parse(new TextDecoder().decode(bytes));
    } finally {
        reader.releaseLock();
    }
}
function _stepUpScopeForRequest(input, init) {
    const method = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
    const url = typeof input === 'string' ? input : (input && input.url) || '';
    const path = new URL(url, window.location.href).pathname;
    if (path === '/api/version/update/apply' || path === '/api/version/update/rollback' || path === '/api/version/update/github/settings') return 'server-update';
    if (path.startsWith('/api/addons/execution/approvals') && method !== 'GET' && method !== 'HEAD' && method !== 'OPTIONS') return 'addon-execution-approval';
    return null;
}

function _stepUpDialog(scope) {
    if (_stepUpInFlight[scope]) return _stepUpInFlight[scope];
    _stepUpInFlight[scope] = (typeof window.requestClientControlReauth === 'function')
        ? window.requestClientControlReauth(scope)
        : Promise.reject(new Error('Re-login is not available yet; reload the dashboard.'));
    _stepUpInFlight[scope].finally(() => { delete _stepUpInFlight[scope]; });
    return _stepUpInFlight[scope];
}

// The admin bearer token is attached only to requests for this server. A
// cross-origin URL (an embedded feed, a CDN, a third-party API) never sees it.
function _isSameOriginRequest(input) {
    try {
        const url = typeof input === 'string' ? input : (input && input.url) || String(input || '');
        return new URL(url, window.location.href).origin === window.location.origin;
    } catch (_) {
        return false;
    }
}

window.fetch = async function(input, init) {
    init = init || {};
    let headers = new Headers(init.headers || {});
    try {
        const tok = localStorage.getItem('signage.adminToken');
        if (tok && !headers.has('Authorization') && _isSameOriginRequest(input)) headers.set('Authorization', 'Bearer ' + tok);
    } catch(e) {}
    const requestInit = Object.assign({}, init, { headers, credentials: init.credentials || 'same-origin' });
    let response = await _origFetch(input, requestInit);
    const scope = _stepUpScopeForRequest(input, init);
    if (response.status === 403 && scope) {
        const detail = await readApiError(response.clone());
        if (/step-up authentication required/i.test(detail)) {
            await _stepUpDialog(scope);
            const retryHeaders = new Headers(requestInit.headers);
            retryHeaders.delete('Authorization');
            const stepUpToken = window.__screentraStepUpTokens && window.__screentraStepUpTokens[scope];
            if (stepUpToken) retryHeaders.set('X-Screentra-Step-Up', stepUpToken);
            response = await _origFetch(input, Object.assign({}, requestInit, { headers: retryHeaders }));
        }
    }
    return response;
};

// API client for the digital signage backend

function normalizeLayoutForApi(layout) {
    const mapType = (t) => {
        if (t === 'date') return 'datetime';
        if (t === 'embed') return 'webpage';
        if (t === 'news') return 'webpage';
        return t;
    };
    // `layouts` columns include interactive_theme. Omitting it made every save
    // store a classic layout, so Modernize look and new-layout themes never stuck.
    const allowed = new Set(['id','name','interactive','page_type','timing_mode','duration','shuffle','canvas_orientation','folder_id','items','widgets','interactive_theme','publish_at','expires_at']);
    const clean = {};
    for (const k of Object.keys(layout || {})) {
        if (allowed.has(k)) clean[k] = layout[k];
    }
    // Always send the expiry window so clearing a datetime control persists as null.
    clean.publish_at = layout && layout.publish_at ? layout.publish_at : null;
    clean.expires_at = layout && layout.expires_at ? layout.expires_at : null;
    if (!Array.isArray(clean.widgets)) clean.widgets = [];
    clean.widgets = clean.widgets.map(w => {
        const out = Object.assign({}, w);
        const rawType = String(w.widget_type || w.type || 'text');
        out.widget_type = mapType(rawType);
        delete out.type; // Rust accepts widget_type; keeping both trips serde duplicate-field errors.
        if (!out.props) out.props = {};
        if (rawType === 'news') {
            out.props = Object.assign({}, out.props, { web_type: 'rss' });
            if (!out.props.feedUrl && out.props.feed_url) out.props.feedUrl = out.props.feed_url;
            if (!out.props.speed) out.props.speed = 'normal';
        }
        return out;
    });
    if (clean.page_type == null || clean.page_type === '') clean.page_type = 'single';
    if (clean.timing_mode == null || clean.timing_mode === '') clean.timing_mode = 'global';
    if (!Number.isFinite(Number(clean.duration))) clean.duration = 15;
    return clean;
}

function normalizeLayoutFromApi(layout) {
    if (!layout) return layout;
    const mapType = (t) => {
        if (t === 'datetime') return 'date';
        if (t === 'webpage') return 'embed';
        if (t === 'news') return 'embed';
        return t;
    };
    return Object.assign({}, layout, {
        widgets: (layout.widgets || []).map(w => {
            const out = Object.assign({}, w);
            const rawType = String(w.type || w.widget_type || 'text');
            out.type = mapType(rawType);
            if (rawType === 'news') {
                out.props = Object.assign({}, out.props || {}, { web_type: 'rss' });
                if (!out.props.feedUrl && out.props.feed_url) out.props.feedUrl = out.props.feed_url;
                if (!out.props.speed) out.props.speed = 'normal';
            }
            return out;
        })
    });
}

window.API = {
    async getLayouts() {
        const res = await fetch('/api/layouts');
        if (!res.ok) throw new Error('Failed to fetch layouts');
        const layouts = await _readApiJsonBounded(res);
        return Array.isArray(layouts) ? layouts.map(normalizeLayoutFromApi) : layouts;
    },

    async getLayout(id) {
        const res = await fetch(`/api/layouts/${id}/edit`);
        if (!res.ok) {
            const detail = await readApiError(res);
            throw new Error(`Failed to fetch layout (${res.status})${detail ? ': ' + detail : ''}`);
        }
        return normalizeLayoutFromApi(await _readApiJsonBounded(res));
    },

    async getLayoutFolders() {
        const res = await fetch('/api/layout-folders');
        if (!res.ok) throw new Error('Failed to fetch layout folders');
        return _readApiJsonBounded(res);
    },

    async saveLayoutFolder(folder) {
        const creating = !folder.id;
        const url = creating ? '/api/layout-folders' : `/api/layout-folders/${encodeURIComponent(folder.id)}`;
        const res = await fetch(url, {
            method: creating ? 'POST' : 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(folder),
        });
        if (!res.ok) {
            const detail = await readApiError(res);
            throw new Error(`Failed to save folder (${res.status})${detail ? ': ' + detail : ''}`);
        }
        return _readApiJsonBounded(res);
    },

    async deleteLayoutFolder(id) {
        const res = await fetch(`/api/layout-folders/${encodeURIComponent(id)}`, { method: 'DELETE' });
        if (!res.ok) {
            const detail = await readApiError(res);
            throw new Error(detail || 'Failed to delete folder');
        }
    },

    async saveLayout(layout) {
        const url = layout.id ? `/api/layouts/${layout.id}` : '/api/layouts';
        const method = layout.id ? 'PUT' : 'POST';
        const res = await fetch(url, {
            method,
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(normalizeLayoutForApi(layout)),
        });
        if (!res.ok) {
            const detail = await readApiError(res);
            throw new Error(`Failed to save layout (${res.status})${detail ? ': ' + detail : ''}`);
        }
        return normalizeLayoutFromApi(await _readApiJsonBounded(res));
    },

    async deleteLayout(id) {
        const res = await fetch(`/api/layouts/${id}`, { method: 'DELETE' });
        if (!res.ok) throw new Error('Failed to delete layout');
    },

    async listLayoutRevisions(id) {
        const res = await fetch(`/api/layouts/${encodeURIComponent(id)}/revisions`);
        const body = await _readApiJsonBounded(res).catch(() => []);
        if (!res.ok) throw new Error(body.error || body.message || `Failed to load layout revisions (HTTP ${res.status})`);
        return body;
    },

    async publishLayout(id, payload) {
        const res = await fetch(`/api/layouts/${encodeURIComponent(id)}/publish`, {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify(payload || {}),
        });
        const body = await _readApiJsonBounded(res).catch(() => ({}));
        if (!res.ok) throw new Error(body.error || body.message || `Failed to publish layout (HTTP ${res.status})`);
        body.http_status = res.status;
        return body;
    },

    async getLayoutPropagationStatus(id) {
        const res = await fetch(`/api/layouts/${encodeURIComponent(id)}/propagation`);
        const body = await _readApiJsonBounded(res).catch(() => ({}));
        if (!res.ok) throw new Error(body.error || body.message || `Failed to load propagation status (HTTP ${res.status})`);
        return body;
    },

    async getLayoutSets() {
        const res = await fetch('/api/layout-sets');
        if (!res.ok) throw new Error('Failed to fetch layout sets');
        return _readApiJsonBounded(res);
    },

    async getLayoutSet(id) {
        const res = await fetch(`/api/layout-sets/${encodeURIComponent(id)}`);
        if (!res.ok) throw new Error('Failed to fetch layout set');
        return _readApiJsonBounded(res);
    },

    async saveLayoutSet(set) {
        const creating = !set.id;
        if (creating) set.id = (crypto && crypto.randomUUID) ? crypto.randomUUID() : ('layout-set-' + Date.now());
        const url = creating ? '/api/layout-sets' : `/api/layout-sets/${encodeURIComponent(set.id)}`;
        const method = creating ? 'POST' : 'PUT';
        const res = await fetch(url, {
            method,
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(set),
        });
        if (!res.ok) throw new Error('Failed to save layout set');
        return _readApiJsonBounded(res);
    },

    async replaceLayoutSetEntries(id, entries) {
        const res = await fetch(`/api/layout-sets/${encodeURIComponent(id)}/entries`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify((entries || []).map((entry, position) => ({
                layout_id: entry.layout_id,
                position: Number.isFinite(Number(entry.position)) ? Number(entry.position) : position,
                interval_secs: entry.interval_secs == null ? null : Math.max(1, Number(entry.interval_secs) || 1),
                publish_at: entry.publish_at || null,
                expires_at: entry.expires_at || null,
            }))),
        });
        if (!res.ok) throw new Error(`Failed to save layout rotation entries (HTTP ${res.status})`);
        return _readApiJsonBounded(res);
    },

    async deleteLayoutSet(id) {
        const res = await fetch(`/api/layout-sets/${encodeURIComponent(id)}`, { method: 'DELETE' });
        if (!res.ok) throw new Error('Failed to delete layout set');
    },

    async getDisplays() {
        const res = await fetch('/api/displays');
        if (!res.ok) throw new Error('Failed to fetch displays');
        return _readApiJsonBounded(res);
    },

    async getDisplayState() {
        const res = await fetch('/api/display-state');
        if (!res.ok) throw new Error('Failed to fetch display state');
        return _readApiJsonBounded(res);
    },

    async getDisplayStateForDisplay(display) {
        const res = await fetch(`/api/display-state/${display}`);
        if (!res.ok) throw new Error('Failed to fetch display state');
        return _readApiJsonBounded(res);
    },

    async setDisplayState(state) {
        const res = await fetch('/api/display-state', {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(state),
        });
        if (!res.ok) throw new Error('Failed to set display state');
        return _readApiJsonBounded(res);
    },

    async getSystemStatus() {
        const res = await fetch('/api/system');
        if (!res.ok) throw new Error('Failed to fetch system status');
        return _readApiJsonBounded(res);
    },

    async getSettings() {
        const res = await fetch('/api/settings');
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to fetch settings');
        return _readApiJsonBounded(res);
    },
    async setSettings(payload) {
        const res = await fetch('/api/settings', {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload || {}),
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to save settings');
        return _readApiJsonBounded(res);
    },

    async getPrefetchSettings() {
        const res = await fetch('/api/system/prefetch-settings');
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to fetch prefetch settings');
        return _readApiJsonBounded(res);
    },
    async setPrefetchSettings(payload) {
        const res = await fetch('/api/system/prefetch-settings', {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload || {}),
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to save prefetch settings');
        return _readApiJsonBounded(res);
    },
    async getClientPrefetch(id) {
        const res = await fetch('/api/clients/' + encodeURIComponent(id) + '/prefetch');
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to fetch prefetch manifest');
        return _readApiJsonBounded(res);
    },
    async getMaintenanceStatus() {
        const res = await fetch('/api/system/maintenance');
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to fetch maintenance status');
        return _readApiJsonBounded(res);
    },

    async setMaintenanceReadOnly(enabled, reason) {
        const res = await fetch('/api/system/maintenance/read-only', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ enabled: !!enabled, reason: reason || undefined }),
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to update read-only maintenance');
        return _readApiJsonBounded(res);
    },

    async listAddons() {
        const res = await fetch('/api/addons');
        if (!res.ok) throw new Error('Failed to fetch addons');
        return _readApiJsonBounded(res);
    },

    /** v2 signed packages (.scpkg): weather, traffic, camera, e-sign bridge, ... (admin only). */
    async listAddonsV2() {
        const res = await fetch('/api/addons/_v2');
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to fetch add-on packages');
        return _readApiJsonBounded(res);
    },

    async setAddonV2Enabled(id, enabled) {
        const action = enabled ? 'enable' : 'disable';
        const res = await fetch(`/api/addons/_v2/${encodeURIComponent(id)}/${action}`, { method: 'POST' });
        if (!res.ok) throw new Error(await readApiError(res) || `Failed to ${action} add-on package`);
        return _readApiJsonBounded(res);
    },

    async listAddonExecutionApprovals() {
        const res = await fetch('/api/addons/execution/approvals');
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to fetch addon execution approvals');
        return _readApiJsonBounded(res);
    },

    async updateAddonExecutionCapabilities(id, approved) {
        const res = await fetch(`/api/addons/execution/approvals/${encodeURIComponent(id)}/capabilities`, {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ approved }),
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to save addon capability approvals');
        return _readApiJsonBounded(res);
    },

    async approveAddonExecution(id) {
        const res = await fetch(`/api/addons/execution/approvals/${encodeURIComponent(id)}/approve`, { method: 'POST' });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to approve addon execution');
        return _readApiJsonBounded(res);
    },

    async revokeAddonExecution(id) {
        const res = await fetch(`/api/addons/execution/approvals/${encodeURIComponent(id)}/revoke`, { method: 'POST' });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to revoke addon execution');
        return _readApiJsonBounded(res);
    },

    async approveAddonExecutionTarget(id, target) {
        const res = await fetch(`/api/addons/execution/approvals/${encodeURIComponent(id)}/targets/${encodeURIComponent(target)}/approve`, { method: 'POST' });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to approve addon execution target');
        return _readApiJsonBounded(res);
    },

    async revokeAddonExecutionTarget(id, target) {
        const res = await fetch(`/api/addons/execution/approvals/${encodeURIComponent(id)}/targets/${encodeURIComponent(target)}/revoke`, { method: 'POST' });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to revoke addon execution target');
        return _readApiJsonBounded(res);
    },

    async listAddonWidgetTypes() {
        const res = await fetch('/api/addons/widget-types');
        if (!res.ok) throw new Error('Failed to fetch addon widget types');
        return _readApiJsonBounded(res);
    },

    async getClientAddons(id) {
        const res = await fetch(`/api/clients/${encodeURIComponent(id)}/addons`);
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to fetch client addon status');
        return _readApiJsonBounded(res);
    },

    async sendClientCommand(clientId, action, payload = {}) {
        const serviceActions = new Set([
            'client_service_status',
            'client_service_rollback_request',
            'client_service_transcribe_request',
        ]);
        if (serviceActions.has(action)) {
            const fields = action === 'client_service_status'
                ? ['service_id']
                : action === 'client_service_rollback_request'
                    ? ['service_id', 'activation_id']
                    : ['service_id', 'request_id', 'push_to_talk'];
            if (!payload || typeof payload !== 'object' || Array.isArray(payload)
                || Object.keys(payload).some(key => !fields.includes(key))) {
                throw new Error('Invalid bounded client service command payload');
            }
            for (const field of fields) {
                const value = payload[field];
                if (field === 'push_to_talk') {
                    if (value !== true) throw new Error('Push-to-talk transcription must be explicitly enabled');
                } else if (typeof value !== 'string' || !/^[A-Za-z0-9._-]{1,128}$/.test(value)) {
                    throw new Error(`Invalid client service ${field}`);
                }
            }
        }
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/command`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            credentials: 'same-origin',
            body: JSON.stringify({ action, payload }),
        });
        if (!res.ok) {
            const detail = await readApiError(res);
            throw new Error(detail || `Failed to queue client command (HTTP ${res.status})`);
        }
        return _readApiJsonBounded(res);
    },

    async getClientCommandHistory(clientId, limit = 50) {
        const params = new URLSearchParams({ limit: String(limit) });
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/commands?${params}`, {
            credentials: 'same-origin',
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to fetch client command history');
        return _readApiJsonBounded(res);
    },

    async getClientDiagnosticsBundles(clientId) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/diagnostics-bundles`, {
            credentials: 'same-origin',
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to fetch diagnostics bundles');
        return _readApiJsonBounded(res);
    },

    async downloadClientDiagnosticsBundle(clientId, bundleId) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/diagnostics-bundles/${encodeURIComponent(bundleId)}/download`, {
            credentials: 'same-origin',
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to download diagnostics bundle');
        const blob = await res.blob();
        return { blob, filename: `${bundleId}.tar.gz` };
    },

    async cancelClientCommand(clientId, commandId) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/commands/${encodeURIComponent(commandId)}`, {
            method: 'DELETE',
            credentials: 'same-origin',
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to cancel client command');
        return _readApiJsonBounded(res);
    },

    async installAddon(manifest) {
        const res = await fetch('/api/addons', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(manifest),
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to install addon');
        return _readApiJsonBounded(res);
    },

    async updateAddon(manifest) {
        const res = await fetch(`/api/addons/${encodeURIComponent(manifest.id)}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(manifest),
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to update addon');
        return _readApiJsonBounded(res);
    },

    async installAddonPackage(file) {
        const body = new FormData();
        body.append('package', file);
        const res = await fetch('/api/addons/package', { method: 'POST', body });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to install addon package');
        return _readApiJsonBounded(res);
    },

    async updateAddonPackage(file) {
        const body = new FormData();
        body.append('package', file);
        const res = await fetch('/api/addons/package', { method: 'PUT', body });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to update addon package');
        return _readApiJsonBounded(res);
    },

    async rollbackAddon(id) {
        const res = await fetch(`/api/addons/${encodeURIComponent(id)}/rollback`, { method: 'POST' });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to roll back addon');
        return _readApiJsonBounded(res);
    },

    async rollbackAddonPackage(id) {
        const res = await fetch(`/api/addons/package/${encodeURIComponent(id)}/rollback`, { method: 'POST' });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to roll back addon package');
        return _readApiJsonBounded(res);
    },

    async setAddonEnabled(id, enabled) {
        const action = enabled ? 'enable' : 'disable';
        const res = await fetch(`/api/addons/${encodeURIComponent(id)}/${action}`, { method: 'POST' });
        if (!res.ok) throw new Error(await readApiError(res) || `Failed to ${action} addon`);
        return _readApiJsonBounded(res);
    },

    async deleteAddon(id) {
        const res = await fetch(`/api/addons/${encodeURIComponent(id)}`, { method: 'DELETE' });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to remove addon');
    },

    async getCertificateStatus() {
        const res = await fetch('/api/system/certificates');
        if (!res.ok) throw new Error('Failed to fetch certificate status');
        return _readApiJsonBounded(res);
    },

    async uploadClientDiagnostics(payload) {
        const res = await fetch('/api/clients/diagnostics', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload || {}),
        });
        if (!res.ok) throw new Error('Failed to save client diagnostics (HTTP ' + res.status + ')');
        return _readApiJsonBounded(res);
    },

    async listClientDiagnostics() {
        const res = await fetch('/api/clients/diagnostics');
        if (!res.ok) throw new Error('Failed to list client diagnostics (HTTP ' + res.status + ')');
        return _readApiJsonBounded(res);
    },


    // ── Player/client display assignment ──
    async getClients() {
        const res = await fetch('/api/clients');
        if (!res.ok) throw new Error('Failed to fetch clients');
        return _readApiJsonBounded(res);
    },

    async getDiscoveredClients() {
        const res = await fetch('/api/clients/discovered');
        if (res.status === 403) {
            const error = new Error('manage_clients capability required');
            error.status = 403;
            throw error;
        }
        if (!res.ok) throw new Error('Failed to fetch discovered clients');
        return _readApiJsonBounded(res);
    },

    async adoptDiscoveredClient(clientId, pairingCode, tags) {
        const body = { pairing_code: pairingCode };
        if (tags && typeof tags === 'object') {
            if (tags.site != null) body.site = tags.site;
            if (tags.building != null) body.building = tags.building;
        }
        const res = await fetch(`/api/clients/discovered/${encodeURIComponent(clientId)}/adopt`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(body),
        });
        if (!res.ok) {
            const text = await readApiError(res);
            let message = text;
            try {
                const parsed = JSON.parse(text);
                message = parsed.error || parsed.message || text;
            } catch (_) {}
            const error = new Error(message || `HTTP ${res.status}`);
            error.status = res.status;
            throw error;
        }
        return _readApiJsonBounded(res);
    },

    async dismissDiscoveredClient(clientId) {
        const res = await fetch(`/api/clients/discovered/${encodeURIComponent(clientId)}/dismiss`, {
            method: 'POST',
        });
        const body = await _readApiJsonBounded(res).catch(() => ({}));
        if (!res.ok) throw new Error(body.error || body || `HTTP ${res.status}`);
        return body;
    },

    async getScenes() {
        const res = await fetch('/api/scenes');
        if (!res.ok) throw new Error('Failed to fetch scenes');
        return _readApiJsonBounded(res);
    },

    async createScene(scene) {
        const res = await fetch('/api/scenes', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(scene),
        });
        if (!res.ok) throw new Error('Failed to create scene');
        return _readApiJsonBounded(res);
    },

    async updateScene(id, scene) {
        const res = await fetch(`/api/scenes/${encodeURIComponent(id)}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(scene),
        });
        if (!res.ok) throw new Error('Failed to update scene');
        return _readApiJsonBounded(res);
    },

    async deleteScene(id) {
        const res = await fetch(`/api/scenes/${encodeURIComponent(id)}`, { method: 'DELETE' });
        if (!res.ok) throw new Error('Failed to delete scene');
        return _readApiJsonBounded(res);
    },

    async publishSceneToClient(sceneId, clientId) {
        const res = await fetch(`/api/scenes/${encodeURIComponent(sceneId)}/publish/${encodeURIComponent(clientId)}`, { method: 'POST' });
        if (!res.ok) throw new Error('Failed to publish scene');
        return _readApiJsonBounded(res);
    },

    async getClientDisplays(clientId) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/displays`);
        if (!res.ok) throw new Error('Failed to fetch client displays');
        return _readApiJsonBounded(res);
    },

    // Adopt a pending physical client (administrator action)
    async adoptClient(clientId) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/adopt`, { method: 'POST' });
        const body = await _readApiJsonBounded(res).catch(() => ({}));
        if (!res.ok) throw new Error(body.error || `HTTP ${res.status}`);
        return body;
    },

    // Create a virtual client
    async createVirtualClient(name) {
        const res = await fetch('/api/clients/virtual', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ name }),
        });
        if (!res.ok) throw new Error('Failed to create virtual client');
        return _readApiJsonBounded(res);
    },

    async assignClientDisplayLayout(clientId, displayIndex, layoutId) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/displays/${displayIndex}/layout`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ layout_id: layoutId || null }),
        });
        if (!res.ok) throw new Error('Failed to assign display layout');
        return _readApiJsonBounded(res);
    },

    async setClientUpdateRing(clientId, updateRing) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/update-ring`, {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ update_ring: updateRing }),
        });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error(text || 'Failed to update client ring');
        }
        return _readApiJsonBounded(res);
    },

    async setClientUpdateRingBulk(clientIds, updateRing) {
        const res = await fetch('/api/clients/update-ring-bulk', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ client_ids: clientIds, update_ring: updateRing }),
        });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error(text || 'Failed to update client rings');
        }
        return _readApiJsonBounded(res);
    },

    async listClientReleases() {
        const res = await fetch('/api/client-releases');
        if (!res.ok) throw new Error('Failed to list client releases');
        return _readApiJsonBounded(res);
    },

    async uploadClientRelease(formData) {
        const res = await fetch('/api/client-releases', { method: 'POST', body: formData });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error(text || 'Failed to upload client release');
        }
        return _readApiJsonBounded(res);
    },

    async deleteClientRelease(releaseId) {
        const res = await fetch(`/api/client-releases/${encodeURIComponent(releaseId)}`, { method: 'DELETE' });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error(text || 'Failed to delete client release');
        }
        return _readApiJsonBounded(res);
    },

    async listClientRollouts() {
        const res = await fetch('/api/client-rollouts');
        if (!res.ok) throw new Error('Failed to list client rollouts');
        return _readApiJsonBounded(res);
    },

    async startClientRollout(payload) {
        const res = await fetch('/api/client-rollouts', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload || {}),
        });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error(text || 'Failed to start client rollout');
        }
        return _readApiJsonBounded(res);
    },

    async clientRolloutAction(rolloutId, action, payload) {
        const res = await fetch(`/api/client-rollouts/${encodeURIComponent(rolloutId)}/${encodeURIComponent(action)}`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload || {}),
        });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error(text || `Failed to ${action} client rollout`);
        }
        return _readApiJsonBounded(res);
    },

    async setDisplayWatchdogStatic(clientId, displayIndex, watchdogStatic) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/displays/${displayIndex}/watchdog-static`, {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ watchdog_static: !!watchdogStatic }),
        });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error(text || 'Failed to update static sign');
        }
        return _readApiJsonBounded(res);
    },

    async updateDisplayOrientation(clientId, displayIndex, orientation) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/displays/${displayIndex}/orientation`, {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ orientation }),
        });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error(`Failed to update display orientation (HTTP ${res.status}): ${text}`);
        }
        return _readApiJsonBounded(res);
    },

    async sendDisplayCommand(clientId, displayIndex, action, payload = {}) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/displays/${displayIndex}/command`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ action, payload }),
        });
        if (!res.ok) throw new Error('Failed to send display command: ' + res.status);
        return _readApiJsonBounded(res);
    },

    async getDisplayControl(clientId, displayIndex) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/displays/${displayIndex}/control`);
        if (!res.ok) throw new Error('Failed to get display control info: ' + res.status);
        return _readApiJsonBounded(res);
    },

    async setDisplayControlMethod(clientId, displayIndex, method) {
        const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/displays/${displayIndex}/control`, {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ control_method: method }),
        });
        if (!res.ok) throw new Error('Failed to set control method: ' + res.status);
        return _readApiJsonBounded(res);
    },

    async setVirtualClientLayout(clientId, layoutId) {
        const res = await fetch('/api/clients/' + encodeURIComponent(clientId) + '/virtual', {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ layout_id: layoutId || null }),
        });
        if (!res.ok) throw new Error('Failed to set virtual client layout');
        return _readApiJsonBounded(res);
    },

    // ── File management ──
    async listFiles(category) {
        const res = await fetch(`/api/files/${category}`);
        if (!res.ok) throw new Error('Failed to list files');
        return _readApiJsonBounded(res);
    },

    async uploadFile(category, file) {
        const formData = new FormData();
        formData.append('file', file);
        const headers = {};
        try {
            const token = localStorage.getItem('signage.adminToken');
            if (token) headers.Authorization = token.startsWith('Bearer ') ? token : 'Bearer ' + token;
        } catch (_) {}
        const res = await fetch(`/api/files/${category}`, {
            method: 'POST',
            headers,
            body: formData,
        });
        if (!res.ok) {
            let detail = '';
            try { detail = (await readApiError(res)).trim(); } catch (_) {}
            throw new Error(detail || `Upload failed (HTTP ${res.status})`);
        }
        return _readApiJsonBounded(res);
    },

    async deleteFile(category, name) {
        const headers = { 'Content-Type': 'application/json' };
        try {
            const token = localStorage.getItem('signage.adminToken');
            if (token) headers.Authorization = token.startsWith('Bearer ') ? token : 'Bearer ' + token;
        } catch (_) {}
        const res = await fetch(`/api/files/${encodeURIComponent(category)}/${encodeURIComponent(name)}`, {
            method: 'DELETE',
            headers,
        });
        if (!res.ok && res.status !== 204) {
            let detail = '';
            try { detail = (await readApiError(res)).trim(); } catch (_) {}
            throw new Error(detail || `Delete failed (HTTP ${res.status})`);
        }
    },

    async listTrash() {
        const headers = {};
        try {
            const token = localStorage.getItem('signage.adminToken');
            if (token) headers.Authorization = token.startsWith('Bearer ') ? token : 'Bearer ' + token;
        } catch (_) {}
        const res = await fetch('/api/files/trash', { headers });
        if (!res.ok) {
            let detail = '';
            try { detail = (await readApiError(res)).trim(); } catch (_) {}
            throw new Error(detail || `Failed to load trash (HTTP ${res.status})`);
        }
        return await _readApiJsonBounded(res);
    },

    async restoreTrash(id) {
        const headers = { 'Content-Type': 'application/json' };
        try {
            const token = localStorage.getItem('signage.adminToken');
            if (token) headers.Authorization = token.startsWith('Bearer ') ? token : 'Bearer ' + token;
        } catch (_) {}
        const res = await fetch(`/api/files/trash/${encodeURIComponent(id)}/restore`, {
            method: 'POST',
            headers,
            body: '{}',
        });
        if (!res.ok) {
            let detail = '';
            try { detail = (await readApiError(res)).trim(); } catch (_) {}
            throw new Error(detail || `Restore failed (HTTP ${res.status})`);
        }
        return await _readApiJsonBounded(res);
    },

    // Templates
    async listTemplates() {
        const res = await fetch('/api/templates');
        if (!res.ok) throw new Error('Failed to list templates');
        return _readApiJsonBounded(res);
    },

    async getTemplate(id) {
        const res = await fetch(`/api/templates/${id}`);
        if (!res.ok) throw new Error('Failed to get template');
        return _readApiJsonBounded(res);
    },

    async saveTemplate(template) {
        const res = await fetch('/api/templates', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(template),
        });
        if (!res.ok) throw new Error('Failed to save template');
        return _readApiJsonBounded(res);
    },

    async deleteTemplate(id) {
        const res = await fetch(`/api/templates/${id}`, { method: 'DELETE' });
        if (!res.ok) throw new Error('Failed to delete template');
    },

    // ── Backups ──
    async listBackups() {
        const res = await fetch('/api/backups');
        if (!res.ok) throw new Error('Failed to fetch backups');
        return _readApiJsonBounded(res);
    },

    async createBackup() {
        const res = await fetch('/api/backups', { method: 'POST' });
        if (!res.ok) throw new Error('Failed to create backup');
        return _readApiJsonBounded(res);
    },

    async restoreBackup(id) {
        const res =await fetch(`/api/backups/${id}`, { method: 'PUT' });
        if (!res.ok) throw new Error('Failed to restore backup');
        return _readApiJsonBounded(res);
    },

    async deleteBackup(id) {
        const res = await fetch(`/api/backups/${id}`, { method: 'DELETE' });
        if (!res.ok) throw new Error('Failed to delete backup');
    },

    async getSoftwareBackupSettings() {
        const res = await fetch('/api/backups/software');
        if (!res.ok) throw new Error('Failed to fetch software backup settings');
        return _readApiJsonBounded(res);
    },

    async saveSoftwareBackupShare(sharePath) {
        const res = await fetch('/api/backups/software/share', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ share_path: sharePath }),
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to save shared backup folder');
        return _readApiJsonBounded(res);
    },

    async saveManagedSoftwareBackupShare(payload) {
        const res = await fetch('/api/backups/software/share', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to add remote share');
        return _readApiJsonBounded(res);
    },

    async saveSoftwareBackupDestination(destination) {
        const res = await fetch('/api/backups/software/destination', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ destination }),
        });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to save backup destination');
        return _readApiJsonBounded(res);
    },

    async clearSoftwareBackupShare() {
        const res = await fetch('/api/backups/software/share', { method: 'DELETE' });
        if (!res.ok) throw new Error('Failed to remove shared backup folder');
        return _readApiJsonBounded(res);
    },

    async createSoftwareBackup() {
        const res = await fetch('/api/backups/software', { method: 'POST' });
        if (!res.ok) throw new Error(await readApiError(res) || 'Failed to create server software backup');
        return _readApiJsonBounded(res);
    },

    // ── Schedules ──
    async listSchedules() {
        const res = await fetch('/api/schedules');
        if (!res.ok) throw new Error('Failed to fetch schedules');
        return _readApiJsonBounded(res);
    },

    async createSchedule(schedule) {
        const res = await fetch('/api/schedules', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(schedule),
        });
        if (!res.ok) {
            const detail = await readApiError(res);
            throw new Error(detail || `Failed to create schedule (HTTP ${res.status})`);
        }
        return _readApiJsonBounded(res);
    },

    async updateSchedule(id, schedule) {
        const res = await fetch(`/api/schedules/${id}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(schedule),
        });
        if (!res.ok) throw new Error('Failed to update schedule');
        return _readApiJsonBounded(res);
    },

    async deleteSchedule(id) {
        const res = await fetch(`/api/schedules/${id}`, { method: 'DELETE' });
        if (!res.ok) throw new Error('Failed to delete schedule');
    },

    // ── Widget Presets ──
    async listWidgetPresets(widgetType) {
        const url = widgetType ? `/api/widget-presets?widget_type=${encodeURIComponent(widgetType)}` : '/api/widget-presets';
        const res = await fetch(url);
        if (!res.ok) throw new Error('Failed to list widget presets');
        return _readApiJsonBounded(res);
    },
    async getWidgetPresetFull(id) {
        // Returns the full preset including props_json, is_builtin, and assets.
        const res = await fetch(`/api/widget-presets/${id}`);
        if (!res.ok) throw new Error('Failed to get widget preset');
        return _readApiJsonBounded(res);
    },
    async getWidgetPreset(id) {
        const res = await fetch(`/api/widget-presets/${id}`);
        if (!res.ok) throw new Error('Failed to get widget preset');
        return _readApiJsonBounded(res);
    },
    async createWidgetPreset(data) {
        const res = await fetch('/api/widget-presets', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(data),
        });
        if (!res.ok) throw new Error('Failed to create widget preset');
        return _readApiJsonBounded(res);
    },
    async updateWidgetPreset(id, data) {
        const res = await fetch(`/api/widget-presets/${id}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(data),
        });
        if (!res.ok) throw new Error('Failed to update widget preset');
    },
    async deleteWidgetPreset(id) {
        const res = await fetch(`/api/widget-presets/${id}`, { method: 'DELETE' });
        if (!res.ok) throw new Error('Failed to delete widget preset');
    },
    async addWidgetPresetAsset(presetId, kind, key, url) {
        const res = await fetch(`/api/widget-presets/${presetId}/assets`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ kind, key, url }),
        });
        if (!res.ok) throw new Error('Failed to add asset');
        return _readApiJsonBounded(res);
    },
    async removeWidgetPresetAsset(presetId, assetId) {
        const res = await fetch(`/api/widget-presets/${presetId}/assets/${assetId}`, { method: 'DELETE' });
        if (!res.ok) throw new Error('Failed to remove asset');
    },
    exportWidgetPresetUrl(id) {
        return `/api/widget-presets/${id}/export`;
    },
    async resetDefaultWidgetPresets() {
        const res = await fetch('/api/widget-presets/reset-defaults', { method: 'POST' });
        if (!res.ok) throw new Error('Reset failed (status ' + res.status + ')');
        return _readApiJsonBounded(res);
    },
    async importWidgetPreset(json) {
        const data = typeof json === 'string' ? JSON.parse(json) : json;
        const res = await fetch('/api/widget-presets/import', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(data),
        });
        if (!res.ok) throw new Error('Failed to import widget preset');
        return _readApiJsonBounded(res);
    },

    // ── Account ──
    async getAccount() {
        const res = await fetch('/api/account');
        if (!res.ok) throw new Error((await readApiError(res)) || 'Failed to fetch account');
        return _readApiJsonBounded(res);
    },
    async changeAccountPassword(current_password, new_password) {
        const res = await fetch('/api/account/password', {
            method: 'POST', headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ current_password, new_password }),
        });
        if (!res.ok) throw new Error((await readApiError(res)) || 'Request failed');
        return _readApiJsonBounded(res);
    },
    async getGoogleLoginUrl() {
        const res = await fetch('/api/auth/google/login-url');
        if (!res.ok) throw new Error((await readApiError(res)) || 'Request failed');
        return _readApiJsonBounded(res);
    },
    async getGoogleBindUrl() {
        const res = await fetch('/api/account/google/bind-url');
        if (!res.ok) throw new Error((await readApiError(res)) || 'Request failed');
        return _readApiJsonBounded(res);
    },
    async unbindGoogle() {
        const res = await fetch('/api/account/google/unbind', { method: 'POST' });
        if (!res.ok) throw new Error((await readApiError(res)) || 'Request failed');
        return _readApiJsonBounded(res);
    },

    async getMe() {
        const res = await fetch('/api/me');
        if (!res.ok) throw new Error('Failed to fetch current user');
        return _readApiJsonBounded(res);
    },
    async getScopeCatalog() {
        const res = await fetch('/api/scope-catalog');
        if (!res.ok) throw new Error('Failed to fetch scope catalog');
        return _readApiJsonBounded(res);
    },

    // ── User Manager ──
    async listUsers() {
        const res = await fetch('/api/users');
        if (!res.ok) throw new Error('Failed to fetch users');
        return _readApiJsonBounded(res);
    },
    async createUser(user) {
        const res = await fetch('/api/users', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(user),
        });
        if (!res.ok) throw new Error((await readApiError(res)) || 'Failed to create user');
        return _readApiJsonBounded(res);
    },
    async updateUser(id, patch) {
        const res = await fetch(`/api/users/${encodeURIComponent(id)}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(patch),
        });
        if (!res.ok) throw new Error((await readApiError(res)) || 'Failed to update user');
        return _readApiJsonBounded(res);
    },
    async deleteUser(id) {
        const res = await fetch(`/api/users/${encodeURIComponent(id)}`, { method: 'DELETE' });
        if (!res.ok) throw new Error((await readApiError(res)) || 'Failed to delete user');
        return _readApiJsonBounded(res);
    },

    // ── Version Manager ──
    async getVersion() {
        const res = await fetch('/api/version');
        if (!res.ok) throw new Error('Failed to get version info');
        return _readApiJsonBounded(res);
    },
    async getGithubUpdateStatus() {
        const res = await fetch('/api/version/update/github');
        if (!res.ok) throw new Error('Failed to get GitHub update status');
        return _readApiJsonBounded(res);
    },
    async checkGithubUpdate() {
        const res = await fetch('/api/version/update/github/check', { method: 'POST' });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error('Update check failed (status ' + res.status + ')' + (text ? ': ' + text : ''));
        }
        return _readApiJsonBounded(res);
    },
    async setGithubAutoUpdate(autoUpdate, releaseChannel = 'stable') {
        const res = await fetch('/api/version/update/github/settings', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ auto_update: !!autoUpdate, release_channel: releaseChannel }),
        });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error('Auto-update setting failed (status ' + res.status + ')' + (text ? ': ' + text : ''));
        }
        return _readApiJsonBounded(res);
    },
    async applyGithubUpdate() {
        const res = await fetch('/api/version/update/apply', { method: 'POST' });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error('GitHub update failed (status ' + res.status + ')' + (text ? ': ' + text : ''));
        }
        return _readApiJsonBounded(res);
    },
    async rollbackGithubUpdate() {
        const res = await fetch('/api/version/update/rollback', { method: 'POST' });
        if (!res.ok) {
            const text = await readApiError(res);
            throw new Error('Rollback failed (status ' + res.status + ')' + (text ? ': ' + text : ''));
        }
        return _readApiJsonBounded(res);
    },


    // ── Interactive Submissions (data collection) ──
    async getInteractiveSubmissions(params = {}) {
        const q = new URLSearchParams();
        if (params.limit) q.set('limit', params.limit);
        if (params.client_id) q.set('client_id', params.client_id);
        if (params.page_id) q.set('page_id', params.page_id);
        if (params.status) q.set('status', params.status);
        const url = '/api/interactive/submissions' + (q.toString() ? '?' + q.toString() : '');
        const res = await fetch(url);
        if (!res.ok) throw new Error('Failed to fetch interactive submissions');
        return _readApiJsonBounded(res);
    },
    async getInteractiveSubmissionsStats() {
        const res = await fetch('/api/interactive/submissions/stats');
        if (!res.ok) throw new Error('Failed to fetch interactive submissions stats');
        return _readApiJsonBounded(res);
    },
    async getInteractiveSubmissionsCsvUrl(params = {}) {
        const q = new URLSearchParams();
        if (params.limit) q.set('limit', params.limit);
        if (params.client_id) q.set('client_id', params.client_id);
        if (params.page_id) q.set('page_id', params.page_id);
        if (params.status) q.set('status', params.status);
        return '/api/interactive/submissions/export.csv' + (q.toString() ? '?' + q.toString() : '');
    },
    async syncInteractiveSubmissionsToGoogle(payload = {}) {
        const res = await fetch('/api/interactive/submissions/sync-to-google', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        });
        if (!res.ok) throw new Error('Failed to sync interactive submissions');
        return _readApiJsonBounded(res);
    },
    async deleteInteractiveSubmissions(ids) {
        const res = await fetch('/api/interactive/submissions', {
            method: 'DELETE',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ ids }),
        });
        if (!res.ok) throw new Error('Failed to delete interactive submissions');
        return _readApiJsonBounded(res);
    },
    // Player-side submission. Sends client_id via headers so the server can
    // attribute the submission to the right interactive device even if the body
    // doesn't carry it.
    async postInteractiveSubmission(payload, clientId) {
        const headers = { 'Content-Type': 'application/json' };
        if (clientId) {
            headers['X-Ripley-Client-Id'] = clientId;
        }
        const res = await fetch('/api/interactive/submit', {
            method: 'POST',
            headers,
            body: JSON.stringify(payload),
        });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(`Submit failed (${res.status}): ${err}`);
        }
        return _readApiJsonBounded(res);
    },

    // ── System Time ──
    async getSystemTime() {
        const res = await fetch('/api/system/time');
        if (!res.ok) throw new Error('Failed to get system time');
        return _readApiJsonBounded(res);
    },
    async setTimezone(tz) {
        const res = await fetch('/api/system/time/timezone', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ timezone: tz }),
        });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Set timezone failed (' + res.status + ')');
        }
    },
    async setSystemClock(localDatetime) {
        const res = await fetch('/api/system/time/clock', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ local_datetime: localDatetime }),
        });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Set clock failed (' + res.status + ')');
        }
    },
    async syncNtp() {
        const res = await fetch('/api/system/time/sync-ntp', { method: 'POST' });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'NTP sync failed (' + res.status + ')');
        }
    },
    async listEmergencyAlerts() {
        const res = await fetch('/api/emergency/alerts');
        if (!res.ok) throw new Error('Failed to fetch emergency alerts');
        return _readApiJsonBounded(res);
    },
    async triggerEmergencyAlert(payload) {
        const res = await fetch('/api/emergency/alerts', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Failed to trigger emergency alert');
        }
        return _readApiJsonBounded(res);
    },
    async clearEmergencyAlert(id) {
        const res = await fetch('/api/emergency/alerts/' + encodeURIComponent(id) + '/clear', { method: 'POST' });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Failed to clear emergency alert');
        }
        return _readApiJsonBounded(res);
    },
    async getEmergencyAlertStatus(id) {
        const res = await fetch('/api/emergency/alerts/' + encodeURIComponent(id) + '/status');
        if (!res.ok) throw new Error('Failed to fetch emergency status');
        return _readApiJsonBounded(res);
    },
    async listEmergencyWebhooks() {
        const res = await fetch('/api/emergency/webhooks');
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Failed to fetch emergency webhooks');
        }
        return _readApiJsonBounded(res);
    },
    async createEmergencyWebhook(payload) {
        const res = await fetch('/api/emergency/webhooks', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Failed to create emergency webhook');
        }
        return _readApiJsonBounded(res);
    },
    async patchEmergencyWebhook(id, payload) {
        const res = await fetch('/api/emergency/webhooks/' + encodeURIComponent(id), {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Failed to update emergency webhook');
        }
        return _readApiJsonBounded(res);
    },
    async rotateEmergencyWebhook(id) {
        const res = await fetch('/api/emergency/webhooks/' + encodeURIComponent(id) + '/rotate', { method: 'POST' });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Failed to rotate emergency webhook secret');
        }
        return _readApiJsonBounded(res);
    },
    async deleteEmergencyWebhook(id) {
        const res = await fetch('/api/emergency/webhooks/' + encodeURIComponent(id), { method: 'DELETE' });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Failed to delete emergency webhook');
        }
        return _readApiJsonBounded(res);
    },
    async listEmergencyCapFeeds() {
        const res = await fetch('/api/emergency/cap-feeds');
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Failed to fetch CAP feeds');
        }
        return _readApiJsonBounded(res);
    },
    async getEmergencyCapStatus() {
        const res = await fetch('/api/emergency/cap-feeds/status');
        if (!res.ok) throw new Error('Failed to fetch CAP feed status');
        return _readApiJsonBounded(res);
    },
    async createEmergencyCapFeed(payload) {
        const res = await fetch('/api/emergency/cap-feeds', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Failed to create CAP feed');
        }
        return _readApiJsonBounded(res);
    },
    async patchEmergencyCapFeed(id, payload) {
        const res = await fetch('/api/emergency/cap-feeds/' + encodeURIComponent(id), {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Failed to update CAP feed');
        }
        return _readApiJsonBounded(res);
    },
    async deleteEmergencyCapFeed(id) {
        const res = await fetch('/api/emergency/cap-feeds/' + encodeURIComponent(id), { method: 'DELETE' });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'Failed to delete CAP feed');
        }
        return _readApiJsonBounded(res);
    },
    async testEmergencyCapFeed(id) {
        const res = await fetch('/api/emergency/cap-feeds/' + encodeURIComponent(id) + '/test', { method: 'POST' });
        if (!res.ok) {
            const err = await readApiError(res);
            throw new Error(err || 'CAP test fetch failed');
        }
        return _readApiJsonBounded(res);
    },
};
