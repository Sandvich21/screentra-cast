/* Layout editor: Show on Trigger section for every widget type. */
(function () {
  'use strict';
  if (typeof Editor === 'undefined') return;

  const DAYS = [['0', 'Sun'], ['1', 'Mon'], ['2', 'Tue'], ['3', 'Wed'], ['4', 'Thu'], ['5', 'Fri'], ['6', 'Sat']];
  const OPS = [
    ['eq', '='], ['neq', '!='], ['gt', '>'], ['gte', '>='], ['lt', '<'], ['lte', '<='],
    ['contains', 'contains'], ['empty', 'is empty'], ['not_empty', 'is not empty'], ['true', 'is true'], ['false', 'is false']
  ];
  const inputStyle = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);box-sizing:border-box;';
  const esc = (v) => String(v == null ? '' : v).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

  function canViewData() {
    return !!(window.ScreentraPermissions && window.ScreentraPermissions.can && window.ScreentraPermissions.can('data_view'));
  }

  function defaultTrigger() {
    return {
      enabled: false,
      time: { enabled: false, action: 'show', mode: 'daily', start_time: '08:00', end_time: '17:00', days: [], duration_immediate: true, duration_start: '', duration_hours: 1, duration_minutes: 0 },
      data: { enabled: false, action: 'show', root: { type: 'group', op: 'and', rules: [] } }
    };
  }

  function triggerOf(widget) {
    const raw = widget && widget.props && widget.props.show_on_trigger;
    const base = defaultTrigger();
    if (!raw || typeof raw !== 'object') return base;
    return {
      enabled: !!raw.enabled,
      time: Object.assign({}, base.time, raw.time || {}),
      data: Object.assign({}, base.data, raw.data || {}, { root: (raw.data && raw.data.root) || base.data.root })
    };
  }

  function saveTrigger(editor, widget, trigger) {
    const live = (editor.currentLayout && editor.currentLayout.widgets || []).find((item) => item.id === widget.id) || widget;
    live.props = live.props || {};
    if (!trigger.enabled) {
      live.props.show_on_trigger = { enabled: false };
    } else {
      live.props.show_on_trigger = trigger;
    }
    editor.selectedWidget = live;
    if (editor.saveCurrent) editor.saveCurrent({ silent: true });
  }

  async function loadCatalog() {
    if (!canViewData()) return [];
    try {
      const res = await fetch('/api/data/trigger-catalog');
      if (!res.ok) return [];
      const data = await res.json();
      return data.tables || [];
    } catch (_) { return []; }
  }

  function fieldSelect(tables, field, prefix) {
    field = field || {};
    const table = tables.find((item) => item.id === field.table_id) || tables[0] || { columns: [] };
    const tableOpts = tables.map((item) => `<option value="${esc(item.id)}" ${item.id === (field.table_id || table.id) ? 'selected' : ''}>${esc(item.name)}</option>`).join('');
    const colOpts = (table.columns || []).map((col) => `<option value="${esc(col.key)}" ${col.key === field.column ? 'selected' : ''}>${esc(col.label || col.key)}</option>`).join('');
    const row = field.row || { mode: 'latest' };
    return `<div data-sot-field="${esc(prefix)}" style="display:grid;gap:4px;margin:4px 0;">
      <select data-sot-table class="select" style="${inputStyle}">${tableOpts || '<option value="">No tables</option>'}</select>
      <select data-sot-column class="select" style="${inputStyle}">${colOpts || '<option value="">No columns</option>'}</select>
      <select data-sot-row-mode class="select" style="${inputStyle}">
        <option value="latest" ${(!row.mode || row.mode === 'latest') ? 'selected' : ''}>Latest row</option>
        <option value="match" ${row.mode === 'match' ? 'selected' : ''}>Row where key equals</option>
        <option value="id" ${row.mode === 'id' ? 'selected' : ''}>Row id</option>
      </select>
      <input data-sot-key-column value="${esc(row.key_column || '')}" placeholder="Key column" class="text-input" style="${inputStyle}${row.mode === 'match' ? '' : 'display:none;'}">
      <input data-sot-key-value value="${esc(row.key_value || '')}" placeholder="Key value" class="text-input" style="${inputStyle}${row.mode === 'match' ? '' : 'display:none;'}">
      <input data-sot-row-id value="${esc(row.id || '')}" placeholder="Row id" class="text-input" style="${inputStyle}${row.mode === 'id' ? '' : 'display:none;'}">
    </div>`;
  }

  function ruleHtml(tables, rule, index) {
    rule = rule || { type: 'compare', left: { kind: 'field' }, op: 'eq', right: { kind: 'const', value: '' } };
    if (rule.type === 'group') {
      return `<div data-sot-rule="${index}" data-sot-kind="group" style="border:1px solid var(--border,#30363d);border-radius:6px;padding:6px;margin:6px 0;">
        <div style="display:flex;gap:6px;align-items:center;"><select data-sot-group-op class="select"><option value="and" ${rule.op !== 'or' ? 'selected' : ''}>AND</option><option value="or" ${rule.op === 'or' ? 'selected' : ''}>OR</option></select>
        <button type="button" class="btn btn-secondary btn-sm" data-sot-add-rule>Add rule</button>
        <button type="button" class="btn btn-secondary btn-sm" data-sot-remove-rule>Remove group</button></div>
        ${(rule.rules || []).map((child, childIndex) => ruleHtml(tables, child, index + '.' + childIndex)).join('')}
      </div>`;
    }
    const left = rule.left || { kind: 'field' };
    const right = rule.right || { kind: 'const', value: '' };
    const needsRight = !['empty', 'not_empty', 'true', 'false'].includes(rule.op);
    return `<div data-sot-rule="${index}" data-sot-kind="compare" style="border:1px solid var(--border,#30363d);border-radius:6px;padding:6px;margin:6px 0;">
      <select data-sot-left-kind class="select" style="${inputStyle}">
        <option value="field" ${left.kind !== 'calc' ? 'selected' : ''}>Table field</option>
        <option value="calc" ${left.kind === 'calc' ? 'selected' : ''}>Calculation</option>
      </select>
      <div data-sot-left-field ${left.kind === 'calc' ? 'hidden' : ''}>${fieldSelect(tables, left.kind === 'calc' ? (left.args && left.args[0]) : left, 'left')}</div>
      <div data-sot-left-calc ${left.kind === 'calc' ? '' : 'hidden'}>
        <select data-sot-calc-op class="select" style="${inputStyle}"><option value="sum" ${left.op === 'sum' ? 'selected' : ''}>Sum</option><option value="count" ${left.op === 'count' ? 'selected' : ''}>Count</option><option value="diff" ${left.op === 'diff' ? 'selected' : ''}>Difference</option></select>
        ${fieldSelect(tables, (left.args && left.args[0]) || {}, 'calc0')}
        ${fieldSelect(tables, (left.args && left.args[1]) || {}, 'calc1')}
      </div>
      <select data-sot-op class="select" style="${inputStyle}">${OPS.map((op) => `<option value="${op[0]}" ${rule.op === op[0] ? 'selected' : ''}>${op[1]}</option>`).join('')}</select>
      <div data-sot-right ${needsRight ? '' : 'hidden'}>
        <select data-sot-right-kind class="select" style="${inputStyle}">
          <option value="const" ${right.kind !== 'field' ? 'selected' : ''}>Constant</option>
          <option value="field" ${right.kind === 'field' ? 'selected' : ''}>Another table field</option>
        </select>
        <input type="text" data-sot-const value="${esc(right.kind === 'field' ? '' : (right.value == null ? '' : right.value))}" placeholder="Comparison value" class="text-input" style="${inputStyle}${right.kind === 'field' ? 'display:none;' : ''}">
        <div data-sot-right-field ${right.kind === 'field' ? '' : 'hidden'}>${fieldSelect(tables, right, 'right')}</div>
      </div>
      <button type="button" class="btn btn-secondary btn-sm" data-sot-remove-rule>Remove rule</button>
    </div>`;
  }

  function readField(root) {
    if (!root) return { kind: 'field', table_id: '', column: '', row: { mode: 'latest' } };
    const mode = (root.querySelector('[data-sot-row-mode]') || {}).value || 'latest';
    const row = { mode };
    if (mode === 'match') {
      row.key_column = (root.querySelector('[data-sot-key-column]') || {}).value || '';
      row.key_value = (root.querySelector('[data-sot-key-value]') || {}).value || '';
    }
    if (mode === 'id') row.id = (root.querySelector('[data-sot-row-id]') || {}).value || '';
    return {
      kind: 'field',
      table_id: (root.querySelector('[data-sot-table]') || {}).value || '',
      column: (root.querySelector('[data-sot-column]') || {}).value || '',
      row
    };
  }

  function readRule(node) {
    if (!node) return null;
    if (node.getAttribute('data-sot-kind') === 'group') {
      const rules = Array.from(node.children).filter((child) => child.hasAttribute('data-sot-rule')).map(readRule).filter(Boolean);
      return { type: 'group', op: (node.querySelector('[data-sot-group-op]') || {}).value || 'and', rules };
    }
    const leftKind = (node.querySelector('[data-sot-left-kind]') || {}).value || 'field';
    let left;
    if (leftKind === 'calc') {
      left = {
        kind: 'calc',
        op: (node.querySelector('[data-sot-calc-op]') || {}).value || 'sum',
        args: [readField(node.querySelector('[data-sot-field="calc0"]')), readField(node.querySelector('[data-sot-field="calc1"]'))]
      };
    } else {
      left = readField(node.querySelector('[data-sot-field="left"]'));
    }
    const op = (node.querySelector('[data-sot-op]') || {}).value || 'eq';
    let right = null;
    if (!['empty', 'not_empty', 'true', 'false'].includes(op)) {
      const rightKind = (node.querySelector('[data-sot-right-kind]') || {}).value || 'const';
      right = rightKind === 'field' ? readField(node.querySelector('[data-sot-field="right"]')) : { kind: 'const', value: (node.querySelector('[data-sot-const]') || {}).value || '' };
    }
    return { type: 'compare', left, op, right };
  }

  function collectWarnings(trigger, tables) {
    const warnings = [];
    if (!trigger.enabled || !trigger.data || !trigger.data.enabled) return warnings;
    const ids = new Set((tables || []).map((table) => table.id));
    const cols = {};
    (tables || []).forEach((table) => { cols[table.id] = new Set((table.columns || []).map((col) => col.key)); });
    function walk(node) {
      if (!node) return;
      if (node.rules) { node.rules.forEach(walk); return; }
      const fields = [];
      if (node.left && node.left.kind === 'calc') fields.push.apply(fields, node.left.args || []);
      else if (node.left) fields.push(node.left);
      if (node.right && node.right.kind === 'field') fields.push(node.right);
      fields.forEach((field) => {
        if (!field.table_id) return;
        if (!ids.has(field.table_id)) warnings.push('A referenced table is missing or was deleted. The widget stays visible until the rule is fixed.');
        else if (field.column && cols[field.table_id] && !cols[field.table_id].has(field.column)) warnings.push('A referenced column is missing or was renamed. The widget stays visible until the rule is fixed.');
      });
    }
    walk(trigger.data.root);
    return Array.from(new Set(warnings));
  }

  function sectionHtml(widget, tables) {
    const trigger = triggerOf(widget);
    const time = trigger.time;
    const data = trigger.data;
    const days = (time.days || []).map(String);
    const warnings = collectWarnings(trigger, tables);
    return `<details class="tpl-prop-section" data-section="trigger" open>
      <summary><span>Show on Trigger</span><small data-section-flag="trigger"></small></summary>
      <div class="tpl-prop-section-body" data-section-body="trigger" data-show-on-trigger>
        <div class="prop-group"><label style="display:flex;align-items:flex-start;gap:.5rem;"><input type="checkbox" style="width:auto;flex:0 0 auto;margin-top:3px;" data-sot-enabled ${trigger.enabled ? 'checked' : ''}><span>Enable Show on Trigger</span></label>
        <small class="tpl-field-help" style="display:block;color:#888;">Off by default, so existing layouts keep every widget visible. The editor canvas always shows the widget.</small></div>
        <div data-sot-body ${trigger.enabled ? '' : 'hidden'}>
          <div class="prop-group"><label style="display:flex;align-items:flex-start;gap:.5rem;"><input type="checkbox" style="width:auto;flex:0 0 auto;margin-top:3px;" data-sot-time-enabled ${time.enabled ? 'checked' : ''}><span>Time trigger</span></label></div>
          <div data-sot-time ${time.enabled ? '' : 'hidden'}>
            <div class="prop-group"><label>Action</label><select data-sot-time-action class="select" style="${inputStyle}"><option value="show" ${time.action !== 'hide' ? 'selected' : ''}>Show the widget while the trigger is active</option><option value="hide" ${time.action === 'hide' ? 'selected' : ''}>Hide the widget while the trigger is active</option></select></div>
            <div class="prop-group"><label>Mode</label><select data-sot-time-mode class="select" style="${inputStyle}"><option value="daily" ${time.mode !== 'duration' ? 'selected' : ''}>Every day</option><option value="duration" ${time.mode === 'duration' ? 'selected' : ''}>Duration</option></select></div>
            <div data-sot-daily ${time.mode === 'duration' ? 'hidden' : ''}>
              <div class="prop-group"><label>On time</label><input type="time" data-sot-start value="${esc(time.start_time || '08:00')}" class="text-input" style="${inputStyle}"></div>
              <div class="prop-group"><label>Off time</label><input type="time" data-sot-end value="${esc(time.end_time || '17:00')}" class="text-input" style="${inputStyle}"></div>
              <div class="prop-group"><label>Days</label><div style="display:flex;flex-wrap:wrap;gap:6px;">${DAYS.map((day) => `<label style="font-size:.8em;display:flex;align-items:center;gap:4px;"><input type="checkbox" style="width:auto;flex:0 0 auto;" data-sot-day="${day[0]}" ${!days.length || days.indexOf(day[0]) >= 0 ? 'checked' : ''}> ${day[1]}</label>`).join('')}</div><small class="tpl-field-help">Leave every day checked for every day. Windows that cross midnight stay active after midnight.</small></div>
            </div>
            <div data-sot-duration ${time.mode === 'duration' ? '' : 'hidden'}>
              <div class="prop-group"><label style="display:flex;align-items:flex-start;gap:.5rem;"><input type="checkbox" style="width:auto;flex:0 0 auto;margin-top:3px;" data-sot-immediate ${time.duration_immediate !== false ? 'checked' : ''}><span>Start immediately when saved</span></label></div>
              <div class="prop-group"><label>Start date and time</label><input type="datetime-local" data-sot-duration-start value="${esc(String(time.duration_start || '').slice(0, 16))}" class="text-input" style="${inputStyle}"></div>
              <div class="prop-group"><label>Hours</label><input type="number" min="0" max="8784" data-sot-hours value="${esc(String(time.duration_hours == null ? 1 : time.duration_hours))}" class="text-input" style="${inputStyle}"></div>
              <div class="prop-group"><label>Minutes</label><input type="number" min="0" max="59" data-sot-minutes value="${esc(String(time.duration_minutes == null ? 0 : time.duration_minutes))}" class="text-input" style="${inputStyle}"></div>
            </div>
          </div>
          <div class="prop-group"><label style="display:flex;align-items:flex-start;gap:.5rem;"><input type="checkbox" style="width:auto;flex:0 0 auto;margin-top:3px;" data-sot-data-enabled ${data.enabled ? 'checked' : ''} ${canViewData() ? '' : 'disabled'}><span>Data-table condition</span></label>
          ${canViewData() ? '' : '<small class="tpl-field-help" style="display:block;color:#888;">Data-table conditions need permission to view data tables.</small>'}</div>
          <div data-sot-data ${data.enabled && canViewData() ? '' : 'hidden'}>
            <div class="prop-group"><label>Action</label><select data-sot-data-action class="select" style="${inputStyle}"><option value="show" ${data.action !== 'hide' ? 'selected' : ''}>Show the widget when the condition is true</option><option value="hide" ${data.action === 'hide' ? 'selected' : ''}>Hide the widget when the condition is true</option></select></div>
            <div data-sot-rules>${ruleHtml(tables, data.root && data.root.rules ? data.root : { type: 'group', op: 'and', rules: data.root && data.root.type === 'compare' ? [data.root] : [] }, '0')}</div>
            <button type="button" class="btn btn-secondary btn-sm" data-sot-add-top-rule>Add rule</button>
            <button type="button" class="btn btn-secondary btn-sm" data-sot-add-group>Add AND/OR group</button>
          </div>
          <p class="tpl-field-help" style="color:#888;">If both a time trigger and a data condition are set, the widget shows only when both allow it. Times use the server time zone, matching layout schedules.</p>
          ${warnings.map((text) => `<p class="tpl-field-help" data-sot-warning style="color:#f59e0b;">${esc(text)}</p>`).join('')}
        </div>
      </div>
    </details>`;
  }

  function readTrigger(root, previous) {
    const trigger = triggerOf({ props: { show_on_trigger: previous } });
    trigger.enabled = !!(root.querySelector('[data-sot-enabled]') || {}).checked;
    trigger.time.enabled = !!(root.querySelector('[data-sot-time-enabled]') || {}).checked;
    trigger.time.action = (root.querySelector('[data-sot-time-action]') || {}).value || 'show';
    trigger.time.mode = (root.querySelector('[data-sot-time-mode]') || {}).value || 'daily';
    trigger.time.start_time = (root.querySelector('[data-sot-start]') || {}).value || '08:00';
    trigger.time.end_time = (root.querySelector('[data-sot-end]') || {}).value || '17:00';
    const checkedDays = Array.from(root.querySelectorAll('[data-sot-day]:checked')).map((el) => Number(el.getAttribute('data-sot-day')));
    trigger.time.days = checkedDays.length === 7 ? [] : checkedDays;
    trigger.time.duration_immediate = !!(root.querySelector('[data-sot-immediate]') || {}).checked;
    trigger.time.duration_start = (root.querySelector('[data-sot-duration-start]') || {}).value || '';
    trigger.time.duration_hours = Number((root.querySelector('[data-sot-hours]') || {}).value || 0);
    trigger.time.duration_minutes = Number((root.querySelector('[data-sot-minutes]') || {}).value || 0);
    if (canViewData()) {
      trigger.data.enabled = !!(root.querySelector('[data-sot-data-enabled]') || {}).checked;
      trigger.data.action = (root.querySelector('[data-sot-data-action]') || {}).value || 'show';
      const rulesRoot = root.querySelector('[data-sot-rules] [data-sot-rule]');
      trigger.data.root = readRule(rulesRoot) || { type: 'group', op: 'and', rules: [] };
    }
    return trigger;
  }

  function bind(editor, widget, tables) {
    const root = editor.el && editor.el.props && editor.el.props.querySelector('[data-show-on-trigger]');
    if (!root) return;
    const persist = () => saveTrigger(editor, widget, readTrigger(root, triggerOf(widget)));
    root.querySelectorAll('input,select,button').forEach((el) => {
      if (el.matches('button')) return;
      el.addEventListener('change', () => {
        persist();
        editor.renderProps();
      });
    });
    const addRule = (group) => {
      const trigger = readTrigger(root, triggerOf(widget));
      if (!trigger.data.root || trigger.data.root.type !== 'group') trigger.data.root = { type: 'group', op: 'and', rules: [] };
      (group || trigger.data.root).rules = (group || trigger.data.root).rules || [];
      (group || trigger.data.root).rules.push({ type: 'compare', left: { kind: 'field', table_id: (tables[0] && tables[0].id) || '', column: (tables[0] && tables[0].columns[0] && tables[0].columns[0].key) || '', row: { mode: 'latest' } }, op: 'eq', right: { kind: 'const', value: '' } });
      saveTrigger(editor, widget, trigger);
      editor.renderProps();
    };
    const addTop = root.querySelector('[data-sot-add-top-rule]');
    if (addTop) addTop.onclick = () => addRule();
    const addGroup = root.querySelector('[data-sot-add-group]');
    if (addGroup) addGroup.onclick = () => {
      const trigger = readTrigger(root, triggerOf(widget));
      if (!trigger.data.root || trigger.data.root.type !== 'group') trigger.data.root = { type: 'group', op: 'and', rules: [] };
      trigger.data.root.rules.push({ type: 'group', op: 'or', rules: [] });
      saveTrigger(editor, widget, trigger);
      editor.renderProps();
    };
    root.querySelectorAll('[data-sot-add-rule]').forEach((btn) => {
      btn.onclick = () => {
        persist();
        addRule();
      };
    });
    root.querySelectorAll('[data-sot-remove-rule]').forEach((btn) => {
      btn.onclick = () => {
        const rule = btn.closest('[data-sot-rule]');
        if (rule) rule.remove();
        persist();
        editor.renderProps();
      };
    });
  }

  const orig = Editor.renderLayoutWidgetProps;
  Editor.renderLayoutWidgetProps = function (w) {
    orig.apply(this, arguments);
    const editor = this;
    loadCatalog().then((tables) => {
      if (!editor.el || !editor.el.props || editor.selectedWidgetId !== w.id) return;
      const props = editor.el.props;
      if (props.querySelector('[data-show-on-trigger]')) return;
      const html = sectionHtml(w, tables);
      const advanced = props.querySelector('[data-section="advanced"]');
      if (advanced) advanced.insertAdjacentHTML('beforebegin', html);
      else props.insertAdjacentHTML('beforeend', html);
      bind(editor, w, tables);
    });
  };
})();
