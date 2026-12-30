/* Shared Show on Trigger evaluation for the player, preview, and tests.
 * Time rules use the player's clock converted into the server timezone.
 * Data rules use a snapshot of referenced table fields. Missing data keeps
 * the last known state and defaults to shown. */
(function (root) {
  'use strict';

  function cfgOf(props) {
    var cfg = props && props.show_on_trigger;
    return cfg && typeof cfg === 'object' ? cfg : null;
  }

  function pad(n) { return (n < 10 ? '0' : '') + n; }

  function zonedNow(timeZone, nowMs) {
    var date = new Date(nowMs == null ? Date.now() : nowMs);
    if (!timeZone) {
      return {
        y: date.getFullYear(), m: date.getMonth() + 1, d: date.getDate(),
        hh: date.getHours(), mm: date.getMinutes(), ss: date.getSeconds(),
        weekday: date.getDay(),
        stamp: date.getFullYear() + '-' + pad(date.getMonth() + 1) + '-' + pad(date.getDate()) + 'T' + pad(date.getHours()) + ':' + pad(date.getMinutes()) + ':' + pad(date.getSeconds())
      };
    }
    try {
      var fmt = new Intl.DateTimeFormat('en-US', {
        timeZone: timeZone, hour12: false, weekday: 'short',
        year: 'numeric', month: '2-digit', day: '2-digit',
        hour: '2-digit', minute: '2-digit', second: '2-digit'
      });
      var parts = {};
      fmt.formatToParts(date).forEach(function (part) { parts[part.type] = part.value; });
      var weekdayMap = { Sun: 0, Mon: 1, Tue: 2, Wed: 3, Thu: 4, Fri: 5, Sat: 6 };
      var hour = Number(parts.hour === '24' ? '0' : parts.hour);
      return {
        y: Number(parts.year), m: Number(parts.month), d: Number(parts.day),
        hh: hour, mm: Number(parts.minute), ss: Number(parts.second),
        weekday: weekdayMap[parts.weekday] == null ? date.getDay() : weekdayMap[parts.weekday],
        stamp: parts.year + '-' + parts.month + '-' + parts.day + 'T' + pad(hour) + ':' + parts.minute + ':' + parts.second
      };
    } catch (_) {
      return zonedNow('', nowMs);
    }
  }

  function hhmm(z) { return pad(z.hh) + ':' + pad(z.mm); }

  function dayOk(days, day) {
    return !days || !days.length || days.indexOf(day) >= 0;
  }

  function dailyActive(time, z) {
    var start = String(time.start_time || '');
    var end = String(time.end_time || '');
    if (!/^\d{2}:\d{2}$/.test(start) || !/^\d{2}:\d{2}$/.test(end) || start === end) return false;
    var now = hhmm(z);
    var prev = (z.weekday + 6) % 7;
    if (start <= end) return dayOk(time.days, z.weekday) && now >= start && now <= end;
    return (dayOk(time.days, z.weekday) && now >= start) || (dayOk(time.days, prev) && now <= end);
  }

  function parseStamp(raw) {
    if (!raw) return null;
    var ms = Date.parse(raw);
    if (Number.isFinite(ms)) return ms;
    ms = Date.parse(String(raw).replace(' ', 'T'));
    return Number.isFinite(ms) ? ms : null;
  }

  function durationActive(time, nowMs) {
    var start = parseStamp(time.duration_started_at || time.duration_start);
    if (start == null) return false;
    var minutes = (Number(time.duration_hours) || 0) * 60 + (Number(time.duration_minutes) || 0);
    if (minutes <= 0) return false;
    return nowMs >= start && nowMs < start + minutes * 60000;
  }

  function timeAllows(time, z, nowMs) {
    if (!time || !time.enabled) return true;
    var active = time.mode === 'duration' ? durationActive(time, nowMs) : dailyActive(time, z);
    return time.action === 'hide' ? !active : active;
  }

  function textOf(value) {
    if (value == null) return '';
    if (typeof value === 'string') return value;
    if (typeof value === 'number' || typeof value === 'boolean') return String(value);
    return '';
  }

  function isEmpty(value) {
    if (value == null) return true;
    if (typeof value === 'string') return value.trim() === '';
    if (Array.isArray(value)) return value.length === 0;
    return false;
  }

  function asNumber(value) {
    if (typeof value === 'number' && Number.isFinite(value)) return value;
    if (typeof value === 'boolean') return value ? 1 : 0;
    if (typeof value === 'string' && value.trim() !== '' && Number.isFinite(Number(value))) return Number(value);
    return null;
  }

  function isTrue(value) {
    if (value === true) return true;
    if (value === 1) return true;
    return /^(true|yes|1|on)$/i.test(String(value == null ? '' : value).trim());
  }

  function isFalse(value) {
    if (value === false) return true;
    if (value === 0) return true;
    return /^(false|no|0|off)$/i.test(String(value == null ? '' : value).trim());
  }

  function lookup(field, snapshot) {
    if (!field || !snapshot || !snapshot.tables) return { unknown: true };
    var table = snapshot.tables[field.table_id];
    if (!table || table.missing) return { unknown: true };
    var columns = table.columns || [];
    if (columns.indexOf(field.column) < 0) return { unknown: true };
    var rows = table.rows || [];
    var rowSel = field.row || { mode: 'latest' };
    var row = null;
    if (!rowSel.mode || rowSel.mode === 'latest') row = rows[0];
    else if (rowSel.mode === 'id') row = rows.filter(function (item) { return item.id === rowSel.id; })[0];
    else if (rowSel.mode === 'match') {
      if (columns.indexOf(rowSel.key_column) < 0) return { unknown: true };
      row = rows.filter(function (item) { return textOf((item.values || {})[rowSel.key_column]) === String(rowSel.key_value || ''); })[0];
    }
    if (!row) return { unknown: true };
    return { value: (row.values || {})[field.column] };
  }

  function resolve(operand, snapshot) {
    if (!operand || typeof operand !== 'object') return { unknown: true };
    if (operand.kind === 'const' || (!operand.kind && operand.value !== undefined)) return { value: operand.value };
    if (operand.kind === 'field' || operand.table_id) return lookup(operand, snapshot);
    if (operand.kind === 'calc') {
      var args = operand.args || [];
      var numbers = [];
      var nonempty = 0;
      for (var i = 0; i < args.length; i++) {
        var got = lookup(args[i], snapshot);
        if (got.unknown) return got;
        if (!isEmpty(got.value)) nonempty += 1;
        if (operand.op !== 'count') {
          var n = asNumber(got.value);
          if (n == null) return { unknown: true };
          numbers.push(n);
        }
      }
      if (operand.op === 'sum') return { value: numbers.reduce(function (a, b) { return a + b; }, 0) };
      if (operand.op === 'count') return { value: nonempty };
      if (operand.op === 'diff') {
        if (!numbers.length) return { unknown: true };
        return { value: numbers.slice(1).reduce(function (a, b) { return a - b; }, numbers[0]) };
      }
      return { unknown: true };
    }
    return { unknown: true };
  }

  function compare(left, op, right, snapshot) {
    var a = resolve(left, snapshot);
    if (a.unknown) return 'unknown';
    if (op === 'empty') return isEmpty(a.value) ? 'allow' : 'deny';
    if (op === 'not_empty') return !isEmpty(a.value) ? 'allow' : 'deny';
    if (op === 'true') return isTrue(a.value) ? 'allow' : 'deny';
    if (op === 'false') return isFalse(a.value) ? 'allow' : 'deny';
    var b = resolve(right, snapshot);
    if (b.unknown) return 'unknown';
    if (op === 'eq' || op === 'neq') {
      var na = asNumber(a.value), nb = asNumber(b.value);
      var eq = (na != null && nb != null) ? na === nb : textOf(a.value) === textOf(b.value);
      return (op === 'eq' ? eq : !eq) ? 'allow' : 'deny';
    }
    if (op === 'contains') return textOf(a.value).toLowerCase().indexOf(textOf(b.value).toLowerCase()) >= 0 ? 'allow' : 'deny';
    var xa = asNumber(a.value), xb = asNumber(b.value);
    if (xa == null || xb == null) return 'unknown';
    if (op === 'gt') return xa > xb ? 'allow' : 'deny';
    if (op === 'gte') return xa >= xb ? 'allow' : 'deny';
    if (op === 'lt') return xa < xb ? 'allow' : 'deny';
    if (op === 'lte') return xa <= xb ? 'allow' : 'deny';
    return 'unknown';
  }

  function evalNode(node, snapshot) {
    if (!node || typeof node !== 'object') return 'unknown';
    if (node.type === 'group' || node.rules) {
      var rules = node.rules || [];
      if (!rules.length) return 'allow';
      var unknown = false;
      if ((node.op || 'and') === 'or') {
        for (var i = 0; i < rules.length; i++) {
          var one = evalNode(rules[i], snapshot);
          if (one === 'allow') return 'allow';
          if (one === 'unknown') unknown = true;
        }
        return unknown ? 'unknown' : 'deny';
      }
      for (var j = 0; j < rules.length; j++) {
        var item = evalNode(rules[j], snapshot);
        if (item === 'deny') return 'deny';
        if (item === 'unknown') unknown = true;
      }
      return unknown ? 'unknown' : 'allow';
    }
    return compare(node.left, node.op || 'eq', node.right, snapshot);
  }

  function dataAllows(data, snapshot) {
    if (!data || !data.enabled) return 'allow';
    if (!snapshot) return 'unknown';
    var matched = evalNode(data.root || { type: 'group', op: 'and', rules: [] }, snapshot);
    if (matched === 'unknown') return 'unknown';
    if (data.action === 'hide') return matched === 'allow' ? 'deny' : 'allow';
    return matched;
  }

  function combine(a, b) {
    if (a === 'deny' || b === 'deny') return 'deny';
    if (a === 'unknown' || b === 'unknown') return 'unknown';
    return 'allow';
  }

  function evaluate(props, options) {
    options = options || {};
    var cfg = cfgOf(props);
    if (!cfg || !cfg.enabled) return true;
    var nowMs = options.nowMs == null ? Date.now() : options.nowMs;
    var z = zonedNow(options.timezone || '', nowMs);
    var time = cfg.time && cfg.time.enabled ? (timeAllows(cfg.time, z, nowMs) ? 'allow' : 'deny') : 'allow';
    var data = cfg.data && cfg.data.enabled ? dataAllows(cfg.data, options.snapshot) : 'allow';
    var result = combine(time, data);
    if (result === 'unknown') return options.lastKnown == null ? true : !!options.lastKnown;
    return result === 'allow';
  }

  function lastKey(layoutId, widgetId) {
    return 'screentra.showOnTrigger.' + layoutId + '.' + widgetId;
  }

  function readLast(layoutId, widgetId) {
    try {
      var raw = localStorage.getItem(lastKey(layoutId, widgetId));
      if (raw === '1') return true;
      if (raw === '0') return false;
    } catch (_) {}
    return null;
  }

  function writeLast(layoutId, widgetId, shown) {
    try { localStorage.setItem(lastKey(layoutId, widgetId), shown ? '1' : '0'); } catch (_) {}
  }

  function applyToRoot(rootEl, layout, snapshot, timezone) {
    if (!rootEl || !layout) return;
    var widgets = layout.widgets || [];
    widgets.forEach(function (widget) {
      var node = rootEl.querySelector('[data-ripley-widget-id="' + String(widget.id || '').replace(/"/g, '') + '"]');
      if (!node) return;
      var last = readLast(layout.id, widget.id);
      var shown = evaluate(widget.props || {}, { snapshot: snapshot, timezone: timezone || layout.timezone || '', lastKnown: last });
      writeLast(layout.id, widget.id, shown);
      if (shown) {
        if (node.dataset.showOnTriggerHidden === '1') {
          node.style.display = node.dataset.showOnTriggerDisplay || '';
          node.dataset.showOnTriggerHidden = '0';
        }
      } else {
        if (node.dataset.showOnTriggerHidden !== '1') node.dataset.showOnTriggerDisplay = node.style.display || '';
        node.style.display = 'none';
        node.dataset.showOnTriggerHidden = '1';
      }
    });
  }

  function layoutHasDataTrigger(layout) {
    return ((layout && layout.widgets) || []).some(function (widget) {
      var cfg = cfgOf(widget.props);
      return cfg && cfg.enabled && cfg.data && cfg.data.enabled;
    });
  }

  function layoutHasTrigger(layout) {
    return ((layout && layout.widgets) || []).some(function (widget) {
      var cfg = cfgOf(widget.props);
      return cfg && cfg.enabled;
    });
  }

  root.ShowOnTrigger = {
    evaluate: evaluate,
    applyToRoot: applyToRoot,
    layoutHasDataTrigger: layoutHasDataTrigger,
    layoutHasTrigger: layoutHasTrigger,
    zonedNow: zonedNow,
    dailyActive: dailyActive,
    durationActive: durationActive
  };
})(typeof window !== 'undefined' ? window : globalThis);
