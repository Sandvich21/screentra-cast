/* Staff portal and emailed signing links (/esign/).
 * Staff sign in with Google or employee code + PIN and see only their own
 * forms: drafts from displays, forms waiting for their signature, and what
 * they signed. "#link=<token>" pages work without signing in: one emailed
 * link for one document step or one entry confirmation. */
(function () {
  'use strict';
  const F = window.EsignForm, X = window.EsignExpr, esc = F.esc;
  const $ = (id) => document.getElementById(id);
  const S = { cfg: null, me: null, data: null, link: null, ctx: null, form: null, pad: null };
  const SCREENS = ['loading', 'error', 'signin', 'home', 'form', 'sign', 'view', 'done'];

  function show(name) { SCREENS.forEach((s) => { $('ep-' + s).hidden = s !== name; }); window.scrollTo(0, 0); }
  let flashTimer;
  function flash(msg, bad) { const f = $('ep-flash'); f.textContent = msg; f.className = 'ep-flash' + (bad ? ' ep-bad' : ''); f.hidden = false; clearTimeout(flashTimer); flashTimer = setTimeout(() => { f.hidden = true; }, 5000); }
  function fail(msg) { $('ep-error-text').textContent = msg; show('error'); }
  const when = (t) => { if (!t) return ''; const d = new Date(t); return isNaN(d) ? String(t) : d.toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' }); };

  async function call(method, url, body) {
    const headers = { 'X-Esign-Portal': '1' };
    if (S.link) headers['X-Esign-Link'] = S.link;
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    const r = await fetch(url, { method, headers, credentials: 'same-origin', body: body === undefined ? undefined : JSON.stringify(body) });
    let data = null; try { data = await r.json(); } catch (_) {}
    if (!r.ok) { const e = new Error((data && (data.error || data.message)) || `Request failed (${r.status})`); e.status = r.status; e.data = data; throw e; }
    return data;
  }
  async function openPdf(url) {
    const headers = { 'X-Esign-Portal': '1' }; if (S.link) headers['X-Esign-Link'] = S.link;
    const r = await fetch(url, { headers, credentials: 'same-origin' });
    if (!r.ok) throw new Error('Could not open the PDF');
    const blob = await r.blob();
    const u = URL.createObjectURL(blob);
    const w = window.open(u, '_blank', 'noopener');
    if (!w) location.href = u;
  }

  // ── Sign-in ──────────────────────────────────────────────────────────────
  function signinScreen(err) {
    $('ep-user').hidden = true;
    const c = S.cfg;
    $('ep-google').hidden = !c.google; $('ep-google-hint').hidden = !c.google;
    $('ep-pin-form').hidden = !c.pin; $('ep-or').hidden = !(c.google && c.pin);
    $('ep-signin-err').textContent = err || (!c.google && !c.pin ? 'Sign-in is turned off. Ask your administrator.' : '');
    show('signin');
  }
  $('ep-google').addEventListener('click', async () => {
    try { const r = await call('GET', '/api/esign/portal/google/start'); location.href = r.url; }
    catch (e) { $('ep-signin-err').textContent = e.message; }
  });
  $('ep-pin-form').addEventListener('submit', async (ev) => {
    ev.preventDefault();
    const code = $('ep-code').value.trim(), pin = $('ep-pin').value;
    if (!code || !pin) { $('ep-signin-err').textContent = 'Enter your employee code and PIN.'; return; }
    $('ep-pin-go').disabled = true;
    try { await call('POST', '/api/esign/portal/pin', { code, pin }); $('ep-pin').value = ''; await home(); }
    catch (e) { $('ep-signin-err').textContent = e.message; $('ep-pin').value = ''; }
    finally { $('ep-pin-go').disabled = false; }
  });
  $('ep-signout').addEventListener('click', async () => {
    try { await call('POST', '/api/esign/portal/logout'); } catch (_) {}
    S.me = null; S.cfg = await call('GET', '/api/esign/portal/config'); signinScreen();
  });

  function methodText(m) {
    if (!m) return '';
    if (m.startsWith('google:')) return 'via Google';
    if (m.startsWith('portal:')) return 'via code + PIN';
    return '';
  }

  // ── Home: my lists ───────────────────────────────────────────────────────
  async function home() {
    let d;
    try { d = await call('GET', '/api/esign/portal/me'); }
    catch (e) { if (e.status === 401) { S.cfg = await call('GET', '/api/esign/portal/config'); return signinScreen(e.message); } return fail(e.message); }
    S.data = d; S.me = d.me;
    $('ep-name').textContent = d.me.name; $('ep-how').textContent = methodText(d.me.method); $('ep-user').hidden = false;
    const item = (attrs, title, sub, go) => `<button type="button" class="ep-item" ${attrs}><span><b>${esc(title)}</b><span class="es-small">${sub}</span></span><span class="ep-go">${esc(go)} ›</span></button>`;
    const group = (title, list, empty, count) => `<div class="ep-group"><h2>${esc(title)}${count && list.length ? ` <span class="ep-count">${list.length}</span>` : ''}</h2>${list.length ? list.join('') : `<div class="ep-empty">${esc(empty)}</div>`}</div>`;
    const waiting = d.waiting.map((x) => item(`data-doc="${esc(x.id)}"`, x.title, `${esc(x.waiting_role_label || 'Your signature')} · from ${esc((x.signer || {}).name || '')} · ${esc(when(x.signed_at || x.updated_at))}`, 'Review'));
    const drafts = d.drafts.map((x) => item(`data-draft="${esc(x.id)}"`, x.title || x.template_name, `${esc(x.template_name || '')}${x.period ? ' · ' + esc(x.period) : ''} · from a display · ${esc(when(x.updated_at))}`, 'Check and sign'));
    const forms = d.forms.slice().sort((a, b) => (b.assigned - a.assigned) || a.name.localeCompare(b.name)).map((t) => item(`data-form="${esc(t.id)}"`, t.name, `${esc(t.description || '')}${t.roles > 1 ? ` · ${t.roles} signature steps` : ''}`, 'Fill in'));
    const docs = d.documents.map((x) => item(`data-doc="${esc(x.id)}"`, x.title, `${x.status === 'in_progress' ? '<span class="es-pill es-pill-warn">Waiting for the next signature</span> ' : ''}${esc(when(x.signed_at || x.updated_at))}${x.signer && x.signer.id !== d.me.id ? ' · started by ' + esc(x.signer.name) : ''}`, 'Open'));
    $('ep-lists').innerHTML = `<h1 class="es-h1">Hello, ${esc(d.me.name.split(' ')[0])}</h1>
      ${group('Waiting for your signature', waiting, 'Nothing is waiting for you.', true)}
      ${group('From displays: check and sign', drafts, 'No drafts from displays.', true)}
      ${group('Start a form', forms, 'No forms are available to you.')}
      ${group('Signed', docs, 'You have not signed anything yet.')}`;
    show('home');
  }
  $('ep-lists').addEventListener('click', (ev) => {
    const b = ev.target.closest('.ep-item'); if (!b) return;
    if (b.dataset.form) newForm(b.dataset.form).catch((e) => flash(e.message, true));
    else if (b.dataset.draft) openDraft(b.dataset.draft).catch((e) => flash(e.message, true));
    else if (b.dataset.doc) openDoc(b.dataset.doc).catch((e) => flash(e.message, true));
  });

  // ── Fill in (new form, draft from a display, correction) ─────────────────
  const firstRole = (def) => ((def.signer_roles || [])[0] || {}).key;
  function formScreen(o) {
    S.ctx = o;
    $('ep-form-title').textContent = o.title;
    const ban = $('ep-form-banner'); ban.hidden = !o.banner; ban.className = 'ep-banner' + (o.bannerOk ? ' ep-banner-ok' : ''); ban.innerHTML = o.banner || '';
    $('ep-readonly').innerHTML = o.readonlyHtml || '';
    if (o.readonlyDef) F.render($('ep-readonly').querySelector('[data-ro]'), o.readonlyDef, { values: o.readonlyValues, readOnly: true });
    $('ep-yourpart').hidden = !o.readonlyDef;
    $('ep-correction').hidden = !o.correcting; $('ep-reason').value = '';
    S.form = F.render($('ep-formbody'), o.def, { values: o.values });
    show('form');
  }
  async function newForm(id) {
    const r = await call('GET', `/api/esign/portal/templates/${encodeURIComponent(id)}`);
    const t = r.template, full = t.definition;
    formScreen({ kind: 'new', title: full.name, template: t, def: F.forRole(full, firstRole(full)), full,
      banner: (full.signer_roles || []).length > 1 ? `After you sign, it goes to <b>${esc(full.signer_roles.slice(1).map((x) => x.label).join(', then '))}</b> for the next signature.` : '' });
  }
  async function openDraft(id) {
    const d = await call('GET', `/api/esign/portal/drafts/${encodeURIComponent(id)}`);
    const full = d.definition;
    formScreen({ kind: 'draft', title: d.title || full.name, draft: d, template: { id: d.template_id || (d.template || {}).id }, templateVersion: d.template_version, def: F.forRole(full, firstRole(full)), full, values: d.values,
      banner: 'This was entered on a display. Check it, fix anything that is wrong, then sign.' });
  }
  $('ep-form-cancel').addEventListener('click', () => (S.link ? linkBoot() : home()));
  $('ep-form-next').addEventListener('click', async () => {
    const c = S.ctx, values = S.form.getValues();
    if (c.correcting && !$('ep-reason').value.trim()) { flash('Say why you are correcting this form.', true); $('ep-reason').focus(); return; }
    let data = null;
    if (c.kind !== 'countersign' && !S.link) {
      try {
        const r = await call('POST', '/api/esign/portal/compute', { template_id: c.template.id, values, template_version: c.templateVersion });
        if (!r.ok) { S.form.setErrors(r.errors); flash('Some fields need attention.', true); return; }
        data = r.data;
      } catch (e) { return flash(e.message, true); }
    }
    S.form.setErrors([]);
    reviewScreen(data || { fields: values.fields || {}, sections: values.sections || {} });
  });

  function reviewScreen(data) {
    const c = S.ctx, def = c.def, lines = [];
    for (const f of def.fields || []) { if (f.type === 'signature') continue; const v = X.display(data.fields[f.key], f.format); if (v) lines.push(`<div class="es-kv"><span>${esc(f.label)}</span><b>${esc(v)}</b></div>`); }
    for (const s of def.sections || []) lines.push(`<div class="es-kv"><span>${esc(s.label)}</span><b>${(data.sections[s.key] || []).filter((r) => Object.values(r).some((v) => v !== null && v !== '')).length} row(s)</b></div>`);
    for (const t of def.totals || []) lines.push(`<div class="es-kv es-kv-total"><span>${esc(t.label)}</span><b>${esc(X.display(data.fields[t.key], t.format))}</b></div>`);
    $('ep-review').innerHTML = `${c.signAsLabel ? `<p>You are signing as <b>${esc(c.signAsLabel)}</b>.</p>` : ''}<div class="es-kvs">${lines.join('') || '<span class="es-muted">No fields for you to fill in.</span>'}</div>`;
    $('ep-consent-text').textContent = (c.full || def).consent_text || 'I agree to sign this form electronically.';
    $('ep-consent').checked = false; $('ep-sign-err').textContent = '';
    show('sign');
    S.pad = F.signaturePad($('ep-sigpad'), { name: c.signerName || (S.me && S.me.name) || '' });
  }
  $('ep-sign-back').addEventListener('click', () => show('form'));
  $('ep-sign-go').addEventListener('click', async () => {
    const c = S.ctx;
    $('ep-sign-err').textContent = '';
    if (!$('ep-consent').checked) { $('ep-sign-err').textContent = 'Tick the box to agree to sign electronically.'; return; }
    if (S.pad.isEmpty()) { $('ep-sign-err').textContent = 'Sign in the box, or choose Type and type your name.'; return; }
    const body = { values: S.form.getValues(), signature: S.pad.get(), consent: true };
    let url;
    if (c.kind === 'new') { body.template_id = c.template.id; url = '/api/esign/portal/documents'; }
    else if (c.kind === 'draft') { body.template_id = c.template.id; body.draft_id = c.draft.id; body.draft_version = c.draft.version; url = S.link ? '/api/esign/link/sign' : '/api/esign/portal/documents'; }
    else if (c.kind === 'countersign') { body.role = c.role; url = S.link ? '/api/esign/link/sign' : `/api/esign/portal/documents/${encodeURIComponent(c.docId)}/revisions`; }
    else if (c.kind === 'correct') { body.template_id = c.template.id; body.reason = $('ep-reason').value.trim(); url = `/api/esign/portal/documents/${encodeURIComponent(c.docId)}/revisions`; }
    $('ep-sign-go').disabled = true;
    try {
      const r = await call('POST', url, body);
      $('ep-done-title').textContent = r.status === 'in_progress' ? 'Signed: sent on for the next signature' : 'Signed and submitted';
      $('ep-done-text').textContent = `${r.title} (revision ${r.revision}).`;
      $('ep-done-seal').textContent = `Document ${r.document_id} · seal ${String(r.content_sha256 || '').slice(0, 16)}…`;
      if (S.link) { $('ep-done-text').textContent += ' This link has now been used. You can close this page.'; try { sessionStorage.removeItem('ep-link'); } catch (_) {} }
      $('ep-done-actions').innerHTML = S.link ? '' : `<button type="button" class="es-btn es-btn-ghost" data-pdf="${esc(r.document_id)}">View PDF</button><button type="button" class="es-btn es-btn-primary" id="ep-done-home">Back to my forms</button>`;
      show('done');
    } catch (e) {
      if (e.status === 422 && e.data) { show('form'); S.form.setErrors(e.data.errors, e.data.mismatches); flash(e.message, true); }
      else $('ep-sign-err').textContent = e.message;
    } finally { $('ep-sign-go').disabled = false; }
  });
  $('ep-done-actions').addEventListener('click', (ev) => {
    if (ev.target.id === 'ep-done-home') home();
    else if (ev.target.dataset.pdf) openPdf(`/api/esign/portal/documents/${encodeURIComponent(ev.target.dataset.pdf)}/pdf`).catch((e) => flash(e.message, true));
  });

  // ── A document: view, countersign or correct ─────────────────────────────
  function stepsHtml(roles) {
    if (!roles || !roles.length) return '';
    const next = roles.find((r) => r.status !== 'signed');
    return `<ol class="ep-steps">${roles.map((r, i) => `<li class="${r.status === 'signed' ? 'ep-done' : r === next ? 'ep-next' : ''}"><b>${i + 1}. ${esc(r.label)}</b><br><span class="es-small">${r.status === 'signed' ? `Signed by ${esc(r.signer && r.signer.name)}${r.signer && r.signer.external ? ' (outside the organization)' : ''} · ${esc(when(r.signed_at))}` : r === next ? 'Waiting for this signature' : 'Later'}</span></li>`).join('')}</ol>`;
  }
  function viewOrCountersign(v, opts) {
    const def = v.definition, doc = v.document;
    if (v.sign_as) {
      const keys = v.role_fields || { fields: [], sections: [] };
      formScreen({ kind: 'countersign', title: doc.title, docId: doc.id, role: v.sign_as, signAsLabel: v.sign_as_label, full: def, signerName: opts.signerName,
        def: F.forRole(def, v.sign_as), values: { fields: Object.fromEntries(keys.fields.map((k) => [k, (v.data.fields || {})[k]])), sections: {} },
        banner: `<b>${esc((doc.signer || {}).name || 'Someone')}</b> filled in and signed this form. Check it, fill in your part, then sign as <b>${esc(v.sign_as_label)}</b>.`,
        readonlyHtml: `${stepsHtml(v.roles)}<div data-ro></div>`, readonlyDef: Object.assign({}, def, { description: '', fields: (def.fields || []).filter((f) => !keys.fields.includes(f.key)), sections: (def.sections || []).filter((x) => !keys.sections.includes(x.key)) }), readonlyValues: v.data });
      return;
    }
    $('ep-viewbody').innerHTML = `<h1 class="es-h1">${esc(doc.title)}</h1>
      ${doc.status === 'in_progress' ? '<div class="ep-banner">Waiting for the next signature.</div>' : '<div class="ep-banner ep-banner-ok">Signed and sealed.</div>'}
      ${stepsHtml(v.roles)}<div id="ep-viewform"></div>
      <div class="es-row es-row-end ep-actions">${opts.back ? '<button type="button" class="es-btn es-btn-ghost" id="ep-view-back">Back</button>' : ''}${v.can_correct ? '<button type="button" class="es-btn es-btn-ghost" id="ep-view-fix">Correct it…</button>' : ''}<button type="button" class="es-btn es-btn-primary" id="ep-view-pdf">View PDF</button></div>`;
    F.render($('ep-viewform'), def, { values: v.data, readOnly: true });
    show('view');
    const back = $('ep-view-back'); if (back) back.addEventListener('click', home);
    $('ep-view-pdf').addEventListener('click', () => openPdf(S.link ? '/api/esign/link/pdf' : `/api/esign/portal/documents/${encodeURIComponent(doc.id)}/pdf`).catch((e) => flash(e.message, true)));
    const fix = $('ep-view-fix');
    if (fix) fix.addEventListener('click', () => formScreen({ kind: 'correct', correcting: true, title: `${doc.title} (correction)`, docId: doc.id, template: { id: doc.template_id }, templateVersion: doc.template_version, full: def, def: F.forRole(def, firstRole(def)), values: v.data }));
  }
  async function openDoc(id) {
    const v = await call('GET', `/api/esign/portal/documents/${encodeURIComponent(id)}`);
    viewOrCountersign(v, { back: true });
  }

  // ── Emailed links ────────────────────────────────────────────────────────
  async function linkBoot() {
    $('ep-title').textContent = 'Forms';
    let v;
    try { v = await call('GET', '/api/esign/link/info'); }
    catch (e) { try { sessionStorage.removeItem('ep-link'); } catch (_) {} return fail(e.status === 410 || e.status === 404 || e.status === 401 ? `${e.message}. Links work once and expire; ask the person who sent it for a new one.` : e.message); }
    $('ep-name').textContent = v.email; $('ep-how').textContent = 'via emailed link'; $('ep-user').hidden = false; $('ep-signout').hidden = true;
    if (v.state === 'countersign' || v.state === 'view' || v.state === 'already_signed') {
      if (v.state === 'already_signed') flash('This step was already signed. Here is the form as it stands.');
      return viewOrCountersign(v, { signerName: '' });
    }
    if (v.state === 'confirm') {
      $('ep-viewbody').innerHTML = `<div class="ep-narrow"><h1 class="es-h1">Confirm your entry</h1>
        <p>Someone entered <b>${esc(v.form)}</b> on a display as <b>${esc(v.name)}</b> with the email <b>${esc(v.email)}</b>.</p>
        <div id="ep-confirmform"></div>
        <p class="es-small es-muted">${v.signature_required ? 'After you confirm, you will sign it here.' : 'Confirming records it as entered by you, verified by this email.'} If this was not you, close this page and nothing is recorded.</p>
        <div class="es-row es-row-end ep-actions"><button type="button" class="es-btn es-btn-primary" id="ep-confirm-go">Yes, this was me</button></div></div>`;
      if (v.definition && v.values) F.render($('ep-confirmform'), v.definition, { values: v.values, readOnly: true });
      show('view');
      $('ep-confirm-go').addEventListener('click', async () => {
        $('ep-confirm-go').disabled = true;
        try {
          const r = await call('POST', '/api/esign/link/confirm');
          if (r.state === 'sign') return linkSign(r.draft, v);
          try { sessionStorage.removeItem('ep-link'); } catch (_) {} $('ep-done-title').textContent = 'Confirmed'; $('ep-done-text').textContent = r.message || 'Thank you. Your entry is recorded.'; $('ep-done-seal').textContent = r.document_id ? `Document ${r.document_id}` : ''; $('ep-done-actions').innerHTML = '';
          show('done');
        } catch (e) { flash(e.message, true); $('ep-confirm-go').disabled = false; }
      });
      return;
    }
    if (v.state === 'sign' && v.draft) return linkSign(v.draft, v);
    fail('This link cannot be used.');
  }
  function linkSign(d, v) {
    const full = d.definition;
    formScreen({ kind: 'draft', title: d.title || full.name, draft: d, template: { id: d.template_id }, templateVersion: d.template_version, full, def: F.forRole(full, firstRole(full)), values: d.values, signerName: v.name || '',
      banner: 'Your entry is confirmed. Check it, then sign.', bannerOk: true });
    $('ep-form-cancel').hidden = true;
  }

  // ── Boot ─────────────────────────────────────────────────────────────────
  async function boot() {
    const m = /[#&]link=([A-Za-z0-9_-]{20,200})/.exec(location.hash || '');
    let stored = null; try { stored = sessionStorage.getItem('ep-link'); } catch (_) {}
    if (m || stored) {
      S.link = m ? m[1] : stored;
      try { sessionStorage.setItem('ep-link', S.link); } catch (_) {}
      // Keep the token out of history and referrers once read.
      try { history.replaceState(null, '', location.pathname); } catch (_) {}
      return linkBoot();
    }
    try { S.cfg = await call('GET', '/api/esign/portal/config'); } catch (e) { return fail(e.message); }
    const err = new URLSearchParams(location.search).get('error');
    if (err) { try { history.replaceState(null, '', location.pathname); } catch (_) {} }
    if (S.cfg.signed_in && !err) return home();
    signinScreen(err || '');
  }
  window.addEventListener('hashchange', () => { if (/[#&]link=/.test(location.hash)) location.reload(); });
  boot();
  window.EsignPortal = { state: S };
})();
