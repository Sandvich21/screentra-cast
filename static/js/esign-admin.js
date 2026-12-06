/* E-Signatures page in the admin console: documents, per-person timesheets,
 * signing a form here (the signer confirms with code + PIN), signers, kiosk
 * links, seal verification, form templates and the audit log. Talks only to
 * /api/esign/*. */
(function () {
  'use strict';
  const F = window.EsignForm, X = window.EsignExpr, esc = F.esc;
  const TABS = [['documents', 'Documents'], ['drafts', 'Drafts'], ['timesheets', 'Timesheets'], ['new', 'Fill & sign'], ['templates', 'Forms'], ['signers', 'Signers'], ['kiosks', 'Kiosks'], ['verify', 'Verify a PDF'], ['audit', 'Audit log']];
  const S = { tab: 'documents', templates: [], signers: [], filter: { kind: '', signer: '', q: '' }, draftStatus: 'open', session: null, form: null, pad: null, template: null, editing: null, draft: null, status: null };

  async function api(method, url, body, raw) {
    const init = { method, headers: {} };
    if (S.session) init.headers['X-Esign-Session'] = S.session.token;
    if (raw) { init.body = raw; init.headers['Content-Type'] = 'application/pdf'; }
    else if (body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
    const res = await fetch(url, init);
    const text = await res.text();
    let data; try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!res.ok) { const e = new Error((data && data.error) || `Request failed (HTTP ${res.status})`); e.status = res.status; e.data = data; throw e; }
    return data;
  }
  async function download(url, fallbackName) {
    const res = await fetch(url);
    if (!res.ok) { let m = `Download failed (HTTP ${res.status})`; try { m = (await res.json()).error || m; } catch (_) {} throw new Error(m); }
    const blob = await res.blob();
    const cd = res.headers.get('Content-Disposition') || '';
    const m = /filename="([^"]+)"/.exec(cd);
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob); a.download = (m && m[1]) || fallbackName;
    document.body.appendChild(a); a.click(); a.remove();
    setTimeout(() => URL.revokeObjectURL(a.href), 5000);
  }
  function toast(msg, kind) {
    let box = document.getElementById('es-admin-toast');
    if (!box) { box = document.createElement('div'); box.id = 'es-admin-toast'; box.className = 'es-flash'; document.body.appendChild(box); }
    box.textContent = msg; box.dataset.kind = kind || 'ok'; box.hidden = false;
    clearTimeout(toast._t); toast._t = setTimeout(() => { box.hidden = true; }, 5000);
  }
  const fmtTime = (s) => { if (!s) return ''; const d = new Date(s); return isNaN(d) ? esc(s) : esc(d.toLocaleString(undefined, { year: 'numeric', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' })); };
  const kindLabel = (k) => ({ timesheet: 'Timesheet', requisition: 'Requisition' })[k] || k;
  const root = () => document.getElementById('esign-root');
  const panel = () => document.getElementById('es-panel');

  function frame() {
    root().innerHTML = `
      <div class="es-admin">
        <div class="es-toolbar"><div><h2 class="es-h1">E-Signatures</h2><p class="es-muted es-small">Forms filled in at a kiosk, here, or from an interactive layout, signed and sealed as PDFs with an audit trail. ${S.status ? `Seal key ${esc(S.status.seal.key)}.` : ''}</p></div></div>
        <div class="es-tabs-admin" role="tablist">${TABS.map(([k, l]) => `<button type="button" class="es-tabbtn${k === S.tab ? ' es-tabbtn-on' : ''}" data-tab="${k}" role="tab">${esc(l)}</button>`).join('')}</div>
        <div class="es-panel" id="es-panel"></div>
      </div>`;
    root().querySelectorAll('[data-tab]').forEach((b) => b.addEventListener('click', () => { S.tab = b.dataset.tab; if (S.tab !== 'new') S.draft = null; frame(); show(); }));
  }

  async function show() {
    const p = panel();
    p.innerHTML = '<p class="es-muted">Loading…</p>';
    try { await ({ documents, drafts, timesheets, new: newForm, signers, kiosks, verify, templates, audit })[S.tab](p); }
    catch (e) { p.innerHTML = `<p class="es-err">${esc(e.message)}</p>`; }
  }

  // ── Documents ────────────────────────────────────────────────────────────
  async function documents(p) {
    const qs = new URLSearchParams(Object.entries(S.filter).filter(([, v]) => v));
    const [d, sg] = await Promise.all([api('GET', '/api/esign/documents?' + qs), api('GET', '/api/esign/signers')]);
    S.signers = sg.signers || [];
    const docs = d.documents || [];
    p.innerHTML = `
      <div class="es-toolbar">
        <div class="es-row" style="margin-top:0">
          <select class="es-input" id="es-f-kind" style="width:auto"><option value="">All forms</option><option value="timesheet">Timesheets</option><option value="requisition">Requisitions</option></select>
          <select class="es-input" id="es-f-signer" style="width:auto"><option value="">Everyone</option>${S.signers.map((s) => `<option value="${esc(s.id)}">${esc(s.name)} (${esc(s.code)})</option>`).join('')}</select>
          <input class="es-input" id="es-f-q" placeholder="Search titles" style="width:220px" value="${esc(S.filter.q)}">
        </div>
        <div class="es-row" style="margin-top:0">
          <button type="button" class="es-btn es-btn-ghost" data-export="timesheet">Export timesheets (CSV)</button>
          <button type="button" class="es-btn es-btn-ghost" data-export="requisition">Export requisitions (CSV)</button>
        </div>
      </div>
      <div class="es-tablewrap"><table class="es-table es-list"><thead><tr><th>Title</th><th>Form</th><th>Signed by</th><th>Period</th><th class="es-r">Total</th><th>Rev.</th><th>Last signed</th><th></th></tr></thead>
      <tbody>${docs.map((x) => `<tr><td>${esc(x.title)}</td><td>${esc(kindLabel(x.kind))}</td><td>${esc(x.signer.name)} <span class="es-muted">${esc(x.signer.code)}</span></td><td>${esc(x.period || '')}</td><td class="es-r">${esc(x.amount || '')}</td><td>${esc(x.current_revision)}</td><td>${fmtTime(x.updated_at)}</td><td><button type="button" class="es-btn es-btn-ghost" data-open="${esc(x.id)}">Open</button></td></tr>`).join('') || '<tr><td colspan="8" class="es-muted">No signed documents yet. Use Fill & sign, or set up a kiosk.</td></tr>'}</tbody></table></div>
      <div id="es-doc"></div>`;
    p.querySelector('#es-f-kind').value = S.filter.kind;
    p.querySelector('#es-f-signer').value = S.filter.signer;
    p.querySelector('#es-f-kind').addEventListener('change', (e) => { S.filter.kind = e.target.value; show(); });
    p.querySelector('#es-f-signer').addEventListener('change', (e) => { S.filter.signer = e.target.value; show(); });
    p.querySelector('#es-f-q').addEventListener('change', (e) => { S.filter.q = e.target.value.trim(); show(); });
    p.querySelectorAll('[data-export]').forEach((b) => b.addEventListener('click', async () => {
      const qs2 = new URLSearchParams({ kind: b.dataset.export }); if (S.filter.signer) qs2.set('signer', S.filter.signer);
      try { await download('/api/esign/export.csv?' + qs2, `esign-${b.dataset.export}.csv`); toast('CSV exported'); } catch (e) { toast(e.message, 'bad'); }
    }));
    p.querySelectorAll('[data-open]').forEach((b) => b.addEventListener('click', () => openDoc(b.dataset.open)));
  }

  async function openDoc(id) {
    const box = document.getElementById('es-doc');
    const d = await api('GET', '/api/esign/documents/' + encodeURIComponent(id));
    const ev = await api('GET', '/api/esign/audit?document=' + encodeURIComponent(id));
    const latest = d.revisions[0];
    box.innerHTML = `
      <div class="es-card">
        <div class="es-toolbar"><div><h3 class="es-h3">${esc(d.document.title)}</h3><div class="es-muted es-small">${esc(kindLabel(d.document.kind))} · document <span class="es-mono">${esc(d.document.id)}</span> · signed by ${esc(d.document.signer.name)} (${esc(d.document.signer.code)})</div></div>
        <div class="es-row" style="margin-top:0"><button type="button" class="es-btn es-btn-ghost" data-correct="${esc(d.document.id)}">Correct (new revision)</button><button type="button" class="es-btn es-btn-ghost" data-close>Close</button></div></div>
        <div id="es-doc-form"></div>
        <h3 class="es-h3">Revisions</h3>
        <table class="es-table es-list"><thead><tr><th>Rev.</th><th>Signed</th><th>Where</th><th>Reason</th><th>Seal (content SHA-256)</th><th></th></tr></thead><tbody>
        ${d.revisions.map((r) => `<tr><td>${esc(r.revision)}${r.revision === d.document.current_revision ? ' <span class="es-badge es-badge-ok">current</span>' : ' <span class="es-badge es-badge-warn">superseded</span>'}</td><td>${fmtTime(r.signed_at)}</td><td>${esc(r.origin)}${r.client_ip ? ` <span class="es-muted">${esc(r.client_ip)}</span>` : ''}</td><td>${esc(r.reason || '')}</td><td class="es-mono es-small">${esc(r.content_sha256.slice(0, 24))}…</td><td><button type="button" class="es-btn es-btn-ghost" data-pdf="${esc(r.revision)}">PDF</button> <button type="button" class="es-btn es-btn-ghost" data-check="${esc(r.revision)}">Check seal</button> <span data-check-out="${esc(r.revision)}"></span></td></tr>`).join('')}
        </tbody></table>
        <h3 class="es-h3">Audit trail</h3>
        <table class="es-table es-list"><thead><tr><th>When</th><th>What</th><th>Who</th><th>Where</th></tr></thead><tbody>${(ev.events || []).map((e) => `<tr><td>${fmtTime(e.at)}</td><td>${esc(e.action)}</td><td>${esc(e.actor || '')}</td><td>${esc(e.origin || '')} ${esc(e.client_ip || '')}</td></tr>`).join('')}</tbody></table>
      </div>`;
    if (d.definition && latest) F.render(box.querySelector('#es-doc-form'), d.definition, { values: latest.data, readOnly: true });
    box.querySelector('[data-close]').addEventListener('click', () => { box.innerHTML = ''; });
    box.querySelectorAll('[data-pdf]').forEach((b) => b.addEventListener('click', async () => { try { await download(`/api/esign/documents/${encodeURIComponent(id)}/revisions/${b.dataset.pdf}/pdf`, 'document.pdf'); } catch (e) { toast(e.message, 'bad'); } }));
    box.querySelectorAll('[data-check]').forEach((b) => b.addEventListener('click', async () => {
      const out = box.querySelector(`[data-check-out="${b.dataset.check}"]`);
      try { const v = await api('GET', `/api/esign/documents/${encodeURIComponent(id)}/revisions/${b.dataset.check}/verify`); out.innerHTML = v.valid ? '<span class="es-badge es-badge-ok">seal valid</span>' : '<span class="es-badge es-badge-bad">SEAL BROKEN</span>'; }
      catch (e) { out.innerHTML = `<span class="es-badge es-badge-bad">${esc(e.message)}</span>`; }
    }));
    box.querySelector('[data-correct]').addEventListener('click', () => {
      S.editing = { id: d.document.id, title: d.document.title, signer: d.document.signer, values: latest.data, template_id: d.document.template_id, definition: d.definition };
      S.tab = 'new'; frame(); show();
    });
    box.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }

  // ── Timesheets per person ────────────────────────────────────────────────
  async function timesheets(p) {
    const d = await api('GET', '/api/esign/timesheets');
    const people = d.people || [];
    p.innerHTML = people.length ? people.map((x) => `
      <div class="es-card"><div class="es-toolbar"><h3 class="es-h3">${esc(x.signer.name)} <span class="es-muted">${esc(x.signer.code)}</span></h3><div><b>${esc(X.display(x.total_hours, 'hours'))}</b> h in ${x.weeks.length} week(s)</div></div>
      <table class="es-table es-list"><thead><tr><th>Week starting</th><th class="es-r">Hours</th><th>Rev.</th><th></th></tr></thead><tbody>${x.weeks.map((w) => `<tr><td>${esc(w.week_start || '')}</td><td class="es-r">${esc(X.display(w.hours, 'hours'))}</td><td>${esc(w.revision)}</td><td><button type="button" class="es-btn es-btn-ghost" data-open="${esc(w.document_id)}">Open</button></td></tr>`).join('')}</tbody></table></div>`).join('') + '<div id="es-doc"></div>'
      : '<p class="es-muted">No timesheets yet.</p><div id="es-doc"></div>';
    p.querySelectorAll('[data-open]').forEach((b) => b.addEventListener('click', () => openDoc(b.dataset.open)));
  }

  // ── Fill & sign in the console ───────────────────────────────────────────
  async function newForm(p) {
    const t = await api('GET', '/api/esign/templates');
    S.templates = (t.templates || []).filter((x) => !x.archived);
    const ed = S.editing, dr = S.draft;
    p.innerHTML = `
      ${dr ? `<div class="es-correction"><b>Signing the draft "${esc(dr.title)}".</b> ${dr.signer ? `Only ${esc(dr.signer.name)} can sign it.` : 'Anyone with a code and PIN can sign it.'} Check and complete the form, then sign.</div>` : ed ? `<div class="es-correction"><b>Correcting "${esc(ed.title)}".</b> ${esc(ed.signer.name)} must confirm with their code and PIN. Signing creates a new revision; earlier revisions stay on record.
        <label class="es-field"><span class="es-label">Reason for the correction <b class="es-req">*</b></span><input class="es-input" id="es-reason" maxlength="300"></label></div>` :
        `<label class="es-field" style="max-width:420px"><span class="es-label">Form</span><select class="es-input" id="es-tpl">${S.templates.map((x) => `<option value="${esc(x.id)}">${esc(x.name)}</option>`).join('')}</select></label>`}
      <div class="es-card" id="es-who"></div>
      <div id="es-newform"></div>
      <div id="es-signbox" hidden>
        <h3 class="es-h3">Sign</h3>
        <label class="es-consent"><input type="checkbox" id="es-consent"> <span id="es-consent-text"></span></label>
        <div id="es-sigpad"></div>
        <p class="es-err" id="es-sign-err"></p>
        <div class="es-row es-row-end">${ed ? '<button type="button" class="es-btn es-btn-ghost" id="es-cancel-edit">Cancel correction</button>' : ''}${dr ? '<button type="button" class="es-btn es-btn-ghost" id="es-cancel-edit">Back to drafts</button>' : ''}<button type="button" class="es-btn es-btn-primary" id="es-sign-go">Sign and seal</button></div>
      </div>`;
    const pick = () => {
      const fixed = ed || dr;
      S.template = fixed ? { id: fixed.template_id, definition: fixed.definition } : S.templates.find((x) => x.id === p.querySelector('#es-tpl').value);
      if (!S.template) return;
      S.form = F.render(p.querySelector('#es-newform'), S.template.definition, { values: fixed ? fixed.values : undefined });
      p.querySelector('#es-consent-text').textContent = S.template.definition.consent_text;
    };
    if (!ed && !dr) p.querySelector('#es-tpl').addEventListener('change', pick);
    pick();
    renderWho(p);
    const cancel = p.querySelector('#es-cancel-edit');
    if (cancel) cancel.addEventListener('click', () => { if (dr) { S.draft = null; S.tab = 'drafts'; frame(); } S.editing = null; show(); });
    p.querySelector('#es-sign-go').addEventListener('click', async () => {
      const err = p.querySelector('#es-sign-err'); err.textContent = '';
      if (!p.querySelector('#es-consent').checked) { err.textContent = 'The signer must tick the consent box.'; return; }
      if (!S.pad || S.pad.isEmpty()) { err.textContent = 'Draw or type the signature.'; return; }
      const body = { template_id: S.template.id, values: S.form.getValues(), signature: S.pad.get(), consent: true };
      if (dr) { body.draft_id = dr.id; body.draft_version = dr.version; }
      try {
        let r;
        if (ed) { body.reason = (p.querySelector('#es-reason').value || '').trim(); r = await api('POST', `/api/esign/documents/${encodeURIComponent(ed.id)}/revisions`, body); }
        else r = await api('POST', '/api/esign/documents', body);
        toast(`Signed: ${r.title} (revision ${r.revision})`);
        await api('POST', '/api/esign/logout', {}).catch(() => {});
        S.session = null; S.editing = null; S.draft = null; S.tab = 'documents'; frame(); await show(); openDoc(r.document_id);
      } catch (e) {
        if (e.status === 422 && e.data) { S.form.setErrors(e.data.errors, e.data.mismatches); err.textContent = e.message; }
        else if (e.status === 401) { S.session = null; renderWho(p); err.textContent = e.message; }
        else if (e.status === 409 && dr) { err.textContent = e.message + ' Open it again from Drafts.'; }
        else err.textContent = e.message;
      }
    });
  }

  function renderWho(p) {
    const box = p.querySelector('#es-who');
    const sign = p.querySelector('#es-signbox');
    if (S.session) {
      box.innerHTML = `Signing as <b>${esc(S.session.signer.name)}</b> (${esc(S.session.signer.code)}). <button type="button" class="es-btn es-btn-ghost" id="es-who-out">Switch person</button>`;
      box.querySelector('#es-who-out').addEventListener('click', async () => { await api('POST', '/api/esign/logout', {}).catch(() => {}); S.session = null; renderWho(p); });
      sign.hidden = false;
      S.pad = F.signaturePad(p.querySelector('#es-sigpad'), { name: S.session.signer.name });
      return;
    }
    sign.hidden = true;
    const ed = S.editing, who = ed ? ed.signer : (S.draft && S.draft.signer);
    box.innerHTML = `<div class="es-small es-muted">The person signing confirms who they are. ${ed ? `Only ${esc(ed.signer.name)} can sign this correction.` : ''}</div>
      <form class="es-row" id="es-who-form" style="margin-top:8px" autocomplete="off"><input class="es-input" id="es-who-code" placeholder="Employee code" style="width:160px" value="${who ? esc(who.code) : ''}"><input class="es-input" id="es-who-pin" type="password" inputmode="numeric" placeholder="PIN" style="width:120px" autocomplete="off"><button class="es-btn es-btn-primary" type="submit">Confirm signer</button><span class="es-err" id="es-who-err"></span></form>`;
    box.querySelector('#es-who-form').addEventListener('submit', async (ev) => {
      ev.preventDefault();
      try { S.session = await api('POST', '/api/esign/identify', { code: box.querySelector('#es-who-code').value, pin: box.querySelector('#es-who-pin').value }); renderWho(p); }
      catch (e) { box.querySelector('#es-who-err').textContent = e.message; box.querySelector('#es-who-pin').value = ''; }
    });
  }

  // ── Signers ──────────────────────────────────────────────────────────────
  async function signers(p) {
    const d = await api('GET', '/api/esign/signers');
    S.signers = d.signers || [];
    p.innerHTML = `
      <div class="es-card"><h3 class="es-h3">Add a person</h3>
        <form class="es-row" id="es-add-signer" autocomplete="off" style="flex-wrap:wrap">
          <input class="es-input" name="code" placeholder="Employee code" style="width:150px" required>
          <input class="es-input" name="name" placeholder="Full name" style="width:220px" required>
          <input class="es-input" name="email" placeholder="Email (optional)" style="width:220px">
          <input class="es-input" name="pin" type="password" inputmode="numeric" placeholder="PIN (4-8 digits)" style="width:160px" autocomplete="new-password" required>
          <input class="es-input" name="groups" placeholder="Groups, e.g. Maintenance, Office" style="width:240px">
          <button class="es-btn es-btn-primary" type="submit">Add</button>
        </form><p class="es-small es-muted">PINs are stored as argon2id hashes. Five wrong PINs lock the person out for 5 minutes.</p></div>
      <div class="es-tablewrap"><table class="es-table es-list"><thead><tr><th>Code</th><th>Name</th><th>Email</th><th>Groups</th><th>Status</th><th>Badge card</th><th></th></tr></thead><tbody>
      ${S.signers.map((s) => `<tr><td class="es-mono">${esc(s.code)}</td><td>${esc(s.name)}</td><td>${esc(s.email || '')}</td><td>${(s.groups || []).map((g) => `<span class="es-chip">${esc(g)}</span>`).join(' ') || '<span class="es-muted">—</span>'}</td><td>${s.active ? '<span class="es-badge es-badge-ok">active</span>' : '<span class="es-badge">inactive</span>'}${s.locked_until ? ' <span class="es-badge es-badge-bad">locked</span>' : ''}${s.has_pin ? '' : ' <span class="es-badge es-badge-warn">no PIN</span>'}</td><td>${s.has_card ? 'assigned' : '<span class="es-muted">—</span>'}</td>
        <td><button type="button" class="es-btn es-btn-ghost" data-pin="${esc(s.id)}">Set PIN</button> <button type="button" class="es-btn es-btn-ghost" data-card="${esc(s.id)}">Card…</button> <button type="button" class="es-btn es-btn-ghost" data-groups="${esc(s.id)}">Groups…</button> ${s.locked_until ? `<button type="button" class="es-btn es-btn-ghost" data-unlock="${esc(s.id)}">Unlock</button> ` : ''}<button type="button" class="es-btn es-btn-ghost" data-active="${esc(s.id)}" data-to="${s.active ? '0' : '1'}">${s.active ? 'Deactivate' : 'Activate'}</button></td></tr>`).join('') || '<tr><td colspan="7" class="es-muted">No people yet.</td></tr>'}
      </tbody></table></div>`;
    p.querySelector('#es-add-signer').addEventListener('submit', async (ev) => {
      ev.preventDefault();
      const f = new FormData(ev.target);
      const body = Object.fromEntries(f.entries());
      body.groups = String(body.groups || '').split(',').map((g) => g.trim()).filter(Boolean);
      try { await api('POST', '/api/esign/signers', body); toast('Person added'); show(); } catch (e) { toast(e.message, 'bad'); }
    });
    const patch = async (id, body, msg) => { try { await api('PATCH', '/api/esign/signers/' + encodeURIComponent(id), body); toast(msg); show(); } catch (e) { toast(e.message, 'bad'); } };
    p.querySelectorAll('[data-pin]').forEach((b) => b.addEventListener('click', () => { const pin = prompt('New PIN (4 to 8 digits):'); if (pin) patch(b.dataset.pin, { pin }, 'PIN changed'); }));
    p.querySelectorAll('[data-card]').forEach((b) => b.addEventListener('click', () => {
      const uid = prompt('Badge card number (as typed by a card reader). Leave empty to remove the card.\nCard readers are not tested yet.');
      if (uid === null) return;
      patch(b.dataset.card, uid.trim() ? { card_uid: uid.trim() } : { clear_card: true }, uid.trim() ? 'Card assigned' : 'Card removed');
    }));
    p.querySelectorAll('[data-groups]').forEach((b) => b.addEventListener('click', () => {
      const s = S.signers.find((x) => x.id === b.dataset.groups);
      const v = prompt('Groups for ' + s.name + ' (comma separated). Forms can be limited to groups on the Forms tab.', (s.groups || []).join(', '));
      if (v === null) return;
      patch(s.id, { groups: v.split(',').map((g) => g.trim()).filter(Boolean) }, 'Groups saved');
    }));
    p.querySelectorAll('[data-unlock]').forEach((b) => b.addEventListener('click', () => patch(b.dataset.unlock, { unlock: true }, 'Unlocked')));
    p.querySelectorAll('[data-active]').forEach((b) => b.addEventListener('click', () => patch(b.dataset.active, { active: b.dataset.to === '1' }, 'Saved')));
  }

  // ── Kiosks ───────────────────────────────────────────────────────────────
  async function kiosks(p) {
    const [d, t, clients] = await Promise.all([api('GET', '/api/esign/kiosks'), api('GET', '/api/esign/templates'), api('GET', '/api/clients').catch(() => [])]);
    const tpls = (t.templates || []).filter((x) => !x.archived);
    const tplName = (id) => (tpls.find((x) => x.id === id) || { name: '(archived form)' }).name;
    const clientName = (id) => { const c = (clients || []).find((x) => x.id === id); return c ? (c.name || c.id) : id; };
    p.innerHTML = `
      <div class="es-card"><h3 class="es-h3">New kiosk link</h3>
        <form id="es-add-kiosk" class="es-row" style="flex-wrap:wrap;align-items:center">
          <input class="es-input" name="name" placeholder="Kiosk name, e.g. Maintenance room" style="width:260px" required>
          <label class="es-small">Sign out after <input class="es-input" name="idle" type="number" min="20" max="600" value="60" style="width:80px"> s idle</label>
          ${tpls.map((x) => `<label class="es-small"><input type="checkbox" name="tpl" value="${esc(x.id)}" checked> ${esc(x.name)}</label>`).join('')}
          <button class="es-btn es-btn-primary" type="submit">Create link</button>
        </form>
        <div id="es-kiosk-new"></div>
        <p class="es-small es-muted">Open the link on the kiosk (a browser in kiosk mode, or a Web page widget on a layout). The key in the link is shown once; the server stores only its hash. Revoke a link to sign the kiosk out for good.</p></div>
      <table class="es-table es-list"><thead><tr><th>Name</th><th>Forms</th><th>Next to display</th><th>Idle sign-out</th><th>Created</th><th>Status</th><th></th></tr></thead><tbody>
      ${(d.kiosks || []).map((k) => `<tr><td>${esc(k.name)}</td><td class="es-small">${(k.template_ids || []).length ? esc(k.template_ids.map(tplName).join(', ')) : 'All forms'}</td><td class="es-small">${k.client_id ? esc(clientName(k.client_id)) : '<span class="es-muted">—</span>'}</td><td>${esc(k.idle_seconds)} s</td><td>${fmtTime(k.created_at)} ${esc(k.created_by || '')}</td><td>${k.revoked_at ? '<span class="es-badge">revoked</span>' : '<span class="es-badge es-badge-ok">active</span>'}</td><td>${k.revoked_at ? '' : `<button type="button" class="es-btn es-btn-ghost" data-kedit="${esc(k.id)}">Edit</button> <button type="button" class="es-btn es-btn-ghost" data-revoke="${esc(k.id)}">Revoke</button>`}</td></tr><tr class="es-kedit-row" data-kedit-row="${esc(k.id)}" hidden><td colspan="7"></td></tr>`).join('') || '<tr><td colspan="7" class="es-muted">No kiosks yet.</td></tr>'}
      </tbody></table>`;
    p.querySelectorAll('[data-kedit]').forEach((b) => b.addEventListener('click', () => {
      const k = d.kiosks.find((x) => x.id === b.dataset.kedit);
      const row = p.querySelector(`[data-kedit-row="${CSS.escape(k.id)}"]`);
      if (!row.hidden) { row.hidden = true; return; }
      const all = !(k.template_ids || []).length;
      row.hidden = false;
      row.firstElementChild.innerHTML = `<form class="es-card es-kedit" autocomplete="off">
        <div class="es-row" style="flex-wrap:wrap;align-items:center;margin-top:0">
          <label class="es-small">Name <input class="es-input" name="name" value="${esc(k.name)}" maxlength="80" style="width:220px"></label>
          <label class="es-small">Sign out after <input class="es-input" name="idle" type="number" min="20" max="600" value="${esc(k.idle_seconds)}" style="width:80px"> s idle</label>
          <label class="es-small">Next to display <select class="es-input" name="client" style="width:auto"><option value="">None</option>${(clients || []).map((c) => `<option value="${esc(c.id)}"${c.id === k.client_id ? ' selected' : ''}>${esc(c.name || c.id)}</option>`).join('')}${k.client_id && !(clients || []).some((c) => c.id === k.client_id) ? `<option value="${esc(k.client_id)}" selected>${esc(k.client_id)}</option>` : ''}</select></label>
        </div>
        <div class="es-row" style="flex-wrap:wrap"><label class="es-small"><input type="checkbox" name="all"${all ? ' checked' : ''}> All forms</label>${tpls.map((x) => `<label class="es-small"><input type="checkbox" name="tpl" value="${esc(x.id)}"${all || (k.template_ids || []).includes(x.id) ? ' checked' : ''}> ${esc(x.name)}</label>`).join('')}</div>
        <p class="es-small es-muted">Linking a display lets an interactive layout on that display use the person signed in at this kiosk as the identity for its entries.</p>
        <div class="es-row es-row-end"><button type="submit" class="es-btn es-btn-primary">Save</button></div></form>`;
      row.querySelector('form').addEventListener('submit', async (ev) => {
        ev.preventDefault();
        const f = new FormData(ev.target);
        const body = { name: f.get('name'), idle_seconds: Number(f.get('idle')) || 60, client_id: f.get('client') || '' };
        if (f.get('all')) body.all_forms = true; else body.template_ids = f.getAll('tpl');
        if (!body.all_forms && !body.template_ids.length) { toast('Pick at least one form, or All forms', 'bad'); return; }
        try { await api('PUT', '/api/esign/kiosks/' + encodeURIComponent(k.id), body); toast('Kiosk saved'); show(); } catch (e) { toast(e.message, 'bad'); }
      });
    }));
    p.querySelector('#es-add-kiosk').addEventListener('submit', async (ev) => {
      ev.preventDefault();
      const f = new FormData(ev.target);
      try {
        const k = await api('POST', '/api/esign/kiosks', { name: f.get('name'), idle_seconds: Number(f.get('idle')) || 60, template_ids: f.getAll('tpl') });
        const url = location.origin + k.path;
        p.querySelector('#es-kiosk-new').innerHTML = `<div class="es-correction"><b>Kiosk link for ${esc(k.name)}</b> (copy it now; it is not shown again):<div class="es-mono es-small" style="word-break:break-all;margin:6px 0" id="es-kiosk-url">${esc(url)}</div><button type="button" class="es-btn es-btn-ghost" id="es-kiosk-copy">Copy link</button></div>`;
        p.querySelector('#es-kiosk-copy').addEventListener('click', () => { navigator.clipboard && navigator.clipboard.writeText(url).then(() => toast('Copied'), () => toast('Copy failed; select the link and copy it', 'bad')); });
      } catch (e) { toast(e.message, 'bad'); }
    });
    p.querySelectorAll('[data-revoke]').forEach((b) => b.addEventListener('click', async () => { if (!confirm('Revoke this kiosk link? The kiosk stops working until it gets a new link.')) return; try { await api('DELETE', '/api/esign/kiosks/' + encodeURIComponent(b.dataset.revoke)); toast('Revoked'); show(); } catch (e) { toast(e.message, 'bad'); } }));
  }

  // ── Verify ───────────────────────────────────────────────────────────────
  async function verify(p) {
    p.innerHTML = `<div class="es-card"><h3 class="es-h3">Check a signed PDF</h3><p class="es-small es-muted">Choose a PDF that this server produced. It matches only if not a single byte changed since it was sealed.</p>
      <input type="file" id="es-verify-file" accept="application/pdf,.pdf"><div id="es-verify-out" style="margin-top:12px"></div></div>`;
    p.querySelector('#es-verify-file').addEventListener('change', async (ev) => {
      const file = ev.target.files[0]; if (!file) return;
      const out = p.querySelector('#es-verify-out');
      out.innerHTML = '<p class="es-muted">Checking…</p>';
      try {
        const v = await api('POST', '/api/esign/verify', undefined, await file.arrayBuffer());
        out.innerHTML = v.valid
          ? `<div class="es-card"><span class="es-badge es-badge-ok">VALID</span> <b>${esc(v.title || '')}</b><dl class="es-dl"><dt>Document</dt><dd class="es-mono">${esc(v.document_id)}</dd><dt>Revision</dt><dd>${esc(v.revision)} ${v.superseded ? `<span class="es-badge es-badge-warn">superseded by revision ${esc(v.current_revision)}</span>` : '<span class="es-badge es-badge-ok">current</span>'}</dd><dt>Signed by</dt><dd>${esc(v.signer ? v.signer.name + ' (' + v.signer.code + ')' : '')}</dd><dt>Signed</dt><dd>${fmtTime(v.signed_at)}</dd><dt>File SHA-256</dt><dd class="es-mono es-small">${esc(v.pdf_sha256)}</dd><dt>Server key</dt><dd class="es-mono es-small">${esc(v.seal_key)}</dd></dl></div>`
          : `<div class="es-card"><span class="es-badge es-badge-bad">NOT VALID</span> ${esc(v.reason || 'The seal does not match.')}${v.checks ? `<div class="es-small">file hash ${v.checks.file_hash ? '✓' : '✗'} · content hash ${v.checks.content_hash ? '✓' : '✗'} · server signature ${v.checks.server_signature ? '✓' : '✗'}</div>` : ''}${v.pdf_sha256 ? `<div class="es-mono es-small">SHA-256 ${esc(v.pdf_sha256)}</div>` : ''}</div>`;
      } catch (e) { out.innerHTML = `<p class="es-err">${esc(e.message)}</p>`; }
    });
  }

  // ── Forms (visual builder) ───────────────────────────────────────────
  async function templates(p) {
    await window.EsignBuilder.mount(p, { api, toast });
  }

  // ── Drafts: entries from interactive layouts, waiting to be signed ───────
  async function drafts(p) {
    const d = await api('GET', '/api/esign/drafts?status=' + encodeURIComponent(S.draftStatus));
    const list = d.drafts || [];
    p.innerHTML = `
      <div class="es-toolbar"><p class="es-small es-muted" style="margin:0">Interactive layouts send their entries here. A draft is sealed once the person signs it (at a kiosk under "My drafts", or here), or when you finalize a draft that needs no signature.</p>
        <select class="es-input" id="es-dr-status" style="width:auto"><option value="open">Open</option><option value="signed">Signed</option><option value="discarded">Discarded</option><option value="all">All</option></select></div>
      <div class="es-tablewrap"><table class="es-table es-list"><thead><tr><th>Title</th><th>Form</th><th>Person</th><th>Period</th><th class="es-r">Entries</th><th>Signature</th><th>From layout</th><th>Updated</th><th></th></tr></thead><tbody>
      ${list.map((x) => `<tr><td>${esc(x.title)}</td><td>${esc(x.template_name || x.kind)} <span class="es-muted es-small">v${esc(x.template_version)}</span></td><td>${x.signer.anonymous ? '<span class="es-muted">Anyone</span>' : `${esc(x.signer.name || '')} <span class="es-muted">${esc(x.signer.code || '')}</span>`}</td><td>${esc(x.period || '')}</td><td class="es-r">${esc(x.entries)}</td><td>${x.signature_required ? 'required' : '<span class="es-muted">not required</span>'}</td><td>${esc(x.layout.name || '')}</td><td>${fmtTime(x.updated_at)}</td>
        <td>${x.status === 'open' ? `<button type="button" class="es-btn es-btn-ghost" data-draft="${esc(x.id)}">Open</button>` : x.document_id ? `<button type="button" class="es-btn es-btn-ghost" data-doc="${esc(x.document_id)}">Document</button>` : `<span class="es-badge">${esc(x.status)}</span>`}</td></tr>`).join('') || '<tr><td colspan="9" class="es-muted">No drafts. Bind an interactive layout to a form (Forms › Make a layout, or the layout editor\'s Data panel).</td></tr>'}
      </tbody></table></div><div id="es-doc"></div>`;
    p.querySelector('#es-dr-status').value = S.draftStatus;
    p.querySelector('#es-dr-status').addEventListener('change', (e) => { S.draftStatus = e.target.value; show(); });
    p.querySelectorAll('[data-draft]').forEach((b) => b.addEventListener('click', () => openDraft(b.dataset.draft)));
    p.querySelectorAll('[data-doc]').forEach((b) => b.addEventListener('click', () => openDoc(b.dataset.doc)));
  }

  async function openDraft(id) {
    const box = document.getElementById('es-doc');
    const d = await api('GET', '/api/esign/drafts/' + encodeURIComponent(id));
    const anon = d.signer && d.signer.anonymous;
    box.innerHTML = `<div class="es-card">
      <div class="es-toolbar"><div><h3 class="es-h3">${esc(d.title)}</h3><div class="es-muted es-small">${esc(d.template.name)} v${esc(d.template_version)}${d.template.current_version !== d.template_version ? ` (the form is now v${esc(d.template.current_version)}; this draft stays on v${esc(d.template_version)})` : ''} · ${anon ? 'anyone' : `${esc(d.signer.name)} (${esc(d.signer.code)})`} · ${esc((d.source && d.source.label) || '')}</div></div>
        <div class="es-row" style="margin-top:0">
          ${d.signature_required ? '<button type="button" class="es-btn es-btn-primary" data-dsign>Sign here…</button>' : '<button type="button" class="es-btn es-btn-primary" data-dfinal>Finalize (no signature)</button>'}
          <button type="button" class="es-btn es-btn-ghost" data-ddiscard>Discard</button><button type="button" class="es-btn es-btn-ghost" data-close>Close</button></div></div>
      ${(d.missing || []).length ? `<div class="es-correction"><b>Still missing before it can be sealed:</b><ul class="es-small">${d.missing.slice(0, 12).map((m) => `<li>${esc(m.message)} <span class="es-muted es-mono">${esc(m.key)}</span></li>`).join('')}</ul>${d.signature_required ? 'The signer can fill these in when signing.' : 'Finalize fails until these are filled.'}</div>` : ''}
      <div id="es-draft-form"></div>
      <h3 class="es-h3">Entries</h3>
      <table class="es-table es-list"><thead><tr><th>Collected</th><th>Received</th><th>Display</th><th>Identity</th><th>Row</th></tr></thead><tbody>${(d.entries || []).map((e) => `<tr><td>${fmtTime(e.collected_at)}</td><td>${fmtTime(e.received_at)}</td><td class="es-mono es-small">${esc(e.client_id)}</td><td>${esc(e.identity)}</td><td>${e.row == null ? '' : esc(e.row + 1)}</td></tr>`).join('')}</tbody></table></div>`;
    F.render(box.querySelector('#es-draft-form'), d.definition, { values: d.data || d.values, readOnly: true });
    box.querySelector('[data-close]').addEventListener('click', () => { box.innerHTML = ''; });
    const sign = box.querySelector('[data-dsign]');
    if (sign) sign.addEventListener('click', () => {
      S.draft = { id: d.id, version: d.version, title: d.title, signer: anon ? null : d.signer, values: d.values, template_id: d.template.id, definition: d.definition };
      S.editing = null; S.tab = 'new'; frame(); show();
    });
    const fin = box.querySelector('[data-dfinal]');
    if (fin) fin.addEventListener('click', async () => {
      if (!confirm('Seal this draft as a PDF without a signature?')) return;
      try { const r = await api('POST', `/api/esign/drafts/${encodeURIComponent(d.id)}/finalize`, {}); toast(`Sealed: ${r.title}`); S.tab = 'documents'; frame(); await show(); openDoc(r.document_id); }
      catch (e) { toast(e.message, 'bad'); }
    });
    box.querySelector('[data-ddiscard]').addEventListener('click', async () => {
      if (!confirm('Discard this draft? Its entries stay in the audit log; nothing is sealed.')) return;
      try { await api('POST', `/api/esign/drafts/${encodeURIComponent(d.id)}/discard`, {}); toast('Discarded'); show(); }
      catch (e) { toast(e.message, 'bad'); }
    });
    box.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }

  // ── Audit ────────────────────────────────────────────────────────────────
  async function audit(p) {
    const d = await api('GET', '/api/esign/audit?limit=300');
    p.innerHTML = `<table class="es-table es-list"><thead><tr><th>When</th><th>What</th><th>Who</th><th>Document</th><th>Where</th><th>Detail</th></tr></thead><tbody>
      ${(d.events || []).map((e) => `<tr><td>${fmtTime(e.at)}</td><td>${esc(e.action)}</td><td>${esc(e.actor || '')}</td><td class="es-mono es-small">${esc((e.document_id || '').slice(0, 8))}</td><td>${esc(e.origin || '')} ${esc(e.client_ip || '')}</td><td class="es-small">${esc(e.detail ? JSON.stringify(e.detail).slice(0, 160) : '')}</td></tr>`).join('') || '<tr><td colspan="6" class="es-muted">Nothing yet.</td></tr>'}
      </tbody></table>`;
  }

  window.EsignAdmin = {
    async load() {
      if (!root()) return;
      if (!S.status) { try { S.status = await api('GET', '/api/esign/status'); } catch (_) {} }
      frame(); show();
    },
  };
})();
