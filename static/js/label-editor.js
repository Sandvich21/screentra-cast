/* Label customizer: reuses layout-model geometry, snapping, and inspector-like properties. */
(function () {
  'use strict';
  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const root = () => document.getElementById('labels-root');
  const S = { templates: [], sizes: [], tables: [], current: null, selected: null, fields: [], previewUrl: null, drag: null };

  async function api(method, url, body, raw) {
    const init = { method, headers: {} };
    if (body !== undefined && !raw) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
    const res = await fetch(url, init);
    if (raw) return res;
    const text = await res.text();
    let data; try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!res.ok) throw new Error((data && data.error) || ('HTTP ' + res.status));
    return data;
  }

  function sizeOf(id) { return S.sizes.find((s) => s.id === id) || S.sizes.find((s) => s.id === 'dk-1201') || { printable_w: 306, printable_l: 991, width_mm: 29, length_mm: 90.3 }; }

  async function load() {
    if (window.TemplatesPage) { TemplatesPage.openLabelTab(); return; }
    if (!root()) return;
    const [templates, sizes, tables] = await Promise.all([
      api('GET', '/api/label-templates'),
      api('GET', '/api/label-sizes'),
      api('GET', '/api/data/tables').catch(() => ({ tables: [] })),
    ]);
    S.templates = templates.templates || [];
    S.sizes = (sizes.sizes || []).filter((s) => !s.archived_at);
    S.tables = tables.tables || tables || [];
    if (!S.current && S.templates[0]) await open(S.templates[0].layout_id);
    else render();
  }

  async function open(id) {
    S.current = await api('GET', '/api/label-templates/' + encodeURIComponent(id));
    S.selected = (S.current.widgets || [])[0] || null;
    if (S.current.table_id) {
      const detail = await api('GET', '/api/data/tables/' + encodeURIComponent(S.current.table_id)).catch(() => ({ fields: [] }));
      S.fields = detail.fields || [];
    } else S.fields = [];
    render();
  }

  function canvasSize() {
    const size = sizeOf(S.current && S.current.size_id);
    let w = size.printable_w || 306;
    let h = size.printable_l || 991;
    if (S.current && Number(S.current.rotation) === 90) { const t = w; w = h; h = t; }
    return { w, h, size };
  }

  function render() {
    if (!root()) return;
    if (!S.current) {
      root().innerHTML = listHtml() + autoHtml();
      bindList();
      return;
    }
    const { w, h, size } = canvasSize();
    const scale = Math.min(2, 520 / w);
    const widgets = (S.current.widgets || []).slice().sort((a, b) => (a.z || 0) - (b.z || 0));
    root().innerHTML = `<div class="label-editor">
      ${listHtml()}
      <div class="label-stage-wrap">
        <div class="label-toolbar">
          <button type="button" class="btn btn-primary" id="lb-save">Save</button>
          <button type="button" class="btn btn-secondary" id="lb-preview">Preview with sample</button>
          <label>Size <select id="lb-size">${S.sizes.map((s) => `<option value="${esc(s.id)}" ${S.current.size_id === s.id ? 'selected' : ''}>${esc((s.dk_code || '') + ' ' + s.name)}${s.verified ? '' : ' (unverified)'}</option>`).join('')}</select></label>
          <label>Table <select id="lb-table"><option value="">None</option>${(S.tables || []).map((t) => `<option value="${esc(t.id)}" ${S.current.table_id === t.id ? 'selected' : ''}>${esc(t.name)}</option>`).join('')}</select></label>
          <label>Rotation <select id="lb-rot"><option value="0" ${Number(S.current.rotation) !== 90 ? 'selected' : ''}>0°</option><option value="90" ${Number(S.current.rotation) === 90 ? 'selected' : ''}>90°</option></select></label>
          <label><input type="checkbox" id="lb-mono" checked> Monochrome preview</label>
        </div>
        <div class="label-rulers">${esc(size.width_mm)} mm × ${esc(size.length_mm || size.default_length_mm || '')} mm · ${w} × ${h} dots · 300 dpi</div>
        <div id="lb-canvas" class="label-canvas" style="width:${Math.round(w * scale)}px;height:${Math.round(h * scale)}px;">
          <div class="label-safe" title="Printable area"></div>
          ${widgets.map((wd) => widgetHtml(wd, scale, w, h)).join('')}
        </div>
        <div id="lb-preview-box"></div>
      </div>
      <div class="label-side">
        <div class="sys-card" style="padding:.75rem;">
          <div style="font-weight:600;">Palette</div>
          ${['text', 'image', 'qr', 'rectangle', 'line'].map((t) => `<button type="button" class="btn btn-secondary btn-sm" data-add="${t}">${t}</button>`).join(' ')}
        </div>
        <div class="sys-card" style="padding:.75rem;margin-top:.5rem;">
          <div style="font-weight:600;">Data table fields</div>
          <div id="lb-fields">${S.fields.map((f) => `<div class="lb-field" draggable="true" data-field-id="${esc(f.id)}" data-field-key="${esc(f.key || f.field_key)}">${esc(f.label)}</div>`).join('') || 'Link a table to pull fields.'}</div>
        </div>
        <div class="sys-card" style="padding:.75rem;margin-top:.5rem;" id="lb-props">${propsHtml()}</div>
        ${autoHtml()}
      </div>
    </div>`;
    bindList();
    bindEditor(scale, w, h);
  }

  function listHtml() {
    return `<div class="sys-card" style="padding:.75rem;margin-bottom:.75rem;">
      <div style="display:flex;gap:.4rem;flex-wrap:wrap;align-items:center;">
        <strong>Labels</strong>
        <button type="button" class="btn btn-secondary btn-sm" id="lb-new">New blank</button>
        ${(S.templates || []).map((t) => `<button type="button" class="btn btn-secondary btn-sm" data-open-label="${esc(t.layout_id)}">${esc(t.name)}</button>`).join('')}
      </div>
    </div>`;
  }

  function autoHtml() {
    return `<div class="sys-card" style="padding:.75rem;margin-top:.5rem;">
      <div style="font-weight:600;">Auto-generate label</div>
      <select id="lb-auto-table">${(S.tables || []).map((t) => `<option value="${esc(t.id)}">${esc(t.name)}</option>`).join('')}</select>
      <div id="lb-auto-fields"></div>
      <input id="lb-auto-title" placeholder="Title" value="VISITOR">
      <label><input type="checkbox" id="lb-auto-dt" checked> Date/time</label>
      <label><input type="checkbox" id="lb-auto-valid" checked> VALID TODAY ONLY</label>
      <label><input type="checkbox" id="lb-auto-qr"> QR</label>
      <label><input type="checkbox" id="lb-auto-logo"> Logo</label>
      <button type="button" class="btn btn-primary" id="lb-auto-go">Generate and edit</button>
    </div>`;
  }

  function widgetHtml(wd, scale, cw, ch) {
    const LM = window.LayoutModel;
    const x = LM ? wd.x : wd.x;
    const selected = S.selected && S.selected.id === wd.id;
    return `<div class="label-widget${selected ? ' selected' : ''}" data-id="${esc(wd.id)}" style="left:${wd.x}%;top:${wd.y}%;width:${wd.w}%;height:${wd.h}%;z-index:${wd.z || 1}">
      ${esc((wd.props && (wd.props.text || wd.props.field_key || wd.widget_type)) || wd.widget_type)}
    </div>`;
  }

  function propsHtml() {
    const wd = S.selected;
    if (!wd) return 'Select a widget.';
    const p = wd.props || {};
    return `<div style="font-weight:600;">Properties</div>
      <label>Text <input id="lb-p-text" value="${esc(p.text || '')}"></label>
      <label>Prefix <input id="lb-p-prefix" value="${esc(p.prefix || '')}"></label>
      <label>Font size <input id="lb-p-size" type="number" value="${esc(p.font_size || 18)}"></label>
      <label>Align <select id="lb-p-align"><option ${p.align === 'center' ? 'selected' : ''}>center</option><option ${!p.align || p.align === 'left' ? 'selected' : ''}>left</option><option ${p.align === 'right' ? 'selected' : ''}>right</option></select></label>
      <label>Date format <select id="lb-p-fmt"><option value="">raw</option><option value="short_datetime">short_datetime</option><option value="date_only">date_only</option><option value="time_24">time_24</option></select></label>
      <label>Field <select id="lb-p-field"><option value="">None</option>${S.fields.map((f) => `<option value="${esc(f.id)}" data-key="${esc(f.key || f.field_key)}">${esc(f.label)}</option>`).join('')}</select></label>
      <label>Built-in <select id="lb-p-built"><option value="">None</option><option value="submitted_at">Submitted date/time</option><option value="record_id">Short record id</option><option value="client_name">Client/kiosk name</option></select></label>
      <label>Z <input id="lb-p-z" type="number" value="${esc(wd.z || 1)}"></label>
      <button type="button" class="btn btn-secondary btn-sm" id="lb-front">Send to front</button>
      <button type="button" class="btn btn-secondary btn-sm" id="lb-back">Send to back</button>`;
  }

  function bindList() {
    const neu = document.getElementById('lb-new');
    if (neu) neu.onclick = async () => {
      const t = await api('POST', '/api/label-templates', { name: 'New label', size_id: 'dk-1201', widgets: [{ id: 'title', widget_type: 'text', x: 5, y: 5, w: 90, h: 12, z: 1, props: { text: 'VISITOR', font_size: 22, align: 'center' } }] });
      await load(); await open(t.layout_id);
    };
    document.querySelectorAll('[data-open-label]').forEach((btn) => { btn.onclick = () => open(btn.dataset.openLabel); });
    const autoTable = document.getElementById('lb-auto-table');
    if (autoTable) {
      const fill = async () => {
        const detail = await api('GET', '/api/data/tables/' + encodeURIComponent(autoTable.value)).catch(() => ({ fields: [] }));
        document.getElementById('lb-auto-fields').innerHTML = (detail.fields || []).map((f) => `<label><input type="checkbox" data-auto-field="${esc(f.id)}" checked> ${esc(f.label)}</label>`).join('');
      };
      autoTable.onchange = fill; fill();
    }
    const go = document.getElementById('lb-auto-go');
    if (go) go.onclick = async () => {
      const field_ids = [...document.querySelectorAll('[data-auto-field]:checked')].map((el) => el.dataset.autoField);
      const t = await api('POST', '/api/label-templates/auto-generate', {
        table_id: document.getElementById('lb-auto-table').value,
        field_ids,
        title: document.getElementById('lb-auto-title').value,
        show_datetime: document.getElementById('lb-auto-dt').checked,
        validity_text: document.getElementById('lb-auto-valid').checked ? 'VALID TODAY ONLY' : '',
        qr: document.getElementById('lb-auto-qr').checked,
        logo: document.getElementById('lb-auto-logo').checked,
        size_id: 'dk-1201',
      });
      await load(); await open(t.layout_id);
    };
  }

  function bindEditor(scale, cw, ch) {
    document.getElementById('lb-save').onclick = save;
    document.getElementById('lb-preview').onclick = preview;
    document.getElementById('lb-size').onchange = (e) => { S.current.size_id = e.target.value; render(); };
    document.getElementById('lb-table').onchange = async (e) => { S.current.table_id = e.target.value; await save(); await open(S.current.layout_id); };
    document.getElementById('lb-rot').onchange = (e) => { S.current.rotation = Number(e.target.value); render(); };
    document.querySelectorAll('[data-add]').forEach((btn) => {
      btn.onclick = () => {
        const id = 'w' + Date.now();
        S.current.widgets = S.current.widgets || [];
        S.current.widgets.push({ id, widget_type: btn.dataset.add, x: 8, y: 8, w: 40, h: 12, z: S.current.widgets.length + 1, props: { text: btn.dataset.add === 'text' ? 'Text' : '', font_size: 18 } });
        S.selected = S.current.widgets[S.current.widgets.length - 1];
        render();
      };
    });
    document.querySelectorAll('.lb-field').forEach((el) => {
      el.ondragstart = (e) => e.dataTransfer.setData('text/plain', JSON.stringify({ field_id: el.dataset.fieldId, field_key: el.dataset.fieldKey, label: el.textContent }));
    });
    const canvas = document.getElementById('lb-canvas');
    canvas.ondragover = (e) => e.preventDefault();
    canvas.ondrop = (e) => {
      e.preventDefault();
      const data = JSON.parse(e.dataTransfer.getData('text/plain') || '{}');
      if (!data.field_id) return;
      const rect = canvas.getBoundingClientRect();
      const id = 'f' + Date.now();
      const widget = { id, widget_type: 'text', x: ((e.clientX - rect.left) / rect.width) * 100, y: ((e.clientY - rect.top) / rect.height) * 100, w: 80, h: 10, z: (S.current.widgets || []).length + 1, props: { source: 'field', field_key: data.field_key, prefix: data.label + ': ', autofit: true, font_size: 16 } };
      S.current.widgets.push(widget);
      S.current.bindings = S.current.bindings || [];
      S.current.bindings.push({ widget_id: id, source: 'field', field_id: data.field_id, prefix: data.label + ': ' });
      S.selected = widget;
      render();
    };
    canvas.querySelectorAll('.label-widget').forEach((node) => {
      node.onmousedown = (e) => startDrag(e, node, canvas);
      node.onclick = (e) => { e.stopPropagation(); S.selected = S.current.widgets.find((w) => w.id === node.dataset.id); render(); };
    });
    bindProps();
  }

  function startDrag(e, node, canvas) {
    e.preventDefault();
    const wd = S.current.widgets.find((w) => w.id === node.dataset.id);
    const rect = canvas.getBoundingClientRect();
    const ox = e.clientX, oy = e.clientY, sx = wd.x, sy = wd.y;
    const move = (ev) => {
      wd.x = Math.max(0, Math.min(100 - wd.w, sx + ((ev.clientX - ox) / rect.width) * 100));
      wd.y = Math.max(0, Math.min(100 - wd.h, sy + ((ev.clientY - oy) / rect.height) * 100));
      if (window.LayoutModel && LayoutModel.snapPosition) {
        const snapped = LayoutModel.snapPosition(wd.x, wd.y, wd.w, wd.h, S.current.widgets, wd.id);
        if (snapped) { wd.x = snapped.x; wd.y = snapped.y; }
      }
      node.style.left = wd.x + '%'; node.style.top = wd.y + '%';
    };
    const up = () => { window.removeEventListener('mousemove', move); window.removeEventListener('mouseup', up); };
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  }

  function bindProps() {
    if (!S.selected) return;
    const apply = () => {
      const p = S.selected.props || (S.selected.props = {});
      p.text = document.getElementById('lb-p-text').value;
      p.prefix = document.getElementById('lb-p-prefix').value;
      p.font_size = Number(document.getElementById('lb-p-size').value || 18);
      p.align = document.getElementById('lb-p-align').value;
      p.format = document.getElementById('lb-p-fmt').value;
      S.selected.z = Number(document.getElementById('lb-p-z').value || 1);
      const field = document.getElementById('lb-p-field');
      const built = document.getElementById('lb-p-built').value;
      S.current.bindings = (S.current.bindings || []).filter((b) => b.widget_id !== S.selected.id);
      if (field.value) {
        p.source = 'field';
        p.field_key = field.options[field.selectedIndex].dataset.key;
        S.current.bindings.push({ widget_id: S.selected.id, source: 'field', field_id: field.value, prefix: p.prefix, format: p.format });
      } else if (built) {
        p.source = 'builtin';
        p.builtin_key = built;
        S.current.bindings.push({ widget_id: S.selected.id, source: 'builtin', builtin_key: built, format: p.format });
      } else p.source = 'static';
    };
    ['lb-p-text', 'lb-p-prefix', 'lb-p-size', 'lb-p-align', 'lb-p-fmt', 'lb-p-field', 'lb-p-built', 'lb-p-z'].forEach((id) => {
      const el = document.getElementById(id); if (el) el.onchange = () => { apply(); render(); };
    });
    const front = document.getElementById('lb-front');
    if (front) front.onclick = () => { S.selected.z = Math.max(...S.current.widgets.map((w) => w.z || 0)) + 1; render(); };
    const back = document.getElementById('lb-back');
    if (back) back.onclick = () => { S.selected.z = 0; render(); };
  }

  async function save() {
    await api('PATCH', '/api/label-templates/' + S.current.layout_id, {
      name: S.current.name, table_id: S.current.table_id, size_id: S.current.size_id, rotation: S.current.rotation,
      widgets: S.current.widgets, bindings: S.current.bindings || [],
    });
  }

  async function preview() {
    await save();
    const res = await api('POST', '/api/label-templates/' + S.current.layout_id + '/preview', { sample: true }, true);
    const blob = await res.blob();
    const url = URL.createObjectURL(blob);
    document.getElementById('lb-preview-box').innerHTML = `<div>Server 1-bit preview</div><img alt="Label preview" src="${url}" style="image-rendering:pixelated;max-width:100%;background:#fff;">`;
  }

  window.LabelEditor = { load };
})();
