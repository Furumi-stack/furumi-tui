# Furumi for OpenDeck / Stream Deck Neo

A native Rust plugin for **OpenDeck 2.14.2** on Windows, Linux and macOS. It
uses OpenAction's WebSocket protocol directly; no Node.js or USB access is
needed. OpenDeck owns the hardware and hosts the local settings inspector.

## Install

1. Download Furumi and the plugin ZIP for your operating system from the
   [same release](https://github.com/Furumi-stack/furumi-tui/releases).
2. Start Furumi. OpenDeck discovers the running player automatically.
3. In OpenDeck Settings, choose **Open config directory**. Extract the
   `org.furumi.opendeck.sdPlugin` folder into the `plugins` subdirectory and
   restart OpenDeck.
4. Create a **Furumi** profile. Place **Furumi cell** on each of the eight LCD
   keys and **Furumi now playing** on the Infobar.

| Release asset | Included architectures |
| --- | --- |
| `furumi-opendeck-windows-<version>.zip` | x86_64 |
| `furumi-opendeck-macos-<version>.zip` | Intel and Apple Silicon |
| `furumi-opendeck-linux-<version>.zip` | x86_64 and ARM64 (GNU) |

OpenDeck selects the executable for the current architecture through
`CodePaths` in the bundled manifest. The release's `SHA256SUMS` includes all
three plugin archives.

To build a package for your own machine, run these commands from the repository root.

```powershell
cargo build -p furumi-opendeck --release --locked
pwsh -File integrations/opendeck/package.ps1
```

The script packages the existing binary and prints the ZIP path under
`integrations/opendeck/dist/`. OpenDeck displays the version from
`integrations/opendeck/assets/manifest.json`. Keep it in sync with
`integrations/opendeck/Cargo.toml` when releasing a new plugin.
CI uses `integrations/opendeck/package_release.py` to combine the native
ZIPs for each operating system.

### Optional complete profile

Instead of dragging nine actions, close OpenDeck and generate a **new** profile:

```text
furumi-opendeck --write-profile sd-SERIAL /path/to/opendeck/config/profiles/sd-SERIAL/Furumi.json
```

Create the destination device directory first. Find the `sd-SERIAL` directory
in OpenDeck's existing `profiles` directory. The generator uses `create_new`
and refuses to overwrite an existing profile. It never edits your selected
profile or settings. Start OpenDeck and select Furumi. This is OpenDeck's JSON
profile format, not Elgato's `.streamDeckProfile` archive.

On Windows invoke the packaged target-specific `.exe` (or
`target/debug/furumi-opendeck.exe` while developing). On macOS/Linux use `./`
and the corresponding target-specific executable. Use a native OpenDeck
installation initially; sandboxed Flatpak distributions may require access to
Furumi's data directory and localhost, which is not configured by this plugin.

## Controls and screens

| Album cover / Functions | Previous track | Play / pause | Next track |
| --- | --- | --- | --- |
| Cycle repeat | Toggle shuffle | Seek −10 seconds | Seek +30 seconds |

All keys are authored at **96 × 96 px**. ACTIVE uses muted blue `#2b465a`,
CONTROL uses ochre `#524825` and JAM uses plum `#473451`. Phosphor Fill
icons use pale foregrounds on these dark backgrounds. The first key displays
the full release cover and opens Functions. A music-note icon appears when a cover
is unavailable. The Devices key inside Functions shows the role and current
audio owner.

The top row of Functions contains **Like**, **Devices**, **Radio**, and a
**sparkles** key for radio from liked tracks.
The back caret is at the bottom right. The Like key sits directly under the
album-cover key, so two taps on that physical key like the playing track.
A filled heart marks a liked track. To remove the like, tap the heart and let
the fill fade for three seconds, or tap again during the fade to remove it
immediately. Leaving Functions or changing tracks cancels a pending fade.
After Furumi saves the change, the heart shows the new state for half a second
and the deck returns to playback. The heart is dimmed for podcast episodes
and when the connected player does not supply a liked state.

Tap the sparkles to open the picker, including when playback is idle.
Enable similarity search in Furumi Settings and let the player index your music.

| Liked track | Liked track | Liked track | Liked track |
| --- | --- | --- | --- |
| Reroll | Start radio | | Back |

The top row shows up to four distinct, indexed likes, with their release covers.
Tap a cover to scroll its title and artist on the Infobar. Hold for one second
to move it into the next slot on the left. A bright green border fills as you
hold the key. It stays around each pinned track with a check mark in the
corner. Hold it again to unpin it. An amber border shows the progress of
that gesture. Reroll deals fresh tracks into the free
slots where possible. Start uses all pins equally to search and play a new
queue. Back returns to Functions. The picker requires Furumi 0.7.0-rc1 or
later. Players advertising only single-track liked radio use their two-second
preview. Earlier players show an update message when the picker opens.

In CONTROL mode, hold the **top-left key** on the player for **1.5 seconds**
to bring playback to this computer. The green frame fills around **Play here**
and **Moving…** appears until Furumi confirms the new owner. A quick tap still
opens Functions. Releasing partway through the hold cancels the transfer.
The shortcut works with either cover layout and with missing artwork.

Radio starts Furumi's similarity
radio; its key shows an animated spinner while local/federation results are
collected and the first track is prepared. It returns to the player only for a
new radio operation that Furumi reports as actually playing, never merely on
command acceptance. A failed operation leaves an English error notice. Back
remains available while radio starts. Repeat cycles Off → All → One. Enabled
Repeat and Shuffle keys have a **4 px rounded border**, inset 4 px from the
edge. Repeat One also shows a `1` inside the loop.

Devices opens a screen with six online trusted devices, a next-page key and a
back key. Each key shows the device's name at 16 px. Short names stay centered.
Long names scroll horizontally at 20 px/s and pause for two seconds at each
end. Opening a page starts each name at its beginning. The active output has
a blue background and check mark. An incompatible
target is dimmed; it cannot be selected. A press captures the device ID, so a
list update while the key is down cannot transfer to a different device.
Transfer is immediate, with no confirmation dialog. Pending transfer blocks
repeat commands, then returns to playback when Furumi reports the new owner.
That ownership report **does not prove that the remote audio engine has started**.
The local API currently acknowledges dispatch, not remote playback completion.
An explicit rejection or timeout appears temporarily in the Infobar.
Back from Devices returns to Functions. Navigation never changes the OpenDeck
profile or overwrites unrelated actions.

Each physical deck has its own navigation and pressed-key state. Leaving the
profile removes its contexts. If Furumi exits, keys turn grey and the Infobar
shows **Furumi offline**. The plugin reconnects automatically and never
replays old commands across a disconnect.

The Infobar is **248 × 58 px**, with content inset 8 px horizontally / 4 px
vertically. A 26 px metadata marquee runs on the left; elapsed time and duration
are fixed on the right, and a **6 px progress line** runs along the bottom.
Long podcast durations widen the time column instead of overlapping text.
The marquee pauses for two seconds and moves at 25 px/s. Metadata includes title,
artist, album and year. Updates are capped at 10 FPS, and unchanged key images
are not resent. Position is extrapolated only briefly between fresh snapshots.

## Preview and tests

```text
cargo run -p furumi-opendeck -- --preview integrations/opendeck/preview
cargo fmt -p furumi-opendeck -- --check
cargo check -p furumi-opendeck --all-targets
cargo test -p furumi-opendeck --all-targets
cargo clippy -p furumi-opendeck --all-targets
```

The preview command uses exactly the runtime renderer and writes native-size
buttons/Infobars, eight screen assemblies and sampled marquee frames. The synthetic
cover fixture is deliberately original and is not an included music album. Screen
assemblies are schematic; they do not claim measured millimetre positions for
the physical LCD windows. Tests include a temporary authenticated Furumi server
and a temporary OpenDeck WebSocket host, without audio, real profiles or peers.
Network sandboxes that block localhost connections must allow loopback for this
test. USB hardware and actual OpenDeck installation still require manual QA.

## Remote playback confirmation

In CONTROL mode, a pending remote playback command makes Play/Pause grey and
shows a small animated indicator in its bottom-right corner. The main glyph
continues to reflect the last confirmed playback state. Local API acceptance
means dispatch, not successful remote playback, and does not clear the indicator.

The authoritative pending state also covers commands issued through Furumi's
keyboard or another local client. While it is pending, playback commands,
including radio, are blocked on both key press and release. Navigation and
device transfer remain available. The local latch is shared by all attached
decks, preventing rapid repeated commands before the next state snapshot.

A new confirmed/failed operation, local rejection, owner change or disconnect
releases the corresponding local wait. A bounded 45-second fallback prevents a
broken acknowledgement stream from locking the plugin indefinitely. Failure
shows a short English notice. JAM behaviour is unchanged. Older local API
servers that omit `remote_command` retain their previous behaviour, without
waiting for an acknowledgement field they cannot publish. This optional field
belongs only to the local control API; no device-sync wire format was changed.

## Artwork on demand

The cover key has a neutral `#202a33` background, a thin rounded frame and an
original Phosphor Fill music-note icon when no cover is available. This is the
same in ACTIVE, CONTROL, JAM and offline mode. A separate animated loading badge
indicates an outstanding request. A successful cover is shown cleanly, without
icons, tint or labels. Pressing the key opens Functions even while artwork is
loading or missing; offline navigation is available too.

Artwork is requested only when key0 is attached to a visible Player screen,
or a visible Previous/Repeat/Shuffle key needs its part of enabled 2×2 artwork.
A background plugin, an Infobar alone and the Functions/Devices screens
do not trigger federation requests. Returning to Player or attaching the key
after a snapshot rechecks demand. Requests use the additive local API flag
`federation: true`; the existing local API request defaults to local-only when
the flag is omitted. No personal-device synchronization protocol was changed.

The request ID, artwork identity and playback generation must all match before
a reply is accepted, including A → B → A track changes. Missing artwork,
request rejection or a 35-second timeout restores the neutral key and does not
retry on each playback snapshot. Late artwork replies are ignored. Image loading
never blocks playback commands or clears a pending remote transport operation.

The preview command also writes `artwork-states.png`, showing the neutral,
loading and ready states at their native 96×96 resolution.

## Shared appearance settings

Select any Furumi action in OpenDeck to open the shared settings.
Defaults preserve the plain Infobar and single cover key:

- **Infobar background** offers **None**, **Spectrogram** and **Bars**. The
  spectrogram scrolls behind the title. Bars displays 31 fixed frequency bands
  with bass on the left and treble on the right. Both use blue and teal for the
  middle of the audio level range and amber for peaks. They follow local output
  at up to 10 Hz while the Infobar is visible. Control and Jam guests use the
  plain background. A pause freezes the picture. Stop, seek, track changes and
  output handoff clear it. Time and progress have a separate solid background.
  Switching between the two visualizations keeps the current audio history.
- **2×2 album art:** spans the left four keys while retaining their bindings.
  Previous sits at the upper right of its tile, Repeat at the lower left and
  Shuffle at the lower right. Their 19 px glyphs have a thin contrasting
  contour directly over the art. Enabled Repeat/Shuffle alone add a solid
  role-accent corner triangle; Repeat One retains its numeral. The first tile
  shows the takeover hint when available. The default static layout keeps
  the original 96 px crops starting at 0 or 130 in a 226 px square.
- **Animate album art** is available under **2×2 album art** and starts off.
  Choose an **Animation style** while it is on. The controls stay fixed.
  Turning animation off restores the static layout and remembers your style.
  - **Bounce** keeps the original animation. A 160 px cover bounces across
    the left four keys at 6 px/s horizontally and 4 px/s vertically.
  - **Zoom & pan** fills the 233 × 233 area with a 281 × 281 cover. The view
    glides between all four corners, easing into each turn. The zoom stays
    constant throughout the 40-second loop.
- **Invert colors:** black button and Infobar bases with muted blue, amber or
  purple role accents. Menus, device selection and disabled states remain
  distinct; release artwork is unchanged.

Open inspectors stay synchronized. The Rust runtime serializes settings
patches, preserving unknown global fields rather than replacing the object.
Older saved OpenDeck profiles retain their old inspector path. With OpenDeck
closed, run `furumi-opendeck --upgrade-profile /path/to/Furumi.json` to add the
common inspector without changing bindings (a backup is made). Alternatively,
reassign one existing Furumi action to expose one settings entry point.

`infobar-backgrounds.png` compares Spectrogram and Bars at native resolution for
three simulated audio samples. `appearance-options.png` shows the complete
deck. `album-2x2-layout.png` and `album-overlay-controls.png` show the cover
with physical key spacing and the different Repeat and Shuffle states.
`album-motion.png` and `album-zoom.png` sample both animations. `hold-feedback.png` shows
the takeover and radio gestures.

## Shared canvas on Neo

The eight 96 × 96 windows occupy a 507 × 233 virtual canvas. The 137 px stride
includes 41 px for each 6 mm gap between 14 mm displays. The renderer uses
one timestamp and clips layers to each visible window. The animated cover
uses the left 233 × 233 region. `shared-canvas.png` demonstrates a moving
gradient across all eight keys in the offline preview only.

[OpenAction setImage](https://openaction.amankhanna.me/api/serverbound/states.html#setimage)
addresses one action instance. The plugin skips unchanged pixels and flushes
the changed keys together over WebSocket. The
[OpenDeck device adapter](https://github.com/nekename/OpenDeck/blob/v2.14.2/src-tauri/src/elgato.rs#L30-L94)
writes each button separately, so physical refreshes can be slightly out of
step. Use slow transitions across gaps and keep critical feedback on a single
key. To time rendering and encoding without the host or hardware, run
`cargo test --release -p furumi-opendeck gradient_frame_cost -- --ignored --nocapture`.

## Compatibility and license

Verified against OpenDeck tag `v2.14.2`, commit
`3ddecc1ce8952a423916cf066724356267b97410`: `elgato.rs` handles the **Infobar**
controller via `setImage` with 248 × 58 image data. This deliberately does not
use newer Elgato SDK 3's **Neo** layout controller. Official Elgato software is
not a supported host for this version of the plugin.

All interface labels and status messages are English. Track metadata and user
device names are displayed in their original language; the embedded font covers
Latin and Cyrillic without relying on OS-installed fonts.

The plugin uses the WTFPL v2 license. Its embedded DejaVu Sans font provides
Latin and Cyrillic text on all three platforms. [Font license](assets/FONT-LICENSE.txt)

The controls use Phosphor Fill under the MIT license. The plugin embeds masks
rasterized from the original SVGs. [Phosphor icons](https://github.com/phosphor-icons/core),
[icon license](assets/PHOSPHOR-LICENSE.txt)
