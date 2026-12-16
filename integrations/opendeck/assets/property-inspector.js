/* OpenDeck supplies this callback inside its local Property Inspector WebView. */
/* No remote scripts, Node runtime, filesystem reads or player credentials. */
'use strict';

let socket;
let inspectorContext;
let settings = {};

function send(event, payload) {
  if (!socket || socket.readyState !== WebSocket.OPEN) return;
  socket.send(JSON.stringify({ event, context: inspectorContext, ...(payload === undefined ? {} : { payload }) }));
}

function elements() {
  return {
    background: document.getElementById('infobar-background'),
    mosaic: document.getElementById('album-art-2x2'),
    animate: document.getElementById('animate-album-art'),
    motion: document.getElementById('album-motion'),
    invert: document.getElementById('invert-colors'),
    status: document.getElementById('status'),
  };
}

function updateArtControls(ui) {
  ui.animate.disabled = !ui.mosaic.checked;
  ui.motion.disabled = !ui.mosaic.checked || !ui.animate.checked;
}

function showSettings() {
  const ui = elements();
  ui.background.value = ['none', 'spectrogram', 'bars'].includes(settings.infobar_background) ? settings.infobar_background : 'none';
  ui.mosaic.checked = settings.album_art_2x2 === true;
  ui.animate.checked = settings.animate_album_art === true;
  ui.motion.value = settings.album_motion === 'zoom' ? 'zoom' : 'bounce';
  updateArtControls(ui);
  ui.invert.checked = settings.invert_colors === true;
  for (const control of [ui.background, ui.mosaic, ui.invert]) control.disabled = false;
}

function change(field, value) {
  if (field === 'infobar_background' && !['none', 'spectrogram', 'bars'].includes(value)) return;
  if (field === 'album_motion' && !['bounce', 'zoom'].includes(value)) return;
  // The native runtime is the single writer. A patch cannot clobber another
  // inspector's fields or settings owned by a newer version of the plugin.
  send('sendToPlugin', { event: 'preferencesPatch', patch: { [field]: value } });
  elements().status.textContent = 'Saving…';
}

function connectElgatoStreamDeckSocket(port, uuid, registerEvent) {
  inspectorContext = uuid;
  socket = new WebSocket('ws://127.0.0.1:' + port);
  socket.onopen = () => {
    socket.send(JSON.stringify({ event: registerEvent, uuid }));
    send('getGlobalSettings');
  };
  socket.onmessage = message => {
    let event;
    try { event = JSON.parse(message.data); } catch { return; }
    if (event.event !== 'didReceiveGlobalSettings' &&
        !(event.event === 'sendToPropertyInspector' && event.payload?.event === 'preferencesState')) return;
    const received = event.payload && event.payload.settings;
    settings = received && typeof received === 'object' && !Array.isArray(received) ? { ...received } : {};
    elements().status.textContent = '';
    showSettings();
  };
  socket.onclose = () => {
    const ui = elements();
    for (const control of [ui.background, ui.mosaic, ui.animate, ui.motion, ui.invert]) control.disabled = true;
    ui.status.textContent = 'OpenDeck disconnected';
  };
  const ui = elements();
  ui.background.onchange = () => change('infobar_background', ui.background.value);
  ui.mosaic.onchange = () => {
    updateArtControls(ui);
    change('album_art_2x2', ui.mosaic.checked);
  };
  ui.animate.onchange = () => {
    updateArtControls(ui);
    change('animate_album_art', ui.animate.checked);
  };
  ui.motion.onchange = () => change('album_motion', ui.motion.value);
  ui.invert.onchange = () => change('invert_colors', ui.invert.checked);
}
