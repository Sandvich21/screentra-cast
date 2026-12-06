/*
 * Screentra Cast layout model (0.1.13): one representation for layout widgets, shared by the editor and tests.
 * Mirrors src/layout_normalize.rs:
 *   - geometry x/y/w/h is percent of the canvas (0-100); a widget whose four values all lie in 0..1 is legacy
 *     fractions and is scaled by 100;
 *   - text widgets keep their text in props.content (props.text is read and moved);
 *   - clocks use one of HH:mm, HH:mm:ss, hh:mm A, hh:mm:ss A (12h/24h + show_seconds are translated).
 */
(function (root) {
  'use strict';
  const CLOCK_FORMATS = ['HH:mm', 'HH:mm:ss', 'hh:mm A', 'hh:mm:ss A'];
  const isFraction = v => Number.isFinite(v) && v >= 0 && v <= 1;
  const truthy = v => v === true || v === 1 || (typeof v === 'string' && ['true', '1', 'yes', 'on'].includes(v.trim().toLowerCase()));

  function clockFormat(format, showSeconds) {
    const raw = String(format == null ? '' : format).trim();
    if (CLOCK_FORMATS.includes(raw)) return raw;
    const lower = raw.toLowerCase();
    const twelve = ['12h', '12', '12-hour', 'h:mm a', 'h:mm:ss a'].includes(lower) || (raw.includes('A') && raw.includes('h'));
    const seconds = truthy(showSeconds) || raw.includes('ss');
    return twelve ? (seconds ? 'hh:mm:ss A' : 'hh:mm A') : (seconds ? 'HH:mm:ss' : 'HH:mm');
  }

  function usesFractions(w) {
    const x = Number(w.x), y = Number(w.y), ww = Number(w.w), h = Number(w.h);
    return isFraction(x) && isFraction(y) && isFraction(ww) && isFraction(h) && (ww > 0 || h > 0);
  }

  /** Normalize one widget in place; returns true when something changed. */
  function normalizeWidget(w) {
    if (!w || typeof w !== 'object') return false;
    let changed = false;
    if (usesFractions(w)) {
      for (const k of ['x', 'y', 'w', 'h']) w[k] = Math.round(Number(w[k]) * 100 * 10000) / 10000;
      changed = true;
    }
    const type = String(w.type || w.widget_type || '').toLowerCase();
    const p = w.props && typeof w.props === 'object' ? w.props : null;
    if (!p) return changed;
    if (type === 'text' && Object.prototype.hasOwnProperty.call(p, 'text')) {
      if (p.content == null) p.content = p.text;
      delete p.text;
      changed = true;
    }
    if (type === 'clock') {
      const canonical = clockFormat(p.format, p.show_seconds);
      if (p.format !== canonical) { p.format = canonical; changed = true; }
      if (Object.prototype.hasOwnProperty.call(p, 'show_seconds')) { delete p.show_seconds; changed = true; }
    }
    return changed;
  }

  function normalizeLayout(layout) {
    let changed = false;
    for (const w of (layout && Array.isArray(layout.widgets) ? layout.widgets : [])) changed = normalizeWidget(w) || changed;
    return changed;
  }

  /** Text of a text widget, whichever key it was stored under. */
  function textOf(props) {
    const p = props || {};
    return p.content != null ? String(p.content) : (p.text != null ? String(p.text) : '');
  }

  /** Format a Date with a canonical (or legacy) clock format. */
  function formatClock(format, showSeconds, date) {
    const now = date || new Date();
    const pad = v => String(v).padStart(2, '0');
    const h24 = now.getHours();
    const map = { HH: pad(h24), hh: pad(h24 % 12 || 12), mm: pad(now.getMinutes()), ss: pad(now.getSeconds()), A: h24 >= 12 ? 'PM' : 'AM' };
    return clockFormat(format, showSeconds).replace(/HH|hh|mm|ss|A/g, t => map[t]);
  }

  const api = { CLOCK_FORMATS, clockFormat, usesFractions, normalizeWidget, normalizeLayout, textOf, formatClock };
  if (typeof module === 'object' && module.exports) module.exports = api;
  root.LayoutModel = api;
})(typeof window !== 'undefined' ? window : globalThis);
