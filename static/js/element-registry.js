/* Shared template element registry.
 * One catalog for layout widgets, widget-template elements, layout-page
 * templates, labels, and hall-pass badges. Palettes filter by capabilities
 * instead of hardcoded type lists. */
(function (root) {
  'use strict';

  const CAP = {
    printable: 'printable',
    labelSafe: 'labelSafe',
    dataBind: 'dataBind',
    layout: 'layout',
    page: 'page',
    widgetTemplate: 'widgetTemplate',
    hallPass: 'hallPass',
    live: 'live',
    interactive: 'interactive',
    labelOnly: 'labelOnly',
  };

  function caps(list) {
    const out = {};
    list.forEach((k) => { out[k] = true; });
    return out;
  }

  const ELEMENTS = [
    { id: 'text', label: 'Text', icon: '📝', widgetType: 'text', capabilities: caps(['printable', 'labelSafe', 'dataBind', 'layout', 'page', 'widgetTemplate', 'hallPass']),
      defaults: { text: 'Text', content: 'Text', font_size: 18, align: 'left', source: 'static' } },
    { id: 'image', label: 'Image', icon: '🖼️', widgetType: 'image', capabilities: caps(['printable', 'labelSafe', 'layout', 'page', 'widgetTemplate', 'hallPass']),
      defaults: { url: '', src: '', fit: 'contain' } },
    { id: 'rectangle', label: 'Shape', icon: '⬛', widgetType: 'rectangle', capabilities: caps(['printable', 'labelSafe', 'layout', 'page', 'widgetTemplate', 'hallPass']),
      defaults: { fill: false, color: '#000000', shape_mode: 'rectangle', shape: 'rectangle' } },
    { id: 'code', label: '2D/3D code', icon: '▦', widgetType: 'code', capabilities: caps(['printable', 'labelSafe', 'dataBind', 'layout', 'page', 'widgetTemplate', 'hallPass']),
      defaults: { text: 'SCREENTRA', source: 'static', symbology: 'qr', color: '#000000', background: '#ffffff', ecc: 'M', quiet_zone: true, quiet_zone_size: 4 } },
    { id: 'datetime', label: 'Date/time', icon: '📅', widgetType: 'datetime', capabilities: caps(['printable', 'labelSafe', 'dataBind', 'layout', 'page']),
      defaults: { format: 'short_datetime', font_size: 16, source: 'static' } },
    { id: 'clock', label: 'Clock', icon: '🕐', widgetType: 'clock', capabilities: caps(['layout', 'page', 'live']),
      defaults: { format: 'HH:mm', font_size: 36 } },
    { id: 'video', label: 'Video', icon: '🎬', widgetType: 'video', capabilities: caps(['layout', 'live']), defaults: { url: '' } },
    { id: 'camera', label: 'Camera', icon: '📷', widgetType: 'camera', capabilities: caps(['layout', 'live']), defaults: { source_type: 'usb' } },
    { id: 'countdown', label: 'Countdown', icon: '⏱️', widgetType: 'countdown', capabilities: caps(['layout', 'live']), defaults: {} },
    { id: 'sound', label: 'Sound', icon: '🔊', widgetType: 'sound', capabilities: caps(['layout', 'live']), defaults: {} },
    { id: 'embed', label: 'Embed', icon: '🔗', widgetType: 'webpage', capabilities: caps(['layout', 'live']), defaults: { url: '' } },
    { id: 'calendar', label: 'Calendar', icon: '📆', widgetType: 'calendar', capabilities: caps(['layout', 'live']), defaults: {} },
    { id: 'weather', label: 'Weather', icon: '🌤️', widgetType: 'weather', capabilities: caps(['layout', 'live']), defaults: {} },
    { id: 'traffic', label: 'Traffic', icon: '🚦', widgetType: 'traffic', capabilities: caps(['layout', 'live']), defaults: {} },
    { id: 'variable_text', label: 'Variable Text', icon: '🔠', widgetType: 'variable_text', capabilities: caps(['widgetTemplate']),
      defaults: { variable_source: 'date', variable_key: 'full_date' } },
    { id: 'variable_icon', label: 'Variable Icon', icon: '🌤️', widgetType: 'variable_icon', capabilities: caps(['widgetTemplate']),
      defaults: { variable_source: 'weather', variable_key: 'weather_icon' } },
    { id: 'textbox', label: 'Text Box', icon: '⌨️', widgetType: 'textbox', capabilities: caps(['page', 'interactive']), defaults: { label: 'Text Input' } },
    { id: 'button', label: 'Button', icon: '🔘', widgetType: 'button', capabilities: caps(['page', 'interactive']), defaults: { label: 'Go' } },
    { id: 'dropdown', label: 'Drop-down', icon: '▾', widgetType: 'dropdown', capabilities: caps(['page', 'interactive']), defaults: { label: 'Choose' } },
    { id: 'data-table-display', label: 'Data table', icon: '▦', widgetType: 'data-table-display', capabilities: caps(['layout']), defaults: { display_only: true } },
    { id: 'field-lookup', label: 'Field lookup', icon: '🔎', widgetType: 'field-lookup', capabilities: caps(['layout', 'interactive']), defaults: {} },
  ];

  const ALIASES = {
    border: 'rectangle', box: 'rectangle', frame: 'rectangle', rect: 'rectangle',
    line: 'rectangle', divider: 'rectangle', rule: 'rectangle', separator: 'rectangle',
    header: 'text', title: 'text', spec: 'text', spec_line: 'text', character: 'text',
    character_line: 'text', field: 'text', label_text: 'text',
    qrcode: 'code', qr_code: 'code', qr: 'code',
    barcode: 'code', code128: 'code', 'code-128': 'code',
    date: 'datetime',
    news: 'embed',
  };

  const MODE_REQUIRE = {
    label: (el) => el.capabilities.labelSafe && el.capabilities.printable && !el.capabilities.live && !el.capabilities.interactive,
    hall_pass: (el) => el.capabilities.hallPass && el.capabilities.printable,
    page: (el) => el.capabilities.page && !el.capabilities.labelOnly,
    layout: (el) => el.capabilities.layout && !el.capabilities.labelOnly,
    widget: (el) => el.capabilities.widgetTemplate,
    widgetTemplate: (el) => el.capabilities.widgetTemplate,
  };

  function canonical(type) {
    const raw = String(type || 'text');
    return ALIASES[raw] || raw;
  }

  function get(type) {
    const id = canonical(type);
    return ELEMENTS.find((el) => el.id === id || el.widgetType === id) || null;
  }

  function forMode(mode) {
    const pred = MODE_REQUIRE[mode] || MODE_REQUIRE.layout;
    return ELEMENTS.filter(pred);
  }

  function paletteHtml(mode, btnClass) {
    const cls = btnClass || 'btn btn-secondary btn-sm';
    return forMode(mode).map((el) => `<button type="button" class="${cls}" data-add="${el.widgetType}">${el.label}</button>`).join('');
  }

  // Label-mode text defaults. Printer dots; +3 over the previous registry
  // sizes (text 18, date/time 16). Missing weight draws DejaVu Sans Bold.
  const LABEL_TEXT_DEFAULTS = {
    text: { font_size: 21, bold: true },
    datetime: { font_size: 19, bold: true },
    qr: { font_size: 21, bold: true },
    barcode: { font_size: 21, bold: true },
    code: { font_size: 21, bold: true },
  };

  function labelFontSize(type) {
    const id = canonical(type);
    if (id === 'datetime') return LABEL_TEXT_DEFAULTS.datetime.font_size;
    return LABEL_TEXT_DEFAULTS.text.font_size;
  }

  function labelBold(props) {
    const p = props || {};
    if (p.bold === true) return true;
    if (p.bold === false) return false;
    if (p.font_weight === 'bold') return true;
    if (p.font_weight === 'normal' || p.font_weight === 'regular') return false;
    if (p.fontWeight != null && p.fontWeight !== '') return Number(p.fontWeight) >= 600;
    return true;
  }

  function defaultProps(type, mode) {
    const el = get(type);
    const props = Object.assign({}, (el && el.defaults) || {});
    if (isLineType(type)) {
      props.shape_mode = 'line';
      props.shape = 'line';
      props.line_orientation = 'horizontal';
      props.line_thickness = 3;
      props.color = '#000000';
    }
    if (mode === 'label') {
      const extra = LABEL_TEXT_DEFAULTS[canonical(type)];
      if (extra) Object.assign(props, extra);
    }
    return props;
  }

  function supportsDataBind(type) {
    const el = get(type);
    return !!(el && el.capabilities.dataBind);
  }

  function isLabelSafe(type) {
    const el = get(type);
    return !!(el && el.capabilities.labelSafe && el.capabilities.printable);
  }

  function bindingFromProps(widget) {
    const p = (widget && widget.props) || {};
    const source = p.source || 'static';
    if (!source || source === 'static') return null;
    return {
      widget_id: widget.id,
      source,
      field_id: p.field_id || null,
      builtin_key: p.builtin_key || null,
      format: p.format || null,
      prefix: p.prefix || null,
    };
  }

  function bindingsFromWidgets(widgets) {
    return (widgets || []).map(bindingFromProps).filter(Boolean);
  }

  function applyBinding(props, binding, fieldKey) {
    const next = Object.assign({}, props || {});
    if (!binding) return next;
    const already = next.source && next.source !== 'static' || next.field_id || next.field_key || next.builtin_key;
    if (already) return next;
    next.source = binding.source || 'field';
    if (binding.field_id) next.field_id = binding.field_id;
    if (fieldKey) next.field_key = fieldKey;
    if (binding.builtin_key) next.builtin_key = binding.builtin_key;
    if (binding.format && !next.format) next.format = binding.format;
    if (binding.prefix && !next.prefix) next.prefix = binding.prefix;
    return next;
  }

  function convertCodeWidget(widget) {
    const next = Object.assign({}, widget, { props: Object.assign({}, (widget && widget.props) || {}) });
    const raw = String((widget && (widget.widget_type || widget.type)) || '');
    const aliased = raw === 'qrcode' || raw === 'qr_code' || raw === 'qr' ? 'qr'
      : (raw === 'barcode' || raw === 'code128' || raw === 'code-128' ? 'barcode' : raw);
    if (aliased === 'qr' || aliased === 'barcode' || raw === 'code' || next.widget_type === 'code') {
      next.widget_type = 'code';
      if (next.type) next.type = 'code';
      if (!next.props.symbology) next.props.symbology = aliased === 'barcode' ? (next.props.symbology || 'code128') : 'qr';
      if (aliased === 'barcode' && (!widget.props || !widget.props.symbology)) next.props.symbology = 'code128';
    }
    return next;
  }

  function convertCodeWidgets(widgets) {
    return (widgets || []).map(convertCodeWidget);
  }

  function isLineType(type) {
    const raw = String(type || '').toLowerCase();
    return raw === 'line' || raw === 'divider' || raw === 'rule' || raw === 'separator';
  }

  function convertLineWidget(widget) {
    const next = Object.assign({}, widget, { props: Object.assign({}, (widget && widget.props) || {}) });
    const raw = String((widget && (widget.widget_type || widget.type)) || '');
    if (!isLineType(raw)) return next;
    next.widget_type = 'rectangle';
    if (next.type) next.type = 'rectangle';
    next.props.shape_mode = 'line';
    next.props.shape = next.props.shape || 'line';
    if (!next.props.line_orientation) next.props.line_orientation = 'horizontal';
    if (next.props.color == null || next.props.color === '') next.props.color = '#000000';
    if (next.props.line_thickness == null) next.props.line_thickness = 3;
    return next;
  }

  function convertLineWidgets(widgets) {
    return (widgets || []).map(convertLineWidget);
  }

  function isRssWebType(value) {
    const raw = String(value || '').trim().toLowerCase();
    return raw === 'rss' || raw === 'atom' || raw === 'rss_atom' || raw === 'rss-atom' || raw === 'feed';
  }

  function convertNewsWidget(widget) {
    const next = Object.assign({}, widget, { props: Object.assign({}, (widget && widget.props) || {}) });
    const raw = String((widget && (widget.widget_type || widget.type)) || '').toLowerCase();
    if (raw !== 'news') return next;
    next.widget_type = 'webpage';
    if (next.type) next.type = 'webpage';
    next.props.web_type = 'rss';
    if (!next.props.feedUrl && next.props.feed_url) next.props.feedUrl = next.props.feed_url;
    if (!next.props.speed) next.props.speed = 'normal';
    return next;
  }

  function convertNewsWidgets(widgets) {
    return (widgets || []).map(convertNewsWidget);
  }

  function convertLegacyWidgets(widgets) {
    return convertNewsWidgets(convertLineWidgets(convertCodeWidgets(widgets)));
  }

  function convertLegacyLabel(template, fields) {
    const src = template || {};
    const fieldById = {};
    (fields || []).forEach((f) => { fieldById[f.id] = f.key || f.field_key; });
    const bindings = Array.isArray(src.bindings) ? src.bindings : [];
    const byId = {};
    bindings.forEach((b) => { if (b && b.widget_id) byId[b.widget_id] = b; });
    const widgets = (src.widgets || []).map((w) => {
      const next = convertLineWidget(convertCodeWidget(Object.assign({}, w, { props: Object.assign({}, w.props || {}) })));
      const raw = w.widget_type || w.type || 'text';
      if (next.widget_type !== 'code' && next.widget_type !== 'rectangle') next.widget_type = canonical(raw);
      else if (next.widget_type !== 'code' && isLineType(raw)) next.widget_type = 'rectangle';
      else if (next.widget_type !== 'code') next.widget_type = canonical(raw);
      const binding = byId[w.id];
      if (binding) next.props = applyBinding(next.props, binding, binding.field_id ? fieldById[binding.field_id] : next.props.field_key);
      if (next.props.field_id && !next.props.field_key && fieldById[next.props.field_id]) {
        next.props.field_key = fieldById[next.props.field_id];
      }
      return next;
    });
    const options = Object.assign({}, src.options || {}, { label_elements_version: 3 });
    return Object.assign({}, src, { widgets, bindings: bindingsFromWidgets(widgets), options });
  }

  function displayText(props, sample) {
    const p = props || {};
    const source = p.source || 'static';
    let raw = '';
    if (source === 'field' || source === 'column' || source === 'record') raw = (sample && (sample[p.field_key] || sample[p.field_id])) || p.field_key || '';
    else if (source === 'builtin') raw = (sample && sample[p.builtin_key]) || p.builtin_key || '';
    else raw = p.text || p.content || '';
    return String(p.prefix || '') + String(raw) + String(p.suffix || '');
  }

  const api = {
    CAP, ELEMENTS, ALIASES, canonical, get, forMode, paletteHtml, defaultProps,
    LABEL_TEXT_DEFAULTS, labelFontSize, labelBold,
    supportsDataBind, isLabelSafe, bindingFromProps, bindingsFromWidgets,
    applyBinding, convertLegacyLabel, convertCodeWidget, convertCodeWidgets,
    isLineType, convertLineWidget, convertLineWidgets, convertLegacyWidgets, displayText,
    isRssWebType, convertNewsWidget, convertNewsWidgets,
  };
  root.ElementRegistry = api;
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
})(typeof window !== 'undefined' ? window : globalThis);
