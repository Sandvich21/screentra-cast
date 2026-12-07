/* E-sign bridge page (package screentra.esign-bridge). Talks only to /api/esign-bridge/*.
 *   Connection – pairing (URL, CA, one-time code, fingerprint confirmation), health, queue
 *   Entries    – what kiosks sent through the bridge, with draft / document status from e-sign
 *   Forms      – the e-sign forms; make a ready-mapped layout from one
 *   Tools      – verify a PDF, linked kiosks, run e-sign on this host */
(function () {
  'use strict';
  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const TABS = [['connection', 'Connection'], ['entries', 'Entries'], ['forms', 'Forms'], ['tools', 'Tools']];
  const S = { tab: 'connection', status: null, probe: null, timer: null };
  const root = () => document.getElementById('esign-bridge-root');

  async function api(method, url, body, raw) {
    const init = { method, headers: {} };
    if (raw) { init.body = raw; init.headers['Content-Type'] = 'application/pdf'; }
    else if (body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
    const res = await fetch(url, init);
    const text = await res.text();
    let data; try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!res.ok) { const e = new Error((data && data.error) || `Request failed (HTTP ${res.status})`); e.status = res.status; e.data = data; throw e; }
    return data;
  }
  const fmt = (s) => { if (!s) return '—'; const d = new Date(s); return isNaN(d) ? esc(s) : esc(d.toLocaleString()); };
  const pill = (ok, text) => `<span style="display:inline-block;padding:.1em .6em;border-radius:999px;font-size:.78rem;font-weight:600;background:${ok === true ? '#14532d' : ok === false ? '#7f1d1d' : '#44403c'};color:#fff;">${esc(text)}</span>`;
  const card = (title, body) => `<div class="sys-card" style="padding:1rem 1.25rem;margin-bottom:1rem;"><div style="font-weight:600;margin-bottom:.5rem;">${esc(title)}</div>${body}</div>`;
  const input = 'width:100%;padding:.45rem .6rem;border-radius:6px;border:1px solid var(--border,#444);background:var(--bg-input,#111);color:inherit;';
  function flash(msg, bad) {
    const el = document.getElementById('eb-flash'); if (!el) return;
    el.textContent = msg; el.style.color = bad ? '#fca5a5' : '#86efac';
  }

  function frame() {
    root().innerHTML = `<div style="max-width:1100px;">
      <h2 style="margin:0 0 .25rem;">E-sign bridge</h2>
      <p style="margin:0 0 1rem;color:var(--text-dim,#888);font-size:.9rem;">Sends kiosk entries from interactive layouts to a separate Screentra E-sign server. Layouts stay here; people sign on e-sign.</p>
      <div role="tablist" style="display:flex;gap:.5rem;margin-bottom:1rem;">${TABS.map(([k, l]) => `<button type="button" class="btn ${k === S.tab ? 'btn-primary' : 'btn-secondary'} btn-sm" data-eb-tab="${k}">${esc(l)}</button>`).join('')}</div>
      <div id="eb-flash" role="status" style="min-height:1.2em;margin-bottom:.5rem;font-size:.85rem;"></div>
      <div id="eb-panel"></div></div>`;
    root().querySelectorAll('[data-eb-tab]').forEach((b) => b.addEventListener('click', () => { S.tab = b.dataset.ebTab; frame(); show(); }));
  }

  async function show() {
    const p = document.getElementById('eb-panel');
    p.innerHTML = '<p>Loading…</p>';
    try {
      S.status = await api('GET', '/api/esign-bridge/status');
      if (S.tab === 'connection') return connection(p);
      if (S.tab === 'entries') return entries(p);
      if (S.tab === 'forms') return forms(p);
      return tools(p);
    } catch (e) { p.innerHTML = `<p style="color:#fca5a5;">${esc(e.message)}</p>`; }
  }

  // ── Connection ───────────────────────────────────────────────────────────
  function connection(p) {
    const st = S.status;
    const parts = [];
    if (st.builtin_enabled) parts.push(card('Built-in E-signatures add-on is on', '<p style="color:#fde68a;">Only one of the two may serve the “E-signature form” destination. Turn off the built-in add-on under System → Add-ons to use the bridge. Its data stays where it is (moving it to the e-sign server is a separate step).</p>'));
    if (st.paired) {
      const c = st.config, h = st.health || {}, qu = st.queue || {};
      const reach = h.reachable === true ? pill(true, 'Connected') : h.reachable === false ? pill(false, 'Unreachable') : pill(null, 'Not checked yet');
      parts.push(card('Connection', `
        <div style="display:grid;grid-template-columns:max-content 1fr;gap:.35rem 1rem;font-size:.88rem;">
          <span>Status</span><span>${reach} ${h.last_error ? `<span style="color:#fca5a5;">${esc(h.last_error)}</span>` : ''}</span>
          <span>E-sign server</span><span><a href="${esc(c.url)}" target="_blank" rel="noopener">${esc(c.url)}</a> ${c.server_version ? `(v${esc(c.server_version)})` : ''} ${c.plain_http ? pill(false, 'plain HTTP') : ''}</span>
          <span>Trusted CA</span><span style="font-family:monospace;font-size:.78rem;">${c.custom_ca ? esc(c.ca_fingerprint) : 'Public certificate authorities'}</span>
          <span>E-sign key</span><span style="font-family:monospace;font-size:.78rem;">${esc(c.server_key_fingerprint)}</span>
          <span>This server's key</span><span style="font-family:monospace;font-size:.78rem;">${esc(c.peer_key_fingerprint)} · peer ${esc(c.peer_id)}</span>
          <span>Paired</span><span>${fmt(c.paired_at)} ${c.paired_by ? 'by ' + esc(c.paired_by) : ''} as “${esc(c.label)}”</span>
          <span>Last answer</span><span>${fmt(h.last_ok)} ${h.clock_skew_seconds != null && Math.abs(h.clock_skew_seconds) > 60 ? pill(false, `clock off by ${h.clock_skew_seconds}s`) : ''}</span>
          <span>Waiting entries</span><span>${esc(qu.pending || 0)} waiting · ${esc(qu.delivered || 0)} sent · ${esc(qu.failed || 0)} failed</span>
        </div>
        <div style="display:flex;gap:.5rem;margin-top:.75rem;flex-wrap:wrap;">
          <button class="btn btn-primary btn-sm" id="eb-ping">Test connection</button>
          <button class="btn btn-secondary btn-sm" id="eb-drain">Send waiting entries now</button>
          <button class="btn btn-secondary btn-sm" id="eb-sync">Send display list</button>
          <button class="btn btn-danger btn-sm" id="eb-unpair">Unpair…</button>
        </div>`));
    }
    parts.push(card(st.paired ? 'Pair again (replace this pairing)' : 'Pair with an e-sign server', pairForm()));
    p.innerHTML = parts.join('');
    wirePair(p);
    const on = (id, fn) => { const b = p.querySelector(id); if (b) b.addEventListener('click', fn); };
    on('#eb-ping', async () => { try { const r = await api('POST', '/api/esign-bridge/ping'); flash(r.ok ? 'E-sign answered and its signature checked out.' : r.error, !r.ok); show(); } catch (e) { flash(e.message, true); } });
    on('#eb-drain', async () => { try { const r = await api('POST', '/api/esign-bridge/drain'); flash(`Tried ${r.ran} entr${r.ran === 1 ? 'y' : 'ies'}.`); show(); } catch (e) { flash(e.message, true); } });
    on('#eb-sync', async () => { try { const r = await api('POST', '/api/esign-bridge/sync-displays'); flash(`Sent ${r.displays} display(s) to e-sign.`); } catch (e) { flash(e.message, true); } });
    on('#eb-unpair', async () => {
      const ok = window.App && App.confirm ? await App.confirm('Unpair the e-sign server?', 'Kiosk entries can no longer be sent until you pair again. Waiting entries stay queued. Revoke this peer on the e-sign server too.') : confirm('Unpair?');
      if (!ok) return;
      try { const r = await api('POST', '/api/esign-bridge/unpair'); flash(r.note); show(); } catch (e) { flash(e.message, true); }
    });
  }

  function pairForm() {
    const pr = S.probe;
    return `<ol style="margin:0 0 .75rem 1.1rem;padding:0;font-size:.85rem;color:var(--text-dim,#aaa);">
        <li>On the e-sign server: <b>Signage bridge → Create pairing code</b> (works once, 15 minutes).</li>
        <li>Enter its address. For a private certificate authority (e.g. the e-sign quick-start's Caddy CA) upload its root certificate.</li>
        <li>Check that both fingerprints match what the e-sign server shows, then pair.</li></ol>
      <label style="font-size:.82rem;">E-sign address</label><input id="eb-url" style="${input}" placeholder="https://esign.example.com" value="${esc(pr ? pr.url : (S.status.config ? S.status.config.url : ''))}">
      <label style="font-size:.82rem;display:block;margin-top:.5rem;">CA certificate (PEM), only for a private CA</label>
      <textarea id="eb-ca" rows="3" style="${input}font-family:monospace;font-size:.75rem;" placeholder="-----BEGIN CERTIFICATE-----">${esc(S.caPem || '')}</textarea>
      <input type="file" id="eb-ca-file" accept=".crt,.pem,.cer" style="margin-top:.25rem;font-size:.8rem;">
      <div style="margin-top:.5rem;"><button class="btn btn-secondary btn-sm" id="eb-probe">Check server</button></div>
      <div id="eb-probe-out">${pr ? probeView(pr) : ''}</div>`;
  }

  function probeView(pr) {
    const rows = [];
    rows.push(`<div>TLS: ${pr.https ? (pr.tls_verified ? pill(true, 'certificate trusted') : pill(false, 'certificate NOT trusted')) : pill(false, 'plain HTTP')} ${pr.tls_error ? `<span style="color:#fca5a5;font-size:.8rem;">${esc(pr.tls_error)}</span>` : ''}</div>`);
    if (pr.presented_chain && pr.presented_chain.length) rows.push(`<div style="font-size:.78rem;">Certificates the server presented (SHA-256):<br>${pr.presented_chain.map((f, i) => `<code>${i === 0 ? 'server' : 'chain ' + i}: ${esc(f)}</code>`).join('<br>')}</div>`);
    if (pr.ca_fingerprints && pr.ca_fingerprints.length) rows.push(`<label style="display:flex;gap:.5rem;align-items:flex-start;font-size:.85rem;"><input type="checkbox" id="eb-ok-ca"><span>The CA certificate's SHA-256 fingerprint is<br><code style="font-size:.8rem;">${esc(pr.ca_fingerprints[0])}</code><br>and it matches the e-sign host (<code>openssl x509 -in caddy-root.crt -noout -fingerprint -sha256</code>).</span></label>`);
    rows.push(`<label style="display:flex;gap:.5rem;align-items:flex-start;font-size:.85rem;"><input type="checkbox" id="eb-ok-key"><span>The e-sign key fingerprint is <code>${esc(pr.server_key_fingerprint)}</code> (e-sign v${esc(pr.server_version)}) and it matches <b>Signage bridge</b> on the e-sign server.</span></label>`);
    if (!pr.https) rows.push(`<label style="display:flex;gap:.5rem;align-items:flex-start;font-size:.85rem;"><input type="checkbox" id="eb-ok-http"><span>This is a trusted LAN: send entries (including PINs) without encryption.</span></label>`);
    (pr.warnings || []).forEach((w) => rows.push(`<div style="color:#fde68a;font-size:.82rem;">⚠ ${esc(w)}</div>`));
    if (pr.ready_to_pair) {
      rows.push(`<label style="font-size:.82rem;">Pairing code</label><input id="eb-code" style="${input}" placeholder="ABCD-EFGH-JKLM" autocomplete="off">
        <label style="font-size:.82rem;display:block;margin-top:.35rem;">Name for this signage server (shown on e-sign)</label><input id="eb-label" style="${input}" value="${esc(location.hostname + ' signage')}">
        <div style="margin-top:.5rem;"><button class="btn btn-primary btn-sm" id="eb-pair">Pair</button></div>`);
    } else {
      rows.push('<div style="color:#fca5a5;font-size:.85rem;">Fix the certificate trust first (upload the e-sign CA certificate), then check again.</div>');
    }
    return `<div style="margin-top:.75rem;display:flex;flex-direction:column;gap:.5rem;padding:.75rem;border:1px solid var(--border,#444);border-radius:8px;">${rows.join('')}</div>`;
  }

  function wirePair(p) {
    const file = p.querySelector('#eb-ca-file');
    if (file) file.addEventListener('change', async () => { if (file.files[0]) { const t = await file.files[0].text(); p.querySelector('#eb-ca').value = t; S.caPem = t; } });
    const probeBtn = p.querySelector('#eb-probe');
    if (probeBtn) probeBtn.addEventListener('click', async () => {
      S.caPem = p.querySelector('#eb-ca').value;
      flash('Checking…');
      try { S.probe = await api('POST', '/api/esign-bridge/probe', { url: p.querySelector('#eb-url').value, ca_pem: S.caPem || null }); flash(''); }
      catch (e) { S.probe = null; flash(e.message, true); }
      connection(p);
    });
    const pairBtn = p.querySelector('#eb-pair');
    if (pairBtn) pairBtn.addEventListener('click', async () => {
      const pr = S.probe;
      const caOk = p.querySelector('#eb-ok-ca');
      if (!p.querySelector('#eb-ok-key').checked || (caOk && !caOk.checked)) { flash('Compare and tick the fingerprints first.', true); return; }
      const httpOk = p.querySelector('#eb-ok-http');
      if (httpOk && !httpOk.checked) { flash('Confirm the plain-HTTP warning first.', true); return; }
      pairBtn.disabled = true; flash('Pairing…');
      try {
        const r = await api('POST', '/api/esign-bridge/pair', {
          url: pr.url, ca_pem: S.caPem || null, code: p.querySelector('#eb-code').value, label: p.querySelector('#eb-label').value,
          confirm_server_key_fingerprint: pr.server_key_fingerprint, confirm_ca_fingerprint: (pr.ca_fingerprints || [])[0] || null, allow_plain_http: !!(httpOk && httpOk.checked),
        });
        S.probe = null; S.caPem = '';
        flash(r.ping && r.ping.ok ? 'Paired. A signed test request went through and the answer verified.' : `Paired, but the test request failed: ${r.ping && r.ping.error}`, !(r.ping && r.ping.ok));
        show();
      } catch (e) { pairBtn.disabled = false; flash(e.message, true); }
    });
  }

  // ── Entries ──────────────────────────────────────────────────────────────
  async function entries(p) {
    const r = await api('GET', '/api/esign-bridge/entries?limit=100');
    const list = r.entries || [];
    const state = (e) => e.status === 'delivered' ? pill(true, e.duplicate ? 'sent (duplicate)' : 'sent') : e.status === 'queued' ? pill(null, 'waiting') : pill(false, e.status);
    p.innerHTML = card('Entries sent through the bridge', list.length ? `<table style="width:100%;font-size:.82rem;border-collapse:collapse;">
      <thead><tr style="text-align:left;"><th>When</th><th>Layout</th><th>Status</th><th>On e-sign</th><th></th></tr></thead><tbody>
      ${list.map((e) => `<tr style="border-top:1px solid var(--border,#333);"><td>${fmt(e.created_at)}</td><td>${esc(e.layout_name || e.layout_id)}</td>
        <td>${state(e)}${e.attempts > 1 ? ` <small>${esc(e.attempts)} tries</small>` : ''}${e.last_error ? `<br><small style="color:#fca5a5;">${esc(e.last_error)}</small>` : ''}${e.status === 'queued' && e.next_attempt_at ? `<br><small>next try ${fmt(e.next_attempt_at)}</small>` : ''}</td>
        <td>${e.draft_id ? `draft <code>${esc(String(e.draft_id).slice(0, 8))}</code>` : ''}${e.document_id ? `document <code>${esc(String(e.document_id).slice(0, 8))}</code>` : ''}${e.pending_confirmation ? ' (waiting for email confirmation)' : ''}</td>
        <td>${e.draft_id ? `<button class="btn btn-secondary btn-sm" data-draft="${esc(e.draft_id)}">Check</button>` : ''}${e.document_id ? `<button class="btn btn-secondary btn-sm" data-doc="${esc(e.document_id)}">Document</button>` : ''}</td></tr>
        <tr><td colspan="5" id="eb-detail-${esc(e.record_id)}"></td></tr>`).join('')}</tbody></table>` : '<p>No entries yet.</p>');
    p.querySelectorAll('[data-draft]').forEach((b) => b.addEventListener('click', async () => {
      const out = b.closest('tr').nextElementSibling.firstElementChild;
      try {
        const d = await api('GET', '/api/esign-bridge/drafts/' + encodeURIComponent(b.dataset.draft));
        out.innerHTML = `<div style="padding:.4rem .6rem;font-size:.82rem;">Draft status: ${d.status === 'signed' ? pill(true, 'signed') : d.status === 'open' ? pill(null, 'waiting for signature') : pill(false, d.status)}
          ${d.signer ? ` · ${esc(d.signer.name || '')}` : ''}${d.period ? ` · period ${esc(d.period)}` : ''}${(d.missing || []).length ? ` · ${esc(d.missing.length)} thing(s) still missing before it can be signed` : ''}
          ${d.document_id ? ` · <button class="btn btn-secondary btn-sm" data-doc="${esc(d.document_id)}">Signed document</button>` : ''}</div>`;
        out.querySelectorAll('[data-doc]').forEach((x) => x.addEventListener('click', () => docView(out, x.dataset.doc)));
      } catch (e) { out.innerHTML = `<small style="color:#fca5a5;">${esc(e.message)}</small>`; }
    }));
    p.querySelectorAll('[data-doc]').forEach((b) => b.addEventListener('click', () => docView(b.closest('tr').nextElementSibling.firstElementChild, b.dataset.doc)));
  }

  async function docView(out, id) {
    try {
      const d = await api('GET', '/api/esign-bridge/documents/' + encodeURIComponent(id));
      const doc = d.document || d;
      const revs = d.revisions || doc.revisions || [];
      const base = S.status && S.status.config ? S.status.config.url : '';
      const last = revs[0]; // newest first
      const who = last && last.signer ? (last.signer.name || '') : '';
      out.innerHTML = `<div style="padding:.4rem .6rem;font-size:.82rem;">${pill(true, 'sealed')} ${esc(doc.title || doc.template_name || '')} ${who ? '· ' + esc(who) : ''} · ${esc(revs.length)} revision(s)
        ${last ? ` · last sealed ${fmt(last.signed_at)}` : ''}
        ${last && last.pdf_sha256 ? `<br>PDF SHA-256 <code style="font-size:.75rem;">${esc(last.pdf_sha256)}</code>` : ''}
        ${base ? `<br><a href="${esc(base)}/" target="_blank" rel="noopener">Open the e-sign console</a> to download the PDF; check any copy under Tools → Verify a PDF.` : ''}</div>`;
    } catch (e) { out.innerHTML = `<small style="color:#fca5a5;">${esc(e.message)}</small>`; }
  }

  // ── Forms ────────────────────────────────────────────────────────────────
  async function forms(p) {
    const r = await api('GET', '/api/esign-bridge/templates');
    const list = r.templates || [];
    p.innerHTML = card('Forms on the e-sign server', list.length ? `<p style="font-size:.82rem;color:var(--text-dim,#aaa);">Forms are built on the e-sign server. Bind any interactive layout to one under Properties → “Send data to” → E-signature form, or make a ready-mapped layout here.</p>
      <table style="width:100%;font-size:.85rem;"><tbody>${list.map((t) => `<tr style="border-top:1px solid var(--border,#333);"><td>${esc(t.name)}</td><td><small>${esc(t.kind)} · v${esc(t.version)}</small></td>
        <td style="text-align:right;"><select data-identity="${esc(t.id)}" style="font-size:.8rem;"><option value="pin">Employee code + PIN</option><option value="kiosk">Signed-in kiosk person</option><option value="anonymous">Anonymous</option><option value="external">Name + email</option></select>
        <select data-mode="${esc(t.id)}" style="font-size:.8rem;"><option value="entry">One form per submit</option><option value="append_row">Add a row to the person's draft</option></select>
        <button class="btn btn-secondary btn-sm" data-starter="${esc(t.id)}">Make layout</button></td></tr>`).join('')}</tbody></table>` : '<p>No forms on the e-sign server.</p>');
    p.querySelectorAll('[data-starter]').forEach((b) => b.addEventListener('click', async () => {
      const id = b.dataset.starter;
      const identity = p.querySelector(`[data-identity="${CSS.escape(id)}"]`).value, mode = p.querySelector(`[data-mode="${CSS.escape(id)}"]`).value;
      try {
        const r2 = await api('POST', `/api/esign-bridge/templates/${encodeURIComponent(id)}/starter-layout`, { binding: { template_id: id, identity, mode, period: mode === 'append_row' ? 'week' : 'none', signature_required: true } });
        flash(`Layout “${r2.layout.name}” created. Open it in the editor, adjust and publish.`);
      } catch (e) { flash(e.message, true); }
    }));
  }

  // ── Tools ────────────────────────────────────────────────────────────────
  async function tools(p) {
    const parts = [];
    if (S.status.paired) {
      parts.push(card('Verify a PDF', `<p style="font-size:.82rem;">Checks with the e-sign server that a PDF is an unmodified document it sealed.</p><input type="file" id="eb-pdf" accept="application/pdf,.pdf"> <span id="eb-pdf-out"></span>`));
      parts.push(card('Kiosks linked to these displays', '<div id="eb-kiosks">Loading…</div><p style="font-size:.78rem;color:var(--text-dim,#aaa);">Kiosks are linked to displays on the e-sign server (Settings → Devices); “Signed-in kiosk person” layouts use them.</p>'));
    }
    parts.push(card("I don't have an e-sign server", '<div id="eb-local">Loading…</div>'));
    p.innerHTML = parts.join('');
    const pdf = p.querySelector('#eb-pdf');
    if (pdf) pdf.addEventListener('change', async () => {
      const out = p.querySelector('#eb-pdf-out'); if (!pdf.files[0]) return;
      out.textContent = 'Checking…';
      try { const v = await api('POST', '/api/esign-bridge/verify', undefined, pdf.files[0]); out.innerHTML = v.valid ? `${pill(true, 'Valid seal')} ${esc(v.title || '')} ${v.document_id ? `<code>${esc(v.document_id)}</code>` : ''}` : `${pill(false, 'Not valid')} ${esc(v.reason || '')}`; }
      catch (e) { out.innerHTML = `<span style="color:#fca5a5;">${esc(e.message)}</span>`; }
    });
    const k = p.querySelector('#eb-kiosks');
    if (k) { try { const r = await api('GET', '/api/esign-bridge/kiosks'); k.innerHTML = (r.kiosks || []).length ? `<ul>${r.kiosks.map((x) => `<li>${esc(x.name)} → display <code>${esc(x.client_id)}</code></li>`).join('')}</ul>` : '<p>No kiosk is linked to a display of this server yet.</p>'; } catch (e) { k.innerHTML = `<span style="color:#fca5a5;">${esc(e.message)}</span>`; } }
    try {
      const d = await api('GET', '/api/esign-bridge/local-deploy');
      p.querySelector('#eb-local').innerHTML = `<p style="font-size:.85rem;">Run Screentra E-sign on this host (or any Debian/Ubuntu machine) with Docker Compose, then pair with it. Run these yourself as root: this signage server never gets Docker access.</p>
        <ul style="font-size:.82rem;">${d.requirements.map((r) => `<li>${esc(r)}</li>`).join('')}</ul>
        <pre style="white-space:pre-wrap;font-size:.78rem;background:#0b0b0b;padding:.6rem;border-radius:6px;">${esc(d.commands.join('\n'))}</pre>
        <ol style="font-size:.82rem;">${d.then.map((t) => `<li>${esc(t)}</li>`).join('')}</ol>
        <ul style="font-size:.78rem;color:var(--text-dim,#aaa);">${d.notes.map((t) => `<li>${esc(t)}</li>`).join('')}</ul><p style="font-size:.78rem;">More: ${esc(d.doc)}</p>`;
    } catch (e) { p.querySelector('#eb-local').textContent = e.message; }
  }

  window.EsignBridgeAdmin = {
    async load() {
      if (!root()) return;
      frame(); await show();
      clearInterval(S.timer);
      // Keep the connection health fresh while the page is open.
      S.timer = setInterval(() => {
        const page = document.getElementById('page-esign-bridge');
        if (!page || !page.classList.contains('active')) { clearInterval(S.timer); return; }
        if (S.tab === 'connection' && !S.probe && !document.activeElement?.closest?.('#eb-panel')) show();
      }, 15000);
    },
  };
})();
