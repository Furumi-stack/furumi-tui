# Embedded Phosphor icon atlas

The Rust runtime decodes `phosphor-atlas.png` once and uses its alpha channel
as colourable masks. It does not require Node, an SVG parser, system icons or
network access.

- `phosphor-fill/`: unmodified original SVGs from the official
  [Phosphor core repository](https://github.com/phosphor-icons/core/tree/main/assets/fill).
- `phosphor-regular/heart.svg`: the matching outline for the Like key. Its
  silhouette aligns with the filled heart throughout the removal animation.
- `phosphor-atlas.svg`: editable named elements at their production placement.
- `phosphor-atlas.json`: tile names, offsets, source URLs and original SHA-256.
- `../PHOSPHOR-LICENSE.txt`: unmodified MIT license for the source icons.
- `build-atlas.cjs`: optional authoring script, using **`@resvg/resvg-js` 2.6.2**.
  That package is required only to regenerate the assets, not to build or run
  the Rust plugin.

Every tile is 96×96 pixels. Main glyph viewport: 56×56 centered at (48,48).
Seek viewport: 48×48 centered at (48,34). Radio/devices: 48×48 at (48,32).
Back: 36×36 caret-left at (48,48). Next page: 28×28 caret-right at (48,39).
Check/unavailable: 20×20 at (80,13). Spinner-gap: eight 45° rotations of the
original 48×48 Fill icon centered at (48,32).

The missing-cover `Album` mask uses the original **music-note-simple-fill**
glyph. Its neutral frame is a separate 2 px `CoverFrame` mask. The loading badge
uses the same authentic Phosphor spinner as the transport acknowledgement UI.

`EnabledFrame` is the only custom shape: a rounded 4px outline inset 4px from
every tile edge. Its outside corner radius is 10 px (centerline SVG radius 8 px).
The frame is an independent mask; the renderer chooses its colour and whether
it is shown. Phosphor glyph paths have not been redrawn or simplified.

## Regenerate

Install the pinned rasterizer in a separate authoring directory and make it
available through Node's standard `NODE_PATH`. From the repository root, using
PowerShell 7 on Windows, macOS or Linux:

```powershell
npm install --prefix ./output/icon-authoring --no-audit --no-fund @resvg/resvg-js@2.6.2
$env:NODE_PATH = (Resolve-Path ./output/icon-authoring/node_modules).Path
node ./integrations/opendeck/assets/icons/build-atlas.cjs
```

The script validates that every mask is nonempty, every spinner frame leaves
the label area clear, and the enabled frame retains its full four-pixel inset.
It writes the PNG, named SVG, JSON metadata and host launcher icon. Regeneration
with version 2.6.2 was checked to produce identical SHA-256 hashes for all four
outputs. Individual original SVG hashes are recorded in the generated JSON.
