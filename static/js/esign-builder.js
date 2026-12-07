/* E-sign form builder (Forms tab of the E-Signatures page).
 *
 * List: one card per form (Test form / Fill / Edit / Make a layout / Duplicate / Archive).
 * Editor: three panes. Left, a palette of field types (click or drag to add).
 * Middle, the form drawn the way people will fill it in; click a part to select
 * it, drag the grip or use the arrows to reorder. Right, the properties of the
 * selected part (label, type, required, help, formula editor with a field
 * picker and live result, table columns).
 * Save keeps your changes as a draft; Publish makes them the next version that
 * kiosks and layouts use. Signed documents keep the version they were signed
 * with. */
(function () {
  'use strict';
  const F = window.EsignForm, X = window.EsignExpr, esc = F.esc;
  const TYPES = [
    ['text', 'Text'], ['long_text', 'Long text'], ['number', 'Number'], ['integer', 'Whole number'], ['date', 'Date'], ['time', 'Time'],
    ['email', 'Email'], ['select', 'Choice'], ['bool', 'Checkbox'], ['link', 'Hyperlink'], ['calc', 'Formula'], ['signature', 'Signature'],
  ];
  const typeLabel = (t) => (TYPES.find((x) => x[0] === t) || [t, t])[1];
  const FORMATS = [['', 'Plain'], ['number', 'Number (2 dp)'], ['integer', 'Whole number'], ['hours', 'Hours'], ['currency', 'Currency']];
  const KEY_RE = /^[a-z][a-z0-9_]{0,39}$/;
  const GROUP_RE = /^[A-Za-z0-9 _-]{1,40}$/;
  const CONSENT = 'I agree to sign this document electronically. I confirm that the information above is true and complete to the best of my knowledge, that I am the person signed in, and that my electronic signature has the same effect as my handwritten signature.';


  const clone = (v) => JSON.parse(JSON.stringify(v));
  function keyFrom(label, taken) {
    let k = String(label || '').toLowerCase().replace(/[^a-z0-9]+/g, '_').replace(/^_+|_+$/g, '').slice(0, 34);
    if (!/^[a-z]/.test(k)) k = 'f_' + k;
    if (k === 'f_') k = 'field';
    let out = k, n = 2;
    while (taken.includes(out)) out = `${k}_${n++}`;
    return out;
  }
  function allKeys(def) {
    return [...(def.fields || []).map((f) => f.key), ...(def.sections || []).map((s) => s.key), ...(def.totals || []).map((t) => t.key)];
  }
  function blankDef() {
    return { kind: 'form', name: 'New form', description: '', consent_text: CONSENT, fields: [{ key: 'name', label: 'Name', type: 'text', required: true }], sections: [], totals: [], checks: [], summary: {}, signer_roles: [{ key: 'signer', label: 'Signed by' }] };
  }
  function newField(type, taken, inTable) {
    const label = typeLabel(type);
    const f = { key: keyFrom(label, taken), label, type, required: false };
    if (type === 'select') f.config = { options: ['Option 1', 'Option 2'] };
    if (type === 'calc') { f.expr = '0'; f.format = 'number'; }
    if (type === 'signature') f.label = 'Signature';
    if (inTable) f.width = type === 'long_text' || type === 'text' ? 2 : 1;
    return f;
  }

  /* Names a formula may use at a given position, the same rule the server checks:
   * header formulas use header fields above them; columns use the header and
   * columns to their left; totals use the header, every table column (as
   * table.column) and earlier totals. */
  function namesFor(def, where) {
    const header = [];
    for (const f of def.fields || []) {
      if (where.kind === 'field' && f === where.item) break;
      if (f.type !== 'signature') header.push({ name: f.key, label: f.label });
    }
    if (where.kind === 'field') return header;
    const allHeader = (def.fields || []).filter((f) => f.type !== 'signature').map((f) => ({ name: f.key, label: f.label }));
    if (where.kind === 'column') {
      const cols = [];
      for (const c of where.section.columns) { if (c === where.item) break; cols.push({ name: c.key, label: `${c.label} (this row)` }); }
      return cols.concat(allHeader);
    }
    const out = allHeader.slice();
    for (const s of def.sections || []) for (const c of s.columns) out.push({ name: `${s.key}.${c.key}`, label: `${s.label} › ${c.label} (all rows)` });
    for (const t of def.totals || []) { if (t === where.item) break; out.push({ name: t.key, label: t.label }); }
    return out;
  }

  function checkFormula(def, src, where) {
    if (!String(src || '').trim()) return { error: 'Enter a formula' };
    let ast;
    try { ast = X.parse(src); } catch (e) { return { error: e.message }; }
    const known = namesFor(def, where).map((n) => n.name);
    const bad = X.refs(ast).filter((r) => !known.includes(r));
    if (bad.length) return { error: `Unknown or later field: ${bad.join(', ')}` };
    return { ok: true };
  }

  /* Client-side checks before save; the server repeats them all. */
  function problems(def) {
    const out = [];
    if (!String(def.name || '').trim()) out.push('The form needs a name.');
    if (!KEY_RE.test(def.kind || '')) out.push('Form type must be a lowercase key (letters, digits, _).');
    if (String(def.consent_text || '').trim().length < 20) out.push('Consent text must be at least 20 characters.');
    const seen = [];
    const fieldIssues = (f, ctx, where) => {
      if (!KEY_RE.test(f.key)) out.push(`${ctx}: key "${f.key}" must start with a letter and use a-z, 0-9 and _.`);
      if (!String(f.label || '').trim()) out.push(`${ctx}: "${f.key}" needs a label.`);
      if (f.type === 'select' && !((f.config && f.config.options) || []).length) out.push(`${ctx}: "${f.label}" needs at least one choice.`);
      if (f.type === 'calc') { const r = checkFormula(def, f.expr, where); if (r.error) out.push(`${ctx}: "${f.label}": ${r.error}`); }
    };
    let sigs = 0;
    for (const f of def.fields || []) {
      if (seen.includes(f.key)) out.push(`Duplicate key "${f.key}".`); seen.push(f.key);
      if (f.type === 'signature') sigs++;
      fieldIssues(f, 'Field', { kind: 'field', item: f });
    }
    if (sigs > 1) out.push('A form can have only one signature field.');
    for (const s of def.sections || []) {
      if (!KEY_RE.test(s.key) || seen.includes(s.key)) out.push(`Table key "${s.key}" is invalid or used twice.`); seen.push(s.key);
      if (!s.columns.length) out.push(`Table "${s.label}" needs at least one column.`);
      if (!(s.max_rows >= 1 && s.max_rows <= 200 && s.min_rows <= s.max_rows)) out.push(`Table "${s.label}": rows must be between min and max (max 200).`);
      const cols = [];
      for (const c of s.columns) { if (cols.includes(c.key)) out.push(`Table "${s.label}": duplicate column "${c.key}".`); cols.push(c.key); fieldIssues(c, `Table "${s.label}"`, { kind: 'column', item: c, section: s }); }
    }
    for (const t of def.totals || []) {
      if (seen.includes(t.key)) out.push(`Duplicate key "${t.key}".`); seen.push(t.key);
      fieldIssues(t, 'Total', { kind: 'total', item: t });
    }
    const roles = def.signer_roles || [];
    for (const r of roles) for (const g of r.groups || []) if (!GROUP_RE.test(g)) out.push(`Signer group "${g}" may only use letters, digits, spaces, - and _.`);
    if (roles.length > 1 && (def.fields || []).some((f) => f.type === 'signature')) out.push('With more than one signature step, each step gets its own signature block: remove the Signature field.');
    for (const r of roles.slice(1)) if (!String(r.label || '').trim()) out.push('Every signature step needs a name (e.g. “Supervisor approval”).');
    return out;
  }

  /* Remove empty optional values so the saved definition stays tidy. */
  function tidy(def) {
    const d = clone(def);
    const field = (f) => {
      for (const k of ['help', 'format', 'expr']) if (f[k] === '' || f[k] == null) delete f[k];
      if (f.type !== 'calc') delete f.expr;
      if (f.type !== 'select' && f.config) delete f.config.options;
      if (f.config && !Object.keys(f.config).length) delete f.config;
      if (!f.required) delete f.required;
      return f;
    };
    d.fields = (d.fields || []).map(field);
    d.totals = (d.totals || []).map(field);
    d.sections = (d.sections || []).map((s) => Object.assign(s, { columns: s.columns.map(field) }));
    for (const r of d.signer_roles || []) { if (!(r.groups || []).length) delete r.groups; if (!(r.people || []).length) delete r.people; if (!r.email) delete r.email; }
    const multi = (d.signer_roles || []).length > 1, keys = (d.signer_roles || []).map((r) => r.key);
    for (const f of d.fields) if (!multi || !f.role || f.role === keys[0] || !keys.includes(f.role)) delete f.role;
    for (const sct of d.sections) { if (!multi || !sct.role || sct.role === keys[0] || !keys.includes(sct.role)) delete sct.role; for (const c of sct.columns) delete c.role; }
    for (const k of ['period', 'amount', 'amount_format']) if (d.summary && !d.summary[k]) delete d.summary[k];
    return d;
  }

  // ── State ───────────────────────────────────────────────────────────────
  const B = { ctx: null, list: [], showArchived: false, tpl: null, def: null, preview: null, dirty: false, touchedKeys: new WeakSet(), sel: { kind: 'form' }, signers: [], drag: null, functions: null, root: null };
  const GLYPH = { text: 'Aa', long_text: '¶', number: '1.5', integer: '123', date: 'D', time: 'T', email: '@', select: '▾', bool: '☑', link: '↗', calc: 'ƒ', signature: '✍' };
  const TYPE_HELP = { calc: 'Worked out from other fields', signature: 'Where the person signs', select: 'Pick one of your choices', link: 'A web address' };
  const NUMERIC = ['number', 'integer', 'calc'];
  const $q = (el, s) => el.querySelector(s);

  const when = (s) => { if (!s) return ''; const d = new Date(s); return isNaN(d) ? '' : d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' }); };
  function describe(def) {
    const nf = (def.fields || []).filter((f) => f.type !== 'signature').length, ns = (def.sections || []).length, nt = (def.totals || []).length;
    const parts = [`${nf} field${nf === 1 ? '' : 's'}`];
    if (ns) parts.push(`${ns} table${ns === 1 ? '' : 's'}`);
    if (nt) parts.push(`${nt} total${nt === 1 ? '' : 's'}`);
    return parts.join(' · ');
  }
  const unpublished = (t) => !!(t && t.draft && t.draft.unpublished);


  /** Open the sandboxed test page the same way Layout Preview opens: a new window. */
  function openTest(tpl, def) {
    try {
      if (def) sessionStorage.setItem('esign-test-def', JSON.stringify({ template_id: tpl && tpl.id, definition: def }));
      else sessionStorage.removeItem('esign-test-def');
    } catch (_) {}
    const q = new URLSearchParams();
    if (tpl && tpl.id) q.set('template', tpl.id);
    if (def) q.set('source', 'editor');
    const url = '/esign-test.html?' + q.toString();
    const w = window.open(url, 'screentra-esign-test');
    if (w) w.focus(); else window.location.href = url;
  }

  // ── Forms list (cards) ──────────────────────────────────────────────────
  async function list(p) {
    B.root = p;
    const [t, people] = await Promise.all([B.ctx.api('GET', '/api/esign/templates'), B.ctx.people ? B.ctx.people() : []]);
    B.signers = people;
    B.list = (t.templates || []).filter((x) => B.showArchived || !x.archived || unpublished(x));
    B.functions = t.functions || X.FUNCTIONS;
    const badges = (x) => unpublished(x) ? '<span class="es-pill es-pill-info">Not published</span>'
      : `<span class="es-pill es-pill-ok">Version ${esc(x.version)}</span>${x.draft ? ' <span class="es-pill es-pill-warn">Unpublished changes</span>' : ''}${x.archived ? ' <span class="es-pill">Archived</span>' : ''}${x.builtin ? ' <span class="es-pill">Starting point</span>' : ''}`;
    p.innerHTML = `
      <div class="es-toolbar"><p class="es-small es-muted" style="margin:0;max-width:560px">The forms people fill in and sign. Fill one out here, make an interactive layout for a screen, or open it to change what it asks.</p>
        <div class="es-row" style="margin-top:0"><label class="es-small es-muted"><input type="checkbox" id="esb-arch"${B.showArchived ? ' checked' : ''}> Show archived</label><button type="button" class="es-btn es-btn-primary" id="esb-new">+ New form</button></div></div>
      <div class="esb-cards">${B.list.map((x) => {
        const live = !x.archived && !unpublished(x);
        const shown = x.draft && x.draft.definition ? x.draft.definition : x.definition;
        return `<article class="es-card esb-formcard${x.archived ? ' esb-archived' : ''}" data-id="${esc(x.id)}">
          <div class="esb-fc-top"><h3 class="es-h3">${esc((shown && shown.name) || x.name)}</h3><div class="esb-fc-badges">${badges(x)}</div></div>
          <div class="es-small es-muted">${esc(kindName(x.kind))} · ${esc(describe(shown || x.definition))}</div>
          <div class="es-small es-muted">Last edited ${esc(when(x.draft ? x.draft.updated_at : x.updated_at))}</div>
          <div class="esb-fc-actions"><button type="button" class="es-btn es-btn-ghost" data-test="${esc(x.id)}">Test form</button><button type="button" class="es-btn es-btn-primary" data-fill="${esc(x.id)}"${live ? '' : ' disabled'}>Fill</button><button type="button" class="es-btn es-btn-ghost" data-edit="${esc(x.id)}">Edit</button><button type="button" class="es-btn es-btn-ghost" data-layout="${esc(x.id)}"${live ? '' : ' disabled'}>Make a layout</button><button type="button" class="es-btn es-btn-ghost" data-dup="${esc(x.id)}">Duplicate</button>${unpublished(x) ? `<button type="button" class="es-btn es-btn-ghost es-danger" data-discard="${esc(x.id)}">Delete</button>` : `<button type="button" class="es-btn es-btn-ghost" data-arch="${esc(x.id)}" data-to="${x.archived ? '0' : '1'}">${x.archived ? 'Restore' : 'Archive'}</button>`}</div>
        </article>`; }).join('') || '<p class="es-muted es-empty">No forms yet.</p>'}</div>
      <div id="esb-layout-box" class="esb-modalhost"></div>`;
    p.querySelector('#esb-arch').addEventListener('change', (e) => { B.showArchived = e.target.checked; list(p); });
    p.querySelector('#esb-new').addEventListener('click', () => edit(p, null));
    const byId = (id) => B.list.find((x) => x.id === id);
    p.querySelectorAll('[data-test]').forEach((b) => b.addEventListener('click', () => openTest(byId(b.dataset.test))));
    p.querySelectorAll('[data-fill]').forEach((b) => b.addEventListener('click', () => B.ctx.fill(b.dataset.fill)));
    p.querySelectorAll('[data-edit]').forEach((b) => b.addEventListener('click', () => edit(p, byId(b.dataset.edit))));
    p.querySelectorAll('[data-dup]').forEach((b) => b.addEventListener('click', async () => {
      const src = byId(b.dataset.dup);
      const name = prompt('Name for the copy:', `${src.name} (copy)`);
      if (name === null) return;
      try { const t2 = await B.ctx.api('POST', `/api/esign/templates/${encodeURIComponent(src.id)}/duplicate`, { name: name.trim() || undefined }); B.ctx.toast(`Created ${t2.name}`); edit(p, t2); }
      catch (e) { B.ctx.toast(e.message, 'bad'); }
    }));
    p.querySelectorAll('[data-arch]').forEach((b) => b.addEventListener('click', async () => {
      const t2 = byId(b.dataset.arch);
      const archive = b.dataset.to === '1';
      if (archive && !confirm(`Archive "${t2.name}"? Devices and layouts stop offering it. Signed documents and open drafts are kept.`)) return;
      try { await B.ctx.api('PUT', `/api/esign/templates/${encodeURIComponent(t2.id)}`, { definition: t2.definition, archived: archive }); B.ctx.toast(archive ? 'Archived' : 'Restored'); list(p); }
      catch (e) { B.ctx.toast(e.message, 'bad'); }
    }));
    p.querySelectorAll('[data-discard]').forEach((b) => b.addEventListener('click', async () => {
      const t2 = byId(b.dataset.discard);
      if (!confirm(`Delete "${t2.name}"? It was never published.`)) return;
      try { await B.ctx.api('DELETE', `/api/esign/templates/${encodeURIComponent(t2.id)}/draft`); B.ctx.toast('Deleted'); list(p); } catch (e) { B.ctx.toast(e.message, 'bad'); }
    }));
    p.querySelectorAll('[data-layout]').forEach((b) => b.addEventListener('click', () => layoutDialog(p.querySelector('#esb-layout-box'), byId(b.dataset.layout))));
  }
  const kindName = (k) => ({ timesheet: 'Timesheet', requisition: 'Requisition' })[k] || String(k || '').replace(/[-_]+/g, ' ').replace(/^./, (c) => c.toUpperCase());

  /* "Make a layout": creates an interactive layout already mapped to this form. */
  function layoutDialog(box, t) {
    const secs = (t.definition.sections || []);
    box.innerHTML = `<div class="es-card"><h3 class="es-h3">Make an interactive layout for "${esc(t.name)}"</h3>
      <p class="es-small es-muted">Creates a layout with one input per form field, already linked to this form. Open it in the layout editor to arrange it, then publish it to a display. Submissions arrive here without anyone opening the form.</p>
      <div class="esb-grid">
        <label class="es-field"><span class="es-label">Layout name</span><input class="es-input" id="esl-name" value="${esc(t.name)} entry" maxlength="120"></label>
        <label class="es-field"><span class="es-label">Each submission</span><select class="es-input" id="esl-mode"><option value="entry">Creates a new form</option>${secs.length ? '<option value="append_row">Adds a row to the person\'s open form</option>' : ''}</select></label>
        <label class="es-field" id="esl-sec-wrap" hidden><span class="es-label">Table</span><select class="es-input" id="esl-sec">${secs.map((s) => `<option value="${esc(s.key)}">${esc(s.label)}</option>`).join('')}</select></label>
        <label class="es-field" id="esl-per-wrap" hidden><span class="es-label">One open form per</span><select class="es-input" id="esl-period"><option value="week">Week (Mon–Sun)</option><option value="day">Day</option><option value="month">Month</option><option value="none">Until signed</option></select></label>
        <label class="es-field"><span class="es-label">Who is submitting</span><select class="es-input" id="esl-id"><option value="pin">Employee code + PIN on the layout</option><option value="kiosk">The person signed in at the linked kiosk</option><option value="anonymous">Anyone (no sign-in)</option><option value="external">Someone outside the organization (name + email, confirmed by email)</option></select></label>
        <label class="es-field"><span class="es-label">Signature</span><select class="es-input" id="esl-sig"><option value="1">Signed later at a kiosk or here</option><option value="0">No signature required</option></select></label>
      </div>
      <p class="es-err" id="esl-err"></p>
      <div class="es-row es-row-end"><button type="button" class="es-btn es-btn-ghost" id="esl-cancel">Cancel</button><button type="button" class="es-btn es-btn-primary" id="esl-go">Create layout</button></div></div>`;
    const $ = (s) => box.querySelector(s);
    const sync = () => { const a = $('#esl-mode').value === 'append_row'; $('#esl-sec-wrap').hidden = !a; $('#esl-per-wrap').hidden = !a; if (a && ['anonymous', 'external'].includes($('#esl-id').value)) $('#esl-id').value = 'pin'; $('#esl-id').querySelector('[value="anonymous"]').disabled = a; $('#esl-id').querySelector('[value="external"]').disabled = a; };
    $('#esl-mode').addEventListener('change', sync); sync();
    $('#esl-cancel').addEventListener('click', () => { box.innerHTML = ''; });
    $('#esl-go').addEventListener('click', async () => {
      const append = $('#esl-mode').value === 'append_row';
      const binding = { mode: $('#esl-mode').value, identity: $('#esl-id').value, signature_required: $('#esl-sig').value === '1' };
      if (append) { binding.section = $('#esl-sec').value; binding.period = $('#esl-period').value; }
      try {
        const r = await B.ctx.api('POST', `/api/esign/templates/${encodeURIComponent(t.id)}/layout`, { name: $('#esl-name').value, binding });
        box.innerHTML = `<div class="es-correction"><b>Created layout "${esc(r.layout.name)}".</b> Find it in the layout editor, arrange it, and publish it to a display. Its inputs are already mapped to the form (Data panel › Save submissions to).</div>`;
        B.ctx.toast('Layout created');
      } catch (e) { $('#esl-err').textContent = e.message; }
    });
    box.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
  }

  // ── Editor shell ────────────────────────────────────────────────────────
  async function edit(p, tpl) {
    B.root = p;
    B.tpl = tpl;
    const src = tpl && tpl.draft && tpl.draft.definition ? tpl.draft.definition : tpl ? tpl.definition : null;
    B.def = src ? clone(src) : blankDef();
    if (!B.def.signer_roles || !B.def.signer_roles.length) B.def.signer_roles = [{ key: 'signer', label: 'Signed by' }];
    B.def.fields = B.def.fields || []; B.def.sections = B.def.sections || []; B.def.totals = B.def.totals || [];
    B.def.summary = B.def.summary || {}; B.def.checks = B.def.checks || [];
    B.dirty = false; B.preview = null; B.sel = { kind: 'form' }; B.touchedKeys = new WeakSet();
    if (!B.signers.length && B.ctx.people) B.signers = await B.ctx.people();
    if (!B.functions) { try { B.functions = (await B.ctx.api('GET', '/api/esign/templates')).functions; } catch (_) {} }
    // Saved keys are referenced by layouts and documents: never auto-rename them.
    if (tpl) { const mark = (f) => B.touchedKeys.add(f); B.def.fields.forEach(mark); B.def.totals.forEach(mark); B.def.sections.forEach((s) => { mark(s); s.columns.forEach(mark); }); }
    p.innerHTML = `
      <div class="esb-bar">
        <button type="button" class="es-btn es-btn-ghost" id="esb-back">← Forms</button>
        <input class="es-input esb-name" id="esb-name" value="${esc(B.def.name)}" maxlength="120" aria-label="Form name" placeholder="Form name">
        <span class="esb-state" id="esb-state"></span>
        <span class="esb-grow"></span>
        <button type="button" class="es-btn es-btn-ghost" id="esb-test">Test form</button>
        <button type="button" class="es-btn es-btn-ghost" id="esb-pdf">Preview PDF</button>
        <div class="esb-menuwrap"><button type="button" class="es-btn es-btn-ghost" id="esb-more" aria-haspopup="true" aria-label="More">⋯</button>
          <div class="esb-menu" id="esb-menu" hidden>
            ${tpl && !unpublished(tpl) ? '<button type="button" data-m="versions">Version history…</button>' : ''}
            <button type="button" data-m="json">Advanced: edit as JSON…</button>
            ${tpl && tpl.draft && !unpublished(tpl) ? '<button type="button" data-m="discard">Discard unpublished changes</button>' : ''}
            ${tpl && unpublished(tpl) ? '<button type="button" data-m="discard">Delete this form</button>' : ''}
          </div></div>
        <button type="button" class="es-btn es-btn-ghost" id="esb-save">Save</button>
        <button type="button" class="es-btn es-btn-primary" id="esb-publish">Publish</button>
      </div>
      <div class="esb-problems-wrap" id="esb-problems"></div>
      <div class="esb-3">
        <aside class="esb-pal" id="esb-pal" aria-label="Add a field"></aside>
        <main class="esb-canvas" id="esb-canvas" aria-label="Form"></main>
        <aside class="esb-props" id="esb-props" aria-label="Properties"></aside>
      </div>
      <div id="esb-modal" class="esb-modalhost"></div>`;
    $q(p, '#esb-back').addEventListener('click', () => { if (B.dirty && !confirm('Leave without saving your changes?')) return; list(p); });
    $q(p, '#esb-name').addEventListener('input', (e) => { B.def.name = e.target.value; changed(false); const h = $q(p, '.esb-doc-title'); if (h) h.textContent = B.def.name || 'Untitled form'; });
    $q(p, '#esb-save').addEventListener('click', () => save(p, false));
    $q(p, '#esb-publish').addEventListener('click', () => save(p, true));
    $q(p, '#esb-test').addEventListener('click', () => openTest(B.tpl, B.def));
    $q(p, '#esb-pdf').addEventListener('click', () => pdfDrawer(p));
    const menu = $q(p, '#esb-menu');
    $q(p, '#esb-more').addEventListener('click', (e) => { e.stopPropagation(); menu.hidden = !menu.hidden; });
    document.addEventListener('click', function close(e) { if (!document.body.contains(menu)) { document.removeEventListener('click', close); return; } if (!menu.contains(e.target)) menu.hidden = true; });
    menu.querySelectorAll('[data-m]').forEach((b) => b.addEventListener('click', () => { menu.hidden = true; ({ versions: () => versionsDrawer(p), json: () => jsonBox(p), discard: () => discardDraft(p) })[b.dataset.m](); }));
    drawPalette(); drawCanvas(); drawProps(); updateState();
  }

  function updateState() {
    const el = $q(B.root, '#esb-state'); if (!el) return;
    const t = B.tpl;
    let text, cls = '';
    if (B.dirty) { text = 'Unsaved changes'; cls = 'warn'; }
    else if (!t) { text = 'New form · not saved yet'; cls = 'info'; }
    else if (unpublished(t)) { text = 'Saved · not published yet'; cls = 'info'; }
    else if (t.draft) { text = `Draft saved · version ${t.version} is live`; cls = 'info'; }
    else { text = `Published · version ${t.version}`; cls = 'ok'; }
    el.className = `esb-state es-pill es-pill-${cls || 'ok'}`; el.textContent = text;
  }
  function changed(redraw) {
    B.dirty = true; updateState();
    if (redraw) { drawCanvas(); drawProps(); } else { clearTimeout(changed._t); changed._t = setTimeout(() => { drawCanvas(); refreshFormulas(); }, 160); }
    refreshProblems();
  }
  function refreshProblems() {
    const probs = problems(B.def);
    const pb = $q(B.root, '#esb-problems'); if (!pb) return;
    pb.innerHTML = probs.length ? `<div class="esb-problems"><b>To fix before you publish:</b><ul>${probs.slice(0, 6).map((x) => `<li>${esc(x)}</li>`).join('')}${probs.length > 6 ? `<li>…and ${probs.length - 6} more</li>` : ''}</ul></div>` : '';
  }

  // ── Palette (left) ──────────────────────────────────────────────────────
  function addTarget() {
    const s = B.sel;
    if (s.kind === 'section') return s.item;
    if (s.kind === 'column') return s.section;
    return null;
  }
  function drawPalette() {
    const pal = $q(B.root, '#esb-pal');
    const tgt = addTarget();
    const hasSig = B.def.fields.some((f) => f.type === 'signature');
    pal.innerHTML = `
      <h4 class="esb-ph">${tgt ? `Add a column to “${esc(tgt.label)}”` : 'Add a field'}</h4>
      <p class="es-small es-muted esb-pnote">Click, or drag onto the form.${tgt ? ' <button type="button" class="esb-linkbtn" id="esb-to-form">Add to the form instead</button>' : ''}</p>
      <div class="esb-ptypes">${TYPES.filter(([t]) => !(tgt && t === 'signature')).map(([t, l]) => `<button type="button" class="esb-ptype" draggable="true" data-add="${t}" title="${esc(TYPE_HELP[t] || l)}"${t === 'signature' && hasSig ? ' disabled' : ''}><span class="esb-glyph">${esc(GLYPH[t])}</span>${esc(l)}</button>`).join('')}</div>
      <h4 class="esb-ph">Add a block</h4>
      <div class="esb-ptypes">
        <button type="button" class="esb-ptype" draggable="true" data-addsec title="A table where people add rows, like time entries or order lines"${B.def.sections.length >= 4 ? ' disabled' : ''}><span class="esb-glyph">▦</span>Table</button>
        <button type="button" class="esb-ptype" draggable="true" data-addtotal title="A formula over the whole form, like a grand total"><span class="esb-glyph">Σ</span>Total</button></div>`;
    const toForm = $q(pal, '#esb-to-form'); if (toForm) toForm.addEventListener('click', () => select({ kind: 'form' }));
    pal.querySelectorAll('[data-add]').forEach((b) => {
      b.addEventListener('click', () => addField(b.dataset.add));
      b.addEventListener('dragstart', (e) => { B.drag = { add: b.dataset.add }; e.dataTransfer.setData('text/plain', 'esb'); e.dataTransfer.effectAllowed = 'copy'; });
      b.addEventListener('dragend', clearDrop);
    });
    const sec = $q(pal, '[data-addsec]'), tot = $q(pal, '[data-addtotal]');
    sec.addEventListener('click', () => addSection()); tot.addEventListener('click', () => addTotal());
    sec.addEventListener('dragstart', (e) => { B.drag = { addSection: true }; e.dataTransfer.setData('text/plain', 'esb'); });
    tot.addEventListener('dragstart', (e) => { B.drag = { addTotal: true }; e.dataTransfer.setData('text/plain', 'esb'); });
    [sec, tot].forEach((b) => b.addEventListener('dragend', clearDrop));
  }

  // ── Adding, moving and removing ─────────────────────────────────────────
  function listOf(ref) {
    if (ref.kind === 'field') return B.def.fields;
    if (ref.kind === 'total') return B.def.totals;
    if (ref.kind === 'section') return B.def.sections;
    return ref.section.columns;
  }
  function insertAt(list, item, near, after) {
    let i = near ? list.indexOf(near) : -1;
    if (i < 0) list.push(item); else list.splice(after ? i + 1 : i, 0, item);
  }
  function addField(type, near, after, section) {
    const tgt = section || addTarget();
    if (type === 'signature' && B.def.fields.some((f) => f.type === 'signature')) { B.ctx.toast('A form has one signature field', 'bad'); return; }
    if (tgt) {
      const f = newField(type, tgt.columns.map((c) => c.key), true);
      const nearCol = near || (B.sel.kind === 'column' && B.sel.section === tgt ? B.sel.item : null);
      insertAt(tgt.columns, f, nearCol, near ? after : true);
      B.sel = { kind: 'column', item: f, section: tgt };
    } else {
      const f = newField(type, allKeys(B.def), false);
      const nearF = near || (B.sel.kind === 'field' ? B.sel.item : null);
      insertAt(B.def.fields, f, nearF, near ? after : true);
      B.sel = { kind: 'field', item: f };
    }
    changed(true); drawPalette(); focusLabel();
  }
  function addSection(near, after) {
    if (B.def.sections.length >= 4) return;
    const s = { key: keyFrom('Lines', allKeys(B.def)), label: 'Lines', min_rows: 0, max_rows: 20, columns: [newField('text', [], true)] };
    insertAt(B.def.sections, s, near, after);
    B.sel = { kind: 'section', item: s }; changed(true); drawPalette(); focusLabel();
  }
  function addTotal(near, after) {
    const f = newField('calc', allKeys(B.def), false); f.label = 'Total'; f.key = keyFrom('Total', allKeys(B.def));
    const first = B.def.sections[0];
    const num = first && first.columns.find((c) => NUMERIC.includes(c.type));
    f.expr = num ? `SUM(${first.key}.${num.key})` : '0';
    insertAt(B.def.totals, f, near, after);
    B.sel = { kind: 'total', item: f }; changed(true); drawPalette(); focusLabel();
  }
  function focusLabel() { const el = $q(B.root, '#esb-props [data-p="label"]'); if (el) { el.focus(); el.select(); } }
  function moveItem(ref, delta) {
    const l = listOf(ref), i = l.indexOf(ref.item), j = i + delta;
    if (i < 0 || j < 0 || j >= l.length) return;
    [l[i], l[j]] = [l[j], l[i]]; changed(true);
  }
  function removeItem(ref) {
    const label = ref.item.label || ref.item.key;
    const what = ref.kind === 'section' ? `the table “${label}” and its columns` : `“${label}”`;
    if (!confirm(`Remove ${what}? Formulas or layouts that use it must be updated.`)) return;
    const l = listOf(ref); l.splice(l.indexOf(ref.item), 1);
    B.sel = ref.kind === 'column' ? { kind: 'section', item: ref.section } : { kind: 'form' };
    changed(true); drawPalette();
  }

  // ── Canvas (middle): the real form, decorated ───────────────────────────
  function sigLabel() { const s = B.def.fields.find((f) => f.type === 'signature'); return s ? s.label : ((B.def.signer_roles[0] || {}).label || 'Signature'); }
  function drawCanvas() {
    const box = $q(B.root, '#esb-canvas'); if (!box) return;
    const keep = B.preview && B.preview.rawValues ? B.preview.rawValues() : undefined;
    const scroll = box.scrollTop;
    box.innerHTML = `<div class="esb-paper">
      <div class="esb-doc-head esb-item" data-esb="form" tabindex="0" role="button" aria-label="Form settings"><h2 class="esb-doc-title">${esc(B.def.name || 'Untitled form')}</h2>${B.def.description ? '' : '<p class="es-desc es-muted">Add a description in the form settings…</p>'}</div>
      <div class="esb-form"></div>
      <div class="esb-item esb-signblock" data-esb="signer" tabindex="0" role="button"><span class="es-label">${esc(sigLabel())}</span><span class="es-muted es-small">Signature, name, date and time are added when the form is signed.</span>${whoText() ? `<span class="es-small esb-who">${esc(whoText())}</span>` : ''}</div>
      ${B.def.signer_roles.slice(1).map((r, i) => `<div class="esb-item esb-signblock esb-signblock-next" data-esb="signer" tabindex="0" role="button"><span class="es-label">${i + 2}. ${esc(r.label || 'Next signature')}</span><span class="es-muted es-small">Signs after step ${i + 1}${r.email ? ` · emailed to ${esc(r.email)}` : ''}. Fills only the fields marked for this step.</span>${whoText(r) ? `<span class="es-small esb-who">${esc(whoText(r))}</span>` : ''}</div>`).join('')}</div>`;
    const formEl = $q(box, '.esb-form');
    try { B.preview = F.render(formEl, tidy(B.def), { values: keep }); }
    catch (e) { formEl.innerHTML = `<p class="es-err">${esc(e.message)}</p>`; B.preview = null; }
    formEl.addEventListener('input', refreshFormulas); formEl.addEventListener('change', refreshFormulas);
    decorate(box);
    box.scrollTop = scroll;
    refreshFormulas();
  }
  function whoText(role) {
    const r = role || B.def.signer_roles[0] || {};
    const g = (r.groups || []), pp = (r.people || []);
    if (!g.length && !pp.length) return '';
    return 'Signed by ' + [...g.map((x) => `the ${x} group`), ...pp.map((c) => (B.signers.find((s) => s.code.toLowerCase() === String(c).toLowerCase()) || { name: c }).name)].join(', ');
  }

  function refOf(el) { return el._ref; }
  function decorate(box) {
    const formEl = $q(box, '.esb-form');
    const mark = (el, ref, grip) => {
      el._ref = ref; el.dataset.esb = ref.kind; el.classList.add('esb-item'); el.tabIndex = 0;
      el.addEventListener('click', (e) => { if (e.target.closest('.esb-grip')) return; e.stopPropagation(); select(ref, true); });
      if (grip !== false) {
        const g = document.createElement('span'); g.className = 'esb-grip'; g.draggable = true; g.title = 'Drag to move'; g.textContent = '⋮⋮'; el.prepend(g);
        g.addEventListener('dragstart', (e) => { B.drag = { ref }; e.dataTransfer.setData('text/plain', 'esb'); e.dataTransfer.effectAllowed = 'move'; try { e.dataTransfer.setDragImage(el, 10, 10); } catch (_) {} });
        g.addEventListener('dragend', clearDrop);
      }
      return el;
    };
    const fieldsEl = $q(formEl, '.es-fields');
    const kids = fieldsEl ? [...fieldsEl.children].filter((c) => c.classList.contains('es-field')) : [];
    const roles = B.def.signer_roles || [];
    const stepTag = (x, el) => {
      if (roles.length < 2 || !x.role || x.role === roles[0].key) return;
      const i = roles.findIndex((r) => r.key === x.role); if (i < 1) return;
      const t = document.createElement('span'); t.className = 'esb-steptag'; t.textContent = `Step ${i + 1}: ${roles[i].label || ''}`; (el.querySelector('.es-label') || el).append(t);
    };
    B.def.fields.forEach((f, i) => { if (kids[i]) stepTag(f, kids[i]); });
    B.def.fields.forEach((f, i) => { if (kids[i]) { const el = mark(kids[i], { kind: 'field', item: f }); dropTarget(el, (d) => d.add || (d.ref && d.ref.kind === 'field'), (d, after) => dropOn('field', f, d, after)); } });
    if (fieldsEl) dropTarget(fieldsEl, (d) => d.add || (d.ref && d.ref.kind === 'field'), (d) => dropOn('field', null, d, true), true);
    dropTarget(formEl, (d) => d.addSection || d.addTotal || (d.ref && (d.ref.kind === 'section' || d.ref.kind === 'total')), (d) => dropOn(d.ref ? d.ref.kind : d.addSection ? 'section' : 'total', null, d, true), true);
    formEl.querySelectorAll('section.es-section').forEach((el, si) => {
      const s = B.def.sections[si]; if (!s) return;
      const head = $q(el, '.es-h3');
      stepTag(s, head);
      const sref = { kind: 'section', item: s };
      el._ref = sref; el.classList.add('esb-item', 'esb-sec'); el.dataset.esb = 'section';
      el.addEventListener('click', (e) => { if (e.target.closest('th[data-col]')) return; e.stopPropagation(); select(sref, true); });
      const g = document.createElement('span'); g.className = 'esb-grip'; g.draggable = true; g.title = 'Drag to move the table'; g.textContent = '⋮⋮'; head.prepend(g);
      g.addEventListener('dragstart', (e) => { B.drag = { ref: sref }; e.dataTransfer.setData('text/plain', 'esb'); try { e.dataTransfer.setDragImage(el, 10, 10); } catch (_) {} });
      g.addEventListener('dragend', clearDrop);
      dropTarget(el, (d) => (d.ref && d.ref.kind === 'section') || d.addSection || (d.add && d.add !== 'signature'), (d, after) => (d.ref && d.ref.kind === 'section') || d.addSection ? dropOn('section', s, d, after) : dropOn('column', null, d, true, s), false, 'y');
      [...el.querySelectorAll('thead th')].slice(0, s.columns.length).forEach((th, ci) => {
        const c = s.columns[ci];
        mark(th, { kind: 'column', item: c, section: s }); th.dataset.col = '1';
        dropTarget(th, (d) => (d.add && d.add !== 'signature') || (d.ref && d.ref.kind === 'column' && d.ref.section === s), (d, after) => dropOn('column', c, d, after, s), false, 'x');
      });
    });
    formEl.querySelectorAll('.es-totals .es-total').forEach((el, ti) => {
      const t = B.def.totals[ti]; if (!t) return;
      mark(el, { kind: 'total', item: t });
      dropTarget(el, (d) => d.addTotal || (d.ref && d.ref.kind === 'total'), (d, after) => dropOn('total', t, d, after), false, 'y');
    });
    box.querySelectorAll('[data-esb="form"],[data-esb="signer"]').forEach((el) => { const ref = { kind: el.dataset.esb === 'form' ? 'form' : 'form', focus: el.dataset.esb }; el.addEventListener('click', () => select({ kind: 'form' }, true, ref.focus)); });
    // An empty form still needs somewhere to drop.
    if (!B.def.fields.length && !B.def.sections.length) formEl.insertAdjacentHTML('afterbegin', '<p class="es-muted esb-empty">This form is empty. Click a field type on the left, or drag one here.</p>');
    markSel();
  }

  function markSel() {
    const box = $q(B.root, '#esb-canvas'); if (!box) return;
    box.querySelectorAll('.esb-item').forEach((el) => {
      const r = el._ref; const s = B.sel;
      const on = r ? (s.item === r.item && s.kind === r.kind) : (el.dataset.esb === 'form' && s.kind === 'form');
      el.classList.toggle('esb-selected', !!on);
    });
  }
  function select(ref, scroll, focus) {
    B.sel = ref; markSel(); drawProps(focus); drawPalette();
  }

  // Drag and drop ---------------------------------------------------------
  function clearDrop() { B.drag = null; document.querySelectorAll('.esb-drop-before,.esb-drop-after,.esb-drop-in').forEach((e) => e.classList.remove('esb-drop-before', 'esb-drop-after', 'esb-drop-in')); }
  function dropTarget(el, accept, onDrop, container, axis) {
    const side = (e) => {
      const r = el.getBoundingClientRect();
      const useX = axis ? axis === 'x' : (r.width < (el.parentElement ? el.parentElement.getBoundingClientRect().width : r.width) * 0.7);
      return useX ? e.clientX > r.left + r.width / 2 : e.clientY > r.top + r.height / 2;
    };
    el.addEventListener('dragover', (e) => {
      if (!B.drag || !accept(B.drag)) return;
      e.preventDefault(); e.stopPropagation(); e.dataTransfer.dropEffect = B.drag.ref ? 'move' : 'copy';
      document.querySelectorAll('.esb-drop-before,.esb-drop-after,.esb-drop-in').forEach((x) => x.classList.remove('esb-drop-before', 'esb-drop-after', 'esb-drop-in'));
      if (container) el.classList.add('esb-drop-in'); else el.classList.add(side(e) ? 'esb-drop-after' : 'esb-drop-before');
    });
    el.addEventListener('drop', (e) => {
      if (!B.drag || !accept(B.drag)) return;
      e.preventDefault(); e.stopPropagation();
      const d = B.drag, after = container ? true : side(e);
      clearDrop(); onDrop(d, after);
    });
  }
  function dropOn(kind, near, d, after, section) {
    if (d.ref) {
      const ref = d.ref;
      if (ref.item === near) return;
      const l = listOf(ref); l.splice(l.indexOf(ref.item), 1);
      insertAt(l, ref.item, near, after);
      B.sel = ref; changed(true); return;
    }
    if (d.add) {
      if (kind === 'column') {
        const sec = section;
        const f = newField(d.add, sec.columns.map((c) => c.key), true);
        insertAt(sec.columns, f, near, after); B.sel = { kind: 'column', item: f, section: sec };
      } else {
        if (d.add === 'signature' && B.def.fields.some((f) => f.type === 'signature')) { B.ctx.toast('A form has one signature field', 'bad'); return; }
        const f = newField(d.add, allKeys(B.def), false); insertAt(B.def.fields, f, near, after); B.sel = { kind: 'field', item: f };
      }
      changed(true); drawPalette(); focusLabel(); return;
    }
    if (d.addSection) { addSection(near, after); return; }
    if (d.addTotal) addTotal(near, after);
  }

  // ── Properties (right) ──────────────────────────────────────────────────
  const row = (label, inner, help) => `<label class="es-field esb-pf"><span class="es-label">${label}</span>${inner}${help ? `<small class="es-help">${help}</small>` : ''}</label>`;
  function drawProps(focus) {
    const box = $q(B.root, '#esb-props'); if (!box) return;
    const s = B.sel;
    if (s.kind === 'form') formProps(box, focus);
    else if (s.kind === 'section') sectionProps(box);
    else itemProps(box);
    refreshFormulas();
  }

  function whereOf(sel) {
    if (sel.kind === 'column') return { kind: 'column', item: sel.item, section: sel.section };
    return { kind: sel.kind, item: sel.item };
  }
  function actionsRow(sel, what) {
    const l = listOf(sel), i = l.indexOf(sel.item);
    const horiz = sel.kind === 'column';
    return `<div class="esb-pactions"><button type="button" class="es-btn es-btn-ghost" data-act="up"${i <= 0 ? ' disabled' : ''}>${horiz ? '← Move left' : '↑ Move up'}</button><button type="button" class="es-btn es-btn-ghost" data-act="down"${i >= l.length - 1 ? ' disabled' : ''}>${horiz ? 'Move right →' : '↓ Move down'}</button><button type="button" class="es-btn es-btn-ghost es-danger" data-act="del">Remove ${what}</button></div>`;
  }
  function bindActions(box, sel) {
    box.querySelectorAll('[data-act]').forEach((b) => b.addEventListener('click', () => {
      if (b.dataset.act === 'del') removeItem(sel); else moveItem(sel, b.dataset.act === 'up' ? -1 : 1);
    }));
  }

  function itemProps(box) {
    const sel = B.sel, f = sel.item;
    const inTable = sel.kind === 'column', isTotal = sel.kind === 'total';
    const types = TYPES.filter(([t]) => !(inTable && t === 'signature') && !(isTotal && t !== 'calc'));
    const names = f.type === 'calc' ? namesFor(B.def, whereOf(sel)) : [];
    const what = isTotal ? 'total' : inTable ? 'column' : f.type === 'signature' ? 'signature' : 'field';
    box.innerHTML = `
      <div class="esb-ptitle"><span class="esb-glyph">${esc(GLYPH[f.type] || '?')}</span><div><b>${esc(typeLabel(f.type))}${isTotal ? ' total' : inTable ? ' column' : ''}</b><div class="es-small es-muted">${inTable ? `In the table “${esc(sel.section.label)}”` : isTotal ? 'Shown under the form' : 'On the form'}</div></div></div>
      ${row('Label', `<input class="es-input" data-p="label" value="${esc(f.label)}" maxlength="120">`)}
      ${isTotal ? '' : row('Type', `<select class="es-input" data-p="type">${types.map(([t, l]) => `<option value="${t}"${t === f.type ? ' selected' : ''}>${esc(l)}</option>`).join('')}</select>`)}
      ${f.type === 'select' ? row('Choices', `<textarea class="es-input" rows="4" data-p="options" placeholder="One choice per line">${esc(((f.config && f.config.options) || []).join('\n'))}</textarea>`, 'One choice per line.') : ''}
      ${f.type === 'calc' ? `<div class="esb-formula"><span class="es-label">Formula</span>
        <input class="es-input es-mono" data-p="expr" value="${esc(f.expr || '')}" spellcheck="false" autocomplete="off" aria-label="Formula">
        <div class="esb-pick"><select class="es-input" data-insert-field><option value="">Insert a field…</option>${names.map((n) => `<option value="${esc(n.name)}">${esc(n.label)}</option>`).join('')}</select>
        <select class="es-input" data-insert-fn><option value="">Insert a function…</option>${(B.functions || X.FUNCTIONS).map((fn) => `<option value="${fn}(">${fn}()</option>`).join('')}</select></div>
        <div class="esb-result" data-result></div>
        <small class="es-help">Use field names with + − × ÷, e.g. <span class="es-mono">hours * rate</span>. Pick from the list so you don’t have to remember names.</small></div>` : ''}
      ${NUMERIC.includes(f.type) ? row('Show as', `<select class="es-input" data-p="format">${FORMATS.map(([v, l]) => `<option value="${v}"${(f.format || '') === v ? ' selected' : ''}>${esc(l)}</option>`).join('')}</select>`) : ''}
      ${f.type !== 'calc' && f.type !== 'signature' ? `<label class="esb-check"><input type="checkbox" data-p="required"${f.required ? ' checked' : ''}> Must be filled in</label>` : ''}
      ${!inTable && !isTotal && f.type !== 'calc' && f.type !== 'signature' && B.def.signer_roles.length > 1 ? roleSelect(f.role, 'data-p="role"') : ''}
      ${f.type !== 'signature' && !isTotal ? row('Help text', `<input class="es-input" data-p="help" value="${esc(f.help || '')}" maxlength="200" placeholder="Shown under the field">`) : ''}
      ${inTable ? row('Column width', `<select class="es-input" data-p="width">${[[1, 'Normal'], [2, 'Wide'], [3, 'Extra wide'], [0.5, 'Narrow']].map(([v, l]) => `<option value="${v}"${Number(f.width || 1) === v ? ' selected' : ''}>${l}</option>`).join('')}</select>`) : ''}
      <details class="es-fold esb-adv"><summary>Advanced</summary>
        ${row('Key', `<input class="es-input es-mono" data-p="key" value="${esc(f.key)}" maxlength="40">`, 'The name formulas and interactive layouts use for this. It is made from the label until you edit it; change it only if you must, since layouts and formulas that use the old key stop working.')}</details>
      ${actionsRow(sel, what)}`;
    bindActions(box, sel);
    box.querySelectorAll('[data-p]').forEach((el) => {
      const ev = el.tagName === 'SELECT' || el.type === 'checkbox' ? 'change' : 'input';
      el.addEventListener(ev, () => {
        const prop = el.dataset.p;
        if (prop === 'required') f.required = el.checked;
        else if (prop === 'role') { if (el.value && el.value !== B.def.signer_roles[0].key) f.role = el.value; else delete f.role; changed(true); return; }
        else if (prop === 'options') { f.config = f.config || {}; f.config.options = el.value.split('\n').map((x) => x.trim()).filter(Boolean); }
        else if (prop === 'width') f.width = Number(el.value) || 1;
        else if (prop === 'key') { f.key = el.value.trim(); B.touchedKeys.add(f); }
        else if (prop === 'type') {
          const prev = f.type; f.type = el.value;
          if (f.type === 'calc') { f.expr = f.expr || '0'; f.required = false; if (!f.format) f.format = 'number'; }
          if (f.type === 'select' && !((f.config || {}).options || []).length) f.config = Object.assign({}, f.config, { options: ['Option 1', 'Option 2'] });
          if (prev === 'calc') delete f.expr;
          changed(true); return;
        } else {
          f[prop] = el.value;
          if (prop === 'label' && !B.touchedKeys.has(f)) {
            const taken = (sel.kind === 'column' ? sel.section.columns : allKeys(B.def)).map((x) => x.key || x).filter((k) => k !== f.key);
            f.key = keyFrom(el.value, taken);
            const k = box.querySelector('[data-p="key"]'); if (k) k.value = f.key;
          }
        }
        changed(false);
      });
    });
    box.querySelectorAll('[data-p="label"]').forEach((el) => el.addEventListener('change', () => { drawPalette(); }));
    wireInsert(box, f);
  }

  function wireInsert(box, f) {
    const input = box.querySelector('[data-p="expr"]'); if (!input) return;
    const put = (sel) => sel.addEventListener('change', () => {
      const v = sel.value; sel.value = ''; if (!v) return;
      const at = input.selectionStart == null ? input.value.length : input.selectionStart;
      const end = input.selectionEnd == null ? at : input.selectionEnd;
      const before = input.value.slice(0, at), after = input.value.slice(end);
      const pad = before && !/[\s(,]$/.test(before) ? ' ' : '';
      input.value = before + pad + v + (v.endsWith('(') ? ')' : '') + after;
      const caret = (before + pad + v).length;
      input.focus(); input.setSelectionRange(caret, caret);
      f.expr = input.value; changed(false);
    });
    box.querySelectorAll('[data-insert-field],[data-insert-fn]').forEach(put);
  }

  /** "Filled in by" for forms with several signature steps. */
  function roleSelect(current, attr) {
    const roles = B.def.signer_roles, first = roles[0].key;
    return row('Filled in by', `<select class="es-input" ${attr}>${roles.map((r, i) => `<option value="${esc(r.key)}"${(current || first) === r.key ? ' selected' : ''}>${i + 1}. ${esc(r.label || r.key)}${i === 0 ? ' (the person who starts the form)' : ''}</option>`).join('')}</select>`, 'Only that person can enter or change it.');
  }

  function sectionProps(box) {
    const sel = B.sel, s = sel.item;
    box.innerHTML = `
      <div class="esb-ptitle"><span class="esb-glyph">▦</span><div><b>Table</b><div class="es-small es-muted">Rows people add, like time entries or order lines</div></div></div>
      ${row('Table name', `<input class="es-input" data-sp="label" value="${esc(s.label)}" maxlength="120">`)}
      ${B.def.signer_roles.length > 1 ? roleSelect(s.role, 'data-sprole') : ''}
      <div class="esb-pair">${row('Fewest rows', `<input class="es-input" type="number" min="0" max="200" data-sp="min_rows" value="${esc(s.min_rows || 0)}">`)}${row('Most rows', `<input class="es-input" type="number" min="1" max="200" data-sp="max_rows" value="${esc(s.max_rows || 20)}">`)}</div>
      <div class="esb-subhead">Columns</div>
      <ul class="esb-collist">${s.columns.map((c, i) => `<li><button type="button" class="esb-colbtn" data-col="${i}"><span class="esb-glyph">${esc(GLYPH[c.type] || '?')}</span>${esc(c.label)}</button></li>`).join('')}</ul>
      <p class="es-small es-muted">Select a column on the form to edit it, or pick a field type on the left to add one.</p>
      ${groupTotalsHtml(s)}
      ${checksHtml(s.checks || [], 'sc', 'Row checks', 'Every row must pass, e.g. time_out > time_in.')}
      <details class="es-fold esb-adv"><summary>Advanced</summary>${row('Key', `<input class="es-input es-mono" data-sp="key" value="${esc(s.key)}" maxlength="40">`, 'Used by formulas such as SUM(key.column) and by layouts.')}</details>
      ${actionsRow(sel, 'table')}`;
    bindActions(box, sel);
    box.querySelectorAll('[data-col]').forEach((b) => b.addEventListener('click', () => select({ kind: 'column', item: s.columns[+b.dataset.col], section: s })));
    const spr = box.querySelector('[data-sprole]');
    if (spr) spr.addEventListener('change', () => { if (spr.value && spr.value !== B.def.signer_roles[0].key) s.role = spr.value; else delete s.role; changed(true); });
    box.querySelectorAll('[data-sp]').forEach((el) => el.addEventListener(el.type === 'number' ? 'change' : 'input', () => {
      const prop = el.dataset.sp;
      if (prop === 'min_rows' || prop === 'max_rows') s[prop] = Math.max(0, parseInt(el.value, 10) || 0);
      else if (prop === 'key') { s.key = el.value.trim(); B.touchedKeys.add(s); }
      else { s.label = el.value; if (!B.touchedKeys.has(s)) { s.key = keyFrom(el.value, B.def.sections.concat(B.def.fields, B.def.totals).filter((x) => x !== s).map((x) => x.key)); const k = box.querySelector('[data-sp="key"]'); if (k) k.value = s.key; } }
      changed(false);
    }));
    wireGroupTotals(box, s); wireChecks(box, () => (s.checks = s.checks || []));
  }

  function groupTotalsHtml(s) {
    const cols = s.columns;
    return `<div class="esb-subhead">Subtotals by group</div><p class="es-small es-muted" style="margin-top:0">For example, hours per job.</p>
      ${(s.group_totals || []).map((g, gi) => `<div class="esb-gt" data-gt="${gi}">
        <input class="es-input" data-gprop="label" value="${esc(g.label)}" placeholder="Label">
        <div class="esb-pair"><label class="es-small">Add up <select class="es-input" data-gprop="sum">${cols.map((c) => `<option value="${esc(c.key)}"${c.key === g.sum ? ' selected' : ''}>${esc(c.label)}</option>`).join('')}</select></label>
        <label class="es-small">for each <select class="es-input" data-gprop="group_by">${cols.map((c) => `<option value="${esc(c.key)}"${c.key === g.group_by ? ' selected' : ''}>${esc(c.label)}</option>`).join('')}</select></label></div>
        <button type="button" class="es-btn es-btn-ghost es-danger" data-gdel="${gi}">Remove</button></div>`).join('')}
      <button type="button" class="es-btn es-btn-ghost" data-add-gt${cols.length ? '' : ' disabled'}>+ Add a subtotal</button>`;
  }
  function wireGroupTotals(box, s) {
    const a = box.querySelector('[data-add-gt]');
    if (a) a.addEventListener('click', () => {
      s.group_totals = s.group_totals || [];
      const sum = s.columns.find((c) => NUMERIC.includes(c.type)) || s.columns[0];
      const by = s.columns.find((c) => c !== sum && ['text', 'select'].includes(c.type)) || s.columns[0];
      s.group_totals.push({ key: keyFrom(`${sum.key}_by_${by.key}`, allKeys(B.def).concat(s.group_totals.map((g) => g.key))), label: `${sum.label} by ${by.label}`, sum: sum.key, group_by: by.key, format: sum.format });
      changed(true);
    });
    box.querySelectorAll('[data-gt]').forEach((r) => {
      const g = s.group_totals[+r.dataset.gt];
      r.querySelectorAll('[data-gprop]').forEach((el) => el.addEventListener(el.tagName === 'SELECT' ? 'change' : 'input', () => { g[el.dataset.gprop] = el.value; changed(false); }));
    });
    box.querySelectorAll('[data-gdel]').forEach((b) => b.addEventListener('click', () => { s.group_totals.splice(+b.dataset.gdel, 1); changed(true); }));
  }

  function checksHtml(list, scope, title, help) {
    return `<div class="esb-subhead">${esc(title)}</div>${help ? `<p class="es-small es-muted" style="margin-top:0">${esc(help)}</p>` : ''}
      ${list.map((c, i) => `<div class="esb-chk" data-chk="${i}"><input class="es-input es-mono" data-cprop="expr" value="${esc(c.expr)}" placeholder="e.g. total_hours <= 60" spellcheck="false"><input class="es-input" data-cprop="message" value="${esc(c.message)}" placeholder="Message when it fails"><div class="es-err es-small" data-chk-err="${i}"></div><button type="button" class="es-btn es-btn-ghost es-danger" data-cdel="${i}">Remove</button></div>`).join('')}
      <button type="button" class="es-btn es-btn-ghost" data-add-chk>+ Add a check</button>`;
  }
  function wireChecks(box, get) {
    const a = box.querySelector('[data-add-chk]'); if (a) a.addEventListener('click', () => { get().push({ expr: '', message: '' }); changed(true); });
    box.querySelectorAll('[data-chk]').forEach((r) => { const c = get()[+r.dataset.chk]; r.querySelectorAll('[data-cprop]').forEach((el) => el.addEventListener('input', () => { c[el.dataset.cprop] = el.value; changed(false); })); });
    box.querySelectorAll('[data-cdel]').forEach((b) => b.addEventListener('click', () => { get().splice(+b.dataset.cdel, 1); changed(true); }));
  }

  // Form settings: name, description, who signs, consent, list columns, checks
  const DEFAULT_CONSENT = CONSENT;
  function formProps(box, focus) {
    const d = B.def, role = d.signer_roles[0];
    const groups = [...new Set(B.signers.flatMap((s) => s.groups || []).concat(role.groups || []))].sort((a, b) => a.localeCompare(b));
    const chip = (kind, v, label) => `<span class="es-chip esb-who-${kind}">${esc(label)}<button type="button" class="es-chip-x" data-rmwho="${kind}:${esc(v)}" aria-label="Remove ${esc(label)}">×</button></span>`;
    const pname = (c) => { const s = B.signers.find((x) => x.code.toLowerCase() === String(c).toLowerCase()); return s ? `${s.name} (${s.code})` : c; };
    const isDefaultConsent = (d.consent_text || '').trim() === DEFAULT_CONSENT;
    box.innerHTML = `
      <div class="esb-ptitle"><span class="esb-glyph">⚙</span><div><b>Form settings</b><div class="es-small es-muted">Select a field on the form to edit it</div></div></div>
      ${row('Description', `<textarea class="es-input" rows="2" data-d="description" maxlength="500" placeholder="Shown above the form">${esc(d.description || '')}</textarea>`)}
      <div class="esb-subhead" id="esb-who">Who signs</div>
      <div class="esb-chipline">${[...(role.groups || []).map((g) => chip('g', g, `${g} group`)), ...(role.people || []).map((c) => chip('p', c, pname(c)))].join('') || '<span class="es-small es-muted">Anyone with an employee code and PIN</span>'}</div>
      <select class="es-input" id="esb-addwho"><option value="">Limit to a group or person…</option>
        ${groups.length ? `<optgroup label="Groups">${groups.filter((g) => !(role.groups || []).includes(g)).map((g) => `<option value="g:${esc(g)}">${esc(g)} group</option>`).join('')}</optgroup>` : ''}
        ${B.signers.length ? `<optgroup label="People">${B.signers.filter((s) => !(role.people || []).some((c) => c.toLowerCase() === s.code.toLowerCase())).map((s) => `<option value="p:${esc(s.code)}">${esc(s.name)} (${esc(s.code)})</option>`).join('')}</optgroup>` : ''}</select>
      ${row('Signature label', `<input class="es-input" data-r="label" value="${esc(role.label || '')}" maxlength="80">`, 'Printed above the signature, e.g. “Employee signature”.')}
      <div class="esb-subhead" id="esb-steps">Then signed by</div>
      ${d.signer_roles.slice(1).map((r, i) => `<div class="esb-step" data-step="${i + 1}">
        <div class="es-row"><b class="esb-stepn">${i + 2}.</b><input class="es-input" data-sr="label" value="${esc(r.label || '')}" maxlength="80" placeholder="e.g. Supervisor approval" aria-label="Step name"><button type="button" class="es-btn es-btn-ghost es-danger" data-srdel aria-label="Remove step">×</button></div>
        <div class="esb-chipline">${[...(r.groups || []).map((g) => `<span class="es-chip">${esc(g)} group<button type="button" class="es-chip-x" data-srrm="g:${esc(g)}">×</button></span>`), ...(r.people || []).map((c) => `<span class="es-chip">${esc(pname(c))}<button type="button" class="es-chip-x" data-srrm="p:${esc(c)}">×</button></span>`)].join('') || '<span class="es-small es-muted">Anyone on staff, except whoever signed before</span>'}</div>
        <select class="es-input" data-sradd><option value="">Limit to a group or person…</option>${groups.length ? `<optgroup label="Groups">${groups.map((g) => `<option value="g:${esc(g)}">${esc(g)} group</option>`).join('')}</optgroup>` : ''}${B.signers.length ? `<optgroup label="People">${B.signers.map((x) => `<option value="p:${esc(x.code)}">${esc(x.name)} (${esc(x.code)})</option>`).join('')}</optgroup>` : ''}</select>
        <input class="es-input" data-sr="email" value="${esc(r.email || '')}" maxlength="254" placeholder="Or a fixed email, e.g. purchasing@company.com" aria-label="Email for this step">
      </div>`).join('')}
      ${d.signer_roles.length < 4 ? '<button type="button" class="es-btn es-btn-ghost" id="esb-addstep">+ Add a signature step</button>' : ''}
      <p class="es-small es-muted">Each step signs in order and fills only its own fields (choose “Filled in by” on a field). The next person gets an email with a single-use link, or signs on the staff portal.</p>
      <details class="es-fold"${isDefaultConsent ? '' : ' open'}><summary>Consent wording${isDefaultConsent ? ' (standard)' : ' (edited)'}</summary>
        <textarea class="es-input" rows="5" data-d="consent_text" maxlength="2000">${esc(d.consent_text || '')}</textarea>
        <button type="button" class="es-btn es-btn-ghost" id="esb-consent-reset"${isDefaultConsent ? ' disabled' : ''}>Use the standard wording</button></details>
      <details class="es-fold"><summary>Checks before signing${(d.checks || []).length ? ` (${d.checks.length})` : ''}</summary>${checksHtml(d.checks || [], 'fc', 'Form checks', 'These must be true before the form can be signed.')}</details>
      <details class="es-fold esb-adv"><summary>Advanced</summary>
        ${row('Form type', `<input class="es-input es-mono" data-d="kind" value="${esc(d.kind)}" maxlength="40">`, '“timesheet” lists it under Timesheets in the Inbox; any other type gets its own filter.')}
        ${row('Period field', `<select class="es-input" data-sum="period"><option value="">None</option>${d.fields.filter((f) => ['date', 'text'].includes(f.type)).map((f) => `<option value="${esc(f.key)}"${d.summary.period === f.key ? ' selected' : ''}>${esc(f.label)}</option>`).join('')}</select>`, 'Shown in the Inbox. Interactive layouts fill it with the week, day or month.')}
        ${row('Amount field', `<select class="es-input" data-sum="amount"><option value="">None</option>${[...d.fields, ...d.totals].filter((f) => NUMERIC.includes(f.type)).map((f) => `<option value="${esc(f.key)}"${d.summary.amount === f.key ? ' selected' : ''}>${esc(f.label)}</option>`).join('')}</select>`, 'The total shown for this form in the Inbox.')}</details>`;
    box.querySelectorAll('[data-d]').forEach((el) => el.addEventListener('input', () => { d[el.dataset.d] = el.value; changed(false); }));
    box.querySelectorAll('[data-d="kind"]').forEach((el) => el.addEventListener('change', () => refreshProblems()));
    box.querySelectorAll('[data-r]').forEach((el) => el.addEventListener('input', () => { role.label = el.value; changed(false); }));
    box.querySelectorAll('[data-step]').forEach((st) => {
      const r = d.signer_roles[+st.dataset.step];
      st.querySelectorAll('[data-sr]').forEach((el) => el.addEventListener('input', () => { r[el.dataset.sr] = el.value.trim() ? el.value : ''; changed(false); }));
      st.querySelectorAll('[data-sr]').forEach((el) => el.addEventListener('change', () => changed(true)));
      st.querySelector('[data-srdel]').addEventListener('click', () => {
        d.signer_roles.splice(+st.dataset.step, 1);
        for (const f of d.fields) if (f.role === r.key) delete f.role;
        for (const x of d.sections) if (x.role === r.key) delete x.role;
        changed(true); drawProps();
      });
      st.querySelector('[data-sradd]').addEventListener('change', (e) => {
        const [k, ...v] = e.target.value.split(':'); const val = v.join(':'); if (!val) return;
        if (k === 'g') r.groups = [...new Set((r.groups || []).concat(val))]; else r.people = [...new Set((r.people || []).concat(val))];
        changed(true); drawProps();
      });
      st.querySelectorAll('[data-srrm]').forEach((b) => b.addEventListener('click', () => {
        const [k, ...v] = b.dataset.srrm.split(':'); const val = v.join(':');
        if (k === 'g') r.groups = (r.groups || []).filter((x) => x !== val); else r.people = (r.people || []).filter((x) => x !== val);
        changed(true); drawProps();
      }));
    });
    const addStep = box.querySelector('#esb-addstep');
    if (addStep) addStep.addEventListener('click', () => {
      const used = d.signer_roles.map((r) => r.key); let n = d.signer_roles.length + 1; while (used.includes('step' + n)) n++;
      d.signer_roles.push({ key: 'step' + n, label: d.signer_roles.length === 1 ? 'Supervisor approval' : 'Next signature' });
      d.fields = d.fields.filter((f) => f.type !== 'signature');
      changed(true); drawProps();
    });
    box.querySelectorAll('[data-sum]').forEach((el) => el.addEventListener('change', () => { d.summary[el.dataset.sum] = el.value || undefined; changed(false); }));
    $q(box, '#esb-consent-reset').addEventListener('click', () => { d.consent_text = DEFAULT_CONSENT; changed(true); drawProps(); });
    $q(box, '#esb-addwho').addEventListener('change', (e) => {
      const [k, ...v] = e.target.value.split(':'); const val = v.join(':'); if (!val) return;
      if (k === 'g') role.groups = (role.groups || []).concat(val); else role.people = (role.people || []).concat(val);
      changed(true);
    });
    box.querySelectorAll('[data-rmwho]').forEach((b) => b.addEventListener('click', () => {
      const [k, ...v] = b.dataset.rmwho.split(':'); const val = v.join(':');
      if (k === 'g') role.groups = (role.groups || []).filter((x) => x !== val); else role.people = (role.people || []).filter((x) => x !== val);
      changed(true);
    }));
    wireChecks(box, () => d.checks);
    if (focus === 'signer') { const w = $q(box, '#esb-who'); if (w) w.scrollIntoView({ block: 'start' }); }
  }

  /* Formula status: syntax and reference errors, else the live value from the form on the canvas. */
  function refreshFormulas() {
    const d = B.def, sel = B.sel;
    const pb = B.root && B.root.querySelector('#esb-props'); if (!pb) return;
    const out = pb.querySelector('[data-result]');
    if (out && sel.item && sel.item.type === 'calc') {
      const f = sel.item;
      const r = checkFormula(d, f.expr, whereOf(sel));
      if (r.error) { out.className = 'esb-result esb-result-bad'; out.textContent = r.error; }
      else {
        let computed = null;
        try { computed = X.computeAll(d, B.preview ? B.preview.getValues() : { fields: {}, sections: {} }); } catch (_) {}
        let v;
        if (computed) { if (sel.kind === 'column') { const rows = computed.sections[sel.section.key] || []; v = rows.length ? rows[0][f.key] : undefined; } else v = computed.fields[f.key]; }
        const err = computed && computed.errors.find((e) => e.key === f.key || (sel.section && e.key.startsWith(sel.section.key + '.') && e.key.endsWith('.' + f.key)));
        out.className = 'esb-result' + (err ? ' esb-result-bad' : ' esb-result-ok');
        out.textContent = err ? err.message : `Result now: ${v === undefined || v === null ? '(empty)' : X.display(v, f.format)}${sel.kind === 'column' ? ' (first row)' : ''}`;
      }
    }
    pb.querySelectorAll('[data-chk-err]').forEach((el) => {
      const scope = sel.kind === 'section' ? (sel.item.checks || []) : d.checks; const c = scope[+el.dataset.chkErr]; if (!c) return;
      if (!c.expr.trim()) { el.textContent = 'Enter a condition'; return; }
      try { X.parse(c.expr); el.textContent = c.message.trim() ? '' : 'Add a message'; } catch (e) { el.textContent = e.message; }
    });
  }

  // ── Save, Publish, discard ──────────────────────────────────────────────
  async function save(p, publish) {
    const probs = problems(B.def);
    if (publish && probs.length) { refreshProblems(); B.ctx.toast(probs[0], 'bad'); return; }
    const def = tidy(B.def);
    try {
      let t;
      if (publish) {
        if (B.tpl && !unpublished(B.tpl) && !confirm(`Publish this as version ${B.tpl.version + 1}? Devices and layouts start using it right away. Signed documents keep the version they were signed with.`)) return;
        if (B.tpl) t = await B.ctx.api('PUT', `/api/esign/templates/${encodeURIComponent(B.tpl.id)}`, { definition: def });
        else t = await B.ctx.api('POST', '/api/esign/templates', { definition: def });
        B.ctx.toast(B.tpl && t.version === B.tpl.version && !unpublished(B.tpl) ? 'Nothing had changed' : `Published “${t.name}” · version ${t.version}`);
      } else {
        if (B.tpl) t = await B.ctx.api('PUT', `/api/esign/templates/${encodeURIComponent(B.tpl.id)}/draft`, { definition: def });
        else {
          if (probs.length) { refreshProblems(); B.ctx.toast(`A new form needs these fixed before it can be saved: ${probs[0]}`, 'bad'); return; }
          t = await B.ctx.api('POST', '/api/esign/templates', { definition: def, unpublished: true });
        }
        B.ctx.toast('Saved. Publish when you want people to use it.');
      }
      B.tpl = t; B.dirty = false; updateState();
      const keep = B.sel; // keep the same selection and values
      B.touchedKeys = new WeakSet();
      const mark = (f) => B.touchedKeys.add(f); B.def.fields.forEach(mark); B.def.totals.forEach(mark); B.def.sections.forEach((s) => { mark(s); s.columns.forEach(mark); });
      B.sel = keep;
      const menu = $q(p, '#esb-menu');
      if (menu) { /* rebuild so the version-history entry appears after the first publish */ const keepDef = B.def, keepSel = B.sel, keepPrev = B.preview; await edit(p, t); B.def = keepDef; B.sel = keepSel; B.preview = keepPrev; B.dirty = false; drawCanvas(); drawProps(); updateState(); }
    } catch (e) {
      B.ctx.toast(e.message, 'bad');
      const pb = $q(p, '#esb-problems'); if (pb) pb.innerHTML = `<div class="esb-problems"><ul><li>${esc(e.message)}</li></ul></div>`;
    }
  }

  async function discardDraft(p) {
    const t = B.tpl; if (!t) return;
    const gone = unpublished(t);
    if (!confirm(gone ? `Delete “${t.name}”? It was never published.` : 'Throw away your unpublished changes and go back to the published version?')) return;
    try {
      const r = await B.ctx.api('DELETE', `/api/esign/templates/${encodeURIComponent(t.id)}/draft`);
      B.ctx.toast(r.form_deleted ? 'Deleted' : 'Changes discarded'); B.dirty = false;
      if (r.form_deleted) list(p); else edit(p, await B.ctx.api('GET', `/api/esign/templates/${encodeURIComponent(t.id)}`));
    } catch (e) { B.ctx.toast(e.message, 'bad'); }
  }

  // ── Drawers: PDF preview, version history ───────────────────────────────
  function drawer(title, build) {
    const old = document.getElementById('esb-drawer'); if (old) old.remove();
    const wrap = document.createElement('div');
    wrap.id = 'esb-drawer'; wrap.className = 'es-admin es-drawer-wrap';
    wrap.innerHTML = `<div class="es-drawer-bg" data-x></div><aside class="es-drawer es-drawer-wide" role="dialog" aria-label="${esc(title)}"><div class="es-drawer-body"><button type="button" class="es-x" data-x aria-label="Close">×</button><h3 class="es-h3">${esc(title)}</h3><div data-body></div></div></aside>`;
    document.body.appendChild(wrap);
    const close = () => { wrap.remove(); document.removeEventListener('keydown', key); };
    const key = (e) => { if (e.key === 'Escape') close(); };
    document.addEventListener('keydown', key);
    wrap.querySelectorAll('[data-x]').forEach((x) => x.addEventListener('click', close));
    build(wrap.querySelector('[data-body]'));
  }
  function pdfDrawer() {
    drawer('PDF preview', async (box) => {
      const probs = problems(B.def);
      if (probs.length) { box.innerHTML = `<p class="es-err">${esc(probs[0])}</p><p class="es-small es-muted">Fix this first to preview the PDF.</p>`; return; }
      box.innerHTML = '<p class="es-muted">Building the preview…</p>';
      try {
        const r = await B.ctx.api('POST', '/api/esign/templates/preview', { definition: tidy(B.def), values: B.preview ? B.preview.getValues() : {} });
        box.innerHTML = '<p class="es-small es-muted">Uses whatever you typed into the form on the canvas.</p><iframe class="esb-pdf" title="PDF preview"></iframe>';
        box.querySelector('iframe').src = r.url;
      } catch (e) { box.innerHTML = `<p class="es-err">${esc(e.message)}</p>`; }
    });
  }
  function versionsDrawer() {
    drawer('Version history', async (box) => {
      box.innerHTML = '<p class="es-muted">Loading…</p>';
      try {
        const v = await B.ctx.api('GET', `/api/esign/templates/${encodeURIComponent(B.tpl.id)}/versions`);
        box.innerHTML = `<table class="es-table es-list"><thead><tr><th>Version</th><th>Published</th><th>By</th><th class="es-r">Signed</th></tr></thead><tbody>${(v.versions || []).map((x) => `<tr><td>Version ${esc(x.version)}${x.version === B.tpl.version ? ' <span class="es-pill es-pill-ok">live</span>' : ''}</td><td>${esc(new Date(x.created_at).toLocaleString())}</td><td>${esc(x.created_by || '')}</td><td class="es-r">${esc(x.signed_revisions)}</td></tr>`).join('')}</tbody></table><p class="es-small es-muted">Signed documents always show the version they were signed with.</p>`;
      } catch (e) { box.innerHTML = `<p class="es-err">${esc(e.message)}</p>`; }
    });
  }

  function jsonBox(p) {
    const box = $q(p, '#esb-modal');
    box.innerHTML = `<div class="es-card"><h3 class="es-h3">Edit as JSON</h3><p class="es-small es-muted">For copying a form between servers or fine-tuning. Apply replaces what is in the builder; nothing is saved until you press Save.</p>
      <textarea class="es-input es-mono" rows="16" id="esb-json-text" spellcheck="false">${esc(JSON.stringify(tidy(B.def), null, 2))}</textarea>
      <p class="es-err" id="esb-json-err"></p><div class="es-row es-row-end"><button type="button" class="es-btn es-btn-ghost" id="esb-json-close">Close</button><button type="button" class="es-btn es-btn-primary" id="esb-json-apply">Apply</button></div></div>`;
    $q(box, '#esb-json-close').addEventListener('click', () => { box.innerHTML = ''; });
    $q(box, '#esb-json-apply').addEventListener('click', () => {
      try {
        const d = JSON.parse($q(box, '#esb-json-text').value);
        if (!d || typeof d !== 'object' || !Array.isArray(d.fields || [])) throw new Error('Not a form definition');
        B.def = Object.assign(blankDef(), d); B.def.summary = B.def.summary || {}; B.def.checks = B.def.checks || []; B.def.sections = B.def.sections || []; B.def.totals = B.def.totals || [];
        if (!B.def.signer_roles || !B.def.signer_roles.length) B.def.signer_roles = [{ key: 'signer', label: 'Signed by' }];
        B.sel = { kind: 'form' }; B.preview = null;
        $q(p, '#esb-name').value = B.def.name || '';
        box.innerHTML = ''; changed(true); drawPalette();
      } catch (e) { $q(box, '#esb-json-err').textContent = e.message; }
    });
  }

  window.EsignBuilder = {
    async mount(panel, ctx) { B.ctx = ctx; B.preview = null; await list(panel); },
    // Exposed for tests.
    _internals: { keyFrom, namesFor, checkFormula, problems, tidy, blankDef },
  };
})();
