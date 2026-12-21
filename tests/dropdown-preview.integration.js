// Editor Preview must load table-backed dropdown options instead of staying on Loading….
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const http = require('http');
const { spawn } = require('child_process');

const root = path.join(__dirname, '..');
const previewSrc = fs.readFileSync(path.join(root, 'static/js/preview.js'), 'utf8');
const playerSrc = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
assert.match(previewSrc, /refreshDropdowns/);
assert.match(playerSrc, /refreshDropdowns:\s*function/);
assert.match(playerSrc, /\/api\/data\/options\/preview/);

function serve() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      if (url.pathname === '/api/fonts/installed') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end('[]');
        return;
      }
      if (url.pathname === '/api/layouts/checkout/render') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({
          id: 'checkout',
          name: 'Checkout',
          canvas_orientation: 'landscape',
          widgets: [{
            id: 'laptops',
            widget_type: 'dropdown',
            x: 8, y: 16, w: 30, h: 12, z: 1,
            props: { label: 'Laptop', options_from: 'table', options_table_id: 't1', options_value_key: 'laptop_number' },
          }],
        }));
        return;
      }
      if (url.pathname === '/api/data/options/preview') {
        const auth = req.headers.authorization || '';
        if (auth !== 'Bearer preview-token') {
          res.writeHead(401, { 'Content-Type': 'application/json' });
          res.end(JSON.stringify({ error: 'auth required' }));
          return;
        }
        if (url.searchParams.get('layout_id') !== 'checkout' || url.searchParams.get('widget') !== 'laptops') {
          res.writeHead(200, { 'Content-Type': 'application/json' });
          res.end(JSON.stringify({ options: [] }));
          return;
        }
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ options: [{ value: '2', label: '2' }, { value: '3', label: 'Laptop 3' }] }));
        return;
      }
      if (url.pathname === '/api/data/options') {
        res.writeHead(401, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'player capability required' }));
        return;
      }
      const file = path.join(root, 'static', decodeURIComponent(url.pathname.replace(/^\//, '')));
      fs.readFile(file, (error, data) => {
        if (error) { res.writeHead(404); res.end(); return; }
        const type = file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html';
        res.writeHead(200, { 'Content-Type': type });
        res.end(data);
      });
    });
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

(async () => {
  const server = await serve();
  const origin = 'http://127.0.0.1:' + server.address().port;
  const url = origin + '/preview.html?layout=checkout&preview=1';
  try {
    const raw = await new Promise((resolve, reject) => {
      const chrome = spawn('google-chrome', ['--headless=new', '--disable-gpu', '--no-sandbox', '--remote-debugging-port=0', '--user-data-dir=/tmp/dropdown-preview-setup-' + process.pid, origin + '/preview.html'], { stdio: ['ignore', 'ignore', 'pipe'] });
      let stderr = '';
      const timer = setTimeout(() => { chrome.kill('SIGKILL'); reject(new Error('setup timed out\n' + stderr.slice(-400))); }, 20000);
      chrome.stderr.on('data', async (chunk) => {
        stderr += chunk;
        const found = stderr.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)/);
        if (!found || chrome.connected) return;
        chrome.connected = true;
        try {
          await new Promise((r) => setTimeout(r, 300));
          const list = await (await fetch('http://127.0.0.1:' + found[1] + '/json/list')).json();
          const pageInfo = list.find((entry) => entry.type === 'page' && entry.webSocketDebuggerUrl);
          const ws = new WebSocket(pageInfo.webSocketDebuggerUrl);
          await new Promise((ok, bad) => { ws.addEventListener('open', ok); ws.addEventListener('error', bad); });
          let nextId = 1;
          const send = (method, params) => new Promise((ok, bad) => {
            const id = nextId++;
            const onMessage = (event) => {
              const message = JSON.parse(event.data);
              if (message.id !== id) return;
              ws.removeEventListener('message', onMessage);
              if (message.error) bad(new Error(JSON.stringify(message.error)));
              else ok(message.result);
            };
            ws.addEventListener('message', onMessage);
            ws.send(JSON.stringify({ id, method, params }));
          });
          await send('Page.enable');
          await send('Runtime.evaluate', { expression: "localStorage.setItem('signage.adminToken', 'preview-token')" });
          await send('Page.navigate', { url });
          const result = await send('Runtime.evaluate', {
            awaitPromise: true,
            returnByValue: true,
            expression: `new Promise((resolve) => {
              const started = Date.now();
              const read = () => {
                const select = document.querySelector('select[data-options-from="table"]');
                const labels = select ? Array.from(select.options).map((opt) => opt.textContent) : [];
                if (select && labels.indexOf('Loading…') < 0 && labels.indexOf('Laptop 3') >= 0) {
                  resolve(JSON.stringify({ labels: labels, values: Array.from(select.options).map((opt) => opt.value) }));
                  return;
                }
                if (Date.now() - started > 8000) {
                  resolve(JSON.stringify({ error: 'dropdown stayed unloaded', labels: labels, html: document.getElementById('stage') && document.getElementById('stage').innerHTML }));
                  return;
                }
                setTimeout(read, 50);
              };
              read();
            })`,
          });
          ws.close();
          clearTimeout(timer);
          chrome.kill('SIGKILL');
          resolve(result.result && result.result.value);
        } catch (error) {
          clearTimeout(timer);
          chrome.kill('SIGKILL');
          reject(error);
        }
      });
    });
    if (typeof raw !== 'string') throw new Error('chrome returned ' + JSON.stringify(raw).slice(0, 800));
    const out = JSON.parse(raw);
    assert.ifError(out.error);
    assert.deepStrictEqual(out.values, ['', '2', '3']);
    assert.ok(out.labels.includes('— Select —'));
    assert.ok(out.labels.includes('Laptop 3'));
    console.log('dropdown-preview.integration.js: ok');
  } finally {
    server.close();
  }
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
