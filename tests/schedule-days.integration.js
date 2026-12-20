const assert = require('assert');
const fs = require('fs');
const path = require('path');

const appSource = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'app.js'), 'utf8');
const scheduleSource = fs.readFileSync(path.join(__dirname, '..', 'src', 'schedule.rs'), 'utf8');

// The scheduler uses Sunday as bit 0: Sun=1, Mon=2, ... Fri=32.
const dayNames = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
const businessDaysMask = 2 | 4 | 8 | 16 | 32;
const selected = dayNames.filter((_, day) => (businessDaysMask & (1 << day)) !== 0);
assert.strictEqual(businessDaysMask, 62);
assert.deepStrictEqual(selected, ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday']);

assert.match(appSource, /data-mask="62"[^>]*>Business Days \(Mon-Fri\)/);
assert.ok(appSource.includes('window.enabled = mask === -1 || mask === 127 || (mask & (1 << window.day)) !== 0'), 'business-day preset should toggle only its selected days');
assert.match(appSource, /if \(mask === 62\) return 'Mon–Fri \(Business Days\)'/);
assert.match(scheduleSource, /62 \(Mon-Fri\)/);

console.log('schedule days integration: Business Days selects Monday through Friday');
