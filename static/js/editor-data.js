/* Layout editor: data capture panel, per-widget field binding and the
 * revisions drawer. Extends the global Editor without changing its core. */
(function () {
  'use strict';
  if (typeof Editor === 'undefined') return;
  const FORM_TYPES = { textbox: 1, dropdown: 1, radio: 1, checkbox: 1, 'checkbox-list': 1 };
  const esc = (v) => String(v == null ? '' : v).replace(/[&<>"'`]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;', '`': '&#96;' })[c]);
  const inputStyle = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);box-sizing:border-box;';

  async function api(method, url, body) {
    const init = { method, headers: {} };
    if (body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
    const res = await fetch(url, init);
    const text = await res.text();
    let data = {};
    try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!res.ok) { const e = new Error(data.error || data.message || `HTTP ${res.status}`); e.status = res.status; throw e; }
    return data;
  }

  const IX = {
    cache: {},
    tables: null,
    async binding(layoutId, force) {
      if (!force && this.cache[layoutId]) return this.cache[layoutId];
      const data = await api('GET', `/api/layouts/${encodeURIComponent(layoutId)}/data-binding`);
      this.cache[layoutId] = data;
      return data;
    },
    forms: null,
    async formList(force) {
      if (!force && this.forms) return this.forms;
      try { const data = await api('GET', '/api/esign/templates'); this.forms = (data.templates || []).filter((t) => !t.archived); }
      catch (_) { this.forms = []; }
      return this.forms;
    },
    async tableList(force) {
      if (!force && this.tables) return this.tables;
      const data = await api('GET', '/api/data/tables');
      this.tables = (data.tables || []).filter((t) => !t.archived_at);
      return this.tables;
    },
    fieldTypeFor(w) {
      const p = w.props || {};
      if (w.type === 'checkbox') return { type: 'bool', config: {} };
      if (w.type === 'checkbox-list') return { type: 'multiselect', config: { options: p.options || [] } };
      if (w.type === 'dropdown' || w.type === 'radio') return { type: 'select', config: { options: p.options || [] } };
      return { type: p.multiline ? 'long_text' : 'text', config: {} };
    },
  };
  window.EditorData = IX;

  const origCanvas = Editor.renderLayoutCanvasProperties;
  Editor.renderLayoutCanvasProperties = function () {
    origCanvas.apply(this, arguments);
    const layout = this.currentLayout;
    if (!layout || !this.el.props) return;
    this.el.props.insertAdjacentHTML('beforeend', `
      <details class="tpl-prop-section" open id="ix-data-section">
        <summary><span>Data capture</span><small id="ix-data-summary">${layout.interactive ? 'loading…' : 'off'}</small></summary>
        <div class="tpl-prop-section-body" id="ix-data-body">
          ${layout.interactive ? '<p class="props-empty">Loading…</p>' : '<small class="tpl-field-help" style="color:#888;">Turn on “Interactive layout?” above to save this form into a data table.</small>'}
        </div>
      </details>
      <div class="prop-group"><button type="button" class="btn btn-secondary btn-sm" id="ix-open-revisions" style="width:100%;">🕘 Revisions…</button></div>`);
    this.el.props.querySelector('#ix-open-revisions').onclick = () => this.ixShowRevisions();
    if (layout.interactive) this.ixRenderDataPanel(layout);
  };

  Editor.ixRenderDataPanel = async function (layout, force) {
    const body = document.getElementById('ix-data-body');
    if (!body) return;
    let info, tables, forms = [];
    try {
      [info, tables] = await Promise.all([IX.binding(layout.id, force), IX.tableList(force)]);
      if (info.esign_enabled || (info.binding && info.binding.esign)) forms = await IX.formList(force);
    } catch (e) { body.innerHTML = `<small style="color:#fca5a5;">Could not load data settings: ${esc(e.message)}</small>`; return; }
    if (!document.body.contains(body) || this.currentLayout !== layout) return;
    const b = info.binding || {};
    const eb = b.esign || null;
    const summary = document.getElementById('ix-data-summary');
    if (summary) summary.textContent = info.esign_form ? `form: ${info.esign_form.name}` : info.table ? info.table.name : 'not saving';
    const formWidgets = (layout.widgets || []).filter((w) => FORM_TYPES[w.type]);
    const bound = formWidgets.filter((w) => w.props && w.props.data_field_id).length;
    const canForm = info.esign_enabled || !!eb;
    const opt = (v, cur, label) => `<option value="${esc(v)}" ${v === cur ? 'selected' : ''}>${esc(label)}</option>`;
    const curForm = eb ? forms.find((t) => t.id === eb.template_id) : null;
    const sections = curForm ? (curForm.definition.sections || []) : [];
    body.innerHTML = `
      ${canForm ? `<div class="prop-group"><label>Send submissions to</label>
        <select id="ix-target" style="${inputStyle}">${opt('table', eb ? 'form' : 'table', 'A data table')}${opt('form', eb ? 'form' : 'table', 'An e-sign form')}</select></div>` : ''}
      <div id="ix-target-table" ${eb ? 'hidden' : ''}>
      <div class="prop-group"><label>Save submissions to</label>
        <select id="ix-table" style="${inputStyle}">
          <option value="">— Don't save to a table —</option>
          ${tables.map((t) => `<option value="${esc(t.id)}" ${b.table_id === t.id ? 'selected' : ''}>${esc(t.name)}</option>`).join('')}
        </select>
        ${formWidgets.length ? `<button type="button" class="btn btn-secondary btn-sm" id="ix-from-layout" style="width:100%;margin-top:6px;">＋ Create a table from this form</button>` : ''}
      </div></div>
      ${canForm ? `<div id="ix-target-form" ${eb ? '' : 'hidden'}>
        ${info.esign_enabled ? '' : '<div style="color:#fca5a5;font-size:.8rem;margin:4px 0;">⛔ The E-signatures add-on is off; entries wait on the display until it is turned on.</div>'}
        <div class="prop-group"><label>Form</label><select id="ix-esf" style="${inputStyle}"><option value="">— Pick a form —</option>${forms.map((t) => opt(t.id, eb ? eb.template_id : '', `${t.name} (v${t.version})`)).join('')}</select></div>
        <div class="prop-group"><label>Each submission</label><select id="ix-esmode" style="${inputStyle}">${opt('entry', eb ? eb.mode : 'entry', 'Creates a new form')}${opt('append_row', eb ? eb.mode : 'entry', 'Adds a row to the person’s open form')}</select></div>
        <div id="ix-es-append" ${eb && eb.mode === 'append_row' ? '' : 'hidden'}>
          <div class="prop-group"><label>Table on the form</label><select id="ix-essec" style="${inputStyle}">${sections.map((x) => opt(x.key, eb ? eb.section : '', x.label)).join('') || '<option value="">(pick a form with a table)</option>'}</select></div>
          <div class="prop-group" style="display:flex;gap:8px;">
            <div style="flex:1;"><label>One open form per</label><select id="ix-esper" style="${inputStyle}">${[['week', 'Week (Mon–Sun)'], ['day', 'Day'], ['month', 'Month'], ['none', 'Until signed']].map(([v, l]) => opt(v, eb ? eb.period : 'week', l)).join('')}</select></div>
            <div style="flex:1;"><label>Period field shows</label><select id="ix-esanchor" style="${inputStyle}">${opt('start', eb ? eb.period_anchor : 'start', 'First day')}${opt('end', eb ? eb.period_anchor : 'start', 'Last day')}</select></div>
          </div>
        </div>
        <div class="prop-group"><label>Who is submitting</label><select id="ix-esid" style="${inputStyle}">${opt('pin', eb ? eb.identity : 'pin', 'Employee code + PIN widgets')}${opt('kiosk', eb ? eb.identity : 'pin', 'Person signed in at the linked kiosk')}${opt('anonymous', eb ? eb.identity : 'pin', 'Anyone (no sign-in)')}${opt('external', eb ? eb.identity : 'pin', 'Outside person (name + email, confirmed by email)')}</select></div>
        <div class="prop-group"><label>Signature</label><select id="ix-essig" style="${inputStyle}">${opt('1', eb && eb.signature_required === false ? '0' : '1', 'Signed later at a kiosk or in the admin')}${opt('0', eb && eb.signature_required === false ? '0' : '1', 'No signature required (sealed right away)')}</select></div>
        ${info.esign_form ? `<small class="tpl-field-help" style="display:block;color:#888;margin:-2px 0 8px;">${bound} of ${formWidgets.length} form widget${formWidgets.length === 1 ? '' : 's'} mapped. Select a widget to map it to a form field. Entries become drafts under E-Signatures › Drafts.</small>` : ''}
      </div>` : ''}
      ${info.table ? `<small class="tpl-field-help" style="display:block;color:#888;margin:-2px 0 8px;">${bound} of ${formWidgets.length} form widget${formWidgets.length === 1 ? '' : 's'} saved to a field. Table version v${esc(info.table.schema_version)}.</small>` : ''}
      ${(info.errors || []).map((m) => `<div style="color:#fca5a5;font-size:.8rem;margin:4px 0;">⛔ ${esc(m)}</div>`).join('')}
      ${(info.warnings || []).map((m) => `<div style="color:#fde68a;font-size:.8rem;margin:4px 0;">⚠ ${esc(m)}</div>`).join('')}
      <div class="prop-group"><label>Thank-you message</label><input id="ix-thanks" style="${inputStyle}" maxlength="200" value="${esc(b.thank_you_message || 'Thank you!')}"></div>
      <div class="prop-group" style="display:flex;gap:8px;">
        <div style="flex:1;"><label>Show it for (s)</label><input id="ix-thanks-s" type="number" min="1" max="60" style="${inputStyle}" value="${esc(b.thank_you_seconds || 4)}"></div>
        <div style="flex:1;"><label>Clear idle form after (s)</label><input id="ix-idle" type="number" min="0" max="3600" style="${inputStyle}" value="${esc(b.idle_seconds == null ? 60 : b.idle_seconds)}"></div>
      </div>
      <div class="prop-group"><label>Consent note (optional)</label><textarea id="ix-consent" rows="2" maxlength="1000" style="${inputStyle}" placeholder="e.g. We keep your details for 30 days.">${esc(b.consent_text || '')}</textarea></div>
      <button type="button" class="btn btn-primary btn-sm" id="ix-save-binding" style="width:100%;">Save data settings</button>
      <small class="tpl-field-help" style="display:block;color:#888;margin-top:6px;">Players use these after you publish. Each record keeps the layout revision and table version it was collected with.</small>`;
    body.querySelector('#ix-save-binding').onclick = async () => {
      const toForm = body.querySelector('#ix-target') && body.querySelector('#ix-target').value === 'form';
      let esign = null;
      if (toForm) {
        const mode = body.querySelector('#ix-esmode').value;
        esign = { template_id: body.querySelector('#ix-esf').value, mode, identity: body.querySelector('#ix-esid').value, signature_required: body.querySelector('#ix-essig').value === '1' };
        if (!esign.template_id) { window.alert('Pick a form'); return; }
        if (mode === 'append_row') { esign.section = body.querySelector('#ix-essec').value || null; esign.period = body.querySelector('#ix-esper').value; esign.period_anchor = body.querySelector('#ix-esanchor').value; }
      }
      const payload = {
        esign,
        table_id: toForm ? null : (body.querySelector('#ix-table').value || null),
        thank_you_message: body.querySelector('#ix-thanks').value.trim() || null,
        thank_you_seconds: Number(body.querySelector('#ix-thanks-s').value) || 4,
        idle_seconds: Number(body.querySelector('#ix-idle').value) || 0,
        consent_text: body.querySelector('#ix-consent').value.trim() || null,
      };
      try {
        await this.saveCurrent({ silent: true });
        IX.cache[layout.id] = await api('PUT', `/api/layouts/${encodeURIComponent(layout.id)}/data-binding`, payload);
        if (this.el.publishStatus) this.el.publishStatus.textContent = 'Data settings saved · publish to apply';
        this.ixRenderDataPanel(layout);
      } catch (e) { window.alert(`Could not save data settings: ${e.message}`); }
    };
    const target = body.querySelector('#ix-target');
    if (target) target.onchange = () => { body.querySelector('#ix-target-table').hidden = target.value === 'form'; body.querySelector('#ix-target-form').hidden = target.value !== 'form'; };
    const esMode = body.querySelector('#ix-esmode');
    const syncMode = () => {
      const append = esMode.value === 'append_row';
      body.querySelector('#ix-es-append').hidden = !append;
      const anon = body.querySelector('#ix-esid option[value="anonymous"]');
      anon.disabled = append;
      const ext = body.querySelector('#ix-esid option[value="external"]');
      if (ext) ext.disabled = append;
      if (append && ['anonymous', 'external'].includes(body.querySelector('#ix-esid').value)) body.querySelector('#ix-esid').value = 'pin';
    };
    if (esMode) { esMode.onchange = syncMode; syncMode(); }
    const esf = body.querySelector('#ix-esf');
    if (esf) esf.onchange = () => {
      const t = forms.find((x) => x.id === esf.value);
      const secs = t ? (t.definition.sections || []) : [];
      body.querySelector('#ix-essec').innerHTML = secs.map((x) => `<option value="${esc(x.key)}">${esc(x.label)}</option>`).join('') || '<option value="">(this form has no table)</option>';
    };
    const fromBtn = body.querySelector('#ix-from-layout');
    if (fromBtn) fromBtn.onclick = async () => {
      const name = window.prompt('Name for the new table', `${layout.name} data`);
      if (name == null) return;
      try {
        await this.saveCurrent({ silent: false });
        const res = await api('POST', '/api/data/tables/from-layout', { layout_id: layout.id, name: name.trim() || undefined });
        // The server bound the widgets to the new fields; take its copy.
        (res.layout.widgets || []).forEach((sw) => {
          const w = (layout.widgets || []).find((x) => x.id === sw.id);
          if (w && sw.props && sw.props.data_field_id) { w.props = w.props || {}; w.props.data_field_id = sw.props.data_field_id; }
        });
        layout.interactive = true;
        IX.tables = null;
        if (this.el.publishStatus) this.el.publishStatus.textContent = `Table “${res.table.name}” created · publish to start collecting`;
        this.ixRenderDataPanel(layout, true);
      } catch (e) { window.alert(`Could not create the table: ${e.message}`); }
    };
  };

  const origWidget = Editor.renderLayoutWidgetProps;
  Editor.renderLayoutWidgetProps = function (w) {
    origWidget.apply(this, arguments);
    const layout = this.currentLayout;
    if (!layout || !w || !FORM_TYPES[w.type] || !this.el.props) return;
    this.el.props.insertAdjacentHTML('beforeend', `
      <details class="tpl-prop-section" open id="ix-field-section">
        <summary><span>Saves to field</span><small id="ix-field-summary"></small></summary>
        <div class="tpl-prop-section-body" id="ix-field-body"><p class="props-empty">Loading…</p></div>
      </details>`);
    this.ixRenderFieldBinding(layout, w);
  };

  Editor.ixRenderFieldBinding = async function (layout, w, force) {
    const body = document.getElementById('ix-field-body');
    if (!body) return;
    let info;
    try { info = await IX.binding(layout.id, force); } catch (e) { body.innerHTML = `<small style="color:#fca5a5;">${esc(e.message)}</small>`; return; }
    if (!document.body.contains(body) || this.selectedWidget !== w) return;
    if (info.esign_form) return this.ixRenderFormFieldBinding(layout, w, info, body);
    if (!info.table) {
      body.innerHTML = '<small class="tpl-field-help" style="color:#888;">This layout isn\'t saving to a data table yet. Click an empty spot on the canvas and choose a table under “Data capture”.</small>';
      return;
    }
    const fields = (info.fields || []).filter((f) => f.hidden_in_version == null);
    const current = (w.props || {}).data_field_id || '';
    const usedElsewhere = new Set((layout.widgets || []).filter((x) => x !== w && x.props && x.props.data_field_id).map((x) => x.props.data_field_id));
    const summary = document.getElementById('ix-field-summary');
    const f = fields.find((x) => x.id === current);
    if (summary) summary.textContent = f ? f.label : 'not saved';
    body.innerHTML = `
      <div class="prop-group"><label>Field in “${esc(info.table.name)}”</label>
        <select id="ix-field" style="${inputStyle}">
          <option value="">— Not saved (goes to “New data”) —</option>
          ${fields.map((x) => `<option value="${esc(x.id)}" ${x.id === current ? 'selected' : ''}>${esc(x.label)} · ${esc(x.type)}${usedElsewhere.has(x.id) ? ' (used by another widget)' : ''}</option>`).join('')}
        </select>
      </div>
      ${current && !f ? '<div style="color:#fde68a;font-size:.8rem;">⚠ The field this widget saved to is hidden or gone. Pick another one.</div>' : ''}
      <button type="button" class="btn btn-secondary btn-sm" id="ix-add-field" style="width:100%;">＋ Add a field for this</button>`;
    body.querySelector('#ix-field').onchange = (e) => {
      w.props = w.props || {};
      if (e.target.value) w.props.data_field_id = e.target.value; else delete w.props.data_field_id;
      this.saveCurrent({ silent: true });
      if (summary) summary.textContent = e.target.value ? (fields.find((x) => x.id === e.target.value) || {}).label || '' : 'not saved';
    };
    body.querySelector('#ix-add-field').onclick = async () => {
      const label = window.prompt('Field label', (w.props && w.props.label) || 'New field');
      if (label == null || !label.trim()) return;
      const t = IX.fieldTypeFor(w);
      try {
        const res = await api('POST', `/api/data/tables/${encodeURIComponent(info.table.id)}/fields`, { label: label.trim(), type: t.type, config: t.config });
        const field = res.field || (res.fields || []).slice(-1)[0];
        w.props = w.props || {};
        if (field && field.id) w.props.data_field_id = field.id;
        await this.saveCurrent({ silent: true });
        await IX.binding(layout.id, true);
        this.ixRenderFieldBinding(layout, w);
      } catch (e) { window.alert(`Could not add the field: ${e.message}`); }
    };
  };

  /* Map a widget to a field of the bound e-sign form: f.* header fields,
   * r.* columns of the row added per submission, or the identity inputs. */
  Editor.ixRenderFormFieldBinding = function (layout, w, info, body) {
    const fields = info.fields || [];
    const current = (w.props || {}).data_field_id || '';
    const usedElsewhere = new Set((layout.widgets || []).filter((x) => x !== w && x.props && x.props.data_field_id).map((x) => x.props.data_field_id));
    const summary = document.getElementById('ix-field-summary');
    const f = fields.find((x) => x.id === current);
    if (summary) summary.textContent = f ? f.label : 'not mapped';
    const group = (title, list) => list.length ? `<optgroup label="${esc(title)}">${list.map((x) => `<option value="${esc(x.id)}" ${x.id === current ? 'selected' : ''}>${esc(x.label)}${x.required ? ' *' : ''} · ${esc(x.esign_type)}${usedElsewhere.has(x.id) ? ' (used by another widget)' : ''}</option>`).join('')}</optgroup>` : '';
    body.innerHTML = `
      <div class="prop-group"><label>Field on “${esc(info.esign_form.name)}”</label>
        <select id="ix-field" style="${inputStyle}">
          <option value="">— Not mapped (ignored) —</option>
          ${group('Form fields', fields.filter((x) => x.id.startsWith('f.')))}
          ${group('Row added per submission', fields.filter((x) => x.id.startsWith('r.')))}
          ${group('Who is submitting', fields.filter((x) => x.id.startsWith('$')))}
        </select>
      </div>
      ${current && !f ? '<div style="color:#fde68a;font-size:.8rem;">⚠ This widget is mapped to a field that is not on the form any more. Pick another one.</div>' : ''}
      ${current === '$pin' && w.type === 'textbox' ? '<small class="tpl-field-help" style="display:block;color:#888;">The PIN box hides what is typed and is never stored with the entry.</small>' : ''}
      <small class="tpl-field-help" style="display:block;color:#888;">* required for the entry to be accepted.</small>`;
    body.querySelector('#ix-field').onchange = (e) => {
      w.props = w.props || {};
      if (e.target.value) w.props.data_field_id = e.target.value; else delete w.props.data_field_id;
      if (e.target.value === '$pin' && w.type === 'textbox') w.props.masked = true;
      this.saveCurrent({ silent: true });
      if (summary) summary.textContent = e.target.value ? (fields.find((x) => x.id === e.target.value) || {}).label || '' : 'not mapped';
      this.ixRenderFormFieldBinding(layout, w, info, body);
    };
  };

  Editor.ixShowRevisions = async function () {
    const layout = this.currentLayout;
    if (!layout) return;
    const overlay = document.createElement('div');
    overlay.className = 'dt-modal-overlay';
    overlay.innerHTML = '<div class="dt-modal" role="dialog" aria-modal="true"><h3>Revisions</h3><div id="ix-rev-body">Loading…</div><div class="dt-modal-actions"><button class="btn btn-secondary" data-close>Close</button></div></div>';
    document.body.appendChild(overlay);
    const close = () => overlay.remove();
    overlay.querySelector('[data-close]').onclick = close;
    overlay.addEventListener('click', (e) => { if (e.target === overlay) close(); });
    const box = overlay.querySelector('#ix-rev-body');
    const render = async () => {
      let revs;
      try { revs = (await api('GET', `/api/layouts/${encodeURIComponent(layout.id)}/revision-history`)).revisions || []; }
      catch (e) { box.innerHTML = `<div class="dt-error">${esc(e.message)}</div>`; return; }
      if (!revs.length) { box.innerHTML = '<p class="dt-sub">Nothing published yet. Each publish keeps a snapshot here that you can compare, restore or roll back to.</p>'; return; }
      const latest = revs[0].revision;
      box.innerHTML = `<ol class="dt-timeline">${revs.map((r) => `
        <li data-rev="${esc(r.revision)}">
          <strong>Revision ${esc(r.revision)}</strong>${r.revision === latest ? ' <span class="dt-badge">live</span>' : ''}
          · ${esc(r.created_at ? new Date(r.created_at).toLocaleString() : '')}${r.published_by ? ' · ' + esc(r.published_by) : ''}
          ${r.restored_from ? ` · rolled back to ${esc(r.restored_from)}` : ''}
          ${r.data_table_id ? ` · saves to table v${esc(r.data_schema_version)}` : ''}
          ${r.note ? `<div class="dt-sub">${esc(r.note)}</div>` : ''}
          <div style="display:flex;gap:6px;margin-top:6px;flex-wrap:wrap;">
            <button class="btn btn-secondary btn-sm" data-act="diff">Compare with draft</button>
            <button class="btn btn-secondary btn-sm" data-act="restore">Restore as draft</button>
            ${r.revision !== latest ? '<button class="btn btn-secondary btn-sm" data-act="rollback">Roll back screens to this</button>' : ''}
          </div>
          <div class="ix-rev-diff dt-sub"></div>
        </li>`).join('')}</ol>`;
      box.querySelectorAll('[data-act]').forEach((btn) => {
        btn.onclick = async () => {
          const li = btn.closest('li');
          const rev = Number(li.dataset.rev);
          try {
            if (btn.dataset.act === 'diff') {
              const d = (await api('GET', `/api/layouts/${encodeURIComponent(layout.id)}/revisions/${rev}/diff?against=draft`)).diff;
              const parts = [];
              (d.added || []).forEach((x) => parts.push(`＋ ${esc(x.label)}`));
              (d.removed || []).forEach((x) => parts.push(`− ${esc(x.label)}`));
              (d.changed || []).forEach((x) => parts.push(`✎ ${esc(x.label)} (${esc(x.changes.join(', '))})`));
              (d.settings || []).forEach((x) => parts.push(`⚙ ${esc(x)}`));
              li.querySelector('.ix-rev-diff').innerHTML = parts.length ? parts.join('<br>') : 'The draft matches this revision.';
            } else if (btn.dataset.act === 'restore') {
              if (!window.confirm(`Replace the current draft with revision ${rev}? Screens keep showing the live revision until you publish.`)) return;
              await api('POST', `/api/layouts/${encodeURIComponent(layout.id)}/revisions/${rev}/restore-draft`);
              close();
              IX.cache = {};
              await this.fetchAll();
              this.switchToLayout(layout.id);
              if (this.el.publishStatus) this.el.publishStatus.textContent = `Draft restored from revision ${rev} · publish to put it on screens`;
            } else if (btn.dataset.act === 'rollback') {
              if (!window.confirm(`Put revision ${rev} back on screens now? This publishes it again as a new revision; your draft is not changed.`)) return;
              const res = await api('POST', `/api/layouts/${encodeURIComponent(layout.id)}/rollback`, { revision: rev });
              if (this.el.publishStatus) this.el.publishStatus.textContent = `Rolled back · live revision ${res.revision}`;
              render();
            }
          } catch (e) { window.alert(e.message); }
        };
      });
    };
    render();
  };

  // Show publish warnings (e.g. unbound form widgets) next to the status.
  function installPublishHook() {
    if (typeof API === 'undefined' || !API.publishLayout || API.publishLayout.__ix) return;
    const origPublish = API.publishLayout.bind(API);
    API.publishLayout = async function (id) {
      const result = await origPublish(id);
      if (result && Array.isArray(result.warnings) && result.warnings.length) {
        setTimeout(() => {
          const s = Editor.el && Editor.el.publishStatus;
          if (s) { s.textContent += ` · ⚠ ${result.warnings.length} data warning${result.warnings.length === 1 ? '' : 's'}`; s.title = result.warnings.join('\n'); }
        }, 50);
      }
      IX.cache = {};
      return result;
    };
    API.publishLayout.__ix = true;
  }
  // api.js is deferred; hook publish once it has loaded.
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', installPublishHook);
  else installPublishHook();
})();
