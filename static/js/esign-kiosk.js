/* E-sign kiosk: choose a form, confirm identity (employee code or badge card,
 * then PIN), fill it in with live totals, review, sign (draw or type), done.
 * A banner shows who is signed in; after idle_seconds without a touch or key
 * the kiosk signs out and clears the form, so the next person never submits
 * under someone else's name. The kiosk key comes from the link fragment
 * (#k=...), which browsers never send to the server, and is kept in
 * localStorage so the kiosk survives a reload. */
(function () {
  'use strict';
  const F = window.EsignForm, X = window.EsignExpr, esc = F.esc;
  const KEY_STORE = 'screentra.esign.kioskKey';
  const S = { key: null, config: null, session: null, template: null, form: null, pad: null, editing: null, lastActive: Date.now(), lastPing: 0, idleTimer: null };
  const $ = (id) => document.getElementById(id);

  function readKey() {
    const m = /(?:^|[#&])k=([A-Za-z0-9_-]{20,100})/.exec(location.hash || '');
    if (m) {
      try { localStorage.setItem(KEY_STORE, m[1]); } catch (_) {}
      history.replaceState(null, '', location.pathname + location.search);
      return m[1];
    }
    try { return localStorage.getItem(KEY_STORE); } catch (_) { return null; }
  }

  async function call(method, url, body) {
    const headers = { 'X-Esign-Kiosk': S.key || '' };
    if (S.session) headers['X-Esign-Session'] = S.session.token;
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    const res = await fetch(url, { method, headers, body: body === undefined ? undefined : JSON.stringify(body), cache: 'no-store', credentials: 'omit' });
    let data = {};
    try { data = await res.json(); } catch (_) {}
    if (res.status === 401 && S.session && url !== '/api/esign/kiosk/identify') { signOut(data.error || 'Signed out.'); }
    if (!res.ok) { const e = new Error(data.error || `Request failed (${res.status})`); e.status = res.status; e.data = data; throw e; }
    return data;
  }

  function show(name) {
    document.querySelectorAll('.es-screen').forEach((s) => { s.hidden = s.id !== 'es-screen-' + name; });
    hideOsk();
    window.scrollTo(0, 0);
  }

  // ── Idle sign-out ────────────────────────────────────────────────────────
  function touch() {
    S.lastActive = Date.now();
    $('es-idle-warn').hidden = true;
    if (S.session && Date.now() - S.lastPing > 20000) {
      S.lastPing = Date.now();
      call('POST', '/api/esign/kiosk/ping', {}).catch(() => {});
    }
  }
  function tick() {
    if (!S.session) { $('es-idle-warn').hidden = true; return; }
    const idle = (S.session.idle_seconds || 60) * 1000;
    const left = Math.ceil((idle - (Date.now() - S.lastActive)) / 1000);
    $('es-banner-idle').textContent = left <= 30 ? `Auto sign-out in ${Math.max(left, 0)} s` : '';
    if (left <= 10 && left > 0) { $('es-idle-warn').hidden = false; $('es-idle-left').textContent = String(left); }
    if (left <= 0) signOut('Signed out after ' + (S.session.idle_seconds || 60) + ' seconds without activity.');
  }
  ['pointerdown', 'keydown', 'input', 'wheel'].forEach((ev) => document.addEventListener(ev, touch, { capture: true, passive: true }));

  function setBanner() {
    const on = !!S.session;
    $('es-banner').hidden = !on;
    if (on) { $('es-banner-name').textContent = S.session.signer.name; $('es-banner-code').textContent = '(' + S.session.signer.code + ')'; }
  }

  function signOut(message) {
    const had = S.session;
    if (had) { const token = had.token; fetch('/api/esign/kiosk/logout', { method: 'POST', headers: { 'X-Esign-Kiosk': S.key || '', 'X-Esign-Session': token, 'Content-Type': 'application/json' }, body: '{}', credentials: 'omit' }).catch(() => {}); }
    S.session = null; S.template = null; S.form = null; S.pad = null; S.editing = null; S.draft = null; S.wantMine = false;
    $('es-form').innerHTML = ''; $('es-sigpad').innerHTML = ''; $('es-review').innerHTML = '';
    $('es-pin').value = ''; $('es-code').value = ''; $('es-reason').value = ''; $('es-consent').checked = false;
    $('es-idle-warn').hidden = true;
    setBanner();
    show('home');
    if (message && had) flash(message);
  }

  function flash(msg) {
    let b = document.getElementById('es-flash');
    if (!b) { b = document.createElement('div'); b.id = 'es-flash'; b.className = 'es-flash'; document.body.appendChild(b); }
    b.textContent = msg; b.hidden = false;
    clearTimeout(flash._t); flash._t = setTimeout(() => { b.hidden = true; }, 6000);
  }

  // ── Home and identify ────────────────────────────────────────────────────
  function renderHome() {
    const list = S.config.templates || [];
    $('es-choices').innerHTML = (list.map((t) => `<button type="button" class="es-choice" data-template="${esc(t.id)}"><span class="es-choice-name">${esc(t.name)}</span><span class="es-choice-desc">${esc(t.definition.description || '')}</span></button>`).join('') || '<p class="es-muted">No forms are offered on this kiosk.</p>')
      + '<button type="button" class="es-choice es-choice-mine" data-mine="1"><span class="es-choice-name">My forms to sign</span><span class="es-choice-desc">Entries you made on a display, and forms you signed recently</span></button>';
  }

  $('es-choices').addEventListener('click', (ev) => {
    if (ev.target.closest('[data-mine]')) {
      S.wantMine = true; S.template = null;
      if (S.session) return showMine();
      $('es-identify-err').textContent = '';
      show('identify'); $('es-code').focus();
      return;
    }
    const b = ev.target.closest('[data-template]');
    if (!b) return;
    S.template = (S.config.templates || []).find((t) => t.id === b.dataset.template);
    S.editing = null; S.draft = null; S.wantMine = false;
    if (S.session) return openForm();
    $('es-identify-err').textContent = '';
    show('identify');
    $('es-code').focus();
  });
  $('es-identify-back').addEventListener('click', () => { S.template = null; S.wantMine = false; show('home'); });

  let pendingCard = null;
  $('es-identify-form').addEventListener('submit', async (ev) => {
    ev.preventDefault();
    const code = $('es-code').value.trim(), pin = $('es-pin').value;
    $('es-identify-err').textContent = '';
    if (!code && !pendingCard) { $('es-identify-err').textContent = 'Enter your employee code.'; return; }
    if (!pin) { $('es-identify-err').textContent = 'Enter your PIN.'; $('es-pin').focus(); return; }
    $('es-identify-go').disabled = true;
    try {
      const s = await call('POST', '/api/esign/kiosk/identify', code ? { code, pin } : { card: pendingCard, pin });
      S.session = s; S.lastActive = Date.now(); S.lastPing = Date.now();
      pendingCard = null; $('es-pin').value = '';
      setBanner();
      if (S.wantMine) showMine(); else openForm();
    } catch (e) {
      $('es-identify-err').textContent = e.message; $('es-pin').value = ''; $('es-pin').focus();
    } finally { $('es-identify-go').disabled = false; }
  });

  /* Keyboard-wedge badge reader: it "types" the card number fast and presses
   * Enter. Not tested with real hardware yet (no reader). */
  const wedge = { buf: '', last: 0 };
  document.addEventListener('keydown', (ev) => {
    if ($('es-screen-identify').hidden) return;
    if (document.activeElement && document.activeElement.id === 'es-pin') return;
    const now = Date.now();
    if (now - wedge.last > 80) wedge.buf = '';
    wedge.last = now;
    if (ev.key === 'Enter' && wedge.buf.length >= 6) {
      ev.preventDefault();
      pendingCard = wedge.buf; wedge.buf = '';
      $('es-code').value = '';
      $('es-card-hint').textContent = 'Card read. Now enter your PIN.';
      $('es-pin').focus();
    } else if (ev.key.length === 1 && /[0-9A-Za-z]/.test(ev.key)) wedge.buf += ev.key;
  }, true);

  // ── Form ─────────────────────────────────────────────────────────────────
  function openForm(values) {
    // Forms with several signature steps: the kiosk fills step 1 only; later steps sign on the staff portal or by email.
    const full = S.template.definition;
    const def = F.forRole(full, ((full.signer_roles || [])[0] || {}).key);
    $('es-form-title').textContent = def.name + (S.editing ? ' (correction)' : S.draft ? ' (from a display)' : '');
    $('es-correction').hidden = !S.editing;
    S.form = F.render($('es-form'), def, { values, kiosk: true });
    show('form');
  }
  $('es-form-cancel').addEventListener('click', () => { S.template = null; S.form = null; S.editing = null; S.draft = null; $('es-form').innerHTML = ''; show('home'); });
  $('es-form-next').addEventListener('click', async () => {
    const values = S.form.getValues();
    if (S.editing && !$('es-reason').value.trim()) { flash('Say why you are correcting this form.'); $('es-reason').focus(); return; }
    // Ask the server to check the form before the signature step.
    try {
      const r = await call('POST', '/api/esign/kiosk/compute', { template_id: S.template.id, values, template_version: S.draft ? S.draft.template_version : undefined });
      if (!r.ok) { S.form.setErrors(r.errors); flash('Some fields need attention.'); return; }
      S.form.setErrors([]);
      renderReview(r.data);
      show('sign');
      S.pad = F.signaturePad($('es-sigpad'), { name: S.session.signer.name });
    } catch (e) { flash(e.message); }
  });

  function renderReview(data) {
    const def = S.template.definition;
    const lines = [];
    for (const f of def.fields || []) { const v = X.display(data.fields[f.key], f.format); if (v) lines.push(`<div class="es-kv"><span>${esc(f.label)}</span><b>${esc(v)}</b></div>`); }
    for (const s of def.sections || []) lines.push(`<div class="es-kv"><span>${esc(s.label)}</span><b>${(data.sections[s.key] || []).length} row(s)</b></div>`);
    for (const t of def.totals || []) lines.push(`<div class="es-kv es-kv-total"><span>${esc(t.label)}</span><b>${esc(X.display(data.fields[t.key], t.format))}</b></div>`);
    $('es-review').innerHTML = `<div class="es-kvs">${lines.join('')}</div>`;
    $('es-consent-text').textContent = def.consent_text;
    $('es-consent').checked = false;
    $('es-sign-err').textContent = '';
  }
  $('es-sign-back').addEventListener('click', () => show('form'));
  $('es-sign-go').addEventListener('click', async () => {
    $('es-sign-err').textContent = '';
    if (!$('es-consent').checked) { $('es-sign-err').textContent = 'Tick the box to agree to sign electronically.'; return; }
    if (S.pad.isEmpty()) { $('es-sign-err').textContent = 'Sign in the box, or choose Type and type your name.'; return; }
    $('es-sign-go').disabled = true;
    try {
      const body = { template_id: S.template.id, values: S.form.getValues(), signature: S.pad.get(), consent: true };
      if (S.draft) { body.draft_id = S.draft.id; body.draft_version = S.draft.version; }
      let r;
      if (S.editing) { body.reason = $('es-reason').value.trim(); r = await call('POST', `/api/esign/kiosk/documents/${encodeURIComponent(S.editing.id)}/revisions`, body); }
      else r = await call('POST', '/api/esign/kiosk/documents', body);
      $('es-done-text').textContent = `${r.title} — revision ${r.revision}.`;
      $('es-done-seal').textContent = `Document ${r.document_id} · seal ${r.content_sha256.slice(0, 16)}…`;
      show('done');
      S.form = null; S.editing = null; S.draft = null;
      clearTimeout(S.doneTimer); S.doneTimer = setTimeout(() => { if (!$('es-screen-done').hidden) signOut(); }, 15000);
    } catch (e) {
      if (e.status === 422 && e.data) { show('form'); S.form.setErrors(e.data.errors, e.data.mismatches); flash(e.message); }
      else $('es-sign-err').textContent = e.message;
    } finally { $('es-sign-go').disabled = false; }
  });
  $('es-done-ok').addEventListener('click', () => signOut());
  $('es-signout').addEventListener('click', () => signOut());
  $('es-idle-stay').addEventListener('click', () => touch());

  // ── My forms: drafts from displays to sign, and recent forms to correct ──
  async function showMine() {
    S.wantMine = false;
    try {
      const [r, dr] = await Promise.all([call('GET', '/api/esign/kiosk/documents'), call('GET', '/api/esign/kiosk/drafts').catch(() => ({ drafts: [] }))]);
      const docs = r.documents || [];
      const drafts = (dr.drafts || []).filter((d) => d.signature_required);
      const draftHtml = drafts.length ? `<h2 class="es-h2">Waiting for your signature</h2><table class="es-table es-doclist"><thead><tr><th>Form</th><th>Period</th><th class="es-r">Entries</th><th></th></tr></thead><tbody>${drafts.map((d) => `<tr><td>${esc(d.title)}</td><td>${esc(d.period || '')}</td><td class="es-r">${esc(d.entries)}</td><td><button type="button" class="es-btn es-btn-primary" data-draft="${esc(d.id)}">Review and sign</button></td></tr>`).join('')}</tbody></table><h2 class="es-h2">Signed recently</h2>` : '';
      $('es-mydocs').innerHTML = draftHtml + (docs.length ? `<table class="es-table es-doclist"><thead><tr><th>Form</th><th>Period</th><th class="es-r">Total</th><th>Rev.</th><th></th></tr></thead><tbody>${docs.map((d) => `<tr><td>${esc(d.title)}</td><td>${esc(d.period || '')}</td><td class="es-r">${esc(d.amount || '')}</td><td>${esc(d.current_revision)}</td><td><button type="button" class="es-btn es-btn-ghost" data-correct="${esc(d.id)}">Correct</button></td></tr>`).join('')}</tbody></table>` : '<p class="es-muted">You have not signed any forms yet.</p>');
      show('mydocs');
    } catch (e) { flash(e.message); }
  }
  $('es-mydocs-btn').addEventListener('click', showMine);
  $('es-mydocs-back').addEventListener('click', () => show(S.form ? 'form' : 'home'));
  $('es-mydocs').addEventListener('click', async (ev) => {
    const db = ev.target.closest('[data-draft]');
    if (db) {
      try {
        const d = await call('GET', `/api/esign/kiosk/drafts/${encodeURIComponent(db.dataset.draft)}`);
        // The draft keeps the form version it started with, even if the kiosk does not list that form.
        S.template = { id: d.template.id, name: d.template.name, definition: d.definition };
        S.editing = null; S.draft = { id: d.id, version: d.version, template_version: d.template_version };
        openForm(d.values);
      } catch (e) { flash(e.message); }
      return;
    }
    const b = ev.target.closest('[data-correct]');
    if (!b) return;
    S.draft = null;
    try {
      const r = await call('GET', `/api/esign/kiosk/documents/${encodeURIComponent(b.dataset.correct)}`);
      const t = (S.config.templates || []).find((x) => x.id === r.document.template_id);
      if (!t) { flash('That form is not offered on this kiosk.'); return; }
      S.template = t; S.editing = r.document;
      $('es-reason').value = '';
      openForm(r.data);
    } catch (e) { flash(e.message); }
  });

  // ── On-screen keyboard for touch-only kiosks ────────────────────────────
  const osk = $('es-osk');
  let oskTarget = null, shift = false;
  const ROWS = { text: ['1234567890', 'qwertyuiop', 'asdfghjkl-', 'zxcvbnm.@/'], num: ['123', '456', '789', '.0:'] };
  function oskMode(el) { const m = el.getAttribute('inputmode'); return (m === 'numeric' || m === 'decimal') ? 'num' : 'text'; }
  function drawOsk(mode) {
    const rows = ROWS[mode].map((r) => `<div class="es-osk-row">${[...r].map((ch) => `<button type="button" class="es-osk-key" data-k="${esc(ch)}">${esc(shift ? ch.toUpperCase() : ch)}</button>`).join('')}</div>`);
    const last = mode === 'text'
      ? `<div class="es-osk-row"><button type="button" class="es-osk-key es-osk-wide" data-k="shift">⇧ Shift</button><button type="button" class="es-osk-key es-osk-space" data-k=" ">space</button><button type="button" class="es-osk-key es-osk-wide" data-k="back">⌫</button><button type="button" class="es-osk-key es-osk-wide es-osk-done" data-k="done">Done</button></div>`
      : `<div class="es-osk-row"><button type="button" class="es-osk-key es-osk-wide" data-k="back">⌫</button><button type="button" class="es-osk-key es-osk-wide es-osk-done" data-k="done">Done</button></div>`;
    osk.innerHTML = rows.join('') + last;
    osk.dataset.mode = mode;
  }
  function hideOsk() { osk.hidden = true; oskTarget = null; document.body.classList.remove('es-osk-open'); }
  document.addEventListener('focusin', (ev) => {
    const el = ev.target;
    if (!(el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) || ['date', 'time', 'checkbox', 'radio'].includes(el.type)) { if (!osk.contains(el)) hideOsk(); return; }
    oskTarget = el; shift = false; drawOsk(oskMode(el)); osk.hidden = false; document.body.classList.add('es-osk-open');
    setTimeout(() => el.scrollIntoView({ block: 'center', behavior: 'smooth' }), 50);
  });
  osk.addEventListener('pointerdown', (ev) => ev.preventDefault());
  // A tap anywhere outside the keyboard and outside a text field puts the keyboard away.
  document.addEventListener('pointerdown', (ev) => {
    if (osk.hidden || osk.contains(ev.target)) return;
    if (ev.target.closest && ev.target.closest('input, textarea, select')) return;
    if (oskTarget) oskTarget.blur();
    hideOsk();
  });
  osk.addEventListener('click', (ev) => {
    const b = ev.target.closest('[data-k]');
    if (!b || !oskTarget) return;
    const k = b.dataset.k, el = oskTarget;
    if (k === 'done') { const form = el.form; el.blur(); hideOsk(); if (el.id === 'es-pin' && form) form.requestSubmit(); return; }
    if (k === 'shift') { shift = !shift; drawOsk(osk.dataset.mode); return; }
    const canSel = typeof el.selectionStart === 'number' && el.type !== 'email';
    if (k === 'back') {
      if (canSel && el.selectionStart !== el.selectionEnd) el.setRangeText('', el.selectionStart, el.selectionEnd, 'end');
      else if (canSel && el.selectionStart > 0) el.setRangeText('', el.selectionStart - 1, el.selectionStart, 'end');
      else if (!canSel) el.value = el.value.slice(0, -1);
    } else {
      const ch = shift ? k.toUpperCase() : k;
      if (el.maxLength > 0 && el.value.length >= el.maxLength) return;
      if (canSel) el.setRangeText(ch, el.selectionStart, el.selectionEnd, 'end'); else el.value += ch;
      if (shift) { shift = false; drawOsk(osk.dataset.mode); }
    }
    el.dispatchEvent(new Event('input', { bubbles: true }));
  });

  // ── Boot ─────────────────────────────────────────────────────────────────
  async function boot() {
    S.key = readKey();
    if (!S.key) { $('es-error-text').textContent = 'Open this page with the kiosk link from E-Signatures > Kiosks in the admin console.'; show('error'); return; }
    try {
      S.config = await call('GET', '/api/esign/kiosk/config');
      $('es-kiosk-name').textContent = S.config.kiosk.name;
      document.title = S.config.kiosk.name;
      renderHome();
      show('home');
    } catch (e) {
      $('es-error-text').textContent = e.message;
      show('error');
      if (e.status === 401) { try { localStorage.removeItem(KEY_STORE); } catch (_) {} }
      setTimeout(boot, 30000);
    }
  }
  S.idleTimer = setInterval(tick, 1000);
  boot();
  window.EsignKiosk = { state: S, signOut };
})();
