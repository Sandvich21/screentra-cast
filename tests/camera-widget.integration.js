const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const playerSource = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
const previewSource = fs.readFileSync(path.join(root, 'static/js/preview.js'), 'utf8');
const editorSource = fs.readFileSync(path.join(root, 'static/js/editor.js'), 'utf8');
const cachedRendererSource = fs.readFileSync(path.join(root, 'player-client/scripts/screentra-player-renderer.py'), 'utf8');
const apiSource = fs.readFileSync(path.join(root, 'src/api.rs'), 'utf8');
const middlewareSource = fs.readFileSync(path.join(root, 'src/middleware.rs'), 'utf8');
const editorApiSource = fs.readFileSync(path.join(root, 'static/js/api.js'), 'utf8');

assert.match(playerSource, /function initCameraWidgets\(widgets, root\)/);
assert.match(playerSource, /capture_enabled === true/);
assert.match(playerSource, /width: \{ ideal: 1280, max: 1280 \}/);
assert.match(playerSource, /height: \{ ideal: 720, max: 720 \}/);
assert.match(playerSource, /frameRate: \{ ideal: 30, max: 30 \}/);
assert.match(playerSource, /grayscale\(1\)/);
assert.match(playerSource, /sepia\(1\)/);
assert.match(playerSource, /hue-rotate\(300deg\)/);
assert.match(previewSource, /initCameraWidgets\(layout\.widgets\|\|\[\], stage\)/);
assert.match(editorSource, /const builtinLabels = new Map/);
assert.match(editorSource, /\.filter\(addon => builtinLabels\.get\(addon\.id\) !== addon\.name\)/);
assert.match(editorSource, /type: `addon:\$\{addon\.addon_id\}:\$\{addon\.id\}`/);
assert.match(editorSource, /filter: 'none'/);
assert.match(editorSource, /data-prop="source_type"/);
assert.match(editorSource, /USB camera/);
assert.match(editorSource, /RTSP stream/);
assert.match(editorSource, /data-prop="rtsp_url"/);
assert.match(editorSource, /data-prop="rtsp_username"/);
assert.match(editorSource, /data-prop="rtsp_password"/);
assert.match(editorSource, /placeholder="\$\{this\.esc\(passwordPlaceholder\)\}"/);
assert.match(editorSource, /data-prop="rtsp_transport"/);
assert.match(editorSource, /data-prop="rtsp_muted"/);
assert.match(editorSource, /source_type: 'usb'/);
assert.match(editorSource, /data-prop="filter"/);
assert.match(editorSource, /value="halloween"/);
assert.match(cachedRendererSource, /t==='camera'/);
assert.match(cachedRendererSource, /capture_enabled/);
assert.match(cachedRendererSource, /grayscale\(1\)/);
assert.match(cachedRendererSource, /sepia\(1\)/);
assert.match(cachedRendererSource, /hue-rotate\(300deg\)/);
assert.match(playerSource, /\/api\/layouts\/.*\/player/);
// Phase 6 (0.1.12): the legacy RTSP widget is gone everywhere: no core MJPEG route, no ffmpeg relay in the server or
// the cached renderer, no admin-token camera preview; cameras are screentra.camera add-on widgets.
assert(!fs.existsSync(path.join(root, 'addon-packages/camera-widget/manifest.json')), 'the camera-widget bundle is retired');
assert.doesNotMatch(apiSource, /async fn camera_stream_mjpeg|redact_camera_stream_sources|preserve_camera_stream_sources|camera_ffmpeg_args/);
assert.match(apiSource, /legacy_route_gone/);
assert.doesNotMatch(cachedRendererSource, /rtsp_transport|minterpolate|_serve_camera_stream|_camera_stream_command|initCachedCameraStreamWidgets/);
assert.doesNotMatch(playerSource, /previewCameraAuthToken|startAuthenticatedCameraPreview|initCameraStreamWidgets|camera-stream\.mjpeg/);
assert.doesNotMatch(previewSource, /initCameraStreamWidgets|camera-stream\.mjpeg/);
assert.match(middlewareSource, /"\/camera-stream\.mjpeg"/);
assert.match(editorApiSource, /\/api\/layouts\/\$\{id\}\/edit/);
// The dead cachedLayoutPercent helper is gone; styleFor applies the shared geometry rule itself.
assert.doesNotMatch(cachedRendererSource, /cachedLayoutPercent/);
assert.match(cachedRendererSource, /percentMode=!\[rx,ry,rw,rh\]\.every\(/);
assert.match(cachedRendererSource, /def _camera_public_layout\(layout: dict\)/);
assert.match(cachedRendererSource, /props\.pop\('stream_url', None\)/);

const context = {
  console,
  URLSearchParams,
  Date,
  Math,
  Number,
  String,
  JSON,
  encodeURIComponent,
  window: { location: { hash: '', pathname: '/preview.html', search: '?preview=1' } },
  location: { pathname: '/preview.html', search: '?preview=1' },
  document: { documentElement: {}, querySelector: () => null, getElementById: () => null },
  ripleyWeatherIconSvg: () => '<svg></svg>',
  ripleyWeatherIconDescription: () => 'sample',
};
vm.runInNewContext(playerSource, context, { filename: 'player.js' });

const widget = {
  id: 'camera-1', widget_type: 'camera', x: 0, y: 0, w: 50, h: 50, z: 1,
  props: {},
};
const placeholder = context.buildWidgetHTML(widget);
assert.match(placeholder, /data-camera-widget-id="camera-1"/);
assert.match(placeholder, /Camera preview/);
assert.match(placeholder, /capture disabled/);
assert.doesNotMatch(placeholder, /<video/);

const rtspMissing = context.buildWidgetHTML({
  ...widget,
  props: { source_type: 'rtsp', rtsp_url: 'rtsp://cam.invalid/live' },
});
assert.match(rtspMissing, /Camera unavailable/);
assert.doesNotMatch(rtspMissing, /cam\.invalid/);
assert.doesNotMatch(rtspMissing, /rtsp:\/\//);

assert.match(playerSource, /p\.source_type === 'rtsp'/);
assert.match(playerSource, /Camera unavailable/);
assert.match(cachedRendererSource, /p\.source_type==='rtsp'/);
assert.match(cachedRendererSource, /props\.pop\('rtsp_password', None\)/);
assert.doesNotMatch(placeholder, /data-camera-filter-overlay/);

const cameraMarkup = (filter) => context.buildWidgetHTML({
  ...widget,
  props: { capture_enabled: true, filter },
});
assert.match(cameraMarkup('none'), /filter:none/);
assert.match(cameraMarkup('grayscale'), /filter:grayscale\(1\)/);
assert.match(cameraMarkup('sepia'), /filter:sepia\(1\)/);
assert.match(cameraMarkup('halloween'), /filter:saturate\(1\.35\) contrast\(1\.15\) hue-rotate\(300deg\)/);
assert.match(cameraMarkup('halloween'), /data-camera-filter-overlay="halloween"/);
assert.match(cameraMarkup('not-css'), /filter:none/);
assert.doesNotMatch(cameraMarkup('not-css'), /not-css/);
// A legacy RTSP widget left in a layout renders a message, never its URL or a stream.
const streamMarkup = context.buildWidgetHTML({
  ...widget,
  _layout_id: 'layout-1',
  props: { _addon_type: 'rtsp-stream', stream_url: 'rtsps://camera.invalid/live', fit: 'contain' },
});
assert.match(streamMarkup, /data-camera-migration-error/);
assert.doesNotMatch(streamMarkup, /camera\.invalid/);
assert.doesNotMatch(streamMarkup, /rtsps?:/);
assert.doesNotMatch(streamMarkup, /camera-stream\.mjpeg/);

let captureCalls = 0;
const videoNode = {
  srcObject: null,
  setAttribute() {},
  play() { return Promise.resolve(); },
};
const rootNode = {
  querySelector(selector) {
    return selector === '[data-camera-widget-id="camera-1"]' ? videoNode : null;
  },
};
context.navigator = {
  mediaDevices: {
    getUserMedia(constraints) {
      captureCalls += 1;
      assert.strictEqual(JSON.stringify(constraints), JSON.stringify({
        video: {
          facingMode: { ideal: 'environment' },
          width: { ideal: 1280, max: 1280 },
          height: { ideal: 720, max: 720 },
          frameRate: { ideal: 30, max: 30 },
        },
        audio: false,
      }));
      return Promise.resolve({ id: 'local-camera-stream' });
    },
  },
};

context.initCameraWidgets([widget], rootNode);
assert.strictEqual(captureCalls, 0, 'camera capture must remain off by default');

context.initCameraWidgets([{ ...widget, props: { capture_enabled: true } }], rootNode);
setImmediate(() => {
  assert.strictEqual(captureCalls, 1, 'capture must require explicit opt-in');
  assert.deepStrictEqual(videoNode.srcObject, { id: 'local-camera-stream' });
  console.log('camera widget integration: contract passed');
});