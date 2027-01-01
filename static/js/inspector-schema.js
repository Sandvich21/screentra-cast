/* Schema-driven layout inspector.
 * Simple controls are described here. Playlists, directory mapping, check-in
 * mapping, data-table display, and "Saves to field" stay custom blocks in the
 * editor. Database and data-source keys belong in the Data section. Keys the
 * kiosk reads must appear in `reads` and either `controls` or `allow`. */
(function () {
  'use strict';
  const SECTIONS = [
    { id: 'content', label: 'Content', open: true },
    { id: 'data', label: 'Data', open: true },
    { id: 'behavior', label: 'Behavior', open: true },
    { id: 'trigger', label: 'Show on Trigger', open: true },
    { id: 'appearance', label: 'Appearance', open: false },
    { id: 'text', label: 'Text', open: false },
    { id: 'border', label: 'Border and shadow', open: false },
    { id: 'position', label: 'Position and size', open: false },
    { id: 'advanced', label: 'Advanced', open: false },
  ];

  // Renderer-read keys, per widget type. Aliases and internal keys are allowlisted.
  const reads = {
    text: ['content', 'color', 'font_size', 'font_family', 'align', 'text_shadow_enabled', 'text_shadow_x', 'text_shadow_y', 'text_shadow_blur', 'text_shadow_color', 'text_outline_enabled', 'text_outline_width', 'text_outline_color', 'rotation', 'source', 'field_key', 'field_id', 'builtin_key', 'prefix', 'suffix', 'format', 'autofit'],
    line: ['color', 'rotation'],
    qr: ['text', 'color', 'source', 'field_key', 'field_id', 'builtin_key', 'prefix', 'suffix', 'rotation'],
    barcode: ['text', 'color', 'source', 'field_key', 'field_id', 'builtin_key', 'prefix', 'suffix', 'symbology', 'rotation'],
    code: ['text', 'color', 'background', 'transparent_bg', 'source', 'field_key', 'field_id', 'builtin_key', 'prefix', 'suffix', 'symbology', 'ecc', 'quiet_zone', 'quiet_zone_size', 'logo_url', 'logo_size', 'rotation'],
    image: ['url', 'playlist', 'loop', 'shuffle', 'slide_duration', 'fit', 'radius', 'radius_tl', 'radius_tr', 'radius_br', 'radius_bl', 'alt', 'rotation'],
    video: ['url', 'playlist', 'loop', 'shuffle', 'muted', 'fit', 'priority', 'rotation'],
    camera: ['addon_camera', 'fit', 'reconnect_seconds', 'capture_enabled', 'facing_mode', 'filter', 'source_type', 'rtsp_muted', 'rtsp_transport', 'rotation'],
    clock: ['format', 'font_size', 'font_family', 'color', 'show_seconds', 'rotation'],
    date: ['format', 'font_size', 'font_family', 'color', 'rotation'],
    weather: ['city', 'units', 'shown_days', 'weather_morning_icon', 'lat', 'lon', 'font_family', 'rotation'],
    traffic: ['area_label', 'lat', 'lon', 'radius_miles', 'max_events', 'traffic_variable', 'hide_if_empty', 'hide_long_term_closures', 'long_term_closure_days', 'manual_closure_blocking', 'blocked_closures', 'rotation'],
    countdown: ['countdown_mode', 'targetDate', 'duration_value', 'duration_unit', 'expiry_text', 'font_size', 'hide_on_layout', 'expiry_action', 'expiry_target_layout', 'font_family', 'color', 'rotation'],
    sound: ['playlist', 'replay', 'shuffle', 'trigger_mode', 'volume', 'priority', 'rotation'],
    embed: ['url', 'web_type', 'slide_duration', 'aspect_ratio', 'feedUrl', 'speed', 'cache_seconds', 'font_family', 'rotation'],
    calendar: ['max_events', 'time_format', 'color', 'font_family', 'template', 'accent_color', 'include_weather', 'lat', 'lon', 'rotation'],
    rectangle: ['color', 'shape_mode', 'radius', 'radius_tl', 'radius_tr', 'radius_br', 'radius_bl', 'opacity', 'line_thickness', 'line_orientation', 'rotation'],
    button: ['label', 'action', 'targetPageId', 'targetSoundWidgetId', 'print_template_id', 'print_target', 'print_printer_id', 'print_copies', 'fontSize', 'fit', 'appearance', 'opacity', 'background', 'text_color_auto', 'text_color', 'image_url', 'font_family', 'rotation'],
    dropdown: ['label', 'options', 'selected', 'required', 'font_family', 'options_from', 'options_table_id', 'options_value_key', 'options_label_key', 'options_sort', 'options_dedupe', 'options_filter_mode', 'options_hide_filled', 'options_filled_key', 'options_filter_op', 'options_filter_value', 'options_filter_invert', 'rotation'],
    checkbox: ['label', 'checked', 'required', 'control_size', 'control_style', 'control_checked_color', 'control_unchecked_color', 'control_image_off', 'control_image_on', 'font_family', 'rotation'],
    'checkbox-list': ['label', 'options', 'checkedValues', 'required', 'control_size', 'control_style', 'control_checked_color', 'control_unchecked_color', 'control_image_off', 'control_image_on', 'font_family', 'rotation'],
    radio: ['label', 'options', 'selected', 'required', 'control_size', 'control_style', 'control_checked_color', 'control_unchecked_color', 'control_image_off', 'control_image_on', 'font_family', 'rotation'],
    textbox: ['label', 'placeholder', 'value', 'multiline', 'scan_mode', 'required', 'fill_from', 'masked', 'fit', 'font_family', 'rotation'],
    'directory-person': ['label', 'placeholder', 'scan_mode', 'required', 'source_kind', 'include_email', 'sources', 'open_table_id', 'open_name_key', 'close_open', 'department', 'org_unit', 'min_chars', 'lookup_table_id', 'search_keys', 'label_key', 'display_keys', 'fill_map', 'lookup_filter_key', 'lookup_filter_op', 'lookup_filter_value', 'lookup_filter_invert', 'fit', 'font_family', 'attribute_fields', 'rotation'],
    'checkin-lookup': ['scan_widget_id', 'open_table_id', 'device_key', 'name_key', 'directory_table_id', 'device_name_key', 'show_keys', 'rotation'],
    'field-lookup': ['label', 'lookup_table_id', 'source_widget_id', 'match_key', 'display_key', 'empty_text', 'not_found_text', 'rotation'],
    'scanner-input': ['label', 'placeholder', 'terminator', 'value', 'required', 'rotation'],
    'data-table-display': ['display_only', 'display_table_id', 'display_columns', 'display_editable_columns', 'display_required_columns', 'display_filter_key', 'display_filter_op', 'display_filter_value', 'display_filter_invert', 'display_datetime_formats', 'display_datetime_custom', 'display_datetime_tz', 'background', 'header_background', 'header_color', 'zebra_color', 'border_color', 'color', 'opacity', 'font_size', 'font_family', 'rotation'],
    keyboard: ['label', 'mode', 'font_family', 'allowNegative', 'allowDecimal', 'visibility', 'rotation'],
  };

  // Keys the inspector exposes. Custom blocks are listed here even when their
  // markup lives in editor.js. `extras` are rendered by this file.
  const controls = {};
  Object.keys(reads).forEach((type) => { controls[type] = reads[type].slice(); });

  const allowUnread = {
    control_size_mode: 1,
    control_colors: 1,
    background_image: 1,
    background_color: 1,
    rtsp_url: 1,
    rtsp_username: 1,
    rtsp_password: 1,
    rtsp_password_set: 1,
  };
  const allowUncontrolled = {
    open_state: 1,
    dock: 1,
    fontFamily: 1,
    mute: 1,
    targetLayoutId: 1,
    imageUrl: 1,
    background_color: 1,
    _addon_type: 1,
    stream_url: 1,
    preset: 1,
    template_elements: 1,
    template_width: 1,
    template_height: 1,
    snap_grid: 1,
    addon_camera_error: 1,
    _calendar_source_configured: 1,
    calendar_time_overrides: 1,
    ical_url: 1,
    text: 1,
    dataField: 1,
    data_field_id: 1,
    options_hide_filled: 1,
    dest_fields: 1,
    aspectRatio: 1,
    show_seconds: 1,
    visibility: 1,
    template: 1,
    accent_color: 1,
    include_weather: 1,
    font_family_custom: 1,
  };

  // Custom blocks that are a control even though the markup is not data-prop="key".
  const markers = {
    weather: { lat: 'weather-location-lookup', lon: 'weather-location-lookup' },
    traffic: { lat: 'traffic-area-lookup', lon: 'traffic-area-lookup', blocked_closures: 'traffic-closure-manager' },
    calendar: { lat: 'preset', lon: 'preset', template: 'preset', accent_color: 'preset', include_weather: 'preset' },
    image: { playlist: 'data-image-playlist-list', slide_duration: 'data-image-default-duration' },
    button: { image_url: 'browse-button-image' },

    checkbox: { control_image_off: 'browse-control-image', control_image_on: 'browse-control-image' },
    'checkbox-list': { options: 'data-prop-options', checkedValues: 'data-prop-checked', control_image_off: 'browse-control-image', control_image_on: 'browse-control-image' },
    radio: { options: 'data-prop-options', control_image_off: 'browse-control-image', control_image_on: 'browse-control-image' },
    video: { playlist: 'data-video-playlist-list' },
    sound: { playlist: 'data-prop-playlist' },
    countdown: { countdown_mode: 'data-countdown-mode', duration_value: 'data-countdown-duration-value', duration_unit: 'data-countdown-duration-unit' },
    'directory-person': { source_kind: 'dir-source-kind', lookup_table_id: 'dir-lookup-table', search_keys: 'data-dir-search', label_key: 'dir-label-key', display_keys: 'data-dir-display', fill_map: 'data-dir-fill', lookup_filter_key: 'dir-lookup-filter-key', lookup_filter_op: 'dir-lookup-filter-op', lookup_filter_value: 'dir-lookup-filter-value', lookup_filter_invert: 'dir-lookup-filter-invert', attribute_fields: 'data-attr="email"' },
    'checkin-lookup': { scan_widget_id: 'checkin-scan', open_table_id: 'checkin-open', device_key: 'checkin-device', name_key: 'checkin-name', directory_table_id: 'checkin-directory', device_name_key: 'checkin-device-name', show_keys: 'data-checkin-show' },
    'field-lookup': { lookup_table_id: 'field-lookup-table', source_widget_id: 'field-lookup-source', match_key: 'field-lookup-match', display_key: 'field-lookup-display', empty_text: 'field-lookup-empty', not_found_text: 'field-lookup-missing', label: 'field-lookup-label' },
    'data-table-display': { display_only: 'display-only', display_table_id: 'display-table', display_columns: 'data-display-column', display_editable_columns: 'data-display-editable', display_required_columns: 'data-display-required', display_filter_key: 'display-filter-key', display_filter_op: 'display-filter-op', display_filter_value: 'display-filter-value', display_filter_invert: 'display-filter-invert', display_datetime_formats: 'data-datetime-format', display_datetime_custom: 'data-datetime-custom', display_datetime_tz: 'display-datetime-tz' },
    keyboard: { visibility: 'data-keyboard-section' },
    clock: { show_seconds: 'data-prop="format"' },
  };

  const sectionOf = {
    align: 'text', text_shadow_enabled: 'text', text_shadow_x: 'text', text_shadow_y: 'text', text_shadow_blur: 'text', text_shadow_color: 'text',
    text_outline_enabled: 'text', text_outline_width: 'text', text_outline_color: 'text', font_size: 'text', fontSize: 'text', font_family: 'text', color: 'text', fit: 'text',
    masked: 'behavior', scan_mode: 'behavior', required: 'behavior', allowNegative: 'behavior', allowDecimal: 'behavior', priority: 'behavior', visibility: 'behavior',
    web_type: 'content', slide_duration: 'behavior', aspect_ratio: 'appearance',
    feedUrl: 'content', speed: 'behavior', cache_seconds: 'behavior',

    fill_from: 'data', include_email: 'data', source_kind: 'data', sources: 'data',
    open_table_id: 'data', open_name_key: 'data', close_open: 'data', department: 'data', org_unit: 'data', min_chars: 'data',
    lookup_table_id: 'data', search_keys: 'data', label_key: 'data', display_keys: 'data', fill_map: 'data', attribute_fields: 'data',
    lookup_filter_key: 'data', lookup_filter_op: 'data', lookup_filter_value: 'data', lookup_filter_invert: 'data',
    options_from: 'data', options_table_id: 'data', options_value_key: 'data', options_label_key: 'data',
    options_sort: 'data', options_dedupe: 'data', options_filter_mode: 'data', options_hide_filled: 'data', options_filled_key: 'data',
    options_filter_op: 'data', options_filter_value: 'data', options_filter_invert: 'data',
    scan_widget_id: 'data', device_key: 'data', name_key: 'data', directory_table_id: 'data', device_name_key: 'data', show_keys: 'data',
    lookup_table_id: 'data', source_widget_id: 'data', match_key: 'data', display_key: 'data', empty_text: 'data', not_found_text: 'data',
    display_only: 'data', display_table_id: 'data', display_columns: 'data', display_editable_columns: 'data', display_required_columns: 'data', display_filter_key: 'data', display_filter_op: 'data', display_filter_value: 'data', display_filter_invert: 'data',
    display_datetime_formats: 'data', display_datetime_custom: 'data', display_datetime_tz: 'data',
    header_background: 'appearance', header_color: 'appearance', zebra_color: 'appearance', border_color: 'appearance',
    data_field_id: 'data', dest_fields: 'data',
    source: 'data', field_key: 'data', field_id: 'data', builtin_key: 'data', prefix: 'data', suffix: 'data',
    symbology: 'content', ecc: 'appearance', quiet_zone: 'appearance', quiet_zone_size: 'appearance',
    logo_url: 'appearance', logo_size: 'appearance', background: 'appearance', transparent_bg: 'appearance',

    radius: 'border', radius_tl: 'border', radius_tr: 'border', radius_br: 'border', radius_bl: 'border', opacity: 'border', line_thickness: 'border', line_orientation: 'border',
    rotation: 'position', x: 'position', y: 'position', w: 'position', h: 'position', z: 'position',
    preset: 'advanced',
    action: 'behavior', targetPageId: 'behavior', targetSoundWidgetId: 'behavior',
    print_template_id: 'behavior', print_target: 'behavior', print_printer_id: 'behavior', print_copies: 'behavior',
    expiry_action: 'behavior', expiry_target_layout: 'behavior', hide_on_layout: 'behavior',
    scan_mode: 'behavior', mode: 'behavior', terminator: 'behavior',
    loop: 'behavior', shuffle: 'behavior', muted: 'behavior', replay: 'behavior', trigger_mode: 'behavior',
    appearance: 'appearance', background: 'appearance', text_color: 'appearance', text_color_auto: 'appearance',
    image_url: 'appearance', control_style: 'appearance', control_size: 'appearance', control_size_mode: 'appearance',
    control_colors: 'appearance', control_checked_color: 'appearance', control_unchecked_color: 'appearance',
    control_image_off: 'appearance', control_image_on: 'appearance',
  };

  const showIf = {
    targetPageId: (p) => (p.action || 'page_switch') === 'page_switch',
    targetSoundWidgetId: (p) => p.action === 'play_sound',
    print_template_id: (p) => p.action === 'print_label',
    print_target: (p) => p.action === 'print_label',
    print_printer_id: (p) => p.action === 'print_label' && p.print_target === 'printer',
    print_copies: (p) => p.action === 'print_label',
    expiry_target_layout: (p) => p.expiry_action === 'page_switch',
    radius: (p) => !p.shape_mode || p.shape_mode === 'rectangle' || p.shape_mode === 'rounded' || p.shape_mode === 'pill',
    radius_tl: (p) => !p.shape_mode || p.shape_mode === 'rectangle' || p.shape_mode === 'rounded' || p.shape_mode === 'pill',
    radius_tr: (p) => !p.shape_mode || p.shape_mode === 'rectangle' || p.shape_mode === 'rounded' || p.shape_mode === 'pill',
    radius_br: (p) => !p.shape_mode || p.shape_mode === 'rectangle' || p.shape_mode === 'rounded' || p.shape_mode === 'pill',
    radius_bl: (p) => !p.shape_mode || p.shape_mode === 'rectangle' || p.shape_mode === 'rounded' || p.shape_mode === 'pill',
    line_thickness: (p) => p.shape_mode === 'line' || p.shape === 'line',
    line_orientation: (p) => p.shape_mode === 'line' || p.shape === 'line',
    text_shadow_x: (p) => !!p.text_shadow_enabled,
    text_shadow_y: (p) => !!p.text_shadow_enabled,
    text_shadow_blur: (p) => !!p.text_shadow_enabled,
    text_shadow_color: (p) => !!p.text_shadow_enabled,
    text_outline_width: (p) => !!p.text_outline_enabled,
    text_outline_color: (p) => !!p.text_outline_enabled,
    url: (p) => String(p.web_type || 'page') !== 'rss',
    slide_duration: (p) => p.web_type === 'google_slides',
    aspect_ratio: (p) => String(p.web_type || 'page') !== 'rss',
    feedUrl: (p) => String(p.web_type || '') === 'rss',
    speed: (p) => String(p.web_type || '') === 'rss',
    cache_seconds: (p) => String(p.web_type || '') === 'rss',
    allowNegative: (p) => p.mode === 'number',
    allowDecimal: (p) => p.mode === 'number',
    options_table_id: (p) => p.options_from === 'table',
    options_value_key: (p) => p.options_from === 'table',
    options_label_key: (p) => p.options_from === 'table',
    options_sort: (p) => p.options_from === 'table',
    options_dedupe: (p) => p.options_from === 'table',
    options_filter_mode: (p) => p.options_from === 'table',
    options_hide_filled: (p) => p.options_from === 'table',
    options_filled_key: (p) => p.options_from === 'table' && p.options_filter_mode !== 'all',
    options_filter_op: (p) => p.options_from === 'table' && (p.options_filter_mode === 'match_value' || ((!p.options_filter_mode || p.options_filter_mode === '') && !p.options_hide_filled)),
    options_filter_value: (p) => p.options_from === 'table' && (p.options_filter_mode === 'match_value' || ((!p.options_filter_mode || p.options_filter_mode === '') && !p.options_hide_filled)) && p.options_filter_op !== 'empty',
    options_filter_invert: (p) => p.options_from === 'table' && (p.options_filter_mode === 'match_value' || ((!p.options_filter_mode || p.options_filter_mode === '') && !p.options_hide_filled)),
    lookup_filter_key: (p) => p.source_kind === 'directory_table' && !!p.lookup_table_id,
    lookup_filter_op: (p) => p.source_kind === 'directory_table' && !!p.lookup_table_id && !!p.lookup_filter_key,
    lookup_filter_value: (p) => p.source_kind === 'directory_table' && !!p.lookup_table_id && !!p.lookup_filter_key && p.lookup_filter_op !== 'filled' && p.lookup_filter_op !== 'empty',
    lookup_filter_invert: (p) => p.source_kind === 'directory_table' && !!p.lookup_table_id && !!p.lookup_filter_key,
    display_filter_invert: (p) => !!p.display_filter_key,
    ecc: (p) => !p.symbology || p.symbology === 'qr',
    logo_url: (p) => ['qr', 'aztec', 'datamatrix'].indexOf(p.symbology || 'qr') >= 0,
    logo_size: (p) => !!(p.logo_url || p.logo) && ['qr', 'aztec', 'datamatrix'].indexOf(p.symbology || 'qr') >= 0,
    background: (p) => !p.transparent_bg,
  };

  function esc(v) {
    return String(v == null ? '' : v).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  }
  function inputStyle() {
    return 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);box-sizing:border-box;';
  }
  function row(key, inner, help) {
    return `<div class="prop-group" data-inspector-key="${esc(key)}"><label>${inner}</label>${help ? `<small class="tpl-field-help" style="display:block;color:#888;">${help}</small>` : ''}</div>`;
  }
  function num(key, label, value, min, max, help) {
    return row(key, `${esc(label)}<input type="number" data-prop="${esc(key)}" min="${min}" max="${max}" value="${esc(value)}" class="text-input" style="${inputStyle()}">`, help);
  }
  function check(key, label, on, help) {
    return row(key, `<input type="checkbox" data-prop="${esc(key)}" ${on ? 'checked' : ''}> ${esc(label)}`, help);
  }
  function color(key, label, value) {
    return row(key, `${esc(label)}<input type="color" data-prop="${esc(key)}" value="${esc(value)}" style="width:60px;height:32px;border:0;background:transparent;">`);
  }
  function select(key, label, value, options, help) {
    const opts = options.map((o) => `<option value="${esc(o[0])}" ${String(value) === String(o[0]) ? 'selected' : ''}>${esc(o[1])}</option>`).join('');
    return row(key, `${esc(label)}<select data-prop="${esc(key)}" class="select" style="${inputStyle()}">${opts}</select>`, help);
  }

  function editorTypeOf(w) {
    const raw = String((w && (w.type || w.widget_type)) || '').trim().toLowerCase();
    if (raw === 'webpage' || raw === 'news') return 'embed';
    if (raw === 'datetime') return 'date';
    if (raw === 'data-table') return 'data-table-display';
    return raw;
  }

  function extras(w) {
    const p = (w && w.props) || {};
    const type = editorTypeOf(w);
    const bits = { content: '', data: '', behavior: '', appearance: '', text: '', border: '', position: '', advanced: '' };
    if (type === 'text') {
      bits.text += select('align', 'Alignment', p.align || 'center', [['left', 'Left'], ['center', 'Center'], ['right', 'Right'], ['justify', 'Justify']]);
      bits.text += check('text_shadow_enabled', 'Text shadow', !!p.text_shadow_enabled);
      bits.text += num('text_shadow_x', 'Shadow X (px)', p.text_shadow_x == null ? 2 : p.text_shadow_x, -40, 40);
      bits.text += num('text_shadow_y', 'Shadow Y (px)', p.text_shadow_y == null ? 2 : p.text_shadow_y, -40, 40);
      bits.text += num('text_shadow_blur', 'Shadow blur (px)', p.text_shadow_blur == null ? 4 : p.text_shadow_blur, 0, 40);
      bits.text += color('text_shadow_color', 'Shadow color', /^#[0-9a-f]{6}$/i.test(String(p.text_shadow_color || '')) ? p.text_shadow_color : '#000000');
      bits.text += check('text_outline_enabled', 'Text outline', !!p.text_outline_enabled);
      bits.text += num('text_outline_width', 'Outline width (px)', p.text_outline_width == null ? 1 : p.text_outline_width, 0, 20);
      bits.text += color('text_outline_color', 'Outline color', /^#[0-9a-f]{6}$/i.test(String(p.text_outline_color || '')) ? p.text_outline_color : '#000000');
    }
    if (type === 'textbox') {
      bits.behavior += check('masked', 'Hide typed text', !!p.masked, 'The kiosk shows dots and a small eye control so the person can reveal what they typed. An e-sign PIN turns this on by itself.');
    }
    if (type === 'dropdown' || type === 'checkbox' || type === 'checkbox-list' || type === 'radio' || type === 'textbox' || type === 'directory-person' || type === 'scanner-input') {
      let requiredHelp = 'Off by default, so existing layouts keep accepting a blank answer. When on, Submit stops until this widget has a value.';
      if (type === 'textbox' || type === 'scanner-input') requiredHelp = 'Off by default. When on, a blank or whitespace-only answer is refused. Number, date, and time answers use this same text box.';
      if (type === 'dropdown' || type === 'radio') requiredHelp = 'Off by default. When on, Submit needs a chosen option. The empty “Select” row does not count.';
      if (type === 'directory-person') requiredHelp = 'Off by default. When on, Submit needs a typed or picked name.';
      if (type === 'checkbox') requiredHelp = 'Off by default. When on, the box must be checked. Unchecked counts as missing.';
      if (type === 'checkbox-list') requiredHelp = 'Off by default. When on, at least one item must be checked.';
      bits.behavior += check('required', 'Required', !!p.required, requiredHelp);
    }
    if (type === 'video') {
      bits.behavior += num('priority', 'YouTube sound priority', p.priority == null ? 50 : p.priority, 0, 100, 'Higher numbers win when more than one video wants the speakers.');
    }
    if (type === 'embed') {
      bits.content += select('web_type', 'Embed type', p.web_type || 'page', [['page', 'Web page'], ['google_slides', 'Google Slides'], ['rss', 'RSS / Atom feed']]);
      bits.content += row('feedUrl', 'Feed URL<input data-prop="feedUrl" value="' + esc(p.feedUrl || '') + '" placeholder="https://example.com/rss.xml" class="text-input" style="' + inputStyle() + '">', 'RSS or Atom feed fetched and cached by the server.');
      bits.behavior += select('speed', 'Scroll speed', p.speed || 'normal', [['slow', 'Slow'], ['normal', 'Normal'], ['fast', 'Fast']]);
      bits.behavior += num('cache_seconds', 'Template cache (seconds)', p.cache_seconds == null ? 60 : p.cache_seconds, 10, 600, 'How long a custom News template keeps headlines before fetching again.');
      bits.behavior += num('slide_duration', 'Slide timing (seconds)', p.slide_duration == null ? 5 : p.slide_duration, 1, 120, 'How long each Google Slide stays up.');
      bits.appearance += select('aspect_ratio', 'Aspect ratio', p.aspect_ratio || p.aspectRatio || '16:9', [['16:9', '16:9'], ['4:3', '4:3'], ['1:1', '1:1'], ['9:16', '9:16']], 'The player frames the page at this ratio.');
    }
    if (type === 'keyboard') {
      bits.behavior += check('allowNegative', 'Number pad includes minus', !!p.allowNegative, 'Only the number-pad keyboard uses this.');
      bits.behavior += check('allowDecimal', 'Number pad includes a decimal', p.allowDecimal !== false, 'Only the number-pad keyboard uses this. On by default.');
      bits.behavior += '<div class="prop-group" data-inspector-key="visibility"><small class="tpl-field-help" style="display:block;color:#888;">Show when typing or Always open, colors, and size are in the keyboard settings on this widget and under Layout.</small></div>';
    }
    if (type === 'data-table-display') {
      bits.text += '<p class="tpl-field-help" style="color:#888;">Text color, font size, and font family apply to the spreadsheet grid and to tap-to-edit cells.</p>';
    }
    if (type === 'code' || type === 'qr' || type === 'barcode') {
      const symbology = p.symbology || (type === 'barcode' ? 'code128' : 'qr');
      bits.content += select('symbology', 'Code type', symbology, [
        ['qr', 'QR'], ['datamatrix', 'Data Matrix'], ['aztec', 'Aztec'], ['pdf417', 'PDF417'],
        ['code128', 'Code 128'], ['code39', 'Code 39'], ['ean13', 'EAN-13'], ['upca', 'UPC-A'], ['itf14', 'ITF-14'],
      ]);
      bits.appearance += color('background', 'Background', /^#[0-9a-f]{6}$/i.test(String(p.background || '')) ? p.background : '#ffffff');
      bits.appearance += check('transparent_bg', 'Transparent background', !!p.transparent_bg);
      bits.appearance += select('ecc', 'Error correction', p.ecc || 'M', [['L', 'L'], ['M', 'M'], ['Q', 'Q'], ['H', 'H']], 'QR only. A center logo forces H.');
      bits.appearance += check('quiet_zone', 'Quiet zone', p.quiet_zone !== false);
      bits.appearance += num('quiet_zone_size', 'Quiet zone size', p.quiet_zone_size == null ? 4 : p.quiet_zone_size, 0, 16);
      bits.appearance += row('logo_url', 'Center logo<input data-prop="logo_url" value="' + esc(p.logo_url || '') + '" class="text-input" style="' + inputStyle() + '" placeholder="/uploads/images/logo.png"><button type="button" class="btn btn-secondary btn-sm" data-action="browse-code-logo">Choose</button>', 'QR, Aztec, and Data Matrix only. Choose an image from the media library, or paste a URL. Size is capped near 22% of the symbol.');
      bits.appearance += num('logo_size', 'Logo size', p.logo_size == null ? 0.18 : p.logo_size, 0.08, 0.22);
    }
    return bits;
  }

  function addonFields(editor, w) {
    const type = editorTypeOf(w);
    if (String(type).indexOf('addon:') !== 0) return '';
    const addon = editor && typeof editor._addonRegistration === 'function' ? editor._addonRegistration(type) : null;
    const fields = (addon && (addon.fields || addon.settings || addon.props_schema)) || [];
    const p = w.props || {};
    if (!fields.length) {
      const keys = Object.keys(p).filter((k) => k.charAt(0) !== '_' && typeof p[k] !== 'object');
      if (!keys.length) return '<p class="tpl-field-help" style="color:#888;">This add-on does not publish settings. Position is below.</p>';
      return keys.map((k) => row(k, `${esc(k)}<input data-prop="${esc(k)}" value="${esc(p[k])}" class="text-input" style="${inputStyle()}">`)).join('');
    }
    return fields.map((field) => {
      const key = field.key;
      if (!key) return '';
      if (field.type === 'checkbox' || field.type === 'bool') return check(key, field.label || key, !!p[key], field.help || '');
      if (field.type === 'number') return num(key, field.label || key, p[key] == null ? (field.default == null ? 0 : field.default) : p[key], field.min == null ? 0 : field.min, field.max == null ? 9999 : field.max, field.help || '');
      if (field.type === 'select' && Array.isArray(field.options)) return select(key, field.label || key, p[key] == null ? field.default : p[key], field.options.map((o) => Array.isArray(o) ? o : [o, o]), field.help || '');
      return row(key, `${esc(field.label || key)}<input data-prop="${esc(key)}" value="${esc(p[key] == null ? (field.default || '') : p[key])}" class="text-input" style="${inputStyle()}">`, field.help || '');
    }).join('');
  }

  function shell(parts) {
    const openDefault = { content: 1, data: 1, behavior: 1, trigger: 1 };
    return `<div class="inspector-search"><input type="search" data-inspector-search placeholder="Find a setting..." style="${inputStyle()}"></div>` +
      SECTIONS.map((section) => {
        const body = parts[section.id] || '';
        if (!String(body).trim()) return '';
        const open = openDefault[section.id] ? 'open' : '';
        return `<details class="tpl-prop-section" data-section="${section.id}" ${open}><summary><span>${esc(section.label)}</span><small data-section-flag="${section.id}"></small></summary><div class="tpl-prop-section-body" data-section-body="${section.id}">${body}</div></details>`;
      }).join('');
  }

  function groupFor(key) {
    return sectionOf[key] || 'content';
  }

  function liftGroup(node) {
    const parent = node && node.parentElement;
    if (!parent) return node;
    if (parent.id === 'dir-google-only' || parent.id === 'dir-table-only' || parent.id === 'dd-table-only') return parent;
    const wrap = ['data-choice-colors', 'data-choice-images', 'data-button-color', 'data-button-image', 'data-countdown-date-settings', 'data-countdown-duration-settings'];
    for (let i = 0; i < wrap.length; i++) if (parent.hasAttribute(wrap[i])) return parent;
    return node;
  }

  function organize(root, w) {
    if (!root || !w) return;
    const props = w.props || {};
    root.querySelectorAll('[data-prop],[data-field],[data-prop-options]').forEach((input) => {
      const key = input.dataset.prop || input.dataset.field || (input.hasAttribute('data-prop-options') ? 'options' : '');
      const group = input.closest('.prop-group') || input.closest('[data-inspector-key]');
      const moving = liftGroup(group);
      const widgetType = editorTypeOf(w);
      const section = key === 'opacity' && (widgetType === 'button' || widgetType === 'data-table-display') ? 'appearance' : groupFor(key);
      const target = root.querySelector(`[data-section-body="${section}"]`);
      if (moving && target && moving.parentElement !== target && !target.contains(moving)) target.appendChild(moving);
      const rule = showIf[key];
      if (group && rule) group.hidden = !rule(props);
    });
    root.querySelectorAll('[data-inspector-key]').forEach((group) => {
      const key = group.getAttribute('data-inspector-key');
      const rule = showIf[key];
      if (rule) group.hidden = !rule(props);
    });
  }

  function gaps() {
    const missing = [];
    const dead = [];
    Object.keys(reads).forEach((type) => {
      const have = new Set(controls[type] || []);
      reads[type].forEach((key) => {
        if (!have.has(key) && !allowUncontrolled[key]) missing.push(type + '.' + key);
      });
      (controls[type] || []).forEach((key) => {
        if (reads[type].indexOf(key) < 0 && !allowUnread[key] && !allowUncontrolled[key]) dead.push(type + '.' + key);
      });
    });
    return { missing, dead };
  }

  function decorate(root, editor, w) {
    if (!root || !w) return;
    const props = w.props || {};
    const type = editorTypeOf(w);
    root.querySelectorAll('[data-section]').forEach((details) => {
      const id = details.getAttribute('data-section');
      let saved = null;
      try { saved = localStorage.getItem('signage.inspector.' + type + '.' + id); } catch (e) {}
      if (saved === 'open') details.open = true;
      if (saved === 'closed') details.open = false;
      const changed = Array.prototype.some.call(details.querySelectorAll('[data-prop]'), (input) => {
        const key = input.dataset.prop;
        return props[key] != null && props[key] !== '';
      });
      const flag = details.querySelector('[data-section-flag]');
      const paint = () => { if (flag) flag.textContent = changed && !details.open ? 'changed' : ''; };
      paint();
      details.addEventListener('toggle', () => {
        try { localStorage.setItem('signage.inspector.' + type + '.' + id, details.open ? 'open' : 'closed'); } catch (e) {}
        paint();
      });
    });
    const search = root.querySelector('[data-inspector-search]');
    if (search) search.oninput = () => {
      const q = search.value.trim().toLowerCase();
      root.querySelectorAll('.prop-group').forEach((group) => {
        const text = (group.textContent || '').toLowerCase();
        const prop = group.querySelector('[data-prop]');
        const id = prop && prop.dataset.prop ? prop.dataset.prop.toLowerCase() : '';
        const rule = prop && showIf[prop.dataset.prop];
        const inapplicable = !!(rule && !rule(props));
        const miss = !!(q && text.indexOf(q) < 0 && id.indexOf(q) < 0);
        group.hidden = inapplicable || miss;
      });
      if (q) root.querySelectorAll('[data-section]').forEach((d) => { if (d.querySelector('.prop-group:not([hidden])')) d.open = true; });
    };
  }

  function sectionKey(details, index) {
    if (!details) return 'idx:' + index;
    if (details.id) return 'id:' + details.id;
    const named = details.getAttribute('data-section');
    if (named) return 'section:' + named;
    const summary = details.querySelector('summary span') || details.querySelector('summary');
    return 'idx:' + index + ':' + String((summary && summary.textContent) || '').trim();
  }

  function scrollRoot(root) {
    let node = root;
    while (node && node !== document.body && node !== document.documentElement) {
      const style = window.getComputedStyle ? window.getComputedStyle(node) : null;
      const overflow = style ? String(style.overflowY || style.overflow || '') : '';
      if ((overflow === 'auto' || overflow === 'scroll') && node.scrollHeight > node.clientHeight + 1) return node;
      node = node.parentElement;
    }
    return root;
  }

  function focusToken(el) {
    if (!el || !el.dataset) return '';
    return el.dataset.prop || el.dataset.field || el.dataset.tplProp || el.dataset.tplEl || el.dataset.geom || el.dataset.tplRepeat || '';
  }

  function captureUi(root) {
    if (!root) return null;
    const sections = {};
    root.querySelectorAll('details.tpl-prop-section, details[data-section]').forEach((details, index) => {
      sections[sectionKey(details, index)] = !!details.open;
    });
    const scroller = scrollRoot(root);
    const active = document.activeElement;
    let focus = null;
    if (active && root.contains(active)) {
      focus = {
        id: active.id || '',
        token: focusToken(active),
        tag: active.tagName || '',
        start: typeof active.selectionStart === 'number' ? active.selectionStart : null,
        end: typeof active.selectionEnd === 'number' ? active.selectionEnd : null,
      };
    }
    return {
      sections,
      scrollTop: scroller ? scroller.scrollTop : 0,
      scrollRoot: scroller,
      focus,
    };
  }

  function findFocusTarget(root, focus) {
    if (!root || !focus) return null;
    if (focus.id) {
      const byId = root.querySelector('#' + (window.CSS && CSS.escape ? CSS.escape(focus.id) : focus.id.replace(/"/g, '')));
      if (byId) return byId;
    }
    if (!focus.token) return null;
    const token = String(focus.token).replace(/"/g, '');
    return root.querySelector(
      '[data-prop="' + token + '"],[data-field="' + token + '"],[data-tpl-prop="' + token + '"],[data-tpl-el="' + token + '"],[data-geom="' + token + '"],[data-tpl-repeat="' + token + '"]'
    );
  }

  function restoreUi(root, snap) {
    if (!root || !snap) return;
    root.querySelectorAll('details.tpl-prop-section, details[data-section]').forEach((details, index) => {
      const key = sectionKey(details, index);
      if (Object.prototype.hasOwnProperty.call(snap.sections || {}, key)) details.open = !!snap.sections[key];
    });
    const scroller = snap.scrollRoot && snap.scrollRoot.isConnected ? snap.scrollRoot : scrollRoot(root);
    if (scroller) scroller.scrollTop = snap.scrollTop || 0;
    const target = findFocusTarget(root, snap.focus);
    if (target && typeof target.focus === 'function') {
      try { target.focus({ preventScroll: true }); } catch (e) { target.focus(); }
      if (snap.focus && snap.focus.start != null && typeof target.setSelectionRange === 'function') {
        try { target.setSelectionRange(snap.focus.start, snap.focus.end == null ? snap.focus.start : snap.focus.end); } catch (e) {}
      }
    }
  }

  window.InspectorSchema = {
    SECTIONS, reads, controls, allowUnread, allowUncontrolled, sectionOf, showIf, markers,
    extras, addonFields, shell, organize, decorate, gaps, groupFor, editorTypeOf,
    captureUi, restoreUi,
  };
})();
