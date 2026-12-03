// Records tests/golden/traffic_addon_frame.json from the pre-Phase-4 core player (addon-revamp/phase3:
// static/js/player.js + static/js/traffic-runtime.js).  Run from a phase4 checkout:
//   node tests/support/traffic-addon-frame.record.js
const fs = require('fs'); const path = require('path'); const { execFileSync } = require('child_process');
const root = path.join(__dirname, '..', '..');
const lib = require('./traffic-addon-frame.lib.js');
const show = (f) => execFileSync('git', ['-C', root, 'show', 'addon-revamp/phase3:' + f], { encoding: 'utf8', maxBuffer: 64 << 20 });
const player = show('static/js/player.js').split('\n');
const find = (re, from) => { for (let i = from || 0; i < player.length; i++) if (re.test(player[i])) return i; throw new Error('not found ' + re); };
const engine = player.slice(72, 619).join('\n');           // lines 73-619: the template engine (= template-sdk.js)
const loadStart = find(/^async function ripleyLoadTrafficData\(/);
const loadEnd = find(/^}/, loadStart);
const cardStart = find(/^  } else if \(w\.widget_type === 'traffic'\) \{$/);
const cardEnd = find(/^  } else if /, cardStart + 1);
(async () => {
  const out = await lib.renderCore({
    engine,
    runtime: show('static/js/traffic-runtime.js'),
    load: player.slice(loadStart, loadEnd + 1).join('\n'),
    card: player.slice(cardStart + 1, cardEnd).join('\n'),
  });
  fs.writeFileSync(path.join(root, 'tests', 'golden', 'traffic_addon_frame.json'), JSON.stringify(out, null, 2) + '\n');
  console.log('recorded', Object.keys(out).length, 'cases');
})().catch((e) => { console.error(e.stack || e); process.exitCode = 1; });
