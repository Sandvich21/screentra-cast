/* E-sign form builder (Forms tab of the E-Signatures page). Edits a template
 * definition visually: header fields, repeating tables with typed columns,
 * calculated fields with a checked formula editor, totals, checks, signer
 * role and groups. Shows a live fill preview and a PDF preview. Saving makes
 * a new template version on the server; documents already signed keep the
 * version they were signed with. */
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

  const B = { ctx: null, list: [], showArchived: false, tpl: null, def: null, preview: null, pdfTimer: null, dirty: false, touchedKeys: new WeakSet() };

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
    for (const g of (roles[0] && roles[0].groups) || []) if (!GROUP_RE.test(g)) out.push(`Signer group "${g}" may only use letters, digits, spaces, - and _.`);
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
    if (d.signer_roles && d.signer_roles[0] && !(d.signer_roles[0].groups || []).length) delete d.signer_roles[0].groups;
    for (const k of ['period', 'amount', 'amount_format']) if (d.summary && !d.summary[k]) delete d.summary[k];
    return d;
  }

  // ── List ────────────────────────────────────────────────────────────────
  async function list(p) {
    const t = await B.ctx.api('GET', '/api/esign/templates' + (B.showArchived ? '?archived=1' : ''));
    B.list = (t.templates || []).filter((x) => B.showArchived || !x.archived);
    B.functions = t.functions || X.FUNCTIONS;
    p.innerHTML = `
      <div class="es-toolbar">
        <p class="es-small es-muted" style="margin:0">Build the forms people fill in at a kiosk, here, or from an interactive layout. Saving a form makes a new version; signed documents keep the version they were signed with.</p>
        <div class="es-row" style="margin-top:0"><label class="es-small"><input type="checkbox" id="esb-arch"${B.showArchived ? ' checked' : ''}> Show archived</label><button type="button" class="es-btn es-btn-primary" id="esb-new">+ New form</button></div>
      </div>
      <div class="es-tablewrap"><table class="es-table es-list"><thead><tr><th>Form</th><th>Type</th><th>Version</th><th>Contents</th><th></th></tr></thead><tbody>
      ${B.list.map((x) => `<tr><td><b>${esc(x.name)}</b> ${x.builtin ? '<span class="es-badge">starting point</span>' : ''}${x.archived ? ' <span class="es-badge">archived</span>' : ''}<div class="es-muted es-small es-mono">${esc(x.slug)}</div></td><td>${esc(x.kind)}</td><td>v${esc(x.version)}</td>
        <td class="es-small">${esc(summaryOf(x.definition))}</td>
        <td class="esb-actions"><button type="button" class="es-btn es-btn-ghost" data-edit="${esc(x.id)}">Edit</button> <button type="button" class="es-btn es-btn-ghost" data-dup="${esc(x.id)}">Duplicate</button> <button type="button" class="es-btn es-btn-ghost" data-layout="${esc(x.id)}"${x.archived ? ' disabled' : ''}>Make a layout</button> <button type="button" class="es-btn es-btn-ghost" data-arch="${esc(x.id)}" data-to="${x.archived ? '0' : '1'}">${x.archived ? 'Restore' : 'Archive'}</button></td></tr>`).join('') || '<tr><td colspan="5" class="es-muted">No forms yet.</td></tr>'}
      </tbody></table></div>
      <div id="esb-layout-box"></div>`;
    p.querySelector('#esb-arch').addEventListener('change', (e) => { B.showArchived = e.target.checked; list(p); });
    p.querySelector('#esb-new').addEventListener('click', () => edit(p, null));
    p.querySelectorAll('[data-edit]').forEach((b) => b.addEventListener('click', () => edit(p, B.list.find((x) => x.id === b.dataset.edit))));
    p.querySelectorAll('[data-dup]').forEach((b) => b.addEventListener('click', async () => {
      const src = B.list.find((x) => x.id === b.dataset.dup);
      const name = prompt('Name for the copy:', `${src.name} (copy)`);
      if (name === null) return;
      try { const t2 = await B.ctx.api('POST', `/api/esign/templates/${encodeURIComponent(src.id)}/duplicate`, { name: name.trim() || undefined }); B.ctx.toast(`Created ${t2.name}`); edit(p, t2); }
      catch (e) { B.ctx.toast(e.message, 'bad'); }
    }));
    p.querySelectorAll('[data-arch]').forEach((b) => b.addEventListener('click', async () => {
      const t2 = B.list.find((x) => x.id === b.dataset.arch);
      const archive = b.dataset.to === '1';
      if (archive && !confirm(`Archive "${t2.name}"? Kiosks and layouts stop offering it. Signed documents and open drafts are kept.`)) return;
      try { await B.ctx.api('PUT', `/api/esign/templates/${encodeURIComponent(t2.id)}`, { definition: t2.definition, archived: archive }); B.ctx.toast(archive ? 'Archived' : 'Restored'); list(p); }
      catch (e) { B.ctx.toast(e.message, 'bad'); }
    }));
    p.querySelectorAll('[data-layout]').forEach((b) => b.addEventListener('click', () => layoutDialog(p.querySelector('#esb-layout-box'), B.list.find((x) => x.id === b.dataset.layout))));
  }

  function summaryOf(def) {
    const parts = (def.fields || []).filter((f) => f.type !== 'signature').map((f) => f.label);
    for (const s of def.sections || []) parts.push(`${s.label} (table, ${s.columns.length} columns)`);
    for (const t of def.totals || []) parts.push(`${t.label} (total)`);
    if ((def.fields || []).some((f) => f.type === 'signature')) parts.push('signature');
    const s = parts.join(', ');
    return s.length > 160 ? s.slice(0, 157) + '…' : s;
  }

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
        <label class="es-field"><span class="es-label">Who is submitting</span><select class="es-input" id="esl-id"><option value="pin">Employee code + PIN on the layout</option><option value="kiosk">The person signed in at the linked kiosk</option><option value="anonymous">Anyone (no sign-in)</option></select></label>
        <label class="es-field"><span class="es-label">Signature</span><select class="es-input" id="esl-sig"><option value="1">Signed later at a kiosk or here</option><option value="0">No signature required</option></select></label>
      </div>
      <p class="es-err" id="esl-err"></p>
      <div class="es-row es-row-end"><button type="button" class="es-btn es-btn-ghost" id="esl-cancel">Cancel</button><button type="button" class="es-btn es-btn-primary" id="esl-go">Create layout</button></div></div>`;
    const $ = (s) => box.querySelector(s);
    const sync = () => { const a = $('#esl-mode').value === 'append_row'; $('#esl-sec-wrap').hidden = !a; $('#esl-per-wrap').hidden = !a; if (a && $('#esl-id').value === 'anonymous') $('#esl-id').value = 'pin'; $('#esl-id').querySelector('[value="anonymous"]').disabled = a; };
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

  // ── Editor ──────────────────────────────────────────────────────────────
  async function edit(p, tpl) {
    B.tpl = tpl;
    B.def = tpl ? clone(tpl.definition) : blankDef();
    if (!B.def.signer_roles || !B.def.signer_roles.length) B.def.signer_roles = [{ key: 'signer', label: 'Signed by' }];
    B.def.summary = B.def.summary || {};
    B.def.checks = B.def.checks || [];
    B.dirty = false;
    // Saved keys are referenced by layouts and documents: do not auto-rename them.
    const mark = (f) => B.touchedKeys.add(f);
    if (tpl) { (B.def.fields || []).forEach(mark); (B.def.totals || []).forEach(mark); (B.def.sections || []).forEach((s) => { mark(s); s.columns.forEach(mark); }); }
    p.innerHTML = `
      <div class="es-toolbar esb-top">
        <div><h3 class="es-h3" style="margin:0">${tpl ? `Editing "${esc(tpl.name)}" <span class="es-muted">v${esc(tpl.version)}</span>` : 'New form'}</h3>
          <div class="es-small es-muted">${tpl ? 'Saving creates the next version. Signed documents keep their version; open drafts stay on the version they started with.' : 'Saving creates version 1.'}</div></div>
        <div class="es-row" style="margin-top:0"><button type="button" class="es-btn es-btn-ghost" id="esb-json">JSON…</button><button type="button" class="es-btn es-btn-ghost" id="esb-back">Back to forms</button><button type="button" class="es-btn es-btn-primary" id="esb-save">${tpl ? 'Save new version' : 'Create form'}</button></div>
      </div>
      <div class="es-err" id="esb-problems"></div>
      <div class="esb-split">
        <div class="esb-edit" id="esb-edit"></div>
        <div class="esb-side">
          <div class="esb-tabs"><button type="button" class="es-tabbtn es-tabbtn-on" data-pv="fill">Fill preview</button><button type="button" class="es-tabbtn" data-pv="pdf">PDF preview</button>${tpl ? '<button type="button" class="es-tabbtn" data-pv="versions">Versions</button>' : ''}</div>
          <div id="esb-pv-fill" class="esb-pv"></div>
          <div id="esb-pv-pdf" class="esb-pv" hidden><div class="es-row" style="margin-top:0"><button type="button" class="es-btn es-btn-ghost" id="esb-pdf-go">Refresh PDF</button><span class="es-small es-muted">Uses what you typed in the fill preview.</span></div><p class="es-err" id="esb-pdf-err"></p><iframe id="esb-pdf" class="esb-pdf" title="PDF preview"></iframe></div>
          <div id="esb-pv-versions" class="esb-pv" hidden></div>
        </div>
      </div>
      <div id="esb-json-box"></div>`;
    p.querySelector('#esb-back').addEventListener('click', () => { if (B.dirty && !confirm('Leave without saving?')) return; list(p); });
    p.querySelector('#esb-save').addEventListener('click', () => save(p));
    p.querySelector('#esb-json').addEventListener('click', () => jsonBox(p));
    p.querySelectorAll('[data-pv]').forEach((b) => b.addEventListener('click', () => {
      p.querySelectorAll('[data-pv]').forEach((x) => x.classList.toggle('es-tabbtn-on', x === b));
      for (const k of ['fill', 'pdf', 'versions']) { const el = p.querySelector('#esb-pv-' + k); if (el) el.hidden = k !== b.dataset.pv; }
      if (b.dataset.pv === 'pdf') pdfPreview(p);
      if (b.dataset.pv === 'versions') versions(p);
    }));
    p.querySelector('#esb-pdf-go').addEventListener('click', () => pdfPreview(p));
    drawEditor(p);
  }

  function changed(p, redraw) {
    B.dirty = true;
    if (redraw) drawEditor(p); else { refreshFormulas(p); livePreview(p); }
  }

  function fieldRow(f, path, where, opts) {
    const types = TYPES.filter(([t]) => !(opts.table && t === 'signature') && !(opts.total && t !== 'calc'));
    const names = f.type === 'calc' ? namesFor(B.def, where) : [];
    return `<div class="esb-field" data-path="${esc(path)}">
      <div class="esb-field-row">
        <span class="esb-move"><button type="button" class="esb-icon" data-act="up" title="Move up" aria-label="Move up">↑</button><button type="button" class="esb-icon" data-act="down" title="Move down" aria-label="Move down">↓</button></span>
        <input class="es-input esb-label" data-prop="label" value="${esc(f.label)}" placeholder="Label" aria-label="Label" maxlength="120">
        ${opts.total ? '<span class="es-badge">formula</span>' : `<select class="es-input esb-type" data-prop="type" aria-label="Type">${types.map(([t, l]) => `<option value="${t}"${t === f.type ? ' selected' : ''}>${l}</option>`).join('')}</select>`}
        ${f.type !== 'calc' && f.type !== 'signature' ? `<label class="es-small esb-req"><input type="checkbox" data-prop="required"${f.required ? ' checked' : ''}> Required</label>` : ''}
        <button type="button" class="esb-icon esb-del" data-act="del" title="Remove" aria-label="Remove">✕</button>
      </div>
      <div class="esb-field-more">
        <label class="es-small">Key <input class="es-input es-mono esb-key" data-prop="key" value="${esc(f.key)}" maxlength="40" aria-label="Key"></label>
        ${f.type === 'select' ? `<label class="es-small esb-grow">Choices (one per line)<textarea class="es-input" rows="2" data-prop="options">${esc(((f.config && f.config.options) || []).join('\n'))}</textarea></label>` : ''}
        ${['number', 'integer', 'calc'].includes(f.type) ? `<label class="es-small">Show as <select class="es-input" data-prop="format">${FORMATS.map(([v, l]) => `<option value="${v}"${(f.format || '') === v ? ' selected' : ''}>${l}</option>`).join('')}</select></label>` : ''}
        ${opts.table ? `<label class="es-small">Width <input class="es-input" type="number" min="0.5" max="6" step="0.5" data-prop="width" value="${esc(f.width || 1)}" style="width:70px"></label>` : ''}
        ${f.type !== 'signature' && f.type !== 'calc' ? `<label class="es-small esb-grow">Help text <input class="es-input" data-prop="help" value="${esc(f.help || '')}" maxlength="200"></label>` : ''}
      </div>
      ${f.type === 'calc' ? `<div class="esb-formula">
        <label class="es-small esb-grow">Formula <input class="es-input es-mono" data-prop="expr" value="${esc(f.expr || '')}" spellcheck="false" autocomplete="off" aria-label="Formula for ${esc(f.label)}"></label>
        <label class="es-small">Insert <select class="es-input" data-insert><option value="">Field…</option>${names.map((n) => `<option value="${esc(n.name)}">${esc(n.label)} · ${esc(n.name)}</option>`).join('')}<option disabled>──────</option>${(B.functions || X.FUNCTIONS).map((fn) => `<option value="${fn}(">${fn}()</option>`).join('')}</select></label>
        <div class="esb-result" data-result="${esc(path)}"></div>
      </div>` : ''}
    </div>`;
  }

  function drawEditor(p) {
    const d = B.def;
    const role = d.signer_roles[0];
    const box = p.querySelector('#esb-edit');
    const sectionHtml = (s, si) => `<div class="es-card esb-section" data-section="${si}">
        <div class="esb-field-row"><span class="esb-move"><button type="button" class="esb-icon" data-sact="up" data-si="${si}" aria-label="Move table up">↑</button><button type="button" class="esb-icon" data-sact="down" data-si="${si}" aria-label="Move table down">↓</button></span>
          <input class="es-input esb-label" data-sprop="label" data-si="${si}" value="${esc(s.label)}" aria-label="Table name">
          <label class="es-small">Key <input class="es-input es-mono esb-key" data-sprop="key" data-si="${si}" value="${esc(s.key)}" maxlength="40"></label>
          <label class="es-small">Rows <input class="es-input" type="number" min="0" max="200" data-sprop="min_rows" data-si="${si}" value="${esc(s.min_rows || 0)}" style="width:64px"> to <input class="es-input" type="number" min="1" max="200" data-sprop="max_rows" data-si="${si}" value="${esc(s.max_rows || 20)}" style="width:70px"></label>
          <button type="button" class="esb-icon esb-del" data-sact="del" data-si="${si}" aria-label="Remove table">✕</button></div>
        <div class="esb-cols">${s.columns.map((c, ci) => fieldRow(c, `s.${si}.${ci}`, { kind: 'column', item: c, section: s }, { table: true })).join('')}</div>
        <div class="esb-palette"><span class="es-small es-muted">Add column:</span>${TYPES.filter(([t]) => t !== 'signature').map(([t, l]) => `<button type="button" class="es-btn es-btn-ghost esb-add" data-add-col="${si}" data-type="${t}">${l}</button>`).join('')}</div>
        ${groupTotalsHtml(s, si)}
        ${checksHtml(s.checks || [], `sc.${si}`, 'Row checks (every row must pass)')}
      </div>`;
    box.innerHTML = `
      <div class="es-card"><h3 class="es-h3">Form</h3><div class="esb-grid">
        <label class="es-field"><span class="es-label">Name</span><input class="es-input" data-dprop="name" value="${esc(d.name)}" maxlength="120"></label>
        <label class="es-field"><span class="es-label">Form type (key)</span><input class="es-input es-mono" data-dprop="kind" value="${esc(d.kind)}" maxlength="40"><small class="es-help">"timesheet" also lists it under Timesheets.</small></label>
        <label class="es-field es-wide"><span class="es-label">Description shown above the form</span><input class="es-input" data-dprop="description" value="${esc(d.description || '')}" maxlength="500"></label>
        <label class="es-field"><span class="es-label">Signature label</span><input class="es-input" data-rprop="label" value="${esc(role.label || '')}" maxlength="80"></label>
        <label class="es-field"><span class="es-label">Who may sign (groups, comma separated)</span><input class="es-input" data-rprop="groups" value="${esc((role.groups || []).join(', '))}" placeholder="Anyone active"><small class="es-help">Set a person's groups on the Signers tab.</small></label>
        <label class="es-field es-wide"><span class="es-label">Consent text</span><textarea class="es-input" rows="2" data-dprop="consent_text" maxlength="2000">${esc(d.consent_text || '')}</textarea></label>
      </div></div>
      <div class="es-card"><h3 class="es-h3">Fields</h3>
        <div class="esb-fields">${(d.fields || []).map((f, i) => fieldRow(f, `f.${i}`, { kind: 'field', item: f }, {})).join('') || '<p class="es-muted es-small">No fields yet.</p>'}</div>
        <div class="esb-palette"><span class="es-small es-muted">Add field:</span>${TYPES.map(([t, l]) => `<button type="button" class="es-btn es-btn-ghost esb-add" data-add-field="${t}">${l}</button>`).join('')}</div>
      </div>
      <h3 class="es-h3">Tables (repeating rows)</h3>
      ${(d.sections || []).map(sectionHtml).join('')}
      <button type="button" class="es-btn es-btn-ghost" id="esb-add-sec"${(d.sections || []).length >= 4 ? ' disabled' : ''}>+ Add table</button>
      <div class="es-card"><h3 class="es-h3">Totals</h3><p class="es-small es-muted">Formulas over the whole form, e.g. <span class="es-mono">SUM(lines.amount)</span>.</p>
        <div class="esb-totals">${(d.totals || []).map((t, i) => fieldRow(t, `t.${i}`, { kind: 'total', item: t }, { total: true })).join('')}</div>
        <button type="button" class="es-btn es-btn-ghost esb-add" id="esb-add-total">+ Add total</button>
        ${checksHtml(d.checks || [], 'fc', 'Form checks (must be true to sign)')}
      </div>
      <div class="es-card"><h3 class="es-h3">Document list columns</h3><div class="esb-grid">
        <label class="es-field"><span class="es-label">Period field</span><select class="es-input" data-sumprop="period"><option value="">None</option>${(d.fields || []).filter((f) => ['date', 'text'].includes(f.type)).map((f) => `<option value="${esc(f.key)}"${d.summary.period === f.key ? ' selected' : ''}>${esc(f.label)}</option>`).join('')}</select><small class="es-help">Layout submissions fill this with the week, day or month.</small></label>
        <label class="es-field"><span class="es-label">Amount field</span><select class="es-input" data-sumprop="amount"><option value="">None</option>${[...(d.fields || []), ...(d.totals || [])].filter((f) => ['number', 'integer', 'calc'].includes(f.type)).map((f) => `<option value="${esc(f.key)}"${d.summary.amount === f.key ? ' selected' : ''}>${esc(f.label)}</option>`).join('')}</select></label>
      </div></div>`;
    wire(p, box);
    refreshFormulas(p);
    livePreview(p, true);
  }

  function groupTotalsHtml(s, si) {
    const cols = s.columns;
    return `<div class="esb-sub"><div class="es-small"><b>Subtotals by group</b> <span class="es-muted">e.g. hours per job</span></div>
      ${(s.group_totals || []).map((g, gi) => `<div class="esb-field-row" data-gt="${si}.${gi}">
        <input class="es-input" data-gprop="label" value="${esc(g.label)}" placeholder="Label" style="max-width:180px">
        <label class="es-small">Sum <select class="es-input" data-gprop="sum">${cols.map((c) => `<option value="${esc(c.key)}"${c.key === g.sum ? ' selected' : ''}>${esc(c.label)}</option>`).join('')}</select></label>
        <label class="es-small">per <select class="es-input" data-gprop="group_by">${cols.map((c) => `<option value="${esc(c.key)}"${c.key === g.group_by ? ' selected' : ''}>${esc(c.label)}</option>`).join('')}</select></label>
        <button type="button" class="esb-icon esb-del" data-gdel="${si}.${gi}" aria-label="Remove subtotal">✕</button></div>`).join('')}
      <button type="button" class="es-btn es-btn-ghost esb-add" data-add-gt="${si}"${cols.length ? '' : ' disabled'}>+ Add subtotal</button></div>`;
  }

  function checksHtml(list, scope, title) {
    return `<div class="esb-sub"><div class="es-small"><b>${esc(title)}</b></div>
      ${list.map((c, i) => `<div class="esb-field-row" data-chk="${scope}.${i}"><input class="es-input es-mono" data-cprop="expr" value="${esc(c.expr)}" placeholder="e.g. total_hours <= 60" spellcheck="false"><input class="es-input" data-cprop="message" value="${esc(c.message)}" placeholder="Message when it fails"><button type="button" class="esb-icon esb-del" data-cdel="${scope}.${i}" aria-label="Remove check">✕</button><span class="es-err es-small" data-chk-err="${scope}.${i}"></span></div>`).join('')}
      <button type="button" class="es-btn es-btn-ghost esb-add" data-add-chk="${scope}">+ Add check</button></div>`;
  }

  function locate(path) {
    const [k, a, b] = path.split('.');
    if (k === 'f') return { list: B.def.fields, i: +a };
    if (k === 't') return { list: B.def.totals, i: +a };
    return { list: B.def.sections[+a].columns, i: +b, section: B.def.sections[+a] };
  }
  function checkList(scope) {
    if (scope === 'fc') return B.def.checks;
    const s = B.def.sections[+scope.split('.')[1]]; s.checks = s.checks || []; return s.checks;
  }

  function wire(p, box) {
    const d = B.def;
    box.querySelectorAll('[data-dprop]').forEach((el) => el.addEventListener('input', () => { d[el.dataset.dprop] = el.value; changed(p); }));
    box.querySelectorAll('[data-rprop]').forEach((el) => el.addEventListener('input', () => {
      const r = d.signer_roles[0];
      if (el.dataset.rprop === 'groups') r.groups = el.value.split(',').map((x) => x.trim()).filter(Boolean); else r.label = el.value;
      changed(p);
    }));
    box.querySelectorAll('[data-sumprop]').forEach((el) => el.addEventListener('change', () => { d.summary[el.dataset.sumprop] = el.value || undefined; changed(p); }));
    box.querySelectorAll('.esb-field').forEach((row) => {
      const { list, i, section } = locate(row.dataset.path);
      const f = list[i];
      row.querySelectorAll('[data-prop]').forEach((el) => {
        const ev = el.tagName === 'SELECT' || el.type === 'checkbox' ? 'change' : 'input';
        el.addEventListener(ev, () => {
          const prop = el.dataset.prop;
          if (prop === 'required') f.required = el.checked;
          else if (prop === 'options') { f.config = f.config || {}; f.config.options = el.value.split('\n').map((x) => x.trim()).filter(Boolean); }
          else if (prop === 'width') f.width = Number(el.value) || 1;
          else if (prop === 'key') { f.key = el.value.trim(); B.touchedKeys.add(f); }
          else if (prop === 'type') {
            const prev = f.type; f.type = el.value;
            if (f.type === 'calc') { f.expr = f.expr || '0'; f.required = false; }
            if (f.type === 'select' && !((f.config || {}).options || []).length) f.config = Object.assign({}, f.config, { options: ['Option 1', 'Option 2'] });
            if (prev === 'calc') delete f.expr;
            changed(p, true); return;
          } else {
            f[prop] = el.value;
            if (prop === 'label' && !B.touchedKeys.has(f)) {
              const taken = (section ? section.columns : allKeys(d)).filter((k) => k !== f.key);
              f.key = keyFrom(el.value, taken);
              const k = row.querySelector('[data-prop="key"]'); if (k) k.value = f.key;
            }
          }
          changed(p, prop === 'format' ? false : false);
        });
      });
      // Re-render after a key or label change so formula pickers show new names.
      row.querySelectorAll('[data-prop="key"],[data-prop="label"]').forEach((el) => el.addEventListener('change', () => drawEditor(p)));
      row.querySelectorAll('[data-act]').forEach((b) => b.addEventListener('click', () => {
        const act = b.dataset.act;
        if (act === 'del') { if (!confirm(`Remove "${f.label}"? Formulas or layouts that use "${f.key}" must be updated.`)) return; list.splice(i, 1); }
        if (act === 'up' && i > 0) [list[i - 1], list[i]] = [list[i], list[i - 1]];
        if (act === 'down' && i < list.length - 1) [list[i + 1], list[i]] = [list[i], list[i + 1]];
        changed(p, true);
      }));
      const ins = row.querySelector('[data-insert]');
      if (ins) ins.addEventListener('change', () => {
        const input = row.querySelector('[data-prop="expr"]');
        const v = ins.value; ins.value = '';
        if (!v) return;
        const at = input.selectionStart == null ? input.value.length : input.selectionStart;
        const end = input.selectionEnd == null ? at : input.selectionEnd;
        const before = input.value.slice(0, at), after = input.value.slice(end);
        const pad = before && !/[\s(,]$/.test(before) ? ' ' : '';
        input.value = before + pad + v + (v.endsWith('(') ? ')' : '') + after;
        const caret = (before + pad + v).length;
        input.focus(); input.setSelectionRange(caret, caret);
        f.expr = input.value; changed(p);
      });
    });
    box.querySelectorAll('[data-add-field]').forEach((b) => b.addEventListener('click', () => {
      const t = b.dataset.addField;
      if (t === 'signature' && d.fields.some((f) => f.type === 'signature')) { B.ctx.toast('A form has one signature field', 'bad'); return; }
      d.fields.push(newField(t, allKeys(d), false)); changed(p, true);
    }));
    box.querySelectorAll('[data-add-col]').forEach((b) => b.addEventListener('click', () => {
      const s = d.sections[+b.dataset.addCol];
      s.columns.push(newField(b.dataset.type, s.columns.map((c) => c.key), true)); changed(p, true);
    }));
    box.querySelector('#esb-add-sec').addEventListener('click', () => {
      d.sections = d.sections || [];
      d.sections.push({ key: keyFrom('Lines', allKeys(d)), label: 'Lines', min_rows: 0, max_rows: 20, columns: [newField('text', [], true)] });
      changed(p, true);
    });
    box.querySelector('#esb-add-total').addEventListener('click', () => {
      d.totals = d.totals || [];
      const f = newField('calc', allKeys(d), false); f.label = 'Total'; f.key = keyFrom('Total', allKeys(d));
      const first = (d.sections || [])[0];
      const num = first && first.columns.find((c) => ['number', 'integer', 'calc'].includes(c.type));
      f.expr = num ? `SUM(${first.key}.${num.key})` : '0';
      d.totals.push(f); changed(p, true);
    });
    box.querySelectorAll('[data-sprop]').forEach((el) => el.addEventListener(el.type === 'number' ? 'change' : 'input', () => {
      const s = d.sections[+el.dataset.si], prop = el.dataset.sprop;
      if (prop === 'min_rows' || prop === 'max_rows') s[prop] = Math.max(0, parseInt(el.value, 10) || 0);
      else if (prop === 'key') { s.key = el.value.trim(); B.touchedKeys.add(s); }
      else { s.label = el.value; if (!B.touchedKeys.has(s)) { s.key = keyFrom(el.value, allKeys(d).filter((k) => k !== s.key)); const k = el.closest('.esb-section').querySelector('[data-sprop="key"]'); if (k) k.value = s.key; } }
      changed(p);
    }));
    box.querySelectorAll('[data-sprop="key"],[data-sprop="label"]').forEach((el) => el.addEventListener('change', () => drawEditor(p)));
    box.querySelectorAll('[data-sact]').forEach((b) => b.addEventListener('click', () => {
      const i = +b.dataset.si, l = d.sections;
      if (b.dataset.sact === 'del') { if (!confirm(`Remove the table "${l[i].label}" and its columns?`)) return; l.splice(i, 1); }
      if (b.dataset.sact === 'up' && i > 0) [l[i - 1], l[i]] = [l[i], l[i - 1]];
      if (b.dataset.sact === 'down' && i < l.length - 1) [l[i + 1], l[i]] = [l[i], l[i + 1]];
      changed(p, true);
    }));
    box.querySelectorAll('[data-add-gt]').forEach((b) => b.addEventListener('click', () => {
      const s = d.sections[+b.dataset.addGt]; s.group_totals = s.group_totals || [];
      const sum = s.columns.find((c) => ['number', 'integer', 'calc'].includes(c.type)) || s.columns[0];
      const by = s.columns.find((c) => c !== sum && ['text', 'select'].includes(c.type)) || s.columns[0];
      s.group_totals.push({ key: keyFrom(`${sum.key}_by_${by.key}`, allKeys(d).concat(s.group_totals.map((g) => g.key))), label: `${sum.label} by ${by.label}`, sum: sum.key, group_by: by.key, format: sum.format });
      changed(p, true);
    }));
    box.querySelectorAll('[data-gt]').forEach((row) => {
      const [si, gi] = row.dataset.gt.split('.').map(Number);
      const g = d.sections[si].group_totals[gi];
      row.querySelectorAll('[data-gprop]').forEach((el) => el.addEventListener(el.tagName === 'SELECT' ? 'change' : 'input', () => { g[el.dataset.gprop] = el.value; changed(p); }));
    });
    box.querySelectorAll('[data-gdel]').forEach((b) => b.addEventListener('click', () => { const [si, gi] = b.dataset.gdel.split('.').map(Number); d.sections[si].group_totals.splice(gi, 1); changed(p, true); }));
    box.querySelectorAll('[data-add-chk]').forEach((b) => b.addEventListener('click', () => { checkList(b.dataset.addChk).push({ expr: '', message: '' }); changed(p, true); }));
    box.querySelectorAll('[data-chk]').forEach((row) => {
      const parts = row.dataset.chk.split('.'); const i = +parts.pop(); const c = checkList(parts.join('.'))[i];
      row.querySelectorAll('[data-cprop]').forEach((el) => el.addEventListener('input', () => { c[el.dataset.cprop] = el.value; changed(p); }));
    });
    box.querySelectorAll('[data-cdel]').forEach((b) => b.addEventListener('click', () => { const parts = b.dataset.cdel.split('.'); const i = +parts.pop(); checkList(parts.join('.')).splice(i, 1); changed(p, true); }));
  }

  /* Formula status: syntax and reference errors, else the live value from the fill preview. */
  function refreshFormulas(p) {
    const d = B.def;
    let computed = null;
    try { computed = X.computeAll(d, B.preview ? B.preview.getValues() : { fields: {}, sections: {} }); } catch (_) { computed = null; }
    p.querySelectorAll('[data-result]').forEach((el) => {
      const path = el.dataset.result; const { list, i, section } = locate(path); const f = list[i];
      if (!f) return;
      const where = section ? { kind: 'column', item: f, section } : path[0] === 't' ? { kind: 'total', item: f } : { kind: 'field', item: f };
      const r = checkFormula(d, f.expr, where);
      if (r.error) { el.className = 'esb-result esb-result-bad'; el.textContent = r.error; return; }
      let v;
      if (!computed) v = undefined;
      else if (section) { const rows = computed.sections[section.key] || []; v = rows.length ? rows[0][f.key] : undefined; }
      else v = computed.fields[f.key];
      const err = computed && computed.errors.find((e) => e.key === f.key || (section && e.key.startsWith(section.key + '.') && e.key.endsWith('.' + f.key)));
      el.className = 'esb-result' + (err ? ' esb-result-bad' : ' esb-result-ok');
      el.textContent = err ? err.message : `= ${v === undefined || v === null ? '(empty)' : X.display(v, f.format)}${section ? ' (first row of the preview)' : ''}`;
    });
    p.querySelectorAll('[data-chk-err]').forEach((el) => {
      const parts = el.dataset.chkErr.split('.'); const i = +parts.pop(); const c = checkList(parts.join('.'))[i];
      if (!c.expr.trim()) { el.textContent = 'Enter a condition'; return; }
      try { X.parse(c.expr); el.textContent = c.message.trim() ? '' : 'Add a message'; } catch (e) { el.textContent = e.message; }
    });
    const probs = problems(d);
    const pb = p.querySelector('#esb-problems');
    pb.innerHTML = probs.length ? `<ul class="esb-problems">${probs.slice(0, 8).map((x) => `<li>${esc(x)}</li>`).join('')}</ul>` : '';
  }

  let previewTimer = null;
  function livePreview(p, now) {
    clearTimeout(previewTimer);
    previewTimer = setTimeout(() => {
      const box = p.querySelector('#esb-pv-fill');
      if (!box) return;
      const keep = B.preview ? B.preview.rawValues ? B.preview.rawValues() : B.preview.getValues() : undefined;
      if (problems(B.def).some((x) => /key|Duplicate|needs at least one column|rows must/.test(x))) {
        box.innerHTML = '<p class="es-muted es-small">Fix the problems above to see the preview.</p>'; B.preview = null; return;
      }
      try {
        box.innerHTML = `<div class="esb-pv-title"><b>${esc(B.def.name)}</b>${B.def.description ? '' : ''}</div><div class="esb-pv-form"></div><div class="esb-pv-sig">${esc(sigLabel())}: <span class="es-muted">signature, name, date and time</span></div>`;
        B.preview = F.render(box.querySelector('.esb-pv-form'), tidy(B.def), { values: keep });
        box.querySelector('.esb-pv-form').addEventListener('input', () => refreshFormulas(p));
        box.querySelector('.esb-pv-form').addEventListener('change', () => refreshFormulas(p));
      } catch (e) { box.innerHTML = `<p class="es-err">${esc(e.message)}</p>`; B.preview = null; }
      refreshFormulas(p);
    }, now ? 0 : 300);
  }
  const sigLabel = () => { const s = (B.def.fields || []).find((f) => f.type === 'signature'); return s ? s.label : ((B.def.signer_roles[0] || {}).label || 'Signature'); };

  async function pdfPreview(p) {
    const err = p.querySelector('#esb-pdf-err'); err.textContent = '';
    const probs = problems(B.def);
    if (probs.length) { err.textContent = probs[0]; return; }
    try {
      const r = await B.ctx.api('POST', '/api/esign/templates/preview', { definition: tidy(B.def), values: B.preview ? B.preview.getValues() : {} });
      p.querySelector('#esb-pdf').src = r.url;
    } catch (e) { err.textContent = e.message; }
  }

  async function versions(p) {
    const box = p.querySelector('#esb-pv-versions');
    box.innerHTML = '<p class="es-muted">Loading…</p>';
    try {
      const v = await B.ctx.api('GET', `/api/esign/templates/${encodeURIComponent(B.tpl.id)}/versions`);
      box.innerHTML = `<table class="es-table es-list"><thead><tr><th>Version</th><th>Saved</th><th>By</th><th class="es-r">Signed revisions</th></tr></thead><tbody>${(v.versions || []).map((x) => `<tr><td>v${esc(x.version)}${x.version === B.tpl.version ? ' <span class="es-badge es-badge-ok">current</span>' : ''}</td><td>${esc(new Date(x.created_at).toLocaleString())}</td><td>${esc(x.created_by || '')}</td><td class="es-r">${esc(x.signed_revisions)}</td></tr>`).join('')}</tbody></table><p class="es-small es-muted">Signed documents always show the version they were signed with.</p>`;
    } catch (e) { box.innerHTML = `<p class="es-err">${esc(e.message)}</p>`; }
  }

  function jsonBox(p) {
    const box = p.querySelector('#esb-json-box');
    if (box.innerHTML) { box.innerHTML = ''; return; }
    box.innerHTML = `<div class="es-card"><h3 class="es-h3">Definition (JSON)</h3><p class="es-small es-muted">For copying a form between servers. Apply replaces what is in the builder; nothing is saved until you save.</p>
      <textarea class="es-input es-mono" rows="16" id="esb-json-text" spellcheck="false">${esc(JSON.stringify(tidy(B.def), null, 2))}</textarea>
      <p class="es-err" id="esb-json-err"></p><div class="es-row es-row-end"><button type="button" class="es-btn es-btn-ghost" id="esb-json-close">Close</button><button type="button" class="es-btn es-btn-primary" id="esb-json-apply">Apply</button></div></div>`;
    box.querySelector('#esb-json-close').addEventListener('click', () => { box.innerHTML = ''; });
    box.querySelector('#esb-json-apply').addEventListener('click', () => {
      try {
        const d = JSON.parse(box.querySelector('#esb-json-text').value);
        if (!d || typeof d !== 'object' || !Array.isArray(d.fields || [])) throw new Error('Not a form definition');
        B.def = Object.assign(blankDef(), d); B.def.summary = B.def.summary || {}; B.def.checks = B.def.checks || [];
        box.innerHTML = ''; changed(p, true);
      } catch (e) { box.querySelector('#esb-json-err').textContent = e.message; }
    });
    box.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }

  async function save(p) {
    const probs = problems(B.def);
    if (probs.length) { refreshFormulas(p); B.ctx.toast(probs[0], 'bad'); return; }
    const def = tidy(B.def);
    try {
      let t;
      if (B.tpl) t = await B.ctx.api('PUT', `/api/esign/templates/${encodeURIComponent(B.tpl.id)}`, { definition: def });
      else t = await B.ctx.api('POST', '/api/esign/templates', { definition: def });
      const same = B.tpl && t.version === B.tpl.version;
      B.ctx.toast(same ? 'No changes to save' : `Saved "${t.name}" as version ${t.version}`);
      B.dirty = false;
      await edit(p, t);
    } catch (e) {
      p.querySelector('#esb-problems').innerHTML = `<ul class="esb-problems"><li>${esc(e.message)}</li></ul>`;
      B.ctx.toast(e.message, 'bad');
    }
  }

  window.EsignBuilder = {
    async mount(panel, ctx) { B.ctx = ctx; B.preview = null; await list(panel); },
    // Exposed for tests.
    _internals: { keyFrom, namesFor, checkFormula, problems, tidy, blankDef },
  };
})();
