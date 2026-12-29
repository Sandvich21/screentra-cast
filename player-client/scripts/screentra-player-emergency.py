#!/usr/bin/env python3
"""Emergency overlay state for the Screentra Cast player renderer.

The last cached config keeps an active alert visible across renderer restarts
until a later config arrives with emergency cleared. Overlay painting uses a
built-in template so no network assets are required.
"""
from __future__ import annotations

import json
import os
import tempfile
import time
from pathlib import Path

STATE_NAME = 'emergency-state.json'
MAX_STATE_BYTES = 64 * 1024

BUILTIN_TEMPLATES = {
    'lockdown': {
        'title': 'LOCKDOWN',
        'message': 'Lockdown is in effect. Remain where you are, stay quiet, and wait for further instructions.',
        'severity': 'critical',
        'colors': {'background': '#7f1d1d', 'foreground': '#ffffff', 'accent': '#fecaca'},
    },
    'severe_weather': {
        'title': 'SEVERE WEATHER',
        'message': 'Severe weather is affecting this site. Move away from windows and follow staff instructions.',
        'severity': 'high',
        'colors': {'background': '#1e3a8a', 'foreground': '#ffffff', 'accent': '#bfdbfe'},
    },
    'evacuation': {
        'title': 'EVACUATE',
        'message': 'Evacuate the building now. Use the nearest safe exit and proceed to the assembly area.',
        'severity': 'critical',
        'colors': {'background': '#9a3412', 'foreground': '#ffffff', 'accent': '#fed7aa'},
    },
    'shelter_in_place': {
        'title': 'SHELTER IN PLACE',
        'message': 'Shelter in place. Stay indoors, close windows, and wait for the all-clear.',
        'severity': 'high',
        'colors': {'background': '#854d0e', 'foreground': '#ffffff', 'accent': '#fde68a'},
    },
    'all_clear': {
        'title': 'ALL CLEAR',
        'message': 'The emergency is over. Resume normal activity and follow staff instructions.',
        'severity': 'info',
        'colors': {'background': '#14532d', 'foreground': '#ffffff', 'accent': '#bbf7d0'},
    },
}


def _atomic_write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix='.emergency-', dir=str(path.parent))
    try:
        with os.fdopen(fd, 'w', encoding='utf-8') as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp, path)
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def state_path(cache_dir: Path) -> Path:
    return Path(cache_dir) / STATE_NAME


def read_state(cache_dir: Path) -> dict:
    path = state_path(cache_dir)
    try:
        raw = path.read_text(encoding='utf-8')
        if len(raw.encode('utf-8')) > MAX_STATE_BYTES:
            return {}
        data = json.loads(raw)
        return data if isinstance(data, dict) else {}
    except Exception:
        return {}


def write_state(cache_dir: Path, state: dict) -> None:
    _atomic_write(state_path(cache_dir), json.dumps(state, indent=2, sort_keys=True))


def normalize_alert(value) -> dict | None:
    if not isinstance(value, dict):
        return None
    alert_id = str(value.get('id') or '').strip()
    if not alert_id:
        return None
    template_id = str(value.get('template') or '').strip()
    builtin = BUILTIN_TEMPLATES.get(template_id, BUILTIN_TEMPLATES['lockdown'])
    colors = value.get('colors') if isinstance(value.get('colors'), dict) else builtin['colors']
    try:
        version = int(value.get('version') or 1)
    except (TypeError, ValueError):
        version = 1
    return {
        'id': alert_id,
        'version': version,
        'title': str(value.get('title') or builtin['title']),
        'message': str(value.get('message') or builtin['message']),
        'severity': str(value.get('severity') or builtin['severity']),
        'template': template_id or None,
        'colors': {
            'background': str(colors.get('background') or builtin['colors']['background']),
            'foreground': str(colors.get('foreground') or builtin['colors']['foreground']),
            'accent': str(colors.get('accent') or builtin['colors']['accent']),
        },
        'layout_id': (str(value.get('layout_id')).strip() or None) if value.get('layout_id') else None,
        'expires_at': value.get('expires_at'),
    }


def apply_config(cache_dir: Path, config: dict | None, *, display_index: int = 0) -> dict:
    """Update persisted emergency state from a config/register payload.

    If `config` is None, keep the last known state (renderer restart / offline).
    If the payload includes `emergency: null` or omits the field after a
    successful fetch, clear the overlay. Older servers omit the field; a
    successful config without an active alert therefore clears.
    """
    previous = read_state(cache_dir)
    if config is None:
        return previous
    if 'emergency' not in config:
        # Successful payload from an older server: do not keep a stale overlay
        # unless this process never received a config with the field.
        if previous.get('saw_emergency_field'):
            state = {
                'active': False,
                'alert': None,
                'display_index': display_index,
                'saw_emergency_field': True,
                'updated_at': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
                'acked': previous.get('acked') or {},
            }
            write_state(cache_dir, state)
            return state
        return previous
    alert = normalize_alert(config.get('emergency'))
    state = {
        'active': alert is not None,
        'alert': alert,
        'display_index': display_index,
        'saw_emergency_field': True,
        'updated_at': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
        'acked': previous.get('acked') or {},
    }
    write_state(cache_dir, state)
    return state


def overlay_model(cache_dir: Path, display_index: int = 0) -> dict:
    """Return the overlay the renderer should paint, including restart persistence."""
    state = read_state(cache_dir)
    alert = normalize_alert(state.get('alert')) if state.get('active') else None
    layout = None
    if alert and alert.get('layout_id'):
        layout = load_cached_layout(cache_dir, alert['layout_id'], display_index)
    return {
        'active': alert is not None,
        'alert': alert,
        'layout': layout,
        'use_builtin': alert is not None and layout is None,
        'display_index': display_index,
        'block_kiosk_input': alert is not None,
    }


def load_cached_layout(cache_dir: Path, layout_id: str, display_index: int) -> dict | None:
    candidates = [
        Path(cache_dir) / f'assigned-layout-display-{display_index}.json',
        Path(cache_dir) / 'assigned-layout.json',
        Path(cache_dir) / f'layout-{layout_id}.json',
    ]
    for path in candidates:
        try:
            data = json.loads(path.read_text(encoding='utf-8'))
        except Exception:
            continue
        if isinstance(data, dict) and str(data.get('id') or data.get('layout_id') or '') == str(layout_id):
            return data
        if isinstance(data, dict) and path.name.startswith('layout-'):
            return data
    return None


def ack_payload(alert: dict, display_index: int, state: str) -> dict:
    return {
        'alert_id': alert['id'],
        'version': int(alert.get('version') or 1),
        'display_index': int(display_index),
        'state': state,
    }


def mark_acked(cache_dir: Path, alert_id: str, version: int, display_index: int, state: str) -> None:
    current = read_state(cache_dir)
    acked = current.get('acked') if isinstance(current.get('acked'), dict) else {}
    acked[f'{alert_id}:{display_index}'] = {'version': version, 'state': state}
    current['acked'] = acked
    write_state(cache_dir, current)


def already_acked(cache_dir: Path, alert_id: str, version: int, display_index: int, state: str) -> bool:
    current = read_state(cache_dir)
    acked = current.get('acked') if isinstance(current.get('acked'), dict) else {}
    entry = acked.get(f'{alert_id}:{display_index}') or {}
    order = {'received': 1, 'displayed': 2, 'cleared': 3}
    return int(entry.get('version') or 0) == int(version) and order.get(entry.get('state'), 0) >= order.get(state, 0)


def overlay_html(model: dict) -> str:
    alert = model.get('alert') or {}
    colors = alert.get('colors') or BUILTIN_TEMPLATES['lockdown']['colors']
    title = _escape(alert.get('title') or 'EMERGENCY')
    message = _escape(alert.get('message') or '')
    severity = _escape(alert.get('severity') or 'critical')
    layout_note = ''
    if model.get('layout'):
        layout_note = '<p class="emg-layout">Showing cached emergency layout.</p>'
    return (
        f'<div id="screentra-emergency-overlay" data-alert-id="{_escape(alert.get("id") or "")}" '
        f'data-version="{int(alert.get("version") or 1)}" role="alertdialog" aria-modal="true" '
        f'style="position:fixed;inset:0;z-index:2147483647;display:flex;align-items:center;justify-content:center;'
        f'background:{_escape(colors.get("background") or "#7f1d1d")};color:{_escape(colors.get("foreground") or "#fff")};'
        f'font-family:system-ui,sans-serif;text-align:center;padding:6vw;pointer-events:auto;">'
        f'<div><div style="letter-spacing:.2em;font-size:1rem;color:{_escape(colors.get("accent") or "#fecaca")}">{severity.upper()}</div>'
        f'<h1 style="font-size:clamp(2.4rem,8vw,6rem);margin:.4em 0;">{title}</h1>'
        f'<p style="font-size:clamp(1.2rem,3vw,2rem);max-width:40rem;margin:0 auto;">{message}</p>'
        f'{layout_note}</div></div>'
    )


def overlay_script() -> str:
    return r'''
(function(){
  var lastKey = '';
  function block(ev){
    var overlay = document.getElementById('screentra-emergency-overlay');
    if (!overlay) return;
    ev.stopPropagation();
    if (ev.cancelable) ev.preventDefault();
  }
  ['pointerdown','pointerup','click','touchstart','touchend','keydown','keyup','wheel','contextmenu'].forEach(function(name){
    window.addEventListener(name, block, true);
  });
  function paint(model){
    var existing = document.getElementById('screentra-emergency-overlay');
    if (!model || !model.active || !model.alert) {
      if (existing) existing.remove();
      if (lastKey) {
        fetch('/api/emergency-painted', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({state:'cleared', alert_id: lastKey.split(':')[0], version: Number(lastKey.split(':')[1]||1)})}).catch(function(){});
        lastKey = '';
      }
      return;
    }
    var alert = model.alert;
    var colors = alert.colors || {};
    var key = String(alert.id) + ':' + String(alert.version||1);
    if (!existing) {
      existing = document.createElement('div');
      existing.id = 'screentra-emergency-overlay';
      document.body.appendChild(existing);
    }
    existing.setAttribute('role','alertdialog');
    existing.setAttribute('aria-modal','true');
    existing.style.cssText = 'position:fixed;inset:0;z-index:2147483647;display:flex;align-items:center;justify-content:center;background:'+(colors.background||'#7f1d1d')+';color:'+(colors.foreground||'#fff')+';font-family:system-ui,sans-serif;text-align:center;padding:6vw;pointer-events:auto;';
    existing.innerHTML = '<div><div style="letter-spacing:.2em;font-size:1rem;color:'+(colors.accent||'#fecaca')+'">'+(String(alert.severity||'critical').toUpperCase())+'</div><h1 style="font-size:clamp(2.4rem,8vw,6rem);margin:.4em 0;"></h1><p style="font-size:clamp(1.2rem,3vw,2rem);max-width:40rem;margin:0 auto;"></p></div>';
    existing.querySelector('h1').textContent = alert.title || 'EMERGENCY';
    existing.querySelector('p').textContent = alert.message || '';
    if (lastKey !== key) {
      lastKey = key;
      requestAnimationFrame(function(){
        fetch('/api/emergency-painted', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({state:'received', alert_id: alert.id, version: alert.version||1})}).catch(function(){});
        fetch('/api/emergency-painted', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({state:'displayed', alert_id: alert.id, version: alert.version||1})}).catch(function(){});
      });
    }
  }
  function poll(){
    fetch('/api/emergency.json?ts='+Date.now(), {cache:'no-store'}).then(function(r){ return r.ok ? r.json() : null; }).then(paint).catch(function(){});
  }
  poll();
  setInterval(poll, 2000);
})();
'''


def _escape(value: str) -> str:
    return (
        str(value)
        .replace('&', '&amp;')
        .replace('<', '&lt;')
        .replace('>', '&gt;')
        .replace('"', '&quot;')
        .replace("'", '&#39;')
    )
