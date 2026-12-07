#!/usr/bin/env node
'use strict';

// In-app server update (0.1.13-rc.3): the server restarts itself by exiting under systemd, so the page must wait for
// the new process instead of reloading blindly, and the unit/installer must allow that restart without sudo.

const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.resolve(__dirname, '..');
const app = fs.readFileSync(path.join(root, 'static/js/app.js'), 'utf8');
const installer = fs.readFileSync(path.join(root, 'static/install/screentra-cast-server-install.sh'), 'utf8');
const version = fs.readFileSync(path.join(root, 'src/version.rs'), 'utf8');

// ── the unit keeps its hardening and gains the restart-on-75 lines; no sudo path is added for it ──
// The server unit (the installer also writes the share-helper socket/service units before it).
const unitStart = installer.indexOf('[Service]\nType=simple\nUser=board');
assert(unitStart >= 0, 'server unit [Service] section not found');
const unit = installer.slice(unitStart, installer.indexOf('[Install]', unitStart));
assert(/^NoNewPrivileges=yes$/m.test(unit), 'NoNewPrivileges must stay on');
assert(/^Restart=on-failure$/m.test(unit), 'Restart=on-failure must stay');
assert(/^RestartForceExitStatus=75$/m.test(unit), 'unit must restart on exit status 75');
assert(/^SuccessExitStatus=75$/m.test(unit), 'exit status 75 is a deliberate restart, not a failure');
assert(!/sudoers\.d\/[^\n]*restart/i.test(installer), 'no sudo rule for restarting the service');
assert(/pub const RESTART_EXIT_CODE: i32 = 75;/.test(version), 'server and unit must agree on the exit status');

// ── the UI waits for the restart ──
const applyFlow = app.slice(app.indexOf('githubApplyBtn.onclick'), app.indexOf('githubRollbackBtn.dataset.wired'));
assert(applyFlow.includes('waitForServerRestart('), 'apply must wait for the server to come back');
assert(!/setTimeout\(\(\) => window\.location\.reload\(\), 4000\)/.test(applyFlow), 'no blind 4s reload after apply');
const rollbackFlow = app.slice(app.indexOf('githubRollbackBtn.onclick'), app.indexOf('githubAuto.dataset.wired'));
assert(rollbackFlow.includes('waitForServerRestart('), 'rollback must wait for the server to come back');
assert(app.includes('githubRollbackBtn.disabled = !u.rollback_available'), 'Revert is enabled only when a backup pair exists');
assert(app.includes('Rollback available:'), 'status text names the retained previous version');

const start = app.indexOf('async function waitForServerRestart');
const end = app.indexOf('\n}\n', start) + 3;
assert(start > 0 && end > start, 'waitForServerRestart not found');
const source = app.slice(start, end);

async function run(sequence, opts) {
  const messages = [];
  let calls = 0;
  const sandbox = {
    API: {
      async getVersion() {
        const step = sequence[Math.min(calls++, sequence.length - 1)];
        if (step === 'down') throw new Error('network');
        return step;
      },
    },
    Date,
    Math,
    // run the poll loop without real delays
    setTimeout: (fn) => { fn(); return 0; },
  };
  vm.createContext(sandbox);
  vm.runInContext(source + '\nthis.fn = waitForServerRestart;', sandbox);
  const result = await sandbox.fn((m) => messages.push(m), opts);
  return { result, messages, calls };
}

(async () => {
  const oldServer = { release_tag: 'v0.1.13-rc.2', git_commit: 'aaa', process_uptime_seconds: 5000, uptime_seconds: 90000 };
  const newServer = { release_tag: 'v0.1.13-rc.3', git_commit: 'bbb', process_uptime_seconds: 3, uptime_seconds: 90005 };

  // restart seen as downtime, then the new process answers
  let r = await run([oldServer, oldServer, 'down', 'down', newServer], { expectedTag: 'v0.1.13-rc.3', expectedCommit: 'bbb' });
  assert.strictEqual(r.result.ok, true);
  assert.strictEqual(r.result.running.release_tag, 'v0.1.13-rc.3');
  assert(r.messages.some((m) => /restarting/i.test(m)), 'shows the reconnect state: ' + r.messages.join(' | '));

  // a restart so quick that the poll never saw it down is still detected (tag/commit changed, uptime reset)
  r = await run([oldServer, newServer], { expectedTag: 'v0.1.13-rc.3', expectedCommit: 'bbb' });
  assert.strictEqual(r.result.ok, true);

  // the old process answering during the 2.5 s grace period must not count as "back"
  r = await run([oldServer, oldServer, oldServer, 'down', newServer], { expectedTag: 'v0.1.13-rc.3', expectedCommit: 'bbb' });
  assert.strictEqual(r.result.ok, true);
  assert.strictEqual(r.result.running.git_commit, 'bbb');

  // process uptime dropping is enough even when the machine uptime (and tag) stay the same
  r = await run([
    { release_tag: 'v0.1.13-rc.4', git_commit: 'ccc', process_uptime_seconds: 80, uptime_seconds: 90000 },
    { release_tag: 'v0.1.13-rc.4', git_commit: 'ccc', process_uptime_seconds: 2, uptime_seconds: 90008 },
  ], {});
  assert.strictEqual(r.result.ok, true);

  // a pre-rc.4 server that only reports machine uptime still works if that value drops
  r = await run([
    { release_tag: 'v0.1.13-rc.2', git_commit: 'aaa', uptime_seconds: 5000 },
    { release_tag: 'v0.1.13-rc.3', git_commit: 'bbb', uptime_seconds: 3 },
  ], { expectedTag: 'v0.1.13-rc.3', expectedCommit: 'bbb' });
  assert.strictEqual(r.result.ok, true);

  // never comes back: gives up with ok=false instead of looping forever
  let now = 0;
  const realNow = Date.now;
  Date.now = () => (now += 40000);
  try {
    r = await run([oldServer, 'down'], { timeoutMs: 120000 });
  } finally { Date.now = realNow; }
  assert.strictEqual(r.result.ok, false);

  console.log('server update restart integration tests passed');
})().catch((error) => { console.error(error); process.exit(1); });
