const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '../assets/property-inspector.js'), 'utf8');
function inspector(uuid) {
  const controls = Object.fromEntries(['infobar-background', 'album-art-2x2', 'animate-album-art', 'album-motion', 'invert-colors', 'status'].map(id => [id, { disabled: true, checked: false, value: '', textContent: '' }]));
  const sent = [];
  class Socket {
    static OPEN = 1;
    constructor(url) { this.url = url; this.readyState = 1; Socket.instance = this; }
    send(value) { sent.push(JSON.parse(value)); }
  }
  const context = vm.createContext({ WebSocket: Socket, document: { getElementById: id => controls[id] } });
  vm.runInContext(source, context);
  context.connectElgatoStreamDeckSocket(12345, uuid, 'registerPropertyInspector');
  const socket = Socket.instance;
  socket.onopen();
  assert.deepEqual(sent.shift(), { event: 'registerPropertyInspector', uuid });
  assert.deepEqual(sent.shift(), { event: 'getGlobalSettings', context: uuid });
  return { uuid, controls, sent, socket, receive: settings => socket.onmessage({ data: JSON.stringify({ event: 'didReceiveGlobalSettings', payload: { settings } }) }) };
}

const a = inspector('sd-TEST.Furumi.Keypad.0.0');
const b = inspector('sd-TEST.Furumi.Infobar.0.0');
let canonical = { future: { keep: 42 }, infobar_background: 'none' };
for (const pi of [a, b]) pi.receive(canonical);
assert.equal(a.controls['album-art-2x2'].disabled, false);
assert.equal(a.controls['animate-album-art'].disabled, true);
assert.equal(a.controls['animate-album-art'].checked, false);

a.controls['album-art-2x2'].checked = true;
a.controls['album-art-2x2'].onchange();
assert.equal(a.controls['animate-album-art'].disabled, false);
assert.equal(a.controls['album-motion'].disabled, true);
b.controls['invert-colors'].checked = true;
b.controls['invert-colors'].onchange();
for (const pi of [a, b]) {
  const message = pi.sent.shift();
  assert.equal(message.event, 'sendToPlugin');
  assert.equal(message.context, pi.uuid);
  assert.equal(message.payload.event, 'preferencesPatch');
  assert.equal(Object.keys(message.payload.patch).length, 1);
  canonical = { ...canonical, ...message.payload.patch };
  // OpenDeck broadcasts runtime setGlobalSettings to every mounted inspector.
  for (const inspector of [a, b]) inspector.receive(canonical);
}
assert.equal(canonical.album_art_2x2, true);
assert.equal(canonical.invert_colors, true);
assert.equal(canonical.future.keep, 42);
b.controls['animate-album-art'].checked = true;
b.controls['animate-album-art'].onchange();
const animation = b.sent.shift().payload.patch;
assert.deepEqual(animation, { animate_album_art: true });
canonical = { ...canonical, ...animation };
for (const pi of [a, b]) {
  pi.receive({ ...canonical, album_art_2x2: false });
  assert.equal(pi.controls['animate-album-art'].disabled, true);
  pi.receive(canonical);
  assert.equal(pi.controls['animate-album-art'].disabled, false);
  assert.equal(pi.controls['animate-album-art'].checked, true);
  assert.equal(pi.controls['album-motion'].disabled, false);
  assert.equal(pi.controls['album-motion'].value, 'bounce');
}
for (const mode of ['zoom', 'bounce']) {
  a.controls['album-motion'].value = mode;
  a.controls['album-motion'].onchange();
  const message = a.sent.shift();
  assert.deepEqual(message.payload.patch, { album_motion: mode });
  canonical = { ...canonical, ...message.payload.patch };
  for (const pi of [a, b]) {
    pi.receive({ ...canonical, animate_album_art: false });
    assert.equal(pi.controls['album-motion'].disabled, true);
    pi.receive(canonical);
    assert.equal(pi.controls['album-motion'].disabled, false);
    assert.equal(pi.controls['album-motion'].value, mode);
  }
}
a.controls['album-motion'].value = 'unknown';
a.controls['album-motion'].onchange();
assert.equal(a.sent.length, 0);
for (const mode of ['bars', 'spectrogram', 'none']) {
  a.controls['infobar-background'].value = mode;
  a.controls['infobar-background'].onchange();
  const message = a.sent.shift();
  assert.deepEqual(message.payload.patch, { infobar_background: mode });
  canonical = { ...canonical, ...message.payload.patch };
  for (const pi of [a, b]) {
    pi.receive(canonical);
    assert.equal(pi.controls['infobar-background'].value, mode);
  }
}
a.controls['infobar-background'].value = 'invalid';
a.controls['infobar-background'].onchange();
assert.equal(a.sent.length, 0, 'invalid modes must not emit patches');
for (const pi of [a, b]) {
  assert.equal(pi.controls['album-art-2x2'].checked, true);
  assert.equal(pi.controls['invert-colors'].checked, true);
  assert.equal(pi.controls.status.textContent, '');
  assert.equal(pi.sent.length, 0, 'inspectors must never rewrite global objects');
  pi.socket.onclose();
  assert.equal(pi.controls['album-motion'].disabled, true);
  assert.equal(pi.controls['animate-album-art'].disabled, true);
  assert.equal(pi.controls['invert-colors'].disabled, true);
}
console.log('Property Inspector: real script registered both contexts, emitted validated patches, and synchronized two mounted inspectors without losing unknown settings.');
