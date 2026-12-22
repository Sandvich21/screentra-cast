// Headless Chrome DevTools helpers for integration tests.
// Chrome advertises the debugging port before the requested document is ready,
// and the first navigation from about:blank replaces the execution context.
// Callers wait for a loaded page, poll with a null-safe result node, and retry
// when that navigation destroys an in-flight evaluate.
'use strict';

const { spawn } = require('child_process');

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function errorText(error) {
  return String(error && error.message || error || '');
}

function isTransientCdpError(error) {
  return /Execution context was destroyed|Cannot find context with specified id|Inspected target navigated or closed|Target closed|Session closed|page did not finish loading|Cannot read properties of null \(reading 'textContent'\)/i.test(errorText(error));
}

function launchChrome(url, options) {
  const opts = options || {};
  const timeoutMs = opts.timeoutMs || 20000;
  const profile = opts.profile || ('/tmp/screentra-chrome-' + process.pid + '-' + Date.now());
  const chrome = spawn('google-chrome', [
    '--headless=new',
    '--disable-gpu',
    '--no-sandbox',
    '--remote-debugging-port=0',
    '--user-data-dir=' + profile,
    url,
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  let stderr = '';
  return new Promise((resolve, reject) => {
    let settled = false;
    const timer = setTimeout(() => finish(new Error('Chrome DevTools did not start\n' + stderr.slice(-400))), timeoutMs);
    function finish(error, value) {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (error) {
        try { chrome.kill('SIGKILL'); } catch (_e) {}
        reject(error);
        return;
      }
      resolve(value);
    }
    chrome.stderr.on('data', (chunk) => {
      stderr += chunk;
      const found = stderr.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)/);
      if (!found) return;
      finish(null, {
        chrome,
        port: found[1],
        stderr: () => stderr,
        kill() {
          try { chrome.kill('SIGKILL'); } catch (_e) {}
        },
      });
    });
    chrome.on('error', (error) => finish(error));
    chrome.on('exit', (code) => {
      if (!settled) finish(new Error('Chrome exited before DevTools started (' + code + ')\n' + stderr.slice(-400)));
    });
  });
}

async function waitForPage(port, options) {
  const opts = options || {};
  const timeoutMs = opts.timeoutMs || 10000;
  const urlIncludes = opts.urlIncludes || '';
  const started = Date.now();
  let lastList = [];
  while (Date.now() - started < timeoutMs) {
    try {
      lastList = await (await fetch('http://127.0.0.1:' + port + '/json/list')).json();
      const pages = lastList.filter((entry) => entry.type === 'page' && entry.webSocketDebuggerUrl);
      const matched = urlIncludes
        ? pages.find((entry) => entry.url && entry.url.includes(urlIncludes))
        : pages.find((entry) => entry.url && entry.url !== 'about:blank') || pages[0];
      if (matched) return matched;
    } catch (_e) {}
    await sleep(50);
  }
  throw new Error('debuggable page did not open' + (urlIncludes ? ' for ' + urlIncludes : '') + '\n' + JSON.stringify(lastList));
}

function connectCdp(wsUrl) {
  const ws = new WebSocket(wsUrl);
  let nextId = 1;
  const pending = new Map();
  const listeners = [];
  const opened = new Promise((resolve, reject) => {
    ws.addEventListener('open', resolve);
    ws.addEventListener('error', () => reject(new Error('devtools websocket failed')));
  });
  ws.addEventListener('message', (event) => {
    const message = JSON.parse(event.data);
    if (message.id && pending.has(message.id)) {
      const waiter = pending.get(message.id);
      pending.delete(message.id);
      if (message.error) waiter.reject(new Error(JSON.stringify(message.error)));
      else waiter.resolve(message.result);
      return;
    }
    listeners.forEach((listener) => listener(message));
  });
  ws.addEventListener('close', () => {
    pending.forEach((waiter) => waiter.reject(new Error('Session closed')));
    pending.clear();
  });

  const session = {
    ws,
    onMessage(listener) {
      listeners.push(listener);
      return () => {
        const index = listeners.indexOf(listener);
        if (index >= 0) listeners.splice(index, 1);
      };
    },
    async send(method, params) {
      await opened;
      const id = nextId++;
      const result = await new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        ws.send(JSON.stringify({ id, method, params: params || {} }));
      });
      return result;
    },
    async evaluate(expression, timeoutMs) {
      let timer = null;
      try {
        const result = await Promise.race([
          session.send('Runtime.evaluate', {
            expression,
            awaitPromise: true,
            returnByValue: true,
          }),
          new Promise((_, reject) => {
            timer = setTimeout(() => reject(new Error('page did not finish')), timeoutMs || 20000);
          }),
        ]);
        if (result && result.exceptionDetails) {
          const detail = result.exceptionDetails.exception && result.exceptionDetails.exception.description
            || result.exceptionDetails.text
            || JSON.stringify(result.exceptionDetails);
          throw new Error(detail);
        }
        return result && result.result ? result.result.value : undefined;
      } finally {
        if (timer) clearTimeout(timer);
      }
    },
    async waitForDocument(options) {
      const opts = options || {};
      const timeoutMs = opts.timeoutMs || 10000;
      const resultId = opts.resultId || '';
      const urlIncludes = opts.urlIncludes || '';
      const started = Date.now();
      let lastError = null;
      while (Date.now() - started < timeoutMs) {
        try {
          const ready = await session.evaluate(`(() => {
            if (document.readyState === 'loading') return false;
            if (${JSON.stringify(urlIncludes)} && String(location.href || '').indexOf(${JSON.stringify(urlIncludes)}) < 0) return false;
            if (${JSON.stringify(resultId)} && !document.getElementById(${JSON.stringify(resultId)})) return false;
            return true;
          })()`, 5000);
          if (ready) return;
        } catch (error) {
          lastError = error;
          if (!isTransientCdpError(error) && !/page did not finish/.test(errorText(error))) throw error;
        }
        await sleep(30);
      }
      throw new Error('page did not finish loading' + (lastError ? ': ' + errorText(lastError) : ''));
    },
    async navigate(url, timeoutMs) {
      await session.send('Page.enable');
      let stop = null;
      let timer = null;
      const loaded = new Promise((resolve) => {
        stop = session.onMessage((message) => {
          if (message.method === 'Page.loadEventFired') resolve();
        });
      });
      try {
        await session.send('Page.navigate', { url });
        await Promise.race([
          loaded,
          new Promise((_, reject) => {
            timer = setTimeout(() => reject(new Error('page did not finish loading')), timeoutMs || 10000);
          }),
        ]);
      } finally {
        if (timer) clearTimeout(timer);
        if (stop) stop();
      }
    },
    async pollResult(resultId, timeoutMs) {
      const id = resultId || 'result';
      return session.evaluate(`new Promise((resolve) => {
        const started = Date.now();
        const read = () => {
          const node = document.getElementById(${JSON.stringify(id)});
          const text = node ? node.textContent : '';
          if (text && text !== 'pending') { resolve(text); return; }
          if (Date.now() - started > ${Number(timeoutMs) || 20000}) { resolve(text || ''); return; }
          setTimeout(read, 30);
        };
        read();
      })`, (Number(timeoutMs) || 20000) + 2000);
    },
    close() {
      try { ws.close(); } catch (_e) {}
    },
  };
  return opened.then(() => session);
}

async function attachPage(port, options) {
  const page = await waitForPage(port, options);
  return connectCdp(page.webSocketDebuggerUrl);
}

async function chromeResult(url, options) {
  const opts = options || {};
  const resultId = opts.resultId || 'result';
  const timeoutMs = opts.timeoutMs || 40000;
  const pollTimeoutMs = opts.pollTimeoutMs || 20000;
  const launched = await launchChrome(url, { profile: opts.profile, timeoutMs: Math.min(timeoutMs, 20000) });
  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  try {
    while (Date.now() < deadline) {
      let session = null;
      try {
        session = await attachPage(launched.port, { urlIncludes: opts.urlIncludes, timeoutMs: 10000 });
        await session.send('Runtime.enable');
        await session.waitForDocument({
          resultId,
          urlIncludes: opts.urlIncludes,
          timeoutMs: 10000,
        });
        const value = await session.pollResult(resultId, Math.min(pollTimeoutMs, Math.max(1000, deadline - Date.now())));
        if (typeof value === 'string' && value && value !== 'pending') return value;
        lastError = new Error('page did not finish');
      } catch (error) {
        lastError = error;
        if (!isTransientCdpError(error) && !/page did not finish/.test(errorText(error))) throw error;
      } finally {
        if (session) session.close();
      }
      await sleep(80);
    }
    throw lastError || new Error('timed out\n' + launched.stderr().slice(-400));
  } finally {
    launched.kill();
  }
}

module.exports = {
  attachPage,
  chromeResult,
  connectCdp,
  isTransientCdpError,
  launchChrome,
  waitForPage,
};
