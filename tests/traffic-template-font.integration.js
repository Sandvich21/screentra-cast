// The template engine writes `font_family` into text / variable_text element styles when it is set and safe
// (it never did before: such text fell back to the browser's default serif).  Unset => unchanged markup (the
// byte-parity golden in traffic-addon-frame.integration.js covers that).
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const src = fs.readFileSync(path.join(__dirname, '..', 'addon-packages', 'screentra-traffic', 'package', 'web', 'template-sdk.js'), 'utf8');
const ctx = { console, Math, Number, String, JSON, Object, Array, Intl, Date, encodeURIComponent, isFinite, parseFloat, parseInt, Promise, Error, setTimeout() {}, setInterval() { return 1; } };
ctx.window = ctx; ctx.document = { getElementById: () => null, querySelector: () => null, documentElement: { dataset: {}, clientWidth: 960 } };
vm.createContext(ctx); vm.runInContext(src, ctx);
const render = (props, type) => ctx.ripleyTemplateElementsHTML({ template_width: 320, template_height: 100, template_elements: [{ type, x: 0, y: 0, width: 300, height: 40, z: 1, props: Object.assign({ text: 'Hi', variable_source: 'traffic', variable_key: 'traffic_summary' }, props) }] });
const FF = "system-ui, -apple-system, 'Segoe UI', Roboto, sans-serif";
for (const type of ['text', 'variable_text']) {
  const html = render({ font_family: FF }, type);
  assert(/style="[^"]*font-family:system-ui, -apple-system, (&#39;|&#039;|')Segoe UI(&#39;|&#039;|'), Roboto, sans-serif;/.test(html), type + ': font-family written: ' + html.slice(0, 400));
  assert(/font-family:[^"]*;color:/.test(html), 'before the colour, inside the element style');
  assert(!/font-family/.test(render({}, type)), type + ': nothing written when unset');
  assert(/font-family:Roboto, sans-serif;/.test(render({ fontFamily: 'Roboto, sans-serif' }, type)), 'camelCase alias');
  for (const bad of ['x;background:url(//evil)', 'a{b}', '"><script>', 'x'.repeat(200), 'a\nb']) {
    assert(!/font-family/.test(render({ font_family: bad }, type)), type + ': unsafe value is dropped: ' + JSON.stringify(bad.slice(0, 20)));
  }
}
console.log('traffic template font-family ok');
