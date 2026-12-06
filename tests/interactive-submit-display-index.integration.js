const assert = require('assert');
const fs = require('fs');
const path = require('path');

const source = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'player.js'), 'utf8');
assert.match(source, /var playerDisplayIndex = null;\s*\/\/ Include the known display index in interactive data submissions\.\s*\/\/ Returns \{ok:true\} on save, \{ok:false, message, errors\} otherwise\.\s*async function submitInteractiveRecord/);
assert.match(source, /client_id: clientId \|\| PLAYER_CLIENT_ID \|\| 'unknown',\s*display_index: playerDisplayIndex != null \? playerDisplayIndex : undefined,/);
assert.match(source, /if \(myDisplay\.display_index != null && myDisplay\.display_index !== '' && Number\.isInteger\(Number\(myDisplay\.display_index\)\)\) playerDisplayIndex = Number\(myDisplay\.display_index\);/);
assert.match(source, /var index = Number\(selected\.display_index\);\s*if \(selected\.display_index != null && selected\.display_index !== '' && Number\.isInteger\(index\)\) playerDisplayIndex = index;/);
assert.match(source, /JSON\.stringify\(body\)/);
