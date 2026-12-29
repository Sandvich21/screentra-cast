/* Google Workspace directory (core settings, not an add-on).
 * Lives in System → Google Workspace. The service-account JSON and the OAuth
 * client secret are write-only: the server never sends them back. Sign in with
 * Google is stored but not used. */
(function () {
  'use strict';
  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const root = () => document.getElementById('google-directory-root');
  const input = 'width:100%;padding:.45rem .6rem;border-radius:6px;border:1px solid var(--border,#444);background:var(--bg-input,#111);color:inherit;box-sizing:border-box;';
  const S = { settings: null, keyText: '', loaded: false, loading: false };

  async function api(method, url, body) {
    const init = { method, headers: {} };
    if (body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
    const res = await fetch(url, init);
    const text = await res.text();
    let data; try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!res.ok) {
      const e = new Error((data && data.error) || `Request failed (HTTP ${res.status})`);
      e.status = res.status;
      throw e;
    }
    return data;
  }

  function flash(msg, bad) {
    const el = document.getElementById('gd-flash');
    if (!el) return;
    el.textContent = msg || '';
    el.style.color = bad ? '#fca5a5' : '#86efac';
  }

  function when(s) {
    if (!s) return 'Never';
    const d = new Date(s);
    return isNaN(d) ? s : d.toLocaleString();
  }

  function statusLine(label, at, status, count, error) {
    if (!at && !status) return `<div><strong>${esc(label)}:</strong> not run yet</div>`;
    const ok = status === 'ok';
    const detail = ok ? `${count == null ? '' : count + ' people'}` : (error || status || 'failed');
    return `<div><strong>${esc(label)}:</strong> ${esc(when(at))} — ${ok ? 'ok' : 'error'}${detail ? ` (${esc(detail)})` : ''}</div>`;
  }

  function frame(settings) {
    const oauth = (settings && settings.oauth) || {};
    const interval = String((settings && settings.sync_interval_secs) || 900);
    const el = root();
    if (!el) return;
    el.innerHTML = `<div>
      <p style="margin:0 0 1rem;color:var(--text-dim,#888);font-size:.9rem;">Sync the staff directory so a kiosk sign-out form can offer names after a few characters. Players never talk to Google; only this server does. The key is encrypted on disk and is not shown again after you save it.</p>
      <div id="gd-flash" role="status" style="min-height:1.2em;margin-bottom:.75rem;font-size:.85rem;"></div>
      <div class="sys-card" style="padding:1rem 1.25rem;margin-bottom:1rem;">
        <div style="font-weight:600;margin-bottom:.75rem;">Directory sync</div>
        <label style="display:block;margin-bottom:.7rem;">Workspace admin email to impersonate
          <input id="gd-admin" type="email" autocomplete="off" value="${esc(settings && settings.admin_email || '')}" placeholder="admin@example.com" style="${input};margin-top:.25rem;">
        </label>
        <label style="display:block;margin-bottom:.7rem;">Customer id or domain <span style="color:var(--text-dim,#888);font-weight:400;">(optional — blank uses the admin's own customer)</span>
          <input id="gd-customer" autocomplete="off" value="${esc(settings && settings.customer || '')}" placeholder="example.com" style="${input};margin-top:.25rem;">
        </label>
        <label style="display:block;margin-bottom:.7rem;">Sync interval
          <select id="gd-interval" style="${input};margin-top:.25rem;">
            ${[['300', '5 minutes'], ['900', '15 minutes'], ['1800', '30 minutes'], ['3600', '60 minutes']].map(([v, l]) => `<option value="${v}" ${interval === v ? 'selected' : ''}>${l}</option>`).join('')}
          </select>
        </label>
        <label style="display:block;margin-bottom:.4rem;">Service account JSON key
          <input id="gd-key" type="file" accept="application/json,.json" style="display:block;margin-top:.35rem;">
        </label>
        <div style="font-size:.85rem;color:var(--text-dim,#888);margin-bottom:.75rem;">${settings && settings.configured ? `Key saved for <code>${esc(settings.client_email || 'service account')}</code>. Upload a new file to replace it. The key is not sent back to the browser.` : 'No key saved yet.'}</div>
        <div style="display:flex;gap:.5rem;flex-wrap:wrap;">
          <button type="button" class="btn btn-primary" id="gd-save">Save</button>
          <button type="button" class="btn btn-secondary" id="gd-test">Test connection</button>
          <button type="button" class="btn btn-secondary" id="gd-sync">Sync now</button>
          ${settings && settings.configured ? '<button type="button" class="btn btn-secondary" id="gd-clear">Remove key</button>' : ''}
        </div>
        <div id="gd-status" style="margin-top:.9rem;font-size:.9rem;display:flex;flex-direction:column;gap:.25rem;">
          ${statusLine('Last sync', settings && settings.last_sync_at, settings && settings.last_sync_status, settings && settings.last_sync_count, settings && settings.last_sync_error)}
          ${statusLine('Last test', settings && settings.last_test_at, settings && settings.last_test_status, settings && settings.last_test_count, settings && settings.last_test_error)}
        </div>
      </div>
      <div class="sys-card" style="padding:1rem 1.25rem;margin-bottom:1rem;opacity:.95;">
        <div style="font-weight:600;margin-bottom:.35rem;">Sign in with Google</div>
        <p style="margin:.25rem 0 .75rem;color:var(--text-dim,#888);font-size:.85rem;">Not available yet. These values are saved for a later release and are not used to sign anyone in. Google requires the redirect to be an <strong>HTTPS hostname</strong> (for example <code>lobby.example.com</code>). A bare IP address is rejected.</p>
        <label style="display:block;margin-bottom:.7rem;">OAuth client id
          <input id="gd-oauth-id" autocomplete="off" value="${esc(oauth.client_id || '')}" placeholder="….apps.googleusercontent.com" style="${input};margin-top:.25rem;">
        </label>
        <label style="display:block;margin-bottom:.4rem;">OAuth client secret
          <input id="gd-oauth-secret" type="password" autocomplete="new-password" value="" placeholder="${oauth.client_secret_set ? 'Saved — enter a new secret to replace it' : 'Not saved'}" style="${input};margin-top:.25rem;">
        </label>
        <div style="font-size:.85rem;color:var(--text-dim,#888);margin-bottom:.7rem;">${oauth.client_secret_set ? 'A secret is saved and is not shown again.' : 'No secret saved.'}</div>
        <label style="display:block;margin-bottom:.7rem;">Redirect hostname
          <input id="gd-oauth-host" autocomplete="off" value="${esc(oauth.redirect_host || '')}" placeholder="lobby.example.com" style="${input};margin-top:.25rem;">
        </label>
        <button type="button" class="btn btn-secondary" id="gd-oauth-save">Save sign-in details</button>
      </div>
    </div>`;
    document.getElementById('gd-key').addEventListener('change', (e) => {
      const file = e.target.files && e.target.files[0];
      S.keyText = '';
      if (!file) return;
      const reader = new FileReader();
      reader.onload = () => { S.keyText = String(reader.result || ''); };
      reader.readAsText(file);
    });
    document.getElementById('gd-save').onclick = () => save(false);
    const clear = document.getElementById('gd-clear');
    if (clear) clear.onclick = () => save(true);
    document.getElementById('gd-test').onclick = () => run('test');
    document.getElementById('gd-sync').onclick = () => run('sync');
    document.getElementById('gd-oauth-save').onclick = () => save(false);
    S.loaded = true;
  }

  function formBody(clearKey) {
    const secret = document.getElementById('gd-oauth-secret').value;
    const body = {
      admin_email: document.getElementById('gd-admin').value.trim(),
      customer: document.getElementById('gd-customer').value.trim(),
      sync_interval_secs: Number(document.getElementById('gd-interval').value),
      oauth_client_id: document.getElementById('gd-oauth-id').value.trim(),
      oauth_redirect_host: document.getElementById('gd-oauth-host').value.trim(),
      clear_key: !!clearKey,
    };
    if (S.keyText) body.service_account_json = S.keyText;
    if (secret) body.oauth_client_secret = secret;
    return body;
  }

  async function save(clearKey) {
    flash(clearKey ? 'Removing key…' : 'Saving…');
    try {
      const data = await api('PUT', '/api/google-directory', formBody(clearKey));
      S.settings = data;
      S.keyText = '';
      frame(data);
      flash(clearKey ? 'Key removed.' : 'Saved. The key is stored encrypted and is not shown again.');
    } catch (e) { flash(e.message, true); }
  }

  async function run(kind) {
    flash(kind === 'test' ? 'Asking Google how many people are in the directory…' : 'Syncing…');
    try {
      const data = await api('POST', kind === 'test' ? '/api/google-directory/test' : '/api/google-directory/sync');
      if (data.settings) { S.settings = data.settings; frame(data.settings); }
      flash(kind === 'test' ? `Connection ok. ${data.users} ${data.users === 1 ? 'person' : 'people'} found.` : `Synced ${data.users} ${data.users === 1 ? 'person' : 'people'}.`);
    } catch (e) { flash(e.message, true); }
  }

  function hasForm() {
    const el = root();
    return !!(el && el.querySelector('#gd-save'));
  }

  async function load(force) {
    const el = root();
    if (!el) return;
    if (!force && (S.loading || (S.loaded && hasForm()))) return;
    S.loading = true;
    if (!hasForm()) el.innerHTML = '<p>Loading…</p>';
    try {
      S.settings = await api('GET', '/api/google-directory');
      frame(S.settings);
    } catch (e) {
      S.loaded = false;
      el.innerHTML = `<div class="sys-card" style="padding:1rem 1.25rem;"><p style="color:#fca5a5;margin:0;">${esc(e.message)}</p></div>`;
    } finally {
      S.loading = false;
    }
  }

  window.GoogleDirectoryAdmin = { load, isLoaded: () => S.loaded && hasForm() };
})();
