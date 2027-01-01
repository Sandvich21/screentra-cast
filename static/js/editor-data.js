/* Layout editor: data capture panel, per-widget field binding and the
 * revisions drawer. Extends the global Editor without changing its core. */
(function () {
  'use strict';
  if (typeof Editor === 'undefined') return;
  const FORM_TYPES = { textbox: 1, dropdown: 1, radio: 1, checkbox: 1, 'checkbox-list': 1, 'directory-person': 1, 'scanner-input': 1 };
  function usesFieldLookupConfig(w) {
    const p = (w && w.props) || {};
    return !!(p.lookup_table_id || p.match_key || p.display_key || p.source_widget_id);
  }
  function isFieldLookupWidget(w) {
    const type = (w && (w.type || w.widget_type)) || '';
    return type === 'field-lookup' || (type === 'checkin-lookup' && usesFieldLookupConfig(w));
  }
  function isLegacyCheckinWidget(w) {
    const type = (w && (w.type || w.widget_type)) || '';
    return type === 'checkin-lookup' && !isFieldLookupWidget(w);
  }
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
    formsMode: null,
    async formList(force, mode) {
      if (!force && this.forms && this.formsMode === (mode || 'off')) return this.forms;
      this.formsMode = mode || 'off';
      try {
        if (mode === 'bridge') {
          // Forms live on the separate e-sign server; the editor needs each definition for its table sections.
          const data = await api('GET', '/api/esign-bridge/templates');
          const list = (data.templates || []).slice(0, 100);
          this.forms = await Promise.all(list.map(async (t) => {
            try { const d = await api('GET', `/api/esign-bridge/templates/${encodeURIComponent(t.id)}`); return { ...t, definition: d.definition || {} }; }
            catch (_) { return { ...t, definition: {} }; }
          }));
        } else {
          // The E-sign bridge is off: there is nowhere to list forms from.
          this.forms = [];
        }
      }
      catch (_) { this.forms = []; }
      return this.forms;
    },
    async tableList() {
      // Data tables can be created or restored elsewhere in the single-page app.
      // Re-fetch whenever the selector opens so it never relies on a stale list.
      const data = await api('GET', '/api/data/tables');
      this.tables = (data.tables || []).filter((t) => !t.archived_at);
      return this.tables;
    },
    widgetFromPaletteType(type) {
      if (type === 'data-table' || type === 'data-table-display') {
        const layout = (typeof Editor !== 'undefined' && Editor.currentLayout) || null;
        const displayOnly = type === 'data-table-display' || !(layout && layout.interactive);
        return { type: 'data-table-display', props: { display_only: displayOnly, editable: !displayOnly } };
      }
      return null;
    },
    fieldTypeFor(w) {
      const p = w.props || {};
      const type = w.type || w.widget_type;
      if (type === 'checkbox') return { type: 'bool', config: {} };
      if (type === 'checkbox-list') return { type: 'multiselect', config: { options: p.options || [] } };
      if (type === 'dropdown' || type === 'radio') return { type: 'select', config: { options: p.options || [] } };
      // The directory search box saves the display name into a text column.
      if (type === 'directory-person') return { type: 'text', config: {} };
      if (type === 'scanner-input') return { type: 'text', config: {} };
      return { type: p.multiline ? 'long_text' : 'text', config: {} };
    },
  };
  window.EditorData = IX;

  const origCanvas = Editor.renderLayoutCanvasProperties;
  Editor.renderLayoutCanvasProperties = function () {
    origCanvas.apply(this, arguments);
    const layout = this.currentLayout;
    if (!layout || !this.el.props) return;
    this.el.props.insertAdjacentHTML('beforeend', `<div class="prop-group"><button type="button" class="btn btn-secondary btn-sm" id="ix-open-revisions" style="width:100%;">🕘 Revisions…</button></div>`);
    this.el.props.querySelector('#ix-open-revisions').onclick = () => this.ixShowRevisions();
  };

  /* ── "Send data to": where an interactive layout's data goes ─────────────
   * Sits directly under the Properties drop-down. One destination is a plain
   * drop-down; the checkbox turns it into a multi-select and every chosen
   * destination gets its own settings section. */
  const DEST = [
    { id: 'data', label: 'Data collection', hint: 'Built-in data tables. No add-on needed (the default).' },
    { id: 'esign', label: 'E-signature form', hint: 'Fills in a form on a separate Screentra e-sign server, through the E-sign bridge add-on.' },
    { id: 'google', label: 'Google apps', hint: 'Adds a row to a Google Sheet.' },
  ];
  const destLabel = (id) => (DEST.find((d) => d.id === id) || { label: id }).label;
  const orderDests = (list) => DEST.map((d) => d.id).filter((id) => list.includes(id));
  const FORM_LABEL_STYLE = 'display:block;margin:6px 0 2px;font-size:.78rem;color:var(--text-dim,#888);';

  function formWidgetsOf(layout) {
    return (layout.widgets || []).filter((w) => FORM_TYPES[w.type || w.widget_type]).slice().sort((a, b) => (Number(a.y) || 0) - (Number(b.y) || 0) || (Number(a.x) || 0) - (Number(b.x) || 0));
  }
  const widgetName = (w) => (w.props && (w.props.label || w.props.placeholder)) || w.type;

  // The destination a widget value goes to: explicit dest_fields first, then the legacy single data_field_id by its shape.
  function mapOf(w, dest) {
    const p = w.props || {};
    const m = (p.dest_fields || {})[dest];
    if (m) return m;
    const legacy = p.data_field_id || '';
    const esignShaped = /^(f\.|r\.|\$)/.test(legacy);
    if (dest === 'esign' && esignShaped) return legacy;
    if (dest === 'data' && legacy && !esignShaped) return legacy;
    return '';
  }
  function setMap(w, dest, value, dests) {
    w.props = w.props || {};
    const m = Object.assign({}, w.props.dest_fields || {});
    dests.forEach((d) => { if (!(d in m)) { const cur = mapOf(w, d); if (cur) m[d] = cur; } });
    if (value) m[dest] = value; else delete m[dest];
    if (Object.keys(m).length) w.props.dest_fields = m; else delete w.props.dest_fields;
    // The first destination keeps the single data_field_id that older tools read.
    const primary = m[dests[0]];
    if (primary) w.props.data_field_id = primary; else delete w.props.data_field_id;
    if (dest === 'esign' && value === '$pin' && w.type === 'textbox') w.props.masked = true;
  }
  IX.mapOf = mapOf; IX.setMap = setMap; IX.formWidgetsOf = formWidgetsOf;
  IX.widgetName = widgetName;

  function fieldLabel(fields, key) {
    const field = (fields || []).find((f) => f.key === key || f.id === key);
    return field ? (field.label || field.key) : (key || '');
  }
  function tableNameOf(tables, id) {
    const table = (tables || []).find((t) => t.id === id);
    return table ? table.name : (id || '');
  }
  function dropdownWidgets(layout) {
    return (layout && layout.widgets || []).filter((w) => (w.type || w.widget_type) === 'dropdown');
  }
  function mappedColumnKey(w, fields) {
    const mapped = mapOf(w, 'data');
    const field = (fields || []).find((f) => (f.id || f.key) === mapped);
    return field ? (field.key || field.id) : '';
  }

  function ensureRowUpdate(D) {
    D.row_update = D.row_update || { mode: 'insert', match_key: '', match_widget_id: '', on_occupied: 'refuse', guard_key: '', clear_keys: [], log_table_id: '', stamp_key: '', set_values: {} };
    D.row_update.set_values = D.row_update.set_values && typeof D.row_update.set_values === 'object' && !Array.isArray(D.row_update.set_values) ? D.row_update.set_values : {};
    return D.row_update;
  }

  // At most one widget is the match key. The sentence dropdown and the mapping Role stay on the same id.
  function setMatchWidget(D, widgetId) {
    const ru = ensureRowUpdate(D);
    ru.match_widget_id = widgetId || '';
    return ru.match_widget_id;
  }
  IX.setMatchWidget = setMatchWidget;

  function setMatchKey(D, key) {
    const ru = ensureRowUpdate(D);
    const prev = ru.match_key || '';
    ru.match_key = key || '';
    return prev;
  }
  IX.setMatchKey = setMatchKey;

  // Opening a saved layout must not clear a missing match widget. Deleting it from the canvas does.
  function clearDeletedMatchWidget(D, remainingIds) {
    const ru = D && D.row_update;
    if (!ru || !ru.match_widget_id) return false;
    if ((remainingIds || []).indexOf(ru.match_widget_id) >= 0) return false;
    ru.match_widget_id = '';
    return true;
  }
  IX.clearDeletedMatchWidget = clearDeletedMatchWidget;

  function matchWidgetMissing(D, layout) {
    const id = D && D.row_update && D.row_update.match_widget_id;
    if (!id) return false;
    return !(layout && layout.widgets || []).some((w) => w.id === id);
  }
  IX.matchWidgetMissing = matchWidgetMissing;

  function autoFillDropdown(widget, D) {
    if (!widget || !D) return false;
    const p = widget.props = widget.props || {};
    if (p.options_from !== 'table') return false;
    let changed = false;
    if (!p.options_filter_mode && !p.options_hide_filled) {
      p.options_filter_mode = 'match_value';
      if (!p.options_filter_op) p.options_filter_op = 'equals';
      changed = true;
    }
    if (!p.options_table_id && D.table_id) {
      p.options_table_id = D.table_id;
      changed = true;
    }
    const ru = D.row_update || {};
    const usesLayoutTable = !p.options_table_id || (D.table_id && p.options_table_id === D.table_id);
    if (usesLayoutTable && ru.mode === 'update' && ru.match_key && !p.options_value_key) {
      p.options_value_key = ru.match_key;
      changed = true;
    }
    return changed;
  }
  IX.autoFillDropdown = autoFillDropdown;

  // Field-by-field: table and value column follow independently. Never persists.
  function autoWireDropdowns(layout, D, prev) {
    prev = prev || {};
    const prevTable = prev.prevTableId || '';
    const prevMatch = prev.prevMatchKey || '';
    const nextTable = (D && D.table_id) || '';
    const nextMatch = (D && D.row_update && D.row_update.match_key) || '';
    let changed = false;
    dropdownWidgets(layout).forEach((w) => {
      const p = w.props = w.props || {};
      if (p.options_from !== 'table') return;
      if (prev.tableChanged) {
        const tableFollows = !p.options_table_id || (prevTable && p.options_table_id === prevTable);
        if (tableFollows && nextTable && p.options_table_id !== nextTable) {
          p.options_table_id = nextTable;
          changed = true;
        }
        const valueFollows = !p.options_value_key || (prevMatch && p.options_value_key === prevMatch);
        const usesLayoutTable = !p.options_table_id || (nextTable && p.options_table_id === nextTable);
        if (valueFollows && usesLayoutTable && nextMatch && p.options_value_key !== nextMatch) {
          p.options_value_key = nextMatch;
          changed = true;
        }
      }
      if (prev.matchKeyChanged) {
        const usesLayoutTable = !!(nextTable && p.options_table_id === nextTable);
        const valueFollows = !p.options_value_key || (prevMatch && p.options_value_key === prevMatch);
        if (usesLayoutTable && valueFollows && nextMatch && p.options_value_key !== nextMatch) {
          p.options_value_key = nextMatch;
          changed = true;
        }
      }
    });
    return changed;
  }
  IX.autoWireDropdowns = autoWireDropdowns;

  function dropdownMismatches(layout, D, tables) {
    const warnings = [];
    if (!D || !D.table_id) return warnings;
    const ru = D.row_update || {};
    const layoutTable = tableNameOf(tables, D.table_id) || D.table_id;
    dropdownWidgets(layout).forEach((w) => {
      const p = w.props || {};
      if (p.options_from !== 'table') return;
      const name = widgetName(w);
      if (p.options_table_id && p.options_table_id !== D.table_id) {
        warnings.push({
          kind: 'dropdown-table',
          widgetId: w.id,
          text: `The ${name} lists "${tableNameOf(tables, p.options_table_id) || p.options_table_id}" but this form uses "${layoutTable}".`,
          fix: `Use ${layoutTable}`,
          tableId: D.table_id,
          valueKey: ru.mode === 'update' ? (ru.match_key || '') : '',
        });
      } else if (ru.mode === 'update' && ru.match_key && p.options_table_id === D.table_id && p.options_value_key && p.options_value_key !== ru.match_key) {
        warnings.push({
          kind: 'dropdown-column',
          widgetId: w.id,
          text: `The ${name} value column does not match "${ru.match_key}".`,
          fix: `Use ${layoutTable} / ${ru.match_key}`,
          tableId: D.table_id,
          valueKey: ru.match_key,
        });
      }
    });
    return warnings;
  }
  IX.dropdownMismatches = dropdownMismatches;

  function applyDropdownFix(layout, warning) {
    const w = (layout.widgets || []).find((item) => item.id === warning.widgetId);
    if (!w) return false;
    w.props = w.props || {};
    if (warning.tableId) w.props.options_table_id = warning.tableId;
    if (warning.valueKey) w.props.options_value_key = warning.valueKey;
    return true;
  }
  IX.applyDropdownFix = applyDropdownFix;

  function updateSettingsAreDefault(D) {
    const ru = (D && D.row_update) || {};
    if (ru.mode === 'update') return false;
    if (ru.on_occupied === 'overwrite') return false;
    if (ru.match_key || ru.match_widget_id || ru.guard_key || ru.stamp_key || ru.log_table_id) return false;
    if ((ru.clear_keys || []).length) return false;
    if (setValueKeys(ru).length) return false;
    return true;
  }
  IX.updateSettingsAreDefault = updateSettingsAreDefault;

  function fieldType(field) {
    return (field && (field.type || field.field_type)) || 'text';
  }

  function dropdownFilterMode(p) {
    const mode = String((p && p.options_filter_mode) || '').trim();
    if (mode === 'hide_filled' || mode === 'only_filled' || mode === 'match_value' || mode === 'all') return mode;
    return p && p.options_hide_filled ? 'hide_filled' : 'match_value';
  }

  function dropdownFilterIdle(p) {
    const mode = dropdownFilterMode(p);
    if (mode === 'hide_filled' || mode === 'only_filled') return false;
    if (mode === 'all') return true;
    const key = String((p && p.options_filled_key) || '').trim();
    if (!key) return true;
    const op = String((p && p.options_filter_op) || 'equals').trim();
    if (op === 'empty' || op === 'filled') return false;
    return !String((p && p.options_filter_value) || '').trim();
  }

  function filterOp(raw, opts) {
    const op = String(raw || '').trim();
    const allowFilled = !opts || opts.filled !== false;
    const allowContains = !opts || opts.contains !== false;
    if (op === 'contains' && allowContains) return 'contains';
    if (op === 'filled' && allowFilled) return 'filled';
    if (op === 'empty' || op === 'none' || op === 'blank') return 'empty';
    return 'equals';
  }

  function filterOpNeedsValue(op) {
    return op !== 'filled' && op !== 'empty';
  }

  function boolFilterChoice(value) {
    const text = String(value == null ? '' : value).trim().toLowerCase();
    if (!text || text === '__none__') return '';
    if (['false', 'no', 'n', '0', 'off'].includes(text)) return 'No';
    if (['true', 'yes', 'y', '1', 'on', 'checked'].includes(text)) return 'Yes';
    return '';
  }

  function setDropdownFilterMode(p, mode) {
    p.options_filter_mode = mode;
    p.options_hide_filled = mode === 'hide_filled';
  }

  function dropdownFilterHelp(fields, filledKey, mode) {
    const field = (fields || []).find((item) => (item.key || item.id) === filledKey);
    if (mode === 'only_filled') {
      if (field && fieldType(field) === 'bool') {
        return 'This Yes/No column keeps a choice when it is Yes (true). No (false) counts as unchecked/available and is hidden.';
      }
      if (filledKey && field) {
        return 'This column keeps a choice when it has a value. Blank counts as empty and is hidden.';
      }
      return 'Yes/No: false counts as unchecked/available; true counts as checked/out. Text/other: blank counts as empty; any value counts as filled.';
    }
    if (mode === 'match_value') {
      if (field && fieldType(field) === 'bool') {
        return 'True (Yes) matches true. False (No) matches false, not blank. None matches empty / not set. Invert keeps rows that do not match. Leave the column empty to show every choice.';
      }
      return 'Matching ignores case and surrounding spaces. None matches blank, missing, or whitespace-only cells. Invert keeps rows that do not match. Leave the column empty to show every choice.';
    }
    if (field && fieldType(field) === 'bool') {
      return 'This Yes/No column hides a choice when it is Yes (true). No (false) counts as unchecked/available and stays on the list.';
    }
    if (filledKey && field) {
      return 'This column hides a choice when it has a value. Blank counts as empty and stays on the list.';
    }
    return 'Yes/No: false counts as unchecked/available; true counts as checked/out. Text/other: blank counts as empty; any value counts as filled.';
  }

  function setValueKeys(ru) {
    const values = ru && ru.set_values;
    if (!values || typeof values !== 'object' || Array.isArray(values)) return [];
    return Object.keys(values).filter(Boolean);
  }

  function formatSetValue(field, value) {
    const ty = fieldType(field);
    if (ty === 'bool') return value === true || value === 'true' || value === 'yes' || value === 'Yes' ? 'Yes' : 'No';
    if (value == null) return '';
    return String(value);
  }

  function defaultSetValue(field) {
    const ty = fieldType(field);
    if (ty === 'bool') return true;
    if (ty === 'integer' || ty === 'number') return 0;
    if (ty === 'select') {
      const options = field && field.config && Array.isArray(field.config.options) ? field.config.options : [];
      return options[0] || '';
    }
    return '';
  }

  function coerceSetValue(field, raw) {
    const ty = fieldType(field);
    if (ty === 'bool') return raw === true || raw === 'true' || raw === 'yes' || raw === 'Yes' || raw === '1';
    if (ty === 'integer') {
      const n = parseInt(raw, 10);
      return Number.isFinite(n) ? n : 0;
    }
    if (ty === 'number') {
      const n = Number(raw);
      return Number.isFinite(n) ? n : 0;
    }
    return raw == null ? '' : String(raw);
  }

  function setValueControlHtml(fields, key, value, inputStyle) {
    const field = (fields || []).find((f) => (f.key || f.id) === key) || { key, type: 'text' };
    const ty = fieldType(field);
    const id = `ix-set-value-${esc(key)}`;
    if (ty === 'bool') {
      const yes = value === true || value === 'true' || value === 'yes' || value === 'Yes';
      return `<select data-set-value="${esc(key)}" id="${id}" style="${inputStyle}"><option value="true" ${yes ? 'selected' : ''}>Yes</option><option value="false" ${yes ? '' : 'selected'}>No</option></select>`;
    }
    if (ty === 'select') {
      const options = field.config && Array.isArray(field.config.options) ? field.config.options : [];
      const current = value == null ? '' : String(value);
      return `<select data-set-value="${esc(key)}" id="${id}" style="${inputStyle}"><option value="">Choose a value</option>${options.map((opt) => `<option value="${esc(opt)}" ${current === String(opt) ? 'selected' : ''}>${esc(opt)}</option>`).join('')}</select>`;
    }
    if (ty === 'integer' || ty === 'number') {
      const step = ty === 'integer' ? '1' : 'any';
      return `<input data-set-value="${esc(key)}" id="${id}" type="number" step="${step}" value="${esc(value == null ? '' : value)}" style="${inputStyle}">`;
    }
    return `<input data-set-value="${esc(key)}" id="${id}" type="text" value="${esc(value == null ? '' : value)}" style="${inputStyle}">`;
  }

  function guessCheckedOutBool(fields) {
    for (const field of fields || []) {
      if (fieldType(field) !== 'bool') continue;
      const hay = `${field.label || ''} ${String(field.key || '').replace(/_/g, ' ')}`;
      if (/name|time/i.test(hay)) continue;
      if (/checked[-\s]?out\b/i.test(hay)) return field.key || field.id || '';
    }
    return '';
  }
  IX.guessCheckedOutBool = guessCheckedOutBool;

  function guessColumn(fields, patterns) {
    for (const field of fields || []) {
      const label = String(field.label || field.key || '').toLowerCase();
      if (patterns.some((re) => re.test(label))) return field.key || field.id || '';
    }
    return '';
  }

  function applyPreset(name, D, layout, fields, opts) {
    opts = opts || {};
    const ru = ensureRowUpdate(D);
    if (!opts.keepExisting) D._suggested = {};
    else D._suggested = D._suggested || {};
    const widgets = formWidgetsOf(layout || { widgets: [] });
    const match = widgets.find((w) => w.id === ru.match_widget_id) || widgets.find((w) => (w.type || w.widget_type) === 'dropdown') || widgets[0];
    D._presetName = name;
    if (name === 'insert') {
      ru.mode = 'insert';
      return { note: '' };
    }
    ru.mode = 'update';
    if (match && !ru.match_widget_id) ru.match_widget_id = match.id;
    if (match && !ru.match_key) {
      const mapped = mappedColumnKey(match, fields);
      if (mapped) ru.match_key = mapped;
    }
    if (name === 'signout') {
      if (!opts.keepExisting) {
        ru.on_occupied = 'refuse';
        ru.clear_keys = [];
        ru.set_values = {};
      }
      const checkedOut = guessCheckedOutBool(fields);
      const guard = checkedOut || guessColumn(fields, [/checked[-\s]?out\s*name/, /checked.?out.?name/]);
      const stamp = guessColumn(fields, [/checked[-\s]?out\s*time/, /checked.?out.?(time|at)/]);
      if (guard && (!opts.keepExisting || !ru.guard_key)) { ru.guard_key = guard; D._suggested.guard_key = true; }
      if (stamp && (!opts.keepExisting || !ru.stamp_key)) { ru.stamp_key = stamp; D._suggested.stamp_key = true; }
      if (checkedOut && (!opts.keepExisting || !setValueKeys(ru).length)) {
        ru.set_values = Object.assign({}, ru.set_values || {}, { [checkedOut]: true });
        D._suggested.set_values = true;
      }
      const drop = widgets.find((w) => w.id === ru.match_widget_id && (w.type || w.widget_type) === 'dropdown');
      if (drop) {
        drop.props = drop.props || {};
        if (drop.props.options_from === 'table' && guard && (!opts.keepExisting || dropdownFilterIdle(drop.props))) {
          setDropdownFilterMode(drop.props, 'hide_filled');
          drop.props.options_filled_key = guard;
          D._suggested.options_filled_key = drop.id;
        }
      }
      return { note: '' };
    }
    if (name === 'return') {
      if (!opts.keepExisting) {
        ru.on_occupied = 'overwrite';
        ru.set_values = {};
      }
      const checkedOut = guessCheckedOutBool(fields);
      const guard = ru.guard_key || checkedOut || guessColumn(fields, [/checked[-\s]?out\s*name/, /checked.?out.?name/]);
      if (guard && !ru.guard_key) { ru.guard_key = guard; D._suggested.guard_key = true; }
      const stamp = guessColumn(fields, [/checked[-\s]?in\s*time/, /checked.?in.?(time|at)/]);
      if (stamp && (!opts.keepExisting || !ru.stamp_key)) { ru.stamp_key = stamp; D._suggested.stamp_key = true; }
      if (checkedOut) {
        if (!opts.keepExisting || !setValueKeys(ru).length) {
          ru.set_values = Object.assign({}, ru.set_values || {}, { [checkedOut]: false });
          D._suggested.set_values = true;
        }
        if (!opts.keepExisting) ru.clear_keys = [];
      } else if (!opts.keepExisting || !(ru.clear_keys || []).length) {
        const written = widgets.map((w) => mappedColumnKey(w, fields)).filter((key) => key && key !== ru.match_key);
        const clears = [];
        written.concat(guard ? [guard] : []).forEach((key) => { if (key && key !== ru.match_key && clears.indexOf(key) < 0) clears.push(key); });
        ru.clear_keys = clears;
      }
      const drop = widgets.find((w) => w.id === ru.match_widget_id && (w.type || w.widget_type) === 'dropdown');
      if (drop) {
        drop.props = drop.props || {};
        if (drop.props.options_from === 'table' && guard && (!opts.keepExisting || dropdownFilterIdle(drop.props))) {
          setDropdownFilterMode(drop.props, 'only_filled');
          drop.props.options_filled_key = guard;
          D._suggested.options_filled_key = drop.id;
        }
      }
      return { note: '' };
    }
    return { note: '' };
  }
  IX.applyPreset = applyPreset;

  function clientWarnings(layout, D, tables, fields) {
    const warnings = [];
    const ru = (D && D.row_update) || {};
    const updating = ru.mode === 'update';
    const widgets = formWidgetsOf(layout || { widgets: [] });
    if (updating && !D.table_id) warnings.push({ text: 'Choose the table to update.', control: 'ix-table' });
    if (updating && !ru.match_widget_id) warnings.push({ text: 'Choose a widget to match. No match widget is chosen.', control: 'ix-match-widget' });
    if (updating && ru.match_widget_id && matchWidgetMissing(D, layout)) warnings.push({ text: 'The match widget was removed. Choose a widget...', control: 'ix-match-widget' });
    if (updating && !ru.match_key) warnings.push({ text: 'Choose the match column.', control: 'ix-match-key' });
    if (updating && ru.match_key && fields && fields.length && !fields.some((f) => f.key === ru.match_key)) {
      warnings.push({ text: 'The match column is hidden or no longer in the table.', control: 'ix-match-key' });
    }
    if (updating && ru.on_occupied !== 'overwrite' && !ru.guard_key) {
      warnings.push({ text: 'Refuse is on, so choose the field that blocks checkout when it is filled.', control: 'ix-guard-key', more: true });
    }
    dropdownMismatches(layout, D, tables).forEach((item) => warnings.push(Object.assign({ more: false }, item)));
    if (updating && ru.match_key && (ru.clear_keys || []).indexOf(ru.match_key) >= 0) {
      warnings.push({ text: 'Clear these fields includes the match column.', control: 'ix-clear', more: true });
    }
    if (updating) {
      const written = new Set(widgets.map((w) => mappedColumnKey(w, fields)).filter(Boolean));
      const overlap = (ru.clear_keys || []).filter((key) => written.has(key) && key !== ru.match_key);
      if (overlap.length) warnings.push({ text: 'Clear these fields includes a column that a widget writes to.', control: 'ix-clear', more: true, info: true });
      const setKeys = setValueKeys(ru);
      if (ru.match_key && setKeys.indexOf(ru.match_key) >= 0) {
        warnings.push({ text: 'Also set these columns includes the match column.', control: 'ix-set-values' });
      }
      const clearOverlap = setKeys.filter((key) => (ru.clear_keys || []).indexOf(key) >= 0);
      if (clearOverlap.length) {
        warnings.push({ text: 'A column is both cleared and set to a fixed value on submit.', control: 'ix-set-values', more: true });
      }
      const widgetOverlap = setKeys.filter((key) => written.has(key) && key !== ru.match_key);
      if (widgetOverlap.length) {
        warnings.push({ text: 'A widget writes a column that is also set to a fixed value on submit.', control: 'ix-set-values', info: true });
      }
    }
    if (updating && ru.log_table_id && D.table_id && ru.log_table_id === D.table_id) {
      warnings.push({ text: 'The log table is the same table as the directory being updated.', control: 'ix-log-table', more: true });
    }
    const missingMaps = widgets.filter((w) => {
      const mapped = mapOf(w, 'data');
      return mapped && fields && fields.length && !fields.some((f) => (f.id || f.key) === mapped);
    }).length;
    if (missingMaps) warnings.push({ text: `${missingMaps} widget${missingMaps === 1 ? '' : 's'} save to a field that is hidden or gone.`, control: 'mapping' });
    if (updating && ru.guard_key) {
      dropdownWidgets(layout).forEach((w) => {
        const p = w.props || {};
        if (p.options_from === 'table' && dropdownFilterMode(p) === 'hide_filled' && p.options_filled_key && p.options_filled_key !== ru.guard_key) {
          warnings.push({ text: `The drop-down hides rows by ${fieldLabel(fields, p.options_filled_key)}, but checkout is blocked by ${fieldLabel(fields, ru.guard_key)}.`, info: true });
        }
      });
    }
    return warnings;
  }
  IX.clientWarnings = clientWarnings;

  function summaryText(layout, D, tables, fields) {
    const ru = (D && D.row_update) || {};
    const table = tableNameOf(tables, D && D.table_id) || 'the chosen table';
    const widgets = formWidgetsOf(layout || { widgets: [] });
    if (ru.mode !== 'update') {
      const mapped = widgets.filter((w) => mapOf(w, 'data')).length;
      return `On submit: adds a new row to "${table}" with ${mapped} field${mapped === 1 ? '' : 's'}.`;
    }
    const matchWidget = widgets.find((w) => w.id === ru.match_widget_id);
    const matchName = matchWidget ? widgetName(matchWidget) : 'the match widget';
    const parts = [`On submit: updates 1 row in "${table}" where "${fieldLabel(fields, ru.match_key) || 'the match column'}" = the ${matchName}.`];
    widgets.forEach((w) => {
      const key = mappedColumnKey(w, fields);
      if (key) parts.push(`Writes ${widgetName(w)} -> ${fieldLabel(fields, key)}.`);
    });
    if (ru.on_occupied === 'overwrite') parts.push('Overwrites a row that already has a value.');
    else if (ru.guard_key) parts.push(`Refuses if ${fieldLabel(fields, ru.guard_key)} is already filled.`);
    if ((ru.clear_keys || []).length) parts.push(`Clears ${ru.clear_keys.length} field${ru.clear_keys.length === 1 ? '' : 's'}.`);
    setValueKeys(ru).forEach((key) => {
      const field = (fields || []).find((f) => (f.key || f.id) === key);
      parts.push(`Sets ${fieldLabel(fields, key)} to ${formatSetValue(field, ru.set_values[key])}.`);
    });
    if (ru.stamp_key) parts.push(`Writes the time to ${fieldLabel(fields, ru.stamp_key)}.`);
    if (ru.log_table_id) parts.push(`Also adds a history row to "${tableNameOf(tables, ru.log_table_id) || ru.log_table_id}".`);
    return parts.join(' ');
  }
  IX.summaryText = summaryText;

  function moreOptionsSummary(D, tables, fields) {
    const ru = (D && D.row_update) || {};
    const bits = [];
    bits.push(ru.on_occupied === 'overwrite' ? 'Overwrites if already filled' : 'Refuses if already out');
    bits.push((ru.clear_keys || []).length ? `Clears ${ru.clear_keys.length} field${ru.clear_keys.length === 1 ? '' : 's'}` : 'Clears none');
    bits.push(setValueKeys(ru).length ? `Sets ${setValueKeys(ru).length} column${setValueKeys(ru).length === 1 ? '' : 's'}` : 'Sets none');
    bits.push(ru.stamp_key ? `Stamps ${fieldLabel(fields, ru.stamp_key)}` : 'No time stamp');
    bits.push(ru.log_table_id ? `Logs to ${tableNameOf(tables, ru.log_table_id) || ru.log_table_id}` : 'No log');
    return bits.join(' · ');
  }
  IX.moreOptionsSummary = moreOptionsSummary;

  function moreOptionsShouldOpen(D, warnings) {
    const ru = (D && D.row_update) || {};
    if ((warnings || []).some((w) => w.more)) return true;
    if (ru.on_occupied === 'overwrite') return true;
    if (ru.guard_key || ru.stamp_key || ru.log_table_id) return true;
    if ((ru.clear_keys || []).length) return true;
    if (setValueKeys(ru).length) return true;
    return false;
  }
  IX.moreOptionsShouldOpen = moreOptionsShouldOpen;

  async function ensureLayoutDraft(editor) {
    const layout = editor && editor.currentLayout;
    if (!layout) return null;
    if (editor._ixDraft && editor._ixDraft.layoutId === layout.id) return editor._ixDraft;
    const info = await IX.binding(layout.id);
    editor._ixDraft = draftFrom(info, layout);
    return editor._ixDraft;
  }
  IX.ensureLayoutDraft = ensureLayoutDraft;

  function draftFrom(info, layout) {
    const b = info.binding || {};
    const dests = orderDests(info.destinations || ['data']);
    const eb = b.esign || { template_id: '', mode: 'entry', identity: 'pin', signature_required: true, period: 'week', period_anchor: 'start' };
    let g = b.google;
    if (!g) {
      g = { spreadsheet: '', sheet: 'Sheet1', include_meta: true, columns: formWidgetsOf(layout).map((w) => ({ widget_id: w.id, header: String(widgetName(w)).slice(0, 100) })) };
    }
    return {
      layoutId: layout.id, destinations: dests, multi: !!b.multi || dests.length > 1, table_id: b.table_id || null, esign: JSON.parse(JSON.stringify(eb)),
      google: JSON.parse(JSON.stringify(g)), thank_you_message: b.thank_you_message || 'Thank you!', thank_you_seconds: b.thank_you_seconds || 4,
      idle_seconds: b.idle_seconds == null ? 60 : b.idle_seconds, consent_text: b.consent_text || '', dirty: false,
      row_update: {
        mode: (b.row_update && b.row_update.mode) === 'update' ? 'update' : 'insert',
        match_key: (b.row_update && b.row_update.match_key) || '',
        match_widget_id: (b.row_update && b.row_update.match_widget_id) || '',
        on_occupied: (b.row_update && b.row_update.on_occupied) === 'overwrite' ? 'overwrite' : 'refuse',
        guard_key: (b.row_update && b.row_update.guard_key) || '',
        clear_keys: (b.row_update && b.row_update.clear_keys) || [],
        log_table_id: (b.row_update && b.row_update.log_table_id) || '',
        stamp_key: (b.row_update && b.row_update.stamp_key) || '',
        set_values: (b.row_update && b.row_update.set_values && typeof b.row_update.set_values === 'object' && !Array.isArray(b.row_update.set_values)) ? Object.assign({}, b.row_update.set_values) : {},
      },
    };
  }

  // Open by default on the canvas pane; folded away while a widget is being edited (the pane keeps its own state).
  Editor._ixOpenState = { canvas: true, widget: false };

  const origDelete = Editor.deleteSelectedWidget;
  if (typeof origDelete === 'function') {
    Editor.deleteSelectedWidget = function () {
      const layout = this.currentLayout;
      origDelete.apply(this, arguments);
      const D = this._ixDraft;
      if (D && layout && D.layoutId === layout.id) {
        const remaining = (this.currentLayout && this.currentLayout.widgets || []).map((w) => w.id);
        if (clearDeletedMatchWidget(D, remaining)) D.dirty = true;
      }
    };
  }

  const origWire = Editor._wirePaneSelector;
  Editor._wirePaneSelector = function () {
    origWire.apply(this, arguments);
    this.ixRenderDestMenu();
  };

  Editor.ixRenderDestMenu = async function (force) {
    const root = this.el && this.el.props && this.el.props.querySelector('#ix-dest-root');
    let layout = this.currentLayout;
    if (!root) return;
    if (!layout) {
      root.innerHTML = '<div class="ix-dest"><small class="tpl-field-help" style="color:#888;">Select a layout to view its data settings.</small></div>';
      return;
    }
    root.innerHTML = '<div class="ix-dest"><label class="ix-dest-title">Send data to</label><small class="tpl-field-help" style="color:#888;">Loading…</small></div>';
    let info, tables, forms = [];
    try {
      [info, tables] = await Promise.all([IX.binding(layout.id, force), IX.tableList(force)]);
      if (info.esign_enabled || (info.binding && info.binding.esign)) forms = await IX.formList(force, info.esign_mode);
    } catch (e) { root.innerHTML = `<div class="ix-dest"><small style="color:#fca5a5;">Could not load data settings: ${esc(e.message)}</small></div>`; return; }
    if (!document.body.contains(root) || !this.currentLayout || this.currentLayout.id !== layout.id) return;
    layout = this.currentLayout;
    let D = this._ixDraft && this._ixDraft.layoutId === layout.id && !force ? this._ixDraft : null;
    if (!D) D = this._ixDraft = draftFrom(info, layout);
    if (D.table_id && !(D._fields && D._fields.tableId === D.table_id)) {
      try {
        const detail = await api('GET', `/api/data/tables/${encodeURIComponent(D.table_id)}`);
        D._fields = { tableId: D.table_id, table: detail.table || null, fields: (detail.fields || []).filter((f) => f && f.hidden_in_version == null) };
      } catch (_) { D._fields = { tableId: D.table_id, fields: [] }; }
    }
    if (!D._printLoaded || force) {
      try {
        const [templates, printers, triggers] = await Promise.all([
          api('GET', '/api/label-templates').catch(() => ({ templates: [] })),
          api('GET', '/api/printers').catch(() => ({ printers: [] })),
          api('GET', `/api/layouts/${encodeURIComponent(layout.id)}/print-triggers`).catch(() => ({ triggers: [] })),
        ]);
        D._labelTemplates = templates.templates || [];
        D._printers = printers.printers || [];
        D._printTriggers = (triggers.triggers || []).map((t) => ({
          template_id: t.template_id || '',
          event: t.event || 'submit',
          target: t.target === 'printer' ? 'printer' : 'same_client',
          printer_id: t.printer_id || '',
          copies: Math.max(1, Math.min(5, Number(t.copies) || 1)),
          enabled: t.enabled !== false,
        }));
        D._printLoaded = true;
      } catch (_) {
        D._labelTemplates = D._labelTemplates || [];
        D._printers = D._printers || [];
        D._printTriggers = D._printTriggers || [];
        D._printLoaded = true;
      }
    }
    this.ixPaintDestMenu(root, layout, info, tables, forms, D);
  };

  Editor.ixPaintDestMenu = function (root, layout, info, tables, forms, D) {
    const self = this;
    if (this.currentLayout && layout && this.currentLayout.id === layout.id) layout = this.currentLayout;
    const addonOn = !!info.esign_enabled;
    const opt = (v, cur, label, extra) => `<option value="${esc(v)}" ${v === cur ? 'selected' : ''} ${extra || ''}>${esc(label)}</option>`;
    const optionLabel = (d) => d.id === 'esign' && !addonOn ? `${d.label} (E-sign bridge is off)` : d.label;
    const pickHtml = D.multi
      ? `<details class="ix-multipick" id="ix-pick-multi"><summary id="ix-pick-summary" style="${inputStyle}cursor:pointer;">${esc(D.destinations.map(destLabel).join(' + ') || 'Choose…')}</summary>
          <div class="ix-multipick-list" style="border:1px solid var(--border,#30363d);border-radius:6px;padding:6px 8px;margin-top:2px;">
            ${DEST.map((d) => `<label style="display:flex;gap:6px;align-items:flex-start;margin:3px 0;${d.id === 'esign' && !addonOn && !D.destinations.includes('esign') ? 'opacity:.55;' : ''}"><input type="checkbox" data-dest="${d.id}" ${D.destinations.includes(d.id) ? 'checked' : ''} ${d.id === 'esign' && !addonOn && !D.destinations.includes('esign') ? 'disabled' : ''}><span><b>${esc(optionLabel(d))}</b><br><small style="color:#888;">${esc(d.hint)}</small></span></label>`).join('')}
          </div></details>`
      : `<select id="ix-pick" style="${inputStyle}">${DEST.map((d) => opt(d.id, D.destinations[0] || 'data', optionLabel(d), d.id === 'esign' && !addonOn && D.destinations[0] !== 'esign' ? 'disabled' : '')).join('')}</select>`;
    const saved = orderDests(info.destinations || []);
    const savedText = (info.binding ? saved : []).map(destLabel).join(' + ') || 'Data collection (not saving yet)';
    const widgetMode = !!this.selectedWidget && this.paneMode !== 'layout';
    if (widgetMode) {
      this.ixPaintWidgetDestMenu(root, layout, info, tables, forms, D);
      return;
    }
    const open = this._ixOpenState.canvas;
    root.innerHTML = `
      ${layout.interactive ? '' : '<div role="status" style="margin:0 0 8px;padding:7px 8px;border-radius:6px;background:rgba(245,158,11,.12);border:1px solid #b45309;color:#fde68a;font-size:.8rem;">Data settings are available here, but submissions require Interactive to be enabled in Layout properties.</div>'}
      <div class="ix-dest" id="ix-dest" style="margin:0 0 10px;padding:8px;border:1px solid var(--border,#30363d);border-radius:8px;">
        <label class="ix-dest-title" for="${D.multi ? 'ix-pick-summary' : 'ix-pick'}" style="display:block;font-weight:700;font-size:.85rem;margin-bottom:4px;">Send data to</label>
        ${pickHtml}
        <label style="display:flex;align-items:center;gap:6px;margin:8px 0 2px;font-size:.82rem;cursor:pointer;"><input type="checkbox" id="ix-multi" ${D.multi ? 'checked' : ''}> Send to more than one destination</label>
        <small class="tpl-field-help" style="display:block;color:#888;">${D.multi ? 'Each entry goes to every destination you tick. If one is down, the others still get it and it is retried.' : 'Each entry goes to this one destination.'}</small>
        <details id="ix-dest-details" ${open ? 'open' : ''} style="margin-top:8px;">
          <summary style="cursor:pointer;font-weight:600;font-size:.82rem;">Settings <small id="ix-dest-state" style="font-weight:400;color:#888;">${D.dirty ? '· unsaved changes' : '· ' + esc(savedText)}</small></summary>
          <div id="ix-dest-body" style="margin-top:6px;"></div>
        </details>
      </div>`;
    const body = root.querySelector('#ix-dest-body');
    const markDirty = () => { D.dirty = true; const st = root.querySelector('#ix-dest-state'); if (st) st.textContent = '· unsaved changes'; if (self.ixRefreshDataLinkPills) self.ixRefreshDataLinkPills(); };
    root.querySelector('#ix-dest-details').addEventListener('toggle', (e) => { self._ixOpenState.canvas = e.target.open; });
    const repaint = () => self.ixPaintDestMenu(root, self.currentLayout || layout, info, tables, forms, D);

    const pick = root.querySelector('#ix-pick');
    if (pick) pick.onchange = () => { D.destinations = [pick.value]; markDirty(); repaint(); };
    root.querySelectorAll('[data-dest]').forEach((cb) => cb.onchange = () => {
      const chosen = DEST.map((d) => d.id).filter((id) => { const el = root.querySelector(`[data-dest="${id}"]`); return el && el.checked; });
      if (!chosen.length) { cb.checked = true; return; }
      D.destinations = chosen; markDirty();
      const sum = root.querySelector('#ix-pick-summary'); if (sum) sum.textContent = chosen.map(destLabel).join(' + ');
      paintSections();
    });
    root.querySelector('#ix-multi').onchange = (e) => {
      D.multi = e.target.checked;
      if (!D.multi) D.destinations = D.destinations.slice(0, 1);
      markDirty(); repaint();
    };

    const sectionBox = (id, title, inner) => `<div class="ix-sec" data-sec="${id}" style="margin:8px 0;padding:8px;border:1px solid var(--border,#30363d);border-radius:8px;${D.multi ? '' : 'border:0;padding:0;'}">${D.multi ? `<div style="font-weight:700;font-size:.82rem;margin-bottom:4px;">${esc(title)}</div>` : ''}${inner}</div>`;

    const liveLayout = () => self.currentLayout || layout;
    const liveWidget = (id) => ((liveLayout().widgets || []).find((item) => item.id === id));
    const formWidgets = formWidgetsOf(layout);

    // — Data collection —
    const dataPanel = () => {
      const t = info.data && info.data.table;
      const mapped = formWidgets.filter((w) => mapOf(w, 'data')).length;
      const ru = D.row_update || { mode: 'insert' };
      const updating = ru.mode === 'update';
      const shownTables = tables.filter((x) => !x.archived_at || x.id === D.table_id);
      const logs = tables.filter((x) => !x.archived_at);
      const fields = (D._fields && D._fields.tableId === D.table_id && D._fields.fields) || [];
      const col = (selected, blank) => `<option value="">${blank}</option>` + fields.map((f) => `<option value="${esc(f.key)}" ${selected === f.key ? 'selected' : ''}>${esc(f.label || f.key)}</option>`).join('');
      const clears = new Set(ru.clear_keys || []);
      const suggested = D._suggested || {};
      const tableOpts = `<option value="">${updating ? '— Choose a table —' : "— Don't save to a table —"}</option>` + (shownTables.length ? shownTables : tables).map((x) => `<option value="${esc(x.id)}" ${D.table_id === x.id ? 'selected' : ''}>${esc(x.name)}</option>`).join('');
      const matchMissing = matchWidgetMissing(D, layout);
      const matchWidgetValue = matchMissing ? '' : (ru.match_widget_id || '');
      const widgetOpts = `<option value="">Choose a widget...</option>` + formWidgets.map((w) => `<option value="${esc(w.id)}" ${matchWidgetValue === w.id ? 'selected' : ''}>${esc(widgetName(w))}</option>`).join('');
      const warnings = clientWarnings(layout, D, tables, fields);
      const moreOpen = self._ixMoreOptionsOpen == null ? moreOptionsShouldOpen(D, warnings) : !!self._ixMoreOptionsOpen;
      const suggestedMark = (key) => suggested[key] ? ' <small class="ix-suggested">Suggested</small>' : '';
      const setEntries = setValueKeys(ru);
      const unusedSetCols = fields.filter((f) => f.key && f.key !== ru.match_key && setEntries.indexOf(f.key) < 0);
      const setRowsHtml = setEntries.map((key) => {
        const colOpts = fields.map((f) => `<option value="${esc(f.key)}" ${f.key === key ? 'selected' : ''} ${f.key === ru.match_key ? 'disabled' : ''}>${esc(f.label || f.key)}</option>`).join('');
        return `<div class="ix-set-row"><select data-set-key="${esc(key)}" style="${inputStyle}">${colOpts}</select>${setValueControlHtml(fields, key, ru.set_values[key], inputStyle)}<button type="button" class="btn btn-secondary btn-sm ix-set-remove" data-set-remove="${esc(key)}" title="Remove">×</button></div>`;
      }).join('');
      const sentence = updating
        ? `<div class="ix-sentence">When submitted, <select id="ix-submit-mode" style="${inputStyle}"><option value="insert">Add a new row</option><option value="update" selected>Update the matching row</option></select> in <select id="ix-table" style="${inputStyle}">${tableOpts}</select> where <select id="ix-match-key" style="${inputStyle}">${col(ru.match_key, 'Choose a column')}</select> matches <select id="ix-match-widget" style="${inputStyle}">${widgetOpts}</select>.</div>`
        : `<div class="ix-sentence">When submitted, <select id="ix-submit-mode" style="${inputStyle}"><option value="insert" selected>Add a new row</option><option value="update">Update the matching row</option></select> to <select id="ix-table" style="${inputStyle}">${tableOpts}</select>.</div>`;
      return sectionBox('data', 'Data collection', `
        <div class="ix-presets"><span>Start from:</span>
          <button type="button" class="btn btn-secondary btn-sm" data-preset="signout">Laptop sign-out</button>
          <button type="button" class="btn btn-secondary btn-sm" data-preset="return">Laptop return</button>
          <button type="button" class="btn btn-secondary btn-sm" data-preset="insert">New submission</button>
        </div>
        ${D._presetNote ? `<small class="ix-map-muted" style="display:block;margin:4px 0 6px;">${esc(D._presetNote)}</small>` : ''}
        ${sentence}
        ${!updating && formWidgets.length ? `<button type="button" class="btn btn-secondary btn-sm" id="ix-from-layout" style="width:100%;margin:6px 0;">＋ Create a table from this form</button>` : ''}
        <div class="ix-summary-ok">${esc(summaryText(layout, D, tables, fields))}</div>
        ${warnings.map((item) => `<div class="ix-warn${item.info ? ' is-info' : ''}">⚠ ${esc(item.text)}${item.fix ? ` <button type="button" class="btn btn-secondary btn-sm" data-dd-fix="${esc(item.widgetId)}" data-dd-table="${esc(item.tableId || '')}" data-dd-value="${esc(item.valueKey || '')}">${esc(item.fix)}</button>` : ''}</div>`).join('')}
        <div id="ix-update-box" ${updating ? '' : 'hidden'}>
          <div class="prop-group ix-set-values" id="ix-set-values">
            <label>Also set these columns on submit${suggestedMark('set_values')}</label>
            <small class="tpl-field-help" style="display:block;color:#888;margin-bottom:.35rem;">Write a fixed value without adding a form widget. A laptop return can set Checked Out to No and leave the last borrower's name in place.</small>
            ${setRowsHtml || '<small class="ix-map-muted" style="display:block;margin:0 0 .35rem;">No extra columns are set yet.</small>'}
            <button type="button" class="btn btn-secondary btn-sm" id="ix-add-set-value" ${unusedSetCols.length ? '' : 'disabled'}>+ Add column to set</button>
          </div>
          <details class="ix-more-options" id="ix-more-options" ${moreOpen ? 'open' : ''}>
            <summary>More options (optional) · ${esc(moreOptionsSummary(D, tables, fields))}${warnings.some((w) => w.more) ? ' · ⚠' : ''}</summary>
            <div class="ix-more-options-body">
              <div class="prop-group"><label>If the field already has a value</label><select id="ix-occupied" style="${inputStyle}"><option value="refuse" ${ru.on_occupied === 'overwrite' ? '' : 'selected'}>Refuse and say it is already checked out</option><option value="overwrite" ${ru.on_occupied === 'overwrite' ? 'selected' : ''}>Overwrite it</option></select></div>
              <div class="prop-group" id="ix-guard-wrap" ${ru.on_occupied === 'overwrite' ? 'hidden' : ''}><label>Block checkout when this field is filled${suggestedMark('guard_key')}</label><select id="ix-guard-key" style="${inputStyle}">${col(ru.guard_key, 'Choose a column')}</select><small class="tpl-field-help" style="display:block;color:#888;">If this column already has a value, the submit is refused and the kiosk says it is already checked out.</small></div>
              <div class="prop-group" id="ix-clear"><label>Clear these fields</label>${fields.length ? fields.map((f) => { const source = formWidgets.filter((w) => { const mapped = mapOf(w, 'data'); const field = (D._fields && D._fields.fields || []).find((x) => (x.id || x.key) === mapped); return field && (field.key || field.id) === f.key; }).map(widgetName); return `<label style="display:flex;gap:.4rem;align-items:center;margin:.15rem 0;"><input type="checkbox" data-clear-key="${esc(f.key)}" ${clears.has(f.key) ? 'checked' : ''}> <span>${esc(f.label || f.key)}${source.length ? `<small class="ix-map-muted"> · filled by ${esc(source.join(', '))}</small>` : ''}</span></label>`; }).join('') : '<small class="tpl-field-help">Choose a table to pick columns. A check-in clears the checked-out name.</small>'}</div>
              <div class="prop-group"><label>Write the time to${suggestedMark('stamp_key')}</label><select id="ix-stamp-key" style="${inputStyle}">${col(ru.stamp_key, "Don't write a time")}</select></div>
              <div class="prop-group"><label>Also log a new row to</label><select id="ix-log-table" style="${inputStyle}"><option value="">Don't keep a separate log</option>${logs.map((x) => `<option value="${esc(x.id)}" ${ru.log_table_id === x.id ? 'selected' : ''}>${esc(x.name)}</option>`).join('')}</select><small class="tpl-field-help" style="display:block;color:#888;">Optional separate table for a checkout or check-in history row.</small></div>
            </div>
          </details>
        </div>
        ${t && t.id === D.table_id ? `<small class="tpl-field-help" style="display:block;color:#888;margin:-2px 0 6px;">Table version v${esc(t.schema_version)}.</small>` : ''}
        ${(info.data && info.data.errors || []).map((m) => `<div style="color:#fca5a5;font-size:.8rem;margin:4px 0;">⛔ ${esc(m)}</div>`).join('')}
        ${(info.data && info.data.warnings || []).slice(0, 3).map((m) => `<div style="color:#fde68a;font-size:.8rem;margin:4px 0;">⚠ ${esc(m)}</div>`).join('')}`);
    };

    const printPanel = () => {
      const templates = D._labelTemplates || [];
      const printers = D._printers || [];
      const triggers = D._printTriggers && D._printTriggers.length ? D._printTriggers : [{ template_id: '', event: 'submit', target: 'same_client', printer_id: '', copies: 1, enabled: false }];
      const templateOpts = (selected) => `<option value="">— Choose a label template —</option>` + templates.map((t) => {
        const id = t.layout_id || t.id;
        return `<option value="${esc(id)}" ${id === selected ? 'selected' : ''}>${esc(t.name || id)}</option>`;
      }).join('');
      const printerOpts = (selected) => `<option value="">— Choose a printer —</option>` + printers.map((p) => {
        const label = [p.client_name, p.model, p.serial].filter(Boolean).join(' · ');
        return `<option value="${esc(p.id)}" ${p.id === selected ? 'selected' : ''}>${esc(label || p.id)}</option>`;
      }).join('');
      const rows = triggers.map((trig, index) => {
        const chosen = templates.find((t) => (t.layout_id || t.id) === trig.template_id);
        const mismatch = chosen && chosen.table_id && D.table_id && chosen.table_id !== D.table_id;
        return `<div class="ix-print-trigger" data-print-index="${index}" style="margin:8px 0;padding:8px;border:1px solid var(--border,#30363d);border-radius:8px;">
          <label style="display:flex;gap:.4rem;align-items:center;"><input type="checkbox" data-print-enabled="${index}" ${trig.enabled ? 'checked' : ''}> When submitted, print a label</label>
          <div class="prop-group" style="margin-top:6px;"><label>Label template</label><select data-print-template="${index}" style="${inputStyle}">${templateOpts(trig.template_id)}</select></div>
          ${mismatch ? `<div class="ix-warn">⚠ This template reads a different table than this layout saves to. The printed fields may be blank.</div>` : ''}
          <div class="prop-group"><label>Printer</label><select data-print-target="${index}" style="${inputStyle}"><option value="same_client" ${trig.target !== 'printer' ? 'selected' : ''}>This kiosk's printer</option><option value="printer" ${trig.target === 'printer' ? 'selected' : ''}>A specific printer</option></select></div>
          <div class="prop-group" ${trig.target === 'printer' ? '' : 'hidden'}><label>Specific printer</label><select data-print-printer="${index}" style="${inputStyle}">${printerOpts(trig.printer_id)}</select></div>
          <div class="prop-group"><label>Copies</label><input type="number" min="1" max="5" data-print-copies="${index}" style="${inputStyle}" value="${esc(String(trig.copies || 1))}"></div>
          ${triggers.length > 1 ? `<button type="button" class="btn btn-secondary btn-sm" data-print-remove="${index}">Remove</button>` : ''}
        </div>`;
      }).join('');
      return sectionBox('print', 'When submitted, print a label', `
        <small class="tpl-field-help" style="display:block;color:#888;margin-bottom:6px;">Each enabled rule prints after a successful save. Every enabled rule runs, in order.</small>
        ${rows}
        <button type="button" class="btn btn-secondary btn-sm" id="ix-print-add">+ Add another label</button>`);
    };

    // — E-signature form —
    const esignPanel = () => {
      const eb = D.esign;
      const curForm = forms.find((t) => t.id === eb.template_id);
      const sections = curForm ? (curForm.definition.sections || []) : [];
      const f = info.esign && info.esign.form;
      const mapped = formWidgets.filter((w) => mapOf(w, 'esign')).length;
      return sectionBox('esign', 'E-signature form', `
        ${addonOn ? '' : '<div style="color:#fca5a5;font-size:.8rem;margin:4px 0;">⛔ The E-sign bridge add-on is off. Turn it on and pair it under System › Add-ons; until then entries wait on the display.</div>'}
        ${info.esign_mode === 'bridge' ? '<small class="tpl-field-help" style="display:block;color:#888;margin:0 0 6px;">🔗 Forms come from the paired e-sign server (E-sign bridge). Code + PIN and kiosk entries need it reachable; anonymous and email entries wait in a queue while it is not.</small>' : ''}
        <div class="prop-group"><label>Form</label><select id="ix-esf" style="${inputStyle}"><option value="">— Pick a form —</option>${forms.map((t) => opt(t.id, eb.template_id, `${t.name} (v${t.version})`)).join('')}</select></div>
        <div class="prop-group"><label>Each submission</label><select id="ix-esmode" style="${inputStyle}">${opt('entry', eb.mode, 'Creates a new form')}${opt('append_row', eb.mode, 'Adds a row to the person’s open form')}</select></div>
        <div id="ix-es-append" ${eb.mode === 'append_row' ? '' : 'hidden'}>
          <div class="prop-group"><label>Table on the form</label><select id="ix-essec" style="${inputStyle}">${sections.map((x) => opt(x.key, eb.section, x.label)).join('') || '<option value="">(pick a form with a table)</option>'}</select></div>
          <div class="prop-group" style="display:flex;gap:8px;">
            <div style="flex:1;"><label>One open form per</label><select id="ix-esper" style="${inputStyle}">${[['week', 'Week (Mon–Sun)'], ['day', 'Day'], ['month', 'Month'], ['none', 'Until signed']].map(([v, l]) => opt(v, eb.period || 'week', l)).join('')}</select></div>
            <div style="flex:1;"><label>Period field shows</label><select id="ix-esanchor" style="${inputStyle}">${opt('start', eb.period_anchor || 'start', 'First day')}${opt('end', eb.period_anchor || 'start', 'Last day')}</select></div>
          </div>
        </div>
        <div class="prop-group"><label>Who is submitting</label><select id="ix-esid" style="${inputStyle}">${opt('pin', eb.identity, 'Employee code + PIN widgets')}${opt('kiosk', eb.identity, 'Person signed in at the linked kiosk')}${opt('anonymous', eb.identity, 'Anyone (no sign-in)')}${opt('external', eb.identity, 'Outside person (name + email, confirmed by email)')}</select></div>
        <div class="prop-group"><label>Signature</label><select id="ix-essig" style="${inputStyle}">${opt('1', eb.signature_required === false ? '0' : '1', 'Signed later at a kiosk or in the admin')}${opt('0', eb.signature_required === false ? '0' : '1', 'No signature required (sealed right away)')}</select></div>
        ${f ? `<small class="tpl-field-help" style="display:block;color:#888;margin:-2px 0 6px;">${mapped} of ${formWidgets.length} form widget${formWidgets.length === 1 ? '' : 's'} mapped. Select a widget to map it to a form field. ${'Entries become drafts on the e-sign server (see E-sign bridge › Entries).'}</small>` : ''}
        ${(info.esign && info.esign.errors || []).map((m) => `<div style="color:#fca5a5;font-size:.8rem;margin:4px 0;">⛔ ${esc(m)}</div>`).join('')}
        ${(info.esign && info.esign.warnings || []).slice(0, 3).map((m) => `<div style="color:#fde68a;font-size:.8rem;margin:4px 0;">⚠ ${esc(m)}</div>`).join('')}`);
    };

    // — Google apps —
    const googlePanel = () => {
      const g = D.google, gs = info.google || {};
      const cols = new Map((g.columns || []).map((c) => [c.widget_id, c.header]));
      const connect = gs.configured
        ? `<div class="ix-google-state ok" style="font-size:.8rem;margin:2px 0 6px;color:#86efac;">✔ Google is connected as <b>${esc(gs.client_email)}</b>. Share your spreadsheet with that address as an editor.</div>`
        : `<div class="ix-google-state off" style="font-size:.82rem;margin:2px 0 8px;padding:8px;border-radius:6px;background:rgba(245,158,11,.12);border:1px solid #b45309;color:#fde68a;">
            <b>Google is not connected yet.</b> You can set this up now and save; entries are kept and sent as soon as Google is connected.${gs.error ? `<div style="color:#fca5a5;margin-top:4px;">⛔ ${esc(gs.error)}</div>` : ''}
            <button type="button" class="btn btn-primary btn-sm" id="ix-g-connect" style="width:100%;margin-top:6px;">Connect Google…</button></div>`;
      return sectionBox('google', 'Google apps (Sheets)', `
        ${connect}
        <div id="ix-g-connect-form" hidden style="margin:0 0 8px;">
          <small class="tpl-field-help" style="display:block;color:#aaa;margin-bottom:4px;">1) In Google Cloud, enable the <b>Google Sheets API</b>. 2) Create a <b>service account</b> and a <b>JSON key</b>. 3) Paste the key file here. It is stored on this server only and never shown again.</small>
          <textarea id="ix-g-key" rows="4" spellcheck="false" style="${inputStyle}font-family:ui-monospace,monospace;font-size:.72rem;" placeholder='{"type": "service_account", "client_email": "…", "private_key": "…"}'></textarea>
          <div style="display:flex;gap:6px;margin-top:4px;"><button type="button" class="btn btn-primary btn-sm" id="ix-g-save-key" style="flex:1;">Connect</button><button type="button" class="btn btn-secondary btn-sm" id="ix-g-cancel-key">Cancel</button></div>
          <div id="ix-g-key-msg" style="font-size:.78rem;margin-top:4px;"></div>
        </div>
        <div class="prop-group"><label>Spreadsheet link or ID</label><input id="ix-g-sheet" style="${inputStyle}" placeholder="https://docs.google.com/spreadsheets/d/…" value="${esc(g.spreadsheet || '')}"></div>
        <div class="prop-group" style="display:flex;gap:8px;align-items:flex-end;">
          <div style="flex:1;"><label>Tab name</label><input id="ix-g-tab" style="${inputStyle}" maxlength="100" value="${esc(g.sheet || 'Sheet1')}"></div>
          <button type="button" class="btn btn-secondary btn-sm" id="ix-g-check" ${gs.configured ? '' : 'disabled title="Connect Google first"'}>Check</button>
        </div>
        <div id="ix-g-check-msg" style="font-size:.78rem;margin:2px 0 6px;"></div>
        <div class="prop-group"><label>Columns (one per widget, in this order)</label>
          <div id="ix-g-cols">${formWidgets.length ? formWidgets.map((w) => `<div style="display:flex;gap:6px;align-items:center;margin:3px 0;"><input type="checkbox" data-gcol="${esc(w.id)}" ${cols.has(w.id) ? 'checked' : ''} aria-label="Send ${esc(widgetName(w))}" style="width:auto;flex:none;margin:0;"><input data-ghead="${esc(w.id)}" maxlength="100" value="${esc(cols.get(w.id) || widgetName(w))}" style="${inputStyle}flex:1;width:auto;min-width:0;" aria-label="Column title for ${esc(widgetName(w))}"></div>`).join('') : '<small style="color:#888;">Add form widgets (text boxes, drop-downs…) to the layout first.</small>'}</div>
        </div>
        <label style="display:flex;gap:6px;align-items:center;font-size:.8rem;"><input type="checkbox" id="ix-g-meta" ${g.include_meta !== false ? 'checked' : ''}> Also add “Received at”, “Display” and “Record id”</label>
        <small class="tpl-field-help" style="display:block;color:#888;margin-top:4px;">Row 1 of the tab should read: <b>${esc([...(g.columns || []).map((c) => c.header), ...(g.include_meta !== false ? ['Received at', 'Display', 'Record id'] : [])].join(' | ') || '—')}</b>. Each entry adds one row.</small>
        ${gs.configured ? '<button type="button" class="btn btn-secondary btn-sm" id="ix-g-disconnect" style="margin-top:6px;">Disconnect Google</button>' : ''}
        ${(info.google_report && info.google_report.errors || []).map((m) => `<div style="color:#fca5a5;font-size:.8rem;margin:4px 0;">⛔ ${esc(m)}</div>`).join('')}
        ${(info.google_report && info.google_report.warnings || []).map((m) => `<div style="color:#fde68a;font-size:.8rem;margin:4px 0;">⚠ ${esc(m)}</div>`).join('')}`);
    };

    const mappingFields = () => {
      const raw = (D._fields && D._fields.tableId === D.table_id && D._fields.fields) || (info.data && info.data.fields) || [];
      return raw.map((f) => Object.assign({}, f, { id: f.id || f.key, key: f.key || f.id, label: f.label || f.key || f.id })).filter((f) => f.id);
    };

    const mappingPanel = () => {
      const fields = mappingFields();
      const table = (D._fields && D._fields.tableId === D.table_id && D._fields.table) || (info.data && info.data.table) || tables.find((t) => t.id === D.table_id);
      const ru = D.row_update || {};
      const rows = formWidgets.map((w) => {
        const p = w.props || {};
        const current = mapOf(w, 'data');
        const usedHere = new Set(formWidgets.filter((other) => other.id !== w.id).map((other) => mapOf(other, 'data')).filter(Boolean));
        const role = ru.match_widget_id === w.id ? 'match' : (p.fill_from && p.fill_from !== 'none' ? 'fill' : '');
        const matchFields = `<option value="">Choose a column</option>` + fields.map((f) => `<option value="${esc(f.key)}" ${ru.match_key === f.key ? 'selected' : ''}>${esc(f.label)}</option>`).join('');
        let sourceSettings = self._widgetDataSettingsHtml ? self._widgetDataSettingsHtml(w) : '';
        if (D.destinations.includes('esign')) {
          const esignFields = (info.esign && info.esign.fields) || [];
          const esignCurrent = mapOf(w, 'esign');
          sourceSettings += `<div class="prop-group"><label>E-signature form field</label><select data-extra-map="esign" data-widget="${esc(w.id)}" style="${inputStyle}"><option value="">— Not mapped —</option>${esignFields.map((f) => `<option value="${esc(f.id)}" ${esignCurrent === f.id ? 'selected' : ''}>${esc(f.label || f.id)}</option>`).join('')}</select></div>`;
        }
        if (D.destinations.includes('google')) {
          const g = (info.binding && info.binding.google) || D.google || {};
          const col = (g.columns || []).find((c) => c.widget_id === w.id);
          sourceSettings += `<small class="ix-map-muted">Google apps: ${col ? `column “${esc(col.header)}”` : 'not sent to the sheet'}; edit columns in Google apps above.</small>`;
        }
        return `<div class="ix-map-row${self.selectedWidget && self.selectedWidget.id === w.id ? ' is-selected' : ''}" data-map-row="${esc(w.id)}" tabindex="0">
          <div class="ix-map-widget"><b>${esc(widgetName(w))}</b><small>${esc(self.getWidgetLabel ? self.getWidgetLabel(w.type || w.widget_type) : (w.type || w.widget_type))}</small></div>
          <div class="ix-map-dest">${D.destinations.includes('data') ? `<select class="ix-map-field" data-widget="${esc(w.id)}" ${table ? '' : 'disabled'} aria-label="Save ${esc(widgetName(w))} to field" style="${inputStyle}"><option value="">${table ? '— Not saved —' : 'Choose a table above to map fields'}</option>${fieldOptions(fields, current, usedHere)}</select>${current && !fields.some((f) => f.id === current) ? '<small class="ix-map-warning">The field this widget saved to is hidden or gone. Pick another one.</small>' : ''}${table ? `<button type="button" class="btn btn-secondary btn-sm ix-add-map-field" data-widget="${esc(w.id)}">＋ Add a field</button>` : ''}${(w.type || w.widget_type) === 'directory-person' && p.include_email && table ? `<div class="prop-group"><label>Email field</label><select data-attr="email" data-widget="${esc(w.id)}" style="${inputStyle}"><option value="">— Do not save email —</option>${fieldOptions(fields, (p.attribute_fields || {}).email || '', usedHere)}</select><button type="button" class="btn btn-secondary btn-sm ix-add-email-field" data-widget="${esc(w.id)}">＋ Add an email field</button></div>` : ''}` : '<small class="ix-map-muted">Data collection is not selected.</small>'}</div>
          <div class="ix-map-role-cell"><select class="ix-map-role" data-widget="${esc(w.id)}" aria-label="Role for ${esc(widgetName(w))}" style="${inputStyle}"><option value="" ${role === '' ? 'selected' : ''}>None</option>${ru.mode === 'update' ? `<option value="match" ${role === 'match' ? 'selected' : ''}>Match key</option>` : ''}${(w.type || w.widget_type) === 'textbox' ? `<option value="fill" ${role === 'fill' ? 'selected' : ''}>Filled from directory</option>` : ''}</select></div>
          <details class="ix-map-more" data-map-more="${esc(w.id)}" ${self._ixMapMoreOpen && self._ixMapMoreOpen[w.id] ? 'open' : ''}><summary>More</summary><div class="ix-map-more-body">${ru.mode === 'update' && role === 'match' ? `<div class="prop-group"><label>Match column</label><select data-match-key-for="${esc(w.id)}" style="${inputStyle}">${matchFields}</select></div>` : ''}${sourceSettings || '<small class="ix-map-muted">No additional data settings.</small>'}</div></details>
        </div>`;
      }).join('');
      const missingMatch = ru.match_widget_id && !formWidgets.some((w) => w.id === ru.match_widget_id);
      return sectionBox('mapping', 'Widget mapping', `<div class="ix-mapping"><div class="ix-map-heading"><b>Widget mapping</b><small>${formWidgets.filter((w) => mapOf(w, 'data')).length} of ${formWidgets.length} mapped</small></div>${!table && D.destinations.includes('data') ? '<small class="ix-map-hint">Choose a table above to map widgets to fields.</small>' : ''}${missingMatch ? '<div class="ix-map-warning">Match widget was removed. Choose a widget...</div>' : ''}${rows || '<small class="ix-map-muted">Add form widgets to this layout to map their data.</small>'}</div>`);
    };

    const lookupPanel = () => {
      const lookups = (layout.widgets || []).filter((w) => isLegacyCheckinWidget(w) || isFieldLookupWidget(w));
      return lookups.length ? sectionBox('lookups', 'Field lookups', lookups.map((w) => `<details class="ix-checkin-row" data-checkin-row="${esc(w.id)}"><summary>${esc((w.props && w.props.label) || (self.getWidgetLabel ? self.getWidgetLabel(w.type || w.widget_type) : 'Field lookup'))}</summary><div class="ix-checkin-body">${isLegacyCheckinWidget(w) ? (self._checkinLookupHtml ? self._checkinLookupHtml(w) : '') : (self._fieldLookupHtml ? self._fieldLookupHtml(w) : '')}</div></details>`).join('')) : '';
    };

    const wireMapping = () => {
      body.querySelectorAll('[data-map-row]').forEach((row) => {
        const select = () => { const w = liveWidget(row.dataset.mapRow); if (!w) return; self.selectedWidget = w; self.selectedWidgetId = w.id; self.selectedWidgetIds = [w.id]; self.ixFocusWidgetId = w.id; self._syncSelectionClasses && self._syncSelectionClasses(); self.renderCanvas(); body.querySelectorAll('[data-map-row]').forEach((r) => r.classList.toggle('is-selected', r === row)); };
        row.onclick = (e) => { if (!e.target.closest('select,button,input,textarea,summary')) select(); };
        row.onkeydown = (e) => { if ((e.key === 'Enter' || e.key === ' ') && !e.target.matches('select,button,input,textarea')) { e.preventDefault(); select(); } };
      });
      if (self.ixFocusWidgetId) {
        const target = Array.from(body.querySelectorAll('[data-map-row],[data-checkin-row]')).find((row) => (row.dataset.mapRow || row.dataset.checkinRow) === self.ixFocusWidgetId);
        if (target) { if (target.matches('[data-checkin-row]')) target.open = true; target.scrollIntoView({ block: 'nearest' }); self.ixFocusWidgetId = null; }
      }
      body.querySelectorAll('.ix-map-field').forEach((sel) => sel.onchange = () => {
        const w = liveWidget(sel.dataset.widget);
        if (!w) return;
        const fields = mappingFields();
        const oldField = fields.find((field) => field.id === mapOf(w, 'data'));
        setMap(w, 'data', sel.value, D.destinations);
        if (D.row_update && D.row_update.match_widget_id === w.id && (!D.row_update.match_key || (oldField && D.row_update.match_key === oldField.key))) {
          const newField = fields.find((field) => field.id === sel.value);
          const prevMatch = D.row_update.match_key || '';
          D.row_update.match_key = newField ? newField.key : '';
          autoWireDropdowns(liveLayout(), D, { matchKeyChanged: true, prevMatchKey: prevMatch });
          markDirty();
        }
        self.saveCurrent({ silent: true });
        if (self.ixRefreshDataLinkPills) self.ixRefreshDataLinkPills();
        repaint();
      });
      body.querySelectorAll('.ix-map-role').forEach((sel) => sel.onchange = () => {
        const w = liveWidget(sel.dataset.widget);
        if (!w) return;
        D.row_update = D.row_update || {};
        let bindingChanged = false;
        if (sel.value === 'match') {
          const prevMatch = D.row_update.match_key || '';
          setMatchWidget(D, w.id);
          if (!D.row_update.match_key) {
            const id = mapOf(w, 'data');
            const field = mappingFields().find((item) => item.id === id);
            D.row_update.match_key = field ? field.key : '';
            autoWireDropdowns(liveLayout(), D, { matchKeyChanged: true, prevMatchKey: prevMatch });
          }
          bindingChanged = true;
        } else if (D.row_update.match_widget_id === w.id) {
          setMatchWidget(D, '');
          bindingChanged = true;
        }
        if ((w.type || w.widget_type) === 'textbox') {
          w.props = w.props || {};
          w.props.fill_from = sel.value === 'fill' ? ((w.props.fill_from && w.props.fill_from !== 'none') ? w.props.fill_from : 'email') : 'none';
          self.saveCurrent({ silent: true });
        }
        if (bindingChanged) markDirty();
        if (self.ixRefreshDataLinkPills) self.ixRefreshDataLinkPills();
        repaint();
      });
      body.querySelectorAll('[data-match-key-for]').forEach((sel) => sel.onchange = () => {
        const prevMatch = (D.row_update && D.row_update.match_key) || '';
        setMatchKey(D, sel.value);
        autoWireDropdowns(liveLayout(), D, { matchKeyChanged: true, prevMatchKey: prevMatch });
        markDirty();
        repaint();
      });
      body.querySelectorAll('[data-extra-map]').forEach((sel) => sel.onchange = () => { const w = liveWidget(sel.dataset.widget); if (!w) return; setMap(w, sel.dataset.extraMap, sel.value, D.destinations); self.saveCurrent({ silent: true }); });
      body.querySelectorAll('[data-attr="email"]').forEach((sel) => sel.onchange = () => { const w = liveWidget(sel.dataset.widget); if (!w) return; w.props = w.props || {}; w.props.attribute_fields = Object.assign({}, w.props.attribute_fields || {}); if (sel.value) w.props.attribute_fields.email = sel.value; else delete w.props.attribute_fields.email; if (!Object.keys(w.props.attribute_fields).length) delete w.props.attribute_fields; self.saveCurrent({ silent: true }); });
      body.querySelectorAll('.ix-map-more').forEach((details) => {
        const row = details.closest('[data-map-row]');
        const widgetId = details.dataset.mapMore || (row && row.dataset.mapRow);
        if (details.open) {
          const w = widgetId && liveWidget(widgetId);
          if (w && self._wireWidgetDataSettings) self._wireWidgetDataSettings(w, details);
        }
        details.addEventListener('toggle', () => {
          self._ixMapMoreOpen = self._ixMapMoreOpen || {};
          if (widgetId) self._ixMapMoreOpen[widgetId] = details.open;
          if (!details.open) return;
          const w = widgetId && liveWidget(widgetId);
          if (w && self._wireWidgetDataSettings) self._wireWidgetDataSettings(w, details);
        });
      });
      body.querySelectorAll('[data-checkin-row]').forEach((row) => { const w = (layout.widgets || []).find((item) => item.id === row.dataset.checkinRow); if (!w) return; if (isLegacyCheckinWidget(w) && self._wireCheckinLookup) self._wireCheckinLookup(w, row); else if (isFieldLookupWidget(w) && self._wireFieldLookup) self._wireFieldLookup(w, row); });
      body.querySelectorAll('.ix-add-map-field,.ix-add-email-field').forEach((button) => button.onclick = async () => { const w = liveWidget(button.dataset.widget); const email = button.classList.contains('ix-add-email-field'); const name = window.prompt('Field label', email ? 'Email' : ((w && w.props && w.props.label) || 'New field')); if (name == null || !name.trim() || !D.table_id) return; try { const type = email ? { type: 'email', config: {} } : IX.fieldTypeFor(w); const res = await api('POST', `/api/data/tables/${encodeURIComponent(D.table_id)}/fields`, { label: name.trim(), type: type.type, config: type.config }); const f = res.field || (res.fields || []).slice(-1)[0]; if (f && f.id) { if (email) { w.props = w.props || {}; w.props.attribute_fields = Object.assign({}, w.props.attribute_fields || {}, { email: f.id }); } else setMap(w, 'data', f.id, D.destinations); } await self.saveCurrent({ silent: true }); D._fields = null; self.ixRenderDestMenu(true); } catch (e) { window.alert(`Could not add the field: ${e.message}`); } });
    };

    const paintSections = () => {
      const parts = [];
      if (D.destinations.includes('data')) parts.push(dataPanel());
      if (D.destinations.includes('data')) parts.push(printPanel());
      if (D.destinations.includes('esign')) parts.push(esignPanel());
      if (D.destinations.includes('google')) parts.push(googlePanel());
      if (formWidgets.length) parts.push(mappingPanel());
      if ((layout.widgets || []).some((w) => isLegacyCheckinWidget(w) || isFieldLookupWidget(w))) parts.push(lookupPanel());
      body.innerHTML = `${parts.join('')}
        <div class="ix-common" style="margin-top:8px;">
          <div class="prop-group"><label>Thank-you message</label><input id="ix-thanks" style="${inputStyle}" maxlength="200" value="${esc(D.thank_you_message)}"></div>
          <div class="prop-group" style="display:flex;gap:8px;">
            <div style="flex:1;"><label>Show it for (s)</label><input id="ix-thanks-s" type="number" min="1" max="60" style="${inputStyle}" value="${esc(D.thank_you_seconds)}"></div>
            <div style="flex:1;"><label>Clear idle form after (s)</label><input id="ix-idle" type="number" min="0" max="3600" style="${inputStyle}" value="${esc(D.idle_seconds)}"></div>
          </div>
          <div class="prop-group"><label>Consent note (optional)</label><textarea id="ix-consent" rows="2" maxlength="1000" style="${inputStyle}" placeholder="e.g. We keep your details for 30 days.">${esc(D.consent_text)}</textarea></div>
        </div>
        <button type="button" class="btn btn-primary btn-sm" id="ix-save-binding" style="width:100%;">Save data settings</button>
        <div id="ix-save-msg" style="font-size:.8rem;margin-top:4px;"></div>
        <small class="tpl-field-help" style="display:block;color:#888;margin-top:6px;">Players use these after you publish. Each record keeps the layout revision it was collected with.</small>
        <div id="ix-deliveries"></div>`;
      wire();
      wireMapping();
      self.ixRenderDeliveries(layout, body.querySelector('#ix-deliveries'));
    };

    const wire = () => {
      const val = (id) => { const el = body.querySelector(id); return el ? el.value : ''; };
      const on = (id, fn, ev) => { const el = body.querySelector(id); if (el) el[ev || 'onchange'] = fn; };
      on('#ix-thanks', () => { D.thank_you_message = val('#ix-thanks'); markDirty(); }, 'oninput');
      on('#ix-thanks-s', () => { D.thank_you_seconds = Number(val('#ix-thanks-s')) || 4; markDirty(); }, 'oninput');
      on('#ix-idle', () => { D.idle_seconds = Number(val('#ix-idle')) || 0; markDirty(); }, 'oninput');
      on('#ix-consent', () => { D.consent_text = val('#ix-consent'); markDirty(); }, 'oninput');
      const ensurePrint = () => {
        if (!D._printTriggers || !D._printTriggers.length) D._printTriggers = [{ template_id: '', event: 'submit', target: 'same_client', printer_id: '', copies: 1, enabled: false }];
      };
      body.querySelectorAll('[data-print-enabled]').forEach((el) => {
        el.onchange = () => { ensurePrint(); const i = Number(el.getAttribute('data-print-enabled')); if (D._printTriggers[i]) D._printTriggers[i].enabled = !!el.checked; markDirty(); };
      });
      body.querySelectorAll('[data-print-template]').forEach((el) => {
        el.onchange = () => { ensurePrint(); const i = Number(el.getAttribute('data-print-template')); if (D._printTriggers[i]) D._printTriggers[i].template_id = el.value; markDirty(); paintSections(); };
      });
      body.querySelectorAll('[data-print-target]').forEach((el) => {
        el.onchange = () => { ensurePrint(); const i = Number(el.getAttribute('data-print-target')); if (D._printTriggers[i]) D._printTriggers[i].target = el.value === 'printer' ? 'printer' : 'same_client'; markDirty(); paintSections(); };
      });
      body.querySelectorAll('[data-print-printer]').forEach((el) => {
        el.onchange = () => { ensurePrint(); const i = Number(el.getAttribute('data-print-printer')); if (D._printTriggers[i]) D._printTriggers[i].printer_id = el.value; markDirty(); };
      });
      body.querySelectorAll('[data-print-copies]').forEach((el) => {
        el.onchange = el.oninput = () => { ensurePrint(); const i = Number(el.getAttribute('data-print-copies')); if (D._printTriggers[i]) D._printTriggers[i].copies = Math.max(1, Math.min(5, Number(el.value) || 1)); markDirty(); };
      });
      body.querySelectorAll('[data-print-remove]').forEach((el) => {
        el.onclick = () => { ensurePrint(); D._printTriggers.splice(Number(el.getAttribute('data-print-remove')), 1); markDirty(); paintSections(); };
      });
      const addPrint = body.querySelector('#ix-print-add');
      if (addPrint) addPrint.onclick = () => { ensurePrint(); D._printTriggers.push({ template_id: '', event: 'submit', target: 'same_client', printer_id: '', copies: 1, enabled: true }); markDirty(); paintSections(); };
      // data
      on('#ix-table', async () => {
        const prevTable = D.table_id || '';
        const prevMatch = (D.row_update && D.row_update.match_key) || '';
        D.table_id = val('#ix-table') || null;
        D._fields = null;
        markDirty();
        if (D.table_id) {
          try {
            const detail = await api('GET', `/api/data/tables/${encodeURIComponent(D.table_id)}`);
            D._fields = { tableId: D.table_id, table: detail.table || null, fields: (detail.fields || []).filter((f) => f && f.hidden_in_version == null) };
          } catch (_) { D._fields = { tableId: D.table_id, fields: [] }; }
        }
        autoWireDropdowns(liveLayout(), D, { tableChanged: true, prevTableId: prevTable, prevMatchKey: prevMatch });
        if (D._presetName === 'signout' || D._presetName === 'return') {
          applyPreset(D._presetName, D, liveLayout(), (D._fields && D._fields.fields) || [], { keepExisting: true });
        }
        repaint();
      });
      on('#ix-submit-mode', () => {
        D.row_update = D.row_update || {};
        D.row_update.mode = val('#ix-submit-mode') === 'update' ? 'update' : 'insert';
        markDirty();
        repaint();
      });
      const ru = D.row_update || {};
      on('#ix-match-key', () => {
        const prevMatch = ru.match_key || '';
        setMatchKey(D, val('#ix-match-key'));
        autoWireDropdowns(liveLayout(), D, { matchKeyChanged: true, prevMatchKey: prevMatch });
        markDirty();
        repaint();
      });
      on('#ix-match-widget', () => {
        const id = val('#ix-match-widget');
        setMatchWidget(D, id);
        if (id && !ru.match_key) {
          const w = formWidgets.find((item) => item.id === id);
          const field = w && mappingFields().find((item) => item.id === mapOf(w, 'data'));
          if (field) {
            const prevMatch = ru.match_key || '';
            ru.match_key = field.key;
            autoWireDropdowns(liveLayout(), D, { matchKeyChanged: true, prevMatchKey: prevMatch });
          }
        }
        markDirty();
        repaint();
      });
      on('#ix-occupied', () => { ru.on_occupied = val('#ix-occupied') === 'overwrite' ? 'overwrite' : 'refuse'; markDirty(); repaint(); });
      on('#ix-guard-key', () => { ru.guard_key = val('#ix-guard-key'); if (D._suggested) D._suggested.guard_key = false; markDirty(); repaint(); });
      on('#ix-stamp-key', () => { ru.stamp_key = val('#ix-stamp-key'); if (D._suggested) D._suggested.stamp_key = false; markDirty(); repaint(); });
      on('#ix-log-table', () => { ru.log_table_id = val('#ix-log-table'); markDirty(); repaint(); });
      const more = body.querySelector('#ix-more-options');
      if (more) more.addEventListener('toggle', () => { self._ixMoreOptionsOpen = more.open; });
      body.querySelectorAll('[data-preset]').forEach((btn) => {
        btn.onclick = () => {
          const name = btn.dataset.preset;
          const labels = { signout: 'Laptop sign-out', return: 'Laptop return', insert: 'New submission' };
          if (!updateSettingsAreDefault(D) && !window.confirm(`Replace the current settings with the ${labels[name]} preset?`)) return;
          const fields = (D._fields && D._fields.fields) || [];
          const result = applyPreset(name, D, liveLayout(), fields);
          D._presetNote = result.note || '';
          self._ixMoreOptionsOpen = null;
          markDirty();
          repaint();
        };
      });
      body.querySelectorAll('[data-dd-fix]').forEach((btn) => {
        btn.onclick = () => {
          applyDropdownFix(liveLayout(), { widgetId: btn.dataset.ddFix, tableId: btn.dataset.ddTable, valueKey: btn.dataset.ddValue });
          markDirty();
          repaint();
        };
      });
      body.querySelectorAll('[data-clear-key]').forEach((box) => {
        box.onchange = () => {
          ru.clear_keys = Array.from(body.querySelectorAll('[data-clear-key]:checked')).map((el) => el.getAttribute('data-clear-key'));
          markDirty();
          repaint();
        };
      });
      const fieldsNow = () => (D._fields && D._fields.fields) || [];
      const addSet = body.querySelector('#ix-add-set-value');
      if (addSet) addSet.onclick = () => {
        ru.set_values = ru.set_values && typeof ru.set_values === 'object' ? ru.set_values : {};
        const used = setValueKeys(ru);
        const next = fieldsNow().find((f) => f.key && f.key !== ru.match_key && used.indexOf(f.key) < 0);
        if (!next) return;
        ru.set_values[next.key] = defaultSetValue(next);
        if (D._suggested) D._suggested.set_values = false;
        markDirty();
        repaint();
      };
      body.querySelectorAll('[data-set-remove]').forEach((btn) => {
        btn.onclick = () => {
          const key = btn.getAttribute('data-set-remove');
          if (ru.set_values) delete ru.set_values[key];
          if (D._suggested) D._suggested.set_values = false;
          markDirty();
          repaint();
        };
      });
      body.querySelectorAll('[data-set-key]').forEach((sel) => {
        sel.onchange = () => {
          const prev = sel.getAttribute('data-set-key');
          const next = sel.value;
          if (!next || next === prev) { sel.value = prev; return; }
          ru.set_values = ru.set_values && typeof ru.set_values === 'object' ? ru.set_values : {};
          if (ru.set_values[next] != null && next !== prev) { sel.value = prev; return; }
          const value = ru.set_values[prev];
          delete ru.set_values[prev];
          const field = fieldsNow().find((f) => f.key === next);
          ru.set_values[next] = field ? coerceSetValue(field, value) : value;
          if (D._suggested) D._suggested.set_values = false;
          markDirty();
          repaint();
        };
      });
      body.querySelectorAll('[data-set-value]').forEach((el) => {
        const apply = () => {
          const key = el.getAttribute('data-set-value');
          const field = fieldsNow().find((f) => f.key === key);
          ru.set_values = ru.set_values && typeof ru.set_values === 'object' ? ru.set_values : {};
          ru.set_values[key] = coerceSetValue(field, el.value);
          if (D._suggested) D._suggested.set_values = false;
          markDirty();
          if (el.tagName === 'SELECT') repaint();
          else {
            const summary = body.querySelector('.ix-summary-ok');
            if (summary) summary.textContent = summaryText(liveLayout(), D, tables, fieldsNow());
          }
        };
        el.onchange = apply;
        if (el.tagName !== 'SELECT') el.oninput = apply;
      });
      const fromBtn = body.querySelector('#ix-from-layout');
      if (fromBtn) fromBtn.onclick = async () => {
        const name = window.prompt('Name for the new table', `${layout.name} data`);
        if (name == null) return;
        try {
          await self.saveCurrent({ silent: false });
          const res = await api('POST', '/api/data/tables/from-layout', { layout_id: layout.id, name: name.trim() || undefined });
          (res.layout.widgets || []).forEach((sw) => {
            const w = (layout.widgets || []).find((x) => x.id === sw.id);
            if (w && sw.props && sw.props.data_field_id) setMap(w, 'data', sw.props.data_field_id, D.destinations);
          });
          layout.interactive = true;
          IX.tables = null;
          D.table_id = res.table.id;
          await api('PUT', `/api/layouts/${encodeURIComponent(layout.id)}/data-binding`, bindingPayload(D));
          await self.saveCurrent({ silent: true });
          if (self.el.publishStatus) self.el.publishStatus.textContent = `Table “${res.table.name}” created · publish to start collecting`;
          self._ixDraft = null; IX.cache = {};
          self.ixRenderDestMenu(true);
        } catch (e) { window.alert(`Could not create the table: ${e.message}`); }
      };
      // e-sign
      const eb = D.esign;
      const esMode = body.querySelector('#ix-esmode');
      const syncMode = () => {
        const append = esMode.value === 'append_row';
        body.querySelector('#ix-es-append').hidden = !append;
        ['anonymous', 'external'].forEach((v) => { const o = body.querySelector(`#ix-esid option[value="${v}"]`); if (o) o.disabled = append; });
        if (append && ['anonymous', 'external'].includes(body.querySelector('#ix-esid').value)) { body.querySelector('#ix-esid').value = 'pin'; eb.identity = 'pin'; }
      };
      if (esMode) {
        esMode.onchange = () => { eb.mode = esMode.value; syncMode(); markDirty(); };
        syncMode();
        on('#ix-esf', () => {
          eb.template_id = val('#ix-esf');
          const t = forms.find((x) => x.id === eb.template_id);
          const secs = t ? (t.definition.sections || []) : [];
          eb.section = secs[0] ? secs[0].key : null;
          body.querySelector('#ix-essec').innerHTML = secs.map((x) => `<option value="${esc(x.key)}">${esc(x.label)}</option>`).join('') || '<option value="">(this form has no table)</option>';
          markDirty();
        });
        on('#ix-essec', () => { eb.section = val('#ix-essec') || null; markDirty(); });
        on('#ix-esper', () => { eb.period = val('#ix-esper'); markDirty(); });
        on('#ix-esanchor', () => { eb.period_anchor = val('#ix-esanchor'); markDirty(); });
        on('#ix-esid', () => { eb.identity = val('#ix-esid'); markDirty(); });
        on('#ix-essig', () => { eb.signature_required = val('#ix-essig') === '1'; markDirty(); });
        if (!eb.section && eb.mode === 'append_row') eb.section = val('#ix-essec') || null;
      }
      // google
      const g = D.google;
      const syncCols = () => {
        g.columns = formWidgets.filter((w) => { const cb = body.querySelector(`[data-gcol="${CSS.escape(w.id)}"]`); return cb && cb.checked; })
          .map((w) => ({ widget_id: w.id, header: (body.querySelector(`[data-ghead="${CSS.escape(w.id)}"]`).value || '').trim() || String(widgetName(w)) }));
        markDirty();
      };
      on('#ix-g-sheet', () => { g.spreadsheet = val('#ix-g-sheet').trim(); markDirty(); }, 'oninput');
      on('#ix-g-tab', () => { g.sheet = val('#ix-g-tab').trim() || 'Sheet1'; markDirty(); }, 'oninput');
      on('#ix-g-meta', () => { g.include_meta = body.querySelector('#ix-g-meta').checked; markDirty(); });
      body.querySelectorAll('[data-gcol]').forEach((el) => el.onchange = syncCols);
      body.querySelectorAll('[data-ghead]').forEach((el) => el.oninput = syncCols);
      const connectBtn = body.querySelector('#ix-g-connect');
      if (connectBtn) connectBtn.onclick = () => { body.querySelector('#ix-g-connect-form').hidden = false; connectBtn.hidden = true; body.querySelector('#ix-g-key').focus(); };
      const cancelKey = body.querySelector('#ix-g-cancel-key');
      if (cancelKey) cancelKey.onclick = () => { body.querySelector('#ix-g-connect-form').hidden = true; if (connectBtn) connectBtn.hidden = false; };
      const saveKey = body.querySelector('#ix-g-save-key');
      if (saveKey) saveKey.onclick = async () => {
        const msg = body.querySelector('#ix-g-key-msg');
        msg.style.color = '#aaa'; msg.textContent = 'Connecting…';
        try {
          await api('PUT', '/api/destinations/google', { service_account_json: body.querySelector('#ix-g-key').value });
          IX.cache = {};
          const fresh = await IX.binding(layout.id, true);
          Object.assign(info, { google: fresh.google });
          repaint();
        } catch (e) { msg.style.color = '#fca5a5'; msg.textContent = e.status === 403 ? 'Only an administrator can connect Google.' : e.message; }
      };
      const disc = body.querySelector('#ix-g-disconnect');
      if (disc) disc.onclick = async () => {
        if (!window.confirm('Disconnect Google? Entries waiting to be sent stay queued until it is connected again.')) return;
        try { await api('DELETE', '/api/destinations/google'); IX.cache = {}; const fresh = await IX.binding(layout.id, true); Object.assign(info, { google: fresh.google }); repaint(); }
        catch (e) { window.alert(e.status === 403 ? 'Only an administrator can disconnect Google.' : e.message); }
      };
      const check = body.querySelector('#ix-g-check');
      if (check) check.onclick = async () => {
        const msg = body.querySelector('#ix-g-check-msg');
        msg.style.color = '#aaa'; msg.textContent = 'Checking…';
        try {
          const r = await api('POST', '/api/destinations/google/check', { spreadsheet: g.spreadsheet, sheet: g.sheet });
          msg.style.color = r.tab_found ? '#86efac' : '#fde68a';
          msg.textContent = r.tab_found ? `✔ “${r.title}” found, tab “${g.sheet}” exists.` : `“${r.title}” found, but there is no tab named “${g.sheet}” (tabs: ${(r.tabs || []).join(', ') || 'none'}).`;
        } catch (e) { msg.style.color = '#fca5a5'; msg.textContent = e.message; }
      };
      // save
      body.querySelector('#ix-save-binding').onclick = async () => {
        const msg = body.querySelector('#ix-save-msg');
        if (D.destinations.includes('esign') && !D.esign.template_id) { msg.style.color = '#fca5a5'; msg.textContent = 'Pick the e-signature form first.'; return; }
        try {
          await self.saveCurrent({ silent: true });
          IX.cache[layout.id] = await api('PUT', `/api/layouts/${encodeURIComponent(layout.id)}/data-binding`, bindingPayload(D));
          const printPayload = { triggers: (D._printTriggers || []).filter((t) => t && t.template_id).map((t) => ({
            template_id: t.template_id, event: 'submit', target: t.target === 'printer' ? 'printer' : 'same_client',
            printer_id: t.target === 'printer' ? (t.printer_id || null) : null,
            copies: Math.max(1, Math.min(5, Number(t.copies) || 1)), enabled: !!t.enabled,
          })) };
          await api('PUT', `/api/layouts/${encodeURIComponent(layout.id)}/print-triggers`, printPayload);
          D._printLoaded = false;
          if (self.el.publishStatus) self.el.publishStatus.textContent = 'Data settings saved · publish to apply';
          self._ixDraft = null;
          self.ixRenderDestMenu();
          if (self.ixAfterCanvasRender) self.ixAfterCanvasRender();
        } catch (e) { msg.style.color = '#fca5a5'; msg.textContent = `Could not save: ${e.message}`; }
      };
    };
    paintSections();
  };

  function widgetTypeLabel(editor, w) {
    const type = widgetTypeOf(w);
    if (type === 'data-table-display' || type === 'data-table') return 'Data table';
    return editor && editor.getWidgetLabel ? editor.getWidgetLabel(type) : type;
  }

  function selectedWidgetWarnings(layout, D, tables, fields, w) {
    const type = widgetTypeOf(w);
    const mapped = mapOf(w, 'data');
    const out = [];
    if (mapped && fields && fields.length && !fields.some((f) => (f.id || f.key) === mapped)) {
      out.push({ text: 'The field this widget saved to is hidden or gone. Pick another one.' });
    }
    dropdownMismatches(layout, D, tables).forEach((item) => {
      if (item.widgetId === w.id) out.push(item);
    });
    const ru = (D && D.row_update) || {};
    if (type === 'dropdown' && ru.mode === 'update' && ru.guard_key) {
      const p = w.props || {};
      if (p.options_from === 'table' && dropdownFilterMode(p) === 'hide_filled' && p.options_filled_key && p.options_filled_key !== ru.guard_key) {
        out.push({ text: `This drop-down hides rows by ${fieldLabel(fields, p.options_filled_key)}, but checkout is blocked by ${fieldLabel(fields, ru.guard_key)}.`, info: true });
      }
    }
    return out;
  }

  function isInteractiveDataWidget(w) {
    const type = widgetTypeOf(w);
    return !!(FORM_TYPES[type] || type === 'checkin-lookup' || type === 'field-lookup' || type === 'button' || type === 'keyboard' || type === 'data-table-display' || type === 'data-table');
  }
  IX.isInteractiveDataWidget = isInteractiveDataWidget;
  IX.isFieldLookupWidget = isFieldLookupWidget;
  IX.isLegacyCheckinWidget = isLegacyCheckinWidget;

  Editor.ixOpenLayoutDataSettings = function () {
    this.paneMode = 'layout';
    try { localStorage.setItem('signage.editorPaneMode', 'layout'); } catch (_) {}
    if (this.renderProps) this.renderProps();
    else if (this.ixRenderDestMenu) this.ixRenderDestMenu();
  };

  Editor.ixPaintWidgetDestMenu = function (root, layout, info, tables, forms, D) {
    const self = this;
    if (this.currentLayout && layout && this.currentLayout.id === layout.id) layout = this.currentLayout;
    const liveLayout = () => self.currentLayout || layout;
    const liveWidget = (id) => ((liveLayout().widgets || []).find((item) => item.id === id));
    const selected = liveWidget(this.selectedWidget && this.selectedWidget.id) || this.selectedWidget;
    if (!selected) {
      this.paneMode = 'layout';
      this.ixPaintDestMenu(root, layout, info, tables, forms, D);
      return;
    }
    const type = widgetTypeOf(selected);
    const name = widgetName(selected);
    const typeLabel = widgetTypeLabel(this, selected);
    const markDirty = () => { D.dirty = true; if (self.ixRefreshDataLinkPills) self.ixRefreshDataLinkPills(); };
    const repaint = () => self.ixPaintDestMenu(root, self.currentLayout || layout, info, tables, forms, D);
    const mappingFields = () => {
      const raw = (D._fields && D._fields.tableId === D.table_id && D._fields.fields) || (info.data && info.data.fields) || [];
      return raw.map((f) => Object.assign({}, f, { id: f.id || f.key, key: f.key || f.id, label: f.label || f.key || f.id })).filter((f) => f.id);
    };
    const table = (D._fields && D._fields.tableId === D.table_id && D._fields.table) || (info.data && info.data.table) || tables.find((t) => t.id === D.table_id);
    const fields = mappingFields();
    const ru = D.row_update || {};
    const formWidgets = formWidgetsOf(layout);
    const layoutLink = `<button type="button" class="ix-layout-data-link" data-layout-data>Layout data settings</button>`;
    const header = `<div class="ix-widget-data-head"><div class="ix-widget-data-id"><b>${esc(name)}</b><small>${esc(typeLabel)}</small></div>${layoutLink}</div>`;
    const warningsHtml = (items) => (items || []).map((item) => `<div class="ix-warn${item.info ? ' is-info' : ''}">⚠ ${esc(item.text)}${item.fix ? ` <button type="button" class="btn btn-secondary btn-sm" data-dd-fix="${esc(item.widgetId)}" data-dd-table="${esc(item.tableId || '')}" data-dd-value="${esc(item.valueKey || '')}">${esc(item.fix)}</button>` : ''}</div>`).join('');
    const saveHtml = `<button type="button" class="btn btn-primary btn-sm" id="ix-save-widget-data" style="width:100%;margin-top:8px;">Save</button><div id="ix-save-msg" style="font-size:.8rem;margin-top:4px;"></div>`;

    if (['dropdown', 'directory-person', 'checkin-lookup', 'field-lookup', 'radio', 'checkbox-list'].includes(type) && this._ensureDirectoryContext) this._ensureDirectoryContext();

    let bodyHtml = '';
    if (!isInteractiveDataWidget(selected)) {
      bodyHtml = `<p class="props-empty ix-widget-data-empty">This widget has no data properties.</p>${layoutLink}`;
      root.innerHTML = `<div class="ix-dest ix-widget-data" id="ix-dest">${header.replace(layoutLink, '')}${bodyHtml}</div>`;
    } else if (type === 'checkin-lookup' || type === 'field-lookup') {
      const lookupHtml = isLegacyCheckinWidget(selected)
        ? (this._checkinLookupHtml ? this._checkinLookupHtml(selected) : '<p class="ix-map-muted">Check-in lookup settings are unavailable.</p>')
        : (this._fieldLookupHtml ? this._fieldLookupHtml(selected) : '<p class="ix-map-muted">Field lookup settings are unavailable.</p>');
      bodyHtml = `${lookupHtml}${saveHtml}`;
      root.innerHTML = `<div class="ix-dest ix-widget-data" id="ix-dest">${header}<div id="ix-dest-body">${bodyHtml}</div></div>`;
    } else if (type === 'button') {
      const p = selected.props || {};
      const action = p.action || 'page_switch';
      const otherLayouts = ((this._signageLayouts && this._signageLayouts()) || this.layouts || []).filter((item) => item.id !== this.currentLayoutId && item.kind !== 'label');
      const soundWidgets = ((layout.widgets) || []).filter((item) => widgetTypeOf(item) === 'sound');
      const tableName = tableNameOf(tables, D.table_id) || (D.table_id || '');
      const modeLabel = ru.mode === 'update' ? 'Update the matching row' : 'Add a new row';
      bodyHtml = `
        <div class="prop-group"><label>Action</label>
          <select id="ix-widget-action" style="${inputStyle}">
            <option value="page_switch" ${action === 'page_switch' ? 'selected' : ''}>Switch to another layout</option>
            <option value="submit_page" ${action === 'submit_page' ? 'selected' : ''}>Submit form values</option>
            <option value="play_sound" ${action === 'play_sound' ? 'selected' : ''}>Play sound</option>
          </select>
        </div>
        ${action === 'page_switch' ? `<div class="prop-group"><label>Target layout</label><select id="ix-widget-target" style="${inputStyle}"><option value="">No layout switch</option>${otherLayouts.map((item) => `<option value="${esc(item.id)}" ${p.targetPageId === item.id ? 'selected' : ''}>${esc(item.name)}</option>`).join('')}</select></div>` : ''}
        ${action === 'play_sound' ? `<div class="prop-group"><label>Sound widget</label><select id="ix-widget-sound" style="${inputStyle}"><option value="">Select sound widget</option>${soundWidgets.map((item) => `<option value="${esc(item.id)}" ${p.targetSoundWidgetId === item.id ? 'selected' : ''}>${esc((item.props && item.props.label) || item.id)}</option>`).join('')}</select></div>` : ''}
        ${action === 'submit_page' ? `<div class="ix-widget-submit-summary"><b>On submit</b><div>${esc(modeLabel)}${tableName ? ` in ${esc(tableName)}` : ' — no table chosen yet'}.</div><button type="button" class="btn btn-secondary btn-sm" data-layout-data style="margin-top:6px;">Edit layout submission settings</button></div>` : ''}
        ${saveHtml}`;
      root.innerHTML = `<div class="ix-dest ix-widget-data" id="ix-dest">${header}<div id="ix-dest-body">${bodyHtml}</div></div>`;
    } else if (type === 'keyboard') {
      const mode = (selected.props && selected.props.mode) || 'full';
      bodyHtml = `
        <div class="prop-group"><label>Keys</label>
          <select id="ix-widget-keys" style="${inputStyle}">
            <option value="full" ${mode === 'full' ? 'selected' : ''}>Letters</option>
            <option value="number" ${mode === 'number' ? 'selected' : ''}>Number pad</option>
            <option value="full_keyboard" ${mode === 'full_keyboard' ? 'selected' : ''}>Letters and symbols</option>
          </select>
        </div>${saveHtml}`;
      root.innerHTML = `<div class="ix-dest ix-widget-data" id="ix-dest">${header}<div id="ix-dest-body">${bodyHtml}</div></div>`;
    } else if (type === 'data-table-display' || type === 'data-table') {
      bodyHtml = `${this._dataTableDisplayHtml ? this._dataTableDisplayHtml(selected) : '<p class="ix-map-muted">Data-table settings are unavailable.</p>'}${saveHtml}`;
      root.innerHTML = `<div class="ix-dest ix-widget-data" id="ix-dest">${header}<div id="ix-dest-body">${bodyHtml}</div></div>`;
    } else {
      const p = selected.props || {};
      const current = mapOf(selected, 'data');
      const usedHere = new Set(formWidgets.filter((other) => other.id !== selected.id).map((other) => mapOf(other, 'data')).filter(Boolean));
      const role = ru.match_widget_id === selected.id ? 'match' : (p.fill_from && p.fill_from !== 'none' ? 'fill' : '');
      const matchFields = `<option value="">Choose a column</option>` + fields.map((f) => `<option value="${esc(f.key)}" ${ru.match_key === f.key ? 'selected' : ''}>${esc(f.label)}</option>`).join('');
      let sourceSettings = this._widgetDataSettingsHtml ? this._widgetDataSettingsHtml(selected) : '';
      if (D.destinations.includes('esign')) {
        const esignFields = (info.esign && info.esign.fields) || [];
        const esignCurrent = mapOf(selected, 'esign');
        sourceSettings += `<div class="prop-group"><label>E-signature form field</label><select data-extra-map="esign" data-widget="${esc(selected.id)}" style="${inputStyle}"><option value="">— Not mapped —</option>${esignFields.map((f) => `<option value="${esc(f.id)}" ${esignCurrent === f.id ? 'selected' : ''}>${esc(f.label || f.id)}</option>`).join('')}</select></div>`;
      }
      if (D.destinations.includes('google')) {
        const g = (info.binding && info.binding.google) || D.google || {};
        const col = (g.columns || []).find((c) => c.widget_id === selected.id);
        sourceSettings += `<small class="ix-map-muted">Google apps: ${col ? `column “${esc(col.header)}”` : 'not sent to the sheet'}; edit columns in Layout data settings.</small>`;
      }
      const hasTable = !!(D.table_id && table);
      const mapHtml = hasTable && D.destinations.includes('data')
        ? `<div class="ix-map-row is-selected" data-map-row="${esc(selected.id)}">
            <div class="prop-group"><label>Save to field</label>
              <select class="ix-map-field" data-widget="${esc(selected.id)}" aria-label="Save ${esc(name)} to field" style="${inputStyle}"><option value="">— Not saved —</option>${fieldOptions(fields, current, usedHere)}</select>
              ${current && !fields.some((f) => f.id === current) ? '<small class="ix-map-warning">The field this widget saved to is hidden or gone. Pick another one.</small>' : ''}
              <button type="button" class="btn btn-secondary btn-sm ix-add-map-field" data-widget="${esc(selected.id)}">＋ Add a field</button>
            </div>
            ${type === 'directory-person' && p.include_email ? `<div class="prop-group"><label>Email field</label><select data-attr="email" data-widget="${esc(selected.id)}" style="${inputStyle}"><option value="">— Do not save email —</option>${fieldOptions(fields, (p.attribute_fields || {}).email || '', usedHere)}</select><button type="button" class="btn btn-secondary btn-sm ix-add-email-field" data-widget="${esc(selected.id)}">＋ Add an email field</button></div>` : ''}
            <div class="prop-group"><label>Role</label>
              <select class="ix-map-role" data-widget="${esc(selected.id)}" aria-label="Role for ${esc(name)}" style="${inputStyle}"><option value="" ${role === '' ? 'selected' : ''}>None</option>${ru.mode === 'update' ? `<option value="match" ${role === 'match' ? 'selected' : ''}>Match key</option>` : ''}${type === 'textbox' ? `<option value="fill" ${role === 'fill' ? 'selected' : ''}>Filled from directory</option>` : ''}</select>
            </div>
            ${ru.mode === 'update' && role === 'match' ? `<div class="prop-group"><label>Match column</label><select data-match-key-for="${esc(selected.id)}" style="${inputStyle}">${matchFields}</select></div>` : ''}
          </div>`
        : `<div class="ix-widget-data-need-table"><p class="props-empty">Choose a data table in Layout data settings to map this widget's field.</p><button type="button" class="btn btn-secondary btn-sm" data-layout-data>Layout data settings</button></div>`;
      bodyHtml = `${mapHtml}${warningsHtml(selectedWidgetWarnings(layout, D, tables, fields, selected))}<div class="ix-widget-data-source">${sourceSettings}</div>${saveHtml}`;
      root.innerHTML = `<div class="ix-dest ix-widget-data" id="ix-dest">${header}<div id="ix-dest-body">${bodyHtml}</div></div>`;
    }

    root.querySelectorAll('[data-layout-data]').forEach((btn) => { btn.onclick = () => self.ixOpenLayoutDataSettings(); });

    const body = root.querySelector('#ix-dest-body') || root;
    body.querySelectorAll('.ix-map-field').forEach((sel) => sel.onchange = () => {
      const w = liveWidget(sel.dataset.widget);
      if (!w) return;
      const oldField = mappingFields().find((field) => field.id === mapOf(w, 'data'));
      setMap(w, 'data', sel.value, D.destinations);
      if (D.row_update && D.row_update.match_widget_id === w.id && (!D.row_update.match_key || (oldField && D.row_update.match_key === oldField.key))) {
        const newField = mappingFields().find((field) => field.id === sel.value);
        const prevMatch = D.row_update.match_key || '';
        D.row_update.match_key = newField ? newField.key : '';
        autoWireDropdowns(liveLayout(), D, { matchKeyChanged: true, prevMatchKey: prevMatch });
        markDirty();
      }
      self.saveCurrent({ silent: true });
      if (self.ixRefreshDataLinkPills) self.ixRefreshDataLinkPills();
      repaint();
    });
    body.querySelectorAll('.ix-map-role').forEach((sel) => sel.onchange = () => {
      const w = liveWidget(sel.dataset.widget);
      if (!w) return;
      D.row_update = D.row_update || {};
      let bindingChanged = false;
      if (sel.value === 'match') {
        const prevMatch = D.row_update.match_key || '';
        setMatchWidget(D, w.id);
        if (!D.row_update.match_key) {
          const id = mapOf(w, 'data');
          const field = mappingFields().find((item) => item.id === id);
          D.row_update.match_key = field ? field.key : '';
          autoWireDropdowns(liveLayout(), D, { matchKeyChanged: true, prevMatchKey: prevMatch });
        }
        bindingChanged = true;
      } else if (D.row_update.match_widget_id === w.id) {
        setMatchWidget(D, '');
        bindingChanged = true;
      }
      if (widgetTypeOf(w) === 'textbox') {
        w.props = w.props || {};
        w.props.fill_from = sel.value === 'fill' ? ((w.props.fill_from && w.props.fill_from !== 'none') ? w.props.fill_from : 'email') : 'none';
        self.saveCurrent({ silent: true });
      }
      if (bindingChanged) markDirty();
      if (self.ixRefreshDataLinkPills) self.ixRefreshDataLinkPills();
      repaint();
    });
    body.querySelectorAll('[data-match-key-for]').forEach((sel) => sel.onchange = () => {
      const prevMatch = (D.row_update && D.row_update.match_key) || '';
      setMatchKey(D, sel.value);
      autoWireDropdowns(liveLayout(), D, { matchKeyChanged: true, prevMatchKey: prevMatch });
      markDirty();
      repaint();
    });
    body.querySelectorAll('[data-extra-map]').forEach((sel) => sel.onchange = () => { const w = liveWidget(sel.dataset.widget); if (!w) return; setMap(w, sel.dataset.extraMap, sel.value, D.destinations); self.saveCurrent({ silent: true }); });
    body.querySelectorAll('[data-attr="email"]').forEach((sel) => sel.onchange = () => { const w = liveWidget(sel.dataset.widget); if (!w) return; w.props = w.props || {}; w.props.attribute_fields = Object.assign({}, w.props.attribute_fields || {}); if (sel.value) w.props.attribute_fields.email = sel.value; else delete w.props.attribute_fields.email; if (!Object.keys(w.props.attribute_fields).length) delete w.props.attribute_fields; self.saveCurrent({ silent: true }); });
    body.querySelectorAll('.ix-add-map-field,.ix-add-email-field').forEach((button) => button.onclick = async () => {
      const w = liveWidget(button.dataset.widget);
      const email = button.classList.contains('ix-add-email-field');
      const label = window.prompt('Field label', email ? 'Email' : ((w && w.props && w.props.label) || 'New field'));
      if (label == null || !label.trim() || !D.table_id || !w) return;
      try {
        const fieldType = email ? { type: 'email', config: {} } : IX.fieldTypeFor(w);
        const res = await api('POST', `/api/data/tables/${encodeURIComponent(D.table_id)}/fields`, { label: label.trim(), type: fieldType.type, config: fieldType.config });
        const f = res.field || (res.fields || []).slice(-1)[0];
        if (f && f.id) {
          if (email) { w.props = w.props || {}; w.props.attribute_fields = Object.assign({}, w.props.attribute_fields || {}, { email: f.id }); }
          else setMap(w, 'data', f.id, D.destinations);
        }
        await self.saveCurrent({ silent: true });
        D._fields = null;
        self.ixRenderDestMenu(true);
      } catch (e) { window.alert(`Could not add the field: ${e.message}`); }
    });
    body.querySelectorAll('[data-dd-fix]').forEach((btn) => {
      btn.onclick = () => {
        applyDropdownFix(liveLayout(), { widgetId: btn.dataset.ddFix, tableId: btn.dataset.ddTable, valueKey: btn.dataset.ddValue });
        markDirty();
        repaint();
      };
    });
    if (self._wireWidgetDataSettings) self._wireWidgetDataSettings(selected, body);
    if (isLegacyCheckinWidget(selected) && self._wireCheckinLookup) self._wireCheckinLookup(selected, root);
    if (isFieldLookupWidget(selected) && self._wireFieldLookup) self._wireFieldLookup(selected, root);
    if ((type === 'data-table-display' || type === 'data-table') && self._wireDataTableDisplay) self._wireDataTableDisplay(selected);

    const actionSel = root.querySelector('#ix-widget-action');
    if (actionSel) actionSel.onchange = () => {
      const w = liveWidget(selected.id) || selected;
      w.props = w.props || {};
      w.props.action = actionSel.value;
      self.selectedWidget = w;
      self.saveCurrent({ silent: true });
      if (self.ixRefreshDataLinkPills) self.ixRefreshDataLinkPills();
      if (self.renderCanvas) self.renderCanvas();
      repaint();
    };
    const targetSel = root.querySelector('#ix-widget-target');
    if (targetSel) targetSel.onchange = () => {
      const w = liveWidget(selected.id) || selected;
      w.props = w.props || {};
      w.props.targetPageId = targetSel.value;
      self.saveCurrent({ silent: true });
    };
    const soundSel = root.querySelector('#ix-widget-sound');
    if (soundSel) soundSel.onchange = () => {
      const w = liveWidget(selected.id) || selected;
      w.props = w.props || {};
      w.props.targetSoundWidgetId = soundSel.value;
      self.saveCurrent({ silent: true });
    };
    const keysSel = root.querySelector('#ix-widget-keys');
    if (keysSel) keysSel.onchange = () => {
      const w = liveWidget(selected.id) || selected;
      w.props = w.props || {};
      w.props.mode = keysSel.value;
      self.saveCurrent({ silent: true });
      if (self.ixRefreshDataLinkPills) self.ixRefreshDataLinkPills();
      if (self.renderCanvas) self.renderCanvas();
    };

    const saveBtn = root.querySelector('#ix-save-widget-data');
    if (saveBtn) saveBtn.onclick = async () => {
      const msg = root.querySelector('#ix-save-msg');
      try {
        await self.saveCurrent({ silent: true });
        const bindingDirty = !!D.dirty;
        if (bindingDirty) {
          IX.cache[layout.id] = await api('PUT', `/api/layouts/${encodeURIComponent(layout.id)}/data-binding`, bindingPayload(D));
          D.dirty = false;
          self._ixDraft = null;
        }
        if (self.el && self.el.publishStatus) self.el.publishStatus.textContent = 'Data settings saved · publish to apply';
        self.ixRenderDestMenu();
        if (self.ixAfterCanvasRender) self.ixAfterCanvasRender();
      } catch (e) {
        if (msg) { msg.style.color = '#fca5a5'; msg.textContent = `Could not save: ${e.message}`; }
      }
    };
    if (self.ixFocusWidgetId) self.ixFocusWidgetId = null;
  };

  function bindingPayload(D) {
    const dests = orderDests(D.destinations);
    return {
      destinations: dests, multi: dests.length > 1 ? true : !!D.multi,
      table_id: dests.includes('data') ? (D.table_id || null) : null,
      esign: dests.includes('esign') ? D.esign : null,
      google: dests.includes('google') ? D.google : null,
      thank_you_message: (D.thank_you_message || '').trim() || null,
      thank_you_seconds: Number(D.thank_you_seconds) || 4,
      idle_seconds: Number(D.idle_seconds) || 0,
      consent_text: (D.consent_text || '').trim() || null,
      row_update: {
        mode: D.row_update && D.row_update.mode === 'update' ? 'update' : 'insert',
        match_key: (D.row_update && D.row_update.match_key) || '',
        match_widget_id: (D.row_update && D.row_update.match_widget_id) || '',
        on_occupied: D.row_update && D.row_update.on_occupied === 'overwrite' ? 'overwrite' : 'refuse',
        guard_key: (D.row_update && D.row_update.guard_key) || '',
        clear_keys: (D.row_update && D.row_update.clear_keys) || [],
        log_table_id: (D.row_update && D.row_update.log_table_id) || null,
        stamp_key: (D.row_update && D.row_update.stamp_key) || '',
        set_values: (D.row_update && D.row_update.set_values && typeof D.row_update.set_values === 'object' && !Array.isArray(D.row_update.set_values)) ? D.row_update.set_values : {},
      },
    };
  }
  IX.bindingPayload = bindingPayload;

  // Delivery status per destination, with Retry for anything that has not arrived.
  Editor.ixRenderDeliveries = async function (layout, box) {
    if (!box) return;
    let data;
    try { data = await api('GET', `/api/layouts/${encodeURIComponent(layout.id)}/deliveries`); } catch (_) { return; }
    if (!document.body.contains(box)) return;
    const summary = data.summary || {};
    const ids = Object.keys(summary);
    if (!ids.length) return;
    const waiting = (data.items || []).filter((i) => i.status !== 'delivered').slice(0, 10);
    box.innerHTML = `
      <details class="ix-deliveries" style="margin-top:10px;" ${waiting.length ? 'open' : ''}>
        <summary style="cursor:pointer;font-weight:600;font-size:.82rem;">Delivery status ${waiting.length ? `<small style="color:#fde68a;">· ${waiting.length} need attention</small>` : '<small style="color:#86efac;">· all delivered</small>'}</summary>
        ${DEST.filter((d) => summary[d.id]).map((d) => { const c = summary[d.id]; return `<div style="font-size:.8rem;margin:3px 0;"><b>${esc(d.label)}</b>: ${c.delivered || 0} delivered · ${c.pending || 0} waiting to retry · ${c.failed || 0} failed</div>`; }).join('')}
        ${waiting.map((i) => `<div style="font-size:.78rem;margin:4px 0;padding:4px 6px;border-radius:6px;background:rgba(255,255,255,.04);">
            <b>${esc(i.label)}</b> · ${i.status === 'failed' ? '<span style="color:#fca5a5;">failed</span>' : '<span style="color:#fde68a;">waiting</span>'} · ${esc(i.attempts)} tr${i.attempts === 1 ? 'y' : 'ies'}<br>
            <span style="color:#aaa;">${esc(i.last_error || '')}</span><br>
            <button type="button" class="btn btn-secondary btn-sm" data-retry="${esc(i.id)}" style="margin-top:3px;">Retry now</button></div>`).join('')}
      </details>`;
    box.querySelectorAll('[data-retry]').forEach((btn) => btn.onclick = async () => {
      btn.disabled = true; btn.textContent = 'Retrying…';
      try { await api('POST', `/api/deliveries/${encodeURIComponent(btn.dataset.retry)}/retry`); } catch (e) { window.alert(e.message); }
      this.ixRenderDeliveries(layout, box);
    });
  };

  const origWidget = Editor.renderLayoutWidgetProps;
  Editor.renderLayoutWidgetProps = function (w) {
    origWidget.apply(this, arguments);
    const layout = this.currentLayout;
    if (!layout || !w || (!FORM_TYPES[w.type || w.widget_type] && (w.type || w.widget_type) !== 'checkin-lookup' && (w.type || w.widget_type) !== 'field-lookup') || !this.el.props) return;
    const fieldHtml = `
      <div class="prop-group ix-widget-data-summary" id="ix-field-section">
        <div id="ix-field-body"><p class="props-empty">Loading…</p></div>
      </div>`;
    const slot = this.el.props.querySelector('#ix-data-slot');
    if (slot) slot.insertAdjacentHTML('beforeend', fieldHtml);
    else this.el.props.insertAdjacentHTML('beforeend', fieldHtml);
    this.ixRenderWidgetDataSummary(layout, w);
  };

  // The table the inspector can bind into: the saved binding, or the table
  // currently chosen under Send data to (even before that choice is saved).
  async function chosenDataTable(info, layout) {
    const saved = (info && (info.table || (info.data && info.data.table))) || null;
    const savedFields = ((info && info.data && info.data.fields) || (info && info.fields) || []).filter((f) => f && f.hidden_in_version == null);
    const draft = (typeof Editor !== 'undefined' && Editor._ixDraft) || null;
    const destinations = (draft && draft.layoutId === layout.id && draft.destinations) || (info && info.destinations) || ['data'];
    const tableId = draft && draft.layoutId === layout.id && destinations.includes('data') ? draft.table_id : null;
    if (!tableId) return saved ? { table: saved, fields: savedFields } : null;
    if (saved && saved.id === tableId) return { table: saved, fields: savedFields };
    try {
      const detail = await api('GET', `/api/data/tables/${encodeURIComponent(tableId)}`);
      const table = detail.table || { id: tableId, name: tableId };
      return { table, fields: (detail.fields || []).filter((f) => f && f.hidden_in_version == null) };
    } catch (_) {
      return null;
    }
  }
  IX.chosenDataTable = chosenDataTable;

  function fieldOptions(fields, current, usedHere) {
    return fields.map((x) => `<option value="${esc(x.id)}" ${x.id === current ? 'selected' : ''}>${esc(x.label)} · ${esc(x.type)}${usedHere.has(x.id) ? ' (used by another widget)' : ''}</option>`).join('');
  }

  /* Per-widget: one "saves to" line for each destination saved on the layout. */
  Editor.ixRenderFieldBinding = async function (layout, w, force) {
    const body = document.getElementById('ix-field-body');
    if (!body) return;
    let info;
    try { info = await IX.binding(layout.id, force); } catch (e) { body.innerHTML = `<small style="color:#fca5a5;">${esc(e.message)}</small>`; return; }
    const selected = this.selectedWidget;
    if (!document.body.contains(body) || !selected || (selected !== w && selected.id !== w.id)) return;
    const dests = orderDests(info.destinations || ['data']);
    const summary = document.getElementById('ix-field-summary');
    const parts = [];
    const used = (dest) => new Set((layout.widgets || []).filter((x) => x !== w && x.id !== w.id && mapOf(x, dest)).map((x) => mapOf(x, dest)));
    const labels = [];
    const widgetType = w.type || w.widget_type;
    if (dests.includes('data')) {
      const chosen = await chosenDataTable(info, layout);
      if (!document.body.contains(body) || !this.selectedWidget || (this.selectedWidget !== w && this.selectedWidget.id !== w.id)) return;
      if (!chosen) {
        body.__chosenTable = null;
        parts.push('<small class="tpl-field-help" style="color:#888;display:block;">Data collection: choose a table under Send data to on the Data tab to save this widget into a field.</small>');
      }
      else {
        const fields = chosen.fields;
        const cur = mapOf(w, 'data'), usedHere = used('data'), f = fields.find((x) => x.id === cur);
        labels.push(f ? f.label : '');
        const nameLabel = widgetType === 'directory-person' ? 'Name' : 'Field';
        parts.push(`<div class="prop-group"><label>${dests.length > 1 ? 'Data collection · ' : ''}${nameLabel} in “${esc(chosen.table.name)}”</label>
          <select data-map="data" style="${inputStyle}"><option value="">— Not saved (goes to “New data”) —</option>
          ${fieldOptions(fields, cur, usedHere)}</select>
          ${cur && !f ? '<div style="color:#fde68a;font-size:.8rem;">⚠ The field this widget saved to is hidden or gone. Pick another one.</div>' : ''}
          <button type="button" class="btn btn-secondary btn-sm" id="ix-add-field" style="width:100%;margin-top:4px;">＋ Add a field for this</button></div>`);
        if (widgetType === 'directory-person' && w.props && w.props.include_email) {
          const attrs = w.props.attribute_fields || {};
          const emailCur = attrs.email || '';
          const emailField = fields.find((x) => x.id === emailCur);
          if (emailField) labels.push(emailField.label);
          parts.push(`<div class="prop-group"><label>Email in “${esc(chosen.table.name)}”</label>
            <select data-attr="email" style="${inputStyle}"><option value="">— Do not save email —</option>
            ${fieldOptions(fields, emailCur, usedHere)}</select>
            <small class="tpl-field-help" style="display:block;color:#888;">Saved when a suggestion includes an email. The name above is still the display name.</small>
            <button type="button" class="btn btn-secondary btn-sm" data-add-attr="email" style="width:100%;margin-top:4px;">＋ Add a field for email</button></div>`);
        }
        body.__chosenTable = chosen.table;
      }
    }
    if (dests.includes('esign')) {
      if (!info.esign_form) parts.push('<small class="tpl-field-help" style="color:#888;display:block;">E-signature form: pick the form on the Data tab to map this widget.</small>');
      else {
        const fields = (info.esign && info.esign.fields) || [];
        const cur = mapOf(w, 'esign'), usedHere = used('esign'), f = fields.find((x) => x.id === cur);
        labels.push(f ? f.label : '');
        const group = (title, list) => list.length ? `<optgroup label="${esc(title)}">${list.map((x) => `<option value="${esc(x.id)}" ${x.id === cur ? 'selected' : ''}>${esc(x.label)}${x.required ? ' *' : ''} · ${esc(x.esign_type)}${usedHere.has(x.id) ? ' (used by another widget)' : ''}</option>`).join('')}</optgroup>` : '';
        parts.push(`<div class="prop-group"><label>${dests.length > 1 ? 'E-signature form · ' : ''}Field on “${esc(info.esign_form.name)}”</label>
          <select data-map="esign" style="${inputStyle}"><option value="">— Not mapped (ignored) —</option>
          ${group('Form fields', fields.filter((x) => x.id.startsWith('f.')))}${group('Row added per submission', fields.filter((x) => x.id.startsWith('r.')))}${group('Who is submitting', fields.filter((x) => x.id.startsWith('$')))}</select>
          ${cur && !f ? '<div style="color:#fde68a;font-size:.8rem;">⚠ This widget is mapped to a field that is not on the form any more. Pick another one.</div>' : ''}
          ${cur === '$pin' && w.type === 'textbox' ? '<small class="tpl-field-help" style="display:block;color:#888;">The PIN box hides what is typed and is never stored with the entry.</small>' : ''}
          <small class="tpl-field-help" style="display:block;color:#888;">* required for the entry to be accepted.</small></div>`);
      }
    }
    if (dests.includes('google')) {
      const g = (info.binding && info.binding.google) || {};
      const col = (g.columns || []).find((c) => c.widget_id === w.id);
      labels.push(col ? col.header : '');
      parts.push(`<div class="prop-group"><label>Google apps</label><div style="font-size:.82rem;">${col ? `Goes to column “${esc(col.header)}”` : 'Not sent to the sheet'}</div><small class="tpl-field-help" style="display:block;color:#888;">Choose the columns on the Data tab.</small></div>`);
    }
    if (summary) summary.textContent = labels.filter(Boolean).join(' · ') || 'not saved';
    const top = document.getElementById('ix-widget-summary');
    if (top) {
      const saved = labels.filter(Boolean);
      const tableName = body.__chosenTable && body.__chosenTable.name;
      const text = saved.length ? ('Saves to: ' + (tableName ? tableName + ' > ' : '') + saved.join(', ')) : 'Not saved';
      top.innerHTML = `<button type="button" data-open-data-tab style="width:100%;text-align:left;margin:0 0 .6rem;padding:.35rem .5rem;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;color:var(--text,#e6edf3);cursor:pointer;">${esc(text)}</button>`;
      const open = top.querySelector('[data-open-data-tab]');
      if (open) open.onclick = () => { this.paneMode = 'data'; this.renderProps(); };
    }
    body.innerHTML = parts.join('') || '<small class="tpl-field-help" style="color:#888;">Choose where this layout sends its data under “Send data to”.</small>';
    body.querySelectorAll('[data-map]').forEach((sel) => sel.onchange = (e) => {
      setMap(w, sel.dataset.map, e.target.value, dests);
      this.saveCurrent({ silent: true });
      this.ixRenderFieldBinding(layout, w);
    });
    const tableId = body.__chosenTable && body.__chosenTable.id;
    const add = body.querySelector('#ix-add-field');
    if (add) add.onclick = async () => {
      const label = window.prompt('Field label', (w.props && w.props.label) || 'New field');
      if (label == null || !label.trim() || !tableId) return;
      const t = IX.fieldTypeFor(w);
      try {
        const res = await api('POST', `/api/data/tables/${encodeURIComponent(tableId)}/fields`, { label: label.trim(), type: t.type, config: t.config });
        const field = res.field || (res.fields || []).slice(-1)[0];
        if (field && field.id) setMap(w, 'data', field.id, dests);
        await this.saveCurrent({ silent: true });
        await IX.binding(layout.id, true);
        this.ixRenderFieldBinding(layout, w);
      } catch (e) { window.alert(`Could not add the field: ${e.message}`); }
    };
    const setAttr = (name, value) => {
      w.props = w.props || {};
      const attrs = Object.assign({}, w.props.attribute_fields || {});
      if (value) attrs[name] = value; else delete attrs[name];
      if (Object.keys(attrs).length) w.props.attribute_fields = attrs; else delete w.props.attribute_fields;
    };
    body.querySelectorAll('[data-attr]').forEach((sel) => sel.onchange = (e) => {
      setAttr(sel.dataset.attr, e.target.value);
      this.saveCurrent({ silent: true });
      this.ixRenderFieldBinding(layout, w);
    });
    body.querySelectorAll('[data-add-attr]').forEach((btn) => btn.onclick = async () => {
      const label = window.prompt('Field label', btn.dataset.addAttr === 'email' ? 'Email' : 'Field');
      if (label == null || !label.trim() || !tableId) return;
      try {
        const res = await api('POST', `/api/data/tables/${encodeURIComponent(tableId)}/fields`, { label: label.trim(), type: btn.dataset.addAttr === 'email' ? 'email' : 'text', config: {} });
        const field = res.field || (res.fields || []).slice(-1)[0];
        if (field && field.id) setAttr(btn.dataset.addAttr, field.id);
        await this.saveCurrent({ silent: true });
        await IX.binding(layout.id, true);
        this.ixRenderFieldBinding(layout, w);
      } catch (e) { window.alert(`Could not add the field: ${e.message}`); }
    });
  };

  Editor.ixRenderWidgetDataSummary = async function (layout, w, force) {
    const body = document.getElementById('ix-field-body');
    if (!body) return;
    let info;
    try { info = await IX.binding(layout.id, force); }
    catch (e) { body.innerHTML = `<small style="color:#fca5a5;">${esc(e.message)}</small>`; return; }
    if (!document.body.contains(body) || !this.selectedWidget || this.selectedWidget.id !== w.id) return;
    const type = w.type || w.widget_type;
    if (['dropdown', 'directory-person', 'checkin-lookup', 'field-lookup'].includes(type) && this._ensureDirectoryContext) this._ensureDirectoryContext();
    const dests = orderDests(info.destinations || ['data']);
    const lines = [];
    if (type === 'checkin-lookup' || type === 'field-lookup') {
      lines.push(isLegacyCheckinWidget(w) ? '<b>Check-in lookup settings</b> are in the Data tab.' : '<b>Field lookup settings</b> are in the Data tab.');
    } else {
      const names = [];
      if (dests.includes('data')) {
        const chosen = await chosenDataTable(info, layout);
        if (!document.body.contains(body) || !this.selectedWidget || this.selectedWidget.id !== w.id) return;
        const id = mapOf(w, 'data');
        const fields = chosen ? chosen.fields : [];
        const field = fields.find((f) => (f.id || f.key) === id);
        if (field) names.push((chosen.table.name ? chosen.table.name + ' > ' : '') + (field.label || field.key));
        else if (!chosen) names.push('Choose a table to map this widget');
        else names.push('Not mapped');
      }
      if (dests.includes('esign') && mapOf(w, 'esign')) {
        const f = ((info.esign && info.esign.fields) || []).find((x) => x.id === mapOf(w, 'esign'));
        if (f) names.push('E-signature > ' + (f.label || f.id));
      }
      const google = (info.binding && info.binding.google) || {};
      const column = (google.columns || []).find((c) => c.widget_id === w.id);
      if (dests.includes('google') && column) names.push('Google Sheets > ' + column.header);
      lines.push('<b>Saves to:</b> ' + esc(names.join(' · ') || 'Not saved'));
      const p = w.props || {};
      let source = '';
      if (type === 'dropdown') {
        if (p.options_from === 'table') {
          const table = (this._dirCtx && this._dirCtx.tables || []).find((t) => t.id === p.options_table_id);
          const key = p.options_label_key || p.options_value_key;
          source = 'Options from: table ' + (table ? table.name : 'selected data table') + (key ? ' > ' + key : '');
        } else source = 'Options from: typed list';
      } else if (type === 'directory-person') {
        const kind = this._directoryKind ? this._directoryKind(p) : p.source_kind;
        const table = (this._dirCtx && this._dirCtx.tables || []).find((t) => t.id === p.lookup_table_id);
        const key = p.label_key || (p.search_keys || [])[0];
        source = 'Source: ' + (kind === 'google' ? 'Google staff directory' : kind === 'signins' ? 'Today’s sign-ins' : 'table lookup' + (table ? ' ' + table.name : '') + (key ? ' > ' + key : ''));
      }
      if (source) lines.push(`<small class="ix-map-muted">${esc(source)}</small>`);
      if (type === 'textbox' && p.fill_from && p.fill_from !== 'none') lines.push(`<small class="ix-map-muted">Filled from directory: ${esc(p.fill_from)}</small>`);
    }
    body.innerHTML = `<div class="ix-summary-lines">${lines.map((line) => `<div>${line}</div>`).join('')}<button type="button" class="btn btn-secondary btn-sm" data-edit-data style="margin-top:6px;">Edit in Data tab</button></div>`;
    const openData = () => { this.ixFocusWidgetId = w.id; this.paneMode = 'data'; this.renderProps(); };
    body.querySelector('[data-edit-data]').onclick = openData;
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

  /* ── Canvas data-link pill: compact mapping for selected interactive widgets ─ */
  const PILL_TYPES = Object.assign({
    button: 1,
    'checkin-lookup': 1,
    'field-lookup': 1,
    keyboard: 1,
    'data-table-display': 1,
  }, FORM_TYPES);

  function widgetTypeOf(w) {
    return (w && (w.type || w.widget_type)) || '';
  }

  function isDataLinkWidget(w, layout) {
    if (!w) return false;
    const type = widgetTypeOf(w);
    if (FORM_TYPES[type] || type === 'button' || type === 'checkin-lookup' || type === 'field-lookup' || type === 'keyboard') return true;
    if (type === 'data-table-display' || type === 'data-table') {
      const p = (w && w.props) || {};
      if (p.display_only === true) return false;
      if (p.display_only === false) return true;
      return !!p.editable;
    }
    return false;
  }
  IX.isDataLinkWidget = isDataLinkWidget;
  IX.PILL_TYPES = PILL_TYPES;

  function draftFields(D) {
    return (D && D._fields && D._fields.tableId === D.table_id && D._fields.fields) || [];
  }

  function editorTableName(editor, tableId) {
    if (!tableId) return '';
    const lists = [
      (editor && editor._ixDataTables) || [],
      (editor && editor._dirCtx && editor._dirCtx.tables) || [],
      (editor && editor._tableDisplayContext && editor._tableDisplayContext.tables) || [],
    ];
    for (let i = 0; i < lists.length; i++) {
      const hit = lists[i].find((t) => t && t.id === tableId);
      if (hit) return hit.name || tableId;
    }
    return '';
  }

  function pillTypeLabel(editor, w) {
    const type = widgetTypeOf(w);
    if (type === 'data-table-display' || type === 'data-table') return 'Data table';
    return editor && editor.getWidgetLabel ? editor.getWidgetLabel(type) : type;
  }

  function pillModel(editor, w) {
    const type = widgetTypeOf(w);
    const typeLabel = pillTypeLabel(editor, w);
    const layout = editor && editor.currentLayout;
    const D = editor && editor._ixDraft && layout && editor._ixDraft.layoutId === layout.id ? editor._ixDraft : null;
    const tableId = D && D.table_id;
    if (type === 'button') {
      const action = (w.props && w.props.action) || 'page_switch';
      if (action === 'submit_page') {
        const name = editorTableName(editor, tableId);
        return { typeLabel, linkText: name ? ('Submit → ' + name) : 'Submit', state: tableId ? 'linked' : 'no-table', match: false, tableId: tableId || '', mapped: '', kind: 'button' };
      }
      if (action === 'play_sound') {
        return { typeLabel, linkText: 'Play sound', state: 'linked', match: false, tableId: tableId || '', mapped: '', kind: 'button' };
      }
      const layouts = (editor && editor.layouts) || [];
      const target = layouts.find((item) => item.id === ((w.props && w.props.targetPageId) || ''));
      return { typeLabel, linkText: target ? target.name : 'Switch layout', state: 'linked', match: false, tableId: tableId || '', mapped: '', kind: 'button' };
    }
    if (type === 'checkin-lookup' || type === 'field-lookup') {
      if (isLegacyCheckinWidget(w)) {
        const openId = (w.props && w.props.open_table_id) || '';
        const name = editorTableName(editor, openId);
        return { typeLabel, linkText: name || (openId ? openId : 'Unlinked'), state: openId ? 'linked' : 'unlinked', match: false, tableId: openId, mapped: '', kind: 'checkin' };
      }
      const tableIdLookup = (w.props && w.props.lookup_table_id) || '';
      const name = editorTableName(editor, tableIdLookup);
      const displayKey = (w.props && w.props.display_key) || '';
      const matchKey = (w.props && w.props.match_key) || '';
      const bits = [name || (tableIdLookup ? tableIdLookup : 'Unlinked')];
      if (matchKey && displayKey) bits.push(matchKey + ' → ' + displayKey);
      return { typeLabel: type === 'checkin-lookup' ? 'Field lookup' : typeLabel, linkText: bits.join(' · '), state: tableIdLookup && matchKey && displayKey ? 'linked' : 'unlinked', match: false, tableId: tableIdLookup, mapped: displayKey, kind: 'field-lookup' };
    }
    if (type === 'keyboard') {
      const mode = (w.props && w.props.mode) || 'full';
      const labels = { full: 'Letters', number: 'Number pad', full_keyboard: 'Letters and symbols' };
      return { typeLabel, linkText: labels[mode] || mode, state: 'linked', match: false, tableId: '', mapped: '', kind: 'keyboard' };
    }
    if (type === 'data-table-display') {
      const displayId = (w.props && w.props.display_table_id) || '';
      const name = editorTableName(editor, displayId);
      const cols = Array.isArray(w.props && w.props.display_columns) ? w.props.display_columns.length : 0;
      const base = name || (displayId ? displayId : 'Unlinked');
      const linkText = cols ? (base + ' · ' + cols + (cols === 1 ? ' col' : ' cols')) : base;
      return { typeLabel, linkText, state: displayId ? 'linked' : 'unlinked', match: false, tableId: displayId, mapped: '', kind: 'data-table' };
    }
    const fields = draftFields(D);
    const mapped = w ? mapOf(w, 'data') : '';
    const field = fields.find((f) => (f.id || f.key) === mapped);
    const match = !!(D && D.row_update && D.row_update.mode === 'update' && w && D.row_update.match_widget_id === w.id);
    let linkText = 'Unlinked';
    let state = 'unlinked';
    if (!tableId) {
      linkText = 'Connect table';
      state = 'no-table';
    } else if (field) {
      linkText = field.label || field.key || mapped;
      state = 'linked';
    } else if (mapped) {
      linkText = fieldLabel(fields, mapped) || mapped;
      state = 'linked';
    }
    return { typeLabel, linkText, state, match, tableId: tableId || '', mapped, kind: 'form' };
  }
  IX.pillModel = pillModel;

  function pillInnerHtml(model) {
    const match = model.match ? '<span class="ix-data-pill-match">Match</span>' : '';
    return `<span class="ix-data-pill-type">${esc(model.typeLabel)}</span><span class="ix-data-pill-sep">·</span><span class="ix-data-pill-link">${esc(model.linkText)}</span>${match}<span class="ix-data-pill-caret" aria-hidden="true">▾</span>`;
  }
  IX.pillInnerHtml = pillInnerHtml;

  function plainLabelHtml(editor, label) {
    return `<div class="interactive-widget-label"><span class="interactive-widget-label-text">${editor.esc(label)}</span><span class="interactive-widget-label-arrow interactive-widget-label-arrow-ne"></span><span class="interactive-widget-label-arrow interactive-widget-label-arrow-sw"></span></div>`;
  }

  Editor.ixDataLinkLabelHtml = function (w, label) {
    if (!isDataLinkWidget(w, this.currentLayout)) return plainLabelHtml(this, label);
    const model = pillModel(this, w);
    const title = model.kind === 'button' ? 'Button action and data' : model.kind === 'checkin' ? 'Check-in lookup settings' : model.kind === 'field-lookup' ? 'Field lookup settings' : model.kind === 'keyboard' ? 'Keyboard settings' : model.kind === 'data-table' ? 'Data-table settings' : 'Link this widget to a data column';
    return `<div class="interactive-widget-label ix-data-label"><button type="button" class="ix-data-pill is-${esc(model.state)}${model.match ? ' is-match' : ''}" data-data-pill="${this.esc(w.id)}" aria-haspopup="dialog" aria-expanded="false" title="${esc(title)}">${pillInnerHtml(model)}</button><span class="interactive-widget-label-arrow interactive-widget-label-arrow-ne"></span><span class="interactive-widget-label-arrow interactive-widget-label-arrow-sw"></span></div>`;
  };

  async function ensureDataLinkMeta(editor) {
    const layout = editor && editor.currentLayout;
    if (!layout) return null;
    const D = await ensureLayoutDraft(editor);
    try { editor._ixDataTables = await IX.tableList(); }
    catch (_) { editor._ixDataTables = editor._ixDataTables || []; }
    if (D && D.table_id && !(D._fields && D._fields.tableId === D.table_id)) {
      try {
        const detail = await api('GET', `/api/data/tables/${encodeURIComponent(D.table_id)}`);
        D._fields = { tableId: D.table_id, table: detail.table || null, fields: (detail.fields || []).filter((f) => f && f.hidden_in_version == null) };
      } catch (_) {
        D._fields = { tableId: D.table_id, fields: [] };
      }
    }
    return D;
  }
  IX.ensureDataLinkMeta = ensureDataLinkMeta;

  function markDraftDirty(editor) {
    const D = editor && editor._ixDraft;
    if (D) D.dirty = true;
  }

  function syncDataTab(editor) {
    if (editor && (editor.paneMode === 'data' || editor.paneMode === 'layout') && editor.ixRenderDestMenu) editor.ixRenderDestMenu();
    else if (editor && editor.selectedWidget && editor.ixRenderWidgetDataSummary && editor.paneMode !== 'data' && editor.paneMode !== 'layout') {
      const body = document.getElementById('ix-field-body');
      if (body) editor.ixRenderWidgetDataSummary(editor.currentLayout, editor.selectedWidget);
    }
  }

  Editor.ixRefreshDataLinkPills = function () {
    const canvas = this.el && this.el.canvas;
    if (!canvas) return;
    canvas.querySelectorAll('[data-data-pill]').forEach((btn) => {
      const w = (this.currentLayout && this.currentLayout.widgets || []).find((item) => item.id === btn.dataset.dataPill);
      if (!w) return;
      const model = pillModel(this, w);
      btn.className = `ix-data-pill is-${model.state}${model.match ? ' is-match' : ''}`;
      btn.innerHTML = pillInnerHtml(model);
      btn.setAttribute('aria-expanded', this._ixDataPopover && this._ixDataPopover.widgetId === w.id ? 'true' : 'false');
    });
  };

  Editor.ixCloseDataLinkPopover = function () {
    const pop = document.querySelector('.ix-data-popover');
    if (pop) pop.remove();
    this._ixDataPopover = null;
    this.ixRefreshDataLinkPills();
  };

  Editor.ixOnSelectionChanged = function () {
    if (!this._ixDataPopover) return;
    if (!this.selectedWidgetId || this.selectedWidgetId !== this._ixDataPopover.widgetId) this.ixCloseDataLinkPopover();
  };

  Editor.ixPositionDataLinkPopover = function () {
    const pop = document.querySelector('.ix-data-popover');
    const widgetId = this._ixDataPopover && this._ixDataPopover.widgetId;
    if (!pop || !widgetId) return;
    const pill = this.el && this.el.canvas && this.el.canvas.querySelector(`[data-data-pill="${CSS.escape(String(widgetId))}"]`);
    const viewport = (this._canvasViewport && this._canvasViewport()) || document.getElementById('interactive-canvas-viewport') || document.body;
    const anchor = pill ? pill.getBoundingClientRect() : { left: 16, right: 16, top: 16, bottom: 40, width: 0, height: 0 };
    const view = viewport.getBoundingClientRect ? viewport.getBoundingClientRect() : { left: 8, top: 8, right: window.innerWidth - 8, bottom: window.innerHeight - 8 };
    const pad = 8;
    const width = pop.offsetWidth || 280;
    const height = pop.offsetHeight || 220;
    let left = anchor.left;
    let top = anchor.bottom + 6;
    if (top + height > view.bottom - pad) top = anchor.top - height - 6;
    if (top < view.top + pad) top = Math.max(pad, view.top + pad);
    if (left + width > view.right - pad) left = view.right - width - pad;
    if (left < view.left + pad) left = view.left + pad;
    if (left + width > window.innerWidth - pad) left = window.innerWidth - width - pad;
    if (left < pad) left = pad;
    if (top + height > window.innerHeight - pad) top = Math.max(pad, window.innerHeight - height - pad);
    pop.style.left = Math.round(left) + 'px';
    pop.style.top = Math.round(top) + 'px';
  };

  Editor.ixAfterCanvasRender = function () {
    this.ixBindDataLinkPills();
    this.ixRefreshDataLinkPills();
    const layout = this.currentLayout;
    if (layout && (layout.widgets || []).some((w) => isDataLinkWidget(w, layout))) {
      ensureDataLinkMeta(this).then(() => {
        if (this.currentLayout && this.currentLayout.id === layout.id) this.ixRefreshDataLinkPills();
        if (this._ixDataPopover) this.ixPaintDataLinkPopover();
      }).catch(() => {});
    }
    if (this._ixDataPopover) {
      if (this.selectedWidgetId === this._ixDataPopover.widgetId) {
        this.ixPaintDataLinkPopover();
      } else {
        this.ixCloseDataLinkPopover();
      }
    }
  };

  Editor.ixBindDataLinkPills = function () {
    const canvas = this.el && this.el.canvas;
    if (!canvas) return;
    canvas.querySelectorAll('[data-data-pill]').forEach((btn) => {
      const stop = (e) => { e.stopPropagation(); };
      btn.addEventListener('pointerdown', stop);
      btn.addEventListener('mousedown', stop);
      btn.addEventListener('click', (e) => {
        e.preventDefault();
        e.stopPropagation();
        const id = btn.dataset.dataPill;
        if (this._ixDataPopover && this._ixDataPopover.widgetId === id) this.ixCloseDataLinkPopover();
        else this.ixOpenDataLinkPopover(id);
      });
    });
    if (!this._ixDataPopoverDocBound) {
      this._ixDataPopoverDocBound = true;
      document.addEventListener('pointerdown', (e) => {
        if (!this._ixDataPopover) return;
        const pop = document.querySelector('.ix-data-popover');
        if (pop && pop.contains(e.target)) return;
        if (e.target && e.target.closest && e.target.closest('[data-data-pill]')) return;
        this.ixCloseDataLinkPopover();
      }, true);
      document.addEventListener('keydown', (e) => {
        if (e.key === 'Escape' && this._ixDataPopover) {
          e.preventDefault();
          this.ixCloseDataLinkPopover();
        }
      });
      window.addEventListener('resize', () => { if (this._ixDataPopover) this.ixPositionDataLinkPopover(); });
    }
  };

  Editor.ixOpenDataLinkPopover = async function (widgetId) {
    const layout = this.currentLayout;
    const w = layout && (layout.widgets || []).find((item) => item.id === widgetId);
    if (!w || !isDataLinkWidget(w, layout)) return;
    this.ixCloseDataLinkPopover();
    this._ixDataPopover = { widgetId, loading: true };
    const pop = document.createElement('div');
    pop.className = 'ix-data-popover';
    pop.setAttribute('role', 'dialog');
    pop.setAttribute('aria-label', 'Widget data link');
    pop.innerHTML = '<p class="ix-map-muted">Loading data settings…</p>';
    document.body.appendChild(pop);
    this.ixPositionDataLinkPopover();
    this.ixRefreshDataLinkPills();
    try { await ensureDataLinkMeta(this); }
    catch (_) {}
    if (((w.type || w.widget_type) === 'checkin-lookup' || (w.type || w.widget_type) === 'field-lookup') && this._ensureDirectoryContext) this._ensureDirectoryContext();
    if (!this._ixDataPopover || this._ixDataPopover.widgetId !== widgetId) return;
    this._ixDataPopover.loading = false;
    this.ixPaintDataLinkPopover();
  };

  function bindPillFooter(editor, pop, w, morePane) {
    const openMore = () => {
      editor.selectedWidget = w;
      editor.selectedWidgetId = w.id;
      editor.selectedWidgetIds = [w.id];
      if (editor._syncSelectionClasses) editor._syncSelectionClasses();
      editor.ixFocusWidgetId = w.id;
      editor.paneMode = morePane || 'data';
      try { localStorage.setItem('signage.editorPaneMode', editor.paneMode); } catch (_) {}
      editor.ixCloseDataLinkPopover();
      if (editor.renderProps) editor.renderProps();
    };
    const setup = pop.querySelector('[data-pill-setup]');
    const more = pop.querySelector('[data-pill-more]');
    if (setup) setup.onclick = openMore;
    if (more) more.onclick = openMore;
    const saveBtn = pop.querySelector('[data-pill-save]');
    if (saveBtn) saveBtn.onclick = async () => {
      saveBtn.disabled = true;
      try {
        if (editor.saveCurrent) await editor.saveCurrent({ silent: true });
        const draft = editor._ixDraft;
        if (draft && draft.dirty && editor.currentLayout) {
          IX.cache[editor.currentLayout.id] = await api('PUT', `/api/layouts/${encodeURIComponent(editor.currentLayout.id)}/data-binding`, bindingPayload(draft));
          draft.dirty = false;
        }
        if (editor._ixDataPopover) editor._ixDataPopover.savedNote = 'Saved';
        if (editor.el && editor.el.publishStatus) editor.el.publishStatus.textContent = 'Data settings saved · publish to apply';
        editor.ixPaintDataLinkPopover();
        syncDataTab(editor);
      } catch (e) {
        if (editor._ixDataPopover) editor._ixDataPopover.savedNote = '';
        window.alert(`Could not save: ${e.message}`);
        saveBtn.disabled = false;
      }
    };
    editor.ixPositionDataLinkPopover();
  }

  function paintActionPopover(editor, pop, w, D, tables, tableId, type, typeLabel, state) {
    const live = () => ((editor.currentLayout && editor.currentLayout.widgets) || []).find((item) => item.id === w.id) || w;
    const tableOpts = `<option value="">Choose a table</option>` + (tables || []).filter((t) => !t.archived_at || t.id === tableId).map((t) => `<option value="${esc(t.id)}" ${t.id === tableId ? 'selected' : ''}>${esc(t.name)}</option>`).join('');
    const unsaved = D && D.dirty ? '<p class="ix-data-unsaved">Unsaved data settings — click Save to keep them.</p>' : '';
    const saved = state.savedNote ? `<p class="ix-data-saved">${esc(state.savedNote)}</p>` : '';
    const foot = `<div class="ix-data-popover-foot">
        <button type="button" class="ix-data-more" data-pill-more>More data settings…</button>
        <button type="button" class="btn btn-primary btn-sm" data-pill-save>Save</button>
      </div>`;
    if (type === 'button') {
      const p = w.props || {};
      const action = p.action || 'page_switch';
      const otherLayouts = ((editor._signageLayouts && editor._signageLayouts()) || editor.layouts || []).filter((item) => item.id !== editor.currentLayoutId && item.kind !== 'label');
      const soundWidgets = ((editor.currentLayout && editor.currentLayout.widgets) || []).filter((item) => (item.type || item.widget_type) === 'sound');
      pop.innerHTML = `
        <h3>${esc(typeLabel)}</h3>
        ${unsaved}${saved}
        <div class="ix-data-field"><label for="ix-pill-action">Action</label>
          <select id="ix-pill-action">
            <option value="page_switch" ${action === 'page_switch' ? 'selected' : ''}>Switch to another layout</option>
            <option value="submit_page" ${action === 'submit_page' ? 'selected' : ''}>Submit form values</option>
            <option value="play_sound" ${action === 'play_sound' ? 'selected' : ''}>Play sound</option>
          </select>
        </div>
        ${action === 'submit_page' ? `<div class="ix-data-field"><label for="ix-pill-table">Saves to table</label><select id="ix-pill-table">${tableOpts}</select></div>
          ${!tableId ? '<p class="ix-data-field"><button type="button" class="ix-data-setup" data-pill-setup>Set up in Data tab…</button></p>' : ''}` : ''}
        ${action === 'page_switch' ? `<div class="ix-data-field"><label for="ix-pill-target">Target layout</label><select id="ix-pill-target"><option value="">No layout switch</option>${otherLayouts.map((item) => `<option value="${esc(item.id)}" ${p.targetPageId === item.id ? 'selected' : ''}>${esc(item.name)}</option>`).join('')}</select></div>` : ''}
        ${action === 'play_sound' ? `<div class="ix-data-field"><label for="ix-pill-sound">Sound widget</label><select id="ix-pill-sound"><option value="">Select sound widget</option>${soundWidgets.map((item) => `<option value="${esc(item.id)}" ${p.targetSoundWidgetId === item.id ? 'selected' : ''}>${esc((item.props && item.props.label) || item.id)}</option>`).join('')}</select></div>` : ''}
        ${foot}`;
      const actionSel = pop.querySelector('#ix-pill-action');
      if (actionSel) actionSel.onchange = () => {
        const widget = live();
        widget.props = widget.props || {};
        widget.props.action = actionSel.value;
        if (editor.saveCurrent) editor.saveCurrent({ silent: true });
        editor.ixRefreshDataLinkPills();
        editor.ixPaintDataLinkPopover();
        if (editor.renderCanvas) editor.renderCanvas();
      };
      const tableSel = pop.querySelector('#ix-pill-table');
      if (tableSel) tableSel.onchange = async () => {
        if (!D) return;
        D.table_id = tableSel.value || null;
        if (!D.destinations || !D.destinations.includes('data')) D.destinations = ['data'].concat(D.destinations || []);
        D._fields = null;
        markDraftDirty(editor);
        await ensureDataLinkMeta(editor);
        editor.ixRefreshDataLinkPills();
        editor.ixPaintDataLinkPopover();
        syncDataTab(editor);
      };
      const targetSel = pop.querySelector('#ix-pill-target');
      if (targetSel) targetSel.onchange = () => {
        const widget = live();
        widget.props = widget.props || {};
        widget.props.targetPageId = targetSel.value;
        if (editor.saveCurrent) editor.saveCurrent({ silent: true });
        editor.ixRefreshDataLinkPills();
        editor.renderCanvas && editor.renderCanvas();
      };
      const soundSel = pop.querySelector('#ix-pill-sound');
      if (soundSel) soundSel.onchange = () => {
        const widget = live();
        widget.props = widget.props || {};
        widget.props.targetSoundWidgetId = soundSel.value;
        if (editor.saveCurrent) editor.saveCurrent({ silent: true });
        editor.ixRefreshDataLinkPills();
      };
      bindPillFooter(editor, pop, w, action === 'submit_page' ? 'data' : 'widget');
      return;
    }
    if (type === 'checkin-lookup' || type === 'field-lookup') {
      const body = isLegacyCheckinWidget(w)
        ? (editor._checkinLookupHtml ? editor._checkinLookupHtml(w) : '<p class="ix-map-muted">Check-in lookup settings are in the Data tab.</p>')
        : (editor._fieldLookupHtml ? editor._fieldLookupHtml(w) : '<p class="ix-map-muted">Field lookup settings are in the Data tab.</p>');
      pop.innerHTML = `<h3>${esc(typeLabel)}</h3>${unsaved}${saved}<div class="ix-data-checkin">${body}</div>${foot}`;
      if (isLegacyCheckinWidget(w) && editor._wireCheckinLookup) editor._wireCheckinLookup(w, pop);
      if (isFieldLookupWidget(w) && editor._wireFieldLookup) editor._wireFieldLookup(w, pop);
      bindPillFooter(editor, pop, w, 'data');
      return;
    }
    if (type === 'keyboard') {
      const mode = (w.props && w.props.mode) || 'full';
      pop.innerHTML = `
        <h3>${esc(typeLabel)}</h3>
        ${unsaved}${saved}
        <div class="ix-data-field"><label for="ix-pill-keys">Keys</label>
          <select id="ix-pill-keys">
            <option value="full" ${mode === 'full' ? 'selected' : ''}>Letters</option>
            <option value="number" ${mode === 'number' ? 'selected' : ''}>Number pad</option>
            <option value="full_keyboard" ${mode === 'full_keyboard' ? 'selected' : ''}>Letters and symbols</option>
          </select>
        </div>
        ${foot}`;
      const keysSel = pop.querySelector('#ix-pill-keys');
      if (keysSel) keysSel.onchange = () => {
        const widget = live();
        widget.props = widget.props || {};
        widget.props.mode = keysSel.value;
        if (editor.saveCurrent) editor.saveCurrent({ silent: true });
        editor.ixRefreshDataLinkPills();
        if (editor.renderCanvas) editor.renderCanvas();
      };
      bindPillFooter(editor, pop, w, 'widget');
      return;
    }
    const displayId = (w.props && w.props.display_table_id) || '';
    const displayOpts = `<option value="">Choose a table</option>` + (tables || []).filter((t) => !t.archived_at || t.id === displayId).map((t) => `<option value="${esc(t.id)}" ${t.id === displayId ? 'selected' : ''}>${esc(t.name)}</option>`).join('');
    pop.innerHTML = `
      <h3>${esc(typeLabel)}</h3>
      ${unsaved}${saved}
      <div class="ix-data-field"><label for="ix-pill-display-table">Data table</label><select id="ix-pill-display-table">${displayOpts}</select></div>
      ${foot}`;
    const displaySel = pop.querySelector('#ix-pill-display-table');
    if (displaySel) displaySel.onchange = () => {
      const widget = live();
      widget.props = widget.props || {};
      widget.props.display_table_id = displaySel.value;
      widget.props.display_columns = [];
      widget.props.display_editable_columns = [];
      widget.props.display_required_columns = [];
      widget.props.display_filter_key = '';
      widget.props.display_filter_op = 'equals';
      widget.props.display_filter_value = '';
      if (editor.saveCurrent) editor.saveCurrent({ silent: true });
      editor.ixRefreshDataLinkPills();
      if (editor.renderCanvas) editor.renderCanvas();
    };
    bindPillFooter(editor, pop, w, 'data');
  }

  Editor.ixPaintDataLinkPopover = function () {
    const state = this._ixDataPopover;
    const pop = document.querySelector('.ix-data-popover');
    const layout = this.currentLayout;
    if (!state || !pop || !layout) return;
    const w = (layout.widgets || []).find((item) => item.id === state.widgetId);
    if (!w) { this.ixCloseDataLinkPopover(); return; }
    const D = this._ixDraft && this._ixDraft.layoutId === layout.id ? this._ixDraft : null;
    const tables = this._ixDataTables || [];
    const fields = draftFields(D);
    const type = w.type || w.widget_type;
    const typeLabel = this.getWidgetLabel ? this.getWidgetLabel(type) : type;
    const tableId = (D && D.table_id) || '';
    const mapped = mapOf(w, 'data');
    const updating = !!(D && D.row_update && D.row_update.mode === 'update');
    const isMatch = !!(updating && D.row_update.match_widget_id === w.id);
    const fromTable = type === 'dropdown' && w.props && w.props.options_from === 'table';
    const filterMode = dropdownFilterMode(w.props || {});
    const filterOn = filterMode === 'hide_filled' || filterMode === 'only_filled' || filterMode === 'match_value';
    const matchValue = filterMode === 'match_value';
    const filledKey = (w.props && w.props.options_filled_key) || '';
    const filledField = fields.find((f) => (f.key || f.id) === filledKey);
    const boolMatch = !!(filledField && fieldType(filledField) === 'bool');
    const matchOp = filterOp(w.props && w.props.options_filter_op, { filled: false, contains: !boolMatch });
    const matchNeedsValue = matchValue && filterOpNeedsValue(matchOp);
    const matchVal = (w.props && w.props.options_filter_value) || '';
    const boolChoice = matchOp === 'empty' ? '__none__' : boolFilterChoice(matchVal);
    const tableOpts = `<option value="">Choose a table</option>` + tables.filter((t) => !t.archived_at || t.id === tableId).map((t) => `<option value="${esc(t.id)}" ${t.id === tableId ? 'selected' : ''}>${esc(t.name)}</option>`).join('');
    const usedHere = new Set(formWidgetsOf(layout).filter((other) => other.id !== w.id).map((other) => mapOf(other, 'data')).filter(Boolean));
    const colOpts = `<option value="">Not linked</option>` + fields.map((f) => {
      const id = f.id || f.key;
      return `<option value="${esc(id)}" ${id === mapped ? 'selected' : ''}>${esc(f.label || f.key || id)}${usedHere.has(id) ? ' (used by another widget)' : ''}</option>`;
    }).join('');
    const filledOpts = `<option value="">Choose a column</option>` + fields.map((f) => `<option value="${esc(f.key || f.id)}" ${(w.props && w.props.options_filled_key) === (f.key || f.id) ? 'selected' : ''}>${esc(f.label || f.key)}</option>`).join('');
    if (!pop._ixStopBound) {
      pop._ixStopBound = true;
      const stop = (e) => e.stopPropagation();
      pop.addEventListener('pointerdown', stop);
      pop.addEventListener('mousedown', stop);
      pop.addEventListener('click', stop);
    }
    if (type === 'button' || type === 'checkin-lookup' || type === 'field-lookup' || type === 'keyboard' || type === 'data-table-display') {
      paintActionPopover(this, pop, w, D, tables, tableId, type, typeLabel, state);
      return;
    }
    pop.innerHTML = `
      <h3>${esc(typeLabel)}</h3>
      ${D && D.dirty ? '<p class="ix-data-unsaved">Unsaved data settings — click Save to keep them.</p>' : ''}
      ${state.savedNote ? `<p class="ix-data-saved">${esc(state.savedNote)}</p>` : ''}
      ${!tableId ? `<div class="ix-data-field"><label for="ix-pill-table">Table</label><select id="ix-pill-table">${tableOpts}</select></div>
        <p class="ix-data-field"><button type="button" class="ix-data-setup" data-pill-setup>Set up in Data tab…</button></p>` : ''}
      <div class="ix-data-field"><label for="ix-pill-column">Saves to column</label><select id="ix-pill-column" ${tableId ? '' : 'disabled'}>${tableId ? colOpts : '<option value="">Connect a table first</option>'}</select></div>
      ${updating ? `<div class="ix-data-field"><label>Role</label><div class="ix-data-role" role="group" aria-label="Widget role">
          <button type="button" data-pill-role="save" class="${isMatch ? '' : 'is-on'}">Save to column</button>
          <button type="button" data-pill-role="match" class="${isMatch ? 'is-on' : ''}">Match row with this field</button>
        </div></div>` : ''}
      ${type === 'dropdown' ? `<label class="ix-data-check"><input type="checkbox" data-pill-from-table ${fromTable ? 'checked' : ''}> Pull choices from table</label>
        ${fromTable ? `<div class="ix-data-field"><label for="ix-pill-filter">Row filter</label><select id="ix-pill-filter"><option value="match_value" ${filterMode === 'match_value' ? 'selected' : ''}>Match a specific value</option><option value="all" ${filterMode === 'all' ? 'selected' : ''}>Show all choices</option><option value="hide_filled" ${filterMode === 'hide_filled' ? 'selected' : ''}>Hide rows that are filled or checked (Yes)</option><option value="only_filled" ${filterMode === 'only_filled' ? 'selected' : ''}>Only show rows that are filled or checked (Yes)</option></select></div>
          ${filterOn ? `<div class="ix-data-field"><label for="ix-pill-filled">Column to check</label><select id="ix-pill-filled">${filledOpts}</select><small class="tpl-field-help" style="display:block;color:#888;">${esc(dropdownFilterHelp(fields, filledKey, filterMode))}</small></div>` : ''}
          ${matchValue ? `<div class="ix-data-field"><label for="ix-pill-filter-op">Match</label><select id="ix-pill-filter-op"><option value="equals" ${matchOp === 'equals' ? 'selected' : ''}>Equals</option>${boolMatch ? '' : `<option value="contains" ${matchOp === 'contains' ? 'selected' : ''}>Contains</option>`}<option value="empty" ${matchOp === 'empty' ? 'selected' : ''}>None (empty / not set)</option></select></div>
          ${matchNeedsValue ? `<div class="ix-data-field"><label for="ix-pill-filter-value">Value</label>${boolMatch ? `<select id="ix-pill-filter-value"><option value="" ${!boolChoice ? 'selected' : ''}>Choose a value</option><option value="__none__" ${boolChoice === '__none__' ? 'selected' : ''}>None (empty / not set)</option><option value="No" ${boolChoice === 'No' ? 'selected' : ''}>False (No)</option><option value="Yes" ${boolChoice === 'Yes' ? 'selected' : ''}>True (Yes)</option></select>` : `<input id="ix-pill-filter-value" class="text-input" maxlength="200" value="${esc(matchVal)}">`}</div>` : ''}
          <label class="ix-data-check"><input type="checkbox" id="ix-pill-filter-invert" ${w.props && w.props.options_filter_invert ? 'checked' : ''}> Invert (hide matching rows instead)</label>` : ''}` : ''}` : ''}
      <div class="ix-data-popover-foot">
        <button type="button" class="ix-data-more" data-pill-more>More data settings…</button>
        <button type="button" class="btn btn-primary btn-sm" data-pill-save>Save</button>
      </div>`;
    const tableSel = pop.querySelector('#ix-pill-table');
    if (tableSel) tableSel.onchange = async () => {
      if (!D) return;
      const prevTable = D.table_id || '';
      const prevMatch = (D.row_update && D.row_update.match_key) || '';
      D.table_id = tableSel.value || null;
      if (!D.destinations || !D.destinations.includes('data')) D.destinations = ['data'].concat(D.destinations || []);
      D._fields = null;
      markDraftDirty(this);
      await ensureDataLinkMeta(this);
      autoWireDropdowns(layout, D, { tableChanged: true, prevTableId: prevTable, prevMatchKey: prevMatch });
      this.ixRefreshDataLinkPills();
      this.ixPaintDataLinkPopover();
      syncDataTab(this);
    };
    const colSel = pop.querySelector('#ix-pill-column');
    if (colSel) colSel.onchange = () => {
      const live = (this.currentLayout.widgets || []).find((item) => item.id === w.id) || w;
      const oldField = fields.find((field) => (field.id || field.key) === mapOf(live, 'data'));
      setMap(live, 'data', colSel.value, (D && D.destinations) || ['data']);
      if (D && D.row_update && D.row_update.match_widget_id === live.id && (!D.row_update.match_key || (oldField && D.row_update.match_key === oldField.key))) {
        const newField = fields.find((field) => (field.id || field.key) === colSel.value);
        const prevMatch = D.row_update.match_key || '';
        D.row_update.match_key = newField ? newField.key : '';
        autoWireDropdowns(this.currentLayout, D, { matchKeyChanged: true, prevMatchKey: prevMatch });
        markDraftDirty(this);
      }
      if (this.saveCurrent) this.saveCurrent({ silent: true });
      this.ixRefreshDataLinkPills();
      this.ixPaintDataLinkPopover();
      syncDataTab(this);
    };
    pop.querySelectorAll('[data-pill-role]').forEach((btn) => {
      btn.onclick = () => {
        if (!D) return;
        D.row_update = D.row_update || {};
        if (btn.dataset.pillRole === 'match') {
          const prevMatch = D.row_update.match_key || '';
          setMatchWidget(D, w.id);
          if (!D.row_update.match_key) {
            const id = mapOf(w, 'data');
            const field = fields.find((item) => (item.id || item.key) === id);
            D.row_update.match_key = field ? field.key : '';
            autoWireDropdowns(this.currentLayout, D, { matchKeyChanged: true, prevMatchKey: prevMatch });
          }
        } else if (D.row_update.match_widget_id === w.id) {
          setMatchWidget(D, '');
        }
        markDraftDirty(this);
        this.ixRefreshDataLinkPills();
        this.ixPaintDataLinkPopover();
        syncDataTab(this);
      };
    });
    const fromTableBox = pop.querySelector('[data-pill-from-table]');
    if (fromTableBox) fromTableBox.onchange = async () => {
      const live = (this.currentLayout.widgets || []).find((item) => item.id === w.id) || w;
      live.props = live.props || {};
      live.props.options_from = fromTableBox.checked ? 'table' : 'typed';
      if (fromTableBox.checked) {
        if (!live.props.options_filter_mode && !live.props.options_hide_filled) {
          live.props.options_filter_mode = 'match_value';
          if (!live.props.options_filter_op) live.props.options_filter_op = 'equals';
        }
        await ensureDataLinkMeta(this);
        autoFillDropdown(live, this._ixDraft);
      }
      this.ixRefreshDataLinkPills();
      this.ixPaintDataLinkPopover();
      syncDataTab(this);
    };
    const filterSel = pop.querySelector('#ix-pill-filter');
    if (filterSel) filterSel.onchange = () => {
      const live = (this.currentLayout.widgets || []).find((item) => item.id === w.id) || w;
      live.props = live.props || {};
      const mode = filterSel.value === 'hide_filled' || filterSel.value === 'only_filled' || filterSel.value === 'all' ? filterSel.value : 'match_value';
      setDropdownFilterMode(live.props, mode);
      if (mode === 'all') live.props.options_filled_key = live.props.options_filled_key || '';
      if (mode === 'match_value' && !live.props.options_filter_op) live.props.options_filter_op = 'equals';
      if (this.saveCurrent) this.saveCurrent({ silent: true });
      this.ixPaintDataLinkPopover();
      syncDataTab(this);
    };
    const filledSel = pop.querySelector('#ix-pill-filled');
    if (filledSel) filledSel.onchange = () => {
      const live = (this.currentLayout.widgets || []).find((item) => item.id === w.id) || w;
      live.props = live.props || {};
      live.props.options_filled_key = filledSel.value;
      if (dropdownFilterMode(live.props) === 'match_value') {
        const field = fields.find((item) => (item.key || item.id) === filledSel.value);
        if (field && fieldType(field) === 'bool') {
          live.props.options_filter_op = filterOp(live.props.options_filter_op, { filled: false, contains: false });
          if (live.props.options_filter_op === 'equals') live.props.options_filter_value = boolFilterChoice(live.props.options_filter_value);
          else live.props.options_filter_value = '';
        }
      }
      if (this._ixDraft && this._ixDraft._suggested) this._ixDraft._suggested.options_filled_key = false;
      if (this.saveCurrent) this.saveCurrent({ silent: true });
      this.ixPaintDataLinkPopover();
      syncDataTab(this);
    };
    const filterOpSel = pop.querySelector('#ix-pill-filter-op');
    if (filterOpSel) filterOpSel.onchange = () => {
      const live = (this.currentLayout.widgets || []).find((item) => item.id === w.id) || w;
      live.props = live.props || {};
      live.props.options_filter_op = filterOp(filterOpSel.value, { filled: false, contains: true });
      if (!filterOpNeedsValue(live.props.options_filter_op)) live.props.options_filter_value = '';
      if (this.saveCurrent) this.saveCurrent({ silent: true });
      this.ixPaintDataLinkPopover();
      syncDataTab(this);
    };
    const filterVal = pop.querySelector('#ix-pill-filter-value');
    if (filterVal) filterVal.onchange = () => {
      const live = (this.currentLayout.widgets || []).find((item) => item.id === w.id) || w;
      live.props = live.props || {};
      const raw = String(filterVal.value || '').trim();
      if (raw === '__none__') {
        live.props.options_filter_op = 'empty';
        live.props.options_filter_value = '';
      } else {
        if (live.props.options_filter_op === 'empty') live.props.options_filter_op = 'equals';
        live.props.options_filter_value = raw;
      }
      if (this.saveCurrent) this.saveCurrent({ silent: true });
      this.ixPaintDataLinkPopover();
      syncDataTab(this);
    };
    const filterInvert = pop.querySelector('#ix-pill-filter-invert');
    if (filterInvert) filterInvert.onchange = () => {
      const live = (this.currentLayout.widgets || []).find((item) => item.id === w.id) || w;
      live.props = live.props || {};
      live.props.options_filter_invert = !!filterInvert.checked;
      if (this.saveCurrent) this.saveCurrent({ silent: true });
      syncDataTab(this);
    };
    const setup = pop.querySelector('[data-pill-setup]');
    const more = pop.querySelector('[data-pill-more]');
    const openData = () => {
      this.selectedWidget = w;
      this.selectedWidgetId = w.id;
      this.selectedWidgetIds = [w.id];
      if (this._syncSelectionClasses) this._syncSelectionClasses();
      this.ixFocusWidgetId = w.id;
      this.paneMode = 'data';
      try { localStorage.setItem('signage.editorPaneMode', 'data'); } catch (_) {}
      this.ixCloseDataLinkPopover();
      if (this.renderProps) this.renderProps();
    };
    if (setup) setup.onclick = openData;
    if (more) more.onclick = openData;
    const saveBtn = pop.querySelector('[data-pill-save]');
    if (saveBtn) saveBtn.onclick = async () => {
      saveBtn.disabled = true;
      try {
        if (this.saveCurrent) await this.saveCurrent({ silent: true });
        const draft = this._ixDraft;
        if (draft && draft.dirty && this.currentLayout) {
          IX.cache[this.currentLayout.id] = await api('PUT', `/api/layouts/${encodeURIComponent(this.currentLayout.id)}/data-binding`, bindingPayload(draft));
          draft.dirty = false;
        }
        if (this._ixDataPopover) this._ixDataPopover.savedNote = 'Saved';
        if (this.el && this.el.publishStatus) this.el.publishStatus.textContent = 'Data settings saved · publish to apply';
        this.ixPaintDataLinkPopover();
        syncDataTab(this);
      } catch (e) {
        if (this._ixDataPopover) this._ixDataPopover.savedNote = '';
        window.alert(`Could not save: ${e.message}`);
        saveBtn.disabled = false;
      }
    };
    this.ixPositionDataLinkPopover();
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
