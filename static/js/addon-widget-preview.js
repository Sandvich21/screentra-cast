/* Test harness for the sandboxed add-on widget host (static/js/addon-widget-host.js). Not a product UI. */
(function () {
  'use strict';
  var Host = window.ScreentraAddonWidgetHost;
  var $ = function (id) { return document.getElementById(id); };
  var mounted = null;
  var TOKEN_KEY = 'signage.adminToken';   // same key the main app uses, so a login on / also works here
  var token = null;
  try { token = localStorage.getItem(TOKEN_KEY); } catch (e) { /* storage blocked */ }

  function log(line) {
    var box = $('log');
    box.textContent += new Date().toISOString().slice(11, 19) + ' ' + line + '\n';
    box.scrollTop = box.scrollHeight;
  }

  function fetchJson(url) {
    var headers = {};
    if (token) headers.Authorization = token.indexOf('Bearer ') === 0 ? token : 'Bearer ' + token;
    return fetch(url, { credentials: 'same-origin', headers: headers }).then(function (res) {
      return res.text().then(function (text) {
        var json = null;
        try { json = text ? JSON.parse(text) : null; } catch (e) { /* not json */ }
        return { status: res.status, json: json };
      });
    });
  }

  $('login').addEventListener('click', function () {
    fetch('/api/auth/login', {
      method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username: $('user').value, password: $('pass').value })
    }).then(function (res) {
      $('pass').value = '';
      if (!res.ok) { $('loginState').textContent = 'login failed (' + res.status + ')'; return; }
      return res.json().then(function (body) {
        token = body && typeof body.token === 'string' ? body.token : null;   // never logged or displayed
        try { if (token) localStorage.setItem(TOKEN_KEY, token); } catch (e) { /* storage blocked */ }
        $('loginState').textContent = token ? 'signed in' : 'login response had no token';
      });
    });
  });

  function unload() {
    if (mounted) { mounted.destroy('preview unload'); mounted = null; }
    $('stage').textContent = '';
  }

  $('unload').addEventListener('click', function () { unload(); log('unloaded by preview'); });

  $('load').addEventListener('click', function () {
    unload();
    var id = $('addon').value.trim();
    fetchJson('/api/addons/' + encodeURIComponent(id) + '/widget').then(function (res) {
      if (res.status !== 200) { log('descriptor: HTTP ' + res.status + ' ' + JSON.stringify(res.json)); return; }
      var d = res.json;
      log('descriptor: ' + d.id + ' v' + d.version + ' digest ' + d.digest.slice(0, 12) + ' components=' + d.components.map(function (c) { return c.id; }).join(',') +
        ' channels=' + d.channels.map(function (c) { return c.name + (c.granted ? '' : '(not granted)'); }).join(','));
      try {
        mounted = Host.mountWidget($('stage'), d, $('component').value.trim(), { props: { name: $('name').value } }, {
          fetchJson: fetchJson,
          onEvent: function (name, detail) { log('event ' + name + ' ' + JSON.stringify(detail)); }
        });
        var f = mounted.iframe;
        log('iframe sandbox="' + f.getAttribute('sandbox') + '" allow="' + f.getAttribute('allow') + '" src=' + f.getAttribute('src'));
      } catch (e) { log('mount failed: ' + e.message); }
    }, function (e) { log('descriptor fetch failed: ' + e.message); });
  });
})();
