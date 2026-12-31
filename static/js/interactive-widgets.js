/* Shared interactive-widget renderer for the player and the layout editor.
   Version 0 (no interactive_theme) reproduces the legacy markup. Version 1 is the
   layout-relative theme. Both call sites must use this file so the preview matches
   the kiosk. */
(function (root) {
  'use strict';
  var PRESETS = {
    dark: { accent: '#2563eb', accent_text: '#ffffff', surface: '#0f172a', surface_text: '#f8fafc', border: '#64748b', danger: '#ef4444', success: '#16a34a', radius: 14, min_touch: 48, font_scale: 1, label_scrim: 'subtle' },
    light: { accent: '#1d4ed8', accent_text: '#ffffff', surface: '#ffffff', surface_text: '#0f172a', border: '#94a3b8', danger: '#b91c1c', success: '#15803d', radius: 14, min_touch: 48, font_scale: 1, label_scrim: 'none' },
    brand: { accent: '#7c3aed', accent_text: '#ffffff', surface: '#1e1b4b', surface_text: '#f5f3ff', border: '#a78bfa', danger: '#fb7185', success: '#34d399', radius: 18, min_touch: 48, font_scale: 1, label_scrim: 'solid' }
  };
  var RESOLUTIONS = [
    { id: '1080p', label: '1080p', width: 1920, height: 1080 },
    { id: '4k', label: '4K', width: 3840, height: 2160 },
    { id: '2560x1600', label: '2560×1600', width: 2560, height: 1600 },
    { id: '1280x1024', label: '1280×1024', width: 1280, height: 1024 },
    { id: 'portrait', label: 'Portrait', width: 1080, height: 1920 }
  ];

  function esc(v) {
    return String(v == null ? '' : v).replace(/[&<>"']/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c];
    });
  }
  var REQUIRED_INPUT_TYPES = { textbox: 1, dropdown: 1, radio: 1, checkbox: 1, 'checkbox-list': 1, 'directory-person': 1, 'scanner-input': 1 };
  function widgetIsRequired(w) {
    return !!(w && w.props && w.props.required && REQUIRED_INPUT_TYPES[String(w.widget_type || w.type || '')]);
  }
  function requiredMark(p) {
    return p && p.required ? ' <span class="ix-required" title="Required">*</span>' : '';
  }
  function labeled(text, p) {
    return esc(text) + requiredMark(p);
  }
  function widgetValueMissing(type, value) {
    type = String(type || '');
    if (type === 'checkbox') {
      return !(value === true || value === 1 || /^(true|yes|y|1|on|checked)$/i.test(String(value == null ? '' : value).trim()));
    }
    if (type === 'checkbox-list') {
      if (Array.isArray(value)) return value.filter(function (item) { return String(item == null ? '' : item).trim() !== ''; }).length === 0;
      return value == null || String(value).trim() === '';
    }
    if (type === 'directory-person' && value && typeof value === 'object') {
      return String(value.name == null ? '' : value.name).trim() === '';
    }
    if (typeof value === 'string') return value.trim() === '';
    return value == null || value === '';
  }
  function requiredWidgetErrors(widgets, valuesById) {
    var errors = [];
    (widgets || []).forEach(function (w) {
      if (!widgetIsRequired(w)) return;
      var type = String(w.widget_type || w.type || '');
      var value = valuesById ? valuesById[w.id] : undefined;
      if (!widgetValueMissing(type, value)) return;
      var label = (w.props && w.props.label) || type || w.id;
      errors.push({ key: 'w:' + w.id, label: label, message: 'Required', widgetId: w.id });
    });
    return errors;
  }
  function hex(v) { return /^#[0-9a-fA-F]{3,8}$/.test(String(v || '')) ? String(v) : ''; }
  function contrastText(color) {
    var m = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(String(color || '').trim());
    if (!m) return '#ffffff';
    var h = m[1];
    if (h.length === 3) h = h[0] + h[0] + h[1] + h[1] + h[2] + h[2];
    var r = parseInt(h.slice(0, 2), 16), g = parseInt(h.slice(2, 4), 16), b = parseInt(h.slice(4, 6), 16);
    return (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255 > 0.58 ? '#0f172a' : '#ffffff';
  }
  function contrastRatio(a, b) {
    function lin(ch) { var s = ch / 255; return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); }
    function L(color) {
      var m = /^#([0-9a-f]{6})$/i.exec(color);
      if (!m) return 0;
      var h = m[1];
      return 0.2126 * lin(parseInt(h.slice(0, 2), 16)) + 0.7152 * lin(parseInt(h.slice(2, 4), 16)) + 0.0722 * lin(parseInt(h.slice(4, 6), 16));
    }
    var L1 = L(a), L2 = L(b);
    var hi = Math.max(L1, L2), lo = Math.min(L1, L2);
    return (hi + 0.05) / (lo + 0.05);
  }
  function designSize(layout) {
    return layout && layout.canvas_orientation === 'portrait' ? { w: 540, h: 960 } : { w: 960, h: 540 };
  }
  function isModern(layout) {
    var t = layout && layout.interactive_theme;
    return !!(t && typeof t === 'object' && Number(t.version) >= 1);
  }
  function normalizeTheme(layout) {
    var raw = (layout && layout.interactive_theme) || {};
    var preset = PRESETS[raw.preset] ? raw.preset : 'dark';
    var base = PRESETS[preset];
    function num(v, fallback, lo, hi) {
      var n = Number(v);
      if (!isFinite(n)) n = fallback;
      return Math.max(lo, Math.min(hi, n));
    }
    return {
      version: 1,
      preset: preset,
      accent: hex(raw.accent) || base.accent,
      accent_text: hex(raw.accent_text) || contrastText(hex(raw.accent) || base.accent),
      surface: hex(raw.surface) || base.surface,
      surface_text: hex(raw.surface_text) || base.surface_text,
      border: hex(raw.border) || base.border,
      danger: hex(raw.danger) || base.danger,
      success: hex(raw.success) || base.success,
      radius: num(raw.radius, base.radius, 0, 48),
      min_touch: num(raw.min_touch, base.min_touch, 24, 96),
      font_scale: num(raw.font_scale, base.font_scale, 0.8, 1.6),
      label_scrim: raw.label_scrim === 'none' || raw.label_scrim === 'solid' ? raw.label_scrim : base.label_scrim,
      auto_fit: raw.auto_fit !== false,
      styled_controls: raw.styled_controls !== false,
      touch: raw.touch !== false
    };
  }
  function defaultTheme(preset) {
    var theme = normalizeTheme({ interactive_theme: { version: 1, preset: preset || 'dark' } });
    theme.version = 1;
    return theme;
  }
  function unitScale(layout, viewport) {
    var d = designSize(layout);
    var w = viewport && Number(viewport.width) || d.w;
    var h = viewport && Number(viewport.height) || d.h;
    return Math.min(w / d.w, h / d.h);
  }
  // --u comes from the display resolution. When the editor frame is a smaller
  // copy of that resolution, scale --u by the uniform fit so the preview is
  // the kiosk, shrunk. A frame that matches the display uses the display unit.
  function displayUnit(layout, display, frame) {
    var u = unitScale(layout, display);
    if (!frame || !Number(frame.width) || !Number(frame.height) || !display || !Number(display.width) || !Number(display.height)) return u;
    var fit = Math.min(Number(frame.width) / Number(display.width), Number(frame.height) / Number(display.height));
    if (!isFinite(fit) || fit <= 0) return u;
    return u * fit;
  }
  function cssVars(layout, display, frame) {
    if (!isModern(layout)) return '';
    var t = normalizeTheme(layout);
    var u = displayUnit(layout, display, frame);
    return '--u:' + u + 'px;--ix-accent:' + t.accent + ';--ix-accent-text:' + t.accent_text + ';--ix-surface:' + t.surface + ';--ix-surface-text:' + t.surface_text + ';--ix-border:' + t.border + ';--ix-danger:' + t.danger + ';--ix-radius:' + t.radius + ';--ix-touch:' + (t.touch ? t.min_touch : 0) + ';--ix-font:' + t.font_scale + ';--ix-fast:120ms;--ix-med:250ms;';
  }
  function fontCss(px, portrait) {
    var size = Math.max(1, Number(px) || 1);
    var designWidth = portrait ? 540 : 960;
    return 'clamp(6px,calc(' + (size / designWidth * 100) + 'cqw),' + (size * 4) + 'px)';
  }
  function portraitOf(layout) { return !!(layout && layout.canvas_orientation === 'portrait'); }
  function buttonLabel(p) {
    return (p.action === 'page_switch' && /^go to page$/i.test(String(p.label || ''))) ? 'Go to layout' : (p.label || 'Button');
  }
  function safeImage(value) {
    var s = String(value == null ? '' : value).trim();
    if (!/^(?:https?:|blob:|\/(?!\/))/i.test(s) || /^(?:javascript|data|vbscript):/i.test(s) || /[()"'\s]/.test(s)) return '';
    return s;
  }
  function keyboardRows(mode, p) {
    if (mode === 'number') {
      var rows = [['1', '2', '3'], ['4', '5', '6'], ['7', '8', '9']];
      var last = [];
      if (p.allowNegative) last.push('-');
      last.push('0');
      if (p.allowDecimal !== false) last.push('.');
      rows.push(last);
      rows.push(['backspace', 'clear', 'enter']);
      return rows;
    }
    if (mode === 'full_keyboard') {
      return [['`', '1', '2', '3', '4', '5', '6', '7', '8', '9', '0', '-', '=', 'backspace'], ['tab', 'q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p', '[', ']', '\\'], ['shift', 'a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l', ';', '\'', 'enter'], ['symbols', 'z', 'x', 'c', 'v', 'b', 'n', 'm', ',', '.', '/', 'arrowleft', 'arrowright'], ['clear', 'space']];
    }
    return [['Q', 'W', 'E', 'R', 'T', 'Y', 'U', 'I', 'O', 'P'], ['A', 'S', 'D', 'F', 'G', 'H', 'J', 'K', 'L'], ['Z', 'X', 'C', 'V', 'B', 'N', 'M', 'backspace'], ['space', 'clear', 'enter']];
  }
  function dockOf(w) {
    var p = w.props || {};
    var raw = (p.dock && typeof p.dock === 'object') ? p.dock : {};
    var scale = Number(raw.key_scale);
    if (!isFinite(scale)) scale = 1;
    scale = Math.max(0.6, Math.min(1.6, scale));
    return {
      key_color: hex(raw.key_color),
      key_text: hex(raw.key_text),
      panel_color: hex(raw.panel_color),
      key_scale: scale,
      show: raw.show === 'always' ? 'always' : 'typing'
    };
  }
  function legacyButton(w, layout) {
    var p = w.props || {};
    var label = buttonLabel(p);
    var appearance = p.appearance === 'color' || p.appearance === 'image' ? p.appearance : 'default';
    var action = p.action === 'submit_page' ? 'submit_page' : (p.action === 'play_sound' ? 'play_sound' : (p.action === 'print_label' ? 'print_label' : 'page_switch'));
    var attrs = ' data-interactive-action="' + action + '" data-interactive-target-page="' + esc(p.targetPageId || p.targetLayoutId || '') + '" data-interactive-sound-id="' + esc(p.targetSoundWidgetId || '') + '"';
    var url = appearance === 'image' ? safeImage(p.image_url || p.imageUrl || '') : '';
    if (appearance === 'image' && !url) appearance = 'default';
    var font = fontCss(Number(p.fontSize || 28), portraitOf(layout));
    if (appearance === 'default') {
      return '<button class="interactive-live-button"' + attrs + ' style="font-size:' + font + ';padding:.7em 1.1em;border:0;border-radius:.7em;background:#2563eb;color:white;font-weight:800;">' + esc(label) + '</button>';
    }
    var style = 'font-size:' + font + ';padding:.4em .6em;border:0;border-radius:.7em;font-weight:800;width:100%;box-sizing:border-box;display:flex;align-items:center;justify-content:center;text-align:center;white-space:normal;line-height:1.15;';
    var extra = '';
    if (appearance === 'image') {
      extra = ' interactive-button-image';
      style += 'background:#0f172a center/cover no-repeat url("' + esc(url) + '");color:transparent;';
    } else {
      var bg = hex(p.background || p.background_color) || '#2563eb';
      var fg = String(p.text_color || '').trim();
      if (!/^#[0-9a-f]{3,8}$/i.test(fg) || p.text_color_auto === true) fg = contrastText(bg);
      else fg = hex(fg) || contrastText(bg);
      style += 'background:' + bg + ';color:' + fg + ';';
    }
    var hidden = appearance === 'image' ? ' interactive-button-label-hidden' : '';
    return '<button type="button" class="interactive-live-button' + extra + '" aria-label="' + esc(label) + '"' + attrs + ' style="' + style + '"><span class="interactive-button-label' + hidden + '" style="white-space:normal;text-align:center;">' + esc(label) + '</span></button>';
  }
  function legacyKeyboard(w) {
    var p = w.props || {};
    var dock = dockOf(w);
    var mode = p.mode === 'number' ? 'number' : (p.mode === 'full_keyboard' ? 'full_keyboard' : 'full');
    var alwaysOpen = dock.show === 'always';
    var hidden = !alwaysOpen && (p.visibility || 'on_focus') === 'on_focus';
    var rows = keyboardRows(mode, p);
    function labelFor(k) { return ({ backspace: '⌫', space: 'Space', clear: 'Clear', enter: mode === 'full_keyboard' ? 'Enter' : 'Done', shift: 'Shift', symbols: '?123', tab: 'Tab', arrowleft: '←', arrowright: '→' }[k] || k); }
    function flexFor(k) { return k === 'space' ? 5 : (k === 'backspace' || k === 'enter' || k === 'shift' || k === 'symbols' || k === 'clear' ? 1.7 : 1); }
    var title = p.label || (mode === 'number' ? 'Number Pad' : (mode === 'full_keyboard' ? 'Full Keyboard' : 'Keyboard'));
    var keyBg = dock.key_color || '#334155';
    var modifierBg = dock.key_color ? keyBg : '#475569';
    var keyFg = dock.key_text || '#fff';
    var panelBg = dock.panel_color || 'rgba(15,23,42,.94)';
    var scale = dock.key_scale || 1;
    var keyFont = 'font:800 clamp(' + Math.round(12 * scale) + 'px,' + (1.65 * scale).toFixed(2) + 'vw,' + Math.round(24 * scale) + 'px) system-ui,sans-serif;';
    return '<div class="interactive-live-keyboard ' + (hidden ? 'keyboard-hidden-until-focus' : '') + '" data-interactive-keyboard="1" data-keyboard-mode="' + esc(mode) + '" data-keyboard-visibility="' + esc(p.visibility || 'on_focus') + '" data-keyboard-shift="0" data-keyboard-symbols="0" style="width:100%;height:100%;display:flex;flex-direction:column;gap:.35rem;padding:.45rem;box-sizing:border-box;background:' + panelBg + ';border:1px solid rgba(148,163,184,.45);border-radius:14px;box-shadow:0 12px 28px rgba(0,0,0,.32);">' +
      '<div style="color:#e2e8f0;font:700 clamp(12px,1.5vw,18px) system-ui,sans-serif;display:flex;justify-content:space-between;align-items:center;"><span>' + esc(title) + '</span><small style="color:#94a3b8;font-weight:600;">' + (hidden ? 'tap input' : 'always on') + '</small></div>' +
      rows.map(function (row) { return '<div class="interactive-key-row" style="display:flex;gap:.35rem;flex:1;">' + row.map(function (k) { return '<button type="button" data-interactive-key="' + esc(k) + '" style="flex:' + flexFor(k) + ';min-width:0;border:0;border-radius:10px;background:' + ((k === 'shift' || k === 'symbols') ? modifierBg : keyBg) + ';color:' + keyFg + ';' + keyFont + 'touch-action:manipulation;">' + esc(labelFor(k)) + '</button>'; }).join('') + '</div>'; }).join('') +
      '</div>';
  }
  function secretToggle() {
    return '<button type="button" data-secret-toggle aria-label="Show typed text" style="justify-self:end;border:0;background:transparent;color:#94a3b8;font:600 12px system-ui,sans-serif;cursor:pointer;">Show</button>';
  }
  function bindSecretToggles(root) {
    if (!root || !root.querySelectorAll) return;
    root.querySelectorAll('[data-secret-toggle]').forEach(function (btn) {
      if (btn.getAttribute('data-secret-bound')) return;
      btn.setAttribute('data-secret-bound', '1');
      btn.addEventListener('click', function (event) {
        event.preventDefault();
        var scope = btn.parentElement;
        var input = scope && scope.querySelector('[data-secret]');
        if (!input) return;
        var shown = input.getAttribute('data-revealed') === '1';
        if (input.tagName === 'TEXTAREA') input.style.webkitTextSecurity = shown ? 'disc' : 'none';
        else input.type = shown ? 'password' : 'text';
        if (shown) input.removeAttribute('data-revealed');
        else input.setAttribute('data-revealed', '1');
        btn.textContent = shown ? 'Show' : 'Hide';
        btn.setAttribute('aria-label', shown ? 'Show typed text' : 'Hide typed text');
      });
    });
  }
  function legacyControlHTML(w, layout) {
    var p = w.props || {};
    var type = String(w.widget_type || w.type || '');
    var font16 = fontCss(16, portraitOf(layout));
    var font18 = fontCss(18, portraitOf(layout));
    if (type === 'textbox' || type === 'directory-person') {
      var directory = type === 'directory-person';
      return '<label style="width:100%;display:grid;gap:.35rem;color:#fff;font-family:system-ui,sans-serif;font-size:' + font16 + ';"><span>' + labeled(p.label || (directory ? 'Name' : 'Text'), p) + '</span>' + (!directory && p.multiline ? '<textarea data-interactive-value="value" placeholder="' + esc(p.placeholder || '') + '"' + (p.masked ? ' data-secret="1"' : '') + ' style="font:inherit;padding:.5em;border-radius:.5em;border:1px solid #64748b;' + (p.masked ? '-webkit-text-security:disc;' : '') + '">' + esc(p.value || '') + '</textarea>' : '<input data-interactive-value="value" autocomplete="off"' + (p.scan_mode ? ' data-scan-mode="1"' : '') + (directory ? ' data-directory-lookup="1"' : '') + (p.masked ? ' type="password" data-secret="1" inputmode="numeric"' : '') + ' value="' + (p.masked ? '' : esc(p.value || '')) + '" placeholder="' + esc(p.placeholder || (directory ? 'Type a name' : '')) + '" style="font:inherit;padding:.5em;border-radius:.5em;border:1px solid #64748b;">') + ((!directory && p.masked) ? secretToggle() : '') + '</label>';
    }
    if (type === 'dropdown') {
      var tableOptions = p.options_from === 'table';
      return '<label style="width:100%;display:grid;gap:.35rem;color:#fff;font-family:system-ui,sans-serif;font-size:' + font16 + ';"><span>' + labeled(p.label || 'Choose', p) + '</span><select data-interactive-value="selected"' + (tableOptions ? ' data-options-from="table" data-options-widget="' + esc(w.id || '') + '"' : '') + ' style="font:inherit;padding:.5em;border-radius:.5em;">' + (tableOptions ? '<option value="">Loading…</option>' : [''].concat(p.options || []).map(function (o) { return '<option value="' + esc(o) + '" ' + (o === (p.selected || '') ? 'selected' : '') + '>' + esc(o || '— Select —') + '</option>'; }).join('')) + '</select></label>';
    }
    if (type === 'checkbox') {
      if (choiceDecor(p, 'checkbox').explicit) return modernControlHTML(w, layout || { interactive_theme: { version: 1 } });
      return '<label style="color:#fff;font-family:system-ui,sans-serif;font-size:' + font18 + ';"><input data-interactive-value="checked" type="checkbox" ' + (p.checked ? 'checked' : '') + '> ' + labeled(p.label || 'Checkbox', p) + '</label>';
    }
    if (type === 'checkbox-list') {
      if (choiceDecor(p, 'checkbox').explicit) return modernControlHTML(w, layout || { interactive_theme: { version: 1 } });
      return '<fieldset style="width:100%;height:100%;color:#fff;font-family:system-ui,sans-serif;font-size:' + font16 + ';border:0;"><legend>' + labeled(p.label || 'Select', p) + '</legend>' + (p.options || []).map(function (o) { return '<label style="display:block"><input data-interactive-list="checkedValues" value="' + esc(o) + '" type="checkbox" ' + ((p.checkedValues || []).indexOf(o) >= 0 ? 'checked' : '') + '> ' + esc(o) + '</label>'; }).join('') + '</fieldset>';
    }
    if (type === 'radio') {
      if (choiceDecor(p, 'radio').explicit) return modernControlHTML(w, layout || { interactive_theme: { version: 1 } });
      return '<fieldset style="width:100%;height:100%;color:#fff;font-family:system-ui,sans-serif;font-size:' + font16 + ';border:0;"><legend>' + labeled(p.label || 'Pick one', p) + '</legend>' + (p.options || []).map(function (o) { return '<label style="display:block"><input data-interactive-value="selected" name="' + esc(w.id) + '" value="' + esc(o) + '" type="radio" ' + (o === (p.selected || '') ? 'checked' : '') + '> ' + esc(o) + '</label>'; }).join('') + '</fieldset>';
    }
    if (type === 'button') return legacyButton(w, layout);
    if (type === 'keyboard') return legacyKeyboard(w);
    if (type === 'scanner-input') {
      var terminator = p.terminator === 'enter' || p.terminator === 'tab' ? p.terminator : 'both';
      return '<div class="scanner-input" data-scanner-input="1" data-scanner-state="ready" data-scanner-terminator="' + esc(terminator) + '" style="width:100%;height:100%;display:flex;flex-direction:column;justify-content:center;gap:.35rem;padding:.35rem .5rem;box-sizing:border-box;color:#fff;font-family:system-ui,sans-serif;font-size:' + font16 + ';">'
        + '<div data-scanner-status style="font-weight:700;font-size:.85em;color:#86efac;">Ready to scan</div>'
        + '<label style="display:grid;gap:.3rem;"><span>' + labeled(p.label || 'Scan', p) + '</span>'
        + '<input data-interactive-value="value" data-scanner-field="1" data-scan-mode="1" autocomplete="off" value="' + esc(p.value || '') + '" placeholder="' + esc(p.placeholder || 'Scan a code') + '" style="font:inherit;padding:.5em;border-radius:.5em;border:1px solid #64748b;">'
        + '</label>'
        + '<div data-scanner-value style="font-weight:800;min-height:1.2em;"></div>'
        + '</div>';
    }
    return '';
  }
  function choiceDecor(p, kind) {
    var allowed = kind === 'radio'
      ? { ring: 1, tile: 1, toggle: 1, image: 1 }
      : { rounded: 1, circle: 1, toggle: 1, tile: 1, mark: 1, image: 1 };
    var style = allowed[p.control_style] ? p.control_style : '';
    var offImg = safeImage(p.control_image_off);
    var onImg = safeImage(p.control_image_on);
    if (style === 'image' && (!offImg || !onImg)) style = '';
    var scaleNum = Number(p.control_size);
    var scale = (p.control_size != null && p.control_size !== '' && p.control_size !== 'auto' && isFinite(scaleNum)) ? Math.max(0.5, Math.min(3, scaleNum)) : 0;
    var onColor = hex(p.control_checked_color);
    var offColor = hex(p.control_unchecked_color);
    return { style: style, scale: scale, onColor: onColor, offColor: offColor, offImg: offImg, onImg: onImg, explicit: !!(style || scale || onColor || offColor) };
  }
  function choiceClass(decor, base) {
    return base + (decor.style ? ' ix-ctl-' + decor.style : '');
  }
  function choiceVars(decor) {
    var css = '';
    if (decor.scale) css += '--ix-ctl:' + decor.scale + ';';
    if (decor.onColor) css += '--ix-ctl-on:' + decor.onColor + ';';
    if (decor.offColor) css += '--ix-ctl-off:' + decor.offColor + ';';
    return css;
  }
  function choiceStyle(decor) {
    var css = choiceVars(decor);
    return css ? ' style="' + css + '"' : '';
  }
  function choiceAria(decor, label) {
    return decor.style === 'image' ? ' aria-label="' + esc(label) + '"' : '';
  }
  function choiceFace(decor, inputHtml) {
    if (decor.style !== 'image') return inputHtml;
    return '<span class="ix-ctl-face">' + inputHtml + '<img class="ix-ctl-off" alt="" src="' + esc(decor.offImg) + '"><img class="ix-ctl-on" alt="" src="' + esc(decor.onImg) + '"></span>';
  }
  function scrimClass(theme) {
    if (!theme || theme.label_scrim === 'none') return '';
    return theme.label_scrim === 'solid' ? ' ix-scrim-solid' : ' ix-scrim-subtle';
  }
  function modernControlHTML(w, layout) {
    var p = w.props || {};
    var type = String(w.widget_type || w.type || '');
    var theme = normalizeTheme(layout);
    var fit = theme.auto_fit && p.fit !== 'none' ? ' data-ix-fit="shrink"' : '';
    var scrim = scrimClass(theme);
    if (type === 'textbox' || type === 'directory-person') {
      var directory = type === 'directory-person';
      var input = '<input class="ix-input" data-interactive-value="value" autocomplete="off"' + (p.scan_mode ? ' data-scan-mode="1"' : '') + (directory ? ' data-directory-lookup="1"' : '') + (p.masked ? ' type="password" data-secret="1" inputmode="numeric"' : '') + ' value="' + (p.masked ? '' : esc(p.value || '')) + '" placeholder="' + esc(p.placeholder || (directory ? 'Type a name' : '')) + '">';
      if (!directory && p.multiline) input = '<textarea class="ix-input" data-interactive-value="value" placeholder="' + esc(p.placeholder || '') + '"' + (p.masked ? ' data-secret="1" style="-webkit-text-security:disc;"' : '') + '>' + esc(p.value || '') + '</textarea>';
      return '<label class="ix-field"' + fit + '><span class="ix-label' + scrim + '">' + labeled(p.label || (directory ? 'Name' : 'Text'), p) + '</span>' + input + ((!directory && p.masked) ? secretToggle() : '') + '</label>';
    }
    if (type === 'dropdown') {
      var modernTable = p.options_from === 'table';
      return '<label class="ix-field"' + fit + '><span class="ix-label' + scrim + '">' + labeled(p.label || 'Choose', p) + '</span><select class="ix-select" data-interactive-value="selected"' + (modernTable ? ' data-options-from="table" data-options-widget="' + esc(w.id || '') + '"' : '') + '>' + (modernTable ? '<option value="">Loading…</option>' : [''].concat(p.options || []).map(function (o) { return '<option value="' + esc(o) + '" ' + (o === (p.selected || '') ? 'selected' : '') + '>' + esc(o || '— Select —') + '</option>'; }).join('')) + '</select></label>';
    }
    if (type === 'checkbox') {
      var checkDecor = choiceDecor(p, 'checkbox');
      return '<label class="' + choiceClass(checkDecor, 'ix-check') + '"' + fit + choiceStyle(checkDecor) + '>' + choiceFace(checkDecor, '<input class="ix-check-input" data-interactive-value="checked" type="checkbox" ' + (p.checked ? 'checked' : '') + choiceAria(checkDecor, p.label || 'Checkbox') + '>') + '<span class="ix-label' + scrim + '">' + labeled(p.label || 'Checkbox', p) + '</span></label>';
    }
    if (type === 'checkbox-list') {
      var listDecor = choiceDecor(p, 'checkbox');
      return '<fieldset class="ix-field"' + fit + ' style="border:0;min-width:0;' + choiceVars(listDecor) + '"><legend class="ix-label' + scrim + '">' + labeled(p.label || 'Select', p) + '</legend>' + (p.options || []).map(function (o) { return '<label class="' + choiceClass(listDecor, 'ix-check') + '">' + choiceFace(listDecor, '<input class="ix-check-input" data-interactive-list="checkedValues" value="' + esc(o) + '" type="checkbox" ' + ((p.checkedValues || []).indexOf(o) >= 0 ? 'checked' : '') + choiceAria(listDecor, o) + '>') + '<span>' + esc(o) + '</span></label>'; }).join('') + '</fieldset>';
    }
    if (type === 'radio') {
      var radioDecor = choiceDecor(p, 'radio');
      return '<fieldset class="ix-field"' + fit + ' style="border:0;min-width:0;' + choiceVars(radioDecor) + '"><legend class="ix-label' + scrim + '">' + labeled(p.label || 'Pick one', p) + '</legend>' + (p.options || []).map(function (o) { return '<label class="' + choiceClass(radioDecor, 'ix-choice') + '">' + choiceFace(radioDecor, '<input data-interactive-value="selected" name="' + esc(w.id) + '" value="' + esc(o) + '" type="radio" ' + (o === (p.selected || '') ? 'checked' : '') + choiceAria(radioDecor, o) + '>') + '<span>' + esc(o) + '</span></label>'; }).join('') + '</fieldset>';
    }
    if (type === 'button') {
      var label = buttonLabel(p);
      var appearance = p.appearance === 'color' || p.appearance === 'image' ? p.appearance : 'default';
      var action = p.action === 'submit_page' ? 'submit_page' : (p.action === 'play_sound' ? 'play_sound' : (p.action === 'print_label' ? 'print_label' : 'page_switch'));
      var attrs = ' data-interactive-action="' + action + '" data-interactive-target-page="' + esc(p.targetPageId || p.targetLayoutId || '') + '" data-interactive-sound-id="' + esc(p.targetSoundWidgetId || '') + '"';
      var url = appearance === 'image' ? safeImage(p.image_url || p.imageUrl || '') : '';
      if (appearance === 'image' && !url) appearance = 'default';
      var extra = ' ix-button';
      var style = '--ix-btn-font:' + (Number(p.fontSize) || 28) + ';';
      if (appearance === 'image') {
        extra += ' interactive-button-image';
        style += '--ix-btn:#0f172a;background:#0f172a center/cover no-repeat url("' + esc(url) + '");color:transparent;';
      } else if (appearance === 'color') {
        var bg = hex(p.background || p.background_color) || '#2563eb';
        var fg = String(p.text_color || '').trim();
        if (!/^#[0-9a-f]{3,8}$/i.test(fg) || p.text_color_auto === true) fg = contrastText(bg);
        else fg = hex(fg) || contrastText(bg);
        style += '--ix-btn:' + bg + ';--ix-btn-text:' + fg + ';background:' + bg + ';color:' + fg + ';';
      }
      var hidden = appearance === 'image' ? ' interactive-button-label-hidden' : '';
      return '<button type="button" class="interactive-live-button' + extra + '" aria-label="' + esc(label) + '"' + attrs + (theme.auto_fit && p.fit !== 'none' ? ' data-ix-fit="shrink"' : '') + ' style="' + style + '"><span class="interactive-button-label' + hidden + '">' + esc(label) + '</span></button>';
    }
    if (type === 'scanner-input') {
      var scanTerminator = p.terminator === 'enter' || p.terminator === 'tab' ? p.terminator : 'both';
      return '<div class="scanner-input ix-field" data-scanner-input="1" data-scanner-state="ready" data-scanner-terminator="' + esc(scanTerminator) + '"' + fit + '>'
        + '<div data-scanner-status class="ix-label' + scrim + '" style="color:#86efac;">Ready to scan</div>'
        + '<span class="ix-label' + scrim + '">' + labeled(p.label || 'Scan', p) + '</span>'
        + '<input class="ix-input" data-interactive-value="value" data-scanner-field="1" data-scan-mode="1" autocomplete="off" value="' + esc(p.value || '') + '" placeholder="' + esc(p.placeholder || 'Scan a code') + '">'
        + '<div data-scanner-value style="font-weight:800;"></div>'
        + '</div>';
    }
    if (type === 'keyboard') {
      var dock = dockOf(w);
      var mode = p.mode === 'number' ? 'number' : (p.mode === 'full_keyboard' ? 'full_keyboard' : 'full');
      var hiddenK = dock.show !== 'always' && (p.visibility || 'on_focus') === 'on_focus';
      var rows = keyboardRows(mode, p);
      function labelFor(k) { return ({ backspace: '⌫', space: 'Space', clear: 'Clear', enter: mode === 'full_keyboard' ? 'Enter' : 'Done', shift: 'Shift', symbols: '?123', tab: 'Tab', arrowleft: '←', arrowright: '→' }[k] || k); }
      var title = p.label || (mode === 'number' ? 'Number Pad' : 'Keyboard');
      var keyStyle = '';
      if (dock.key_color) keyStyle += '--ix-key:' + dock.key_color + ';';
      if (dock.key_text) keyStyle += '--ix-key-text:' + dock.key_text + ';';
      if (dock.panel_color) keyStyle += '--ix-panel:' + dock.panel_color + ';';
      keyStyle += '--ix-key-scale:' + dock.key_scale + ';';
      return '<div class="interactive-live-keyboard ix-keys ' + (hiddenK ? 'keyboard-hidden-until-focus' : '') + '" data-interactive-keyboard="1" data-keyboard-mode="' + esc(mode) + '" data-keyboard-visibility="' + esc(p.visibility || 'on_focus') + '" data-keyboard-shift="0" data-keyboard-symbols="0" style="' + keyStyle + '">' +
        '<div class="ix-keys-title"><span>' + esc(title) + '</span><small>' + (hiddenK ? 'tap input' : 'always on') + '</small></div>' +
        rows.map(function (row) { return '<div class="ix-key-row">' + row.map(function (k) { var wide = k === 'space' ? ' ix-key-space' : (k === 'backspace' || k === 'enter' || k === 'shift' || k === 'symbols' || k === 'clear' ? ' ix-key-wide' : ''); return '<button type="button" class="ix-key' + wide + '" data-interactive-key="' + esc(k) + '">' + esc(labelFor(k)) + '</button>'; }).join('') + '</div>'; }).join('') +
        '</div>';
    }
    return '';
  }
  function controlHTML(w, layout) {
    var copy = Object.assign({}, w, { widget_type: String(w.widget_type || w.type || '').toLowerCase() });
    if (copy.widget_type === 'embed') copy.widget_type = 'webpage';
    return isModern(layout) ? modernControlHTML(copy, layout) : legacyControlHTML(copy, layout);
  }
  function bakedFont(px, layout, viewport) {
    var u = unitScale(layout, viewport);
    var scale = isModern(layout) ? normalizeTheme(layout).font_scale : 1;
    return Math.round(Math.max(1, Number(px) || 1) * scale * u * 100) / 100;
  }
  function computedStyle(w, layout, viewport) {
    var type = String(w.widget_type || w.type || '');
    var html = controlHTML(w, layout);
    var vars = cssVars(layout, viewport);
    var fonts = {};
    if (isModern(layout)) {
      if (type === 'button') fonts.label = bakedFont(Number((w.props || {}).fontSize) || 28, layout, viewport) + 'px';
      else if (type === 'keyboard') fonts.key = bakedFont(18 * (dockOf(w).key_scale || 1), layout, viewport) + 'px';
      else fonts.label = bakedFont(16, layout, viewport) + 'px';
    }
    return { html: html, vars: vars, fonts: fonts, modern: isModern(layout) };
  }
  var THEME_VARS = ['--ix-accent', '--ix-accent-text', '--ix-surface', '--ix-surface-text', '--ix-border', '--ix-danger', '--ix-radius', '--ix-touch', '--ix-font', '--ix-fast', '--ix-med'];
  function clearTheme(rootEl) {
    if (!rootEl) return;
    if (rootEl.dataset) delete rootEl.dataset.ixModern;
    if (rootEl.removeAttribute) rootEl.removeAttribute('data-ix-modern');
    if (rootEl.classList) rootEl.classList.remove('ix-root');
    if (rootEl.style && rootEl.style.removeProperty) {
      THEME_VARS.forEach(function (name) { rootEl.style.removeProperty(name); });
    }
    if (rootEl.style) rootEl.style.containerType = '';
  }
  function mount(rootEl, layout, display, frame) {
    if (!rootEl || !rootEl.style) return;
    if (!isModern(layout)) {
      clearTheme(rootEl);
      // Classic markup does not read --u. Publishing it only scales a control
      // the user styled explicitly, which opts into the shared classes.
      var classicScreen = display && Number(display.width) && Number(display.height) ? display : { width: rootEl.clientWidth, height: rootEl.clientHeight };
      var classicBox = frame && Number(frame.width) && Number(frame.height) ? frame : classicScreen;
      if (rootEl.style && rootEl.style.setProperty) rootEl.style.setProperty('--u', displayUnit(layout, classicScreen, classicBox) + 'px');
      fitAll(rootEl);
      bindSecretToggles(rootEl);
      return;
    }
    if (rootEl.dataset) rootEl.dataset.ixModern = '1';
    if (rootEl.classList) rootEl.classList.add('ix-root');
    var screen = display && Number(display.width) && Number(display.height) ? display : { width: rootEl.clientWidth, height: rootEl.clientHeight };
    var box = frame && Number(frame.width) && Number(frame.height) ? frame : screen;
    var parts = cssVars(layout, screen, box).split(';');
    parts.forEach(function (part) {
      var cut = part.indexOf(':');
      if (cut > 0 && rootEl.style && rootEl.style.setProperty) rootEl.style.setProperty(part.slice(0, cut).trim(), part.slice(cut + 1).trim());
    });
    fitAll(rootEl);
    bindSecretToggles(rootEl);
  }
  function fitAll(rootEl) {
    if (!rootEl || !rootEl.querySelectorAll) return;
    rootEl.querySelectorAll('[data-ix-fit="shrink"]').forEach(function (node) {
      var box = node.closest ? (node.closest('.ix-shell') || node) : node;
      var limitH = box.clientHeight || node.clientHeight;
      var limitW = box.clientWidth || node.clientWidth;
      if (!limitH || !limitW) return;
      node.style.maxHeight = limitH + 'px';
      node.style.maxWidth = limitW + 'px';
      node.style.boxSizing = 'border-box';
      function fits() {
        return node.scrollHeight <= limitH + 1 && node.scrollWidth <= limitW + 1;
      }
      if (fits()) return;
      var min = 8;
      var max = Math.max(min, Math.floor(Math.min(limitH * 0.45, 160)));
      var best = min;
      while (min <= max) {
        var mid = (min + max) >> 1;
        node.style.fontSize = mid + 'px';
        if (fits()) { best = mid; min = mid + 1; }
        else max = mid - 1;
      }
      node.style.fontSize = best + 'px';
    });
  }
  function suggestionClass(layout) { return isModern(layout) ? 'ix-suggest' : ''; }
  function bindChoiceImages(rootEl) {
    if (!rootEl || !rootEl.querySelectorAll) return;
    rootEl.querySelectorAll('.ix-ctl-image').forEach(function (host) {
      [['.ix-ctl-off', 'ix-off-bad'], ['.ix-ctl-on', 'ix-on-bad']].forEach(function (pair) {
        var img = host.querySelector(pair[0]);
        var bad = pair[1];
        if (!img) { if (host.classList) host.classList.add(bad); return; }
        function fail() { if (host.classList) host.classList.add(bad); }
        img.addEventListener('error', fail);
        if (img.complete && img.naturalWidth === 0) fail();
      });
    });
  }
  var api = {
    PRESETS: PRESETS,
    RESOLUTIONS: RESOLUTIONS,
    isModern: isModern,
    normalizeTheme: normalizeTheme,
    defaultTheme: defaultTheme,
    unitScale: unitScale,
    displayUnit: displayUnit,
    cssVars: cssVars,
    controlHTML: controlHTML,
    legacyControlHTML: legacyControlHTML,
    buttonHTML: legacyButton,
    keyboardHTML: legacyKeyboard,
    computedStyle: computedStyle,
    contrastText: contrastText,
    contrastRatio: contrastRatio,
    mount: mount,
    clearTheme: clearTheme,
    fitAll: fitAll,
    suggestionClass: suggestionClass,
    bindChoiceImages: bindChoiceImages,
    bindSecretToggles: bindSecretToggles,
    choiceStyled: function (w) {
      var type = String((w && (w.widget_type || w.type)) || '');
      if (type !== 'checkbox' && type !== 'checkbox-list' && type !== 'radio') return false;
      return choiceDecor((w && w.props) || {}, type === 'radio' ? 'radio' : 'checkbox').explicit;
    },
    esc: esc,
    REQUIRED_INPUT_TYPES: REQUIRED_INPUT_TYPES,
    widgetIsRequired: widgetIsRequired,
    widgetValueMissing: widgetValueMissing,
    requiredWidgetErrors: requiredWidgetErrors,
    requiredMark: requiredMark
  };
  root.RipleyInteractive = api;
  if (typeof window !== 'undefined' && window !== root) window.RipleyInteractive = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
