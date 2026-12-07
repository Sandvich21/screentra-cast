/* Sandboxed "Test form" page. Opens like Layout Preview: a chosen screen size
 * and the form (or a bound layout) rendered the way a display, kiosk or phone
 * would show it. Submissions go to /api/esign/test/* and are never stored. */
(function () {
  'use strict';
  const F = window.EsignForm, X = window.EsignExpr, esc = F.esc;
  const $ = (id) => document.getElementById(id);
  const params = new URLSearchParams(location.search);
  const SIZES = [
    { id: 'fullhd', label: 'Display 1920×1080', w: 1920, h: 1080 },
    { id: 'hd', label: 'Display 1280×720', w: 1280, h: 720 },
    { id: 'portrait', label: 'Portrait 1080×1920', w: 1080, h: 1920 },
    { id: 'portrait-sm', label: 'Portrait 540×960', w: 540, h: 960 },
    { id: 'phone', label: 'Phone / portal', w: 390, h: 844, phone: true },
  ];
  const S = { info: null, def: null, source: 'published', size: SIZES[1], form: null, pad: null, previous: null, role: null, layoutId: '', editorDef: null };

  const token = (() => { try { return localStorage.getItem('signage.adminToken') || ''; } catch (_) { return ''; } })();
  async function call(method, url, body) {
    const headers = { 'X-Esign-Portal': '1' };
    if (token) headers.Authorization = 'Bearer ' + token;
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    const r = await fetch(url, { method, headers, credentials: 'same-origin', body: body === undefined ? undefined : JSON.stringify(body) });
    let data = null; try { data = await r.json(); } catch (_) {}
    if (!r.ok) { const e = new Error((data && (data.error || data.message)) || `Request failed (${r.status})`); e.status = r.status; e.data = data; throw e; }
    return data;
  }
  let flashTimer;
  function flash(msg, bad) { const f = $('et-flash'); f.textContent = msg; f.className = 'et-flash' + (bad ? ' et-bad' : ''); f.hidden = false; clearTimeout(flashTimer); flashTimer = setTimeout(() => { f.hidden = true; }, 6000); }
  const firstRole = (def) => ((def.signer_roles || [])[0] || {}).key;
  function currentDef() {
    if (S.source === 'editor' && S.editorDef) return S.editorDef;
    if (S.source === 'draft' && S.info && S.info.draft && S.info.draft.definition) return S.info.draft.definition;
    return (S.info && S.info.definition) || S.def;
  }

  function show(name) {
    const active = name === 'empty' ? null : name === 'layout' ? 'et-layoutframe' : name === 'form' ? 'et-formview' : name === 'sign' ? 'et-signview' : 'et-resultview';
    ['et-formview', 'et-signview', 'et-resultview', 'et-layoutframe'].forEach((id) => { $(id).hidden = id !== active; });
    $('et-emptyview').hidden = name !== 'empty';
  }

  function applySize() {
    const sz = S.size, wrap = $('et-stagewrap'), stage = $('et-stage'), screen = $('et-screen');
    const pad = 32, availW = Math.max(320, wrap.clientWidth - pad), availH = Math.max(320, wrap.clientHeight - pad);
    const scale = Math.min(1, availW / sz.w, availH / sz.h);
    stage.style.width = (sz.w * scale) + 'px';
    stage.style.height = (sz.h * scale) + 'px';
    screen.style.width = sz.w + 'px';
    screen.style.height = sz.h + 'px';
    screen.style.transform = 'scale(' + scale + ')';
    $('et-formview').classList.toggle('et-phone', !!sz.phone);
    screen.classList.toggle('et-center-stage', sz.id === 'fullhd' || sz.id === 'hd');
    if (S.layoutId && $('et-layoutframe') && !$('et-layoutframe').hidden) layoutFrame();
  }

  function paintSources() {
    const sel = $('et-source');
    const opts = [];
    if (S.editorDef) opts.push(['editor', 'Current edits (not saved)']);
    if (S.info && S.info.draft && S.info.draft.definition) opts.push(['draft', S.info.draft.unpublished ? 'Saved draft (not published)' : 'Unpublished changes']);
    if (S.info && S.info.definition && !(S.info.draft && S.info.draft.unpublished && !S.info.version)) opts.push(['published', 'Published' + (S.info.version ? ' (v' + S.info.version + ')' : '')]);
    if (!opts.length) opts.push(['published', 'Published']);
    sel.innerHTML = opts.map(([v, l]) => `<option value="${esc(v)}">${esc(l)}</option>`).join('');
    if (!opts.some(([v]) => v === S.source)) S.source = opts[0][0];
    sel.value = S.source;
    sel.disabled = opts.length < 2;
    const layouts = (S.info && S.info.layouts) || [];
    $('et-layout-wrap').hidden = !layouts.length;
    $('et-layout').innerHTML = '<option value="">The form itself</option>' + layouts.map((l) => `<option value="${esc(l.id)}">${esc(l.name)}${l.mode ? ' · ' + esc(l.mode) : ''}</option>`).join('');
  }

  function paintSteps() {
    const def = currentDef(), roles = def.signer_roles || [];
    const box = $('et-steps');
    if (roles.length < 2) { box.hidden = true; return; }
    const prev = (S.previous && S.previous.roles) || [];
    box.hidden = false;
    box.innerHTML = '<ol class="et-steps">' + roles.map((r, i) => {
      const signed = prev[i] && prev[i].status === 'signed';
      const now = r.key === S.role;
      return `<li class="${signed ? 'et-done' : now ? 'et-now' : ''}">${i + 1}. ${esc(r.label)}${signed ? ' ✓' : now ? ' (this test)' : ''}</li>`;
    }).join('') + '</ol>';
  }

  function openForm() {
    const def = currentDef();
    if (!def) { show('empty'); return; }
    S.role = S.role || firstRole(def);
    $('et-title').textContent = (def.name || 'Form') + ' (test)';
    document.title = 'TEST: ' + (def.name || 'Form');
    $('et-form-title').textContent = def.name || 'Form';
    $('et-form-lead').textContent = (def.signer_roles || []).length > 1
      ? 'You are filling the fields for “' + ((def.signer_roles.find((r) => r.key === S.role) || {}).label || S.role) + '”. Later steps are tried after this signature.'
      : (def.description || 'Fill this in the way a person at a kiosk or on a phone would. Nothing you submit is stored.');
    paintSteps();
    S.form = F.render($('et-form'), F.forRole(def, S.role), { values: (S.previous && S.role !== firstRole(def)) ? S.previous.data : undefined, kiosk: !S.size.phone });
    show('form');
    applySize();
  }

  $('et-next').addEventListener('click', async () => {
    const def = currentDef(), values = S.form.getValues();
    let data = null;
    if (S.role === firstRole(def)) {
      try {
        const body = { values, source: S.source, template_id: params.get('template') || (S.info && S.info.id), role: S.role };
        if (S.source === 'editor') body.definition = S.editorDef;
        const r = await call('POST', '/api/esign/test/compute', body);
        if (!r.ok) { S.form.setErrors(r.errors); flash('Some fields need attention.', true); return; }
        data = r.data;
      } catch (e) { flash(e.message, true); return; }
    }
    S.form.setErrors([]);
    const sub = F.forRole(def, S.role);
    const lines = [];
    const src = data || { fields: values.fields || {}, sections: values.sections || {} };
    for (const f of sub.fields || []) { if (f.type === 'signature') continue; const v = X.display((src.fields || {})[f.key], f.format); if (v) lines.push(`<div class="es-kv"><span>${esc(f.label)}</span><b>${esc(v)}</b></div>`); }
    for (const s of sub.sections || []) lines.push(`<div class="es-kv"><span>${esc(s.label)}</span><b>${((src.sections || {})[s.key] || []).length} row(s)</b></div>`);
    for (const t of sub.totals || []) lines.push(`<div class="es-kv es-kv-total"><span>${esc(t.label)}</span><b>${esc(X.display((src.fields || {})[t.key], t.format))}</b></div>`);
    $('et-review').innerHTML = `<div class="es-kvs">${lines.join('') || '<span class="es-muted">No fields for this step.</span>'}</div>`;
    $('et-consent-text').textContent = def.consent_text || 'I agree to sign this form electronically.';
    $('et-consent').checked = false; $('et-sign-err').textContent = '';
    const role = (def.signer_roles || []).find((r) => r.key === S.role) || {};
    if (!$('et-signer-name').value) $('et-signer-name').value = 'Test signer (' + (role.label || 'Signer') + ')';
    if (!$('et-signer-code').value) $('et-signer-code').value = 'TEST';
    show('sign');
    S.pad = F.signaturePad($('et-sigpad'), { name: $('et-signer-name').value });
  });
  $('et-sign-back').addEventListener('click', () => show('form'));
  $('et-sign-go').addEventListener('click', async () => {
    $('et-sign-err').textContent = '';
    if (!$('et-consent').checked) { $('et-sign-err').textContent = 'Tick the box to agree (in this test).'; return; }
    if (S.pad.isEmpty()) { $('et-sign-err').textContent = 'Sign in the box, or choose Type and type a name.'; return; }
    const def = currentDef();
    const body = {
      source: S.source, template_id: params.get('template') || (S.info && S.info.id),
      values: S.form.getValues(), signature: S.pad.get(), consent: true, role: S.role,
      signer: { name: $('et-signer-name').value.trim(), code: $('et-signer-code').value.trim() },
      previous: S.previous
    };
    if (S.source === 'editor') body.definition = S.editorDef;
    $('et-sign-go').disabled = true;
    try {
      const r = await call('POST', '/api/esign/test/sign', body);
      showResult(r);
    } catch (e) {
      if (e.status === 422 && e.data) { show('form'); S.form.setErrors(e.data.errors, e.data.mismatches); flash(e.message, true); }
      else $('et-sign-err').textContent = e.message;
    } finally { $('et-sign-go').disabled = false; }
  });

  function showResult(r) {
    $('et-result-title').textContent = r.status === 'in_progress' ? 'Signed in this test — next step ready' : 'Signed in this test';
    $('et-result-text').textContent = r.message || 'Nothing was stored or sealed.';
    const lines = [];
    const data = r.data || { fields: {} };
    for (const f of (currentDef().fields || [])) { const v = X.display((data.fields || {})[f.key], f.format); if (v) lines.push(`<div class="es-kv"><span>${esc(f.label)}</span><b>${esc(v)}</b></div>`); }
    const dest = (r.deliveries || []).map((d) => `<div class="es-kv"><span>${esc(d.label || d.destination)}</span><b>${esc(d.message || d.status || '')}</b></div>`);
    $('et-result-data').innerHTML = (lines.length ? `<div class="es-kvs">${lines.join('')}</div>` : '') + (dest.length > 1 ? `<h3 class="es-h3" style="margin:14px 0 6px;">Where it would go</h3><div class="es-kvs">${dest.join('')}</div>` : '');
    const pdf = $('et-pdf');
    if (r.pdf_url) { pdf.hidden = false; pdf.src = r.pdf_url; } else { pdf.hidden = true; pdf.removeAttribute('src'); }
    const acts = [];
    if (r.next_role) {
      S.previous = { data: r.data, roles: r.roles };
      acts.push(`<button type="button" class="es-btn es-btn-primary" id="et-next-role">Continue as ${esc(r.next_role_label || r.next_role)}</button>`);
    } else { S.previous = { data: r.data, roles: r.roles }; }
    acts.push('<button type="button" class="es-btn es-btn-ghost" id="et-again">Reset</button>');
    $('et-result-actions').innerHTML = acts.join('');
    const nr = $('et-next-role');
    if (nr) nr.addEventListener('click', () => { S.role = r.next_role; openForm(); });
    const ag = $('et-again'); if (ag) ag.addEventListener('click', reset);
    show('result');
  }

  function layoutFrame() {
    const id = S.layoutId; if (!id) return;
    const url = `/preview.html?layout=${encodeURIComponent(id)}&preview=1&esign_test=1&t=${Date.now()}`;
    const f = $('et-layoutframe');
    if (f.dataset.src !== url) { f.dataset.src = url; f.src = url; }
    show('layout');
  }

  function reset() {
    if (!currentDef()) return;
    S.previous = null; S.role = null; S.form = null; S.pad = null;
    $('et-signer-name').value = ''; $('et-signer-code').value = '';
    $('et-pdf').removeAttribute('src');
    if (S.layoutId) layoutFrame(); else openForm();
  }

  $('et-reset').addEventListener('click', reset);
  $('et-close').addEventListener('click', () => { if (window.opener && !window.opener.closed) { window.close(); } else { location.href = '/'; } });
  $('et-source').addEventListener('change', () => { S.source = $('et-source').value; S.previous = null; S.role = null; if (!S.layoutId) openForm(); });
  $('et-size').innerHTML = SIZES.map((s) => `<option value="${s.id}">${esc(s.label)}</option>`).join('');
  $('et-size').value = 'hd';
  $('et-size').addEventListener('change', () => { S.size = SIZES.find((s) => s.id === $('et-size').value) || SIZES[1]; applySize(); });
  $('et-layout').addEventListener('change', () => { S.layoutId = $('et-layout').value; S.previous = null; if (S.layoutId) layoutFrame(); else openForm(); applySize(); });
  window.addEventListener('resize', applySize);
  window.addEventListener('message', (ev) => {
    if (ev.origin !== location.origin) return;
    const d = ev.data; if (!d || d.type !== 'esign-test-result') return;
    showResult(Object.assign({ message: (d.data && d.data.message) || 'Test only: nothing was stored.', status: (d.data && d.data.status) || 'saved', data: d.data && d.data.data, pdf_url: d.data && d.data.pdf_url }, d.data || {}));
  });

  async function boot() {
    try { S.editorDef = JSON.parse(sessionStorage.getItem('esign-test-def') || 'null'); } catch (_) { S.editorDef = null; }
    if (S.editorDef && S.editorDef.definition) { if (!params.get('template') || S.editorDef.template_id === params.get('template')) S.editorDef = S.editorDef.definition; }
    const id = params.get('template');
    if (id) {
      try { S.info = await call('GET', `/api/esign/templates/${encodeURIComponent(id)}/test`); }
      catch (e) { flash(e.message, true); }
    }
    if (params.get('source') === 'editor' && S.editorDef) S.source = 'editor';
    else if (S.info && S.info.draft && S.info.draft.unpublished) S.source = 'draft';
    else S.source = 'published';
    paintSources();
    if (!currentDef()) { show('empty'); applySize(); return; }
    openForm();
  }
  boot();
  window.EsignTest = { state: S, reset };
})();
