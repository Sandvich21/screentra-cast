/* Interactive data tables: spreadsheet-style designer + records viewer.
 * Talks to /api/data/*. Field keys never change after creation: renaming
 * edits the label, deleting hides (restorable), a type change goes through a
 * conversion preview and keeps the old values in the hidden original field. */
(function () {
  'use strict';
  const esc = (v) => String(v == null ? '' : v).replace(/[&<>"'`]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;', '`': '&#96;' })[c]);
  const TYPE_LABELS = { text: 'Text', long_text: 'Long text', integer: 'Whole number', number: 'Number', bool: 'Yes / No', date: 'Date', datetime: 'Date & time', email: 'Email', phone: 'Phone', select: 'Choice', multiselect: 'Multiple choice', directory_person: 'Directory search box' };
  const TYPE_ICONS = { text: 'Aa', long_text: '¶', integer: '#', number: '1.5', bool: '☑', date: '📅', datetime: '🕑', email: '@', phone: '☎', select: '◉', multiselect: '☰', directory_person: '👤' };
  const typeLabel = (t) => TYPE_LABELS[t] || t;

  async function api(method, url, body) {
    const init = { method, headers: {} };
    if (body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
    const res = await fetch(url, init);
    let data = null;
    const text = await res.text();
    try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!res.ok) {
      const err = new Error((data && (data.error || data.message)) || `Request failed (HTTP ${res.status})`);
      err.status = res.status; err.data = data;
      throw err;
    }
    return data;
  }

  function fmtTime(s) {
    if (!s) return '';
    const d = new Date(s);
    if (isNaN(d)) return esc(s);
    return d.toLocaleString(undefined, { year: 'numeric', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
  }

  function fmtValue(v, field) {
    if (v == null || v === '') return '<span class="dt-empty">—</span>';
    if (Array.isArray(v)) return v.map((x) => `<span class="dt-chip">${esc(x)}</span>`).join(' ');
    if (typeof v === 'boolean') return v ? '✓ Yes' : '✗ No';
    if (typeof v === 'object') return esc(JSON.stringify(v));
    if (field && field.type === 'datetime') return fmtTime(v);
    return esc(v);
  }

  const DT = {
    state: { tables: [], templates: [], fieldTypes: Object.keys(TYPE_LABELS), current: null, records: [], next: null, q: '', showHidden: false, tab: 'records', selected: new Set() },
    root() { return document.getElementById('data-tables-root'); },

    toast(msg, kind) {
      let box = document.getElementById('dt-toast');
      if (!box) { box = document.createElement('div'); box.id = 'dt-toast'; document.body.appendChild(box); }
      box.className = 'dt-toast ' + (kind || 'ok');
      box.textContent = msg;
      box.style.display = 'block';
      clearTimeout(this._toastTimer);
      this._toastTimer = setTimeout(() => { box.style.display = 'none'; }, 4500);
    },

    async load() {
      const root = this.root();
      if (!root) return;
      if (this.state.current) return this.openTable(this.state.current.table.id);
      root.innerHTML = '<div class="dt-loading">Loading tables…</div>';
      try {
        const [list, templates] = await Promise.all([api('GET', '/api/data/tables'), api('GET', '/api/data/templates')]);
        this.state.tables = list.tables || [];
        this.state.fieldTypes = list.field_types || this.state.fieldTypes;
        this.state.templates = Array.isArray(templates) ? templates : (templates.templates || []);
        this.renderList();
      } catch (e) {
        root.innerHTML = `<div class="dt-error">Could not load data tables: ${esc(e.message)}</div>`;
      }
    },

    renderList() {
      const root = this.root();
      const tables = this.state.tables;
      const active = tables.filter((t) => !t.archived_at);
      const archived = tables.filter((t) => t.archived_at);
      const row = (t) => `
        <tr data-table-id="${esc(t.id)}" class="dt-table-row">
          <td><strong>${esc(t.name)}</strong>${t.source === 'legacy' ? ' <span class="dt-badge dt-badge-legacy">Imported</span>' : ''}${t.archived_at ? ' <span class="dt-badge">Archived</span>' : ''}<div class="dt-sub">${esc(t.description || '')}</div></td>
          <td class="dt-num">${Number(t.record_count || 0).toLocaleString()}</td>
          <td class="dt-num">v${esc(t.schema_version)}</td>
          <td>${fmtTime(t.updated_at)}</td>
        </tr>`;
      root.innerHTML = `
        <div class="dt-toolbar">
          <div><h2 class="dt-title">🗂 Data tables</h2><div class="dt-sub">Tables that your interactive layouts save into. Every record remembers the layout revision and table version it was collected with.</div></div>
          <div class="dt-actions"><button class="btn btn-secondary" id="dt-refresh">↻ Refresh</button><button class="btn btn-primary" id="dt-new">＋ New table</button></div>
        </div>
        ${active.length ? '' : '<div class="dt-emptystate"><div class="dt-emptystate-icon">🗂</div><h3>No data tables yet</h3><p>Start from a template (visitor sign-in, contact form, survey, event check-in) or a blank table, then bind a form layout to it.</p><button class="btn btn-primary" id="dt-new-empty">＋ New table</button></div>'}
        ${active.length ? `<table class="dt-list"><thead><tr><th>Table</th><th class="dt-num">Records</th><th class="dt-num">Version</th><th>Updated</th></tr></thead><tbody>${active.map(row).join('')}</tbody></table>` : ''}
        ${archived.length ? `<details class="dt-archived"><summary>Archived (${archived.length})</summary><table class="dt-list"><tbody>${archived.map(row).join('')}</tbody></table></details>` : ''}`;
      root.querySelector('#dt-refresh').onclick = () => this.load();
      root.querySelector('#dt-new').onclick = () => this.showNewTable();
      const empty = root.querySelector('#dt-new-empty');
      if (empty) empty.onclick = () => this.showNewTable();
      root.querySelectorAll('.dt-table-row').forEach((tr) => { tr.onclick = () => this.openTable(tr.dataset.tableId); });
    },

    modal(html, onReady) {
      const overlay = document.createElement('div');
      overlay.className = 'dt-modal-overlay';
      overlay.innerHTML = `<div class="dt-modal" role="dialog" aria-modal="true">${html}</div>`;
      document.body.appendChild(overlay);
      const close = () => overlay.remove();
      overlay.addEventListener('click', (e) => { if (e.target === overlay) close(); });
      overlay.querySelectorAll('[data-dt-close]').forEach((b) => { b.onclick = close; });
      if (onReady) onReady(overlay.querySelector('.dt-modal'), close);
      return close;
    },

    showNewTable() {
      const templates = this.state.templates;
      const cards = [{ id: '', name: 'Blank table', description: 'Start empty and add your own fields.', fields: [] }].concat(templates);
      this.modal(`
        <h3>New data table</h3>
        <label class="dt-label">Name<input id="dt-new-name" class="dt-input" maxlength="120" placeholder="e.g. Lobby visitors"></label>
        <div class="dt-label">Start from</div>
        <div class="dt-templates">${cards.map((t, i) => `
          <button type="button" class="dt-template${i === 1 || (i === 0 && cards.length === 1) ? ' selected' : ''}" data-template="${esc(t.id)}">
            <strong>${esc(t.name)}</strong><span>${esc(t.description || '')}</span>
            <small>${(t.fields || []).map((f) => esc(f.label)).join(' · ') || 'No fields yet'}</small>
          </button>`).join('')}</div>
        <div class="dt-modal-actions"><button class="btn btn-secondary" data-dt-close>Cancel</button><button class="btn btn-primary" id="dt-create">Create table</button></div>`,
      (box, close) => {
        box.querySelectorAll('.dt-template').forEach((b) => {
          b.onclick = () => { box.querySelectorAll('.dt-template').forEach((x) => x.classList.remove('selected')); b.classList.add('selected'); };
        });
        box.querySelector('#dt-new-name').focus();
        box.querySelector('#dt-create').onclick = async () => {
          const template = (box.querySelector('.dt-template.selected') || {}).dataset?.template || '';
          const name = box.querySelector('#dt-new-name').value.trim();
          if (!template && !name) { this.toast('Give the blank table a name', 'err'); return; }
          try {
            const res = await api('POST', '/api/data/tables', template ? { template, name: name || undefined } : { name, fields: [] });
            close();
            this.toast(`Created “${res.table.name}”`);
            this.openTable(res.table.id);
          } catch (e) { this.toast(e.message, 'err'); }
        };
      });
    },

    async openTable(id) {
      const root = this.root();
      try {
        const detail = await api('GET', `/api/data/tables/${encodeURIComponent(id)}`);
        this.state.current = detail;
        this.state.selected = new Set();
        this.state.records = []; this.state.next = null;
        this.renderTable();
        if (this.state.tab === 'history') this.loadHistory(); else await this.loadRecords(true);
      } catch (e) {
        this.state.current = null;
        root.innerHTML = `<div class="dt-error">Could not open the table: ${esc(e.message)} <button class="btn btn-secondary" id="dt-back">Back</button></div>`;
        root.querySelector('#dt-back').onclick = () => this.load();
      }
    },

    fields(includeHidden) {
      const all = (this.state.current && this.state.current.fields) || [];
      return all.filter((f) => includeHidden || f.hidden_in_version == null).sort((a, b) => a.position - b.position);
    },

    renderTable() {
      const root = this.root();
      const { table, used_by: usedBy = [], record_count: count = 0, unmatched = [] } = this.state.current;
      const hidden = this.fields(true).filter((f) => f.hidden_in_version != null);
      const layouts = [];
      usedBy.forEach((u) => { if (!layouts.find((l) => l.layout_id === u.layout_id)) layouts.push(u); });
      root.innerHTML = `
        <div class="dt-toolbar">
          <div>
            <button class="dt-link" id="dt-back">← All tables</button>
            <h2 class="dt-title">${esc(table.name)} <button class="dt-icon-btn" id="dt-rename" title="Rename table">✎</button>${table.source === 'legacy' ? ' <span class="dt-badge dt-badge-legacy">Imported</span>' : ''}${table.archived_at ? ' <span class="dt-badge">Archived</span>' : ''}</h2>
            <div class="dt-meta">
              <span>${Number(count).toLocaleString()} record${count === 1 ? '' : 's'}</span>
              <span>Table version v${esc(table.schema_version)}</span>
              <span class="dt-usedby">Used by: ${layouts.length ? layouts.map((l) => `<span class="dt-chip" title="${esc(l.layout_id)}">${esc(l.layout_name || l.layout_id)}</span>`).join(' ') : '<em>no layouts yet</em>'}</span>
            </div>
          </div>
          <div class="dt-actions">
            <button class="btn btn-secondary" id="dt-form-layout" title="Make a ready-to-publish kiosk form layout bound to this table">🧾 Create form layout</button>
            <button class="btn btn-secondary" id="dt-export">⬇ Export CSV</button>
            ${table.archived_at ? '<button class="btn btn-secondary" id="dt-restore-table">Restore table</button>' : '<button class="btn btn-secondary" id="dt-archive">Archive</button>'}
          </div>
        </div>
        <div class="dt-tabs">
          <button class="dt-tab${this.state.tab === 'records' ? ' active' : ''}" data-tab="records">Records & fields</button>
          <button class="dt-tab${this.state.tab === 'history' ? ' active' : ''}" data-tab="history">History</button>
        </div>
        <div class="dt-strip">
          ${unmatched.length ? `<button class="dt-pill dt-pill-new" id="dt-unmatched">✨ New data (${unmatched.length}) — fields the form sent that the table doesn't have yet</button>` : ''}
          ${hidden.length ? `<button class="dt-pill" id="dt-hidden-toggle">${this.state.showHidden ? 'Hide' : 'Show'} ${hidden.length} hidden field${hidden.length === 1 ? '' : 's'}</button>` : ''}
          <input class="dt-input dt-search" id="dt-search" placeholder="Search records…" value="${esc(this.state.q)}">
          <button class="btn btn-secondary btn-sm" id="dt-delete-selected" disabled>Delete selected</button>
        </div>
        <div class="dt-body"><div class="dt-grid-wrap" id="dt-grid-wrap"></div><aside class="dt-panel" id="dt-panel" hidden></aside></div>`;
      root.querySelector('#dt-back').onclick = () => { this.state.current = null; this.state.tab = 'records'; this.load(); };
      root.querySelector('#dt-rename').onclick = () => this.renameTable();
      root.querySelector('#dt-form-layout').onclick = () => this.createFormLayout();
      root.querySelector('#dt-export').onclick = () => this.exportCsv();
      const archive = root.querySelector('#dt-archive');
      if (archive) archive.onclick = () => this.archiveTable(true);
      const restore = root.querySelector('#dt-restore-table');
      if (restore) restore.onclick = () => this.archiveTable(false);
      root.querySelectorAll('.dt-tab').forEach((b) => { b.onclick = () => { this.state.tab = b.dataset.tab; this.renderTable(); if (b.dataset.tab === 'history') this.loadHistory(); else this.loadRecords(true); }; });
      const un = root.querySelector('#dt-unmatched');
      if (un) un.onclick = () => this.showUnmatched();
      const ht = root.querySelector('#dt-hidden-toggle');
      if (ht) ht.onclick = () => { this.state.showHidden = !this.state.showHidden; this.renderTable(); this.renderGrid(); };
      const search = root.querySelector('#dt-search');
      search.onkeydown = (e) => { if (e.key === 'Enter') { this.state.q = search.value.trim(); this.loadRecords(true); } };
      root.querySelector('#dt-delete-selected').onclick = () => this.deleteSelected();
      if (this.state.tab === 'history') root.querySelector('.dt-strip').style.display = 'none';
    },

    async loadRecords(reset) {
      const t = this.state.current.table;
      const params = new URLSearchParams({ limit: '100' });
      if (this.state.q) params.set('q', this.state.q);
      if (!reset && this.state.next) params.set('before', this.state.next);
      try {
        const res = await api('GET', `/api/data/tables/${encodeURIComponent(t.id)}/records?${params}`);
        this.state.records = reset ? res.records : this.state.records.concat(res.records);
        this.state.next = res.next;
        this.state.piiMasked = res.pii_masked;
        this.renderGrid();
      } catch (e) {
        const wrap = document.getElementById('dt-grid-wrap');
        if (wrap) wrap.innerHTML = `<div class="dt-error">${esc(e.message)}</div>`;
      }
    },

    renderGrid() {
      const wrap = document.getElementById('dt-grid-wrap');
      if (!wrap) return;
      const fields = this.fields(this.state.showHidden);
      const records = this.state.records;
      const hasExtras = records.some((r) => r.extras && Object.keys(r.extras).length);
      const head = fields.map((f) => `
        <th class="dt-col${f.hidden_in_version != null ? ' dt-col-hidden' : ''}" data-field-id="${esc(f.id)}" title="Click to edit · stored as ${esc(f.key)}">
          <span class="dt-type">${esc(TYPE_ICONS[f.type] || '?')}</span> ${esc(f.label)}
          ${f.required ? '<span class="dt-flag" title="Required">*</span>' : ''}${f.unique ? '<span class="dt-flag" title="Unique">U</span>' : ''}${f.pii ? '<span class="dt-flag" title="Personal data">PII</span>' : ''}
          ${f.hidden_in_version != null ? '<span class="dt-flag">hidden</span>' : ''}
        </th>`).join('');
      const body = records.map((r) => `
        <tr data-record-id="${esc(r.id)}">
          <td class="dt-check"><input type="checkbox" data-select="${esc(r.id)}" ${this.state.selected.has(r.id) ? 'checked' : ''}></td>
          ${fields.map((f) => `<td>${fmtValue(r.values ? r.values[f.key] : undefined, f)}</td>`).join('')}
          ${hasExtras ? `<td class="dt-extras">${r.extras && Object.keys(r.extras).length ? Object.entries(r.extras).map(([k, v]) => `<span class="dt-chip dt-chip-new" title="Not a field yet">${esc(k)}: ${esc(Array.isArray(v) ? v.join(', ') : (typeof v === 'object' && v !== null ? JSON.stringify(v) : v))}</span>`).join(' ') : ''}</td>` : ''}
          <td class="dt-metacell">${fmtTime(r.collected_at)}</td>
          <td class="dt-metacell">${r.layout_revision != null ? 'rev ' + esc(r.layout_revision) : '—'} · v${esc(r.schema_version)}</td>
          <td class="dt-metacell">${esc(r.client_id || '')}${r.verified ? '' : ' <span class="dt-flag" title="Sent without a player credential (legacy)">unverified</span>'}</td>
        </tr>`).join('');
      wrap.innerHTML = `
        <table class="dt-grid">
          <thead><tr><th class="dt-check"></th>${head}
            <th class="dt-col dt-col-add" id="dt-add-field" title="Add a field">＋</th>
            ${hasExtras ? '<th class="dt-col dt-col-new">✨ New data</th>' : ''}
            <th class="dt-metacol">Collected</th><th class="dt-metacol">Layout / table version</th><th class="dt-metacol">Player</th></tr></thead>
          <tbody>${body || `<tr><td colspan="${fields.length + 6}" class="dt-empty-row">No records yet. Bind a form layout to this table and publish it — submissions will appear here.</td></tr>`}</tbody>
        </table>
        ${this.state.piiMasked ? '<div class="dt-note">Personal data is masked for your role.</div>' : ''}
        ${this.state.next ? '<button class="btn btn-secondary" id="dt-more">Load more</button>' : ''}`;
      wrap.querySelectorAll('th[data-field-id]').forEach((th) => { th.onclick = () => this.editField(th.dataset.fieldId); });
      wrap.querySelector('#dt-add-field').onclick = () => this.editField(null);
      const more = wrap.querySelector('#dt-more');
      if (more) more.onclick = () => this.loadRecords(false);
      wrap.querySelectorAll('[data-select]').forEach((cb) => {
        cb.onchange = () => { if (cb.checked) this.state.selected.add(cb.dataset.select); else this.state.selected.delete(cb.dataset.select); this.updateDeleteButton(); };
      });
      this.updateDeleteButton();
    },

    updateDeleteButton() {
      const b = document.getElementById('dt-delete-selected');
      if (b) { b.disabled = !this.state.selected.size; b.textContent = this.state.selected.size ? `Delete ${this.state.selected.size} selected` : 'Delete selected'; }
    },

    panel(html) {
      const p = document.getElementById('dt-panel');
      p.hidden = false;
      p.innerHTML = `<button class="dt-icon-btn dt-panel-close" title="Close">✕</button>${html}`;
      p.querySelector('.dt-panel-close').onclick = () => { p.hidden = true; p.innerHTML = ''; };
      return p;
    },

    optionsText(f) { return ((f && f.config && f.config.options) || []).join('\n'); },

    editField(fieldId) {
      const f = fieldId ? this.fields(true).find((x) => x.id === fieldId) : null;
      const isNew = !f;
      const types = this.state.fieldTypes;
      const p = this.panel(`
        <h3>${isNew ? 'Add a field' : 'Edit field'}</h3>
        <label class="dt-label">Label<input class="dt-input" id="dtf-label" maxlength="120" value="${esc(f ? f.label : '')}" placeholder="e.g. Company"></label>
        ${f ? `<div class="dt-sub">Stored as <code>${esc(f.key)}</code> — this never changes, so renaming is always safe.</div>` : ''}
        <label class="dt-label">Type<select class="dt-input" id="dtf-type">${types.map((t) => `<option value="${esc(t)}" ${(f ? f.type : 'text') === t ? 'selected' : ''}>${esc(typeLabel(t))}</option>`).join('')}</select></label>
        <div id="dtf-convert"></div>
        <label class="dt-label dtf-options" style="${['select', 'multiselect'].includes(f ? f.type : 'text') ? '' : 'display:none;'}">Choices (one per line)<textarea class="dt-input" id="dtf-options" rows="5">${esc(this.optionsText(f))}</textarea></label>
        <div class="dtf-directory" style="${(f ? f.type : 'text') === 'directory_person' ? '' : 'display:none;'}">
          <p class="dt-sub">On the kiosk, suggestions appear only after a few characters. The full staff list is never shown. Set this up under Google Workspace.</p>
          <label class="dt-check-label"><input type="checkbox" id="dtf-dir-email" ${f && f.config && f.config.include_email ? 'checked' : ''}> Store email on this name</label>
          <label class="dt-label">Suggestions from<select class="dt-input" id="dtf-dir-sources"><option value="directory" ${(f && f.config && f.config.sources) === 'directory' || !(f && f.config && f.config.sources) ? 'selected' : ''}>Google directory</option><option value="open" ${f && f.config && f.config.sources === 'open' ? 'selected' : ''}>Today's open entries</option><option value="both" ${f && f.config && f.config.sources === 'both' ? 'selected' : ''}>Directory and open entries</option></select></label>
          <label class="dt-label">Sign-in table id (blank = this table)<input class="dt-input" id="dtf-dir-table" value="${esc(f && f.config && f.config.open_table_id || '')}"></label>
          <label class="dt-label">Name field key on that form<input class="dt-input" id="dtf-dir-namekey" value="${esc(f && f.config && f.config.open_name_key || '')}" placeholder="full_name"></label>
          <label class="dt-check-label"><input type="checkbox" id="dtf-dir-close" ${!(f && f.config) || f.config.close_open !== false ? 'checked' : ''}> Close that entry when this form is submitted</label>
          <label class="dt-label">Characters before suggestions<select class="dt-input" id="dtf-dir-min"><option value="2" ${!f || !f.config || String(f.config.min_chars || 2) === '2' ? 'selected' : ''}>2</option><option value="3" ${f && f.config && String(f.config.min_chars) === '3' ? 'selected' : ''}>3</option></select></label>
          <label class="dt-label">Department filter (optional)<input class="dt-input" id="dtf-dir-dept" value="${esc(f && f.config && f.config.department || '')}" placeholder="Engineering"></label>
          <label class="dt-label">Org unit filter (optional)<input class="dt-input" id="dtf-dir-ou" value="${esc(f && f.config && f.config.org_unit || '')}" placeholder="/Engineering"></label>
        </div>
        <label class="dt-label dtf-fill" style="${['text', 'long_text', 'email'].includes(f ? f.type : 'text') ? '' : 'display:none;'}">Fill from directory<select class="dt-input" id="dtf-fill"><option value="none" ${(f && f.config && f.config.fill_from) === 'email' || (f && f.config && f.config.fill_from) === 'department' ? '' : 'selected'}>None</option><option value="email" ${f && f.config && f.config.fill_from === 'email' ? 'selected' : ''}>Email</option><option value="department" ${f && f.config && f.config.fill_from === 'department' ? 'selected' : ''}>Department</option></select></label>
        <label class="dt-check-label"><input type="checkbox" id="dtf-required" ${f && f.required ? 'checked' : ''}> Required</label>
        <label class="dt-check-label"><input type="checkbox" id="dtf-unique" ${f && f.unique ? 'checked' : ''}> No duplicates (e.g. one sign-up per email)</label>
        <label class="dt-check-label"><input type="checkbox" id="dtf-pii" ${f && f.pii ? 'checked' : ''}> Personal data (masked for non-admins)</label>
        <div class="dt-panel-actions">
          <button class="btn btn-primary" id="dtf-save">${isNew ? 'Add field' : 'Save'}</button>
          ${f ? (f.hidden_in_version != null ? '<button class="btn btn-secondary" id="dtf-restore">Restore field</button>' : '<button class="btn btn-secondary" id="dtf-hide" title="Hidden fields keep their data and can be restored">Hide field</button>') : ''}
        </div>
        ${f ? `<div class="dt-sub">Added in table version v${esc(f.added_in_version)}${f.hidden_in_version != null ? `, hidden in v${esc(f.hidden_in_version)}` : ''}.</div>` : ''}`);
      const typeSel = p.querySelector('#dtf-type');
      const optsLabel = p.querySelector('.dtf-options');
      const dirBox = p.querySelector('.dtf-directory');
      const convertBox = p.querySelector('#dtf-convert');
      const saveBtn = p.querySelector('#dtf-save');
      const readConfig = (type) => {
        if (['select', 'multiselect'].includes(type)) return { options: p.querySelector('#dtf-options').value.split('\n').map((s) => s.trim()).filter(Boolean) };
        if (type === 'directory_person') return {
          include_email: !!(p.querySelector('#dtf-dir-email') && p.querySelector('#dtf-dir-email').checked),
          sources: (p.querySelector('#dtf-dir-sources') || {}).value || 'directory',
          open_table_id: ((p.querySelector('#dtf-dir-table') || {}).value || '').trim(),
          open_name_key: ((p.querySelector('#dtf-dir-namekey') || {}).value || '').trim(),
          close_open: !!(p.querySelector('#dtf-dir-close') && p.querySelector('#dtf-dir-close').checked),
          min_chars: Number((p.querySelector('#dtf-dir-min') || {}).value || 2),
          department: ((p.querySelector('#dtf-dir-dept') || {}).value || '').trim(),
          org_unit: ((p.querySelector('#dtf-dir-ou') || {}).value || '').trim(),
        };
        if (['text', 'long_text', 'email'].includes(type)) {
          const fill = (p.querySelector('#dtf-fill') || {}).value || 'none';
          return fill === 'none' ? {} : { fill_from: fill };
        }
        return {};
      };
      typeSel.onchange = async () => {
        const type = typeSel.value;
        optsLabel.style.display = ['select', 'multiselect'].includes(type) ? '' : 'none';
        if (dirBox) dirBox.style.display = type === 'directory_person' ? '' : 'none';
        const fillLabel = p.querySelector('.dtf-fill');
        if (fillLabel) fillLabel.style.display = ['text', 'long_text', 'email'].includes(type) ? '' : 'none';
        if (isNew && type === 'directory_person') { const pii = p.querySelector('#dtf-pii'); if (pii) pii.checked = true; }
        convertBox.innerHTML = '';
        saveBtn.disabled = false;
        if (!f || type === f.type) return;
        saveBtn.disabled = true;
        convertBox.innerHTML = '<div class="dt-convert">Checking existing values…</div>';
        try {
          const prev = await api('POST', `/api/data/tables/${encodeURIComponent(this.state.current.table.id)}/fields/${encodeURIComponent(f.id)}/convert-preview`, { type, config: readConfig(type) });
          convertBox.innerHTML = `<div class="dt-convert">
              <strong>Change ${esc(typeLabel(prev.from_type))} → ${esc(typeLabel(prev.to_type))}</strong>
              <div>${prev.converted} of ${prev.total} values convert${prev.failed ? `, <span class="dt-bad">${prev.failed} don't</span>` : ''}${prev.empty ? `, ${prev.empty} empty` : ''}.</div>
              <ul>${(prev.samples || []).map((s) => `<li><code>${esc(JSON.stringify(s.from))}</code> → ${s.error ? `<span class="dt-bad">${esc(s.error)}</span>` : `<code>${esc(JSON.stringify(s.to))}</code>`}</li>`).join('')}</ul>
              <div class="dt-sub">${esc(prev.note)}</div>
              <button class="btn btn-primary" id="dtf-convert-go">Convert</button></div>`;
          convertBox.querySelector('#dtf-convert-go').onclick = async () => {
            try {
              await api('POST', `/api/data/tables/${encodeURIComponent(this.state.current.table.id)}/fields/${encodeURIComponent(f.id)}/convert`, { type, config: readConfig(type) });
              this.toast('Field converted; the original is kept as a hidden field');
              this.openTable(this.state.current.table.id);
            } catch (e) { this.toast(e.message, 'err'); }
          };
        } catch (e) { convertBox.innerHTML = `<div class="dt-error">${esc(e.message)}</div>`; }
      };
      saveBtn.onclick = async () => {
        const body = {
          label: p.querySelector('#dtf-label').value.trim(),
          required: p.querySelector('#dtf-required').checked,
          unique: p.querySelector('#dtf-unique').checked,
          pii: p.querySelector('#dtf-pii').checked,
          config: readConfig(typeSel.value),
        };
        if (!body.label) { this.toast('A field needs a label', 'err'); return; }
        const tid = encodeURIComponent(this.state.current.table.id);
        try {
          if (isNew) await api('POST', `/api/data/tables/${tid}/fields`, Object.assign({ type: typeSel.value }, body));
          else await api('PATCH', `/api/data/tables/${tid}/fields/${encodeURIComponent(f.id)}`, body);
          this.toast(isNew ? 'Field added' : 'Field saved');
          this.openTable(this.state.current.table.id);
        } catch (e) { this.toast(e.message, 'err'); }
      };
      const hide = p.querySelector('#dtf-hide');
      if (hide) hide.onclick = () => this.setHidden(f, true);
      const restore = p.querySelector('#dtf-restore');
      if (restore) restore.onclick = () => this.setHidden(f, false);
    },

    async setHidden(f, hide) {
      try {
        await api('POST', `/api/data/tables/${encodeURIComponent(this.state.current.table.id)}/fields/${encodeURIComponent(f.id)}/${hide ? 'hide' : 'restore'}`);
        this.toast(hide ? `“${f.label}” hidden — its data is kept and you can restore it any time` : `“${f.label}” restored`);
        this.openTable(this.state.current.table.id);
      } catch (e) { this.toast(e.message, 'err'); }
    },

    showUnmatched() {
      const items = this.state.current.unmatched || [];
      const types = this.state.fieldTypes;
      const p = this.panel(`
        <h3>✨ New data</h3>
        <div class="dt-sub">A form sent values under names this table has no field for. Nothing was thrown away: add a field to move them into a proper column.</div>
        ${items.map((u, i) => `
          <div class="dt-unmatched">
            <div><code>${esc(u.key)}</code> · ${u.count} record${u.count === 1 ? '' : 's'}</div>
            <div class="dt-sub">e.g. ${(u.samples || []).map((s) => `<span class="dt-chip">${esc(typeof s === 'object' ? JSON.stringify(s) : s)}</span>`).join(' ')}</div>
            <label class="dt-label">Label<input class="dt-input" data-u-label="${i}" value="${esc(u.suggested_label)}"></label>
            <label class="dt-label">Type<select class="dt-input" data-u-type="${i}">${types.map((t) => `<option value="${esc(t)}" ${u.inferred_type === t ? 'selected' : ''}>${esc(typeLabel(t))}${u.inferred_type === t ? ' (suggested)' : ''}</option>`).join('')}</select></label>
            <button class="btn btn-primary btn-sm" data-u-promote="${i}">Add as field</button>
          </div>`).join('')}`);
      p.querySelectorAll('[data-u-promote]').forEach((b) => {
        b.onclick = async () => {
          const i = Number(b.dataset.uPromote);
          const u = items[i];
          try {
            const res = await api('POST', `/api/data/tables/${encodeURIComponent(this.state.current.table.id)}/unmatched/promote`, { key: u.key, label: p.querySelector(`[data-u-label="${i}"]`).value.trim(), type: p.querySelector(`[data-u-type="${i}"]`).value });
            this.toast(`Added “${res.field.label}”: ${res.moved} value${res.moved === 1 ? '' : 's'} moved${res.kept_unmatched ? `, ${res.kept_unmatched} kept aside (didn't fit the type)` : ''}`);
            this.openTable(this.state.current.table.id);
          } catch (e) { this.toast(e.message, 'err'); }
        };
      });
    },

    async loadHistory() {
      const wrap = document.getElementById('dt-grid-wrap');
      const tid = encodeURIComponent(this.state.current.table.id);
      wrap.innerHTML = '<div class="dt-loading">Loading history…</div>';
      try {
        const [versions, history] = await Promise.all([api('GET', `/api/data/tables/${tid}/versions`), api('GET', `/api/data/tables/${tid}/history`)]);
        const OPS = { add: 'Added', hide: 'Hid', restore: 'Restored', rename: 'Renamed', config: 'Changed settings of', remove: 'Removed' };
        const describe = (c) => {
          if (!c) return '';
          if (typeof c === 'string') return esc(c);
          if (Array.isArray(c)) return c.map(describe).join('<br>');
          if (Array.isArray(c.changes)) return (c.action ? `<em>${esc(c.action)}</em><br>` : '') + c.changes.map(describe).join('<br>');
          if (c.op === 'rename') return `Renamed <strong>${esc(c.from)}</strong> → <strong>${esc(c.to)}</strong>`;
          const label = c.label || c.key || '';
          const extra = c.op === 'add' && c.type ? ` (${esc(typeLabel(c.type))})` : (c.settings ? ` (${esc(c.settings.join(', '))})` : '');
          return `${esc(OPS[c.op] || c.op || c.action || '')} <strong>${esc(label)}</strong>${extra}`;
        };
        wrap.innerHTML = `
          <div class="dt-history">
            <section><h3>Table versions</h3>
              <ol class="dt-timeline">${(versions.versions || []).map((v) => `<li><strong>v${esc(v.version)}</strong> · ${fmtTime(v.created_at)} · ${esc(v.created_by || 'system')}<div class="dt-sub">${describe(v.changes)}</div></li>`).join('')}</ol>
            </section>
            <section><h3>Activity</h3>
              <ol class="dt-timeline">${(history.history || []).map((h) => `<li>${fmtTime(h.at)} · <strong>${esc(h.actor || 'system')}</strong> · ${esc(h.action)}${h.target ? ` · ${esc(h.target)}` : ''}</li>`).join('') || '<li>No activity yet.</li>'}</ol>
            </section>
          </div>`;
      } catch (e) { wrap.innerHTML = `<div class="dt-error">${esc(e.message)}</div>`; }
    },

    async renameTable() {
      const t = this.state.current.table;
      const name = window.prompt('Table name', t.name);
      if (name == null || !name.trim() || name.trim() === t.name) return;
      try { await api('PATCH', `/api/data/tables/${encodeURIComponent(t.id)}`, { name: name.trim() }); this.toast('Table renamed'); this.openTable(t.id); }
      catch (e) { this.toast(e.message, 'err'); }
    },

    async archiveTable(archive) {
      const t = this.state.current.table;
      if (archive && !window.confirm(`Archive “${t.name}”? Its records are kept; layouts bound to it stop accepting new submissions until you restore it.`)) return;
      try {
        await api(archive ? 'DELETE' : 'POST', `/api/data/tables/${encodeURIComponent(t.id)}${archive ? '' : '/restore'}`);
        this.toast(archive ? 'Table archived' : 'Table restored');
        this.openTable(t.id);
      } catch (e) { this.toast(e.message, 'err'); }
    },

    async deleteSelected() {
      const ids = Array.from(this.state.selected);
      if (!ids.length || !window.confirm(`Delete ${ids.length} record${ids.length === 1 ? '' : 's'}? They are hidden from views and exports (the change is logged).`)) return;
      try {
        const res = await api('DELETE', `/api/data/tables/${encodeURIComponent(this.state.current.table.id)}/records`, { ids });
        this.toast(`${res.deleted} record${res.deleted === 1 ? '' : 's'} deleted`);
        this.openTable(this.state.current.table.id);
      } catch (e) { this.toast(e.status === 403 ? 'Only admins can delete records' : e.message, 'err'); }
    },

    async exportCsv() {
      const t = this.state.current.table;
      try {
        const res = await fetch(`/api/data/tables/${encodeURIComponent(t.id)}/export.csv`);
        if (!res.ok) throw new Error(res.status === 403 ? 'Your role cannot export this table' : `Export failed (HTTP ${res.status})`);
        const blob = await res.blob();
        const name = ((res.headers.get('Content-Disposition') || '').match(/filename="([^"]+)"/) || [])[1] || `${t.slug || 'table'}.csv`;
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url; a.download = name; document.body.appendChild(a); a.click(); a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 5000);
        this.toast(`Exported ${name}`);
      } catch (e) { this.toast(e.message, 'err'); }
    },

    async createFormLayout() {
      const t = this.state.current.table;
      const name = window.prompt('Name for the new form layout', `${t.name} form`);
      if (name == null) return;
      try {
        const res = await api('POST', `/api/data/tables/${encodeURIComponent(t.id)}/form-layout`, { name: name.trim() || undefined });
        this.toast(`Created layout “${res.layout.name}” — open it in the editor to style it, then publish`);
        this.openTable(t.id);
        this.openInEditor(res.layout.id);
      } catch (e) { this.toast(e.message, 'err'); }
    },

    async openInEditor(layoutId) {
      const link = document.querySelector('.nav-link[data-page="editor"]');
      if (link) link.click();
      if (typeof Editor !== 'undefined') {
        try { await Editor.fetchAll(); Editor.switchToLayout(layoutId); } catch (_) {}
      }
    },
  };

  window.DataTables = DT;
})();
