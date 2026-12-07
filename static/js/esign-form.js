/* E-sign form renderer and signature pad, shared by the kiosk page and the
 * admin console. Renders a template definition (fields, repeating sections,
 * calculated totals), keeps calculations live with EsignExpr, and returns the
 * values in the shape the server expects: {fields: {...}, sections: {key: [rows]}}. */
(function () {
  'use strict';
  const X = window.EsignExpr;
  const esc = (v) => String(v == null ? '' : v).replace(/[&<>"'`]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;', '`': '&#96;' })[c]);

  function inputFor(f, value, path, opts) {
    const req = f.required ? ' aria-required="true"' : '';
    const common = `data-path="${esc(path)}" data-key="${esc(f.key)}" data-type="${esc(f.type)}" aria-label="${esc(f.label)}"${req}`;
    const v = value == null ? '' : value;
    if (opts.readOnly) {
      if (f.type === 'link' && v && !opts.kiosk) return `<a class="es-link" href="${esc(v)}" target="_blank" rel="noopener noreferrer">${esc(v)}</a>`;
      return `<span class="es-ro">${esc(X.display(v, f.format)) || '—'}</span>`;
    }
    switch (f.type) {
      case 'calc': return `<output class="es-calc" ${common}>${esc(X.display(v, f.format))}</output>`;
      case 'long_text': return `<textarea class="es-input" rows="2" ${common} maxlength="${(f.config && f.config.max_len) || 4000}">${esc(v)}</textarea>`;
      case 'number': return `<input class="es-input es-num" type="text" inputmode="decimal" ${common} value="${esc(v)}">`;
      case 'integer': return `<input class="es-input es-num" type="text" inputmode="numeric" ${common} value="${esc(v)}">`;
      case 'date': return `<input class="es-input" type="date" ${common} value="${esc(v)}">`;
      case 'time': return `<input class="es-input" type="time" ${common} value="${esc(v)}">`;
      case 'email': return `<input class="es-input" type="email" ${common} value="${esc(v)}">`;
      case 'bool': return `<input class="es-check" type="checkbox" ${common}${v === true ? ' checked' : ''}>`;
      case 'select': {
        const options = ((f.config && f.config.options) || []).map((o) => `<option value="${esc(o)}"${o === v ? ' selected' : ''}>${esc(o)}</option>`).join('');
        return `<select class="es-input" ${common}><option value=""></option>${options}</select>`;
      }
      case 'link': return `<span class="es-linkcell"><input class="es-input" type="url" inputmode="url" placeholder="https://" ${common} value="${esc(v)}"><span class="es-linkpreview" data-preview-for="${esc(path)}"></span></span>`;
      default: return `<input class="es-input" type="text" ${common} maxlength="${(f.config && f.config.max_len) || 500}" value="${esc(v)}">`;
    }
  }

  function readInput(el) {
    if (el.type === 'checkbox') return el.checked;
    const v = el.value;
    if (v === '') return null;
    if (el.dataset.type === 'number' || el.dataset.type === 'integer') {
      const n = Number(v.replace(/,/g, '').trim());
      return isFinite(n) && v.trim() !== '' ? n : v;
    }
    return v;
  }

  function render(container, def, opts) {
    opts = opts || {};
    const init = opts.values || { fields: {}, sections: {} };
    const state = { def, rows: {} };
    for (const s of def.sections || []) {
      const given = (init.sections && init.sections[s.key]) || [];
      const n = Math.max(given.length, s.min_rows || 0, 1);
      state.rows[s.key] = Array.from({ length: n }, (_, i) => Object.assign({}, given[i] || {}));
    }
    const fieldVals = Object.assign({}, init.fields || {});

    function html() {
      const parts = [];
      if (def.description && !opts.readOnly) parts.push(`<p class="es-desc">${esc(def.description)}</p>`);
      parts.push('<div class="es-fields">');
      for (const f of def.fields || []) {
        if (f.type === 'signature') {
          // Holds no value: marks where the signature goes. The signer signs at the end.
          parts.push(`<div class="es-field es-wide es-sigmark"><span class="es-label">${esc(f.label)}</span><span class="es-muted es-small">${opts.readOnly ? 'See the signature block on the sealed PDF.' : 'Signed at the end of the form.'}</span></div>`);
          continue;
        }
        const wide = f.type === 'long_text' ? ' es-wide' : '';
        parts.push(`<label class="es-field${wide}"><span class="es-label">${esc(f.label)}${f.required ? ' <b class="es-req">*</b>' : ''}</span>${inputFor(f, fieldVals[f.key] !== undefined ? fieldVals[f.key] : f.default, f.key, opts)}${f.help ? `<small class="es-help">${esc(f.help)}</small>` : ''}<small class="es-err" data-err-for="${esc(f.key)}"></small></label>`);
      }
      parts.push('</div>');
      for (const s of def.sections || []) {
        const widths = s.columns.map((c) => c.width || 1);
        const total = widths.reduce((a, b) => a + b, 0);
        parts.push(`<section class="es-section" data-section="${esc(s.key)}"><h3 class="es-h3">${esc(s.label)}</h3><div class="es-tablewrap"><table class="es-table"><colgroup>${widths.map((w) => `<col style="width:${(100 * w / total).toFixed(1)}%">`).join('')}${opts.readOnly ? '' : '<col style="width:44px">'}</colgroup><thead><tr>${s.columns.map((c) => `<th class="${c.type === 'calc' || c.type === 'number' || c.type === 'integer' ? 'es-r' : ''}">${esc(c.label)}${c.required ? ' <b class="es-req">*</b>' : ''}</th>`).join('')}${opts.readOnly ? '' : '<th></th>'}</tr></thead><tbody>`);
        state.rows[s.key].forEach((row, i) => {
          parts.push(`<tr data-row="${i}">${s.columns.map((c) => `<td>${inputFor(c, row[c.key] !== undefined ? row[c.key] : c.default, `${s.key}.${i}.${c.key}`, opts)}<small class="es-err" data-err-for="${esc(`${s.key}.${i}.${c.key}`)}"></small></td>`).join('')}${opts.readOnly ? '' : `<td><button type="button" class="es-rowdel" data-del-row="${esc(s.key)}:${i}" aria-label="Remove row ${i + 1}">×</button></td>`}</tr>`);
          parts.push(`<tr class="es-rowerr"><td colspan="${s.columns.length + 1}"><small class="es-err" data-err-for="${esc(`${s.key}.${i}`)}"></small></td></tr>`);
        });
        parts.push(`</tbody></table></div>`);
        if (!opts.readOnly) parts.push(`<button type="button" class="es-btn es-btn-ghost es-addrow" data-add-row="${esc(s.key)}">+ Add row</button>`);
        parts.push(`<small class="es-err" data-err-for="${esc(s.key)}"></small>`);
        for (const g of s.group_totals || []) {
          // Read-only views show the stored (server-calculated) groups; live forms fill them in recalc().
          const list = opts.readOnly ? ((((opts.values || {}).groups) || {})[g.key] || []) : [];
          const inner = list.length ? `<span class="es-groups-label">${esc(g.label)}:</span> ${list.map((x) => `<span class="es-chip">${esc(x.group)} <b>${esc(X.display(x.value, g.format))}</b></span>`).join(' ')}` : '';
          parts.push(`<div class="es-groups" data-group="${esc(g.key)}">${inner}</div>`);
        }
        parts.push('</section>');
      }
      if ((def.totals || []).length) {
        parts.push('<div class="es-totals">');
        for (const t of def.totals) parts.push(`<div class="es-total"><span>${esc(t.label)}</span><output data-total="${esc(t.key)}">${opts.readOnly ? esc(X.display(fieldVals[t.key], t.format)) : ''}</output></div>`);
        parts.push('</div>');
      }
      parts.push('<small class="es-err es-formerr" data-err-for="_form"></small>');
      return parts.join('');
    }

    function collect() {
      const values = { fields: {}, sections: {} };
      container.querySelectorAll('.es-fields [data-path]').forEach((el) => { if (el.dataset.type !== 'calc') values.fields[el.dataset.key] = readInput(el); });
      for (const s of def.sections || []) {
        values.sections[s.key] = state.rows[s.key].map((_, i) => {
          const row = {};
          container.querySelectorAll(`[data-section="${s.key}"] tr[data-row="${i}"] [data-path]`).forEach((el) => { if (el.dataset.type !== 'calc') row[el.dataset.key] = readInput(el); });
          return row;
        });
      }
      return values;
    }

    /* Values plus the client's calculated values, which the server checks. */
    function valuesWithCalcs() {
      const v = collect();
      const c = X.computeAll(def, v);
      for (const f of def.fields || []) if (f.type === 'calc') v.fields[f.key] = c.fields[f.key];
      for (const t of def.totals || []) v.fields[t.key] = c.fields[t.key];
      for (const s of def.sections || []) {
        const calcCols = s.columns.filter((col) => col.type === 'calc');
        if (!calcCols.length) continue;
        // computeAll drops blank rows; match the remaining rows in order.
        let k = 0;
        v.sections[s.key] = v.sections[s.key].map((row) => {
          const filled = s.columns.some((col) => col.type !== 'calc' && row[col.key] !== null && row[col.key] !== '' && row[col.key] !== undefined);
          if (!filled) return row;
          const cr = c.sections[s.key][k++] || {};
          calcCols.forEach((col) => { row[col.key] = cr[col.key]; });
          return row;
        });
      }
      return v;
    }

    function recalc() {
      if (opts.readOnly) return;
      const v = collect();
      const c = X.computeAll(def, v);
      for (const f of def.fields || []) if (f.type === 'calc') { const o = container.querySelector(`.es-fields output[data-key="${f.key}"]`); if (o) o.textContent = X.display(c.fields[f.key], f.format); }
      for (const s of def.sections || []) {
        let k = 0;
        state.rows[s.key].forEach((_, i) => {
          const row = v.sections[s.key][i];
          const filled = s.columns.some((col) => col.type !== 'calc' && row[col.key] !== null && row[col.key] !== undefined && row[col.key] !== '');
          const cr = filled ? (c.sections[s.key][k++] || {}) : {};
          s.columns.filter((col) => col.type === 'calc').forEach((col) => {
            const o = container.querySelector(`[data-path="${s.key}.${i}.${col.key}"]`);
            if (o) o.textContent = filled ? X.display(cr[col.key], col.format) : '';
          });
        });
        for (const g of s.group_totals || []) {
          const box = container.querySelector(`[data-group="${g.key}"]`);
          const list = c.groups[g.key] || [];
          if (box) box.innerHTML = list.length ? `<span class="es-groups-label">${esc(g.label)}:</span> ${list.map((x) => `<span class="es-chip">${esc(x.group)} <b>${esc(X.display(x.value, g.format))}</b></span>`).join(' ')}` : '';
        }
      }
      for (const t of def.totals || []) { const o = container.querySelector(`[data-total="${t.key}"]`); if (o) o.textContent = X.display(c.fields[t.key], t.format); }
      container.querySelectorAll('[data-preview-for]').forEach((p) => {
        const el = container.querySelector(`[data-path="${p.dataset.previewFor}"]`);
        const raw = el ? el.value.trim() : '';
        if (!raw) { p.innerHTML = ''; return; }
        try {
          const href = X.cleanLink(raw);
          const host = new URL(href).hostname;
          p.innerHTML = opts.kiosk ? `<span class="es-ok">✓ ${esc(host)}</span>` : `<a class="es-link" href="${esc(href)}" target="_blank" rel="noopener noreferrer">Open ${esc(host)} ↗</a>`;
        } catch (err) { p.innerHTML = `<span class="es-bad">${esc(err.message)}</span>`; }
      });
      if (opts.onChange) opts.onChange(c);
    }

    function mount() {
      container.innerHTML = html();
      container.classList.add('es-form');
      recalc();
    }

    container.addEventListener('input', () => { recalc(); });
    container.addEventListener('change', () => { recalc(); });
    container.addEventListener('click', (ev) => {
      const add = ev.target.closest('[data-add-row]');
      const del = ev.target.closest('[data-del-row]');
      if (!add && !del) return;
      const keep = collect();
      Object.assign(fieldVals, keep.fields);
      for (const s of def.sections || []) state.rows[s.key] = keep.sections[s.key];
      if (add) {
        const s = (def.sections || []).find((x) => x.key === add.dataset.addRow);
        if (s && state.rows[s.key].length < s.max_rows) {
          const last = state.rows[s.key][state.rows[s.key].length - 1] || {};
          const next = {};
          // Carry the date forward to the next day for timesheets, and the times.
          s.columns.forEach((c) => {
            if (c.type === 'date' && last[c.key]) { const d = new Date(last[c.key] + 'T12:00:00Z'); d.setUTCDate(d.getUTCDate() + 1); next[c.key] = d.toISOString().slice(0, 10); }
            if (c.type === 'time' && last[c.key]) next[c.key] = last[c.key];
          });
          state.rows[s.key].push(next);
        }
      } else {
        const [key, idx] = del.dataset.delRow.split(':');
        const s = (def.sections || []).find((x) => x.key === key);
        state.rows[key].splice(Number(idx), 1);
        if (state.rows[key].length < Math.max(1, (s && s.min_rows) || 0)) state.rows[key].push({});
      }
      mount();
    });

    function setErrors(errors, mismatches) {
      container.querySelectorAll('.es-err').forEach((e) => { e.textContent = ''; });
      container.querySelectorAll('.es-invalid').forEach((e) => e.classList.remove('es-invalid'));
      const all = (errors || []).concat(mismatches || []);
      let first = null;
      for (const err of all) {
        const slot = container.querySelector(`[data-err-for="${CSS.escape(err.key)}"]`) || container.querySelector('[data-err-for="_form"]');
        if (slot) slot.textContent = (slot.textContent ? slot.textContent + ' ' : '') + err.message;
        const input = container.querySelector(`[data-path="${CSS.escape(err.key)}"]`);
        if (input) { input.classList.add('es-invalid'); first = first || input; }
        else if (slot) first = first || slot;
      }
      if (first && first.scrollIntoView) first.scrollIntoView({ block: 'center', behavior: 'smooth' });
      return all.length;
    }

    mount();
    return { getValues: valuesWithCalcs, rawValues: collect, setErrors, recalc, compute: () => X.computeAll(def, collect()) };
  }

  /* Drawn or typed signature. Strokes are kept in CSS pixels of the pad. */
  function signaturePad(container, opts) {
    opts = opts || {};
    container.innerHTML = `
      <div class="es-sig">
        <div class="es-sig-tabs" role="tablist">
          <button type="button" class="es-tab es-tab-on" data-mode="drawn" role="tab">Draw</button>
          <button type="button" class="es-tab" data-mode="typed" role="tab">Type</button>
        </div>
        <div class="es-sig-draw"><canvas class="es-sig-canvas" aria-label="Signature pad"></canvas><div class="es-sig-line"><span>✕</span> Sign here</div></div>
        <div class="es-sig-type" hidden><input class="es-input es-sig-text" type="text" maxlength="80" placeholder="Type your full name" aria-label="Typed signature"><div class="es-sig-preview"></div></div>
        <div class="es-sig-actions"><button type="button" class="es-btn es-btn-ghost es-sig-clear">Clear</button></div>
      </div>`;
    const canvas = container.querySelector('canvas');
    const ctx = canvas.getContext('2d');
    let mode = 'drawn', strokes = [], current = null, size = { w: 600, h: 200 };
    function fit() {
      const r = canvas.getBoundingClientRect();
      const dpr = window.devicePixelRatio || 1;
      size = { w: Math.max(50, Math.round(r.width)), h: Math.max(30, Math.round(r.height)) };
      canvas.width = size.w * dpr; canvas.height = size.h * dpr;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      redraw();
    }
    function redraw() {
      ctx.clearRect(0, 0, size.w, size.h);
      ctx.lineWidth = 2.4; ctx.lineCap = 'round'; ctx.lineJoin = 'round'; ctx.strokeStyle = '#0d1a59';
      for (const s of strokes) {
        if (!s.length) continue;
        ctx.beginPath(); ctx.moveTo(s[0][0], s[0][1]);
        if (s.length === 1) ctx.lineTo(s[0][0] + 0.5, s[0][1]);
        for (let i = 1; i < s.length; i++) ctx.lineTo(s[i][0], s[i][1]);
        ctx.stroke();
      }
    }
    const pt = (ev) => { const r = canvas.getBoundingClientRect(); return [Math.round((ev.clientX - r.left) * 10) / 10, Math.round((ev.clientY - r.top) * 10) / 10]; };
    canvas.addEventListener('pointerdown', (ev) => { ev.preventDefault(); canvas.setPointerCapture(ev.pointerId); current = [pt(ev)]; strokes.push(current); redraw(); if (opts.onChange) opts.onChange(); });
    canvas.addEventListener('pointermove', (ev) => { if (!current) return; ev.preventDefault(); const p = pt(ev); const l = current[current.length - 1]; if (Math.abs(p[0] - l[0]) + Math.abs(p[1] - l[1]) >= 1.5) { current.push(p); redraw(); } });
    const end = () => { current = null; };
    canvas.addEventListener('pointerup', end); canvas.addEventListener('pointercancel', end); canvas.addEventListener('pointerleave', end);
    canvas.style.touchAction = 'none';
    const text = container.querySelector('.es-sig-text');
    const preview = container.querySelector('.es-sig-preview');
    text.addEventListener('input', () => { preview.textContent = text.value; if (opts.onChange) opts.onChange(); });
    container.querySelectorAll('[data-mode]').forEach((b) => b.addEventListener('click', () => {
      mode = b.dataset.mode;
      container.querySelectorAll('[data-mode]').forEach((x) => x.classList.toggle('es-tab-on', x === b));
      container.querySelector('.es-sig-draw').hidden = mode !== 'drawn';
      container.querySelector('.es-sig-type').hidden = mode !== 'typed';
      if (mode === 'drawn') requestAnimationFrame(fit); else { if (!text.value && opts.name) { text.value = opts.name; preview.textContent = opts.name; } text.focus(); }
      if (opts.onChange) opts.onChange();
    }));
    container.querySelector('.es-sig-clear').addEventListener('click', () => { strokes = []; text.value = ''; preview.textContent = ''; redraw(); if (opts.onChange) opts.onChange(); });
    requestAnimationFrame(fit);
    window.addEventListener('resize', () => { if (mode === 'drawn' && !strokes.length) fit(); });
    return {
      isEmpty() { return mode === 'drawn' ? strokes.reduce((a, s) => a + s.length, 0) < 8 : text.value.trim().length < 2; },
      get() { return mode === 'drawn' ? { type: 'drawn', width: size.w, height: size.h, strokes } : { type: 'typed', text: text.value.trim() }; },
      clear() { strokes = []; text.value = ''; preview.textContent = ''; redraw(); },
      fit,
    };
  }

  /* The part of a form one signature step fills in. Step 1 (the first role)
   * also keeps calculations and totals that use only its own values; later
   * steps get just their own fields and tables (the server recalculates). */
  function forRole(def, role) {
    const roles = def.signer_roles || [];
    if (roles.length < 2) return def;
    const first = roles[0].key, who = (x) => x.role || first;
    const mine = (x) => who(x) === role;
    const d = JSON.parse(JSON.stringify(def));
    const dropped = new Set();
    d.fields = (d.fields || []).filter((f) => { const keep = f.type !== 'signature' && (role === first ? (f.type === 'calc' || mine(f)) : (f.type !== 'calc' && mine(f))); if (!keep) dropped.add(f.key); return keep; });
    d.sections = (d.sections || []).filter((s) => { const keep = mine(s); if (!keep) dropped.add(s.key); return keep; });
    const uses = (expr) => String(expr || '').split(/[^A-Za-z0-9_]+/).some((w) => dropped.has(w));
    if (role === first) {
      let again = true;
      while (again) { again = false; d.fields = d.fields.filter((f) => { if (f.type === 'calc' && uses(f.expr)) { dropped.add(f.key); again = true; return false; } return true; }); }
      d.totals = (d.totals || []).filter((t) => !uses(t.expr));
    } else { d.totals = []; for (const s of d.sections) s.group_totals = []; d.checks = []; }
    if (role !== first) d.description = '';
    return d;
  }

  window.EsignForm = { render, signaturePad, esc, forRole };
})();
