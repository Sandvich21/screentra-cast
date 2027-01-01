/* Unified Templates page: widget, layout page, and label templates. */
(function () {
  'use strict';

  const S = {
    tab: 'all',
    search: '',
    widgetType: '',
    items: [],
    current: null,
    host: null,
    sizes: [],
    printers: [],
    sheetPrinterId: '',
    sheetStart: 0,
    sheetCursorLoaded: false,
    tables: [],
    fields: [],
    dirty: false,
    hallPassOn: false,
    hallPassPresets: [],
  };

  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

  function sizeGroup(kind) {
    if (kind === 'page') return 'Pages';
    if (kind === 'sheet') return 'Sheets';
    return 'DK rolls';
  }

  function groupedSizeOptions(sizes, selectedId) {
    const groups = [['DK rolls', []], ['Pages', []], ['Sheets', []]];
    (sizes || []).forEach((s) => {
      const label = sizeGroup(s.kind);
      const bucket = groups.find((g) => g[0] === label);
      bucket[1].push(s);
    });
    const rank = (s) => ({ 'page-letter': 0, 'page-a4': 1, 'avery-5160': 0, 'avery-l7160': 1 }[s.id] ?? 10);
    groups.forEach((g) => g[1].sort((a, b) => rank(a) - rank(b) || String(a.name).localeCompare(String(b.name))));
    return groups.filter((g) => g[1].length).map(([label, items]) =>
      `<optgroup label="${esc(label)}">` + items.map((s) =>
        `<option value="${esc(s.id)}" ${selectedId === s.id ? 'selected' : ''}>${esc((s.dk_code || '') + ' ' + s.name)}</option>`
      ).join('') + '</optgroup>'
    ).join('');
  }

  function app() { return window.App || (typeof App !== 'undefined' ? App : null); }

  async function api(method, url, body, raw) {
    const init = { method, headers: {} };
    if (body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
    const res = await fetch(url, init);
    if (raw) return res;
    const text = await res.text();
    let data; try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!res.ok) throw new Error((data && data.error) || ('HTTP ' + res.status));
    return data;
  }

  function pageRoot() { return document.getElementById('page-widget-templates'); }

  function ensureShell() {
    const page = pageRoot();
    if (!page || page.dataset.templatesShell === '1') return;
    page.dataset.templatesShell = '1';
    const heading = page.querySelector('.page-header h2');
    if (heading) heading.textContent = 'Templates';
    const headerActions = page.querySelector('.page-header > div');
    if (headerActions && !document.getElementById('tpl-new-menu')) {
      const neu = document.getElementById('btn-new-template-page');
      if (neu) neu.style.display = 'none';
      headerActions.insertAdjacentHTML('beforeend', `
        <div class="templates-new-menu" id="tpl-new-menu">
          <button type="button" class="btn btn-success" id="tpl-new-toggle">+ New</button>
          <div class="menu">
            <button type="button" data-new="widget">New widget template</button>
            <button type="button" data-new="page-signage">New layout page template (Signage)</button>
            <button type="button" data-new="page-interactive">New layout page template (Interactive)</button>
            <button type="button" data-new="label">New label template</button>
            <button type="button" data-new="hall-pass" id="tpl-new-hall-pass" hidden>New E-Paper Hall Pass</button>
          </div>
        </div>`);
    }
    if (!document.getElementById('templates-tabs')) {
      page.querySelector('.page-header').insertAdjacentHTML('afterend', `
        <div class="templates-toolbar">
          <div class="templates-tabs" id="templates-tabs">
            <button type="button" class="btn btn-secondary btn-sm active" data-tab="all">All</button>
            <button type="button" class="btn btn-secondary btn-sm" data-tab="widget">Widget</button>
            <button type="button" class="btn btn-secondary btn-sm" data-tab="page">Layout Page</button>
            <button type="button" class="btn btn-secondary btn-sm" data-tab="label">Label</button>
            <button type="button" class="btn btn-secondary btn-sm" data-tab="hall_pass" id="templates-tab-hall-pass" hidden>E-Paper Hall Pass</button>
          </div>
          <input type="search" id="templates-search" placeholder="Search templates" style="min-width:180px;">
          <span id="templates-save-status" role="status"></span>
        </div>`);
    }
    if (!document.getElementById('templates-shared-editor')) {
      const split = document.getElementById('tpl-page-sidebar') && document.getElementById('tpl-page-sidebar').parentElement;
      (split || page).insertAdjacentHTML('beforeend', `
        <div id="templates-shared-editor" hidden style="display:none; flex:1; min-height:0; flex-direction:column;">
          <div class="templates-toolbar">
            <input id="templates-doc-name" class="text-input" placeholder="Template name">
            <button type="button" class="btn btn-secondary btn-sm" id="templates-undo">Undo</button>
            <button type="button" class="btn btn-secondary btn-sm" id="templates-redo">Redo</button>
            <button type="button" class="btn btn-success btn-sm" id="templates-save">Save</button>
            <button type="button" class="btn btn-secondary btn-sm" id="templates-dup">Duplicate</button>
            <button type="button" class="btn btn-danger btn-sm" id="templates-del">Delete</button>
            <button type="button" class="btn btn-secondary btn-sm" id="templates-create-layout" hidden>Create layout from template</button>
            <span id="templates-label-tools" hidden>
              <label>Size <select id="templates-label-size"></select></label>
              <label>Data source <select id="templates-label-table" title="Data table used when an element binds to a field"><option value="">None</option></select></label>
              <label>Rotation <select id="templates-label-rot"><option value="0">0°</option><option value="90">90°</option></select></label>
              <label><input type="checkbox" id="templates-label-mono"> Monochrome preview</label>
              <label><input type="checkbox" id="templates-label-snap-safe" checked> Snap to safe area</label>
              <button type="button" class="btn btn-secondary btn-sm" id="templates-label-preview">Preview with sample</button>
              <button type="button" class="btn btn-secondary btn-sm" id="templates-label-rollback" hidden>Restore original</button>
            </span>
            <span id="templates-hall-tools" hidden>
              <label>Preset <select id="templates-hall-preset"></select></label>
              <label>Width <input id="templates-hall-w" type="number" min="64" max="800" style="width:5rem;"></label>
              <label>Height <input id="templates-hall-h" type="number" min="64" max="800" style="width:5rem;"></label>
              <label>Color <select id="templates-hall-color"><option value="bw">B/W</option><option value="bwr">B/W/Red</option></select></label>
              <label>Identifier <select id="templates-hall-id">
                <option value="first_last_initial">First name + last initial</option>
                <option value="initials">Initials</option>
                <option value="pass_id">Pass ID only</option>
                <option value="full_name">Full name</option>
              </select></label>
              <label><input type="checkbox" id="templates-hall-dither"> Dither</label>
              <label><input type="checkbox" id="templates-hall-qr" checked> Pass ID / QR</label>
              <label>State <select id="templates-hall-state"><option value="active">Active pass</option><option value="idle">Idle / checked-in</option></select></label>
              <button type="button" class="btn btn-secondary btn-sm" id="templates-hall-preview">Preview badge</button>
            </span>
          </div>
          <div class="templates-rulers" id="templates-rulers"></div>
          <div class="templates-main">
            <div class="templates-stage-wrap">
              <div id="templates-palette" class="templates-toolbar"></div>
              <div id="templates-canvas" class="canvas-host-stage"></div>
              <div id="templates-preview-box"></div>
            </div>
            <aside class="templates-inspector" id="templates-inspector"></aside>
          </div>
        </div>`);
    }
  }

  async function refreshHallPassGate() {
    try {
      const status = await api('GET', '/api/hall-pass/status');
      S.hallPassOn = !!status.addon_active;
      S.hallPassPresets = status.presets || [];
    } catch (_) {
      S.hallPassOn = false;
    }
    const tab = document.getElementById('templates-tab-hall-pass');
    const neu = document.getElementById('tpl-new-hall-pass');
    if (tab) tab.hidden = !S.hallPassOn;
    if (neu) neu.hidden = !S.hallPassOn;
    if (!S.hallPassOn && S.tab === 'hall_pass') S.tab = 'all';
  }

  async function refreshList() {
    await refreshHallPassGate();
    const [library, widgets] = await Promise.all([
      api('GET', '/api/template-library').catch(() => ({ templates: [] })),
      API.listWidgetPresets().catch(() => []),
    ]);
    const items = (library.templates || []).slice();
    if (!items.some((i) => i.type === 'widget')) {
      (widgets || []).forEach((w) => items.push({ type: 'widget', id: w.id, name: w.name, subtype: w.widget_type, updated_at: w.updated_at }));
    }
    S.items = items;
    renderList();
  }

  function filteredItems() {
    return S.items.filter((item) => {
      if (S.tab !== 'all' && item.type !== S.tab) return false;
      if (S.tab === 'widget' && S.widgetType && item.subtype !== S.widgetType) return false;
      if (S.search && !String(item.name || '').toLowerCase().includes(S.search)) return false;
      return true;
    });
  }

  function renderList() {
    const list = document.getElementById('tpl-page-list');
    if (!list) return;
    const items = filteredItems();
    list.innerHTML = items.map((item) => `
      <div class="templates-item${S.current && S.current.id === item.id && S.current.type === item.type ? ' active' : ''}" data-type="${esc(item.type)}" data-id="${esc(item.id)}">
        <div class="templates-badge">${item.type === 'page' ? 'Layout Page' : item.type === 'hall_pass' ? 'E-Paper Hall Pass' : item.type}</div>
        <div>${esc(item.name)}</div>
        <div class="templates-badge">${esc(item.subtype || '')}</div>
      </div>`).join('') || '<p style="color:#888;padding:.5rem;">No templates match.</p>';
    list.querySelectorAll('.templates-item').forEach((el) => {
      el.onclick = () => openItem(el.dataset.type, el.dataset.id);
    });
  }

  function widgetPaletteVisible() {
    if (S.current && S.current.type === 'label') return true;
    if (S.current && S.current.type && S.current.type !== 'widget') return false;
    return S.tab === 'widget' || S.tab === 'all' || !S.tab;
  }

  function syncWidgetPalette() {
    const palette = document.getElementById('tpl-element-palette');
    if (!palette) return;
    const show = widgetPaletteVisible();
    palette.hidden = !show;
    palette.style.display = show ? '' : 'none';
  }

  function showWidgetEditor(show) {
    const widgetEditor = document.getElementById('tpl-page-editor');
    const shared = document.getElementById('templates-shared-editor');
    const legacySearch = document.getElementById('tpl-page-search');
    if (widgetEditor) widgetEditor.style.display = show ? 'flex' : 'none';
    if (legacySearch) legacySearch.style.display = 'none';
    if (shared) { shared.hidden = show; shared.style.display = show ? 'none' : 'flex'; }
    syncWidgetPalette();
  }

  async function openItem(type, id) {
    S.current = { type, id };
    renderList();
    if (type === 'widget') {
      showWidgetEditor(true);
      if (app()) await app().openTemplateEditor(id);
      mountWidgetCanvas();
      await refreshList();
      return;
    }
    if (type === 'label') {
      await openLabel(id);
      return;
    }
    showWidgetEditor(false);
    if (app() && app()._setTemplateVisualMode) app()._setTemplateVisualMode('widget');
    const labelTools = document.getElementById('templates-label-tools');
    if (labelTools) labelTools.hidden = true;
    if (type === 'page') await openPage(id);
    if (type === 'hall_pass') await openHallPass(id);
  }

  function mountWidgetCanvas() {
    // Widget templates keep the native visual builder (pixel canvas, icons,
    // repeats, snap grid). Labels reuse that same builder, locked to the
    // printable paper size. CanvasHost is only for layout-page and
    // hall-pass documents. Drop a leftover host if a previous shared edit
    // left one attached to the widget preview stage.
    if (S.host && S.host.stage && S.host.stage.id === 'tpl-preview') {
      S.host.destroy();
      S.host = null;
    }
    const stage = document.getElementById('tpl-preview');
    if (stage) stage.classList.remove('canvas-host-stage');
  }

  function ensureHost(mode, canvas, widgets, extra) {
    const stage = document.getElementById('templates-canvas');
    if (S.host) S.host.destroy();
    S.host = new CanvasHost(Object.assign({
      stage,
      inspector: document.getElementById('templates-inspector'),
      statusEl: document.getElementById('templates-save-status'),
      mode,
      canvas,
      safeArea: mode === 'label',
      renderWidget: (w) => {
        const p = w.props || {};
        const type = (window.ElementRegistry && ElementRegistry.canonical(w.widget_type)) || w.widget_type;
        if (type === 'image' && (p.url || p.src)) return '<img src="' + esc(p.url || p.src) + '" alt="" style="width:100%;height:100%;object-fit:contain;">';
        if ((type === 'code' || type === 'qr' || type === 'barcode') && window.ScreentraCodeDraw) {
          const payload = window.ElementRegistry ? ElementRegistry.displayText(p) : (p.text || p.builtin_key || 'QR');
          const mono = mode === 'label' && document.getElementById('templates-label-mono') && document.getElementById('templates-label-mono').checked;
          return ScreentraCodeDraw.renderSvg(payload || 'SCREENTRA', p, { widgetType: w.widget_type, monochrome: !!mono });
        }
        if (type === 'line' || (type === 'rectangle' && (p.shape_mode === 'line' || p.shape === 'line'))) {
          const vertical = p.line_orientation === 'vertical';
          const color = p.color || '#000';
          return vertical
            ? '<span style="display:block;width:2px;height:100%;background:' + esc(color) + ';margin:0 auto;"></span>'
            : '<span style="display:block;width:100%;height:2px;background:' + esc(color) + ';margin-top:45%;"></span>';
        }
        if (type === 'rectangle') return '<span style="display:block;width:100%;height:100%;box-sizing:border-box;border:2px solid #000;' + (p.fill ? 'background:#000;' : '') + '"></span>';
        const align = p.align || 'left';
        const shown = window.ElementRegistry ? ElementRegistry.displayText(p) : (p.text || p.content || p.label || p.field_key || w.widget_type);
        if (mode === 'label') {
          // Saved font_size is printer dots on the printable-dot canvas. Scale
          // with the board so the editor, preview, and print share one size.
          const scale = (S.host && S.host.dotScale) || 1;
          const fallback = window.ElementRegistry ? ElementRegistry.labelFontSize(type) : (type === 'datetime' ? 19 : 21);
          const fontPx = Math.max(1, (Number(p.font_size) || fallback) * scale);
          const bold = window.ElementRegistry ? ElementRegistry.labelBold(p) : (p.bold !== false && (p.bold || p.font_weight === 'bold' || p.font_weight == null));
          const justify = align === 'center' ? 'center' : align === 'right' ? 'flex-end' : 'flex-start';
          return '<span style="display:flex;align-items:center;justify-content:' + justify + ';width:100%;height:100%;box-sizing:border-box;overflow:hidden;font-size:' + fontPx + 'px;font-weight:' + (bold ? '700' : '400') + ';line-height:1.2;text-align:' + esc(align) + ';">' + esc(shown) + '</span>';
        }
        return '<span style="display:block;width:100%;text-align:' + esc(align) + ';">' + esc(shown) + '</span>';
      },
      onChange: () => { S.dirty = true; },
      onSelect: () => renderModeInspector(),
    }, extra || {}));
    S.host.setDocument({ mode, canvas, widgets });
  }

  async function openPage(id) {
    const metaList = await api('GET', '/api/templates');
    const meta = (metaList || []).find((t) => t.id === id) || { name: 'Layout page' };
    const layout = await api('GET', '/api/templates/' + encodeURIComponent(id));
    S.current = { type: 'page', id, layout, name: meta.name || layout.name };
    document.getElementById('templates-doc-name').value = S.current.name;
    document.getElementById('templates-create-layout').hidden = false;
    document.getElementById('templates-label-tools').hidden = true;
    const hallToolsOff = document.getElementById('templates-hall-tools');
    if (hallToolsOff) hallToolsOff.hidden = true;
    document.getElementById('templates-rulers').textContent = (layout.canvas_orientation || 'landscape') + ' · ' + (layout.interactive ? 'Interactive' : 'Signage') + ' · live table, print, and e-sign links are cleared on save';
    document.getElementById('templates-palette').innerHTML = window.ElementRegistry
      ? ElementRegistry.paletteHtml('page')
      : ['text', 'image', 'clock', 'rectangle', 'textbox', 'button', 'dropdown'].map((t) => `<button type="button" class="btn btn-secondary btn-sm" data-add="${t}">${t}</button>`).join('');
    const rawWidgets = (layout.widgets || []).map((w) => ({ id: w.id, widget_type: w.widget_type || w.type, x: w.x, y: w.y, w: w.w, h: w.h, z: w.z, props: w.props || {} }));
    const widgets = window.ElementRegistry && ElementRegistry.convertLegacyWidgets ? ElementRegistry.convertLegacyWidgets(rawWidgets) : rawWidgets;
    const canvas = layout.canvas_orientation === 'portrait' ? { width: 1080, height: 1920 } : { width: 1920, height: 1080 };
    ensureHost('page', canvas, widgets);
    bindSharedChrome();
    bindPalette();
  }

  async function openLabel(id) {
    const [tpl, sizes, printers, tables] = await Promise.all([
      api('GET', '/api/label-templates/' + encodeURIComponent(id)),
      api('GET', '/api/label-sizes'),
      api('GET', '/api/printers').catch(() => ({ printers: [] })),
      api('GET', '/api/data/tables').catch(() => ({ tables: [] })),
    ]);
    S.sizes = (sizes.sizes || []).filter((s) => !s.archived_at);
    S.printers = printers.printers || [];
    S.sheetCursorLoaded = false;
    S.tables = tables.tables || tables || [];
    if (tpl.table_id) {
      const detail = await api('GET', '/api/data/tables/' + encodeURIComponent(tpl.table_id)).catch(() => ({ fields: [] }));
      S.fields = detail.fields || [];
    } else S.fields = [];
    const converted = window.ElementRegistry ? ElementRegistry.convertLegacyLabel(tpl, S.fields) : tpl;
    S.current = { type: 'label', id, label: converted };
    showWidgetEditor(true);
    ensureLabelChrome();
    const nameField = document.getElementById('tpl-name');
    if (nameField) nameField.value = tpl.name || '';
    document.getElementById('templates-doc-name').value = tpl.name || '';
    const sizeSel = document.getElementById('templates-label-size');
    sizeSel.innerHTML = groupedSizeOptions(S.sizes, converted.size_id);
    const tableSel = document.getElementById('templates-label-table');
    tableSel.innerHTML = '<option value="">None</option>' + S.tables.map((t) => `<option value="${esc(t.id)}" ${converted.table_id === t.id ? 'selected' : ''}>${esc(t.name)}</option>`).join('');
    document.getElementById('templates-label-rot').value = Number(converted.rotation) === 90 ? '90' : '0';
    const officeSize = S.sizes.find((s) => s.id === converted.size_id);
    document.getElementById('templates-label-mono').checked = officeSize && (officeSize.kind === 'page' || officeSize.kind === 'sheet')
      ? converted.monochrome_preview === true
      : converted.monochrome_preview !== false;
    applyLabelSnapToggle(converted);
    const rollback = document.getElementById('templates-label-rollback');
    if (rollback) rollback.hidden = !(converted.options && converted.options.legacy_label_snapshot);
    applyLabelCanvas((converted.widgets || []).map((wd) => Object.assign({}, wd)));
    bindLabelTools();
  }

  function ensureLabelChrome() {
    const form = document.getElementById('tpl-page-form');
    if (!form) return;
    let tools = document.getElementById('templates-label-tools');
    if (!tools) {
      form.insertAdjacentHTML('afterbegin', `
        <div class="templates-toolbar" id="templates-label-tools">
          <label>Size <select id="templates-label-size"></select></label>
          <label>Data source <select id="templates-label-table" title="Data table used when an element binds to a field"><option value="">None</option></select></label>
          <label>Rotation <select id="templates-label-rot"><option value="0">0°</option><option value="90">90°</option></select></label>
          <label><input type="checkbox" id="templates-label-mono"> Monochrome preview</label>
          <label><input type="checkbox" id="templates-label-snap-safe" checked> Snap to safe area</label>
          <button type="button" class="btn btn-secondary btn-sm" id="templates-label-preview">Preview with sample</button>
          <button type="button" class="btn btn-secondary btn-sm" id="templates-label-rollback" hidden>Restore original</button>
        </div>
        <div id="templates-sheet-preview" hidden></div>
        <div class="templates-rulers" id="templates-rulers"></div>
        <div id="templates-preview-box"></div>`);
      tools = document.getElementById('templates-label-tools');
    } else if (tools.parentElement !== form) {
      const rulers = document.getElementById('templates-rulers');
      const preview = document.getElementById('templates-preview-box');
      form.insertBefore(tools, form.firstChild);
      if (rulers) form.insertBefore(rulers, tools.nextSibling);
      if (preview) form.appendChild(preview);
    }
    tools.hidden = false;
    if (!document.getElementById('templates-sheet-preview')) {
      tools.insertAdjacentHTML('afterend', '<div id="templates-sheet-preview" hidden></div>');
    }
    ensureSnapSafeControl(tools);
    const sharedTools = document.querySelector('#templates-shared-editor #templates-label-tools');
    if (sharedTools && sharedTools !== tools) sharedTools.hidden = true;
  }

  function ensureSnapSafeControl(tools) {
    if (!tools || document.getElementById('templates-label-snap-safe')) return;
    const html = '<label><input type="checkbox" id="templates-label-snap-safe" checked> Snap to safe area</label>';
    const mono = document.getElementById('templates-label-mono');
    if (mono && mono.closest('label')) mono.closest('label').insertAdjacentHTML('afterend', html);
    else tools.insertAdjacentHTML('beforeend', html);
  }

  function readLabelSnapToSafeArea(label) {
    if (window.LabelSafeSnap) return LabelSafeSnap.readSnapToSafeArea(label && label.options);
    return !(label && label.options && label.options.snap_to_safe_area === false);
  }

  function writeLabelSnapToSafeArea(label, enabled) {
    if (!label) return;
    label.options = window.LabelSafeSnap
      ? LabelSafeSnap.writeSnapToSafeArea(label.options, enabled)
      : Object.assign({}, label.options || {}, { snap_to_safe_area: !!enabled });
  }

  function applyLabelSnapToggle(label) {
    const on = readLabelSnapToSafeArea(label);
    const box = document.getElementById('templates-label-snap-safe');
    if (box) box.checked = on;
    if (app() && app().setLabelSnapToSafeArea) app().setLabelSnapToSafeArea(on);
    return on;
  }

  function renderSheetPreview(size) {
    const box = document.getElementById('templates-sheet-preview');
    if (!box) return;
    if (!size || size.kind !== 'sheet') {
      box.hidden = true;
      box.innerHTML = '';
      return;
    }
    const rows = Number(size.sheet_rows) || 1;
    const cols = Number(size.sheet_columns) || 1;
    const printers = (S.printers || []).filter((p) => p.kind === 'standard');
    if (!S.sheetPrinterId && printers[0]) S.sheetPrinterId = printers[0].id;
    const printer = printers.find((p) => p.id === S.sheetPrinterId) || printers[0];
    if (printer && !S.sheetCursorLoaded) {
      S.sheetStart = Number(printer.sheet_cursor) || 0;
      S.sheetCursorLoaded = true;
    }
    const start = Math.max(0, Number(S.sheetStart) || 0) % (rows * cols);
    S.sheetStart = start;
    const cells = [];
    for (let i = 0; i < rows * cols; i++) {
      cells.push(`<button type="button" class="btn btn-secondary btn-sm" data-sheet-cell="${i}" style="min-width:2.2rem;${i === start ? 'outline:2px solid #38bdf8;' : ''}${i < start ? 'opacity:.45;' : ''}">${i + 1}</button>`);
    }
    box.hidden = false;
    box.innerHTML = `<div style="font-weight:600;margin:.4rem 0;">Sheet preview · start at cell ${start + 1}</div>
      <label>Printer <select id="templates-sheet-printer">${printers.map((p) => `<option value="${esc(p.id)}" ${printer && printer.id === p.id ? 'selected' : ''}>${esc(p.model || p.id)} on ${esc(p.client_name || p.client_id)}</option>`).join('')}</select></label>
      <div style="display:grid;grid-template-columns:repeat(${cols}, max-content);gap:.25rem;margin:.4rem 0;">${cells.join('')}</div>
      <button type="button" class="btn btn-secondary btn-sm" id="templates-sheet-reset">Reset cursor</button>`;
    const printerSel = document.getElementById('templates-sheet-printer');
    if (printerSel) printerSel.onchange = () => {
      S.sheetPrinterId = printerSel.value;
      const next = printers.find((p) => p.id === S.sheetPrinterId);
      S.sheetStart = next ? Number(next.sheet_cursor) || 0 : 0;
      renderSheetPreview(size);
    };
    box.querySelectorAll('[data-sheet-cell]').forEach((btn) => {
      btn.onclick = async () => {
        S.sheetStart = Number(btn.dataset.sheetCell) || 0;
        if (printer) {
          try { await api('PATCH', '/api/printers/' + encodeURIComponent(printer.id), { sheet_cursor: S.sheetStart }); printer.sheet_cursor = S.sheetStart; }
          catch (e) { alert(e.message || 'Could not set start position'); }
        }
        renderSheetPreview(size);
      };
    });
    const reset = document.getElementById('templates-sheet-reset');
    if (reset) reset.onclick = async () => {
      S.sheetStart = 0;
      if (printer) {
        try { await api('PATCH', '/api/printers/' + encodeURIComponent(printer.id), { sheet_cursor: 0 }); printer.sheet_cursor = 0; }
        catch (e) { alert(e.message || 'Could not reset cursor'); }
      }
      renderSheetPreview(size);
    };
  }

  function currentLabelSize() {
    const sizeId = (document.getElementById('templates-label-size') && document.getElementById('templates-label-size').value)
      || (S.current && S.current.label && S.current.label.size_id)
      || 'dk-1201';
    return S.sizes.find((s) => s.id === sizeId) || { printable_w: 306, printable_l: 991, width_mm: 29, length_mm: 90.3 };
  }

  function applyLabelCanvas(widgets) {
    if (!S.current || S.current.type !== 'label') return;
    const size = currentLabelSize();
    const rotation = Number((document.getElementById('templates-label-rot') && document.getElementById('templates-label-rot').value) || S.current.label.rotation) === 90 ? 90 : 0;
    S.current.label.size_id = size.id || S.current.label.size_id;
    S.current.label.rotation = rotation;
    let w = size.printable_w || 306, h = size.printable_l || 991;
    if (rotation === 90) { const t = w; w = h; h = t; }
    const rulers = document.getElementById('templates-rulers');
    if (rulers) {
      const pageName = size.page_size ? String(size.page_size).toUpperCase() : '';
      rulers.textContent = pageName
        ? `${pageName} · ${size.width_mm} mm × ${size.length_mm || size.default_length_mm || ''} mm · ${w} × ${h} dots`
        : `${size.width_mm} mm × ${size.length_mm || size.default_length_mm || ''} mm · ${w} × ${h} dots · 300 dpi`;
    }
    renderSheetPreview(size);
    const nextWidgets = widgets || ((app() && app()._tplIsLabelMode && app()._tplIsLabelMode() && app()._tplLockedCanvas)
      ? app()._labelElementsToWidgets(app()._tplElements || [], app()._tplLockedCanvas)
      : ((S.current.label.widgets || []).map((wd) => Object.assign({}, wd))));
    S.current.label.widgets = nextWidgets;
    if (app() && app().openLabelVisualEditor) {
      app().openLabelVisualEditor({
        name: (document.getElementById('tpl-name') && document.getElementById('tpl-name').value) || S.current.label.name,
        canvas: { width: w, height: h },
        widgets: nextWidgets,
        snapToSafeArea: readLabelSnapToSafeArea(S.current.label),
      });
    }
  }

  async function openHallPass(id) {
    const tpl = await api('GET', '/api/hall-pass/templates/' + encodeURIComponent(id));
    S.current = { type: 'hall_pass', id, hall: tpl, idle: false };
    document.getElementById('templates-doc-name').value = tpl.name || '';
    document.getElementById('templates-create-layout').hidden = true;
    document.getElementById('templates-label-tools').hidden = true;
    const tools = document.getElementById('templates-hall-tools');
    if (tools) tools.hidden = false;
    const presetSel = document.getElementById('templates-hall-preset');
    const presets = S.hallPassPresets.length ? S.hallPassPresets : [{ id: 'santek_se0420c1', label: 'Santek EZ Sign 4.2" B/W (SE0420C1)', width: 400, height: 300, color_mode: 'bw' }];
    presetSel.innerHTML = presets.map((p) => `<option value="${esc(p.id)}" ${tpl.preset === p.id ? 'selected' : ''}>${esc(p.label)}</option>`).join('');
    document.getElementById('templates-hall-w').value = tpl.width || 400;
    document.getElementById('templates-hall-h').value = tpl.height || 300;
    document.getElementById('templates-hall-color').value = tpl.color_mode === 'bwr' ? 'bwr' : 'bw';
    document.getElementById('templates-hall-id').value = tpl.identifier_mode || 'first_last_initial';
    document.getElementById('templates-hall-dither').checked = !!tpl.dither;
    document.getElementById('templates-hall-qr').checked = tpl.show_qr !== false;
    document.getElementById('templates-hall-state').value = 'active';
    const w = Number(tpl.width) || 400, h = Number(tpl.height) || 300;
    document.getElementById('templates-rulers').textContent = `${w} × ${h} px · exact panel pixels · ${tpl.color_mode === 'bwr' ? 'B/W/Red' : 'strict B/W #000/#FFF'} · threshold${tpl.dither ? ' + dither' : ''}`;
    document.getElementById('templates-palette').innerHTML = window.ElementRegistry
      ? ElementRegistry.paletteHtml('hall_pass')
      : ['text', 'image', 'code', 'rectangle'].map((t) => `<button type="button" class="btn btn-secondary btn-sm" data-add="${t}">${t}</button>`).join('');
    const convertWidgets = window.ElementRegistry && (ElementRegistry.convertLegacyWidgets || ElementRegistry.convertCodeWidgets);
    const widgets = convertWidgets ? convertWidgets(tpl.widgets || []) : ((tpl.widgets) || []).map((wd) => Object.assign({}, wd));
    if (tpl.idle_widgets && convertWidgets) tpl.idle_widgets = convertWidgets(tpl.idle_widgets);
    ensureHost('hall_pass', { width: w, height: h }, widgets);
    const stage = document.querySelector('#templates-canvas .canvas-host-board') || document.getElementById('templates-canvas');
    if (stage) { stage.style.filter = 'grayscale(1) contrast(1.4)'; stage.style.background = '#fff'; }
    bindSharedChrome();
    bindPalette();
    bindHallTools();
  }

  function bindHallTools() {
    const applyPreset = () => {
      const preset = (S.hallPassPresets || []).find((p) => p.id === document.getElementById('templates-hall-preset').value);
      if (preset && preset.id !== 'custom') {
        document.getElementById('templates-hall-w').value = preset.width;
        document.getElementById('templates-hall-h').value = preset.height;
        document.getElementById('templates-hall-color').value = preset.color_mode;
      }
      S.dirty = true;
    };
    const preset = document.getElementById('templates-hall-preset'); if (preset) preset.onchange = applyPreset;
    const state = document.getElementById('templates-hall-state');
    if (state) state.onchange = () => {
      if (!S.current || !S.current.hall) return;
      S.current.idle = state.value === 'idle';
      const widgets = (S.current.idle ? S.current.hall.idle_widgets : S.current.hall.widgets) || [];
      const w = Number(document.getElementById('templates-hall-w').value) || 400;
      const h = Number(document.getElementById('templates-hall-h').value) || 300;
      ensureHost('hall_pass', { width: w, height: h }, widgets.map((wd) => Object.assign({}, wd)));
    };
    const preview = document.getElementById('templates-hall-preview');
    if (preview) preview.onclick = previewHallPass;
  }

  async function previewHallPass() {
    await saveCurrent();
    const idle = document.getElementById('templates-hall-state').value === 'idle';
    const res = await api('POST', '/api/hall-pass/preview', {
      template_id: S.current.id, idle,
      student_name: 'Jordan Miller', destination: 'Nurse', origin_room: '204',
      identifier_mode: document.getElementById('templates-hall-id').value,
      dither: document.getElementById('templates-hall-dither').checked,
    }, true);
    const blob = await res.blob();
    const url = URL.createObjectURL(blob);
    const box = document.getElementById('templates-preview-box');
    box.innerHTML = `<div>Server e-paper preview (${idle ? 'idle / checked-in' : 'active pass'})</div><img alt="Hall pass preview" src="${url}" style="image-rendering:pixelated;max-width:100%;background:#fff;">`;
  }

  function renderModeInspector() {
    const box = document.getElementById('templates-inspector');
    if (!box || !S.host) return;
    const selectedId = S.host.selectedId;
    const same = S._inspectorSel === selectedId;
    const schema = window.InspectorSchema;
    const snap = same && schema && schema.captureUi ? schema.captureUi(box) : null;
    const w = S.host.selected();
    let extra = '<div data-mode-inspector></div>';
    if (w && S.current && S.current.type === 'label') {
      const p = w.props || {};
      const canBind = !window.ElementRegistry || ElementRegistry.supportsDataBind(w.widget_type);
      const source = p.source || 'static';
      extra = `<div data-mode-inspector data-bind-inspector="1">
        <label>Text <input id="insp-text" value="${esc(p.text || p.content || '')}"></label>
        ${canBind ? `<label>Content source <select id="insp-source"><option value="static" ${source === 'static' || !source ? 'selected' : ''}>Static text</option><option value="field" ${source === 'field' ? 'selected' : ''}>Data table field</option><option value="builtin" ${source === 'builtin' ? 'selected' : ''}>Built-in</option></select></label>
        <label>Prefix <input id="insp-prefix" value="${esc(p.prefix || '')}"></label>
        <label>Suffix <input id="insp-suffix" value="${esc(p.suffix || '')}"></label>
        ${source === 'field' ? `<label>Field <select id="insp-field"><option value="">None</option>${S.fields.map((f) => `<option value="${esc(f.id)}" data-key="${esc(f.key || f.field_key)}" ${p.field_id === f.id ? 'selected' : ''}>${esc(f.label)}</option>`).join('')}</select></label>${S.fields.length ? '' : '<p class="tpl-field-help">Choose a data source above to bind a field.</p>'}` : ''}
        ${source === 'builtin' ? `<label>Built-in <select id="insp-built"><option value="">None</option><option value="submitted_at" ${p.builtin_key === 'submitted_at' ? 'selected' : ''}>Submitted date/time</option><option value="record_id" ${p.builtin_key === 'record_id' ? 'selected' : ''}>Short record id</option><option value="client_name" ${p.builtin_key === 'client_name' ? 'selected' : ''}>Client/kiosk name</option></select></label>` : ''}
        <label>Date format <select id="insp-fmt"><option value="" ${!p.format ? 'selected' : ''}>raw</option><option value="short_datetime" ${p.format === 'short_datetime' ? 'selected' : ''}>short_datetime</option><option value="date_only" ${p.format === 'date_only' ? 'selected' : ''}>date_only</option><option value="time_24" ${p.format === 'time_24' ? 'selected' : ''}>time_24</option></select></label>` : ''}
        <label>Font size <input id="insp-size" type="number" value="${esc(p.font_size || (window.ElementRegistry ? ElementRegistry.labelFontSize(w.widget_type) : 21))}"></label>
        <label><input id="insp-bold" type="checkbox" ${(window.ElementRegistry ? ElementRegistry.labelBold(p) : p.bold !== false) ? 'checked' : ''}> Bold</label>
        <label><input id="insp-autofit" type="checkbox" ${p.autofit !== false ? 'checked' : ''}> Shrink text to fit</label>
        <label>Align <select id="insp-align"><option value="left" ${!p.align || p.align === 'left' ? 'selected' : ''}>left</option><option value="center" ${p.align === 'center' ? 'selected' : ''}>center</option><option value="right" ${p.align === 'right' ? 'selected' : ''}>right</option></select></label>
        ${w.widget_type === 'image' ? `<label>Image URL <input id="insp-src" value="${esc(p.url || p.src || '')}"></label>` : ''}
        ${w.widget_type === 'rectangle' ? `<label>Shape <select id="insp-shape"><option value="rectangle" ${(p.shape_mode || p.shape || 'rectangle') !== 'line' ? 'selected' : ''}>Rectangle</option><option value="line" ${(p.shape_mode === 'line' || p.shape === 'line') ? 'selected' : ''}>Line / Divider</option></select></label>
        ${(p.shape_mode === 'line' || p.shape === 'line') ? `<label>Orientation <select id="insp-line-orient"><option value="horizontal" ${(p.line_orientation || 'horizontal') === 'horizontal' ? 'selected' : ''}>Horizontal</option><option value="vertical" ${p.line_orientation === 'vertical' ? 'selected' : ''}>Vertical</option></select></label>
        <label>Thickness <input id="insp-line-thickness" type="number" min="1" max="100" value="${esc(p.line_thickness == null ? 3 : p.line_thickness)}"></label>
        <label>Color <input id="insp-line-color" type="color" value="${esc(p.color || '#000000')}"></label>` : `<label><input id="insp-fill" type="checkbox" ${p.fill ? 'checked' : ''}> Fill rectangle</label>`}` : ''}
        ${(w.widget_type === 'code' || w.widget_type === 'qr' || w.widget_type === 'barcode') ? `<label>Code type <select id="insp-symbology">${[['qr','QR'],['datamatrix','Data Matrix'],['aztec','Aztec'],['pdf417','PDF417'],['code128','Code 128'],['code39','Code 39'],['ean13','EAN-13'],['upca','UPC-A'],['itf14','ITF-14']].map((o) => `<option value="${o[0]}" ${(p.symbology || (w.widget_type === 'barcode' ? 'code128' : 'qr')) === o[0] ? 'selected' : ''}>${o[1]}</option>`).join('')}</select></label>
        <label>Foreground <input id="insp-color" type="color" value="${esc(p.color || '#000000')}"></label>
        <label>Background <input id="insp-bg" type="color" value="${esc(p.background || '#ffffff')}"></label>
        <label><input id="insp-trans" type="checkbox" ${p.transparent_bg ? 'checked' : ''}> Transparent background</label>
        <label>Error correction <select id="insp-ecc">${['L','M','Q','H'].map((v) => `<option value="${v}" ${(p.ecc || 'M') === v ? 'selected' : ''}>${v}</option>`).join('')}</select></label>
        <label><input id="insp-quiet" type="checkbox" ${p.quiet_zone !== false ? 'checked' : ''}> Quiet zone</label>
        <label>Quiet zone size <input id="insp-quiet-size" type="number" min="0" max="16" value="${esc(p.quiet_zone_size == null ? 4 : p.quiet_zone_size)}"></label>
        <label>Center logo URL <input id="insp-logo" value="${esc(p.logo_url || '')}"></label>
        <label>Logo size <input id="insp-logo-size" type="number" min="0.08" max="0.22" step="0.01" value="${esc(p.logo_size == null ? 0.18 : p.logo_size)}"></label>
        ${window.ScreentraCodeDraw && ScreentraCodeDraw.validateProps(p, p.text || p.content || '', w.widget_type) ? `<p class="tpl-field-help" data-code-error style="color:#b91c1c;">${esc(ScreentraCodeDraw.validateProps(p, p.text || '', w.widget_type))}</p>` : ''}
        ${window.ScreentraCodeDraw && ScreentraCodeDraw.invertedWarning(p, w.widget_type) ? '<p class="tpl-field-help" style="color:#b45309;">Light-on-dark QR can fail on some scanners.</p>' : ''}` : ''}
      </div>`;
    } else if (w && S.current && S.current.type === 'hall_pass') {
      const p = w.props || {};
      extra = `<div data-mode-inspector>
        <label>Text <input id="insp-text" value="${esc(p.text || '')}"></label>
        <label>Prefix <input id="insp-prefix" value="${esc(p.prefix || '')}"></label>
        <label>Font size <input id="insp-size" type="number" value="${esc(p.font_size || 16)}"></label>
        <label><input id="insp-bold" type="checkbox" ${p.bold ? 'checked' : ''}> Bold</label>
        <label>Align <select id="insp-align"><option value="left" ${!p.align || p.align === 'left' ? 'selected' : ''}>left</option><option value="center" ${p.align === 'center' ? 'selected' : ''}>center</option><option value="right" ${p.align === 'right' ? 'selected' : ''}>right</option></select></label>
        <label>Built-in <select id="insp-built"><option value="">Static text</option>
          <option value="student" ${p.builtin_key === 'student' ? 'selected' : ''}>Student identifier</option>
          <option value="destination" ${p.builtin_key === 'destination' ? 'selected' : ''}>Destination</option>
          <option value="origin" ${p.builtin_key === 'origin' ? 'selected' : ''}>Origin room</option>
          <option value="departed" ${p.builtin_key === 'departed' ? 'selected' : ''}>Departure time</option>
          <option value="return_by" ${p.builtin_key === 'return_by' ? 'selected' : ''}>Return-by time</option>
          <option value="pass_id" ${p.builtin_key === 'pass_id' ? 'selected' : ''}>Pass ID</option>
          <option value="route_map" ${p.builtin_key === 'route_map' ? 'selected' : ''}>Route map</option>
        </select></label>
        ${w.widget_type === 'rectangle' ? `<label>Shape <select id="insp-shape"><option value="rectangle" ${(p.shape_mode || p.shape || 'rectangle') !== 'line' ? 'selected' : ''}>Rectangle</option><option value="line" ${(p.shape_mode === 'line' || p.shape === 'line') ? 'selected' : ''}>Line / Divider</option></select></label>
        ${(p.shape_mode === 'line' || p.shape === 'line') ? `<label>Orientation <select id="insp-line-orient"><option value="horizontal" ${(p.line_orientation || 'horizontal') === 'horizontal' ? 'selected' : ''}>Horizontal</option><option value="vertical" ${p.line_orientation === 'vertical' ? 'selected' : ''}>Vertical</option></select></label>
        <label>Thickness <input id="insp-line-thickness" type="number" min="1" max="100" value="${esc(p.line_thickness == null ? 3 : p.line_thickness)}"></label>
        <label>Color <input id="insp-line-color" type="color" value="${esc(p.color || '#000000')}"></label>` : ''}` : ''}
      </div>`;
    } else if (w && S.current && S.current.type === 'page') {
      const p = w.props || {};
      extra = `<div data-mode-inspector>
        <label>Label / text <input id="insp-text" value="${esc(p.content || p.text || p.label || '')}"></label>
        ${w.widget_type === 'rectangle' ? `<label>Shape <select id="insp-shape"><option value="rectangle" ${(p.shape_mode || p.shape || 'rectangle') !== 'line' ? 'selected' : ''}>Rectangle</option><option value="line" ${(p.shape_mode === 'line' || p.shape === 'line') ? 'selected' : ''}>Line / Divider</option></select></label>
        ${(p.shape_mode === 'line' || p.shape === 'line') ? `<label>Orientation <select id="insp-line-orient"><option value="horizontal" ${(p.line_orientation || 'horizontal') === 'horizontal' ? 'selected' : ''}>Horizontal</option><option value="vertical" ${p.line_orientation === 'vertical' ? 'selected' : ''}>Vertical</option></select></label>
        <label>Thickness <input id="insp-line-thickness" type="number" min="1" max="100" value="${esc(p.line_thickness == null ? 3 : p.line_thickness)}"></label>
        <label>Color <input id="insp-line-color" type="color" value="${esc(p.color || '#000000')}"></label>` : ''}` : ''}
        <p class="tpl-field-help">Table, field, print, and e-sign links stay empty until you re-bind them on the created layout.</p>
      </div>`;
    }
    const geomHost = document.createElement('div');
    box.innerHTML = '';
    S.host.inspector = geomHost;
    S.host._renderInspector();
    box.appendChild(geomHost);
    box.insertAdjacentHTML('beforeend', extra);
    bindInspectorFields();
    S._inspectorSel = selectedId;
    if (snap && schema && schema.restoreUi) schema.restoreUi(box, snap);
  }

  function bindInspectorFields() {
    const w = S.host && S.host.selected();
    if (!w) return;
    const apply = () => {
      const p = w.props || (w.props = {});
      const text = document.getElementById('insp-text');
      if (text) { p.text = text.value; p.content = text.value; if (p.label != null || S.current.type === 'page') p.label = text.value; }
      const prefix = document.getElementById('insp-prefix'); if (prefix) p.prefix = prefix.value;
      const suffix = document.getElementById('insp-suffix'); if (suffix) p.suffix = suffix.value;
      const size = document.getElementById('insp-size'); if (size) p.font_size = Number(size.value || (S.current && S.current.type === 'label' && window.ElementRegistry ? ElementRegistry.labelFontSize(w.widget_type) : 18));
      const bold = document.getElementById('insp-bold'); if (bold) p.bold = bold.checked;
      const autofit = document.getElementById('insp-autofit'); if (autofit) p.autofit = autofit.checked;
      const align = document.getElementById('insp-align'); if (align) p.align = align.value;
      const fmt = document.getElementById('insp-fmt'); if (fmt) p.format = fmt.value;
      const src = document.getElementById('insp-src'); if (src) { p.url = src.value; p.src = src.value; }
      const fill = document.getElementById('insp-fill'); if (fill) p.fill = fill.checked;
      const shapeSel = document.getElementById('insp-shape');
      if (shapeSel) {
        p.shape_mode = shapeSel.value === 'line' ? 'line' : 'rectangle';
        p.shape = p.shape_mode;
      }
      const lineOrient = document.getElementById('insp-line-orient'); if (lineOrient) p.line_orientation = lineOrient.value === 'vertical' ? 'vertical' : 'horizontal';
      const lineThickness = document.getElementById('insp-line-thickness'); if (lineThickness) p.line_thickness = Number(lineThickness.value || 3);
      const lineColor = document.getElementById('insp-line-color'); if (lineColor) p.color = lineColor.value;
      const symbology = document.getElementById('insp-symbology'); if (symbology) p.symbology = symbology.value;
      const color = document.getElementById('insp-color'); if (color) p.color = color.value;
      const bg = document.getElementById('insp-bg'); if (bg) p.background = bg.value;
      const trans = document.getElementById('insp-trans'); if (trans) p.transparent_bg = trans.checked;
      const ecc = document.getElementById('insp-ecc'); if (ecc) p.ecc = ecc.value;
      const quiet = document.getElementById('insp-quiet'); if (quiet) p.quiet_zone = quiet.checked;
      const quietSize = document.getElementById('insp-quiet-size'); if (quietSize) p.quiet_zone_size = Number(quietSize.value || 4);
      const logo = document.getElementById('insp-logo'); if (logo) p.logo_url = logo.value;
      const logoSize = document.getElementById('insp-logo-size'); if (logoSize) p.logo_size = Math.min(0.22, Number(logoSize.value || 0.18));
      if (p.logo_url && (p.symbology || 'qr') === 'qr') p.ecc = 'H';
      if (S.host && window.ScreentraCodeDraw && ScreentraCodeDraw.isCodeType(w.widget_type || w.type)) {
        S.host._fitCodeWidget(w, true);
      }
      const prevSource = p.source || 'static';
      const sourceSel = document.getElementById('insp-source'); if (sourceSel) p.source = sourceSel.value;
      if (S.current && S.current.type === 'hall_pass') {
        const built = document.getElementById('insp-built');
        if (built && built.value) { p.source = 'builtin'; p.builtin_key = built.value; }
        else { p.source = 'static'; }
        if (S.current.idle) S.current.hall.idle_widgets = S.host.getWidgets();
        else S.current.hall.widgets = S.host.getWidgets();
      }
      if (S.current && S.current.type === 'label') {
        const field = document.getElementById('insp-field');
        const built = document.getElementById('insp-built');
        if (p.source === 'field' && field && field.value) {
          p.field_id = field.value;
          p.field_key = field.options[field.selectedIndex].dataset.key;
          p.builtin_key = '';
        } else if (p.source === 'builtin' && built && built.value) {
          p.builtin_key = built.value;
          p.field_id = '';
          p.field_key = '';
        } else if (p.source === 'static' || !p.source) {
          p.source = 'static';
          p.field_id = '';
          p.field_key = '';
          p.builtin_key = '';
        }
        S.current.label.widgets = S.host.getWidgets();
        S.current.label.bindings = window.ElementRegistry ? ElementRegistry.bindingsFromWidgets(S.current.label.widgets) : (S.current.label.bindings || []);
      }
      S.dirty = true;
      S.host.render();
      if (sourceSel && (p.source || 'static') !== prevSource) renderModeInspector();
    };
    ['insp-text', 'insp-prefix', 'insp-suffix', 'insp-size', 'insp-bold', 'insp-autofit', 'insp-align', 'insp-fmt', 'insp-source', 'insp-field', 'insp-built', 'insp-src', 'insp-fill', 'insp-shape', 'insp-line-orient', 'insp-line-thickness', 'insp-line-color', 'insp-symbology', 'insp-color', 'insp-bg', 'insp-trans', 'insp-ecc', 'insp-quiet', 'insp-quiet-size', 'insp-logo', 'insp-logo-size'].forEach((id) => {
      const el = document.getElementById(id); if (el) el.onchange = apply;
    });
    const shapeSel = document.getElementById('insp-shape');
    if (shapeSel) shapeSel.onchange = () => { apply(); renderModeInspector(); };
  }

  function bindPalette() {
    document.querySelectorAll('#templates-palette [data-add]').forEach((btn) => {
      btn.onclick = () => {
        const type = btn.dataset.add;
        const labelMode = S.current && S.current.type === 'label';
        const defaults = window.ElementRegistry ? ElementRegistry.defaultProps(type, labelMode ? 'label' : undefined) : { text: type === 'text' ? 'Text' : '', font_size: labelMode ? 21 : 18, bold: labelMode };
        const base = labelMode ? { label: type } : { label: type, font_size: 18 };
        const lineLike = type === 'line' || type === 'divider' || type === 'rule' || type === 'separator' || defaults.shape_mode === 'line';
        const widgetType = lineLike ? 'rectangle' : type;
        S.host.addWidget({ id: 'w-' + Date.now(), widget_type: widgetType, x: 8, y: 8, w: type === 'code' || type === 'qr' || type === 'barcode' ? 28 : 30, h: lineLike ? 4 : (type === 'code' || type === 'qr' ? 22 : 12), z: (S.host.widgets.length + 1), props: Object.assign(base, defaults, lineLike ? { shape_mode: 'line', shape: 'line', line_orientation: defaults.line_orientation || 'horizontal', line_thickness: defaults.line_thickness == null ? 3 : defaults.line_thickness } : {}) });
      };
    });
  }

  function bindSharedChrome() {
    const undo = document.getElementById('templates-undo'); if (undo) undo.onclick = () => S.host && S.host.undo();
    const redo = document.getElementById('templates-redo'); if (redo) redo.onclick = () => S.host && S.host.redo();
    const save = document.getElementById('templates-save'); if (save) save.onclick = saveCurrentSafe;
    const dup = document.getElementById('templates-dup'); if (dup) dup.onclick = duplicateCurrent;
    const del = document.getElementById('templates-del'); if (del) del.onclick = deleteCurrent;
    const create = document.getElementById('templates-create-layout'); if (create) create.onclick = createLayout;
  }

  function bindLabelTools() {
    const size = document.getElementById('templates-label-size');
    if (size) size.onchange = () => { S.current.label.size_id = size.value; S.dirty = true; applyLabelCanvas(); };
    const table = document.getElementById('templates-label-table');
    if (table) table.onchange = async () => { S.current.label.table_id = table.value; await saveCurrent(); await openLabel(S.current.id); };
    const rot = document.getElementById('templates-label-rot');
    if (rot) rot.onchange = () => { S.current.label.rotation = Number(rot.value); S.dirty = true; applyLabelCanvas(); };
    const mono = document.getElementById('templates-label-mono');
    if (mono) mono.onchange = () => {
      S.current.label.monochrome_preview = mono.checked;
      S.dirty = true;
      if (app() && app()._renderTemplateCanvas) app()._renderTemplateCanvas();
    };
    const snapSafe = document.getElementById('templates-label-snap-safe');
    if (snapSafe) snapSafe.onchange = () => {
      if (!S.current || S.current.type !== 'label') return;
      writeLabelSnapToSafeArea(S.current.label, snapSafe.checked);
      S.dirty = true;
      if (app() && app().setLabelSnapToSafeArea) app().setLabelSnapToSafeArea(snapSafe.checked);
    };
    const preview = document.getElementById('templates-label-preview');
    if (preview) preview.onclick = previewLabel;
    const rollback = document.getElementById('templates-label-rollback');
    if (rollback) rollback.onclick = async () => {
      if (!S.current || S.current.type !== 'label') return;
      await api('PATCH', '/api/label-templates/' + encodeURIComponent(S.current.id), { rollback_legacy: true });
      await openLabel(S.current.id);
    };
  }

  function assertCodeWidgets(widgets) {
    if (!window.ScreentraCodeDraw) return;
    (widgets || []).forEach((w) => {
      const type = w.widget_type || w.type;
      if (type !== 'code' && type !== 'qr' && type !== 'barcode') return;
      const props = w.props || {};
      const payload = window.ElementRegistry ? ElementRegistry.displayText(props) : (props.text || '');
      const size = currentLabelSize();
      const mono = !(window.ScreentraCodeDraw.labelPrintsColor && ScreentraCodeDraw.labelPrintsColor(size));
      const err = ScreentraCodeDraw.validateProps(props, payload, type, { monochrome: !!mono });
      if (err) throw new Error(err);
    });
  }

  async function saveCurrent() {
    if (!S.current) return;
    const name = document.getElementById('templates-doc-name').value.trim() || S.current.name;
    if (S.host) assertCodeWidgets(S.host.getWidgets());
    if (S.current.type === 'page') {
      const layout = Object.assign({}, S.current.layout, { id: S.current.id, name, widgets: S.host.getWidgets() });
      await api('PATCH', '/api/templates/' + encodeURIComponent(S.current.id), { name, layout });
    } else if (S.current.type === 'label') {
      const label = S.current.label;
      const widgets = (app() && app().collectLabelVisualWidgets) ? app().collectLabelVisualWidgets() : (label.widgets || []);
      const saveName = (document.getElementById('tpl-name') && document.getElementById('tpl-name').value.trim()) || name;
      await api('PATCH', '/api/label-templates/' + encodeURIComponent(S.current.id), {
        name: saveName, table_id: label.table_id, size_id: document.getElementById('templates-label-size').value,
        rotation: Number(document.getElementById('templates-label-rot').value),
        monochrome_preview: document.getElementById('templates-label-mono').checked,
        widgets,
        bindings: window.ElementRegistry ? ElementRegistry.bindingsFromWidgets(widgets) : (label.bindings || []),
        options: (window.LabelSafeSnap
          ? LabelSafeSnap.writeSnapToSafeArea(label.options, document.getElementById('templates-label-snap-safe') ? document.getElementById('templates-label-snap-safe').checked : readLabelSnapToSafeArea(label))
          : Object.assign({}, label.options || {}, { snap_to_safe_area: document.getElementById('templates-label-snap-safe') ? document.getElementById('templates-label-snap-safe').checked : true })),
      });
    } else if (S.current.type === 'hall_pass') {
      const hall = S.current.hall;
      if (S.current.idle) hall.idle_widgets = S.host.getWidgets();
      else hall.widgets = S.host.getWidgets();
      await api('PUT', '/api/hall-pass/templates/' + encodeURIComponent(S.current.id), {
        name,
        preset: document.getElementById('templates-hall-preset').value,
        width: Number(document.getElementById('templates-hall-w').value),
        height: Number(document.getElementById('templates-hall-h').value),
        color_mode: document.getElementById('templates-hall-color').value,
        dither: document.getElementById('templates-hall-dither').checked,
        identifier_mode: document.getElementById('templates-hall-id').value,
        show_qr: document.getElementById('templates-hall-qr').checked,
        widgets: hall.widgets, idle_widgets: hall.idle_widgets,
      });
    }
    S.dirty = false;
    if (S.host) S.host.markSaved();
    await refreshList();
  }

  async function saveCurrentSafe() {
    try { await saveCurrent(); }
    catch (e) {
      const status = document.getElementById('templates-save-status');
      if (status) status.textContent = e.message || 'Save failed';
      alert(e.message || 'Save failed');
    }
  }

  async function duplicateCurrent() {
    if (!S.current) return;
    if (S.current.type === 'page') {
      const copy = await api('POST', '/api/templates/' + encodeURIComponent(S.current.id) + '/duplicate', {});
      await refreshList(); await openItem('page', copy.id);
    } else if (S.current.type === 'label') {
      const copy = await api('POST', '/api/label-templates/' + encodeURIComponent(S.current.id) + '/duplicate', {});
      await refreshList(); await openItem('label', copy.layout_id);
    }
  }

  async function deleteCurrent() {
    if (!S.current || !confirm('Delete this template?')) return;
    if (S.current.type === 'page') await api('DELETE', '/api/templates/' + encodeURIComponent(S.current.id));
    if (S.current.type === 'label') await api('DELETE', '/api/label-templates/' + encodeURIComponent(S.current.id));
    if (S.current.type === 'hall_pass') await api('DELETE', '/api/hall-pass/templates/' + encodeURIComponent(S.current.id));
    S.current = null;
    await refreshList();
  }

  async function createLayout() {
    if (!S.current || S.current.type !== 'page') return;
    const layout = await api('POST', '/api/templates/' + encodeURIComponent(S.current.id) + '/create-layout', {});
    alert('Created layout “' + layout.name + '”. Re-bind any table or print actions in the Layout Editor.');
  }

  async function previewLabel() {
    await saveCurrent();
    const size = currentLabelSize();
    const office = size.kind === 'page' || size.kind === 'sheet';
    const res = await api('POST', '/api/label-templates/' + S.current.id + '/preview', {
      sample: true,
      start_index: office && size.kind === 'sheet' ? (Number(S.sheetStart) || 0) : 0,
      copies: 1,
    }, true);
    const blob = await res.blob();
    const url = URL.createObjectURL(blob);
    const box = document.getElementById('templates-preview-box');
    const mono = document.getElementById('templates-label-mono').checked;
    box.innerHTML = `<div>${office ? 'Server page preview' : 'Server 1-bit preview'}</div><img alt="Label preview" src="${url}" style="image-rendering:pixelated;max-width:100%;max-height:70vh;background:#fff;${mono ? 'filter:grayscale(1) contrast(1.2);' : ''}">`;
    box.scrollIntoView({ block: 'nearest' });
  }

  async function createNew(kind) {
    if (kind === 'widget') {
      showWidgetEditor(true);
      if (app()) app().openTemplateEditor(null);
      return;
    }
    if (kind === 'page-signage' || kind === 'page-interactive') {
      const interactive = kind === 'page-interactive';
      const layout = { id: 'page-' + Date.now(), name: interactive ? 'Interactive page' : 'Signage page', interactive, canvas_orientation: 'landscape', page_type: interactive ? 'interactive' : 'single', timing_mode: 'global', duration: 15, widgets: [], kind: interactive ? 'interactive' : 'signage' };
      const created = await api('POST', '/api/templates', { name: layout.name, category: 'page_template', layout });
      await refreshList();
      await openItem('page', created.id);
      return;
    }
    if (kind === 'label') {
      const t = await api('POST', '/api/label-templates', { name: 'New label', size_id: 'dk-1201', widgets: [{ id: 'title-' + Date.now(), widget_type: 'text', x: 5, y: 5, w: 90, h: 12, z: 1, props: { text: 'VISITOR', font_size: 25, align: 'center', bold: true } }] });
      await refreshList();
      await openItem('label', t.layout_id);
      return;
    }
    if (kind === 'hall-pass') {
      const t = await api('POST', '/api/hall-pass/templates', { name: 'E-Paper Hall Pass', preset: 'santek_se0420c1', identifier_mode: 'first_last_initial' });
      await refreshList();
      await openItem('hall_pass', t.id);
      return;
    }
  }

  function setTab(tab) {
    S.tab = tab;
    document.querySelectorAll('#templates-tabs [data-tab]').forEach((btn) => btn.classList.toggle('active', btn.dataset.tab === tab));
    const filter = document.getElementById('tpl-page-filter');
    if (filter) filter.style.display = tab === 'widget' || tab === 'all' ? '' : 'none';
    syncWidgetPalette();
    renderList();
  }

  function bindShell() {
    const page = pageRoot();
    if (!page || page.dataset.templatesBound === '1') return;
    page.dataset.templatesBound = '1';
    document.querySelectorAll('#templates-tabs [data-tab]').forEach((btn) => { btn.onclick = () => setTab(btn.dataset.tab); });
    const search = document.getElementById('templates-search');
    if (search) search.oninput = () => { S.search = search.value.toLowerCase(); renderList(); };
    const filter = document.getElementById('tpl-page-filter');
    if (filter) filter.onchange = () => { S.widgetType = filter.value; renderList(); };
    const toggle = document.getElementById('tpl-new-toggle');
    const menu = document.getElementById('tpl-new-menu');
    if (toggle && menu) {
      toggle.onclick = (e) => { e.stopPropagation(); menu.classList.toggle('open'); };
      menu.querySelectorAll('[data-new]').forEach((btn) => { btn.onclick = () => { menu.classList.remove('open'); createNew(btn.dataset.new); }; });
    }
  }

  async function load(tab) {
    ensureShell();
    bindShell();
    if (tab) setTab(tab);
    if (app() && (S.tab === 'widget' || S.tab === 'all' || !S.tab)) {
      await app().loadWidgetTemplatesPage();
    }
    await refreshList();
  }

  function openLabelTab() { return load('label'); }

  function markLabelDirty() {
    if (!S.current || S.current.type !== 'label') return;
    S.dirty = true;
    S.current.label.widgets = (app() && app().collectLabelVisualWidgets) ? app().collectLabelVisualWidgets() : S.current.label.widgets;
  }

  function labelFields() { return S.fields || []; }

  window.TemplatesPage = { load, openLabelTab, setTab, openItem, mountWidgetCanvas, refreshList, refreshHallPassGate, markLabelDirty, labelFields, labelSizes: () => S.sizes.slice(), saveCurrentSafe, deleteCurrent };
})();
