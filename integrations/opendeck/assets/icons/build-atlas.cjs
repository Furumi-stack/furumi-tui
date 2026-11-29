// Authoring tool only. The compiled Rust plugin has no SVG or Node dependency.
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { Resvg } = require('@resvg/resvg-js');

const tileSize = 96;
const columns = 8;
const atlasWidth = 768;
const atlasHeight = 384;

// Enum order in src/icons.rs and atlas order must remain identical.
// Columns: name, Phosphor source name, viewport size, centre x, centre y.
const specs = [
  ['Previous', 'skip-back', 56, 48, 48],
  ['Play', 'play', 56, 48, 48],
  ['Pause', 'pause', 56, 48, 48],
  ['Next', 'skip-forward', 56, 48, 48],
  ['Repeat', 'repeat', 56, 48, 48],
  ['RepeatOne', 'repeat-once', 56, 48, 48],
  ['Shuffle', 'shuffle', 56, 48, 48],
  ['Back', 'caret-left', 36, 48, 48],
  ['SeekBack', 'rewind', 48, 48, 34],
  ['SeekForward', 'fast-forward', 48, 48, 34],
  ['Radio', 'radio', 48, 48, 32],
  ['Devices', 'devices', 48, 48, 32],
  ['NextPage', 'caret-right', 28, 48, 39],
  ['Album', 'music-note-simple', 56, 48, 48],
  ['Check', 'check', 20, 80, 13],
  ['Unavailable', 'prohibit', 20, 80, 13],
  ['Heart', 'heart', 56, 48, 48, 'regular'],
  ['HeartFill', 'heart', 56, 48, 48],
  ['Sparkle', 'sparkle', 56, 48, 48],
  ['CoverFrame', null, 0, 0, 0],
  ['EnabledFrame', null, 0, 0, 0],
];

function glyph(name, size, centreX, centreY, weight = 'fill') {
  const filename = path.join(__dirname, `phosphor-${weight}`, `${name}.svg`);
  const original = fs.readFileSync(filename, 'utf8');

  // Preserve the official paths. Only set viewport, placement and colour.
  return original.replace(/<svg\b([^>]*)>/, (_, attributes) => {
    const retained = attributes.replace(
      /\s(?:width|height|x|y|color)="[^"]*"/g,
      '',
    );
    const x = centreX - size / 2;
    const y = centreY - size / 2;
    return `<svg${retained} width="${size}" height="${size}" x="${x}" y="${y}" color="white">`;
  });
}

const tiles = specs.map(([id, name, size, centreX, centreY, weight]) => ({
  id,
  // The frame is custom: 4 px outside inset, 4 px stroke, outside radius 10 px.
  content: name
    ? glyph(name, size, centreX, centreY, weight)
    : id === 'CoverFrame'
      ? '<rect x="5" y="5" width="86" height="86" rx="9" fill="none" stroke="white" stroke-width="2"/>'
      : '<rect x="6" y="6" width="84" height="84" rx="8" fill="none" stroke="white" stroke-width="4"/>',
}));

for (let step = 0; step < 8; step++) {
  tiles.push({
    id: `Spinner${step}`,
    content: `<g transform="rotate(${step * 45} 48 32)">${glyph('spinner-gap', 48, 48, 32)}</g>`,
  });
}

let svg = [
  '<svg xmlns="http://www.w3.org/2000/svg" width="768" height="384" viewBox="0 0 768 384">',
  '<title>Furumi / Phosphor alpha atlas</title>',
  '<desc>96px cells, eight columns. White alpha masks recoloured by the Rust renderer. Original Phosphor Fill and Regular SVG geometry. Custom frames.</desc>',
].join('');
const metadata = [];

tiles.forEach((tile, index) => {
  const x = (index % columns) * tileSize;
  const y = Math.floor(index / columns) * tileSize;
  svg += `<svg id="${tile.id}" x="${x}" y="${y}" width="96" height="96" viewBox="0 0 96 96">${tile.content}</svg>`;
  metadata.push({ name: tile.id, index, x, y, width: tileSize, height: tileSize });
});
svg += '</svg>';

const raster = new Resvg(svg).render();
if (raster.width !== atlasWidth || raster.height !== atlasHeight) {
  throw new Error('Unexpected atlas dimensions');
}

// Cache pixels once: the renderer's getter creates a fresh buffer each time.
const pixels = raster.pixels;
const alpha = (x, y) => pixels[(y * raster.width + x) * 4 + 3];

for (const tile of metadata) {
  let visible = 0;
  for (let y = 0; y < tileSize; y++) {
    for (let x = 0; x < tileSize; x++) {
      if (alpha(tile.x + x, tile.y + y)) visible++;
    }
  }
  if (!visible) throw new Error(`Empty mask: ${tile.name}`);

  if (tile.name.startsWith('Spinner')) {
    for (let y = 68; y < tileSize; y++) {
      for (let x = 0; x < tileSize; x++) {
        if (alpha(tile.x + x, tile.y + y)) {
          throw new Error('Spinner overlaps label');
        }
      }
    }
  }
}

const frame = metadata.find(tile => tile.name === 'EnabledFrame');
for (let position = 0; position < tileSize; position++) {
  for (let inset = 0; inset < 4; inset++) {
    const top = alpha(frame.x + position, frame.y + inset);
    const bottom = alpha(frame.x + position, frame.y + 95 - inset);
    const left = alpha(frame.x + inset, frame.y + position);
    const right = alpha(frame.x + 95 - inset, frame.y + position);
    if (top || bottom || left || right) {
      throw new Error('Enabled frame violates 4px full inset');
    }
  }
}

const sources = ['fill', 'regular'].flatMap(weight => {
  const directory = `phosphor-${weight}`;
  const files = fs.readdirSync(path.join(__dirname, directory))
    .filter(name => name.endsWith('.svg'))
    .sort();
  return files.map(filename => {
    const file = `${directory}/${filename}`;
    const upstream = weight === 'regular' ? filename : filename.replace('.svg', '-fill.svg');
    return {
      file,
      url: `https://raw.githubusercontent.com/phosphor-icons/core/main/assets/${weight}/${upstream}`,
      sha256: crypto.createHash('sha256').update(fs.readFileSync(path.join(__dirname, file))).digest('hex'),
    };
  });
});

const atlasMetadata = {
  width: atlasWidth,
  height: atlasHeight,
  tile_size: tileSize,
  columns,
  icons: metadata,
  sources,
  license: 'MIT',
  license_file: '../PHOSPHOR-LICENSE.txt',
};

fs.writeFileSync(path.join(__dirname, 'phosphor-atlas.svg'), svg + '\n');
fs.writeFileSync(path.join(__dirname, 'phosphor-atlas.png'), raster.asPng());
fs.writeFileSync(
  path.join(__dirname, 'phosphor-atlas.json'),
  JSON.stringify(atlasMetadata, null, 2) + '\n',
);

// The host-side launcher icon uses the same genuine Phosphor Play glyph.
const launcherGlyph = glyph('play', 56, 48, 48).replace(
  'color="white"',
  'color="#d0dce3"',
);
const launcher = [
  '<svg xmlns="http://www.w3.org/2000/svg" width="96" height="96" viewBox="0 0 96 96">',
  '<rect width="96" height="96" rx="12" fill="#2b465a"/>',
  `<g color="#d0dce3">${launcherGlyph}</g></svg>\n`,
].join('');
fs.writeFileSync(path.join(__dirname, '../icon.svg'), launcher);

console.log(`Generated ${tiles.length} named masks, 768×384 transparent atlas and host icon.`);
