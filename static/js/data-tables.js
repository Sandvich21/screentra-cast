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
  function importWillWrite(res) {
    if (!res) return false;
    const adds = Number(res.adds) || 0;
    const updates = Number(res.updates) || 0;
    const fields = Array.isArray(res.new_fields) ? res.new_fields.length : 0;
    return adds > 0 || updates > 0 || fields > 0;
  }
  function inferImportType(samples) {
    const vals = samples.map((s) => String(s == null ? '' : s).trim()).filter(Boolean).slice(0, 200);
    if (!vals.length) return 'text';
    const email = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
    if (vals.every((v) => email.test(v) && v.length <= 254)) return 'email';
    if (vals.every((v) => { const d = v.replace(/\D/g, '').length; return d >= 7 && d <= 20 && /^[0-9 +\-().]+$/.test(v); })) return 'phone';
    if (vals.every((v) => /^-?\d+$/.test(v))) return 'integer';
    if (vals.every((v) => /^-?\d+(\.\d+)?$/.test(v))) return 'number';
    if (vals.every((v) => /^(yes|no|true|false|y|n)$/i.test(v))) return 'bool';
    if (vals.every((v) => /^\d{4}-\d{2}-\d{2}$/.test(v))) return 'date';
    if (vals.some((v) => v.length > 200 || v.includes('\n'))) return 'long_text';
    return 'text';
  }
  function kindBadge(t) {
    const directory = t && t.kind === 'directory';
    return `<span class="dt-badge ${directory ? 'dt-badge-directory' : 'dt-badge-submissions'}">${directory ? 'Directory' : 'Submissions'}</span>`;
  }
  function parseCsv(text) {
    const src = String(text || '').replace(/^\uFEFF/, '');
    const rows = [];
    let row = [];
    let cell = '';
    let quoted = false;
    for (let i = 0; i < src.length; i++) {
      const c = src[i];
      if (quoted) {
        if (c === '"') {
          if (src[i + 1] === '"') { cell += '"'; i++; continue; }
          quoted = false;
          continue;
        }
        cell += c;
        continue;
      }
      if (c === '"' && cell === '') { quoted = true; continue; }
      if (c === ',') { row.push(cell); cell = ''; continue; }
      if (c === '\n' || c === '\r') {
        row.push(cell); cell = '';
        rows.push(row); row = [];
        if (c === '\r' && src[i + 1] === '\n') i++;
        continue;
      }
      cell += c;
    }
    if (cell !== '' || row.length) { row.push(cell); rows.push(row); }
    while (rows.length && rows[rows.length - 1].every((c) => !String(c).trim())) rows.pop();
    return rows;
  }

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

  function nextSort(current, key) {
    if (!current || current.key !== key) return { key, dir: 'asc' };
    if (current.dir === 'asc') return { key, dir: 'desc' };
    return null;
  }

  function sortLabels(type) {
    if (type === 'integer' || type === 'number') return ['Lowest first', 'Highest first'];
    if (type === 'date' || type === 'datetime') return ['Oldest first', 'Newest first'];
    return ['Sort A–Z', 'Sort Z–A'];
  }

  function draftIsBlank(values) {
    if (!values) return true;
    return !Object.keys(values).some((key) => {
      const value = values[key];
      if (value == null || value === false) return false;
      return String(value).trim() !== '';
    });
  }

  function recordById(records, id) {
    return (records || []).find((row) => row.id === id) || null;
  }

  function buildGridHtml(view) {
    const fields = view.fields || [];
    const records = view.records || [];
    const sort = view.sort || null;
    const draft = view.draft || null;
    const hasExtras = records.some((r) => r.extras && Object.keys(r.extras).length);
    const head = fields.map((f) => {
      const active = sort && sort.key === f.key;
      const arrow = active ? `<span class="dt-sort-arrow" aria-hidden="true">${sort.dir === 'desc' ? '▼' : '▲'}</span>` : '';
      const labels = sortLabels(f.type);
      const menu = `<button type="button" class="dt-col-menu" data-col-menu="${esc(f.key)}" title="Column menu">⋮</button>
        <div class="dt-col-pop" data-col-pop="${esc(f.key)}" hidden>
          <button type="button" data-sort-dir="asc" data-sort-key="${esc(f.key)}">${esc(labels[0])}</button>
          <button type="button" data-sort-dir="desc" data-sort-key="${esc(f.key)}">${esc(labels[1])}</button>
          ${active ? `<button type="button" data-sort-dir="" data-sort-key="${esc(f.key)}">Clear sort</button>` : ''}
          <button type="button" data-edit-field="${esc(f.id)}">Edit field</button>
        </div>`;
      return `<th class="dt-col${f.hidden_in_version != null ? ' dt-col-hidden' : ''}${active ? ' dt-col-sorted' : ''}" data-field-id="${esc(f.id)}" data-field-key="${esc(f.key)}" title="Click to sort · stored as ${esc(f.key)}">
          <span class="dt-type">${esc(TYPE_ICONS[f.type] || '?')}</span> ${esc(f.label)}
          ${f.required ? '<span class="dt-flag" title="Required">*</span>' : ''}${f.unique ? '<span class="dt-flag" title="Unique">U</span>' : ''}${f.pii ? '<span class="dt-flag" title="Personal data">PII</span>' : ''}
          ${f.hidden_in_version != null ? '<span class="dt-flag">hidden</span>' : ''}${arrow}
          <button type="button" class="dt-col-edit" data-edit-field="${esc(f.id)}" title="Edit field">✎</button>
          ${menu}
        </th>`;
    }).join('');
    const cellHtml = (record) => fields.map((f) => `<td>${fmtValue(record.values ? record.values[f.key] : undefined, f)}</td>`).join('');
    const body = records.map((r) => `
        <tr data-record-id="${esc(r.id)}">
          <td class="dt-check"><input type="checkbox" data-select="${esc(r.id)}" ${view.selected && view.selected.has(r.id) ? 'checked' : ''}></td>
          ${cellHtml(r)}
          ${hasExtras ? `<td class="dt-extras">${r.extras && Object.keys(r.extras).length ? Object.entries(r.extras).map(([k, v]) => `<span class="dt-chip dt-chip-new" title="Not a field yet">${esc(k)}: ${esc(Array.isArray(v) ? v.join(', ') : (typeof v === 'object' && v !== null ? JSON.stringify(v) : v))}</span>`).join(' ') : ''}</td>` : ''}
          <td class="dt-metacell">${fmtTime(r.collected_at)}</td>
          <td class="dt-metacell">${r.layout_revision != null ? 'rev ' + esc(r.layout_revision) : '—'} · v${esc(r.schema_version)}</td>
          <td class="dt-metacell">${esc(r.client_id || '')}${r.verified ? '' : ' <span class="dt-flag" title="Sent without a player credential (legacy)">unverified</span>'}</td>
        </tr>`).join('');
    const draftCells = (values, focus) => fields.map((f) => {
      const value = values && values[f.key] != null ? String(values[f.key]) : '';
      if (f.type === 'bool') {
        return `<td><input type="checkbox" data-draft-key="${esc(f.key)}" ${value === 'Yes' || value === 'true' ? 'checked' : ''}></td>`;
      }
      if (f.type === 'select') {
        const options = ((f.config && f.config.options) || []).map((o) => `<option value="${esc(o)}" ${value === o ? 'selected' : ''}>${esc(o)}</option>`).join('');
        return `<td><select class="dt-input dt-cell-input" data-draft-key="${esc(f.key)}" ${focus === f.key ? 'data-draft-focus="1"' : ''}><option value=""></option>${options}</select></td>`;
      }
      return `<td><input class="dt-input dt-cell-input" data-draft-key="${esc(f.key)}" value="${esc(value)}" ${focus === f.key ? 'data-draft-focus="1"' : ''}></td>`;
    }).join('');
    const draftRow = draft ? `
        <tr data-draft-row="1" class="dt-draft">
          <td class="dt-check"></td>
          ${draftCells(draft.values, draft.focus)}
          <td></td>${hasExtras ? '<td></td>' : ''}<td></td><td></td><td></td>
        </tr>` : '';
    const ghost = view.showGhost && !draft ? `
        <tr class="dt-ghost" data-ghost-row="1">
          <td class="dt-check"></td>
          ${fields.map((f) => `<td data-ghost-key="${esc(f.key)}" title="Add a row">${esc(f.label)}</td>`).join('')}
          <td></td>${hasExtras ? '<td></td>' : ''}<td></td><td></td><td></td>
        </tr>` : '';
    const empty = !records.length && !draft && !view.showGhost
      ? `<tr><td colspan="${fields.length + 6}" class="dt-empty-row">${view.directory ? 'No rows yet. Import a CSV or add a row.' : 'No records yet. Bind a form layout to this table and publish it — submissions will appear here.'}</td></tr>`
      : '';
    return `
        <table class="dt-grid">
          <thead><tr><th class="dt-check"></th>${head}
            <th class="dt-col dt-col-add" id="dt-add-field" title="Add a field">＋</th>
            ${hasExtras ? '<th class="dt-col dt-col-new">✨ New data</th>' : ''}
            <th class="dt-metacol">Collected</th><th class="dt-metacol">Layout / table version</th><th class="dt-metacol">Player</th></tr></thead>
          <tbody>${body}${draftRow}${ghost}${empty}</tbody>
        </table>
        ${view.piiMasked ? '<div class="dt-note">Personal data is masked for your role.</div>' : ''}
        ${view.next ? '<button class="btn btn-secondary" id="dt-more">Load more</button>' : ''}`;
  }

  const DT = {
    state: { tables: [], templates: [], fieldTypes: Object.keys(TYPE_LABELS), current: null, records: [], next: null, q: '', showHidden: false, tab: 'records', selected: new Set(), kindFilter: 'all', sort: null, draft: null },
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
      const filter = this.state.kindFilter || 'all';
      const matchKind = (t) => filter === 'all' || (filter === 'directory' ? t.kind === 'directory' : t.kind !== 'directory');
      const active = tables.filter((t) => !t.archived_at && matchKind(t));
      const archived = tables.filter((t) => t.archived_at && matchKind(t));
      const anyActive = tables.some((t) => !t.archived_at);
      const row = (t) => `
        <tr data-table-id="${esc(t.id)}" class="dt-table-row">
          <td><strong>${esc(t.name)}</strong> ${kindBadge(t)}${t.source === 'legacy' ? ' <span class="dt-badge dt-badge-legacy">Imported</span>' : ''}${t.archived_at ? ' <span class="dt-badge">Archived</span>' : ''}<div class="dt-sub">${esc(t.description || '')}</div></td>
          <td class="dt-num">${Number(t.record_count || 0).toLocaleString()}</td>
          <td class="dt-num">v${esc(t.schema_version)}</td>
          <td>${fmtTime(t.updated_at)}</td>
        </tr>`;
      root.innerHTML = `
        <div class="dt-toolbar">
          <div><h2 class="dt-title">🗂 Data tables</h2><div class="dt-sub">Tables that your interactive layouts save into. Every record remembers the layout revision and table version it was collected with.</div></div>
          <div class="dt-actions"><button class="btn btn-secondary" id="dt-refresh">↻ Refresh</button><button class="btn btn-primary" id="dt-new">＋ New table</button></div>
        </div>
        ${anyActive ? `<div class="dt-filters"><button type="button" class="dt-tab${filter === 'all' ? ' active' : ''}" data-kind="all">All</button><button type="button" class="dt-tab${filter === 'submissions' ? ' active' : ''}" data-kind="submissions">Submissions</button><button type="button" class="dt-tab${filter === 'directory' ? ' active' : ''}" data-kind="directory">Directories</button></div>` : ''}
        ${anyActive ? '' : '<div class="dt-emptystate"><div class="dt-emptystate-icon">🗂</div><h3>No data tables yet</h3><p>Start from a template (visitor sign-in, contact form, survey, event check-in) or a blank table, then bind a form layout to it. A directory table holds imported names the kiosk can search without Google.</p><button class="btn btn-primary" id="dt-new-empty">＋ New table</button></div>'}
        ${anyActive && !active.length ? '<div class="dt-emptystate"><h3>Nothing in this view</h3><p>Switch All, Submissions, or Directories to see other tables.</p></div>' : ''}
        ${active.length ? `<table class="dt-list"><thead><tr><th>Table</th><th class="dt-num">Records</th><th class="dt-num">Version</th><th>Updated</th></tr></thead><tbody>${active.map(row).join('')}</tbody></table>` : ''}
        ${archived.length ? `<details class="dt-archived"><summary>Archived (${archived.length})</summary><table class="dt-list"><tbody>${archived.map(row).join('')}</tbody></table></details>` : ''}`;
      root.querySelector('#dt-refresh').onclick = () => this.load();
      root.querySelector('#dt-new').onclick = () => this.showNewTable();
      root.querySelectorAll('[data-kind]').forEach((b) => { b.onclick = () => { this.state.kindFilter = b.dataset.kind; this.renderList(); }; });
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
        <div class="dt-label">Kind</div>
        <div class="dt-kind">
          <label class="dt-check-label"><input type="radio" name="dt-kind" value="submissions" checked> Kiosk submissions</label>
          <label class="dt-check-label"><input type="radio" name="dt-kind" value="directory"> Directory / imported data</label>
        </div>
        <p class="dt-sub" id="dt-kind-help">Submissions are filled in by a kiosk form. A directory is a list you import or edit, with one unique key column.</p>
        <div id="dt-template-block">
        <div class="dt-label">Start from</div>
        <div class="dt-templates">${cards.map((t, i) => `
          <button type="button" class="dt-template${i === 1 || (i === 0 && cards.length === 1) ? ' selected' : ''}" data-template="${esc(t.id)}">
            <strong>${esc(t.name)}</strong><span>${esc(t.description || '')}</span>
            <small>${(t.fields || []).map((f) => esc(f.label)).join(' · ') || 'No fields yet'}</small>
          </button>`).join('')}</div>
        </div>
        <div class="dt-modal-actions"><button class="btn btn-secondary" data-dt-close>Cancel</button><button class="btn btn-primary" id="dt-create">Create table</button></div>`,
      (box, close) => {
        const templatesBox = box.querySelector('#dt-template-block');
        const help = box.querySelector('#dt-kind-help');
        const syncKind = () => {
          const directory = (box.querySelector('input[name="dt-kind"]:checked') || {}).value === 'directory';
          if (templatesBox) templatesBox.style.display = directory ? 'none' : '';
          if (help) help.textContent = directory ? 'A directory starts blank. Add columns, pick a unique key, then import a CSV or type rows. The kiosk can search it without Google.' : 'Submissions are filled in by a kiosk form. A directory is a list you import or edit, with one unique key column.';
        };
        box.querySelectorAll('input[name="dt-kind"]').forEach((input) => { input.onchange = syncKind; });
        box.querySelectorAll('.dt-template').forEach((b) => {
          b.onclick = () => { box.querySelectorAll('.dt-template').forEach((x) => x.classList.remove('selected')); b.classList.add('selected'); };
        });
        box.querySelector('#dt-new-name').focus();
        box.querySelector('#dt-create').onclick = async () => {
          const directory = (box.querySelector('input[name="dt-kind"]:checked') || {}).value === 'directory';
          const template = directory ? '' : ((box.querySelector('.dt-template.selected') || {}).dataset?.template || '');
          const name = box.querySelector('#dt-new-name').value.trim();
          if (!template && !name) { this.toast('Give the table a name', 'err'); return; }
          try {
            const res = await api('POST', '/api/data/tables', directory ? { name, kind: 'directory', fields: [] } : (template ? { template, name: name || undefined } : { name, kind: 'submissions', fields: [] }));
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
        const same = this.state.current && this.state.current.table && this.state.current.table.id === id;
        const sort = same ? this.state.sort : null;
        this.state.current = detail;
        this.state.selected = new Set();
        this.state.records = []; this.state.next = null;
        this.state.sort = sort;
        this.state.draft = null;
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
      const directory = table.kind === 'directory';
      const hidden = this.fields(true).filter((f) => f.hidden_in_version != null);
      const layouts = [];
      usedBy.forEach((u) => { if (!layouts.find((l) => l.layout_id === u.layout_id)) layouts.push(u); });
      const keyFields = this.fields(false);
      const keySelect = directory ? `<label class="dt-key">Key column <select id="dt-key-field" class="dt-input"><option value="" ${table.key_field_id ? '' : 'selected'}>Choose a key</option>${keyFields.map((f) => `<option value="${esc(f.id)}" ${table.key_field_id === f.id ? 'selected' : ''}>${esc(f.label)}</option>`).join('')}</select></label>` : '';
      root.innerHTML = `
        <div class="dt-toolbar">
          <div>
            <button class="dt-link" id="dt-back">← All tables</button>
            <h2 class="dt-title">${esc(table.name)} <button class="dt-icon-btn" id="dt-rename" title="Rename table">✎</button> ${kindBadge(table)}${table.source === 'legacy' ? ' <span class="dt-badge dt-badge-legacy">Imported</span>' : ''}${table.archived_at ? ' <span class="dt-badge">Archived</span>' : ''}</h2>
            <div class="dt-meta">
              <span>${Number(count).toLocaleString()} record${count === 1 ? '' : 's'}</span>
              <span>Table version v${esc(table.schema_version)}</span>
              ${keySelect}
              <span class="dt-usedby">Used by: ${layouts.length ? layouts.map((l) => `<span class="dt-chip" title="${esc(l.layout_id)}">${esc(l.layout_name || l.layout_id)}</span>`).join(' ') : '<em>no layouts yet</em>'}</span>
            </div>
          </div>
          <div class="dt-actions">
            ${directory ? '<button class="btn btn-secondary" id="dt-import">⬆ Import CSV</button>' : ''}
            <button class="btn btn-secondary" id="dt-form-layout" title="Make a ready-to-publish kiosk form layout bound to this table">🧾 Create form layout</button>
            <button class="btn btn-secondary" id="dt-export">⬇ Export CSV</button>
            ${table.archived_at ? '<button class="btn btn-secondary" id="dt-restore-table">Restore table</button>' : '<button class="btn btn-secondary" id="dt-archive">Archive</button>'}
            ${this.state.current.can_purge ? `<button type="button" class="btn btn-danger" id="dt-purge">${table.archived_at ? 'Delete permanently' : 'Delete table…'}</button>` : ''}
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
          ${directory ? '<button class="btn btn-secondary btn-sm" id="dt-add-row">＋ Add row</button>' : ''}
          <button class="btn btn-secondary btn-sm" id="dt-delete-selected" disabled>Delete selected</button>
        </div>
        <div class="dt-body"><div class="dt-grid-wrap" id="dt-grid-wrap"></div><aside class="dt-panel" id="dt-panel" hidden></aside></div>`;
      root.querySelector('#dt-back').onclick = () => { this.state.current = null; this.state.tab = 'records'; this.load(); };
      root.querySelector('#dt-rename').onclick = () => this.renameTable();
      root.querySelector('#dt-form-layout').onclick = () => this.createFormLayout();
      root.querySelector('#dt-export').onclick = () => this.exportCsv();
      const importBtn = root.querySelector('#dt-import');
      if (importBtn) importBtn.onclick = () => this.showImport();
      const addRow = root.querySelector('#dt-add-row');
      if (addRow) addRow.onclick = () => this.editRecord(null);
      const keySel = root.querySelector('#dt-key-field');
      if (keySel) keySel.onchange = () => this.setKey(keySel.value);
      const archive = root.querySelector('#dt-archive');
      if (archive) archive.onclick = () => this.archiveTable(true);
      const restore = root.querySelector('#dt-restore-table');
      if (restore) restore.onclick = () => this.archiveTable(false);
      const purge = root.querySelector('#dt-purge');
      if (purge) purge.onclick = () => this.purgeTable();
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
      if (this.state.sort) { params.set('sort', this.state.sort.key); params.set('dir', this.state.sort.dir); }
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
      const table = (this.state.current && this.state.current.table) || {};
      const directory = table.kind === 'directory';
      const handEdit = directory && !table.archived_at && fields.length > 0;
      wrap.innerHTML = buildGridHtml({
        fields,
        records: this.state.records,
        directory,
        sort: this.state.sort,
        draft: handEdit ? this.state.draft : null,
        showGhost: handEdit,
        selected: this.state.selected,
        piiMasked: this.state.piiMasked,
        next: this.state.next,
      });
      wrap.querySelectorAll('th[data-field-key]').forEach((th) => {
        th.onclick = (e) => {
          if (e.target.closest('[data-col-menu], [data-col-pop], [data-sort-dir], [data-edit-field]')) return;
          this.cycleSort(th.dataset.fieldKey);
        };
      });
      wrap.querySelectorAll('[data-col-menu]').forEach((btn) => {
        btn.onclick = (e) => {
          e.stopPropagation();
          const pop = btn.parentElement.querySelector('[data-col-pop]');
          const wasHidden = pop.hidden;
          wrap.querySelectorAll('[data-col-pop]').forEach((node) => { node.hidden = true; });
          pop.hidden = !wasHidden;
        };
      });
      wrap.querySelectorAll('[data-sort-dir]').forEach((btn) => {
        btn.onclick = (e) => {
          e.stopPropagation();
          this.setSort(btn.dataset.sortKey, btn.dataset.sortDir || null);
        };
      });
      wrap.querySelectorAll('[data-edit-field]').forEach((btn) => {
        btn.onclick = (e) => { e.stopPropagation(); this.editField(btn.dataset.editField); };
      });
      const addField = wrap.querySelector('#dt-add-field');
      if (addField) addField.onclick = () => this.editField(null);
      const more = wrap.querySelector('#dt-more');
      if (more) more.onclick = () => this.loadRecords(false);
      wrap.querySelectorAll('[data-select]').forEach((cb) => {
        cb.onchange = () => { if (cb.checked) this.state.selected.add(cb.dataset.select); else this.state.selected.delete(cb.dataset.select); this.updateDeleteButton(); };
      });
      if (directory) {
        wrap.querySelectorAll('tr[data-record-id]').forEach((tr) => {
          tr.classList.add('dt-row-edit');
          tr.title = 'Click to edit this row';
          tr.onclick = (e) => { if (e.target.closest('input, button, a, select, textarea')) return; this.editRecord(tr.dataset.recordId); };
        });
      }
      wrap.querySelectorAll('[data-ghost-key]').forEach((cell) => {
        cell.onclick = () => this.beginDraft(cell.dataset.ghostKey);
      });
      this.bindDraft(wrap);
      this.updateDeleteButton();
    },

    beginDraft(key) {
      if (!this.state.draft) {
        const values = {};
        this.fields(false).forEach((f) => { values[f.key] = ''; });
        this.state.draft = { values, focus: key || '' };
      } else {
        this.state.draft.focus = key || this.state.draft.focus;
      }
      this.renderGrid();
    },

    bindDraft(wrap) {
      const row = wrap.querySelector('[data-draft-row]');
      if (!row || !this.state.draft) return;
      const draft = this.state.draft;
      const inputs = Array.prototype.slice.call(row.querySelectorAll('[data-draft-key]'));
      const owns = () => row.isConnected && this.state.draft === draft;
      const read = () => {
        if (!owns()) return;
        inputs.forEach((el) => {
          if (!el.isConnected) return;
          draft.values[el.dataset.draftKey] = el.type === 'checkbox' ? (el.checked ? 'Yes' : '') : el.value;
        });
      };
      const noteEdit = () => {
        if (!owns()) return;
        draft.edited = true;
        read();
      };
      inputs.forEach((el, index) => {
        el.addEventListener('input', noteEdit);
        el.addEventListener('change', noteEdit);
        el.addEventListener('keydown', (e) => {
          if (this.state.draft !== draft) return;
          if (e.key === 'Escape') {
            e.preventDefault();
            this.state.draft = null;
            this.renderGrid();
            return;
          }
          if (e.key !== 'Enter' && e.key !== 'Tab') return;
          if (e.key === 'Tab' && e.shiftKey) return;
          const last = index === inputs.length - 1;
          if (e.key === 'Tab' && !last) return;
          e.preventDefault();
          read();
          if (!last && e.key === 'Enter') { inputs[index + 1].focus(); return; }
          const follow = e.key === 'Enter' ? el.dataset.draftKey : inputs[0].dataset.draftKey;
          this.commitDraft(follow);
        });
      });
      row.addEventListener('focusout', () => {
        setTimeout(() => {
          if (!owns() || row.contains(document.activeElement) || this._draftBusy) return;
          if (!draft.edited) {
            this.state.draft = null;
            this.renderGrid();
            return;
          }
          this.commitDraft();
        }, 0);
      });
      const focus = row.querySelector('[data-draft-focus]') || inputs[0];
      if (focus) { try { focus.focus(); } catch (_) {} }
    },

    async commitDraft(followKey) {
      if (this._draftBusy || !this.state.draft) return;
      const draft = this.state.draft;
      const values = Object.assign({}, draft.values);
      if (draftIsBlank(values)) {
        this.state.draft = null;
        this.renderGrid();
        return;
      }
      this._draftBusy = true;
      this.state.draft = null;
      try {
        await api('POST', `/api/data/tables/${encodeURIComponent(this.state.current.table.id)}/records`, { values });
        this.toast('Row added');
        if (followKey) {
          const blank = {};
          this.fields(false).forEach((f) => { blank[f.key] = ''; });
          this.state.draft = { values: blank, focus: followKey };
        }
        await this.loadRecords(true);
      } catch (e) {
        this.state.draft = { values, focus: draft.focus };
        this.toast(e.message, 'err');
        this.renderGrid();
      } finally {
        this._draftBusy = false;
      }
    },

    async cycleSort(key) {
      await this.commitDraft();
      this.state.sort = nextSort(this.state.sort, key);
      this.state.next = null;
      this.loadRecords(true);
    },

    async setSort(key, dir) {
      await this.commitDraft();
      this.state.sort = dir ? { key, dir } : null;
      this.state.next = null;
      this.loadRecords(true);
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
              <ol class="dt-timeline">${(history.history || []).map((h) => {
                const d = h.detail || {};
                const extra = h.action === 'records.import' ? ` — ${d.adds || 0} added, ${d.updates || 0} updated, ${d.unchanged || 0} unchanged, ${d.removed || 0} removed, ${d.skips || 0} skipped, ${d.errors || 0} errors` : '';
                return `<li>${fmtTime(h.at)} · <strong>${esc(h.actor || 'system')}</strong> · ${esc(h.action)}${h.target ? ` · ${esc(h.target)}` : ''}${esc(extra)}</li>`;
              }).join('') || '<li>No activity yet.</li>'}</ol>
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

    purgeTable() {
      const current = this.state.current;
      if (!current || !current.can_purge) return;
      const t = current.table;
      const path = `/api/data/tables/${encodeURIComponent(t.id)}`;
      if (!t.archived_at) {
        this.modal(`
          <h3>Delete “${esc(t.name)}”?</h3>
          <p class="dt-sub">Archive this table before you can delete it. Archiving keeps its records, but layouts that use it stop accepting new submissions. You can still restore it if you stop before permanent deletion.</p>
          <p class="dt-error" role="alert" id="dt-archive-delete-error" hidden></p>
          <div class="dt-modal-actions"><button type="button" class="btn btn-secondary" data-dt-close>Cancel</button><button type="button" class="btn btn-secondary" id="dt-archive-delete-go">Archive and continue</button></div>`,
        (box, close) => {
          const go = box.querySelector('#dt-archive-delete-go');
          const error = box.querySelector('#dt-archive-delete-error');
          go.onclick = async () => {
            go.disabled = true;
            error.hidden = true;
            try {
              await api('DELETE', path);
              this.toast('Table archived');
              const showConfirmation = box.isConnected;
              close();
              if (this.state.current !== current) return;
              await this.openTable(t.id);
              const refreshed = this.state.current;
              if (showConfirmation && refreshed && refreshed.can_purge && refreshed.table.id === t.id && refreshed.table.archived_at) this.purgeTable();
            } catch (e) {
              error.textContent = e.message;
              error.hidden = false;
              go.disabled = false;
            }
          };
        });
        return;
      }
      this.modal(`
        <h3>Delete “${esc(t.name)}” permanently</h3>
        <p class="dt-sub">This removes the table, its columns, and every row. It cannot be undone. A published layout that still uses this table must be published again without it first.</p>
        <label class="dt-label">Type the table name to confirm<input id="dt-purge-name" class="dt-input" autocomplete="off"></label>
        <p class="dt-error" role="alert" id="dt-purge-error" hidden></p>
        <div class="dt-modal-actions"><button class="btn btn-secondary" data-dt-close>Cancel</button><button class="btn btn-danger" id="dt-purge-go" disabled>Delete permanently</button></div>`,
      (box, close) => {
        const input = box.querySelector('#dt-purge-name');
        const go = box.querySelector('#dt-purge-go');
        const error = box.querySelector('#dt-purge-error');
        let pending = false;
        const update = () => { go.disabled = pending || input.value.trim() !== t.name; };
        input.oninput = update;
        input.focus();
        go.onclick = async () => {
          if (pending || input.value.trim() !== t.name) return;
          pending = true;
          update();
          error.hidden = true;
          try {
            await api('POST', `${path}/purge`, { confirm_name: input.value.trim() });
            this.toast(`Deleted “${t.name}”`);
            close();
            if (this.state.current === current) {
              this.state.current = null;
              this.state.tab = 'records';
              this.load();
            }
          } catch (e) {
            error.textContent = e.message;
            error.hidden = false;
            pending = false;
            update();
          }
        };
      });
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

    async setKey(fieldId) {
      const t = this.state.current.table;
      if (!fieldId) return;
      try {
        await api('PATCH', `/api/data/tables/${encodeURIComponent(t.id)}`, { key_field: fieldId });
        this.toast('Key column saved');
        this.openTable(t.id);
      } catch (e) { this.toast(e.message, 'err'); this.openTable(t.id); }
    },

    editRecord(recordId) {
      const directory = this.state.current.table.kind === 'directory';
      if (!directory) return;
      const fields = this.fields(false);
      const record = recordId ? recordById(this.state.records, recordId) : null;
      const masked = !!this.state.piiMasked;
      const valueOf = (f) => {
        const raw = record && record.values ? record.values[f.key] : '';
        if (raw == null) return '';
        if (Array.isArray(raw)) return raw.join('; ');
        if (typeof raw === 'object') return raw.name || JSON.stringify(raw);
        return String(raw);
      };
      const inputFor = (f) => {
        const value = valueOf(f);
        const lock = masked && record && f.pii ? 'disabled' : '';
        if (f.type === 'bool') {
          const checked = value === 'true' || value === 'Yes';
          return `<label class="dt-check-label"><input type="checkbox" data-rec-key="${esc(f.key)}" ${checked ? 'checked' : ''} ${lock}> ${esc(f.label)}</label>`;
        }
        if (f.type === 'long_text') return `<label class="dt-label">${esc(f.label)}${f.required ? ' *' : ''}<textarea class="dt-input" data-rec-key="${esc(f.key)}" rows="3" ${lock}>${esc(value === '•••' ? '' : value)}</textarea></label>`;
        if (f.type === 'select') {
          const options = ((f.config && f.config.options) || []).map((o) => `<option value="${esc(o)}" ${value === o ? 'selected' : ''}>${esc(o)}</option>`).join('');
          return `<label class="dt-label">${esc(f.label)}${f.required ? ' *' : ''}<select class="dt-input" data-rec-key="${esc(f.key)}" ${lock}><option value="">—</option>${options}</select></label>`;
        }
        return `<label class="dt-label">${esc(f.label)}${f.required ? ' *' : ''}${f.pii ? ' <span class="dt-flag">PII</span>' : ''}${this.state.current.table.key_field_id === f.id ? ' <span class="dt-flag">Key</span>' : ''}<input class="dt-input" data-rec-key="${esc(f.key)}" value="${esc(value === '•••' ? '' : value)}" ${lock}></label>`;
      };
      const p = this.panel(`
        <h3>${record ? 'Edit row' : 'Add row'}</h3>
        ${masked && record ? '<div class="dt-note">Personal columns stay as they are. An administrator can see and change them.</div>' : ''}
        ${fields.map(inputFor).join('') || '<p class="dt-sub">Add a column before entering rows.</p>'}
        <div class="dt-panel-actions"><button class="btn btn-primary" id="dt-save-row" ${fields.length ? '' : 'disabled'}>Save row</button></div>`);
      const save = p.querySelector('#dt-save-row');
      if (!save) return;
      save.onclick = async () => {
        const values = {};
        p.querySelectorAll('[data-rec-key]').forEach((el) => {
          if (el.disabled) return;
          if (el.type === 'checkbox') values[el.dataset.recKey] = el.checked ? 'Yes' : 'No';
          else values[el.dataset.recKey] = el.value;
        });
        try {
          const url = `/api/data/tables/${encodeURIComponent(this.state.current.table.id)}/records${record ? '/' + encodeURIComponent(record.id) : ''}`;
          await api(record ? 'PATCH' : 'POST', url, { values });
          this.toast(record ? 'Row updated' : 'Row added');
          this.openTable(this.state.current.table.id);
        } catch (e) { this.toast(e.message, 'err'); }
      };
    },

    showImport() {
      const table = this.state.current.table;
      const fields = this.fields(false);
      this.modal(`
        <h3>Import CSV</h3>
        <p class="dt-sub">Map each column to a field. New fields take their type from the cells. Append / update matches the key column. Replace all removes the current rows, then adds the file.</p>
        <label class="dt-label">CSV file<input id="dt-csv-file" type="file" accept=".csv,text/csv"></label>
        <div class="dt-kind">
          <label class="dt-check-label"><input type="radio" name="dt-import-mode" value="upsert" checked> Append / update</label>
          <label class="dt-check-label"><input type="radio" name="dt-import-mode" value="replace"> Replace all</label>
        </div>
        <div id="dt-import-map"></div>
        <div id="dt-import-preview"></div>
        <div class="dt-modal-actions"><button class="btn btn-secondary" data-dt-close>Close</button><button class="btn btn-secondary" id="dt-import-preview-btn" disabled>Preview</button><button class="btn btn-primary" id="dt-import-commit" disabled>Import</button></div>`,
      (box) => {
        let csvText = '';
        let headers = [];
        let csvRows = [];
        const mapBox = box.querySelector('#dt-import-map');
        const previewBox = box.querySelector('#dt-import-preview');
        const previewBtn = box.querySelector('#dt-import-preview-btn');
        const commitBtn = box.querySelector('#dt-import-commit');
        const keyField = fields.find((f) => f.id === table.key_field_id);
        const fieldOptions = (selected, inferred) => {
          const createLabel = inferred ? `Create field (${typeLabel(inferred)})` : 'Create field';
          return [`<option value="" ${selected === '' ? 'selected' : ''}>Ignore</option>`, `<option value="__create__" ${selected === '__create__' ? 'selected' : ''}>${esc(createLabel)}</option>`].concat(fields.map((f) => `<option value="${esc(f.key)}" ${selected === f.key ? 'selected' : ''}>${esc(f.label)}</option>`)).join('');
        };
        const guess = (header) => {
          const hit = fields.find((f) => f.label.toLowerCase() === header.trim().toLowerCase() || f.key === header.trim().toLowerCase().replace(/[^a-z0-9]+/g, '_').replace(/^_|_$/g, ''));
          return hit ? hit.key : '__create__';
        };
        const inferredFor = (index) => inferImportType(csvRows.map((row) => row[index]));
        const readMapping = () => {
          const mapping = [];
          let key = keyField ? keyField.key : '';
          box.querySelectorAll('[data-csv-col]').forEach((sel) => {
            const index = Number(sel.dataset.csvCol);
            const choice = sel.value;
            if (!choice) return;
            const header = headers[index] || '';
            if (choice === '__create__') mapping.push({ header, index, create: true, type: sel.dataset.inferred || undefined, field: header.trim().toLowerCase().replace(/[^a-z0-9]+/g, '_').replace(/^_|_$/g, '').replace(/^([^a-z])/, 'f_$1') || 'field' });
            else mapping.push({ header, index, field: choice });
          });
          const keySel = box.querySelector('#dt-import-key');
          if (keySel) key = keySel.value;
          return { mapping, key };
        };
        const renderMap = () => {
          commitBtn.disabled = true;
          commitBtn.textContent = 'Import';
          previewBox.innerHTML = '';
          if (!headers.length) { mapBox.innerHTML = ''; previewBtn.disabled = true; return; }
          const keyChoices = fields.map((f) => f.key);
          mapBox.innerHTML = `
            <table class="dt-import-map"><thead><tr><th>CSV column</th><th>Field</th></tr></thead><tbody>
            ${headers.map((h, i) => { const selected = guess(h); const inferred = selected === '__create__' ? inferredFor(i) : ''; return `<tr><td>${esc(h || '(blank)')}</td><td><select class="dt-input" data-csv-col="${i}" data-inferred="${esc(inferred)}">${fieldOptions(selected, inferred)}</select></td></tr>`; }).join('')}
            </tbody></table>
            <label class="dt-label">Key column<select id="dt-import-key" class="dt-input" ${keyField ? 'disabled' : ''}>${(keyField ? [keyField.key] : keyChoices).map((k) => `<option value="${esc(k)}" ${keyField && keyField.key === k ? 'selected' : ''}>${esc((fields.find((f) => f.key === k) || {}).label || k)}</option>`).join('')}${keyField ? '' : '<option value="">A new field from the file — set it after you map columns</option>'}</select></label>
            <p class="dt-sub">The key has to be one of the mapped fields. Create the column above, then pick it here if this directory does not have a key yet.</p>`;
          const keySel = box.querySelector('#dt-import-key');
          const refreshKey = () => {
            if (keyField || !keySel) return;
            const mapped = readMapping().mapping.map((m) => m.field).filter(Boolean);
            const current = keySel.value;
            const opts = mapped.map((k) => `<option value="${esc(k)}">${esc(k)}</option>`).join('');
            keySel.innerHTML = opts || '<option value="">Map a column first</option>';
            if (mapped.includes(current)) keySel.value = current;
          };
          mapBox.querySelectorAll('select').forEach((sel) => { sel.onchange = () => { commitBtn.disabled = true; commitBtn.textContent = 'Import'; previewBox.innerHTML = ''; refreshKey(); }; });
          refreshKey();
          previewBtn.disabled = false;
        };
        box.querySelector('#dt-csv-file').onchange = () => {
          const file = box.querySelector('#dt-csv-file').files[0];
          csvText = '';
          headers = [];
          commitBtn.disabled = true;
          if (!file) { renderMap(); return; }
          const reader = new FileReader();
          reader.onload = () => {
            csvText = String(reader.result || '');
            const rows = parseCsv(csvText);
            headers = (rows[0] || []).map((h) => String(h).trim());
            csvRows = rows.slice(1);
            renderMap();
          };
          reader.readAsText(file);
        };
        const armCommit = (res) => {
          const write = importWillWrite(res);
          commitBtn.disabled = !write;
          commitBtn.textContent = write ? 'Import' : 'Nothing to import';
        };
        const payload = () => {
          const { mapping, key } = readMapping();
          const mode = (box.querySelector('input[name="dt-import-mode"]:checked') || {}).value || 'upsert';
          return { csv: csvText, mode, key, mapping };
        };
        previewBtn.onclick = async () => {
          const body = payload();
          if (!body.key) { this.toast('Choose the key column', 'err'); return; }
          if (!body.mapping.length) { this.toast('Map at least the key column', 'err'); return; }
          previewBtn.disabled = true;
          try {
            const res = await api('POST', `/api/data/tables/${encodeURIComponent(table.id)}/import/preview`, body);
            const line = (rows, empty) => (rows && rows.length) ? rows.map((r) => `<li>Row ${esc(r.row)}: ${esc(r.message || r.key || '')}</li>`).join('') : `<li>${empty}</li>`;
            previewBox.innerHTML = `
              <div class="dt-note"><strong>${res.adds || 0}</strong> to add, <strong>${res.updates || 0}</strong> to update, <strong>${res.unchanged || 0}</strong> unchanged, <strong>${res.skips || 0}</strong> skipped, <strong>${res.errors || 0}</strong> with errors${res.mode === 'replace' ? `, <strong>${res.removed || 0}</strong> existing rows will be removed` : ''}.</div>
              ${(res.new_fields || []).length ? `<p class="dt-sub">New fields: ${res.new_fields.map((f) => esc(f.label + ' (' + typeLabel(f.type) + ')')).join(', ')}</p>` : ''}
              <div class="dt-history"><section><h3>Skipped</h3><ul>${line(res.skip_rows, 'None')}</ul></section><section><h3>Errors</h3><ul>${line(res.error_rows, 'None')}</ul></section></div>`;
            armCommit(res);
            this._importBody = body;
          } catch (e) { previewBox.innerHTML = `<div class="dt-error">${esc(e.message)}</div>`; commitBtn.disabled = true; }
          finally { previewBtn.disabled = false; }
        };
        commitBtn.onclick = async () => {
          if (!this._importBody) return;
          commitBtn.disabled = true;
          try {
            const res = await api('POST', `/api/data/tables/${encodeURIComponent(table.id)}/import`, this._importBody);
            this.toast(`Imported ${res.adds || 0} added, ${res.updates || 0} updated, ${res.unchanged || 0} unchanged`);
            box.closest('.dt-modal-overlay').remove();
            this.openTable(table.id);
          } catch (e) { this.toast(e.message, 'err'); commitBtn.disabled = false; }
        };
      });
    },

    async openInEditor(layoutId) {
      const link = document.querySelector('.nav-link[data-page="editor"]');
      if (link) link.click();
      if (typeof Editor !== 'undefined') {
        try { await Editor.fetchAll(); Editor.switchToLayout(layoutId); } catch (_) {}
      }
    },
  };

  DT.importWillWrite = importWillWrite;
  DT.nextSort = nextSort;
  DT.sortLabels = sortLabels;
  DT.draftIsBlank = draftIsBlank;
  DT.recordById = recordById;
  DT.buildGridHtml = buildGridHtml;
  window.DataTables = DT;
})();
