//! Raster renderer shared by the plugin and its offline preview command.
//! Every image is authored at hardware resolution, never enlarged to fit text.
use std::io::Cursor;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::Result;
use base64::Engine as _;
use fontdue::Font;
use furumi_control_protocol::{Repeat, Role, Snapshot};
use image::{ImageFormat, Rgb, RgbImage};

use crate::icons::{self, Icon};
use crate::model::{DEVICES_PER_PAGE, Deck, Screen};
use crate::settings::InfobarBackground;

pub const KEY_SIZE: u32 = crate::canvas::KEY_PIXELS;
pub const BAR_WIDTH: u32 = 248;
pub const BAR_HEIGHT: u32 = 58;
const PROGRESS_HEIGHT: i32 = 6;
const PROGRESS_Y: i32 = BAR_HEIGHT as i32 - 4 - PROGRESS_HEIGHT;
static FONT: LazyLock<Font> = LazyLock::new(|| {
    Font::from_bytes(
        include_bytes!("../assets/DejaVuSans.ttf") as &[u8],
        fontdue::FontSettings::default(),
    )
    .expect("bundled DejaVu font")
});

struct Palette {
    background: [u8; 3],
    foreground: [u8; 3],
    accent: [u8; 3],
}

fn palette(role: Role) -> Palette {
    match role {
        Role::Active => Palette {
            background: [43, 70, 90],
            foreground: [208, 220, 227],
            accent: [129, 168, 190],
        },
        Role::Control => Palette {
            background: [82, 72, 37],
            foreground: [228, 217, 180],
            accent: [186, 167, 99],
        },
        Role::Jam => Palette {
            background: [71, 52, 81],
            foreground: [222, 208, 228],
            accent: [169, 141, 182],
        },
    }
}

fn themed_palette(role: Role, invert: bool) -> Palette {
    let mut palette = palette(role);
    if invert {
        palette.background = [0, 0, 0];
        palette.foreground = palette.accent;
    }
    palette
}

fn art_control(
    im: &mut RgbImage,
    icon: Icon,
    slot: usize,
    accent: [u8; 3],
    enabled: bool,
    invert: bool,
) {
    let near = 3;
    let far = KEY_SIZE - near - icons::COVER_GLYPH_SIZE;
    let (x, y) = match slot {
        1 => (far, near),
        4 => (near, far),
        5 => (far, far),
        _ => return,
    };
    if enabled {
        // One right triangle flush with both physical edges of this corner.
        for py in 0..40 {
            for px in 0..40 - py {
                let cx = if slot == 4 { px } else { KEY_SIZE - 1 - px };
                im.put_pixel(cx, KEY_SIZE - 1 - py, Rgb(accent));
            }
        }
    }
    let pale = [222, 229, 232];
    let dark = [20, 25, 29];
    let color = if enabled {
        dark
    } else if invert {
        accent
    } else {
        pale
    };
    let contour = if enabled { pale } else { dark };
    icons::cover_glyph(im, icon, x, y, color, contour);
}

fn rect(im: &mut RgbImage, x: i32, y: i32, w: i32, h: i32, color: [u8; 3]) {
    for py in y.max(0)..(y + h).min(im.height() as i32) {
        for px in x.max(0)..(x + w).min(im.width() as i32) {
            im.put_pixel(px as u32, py as u32, Rgb(color));
        }
    }
}

fn measure(text: &str, size: f32) -> f32 {
    text.chars()
        .map(|c| FONT.metrics(c, size).advance_width)
        .sum()
}

fn text(
    im: &mut RgbImage,
    value: &str,
    size: f32,
    x: i32,
    top: i32,
    clip: (i32, i32, i32, i32),
    color: [u8; 3],
) {
    let mut pen = x as f32;
    let baseline = top as f32 + size * 0.82;
    for ch in value.chars() {
        let glyph = FONT.lookup_glyph_index(ch);
        let m = FONT.metrics_indexed(glyph, size);
        let gx = pen.round() as i32 + m.xmin;
        pen += m.advance_width;
        if gx + m.width as i32 <= clip.0 {
            continue;
        }
        if gx >= clip.0 + clip.2 {
            break;
        }
        let (_, pixels) = FONT.rasterize_indexed(glyph, size);
        let gy = baseline.round() as i32 - m.ymin - m.height as i32;
        for yy in 0..m.height {
            for xx in 0..m.width {
                let px = gx + xx as i32;
                let py = gy + yy as i32;
                if px < clip.0
                    || py < clip.1
                    || px >= clip.0 + clip.2
                    || py >= clip.1 + clip.3
                    || px < 0
                    || py < 0
                    || px >= im.width() as i32
                    || py >= im.height() as i32
                {
                    continue;
                }
                let alpha = pixels[yy * m.width + xx] as u32;
                if alpha > 0 {
                    let old = im.get_pixel(px as u32, py as u32).0;
                    let c = std::array::from_fn(|i| {
                        ((old[i] as u32 * (255 - alpha) + color[i] as u32 * alpha) / 255) as u8
                    });
                    im.put_pixel(px as u32, py as u32, Rgb(c));
                }
            }
        }
    }
}

fn label(im: &mut RgbImage, value: &str, size: f32, top: i32, color: [u8; 3]) {
    fitted_label(im, value, size, top, color, 88.0);
}

fn fitted_label(im: &mut RgbImage, value: &str, size: f32, top: i32, color: [u8; 3], width: f32) {
    let mut value = value.to_owned();
    if measure(&value, size) > width {
        while !value.is_empty() && measure(&(value.clone() + "…"), size) > width {
            value.pop();
        }
        value.push('…');
    }
    let x = ((96.0 - measure(&value, size)) / 2.0).round() as i32;
    text(im, &value, size, x, top, (4, 0, 88, 96), color);
}

fn device_name(im: &mut RgbImage, value: &str, age: Duration, color: [u8; 3], inset: i32) {
    const SIZE: f32 = 16.0;
    let width_limit = 96 - inset * 2;
    let width = measure(value, SIZE).ceil() as i32;
    let overflow = width - width_limit;
    let x = if overflow > 0 {
        // Hold at each end long enough to read both halves of similar names.
        let speed = 20.0;
        let pause = 2.0;
        let leg = pause + f64::from(overflow) / speed;
        let phase = age.as_secs_f64() % (2.0 * leg);
        let distance = ((phase % leg - pause).max(0.0) * speed).round() as i32;
        let offset = if phase < leg {
            distance
        } else {
            overflow - distance
        };
        inset - offset
    } else {
        inset + (width_limit - width) / 2
    };
    text(im, value, SIZE, x, 68, (inset, 64, width_limit, 26), color);
}

pub fn key(
    slot: usize,
    deck: &Deck,
    snapshot: Option<&Snapshot>,
    artwork: Option<&RgbImage>,
    now: Instant,
) -> RgbImage {
    let prepared = artwork.map(|image| crate::artwork::PreparedArt::new(image.clone()));
    key_prepared(slot, deck, snapshot, prepared.as_ref(), now)
}

const SELECTED: [u8; 3] = [66, 255, 157];
const REMOVING: [u8; 3] = [255, 173, 65];
const INK: [u8; 3] = [9, 20, 26];

/// A six-pixel stroke with dark contrast on both sides. Trace the perimeter
/// clockwise from the middle of the top edge, including the rounded corners.
fn hold_frame(im: &mut RgbImage, progress: f32, color: [u8; 3]) {
    let end = (progress * 380.0).round() as u32;
    for (x, y, pixel) in im.enumerate_pixels_mut() {
        let r2 = x.abs_diff(x.clamp(14, 81)).pow(2) + y.abs_diff(y.clamp(14, 81)).pow(2);
        if !(5 * 5..=13 * 13).contains(&r2) {
            continue;
        }
        let edge = x.min(y).min(95 - x).min(95 - y);
        let distance = if y == edge {
            (x + 380 - 48) % 380
        } else if 95 - x == edge {
            47 + y
        } else if 95 - y == edge {
            142 + 95 - x
        } else {
            237 + 95 - y
        };
        *pixel = Rgb(if !(7 * 7..=12 * 12).contains(&r2) {
            INK
        } else if distance < end {
            color
        } else {
            [90, 110, 125]
        });
    }
}

fn selection_badge(im: &mut RgbImage) {
    // The atlas check is centred at (80, 13).
    for y in 0u32..=27 {
        for x in 66u32..=94 {
            let r2 = x.abs_diff(80).pow(2) + y.abs_diff(13).pow(2);
            if r2 <= 14 * 14 {
                im.put_pixel(x, y, Rgb(if r2 <= 12 * 12 { SELECTED } else { INK }));
            }
        }
    }
    icons::draw(im, Icon::Check, INK);
}

fn cover_shortcut(
    mut im: RgbImage,
    deck: &Deck,
    snapshot: Option<&Snapshot>,
    now: Instant,
) -> RgbImage {
    if snapshot.and_then(crate::picker::takeover_owner).is_none() {
        return im;
    }
    let hold = deck
        .holds
        .values()
        .find(|h| matches!(h.target, crate::picker::Target::Take { .. }));
    if hold.is_some() || deck.pending.is_some() {
        let (progress, title) = hold.map_or((1.0, "Moving…"), |h| (h.progress(now), "Play here"));
        im.fill(0);
        icons::draw(&mut im, Icon::Devices, [232, 241, 238]);
        label(&mut im, title, 15.0, 62, [232, 241, 238]);
        hold_frame(&mut im, progress, SELECTED);
    } else {
        // Keep the hint away from the centre gap and the loading spinner.
        rect(&mut im, 0, 0, 96, 20, INK);
        label(&mut im, "Hold to take", 14.0, 2, [255, 225, 148]);
    }
    im
}

pub fn key_prepared(
    slot: usize,
    deck: &Deck,
    snapshot: Option<&Snapshot>,
    artwork: Option<&crate::artwork::PreparedArt>,
    now: Instant,
) -> RgbImage {
    let invert = deck.preferences.invert_colors;
    let role = themed_palette(snapshot.map_or(Role::Active, |s| s.role), invert);
    if matches!(deck.screen, Screen::Player)
        && deck.preferences.album_art_2x2
        && crate::artwork::mosaic_slot(slot)
        && snapshot.is_some()
        && let Some(art) = artwork
    {
        let mut im = if deck.preferences.animate_album_art {
            art.moving_tile(
                slot,
                art.position(now, deck.preferences.album_motion),
                invert,
            )
        } else {
            art.static_tile(slot)
        };
        match slot {
            1 => art_control(&mut im, Icon::Previous, 1, role.accent, false, invert),
            4 => {
                let mode = snapshot.map_or(Repeat::Off, |s| s.repeat);
                let icon = if mode == Repeat::One {
                    Icon::RepeatOne
                } else {
                    Icon::Repeat
                };
                art_control(&mut im, icon, 4, role.accent, mode != Repeat::Off, invert);
            }
            5 => art_control(
                &mut im,
                Icon::Shuffle,
                5,
                role.accent,
                snapshot.is_some_and(|s| s.shuffle),
                invert,
            ),
            _ => {}
        }
        return if slot == 0 {
            cover_shortcut(im, deck, snapshot, now)
        } else {
            im
        };
    }
    if matches!(deck.screen, Screen::Player) && slot == 0 {
        if snapshot.is_some()
            && let Some(art) = artwork
        {
            return cover_shortcut(art.small().clone(), deck, snapshot, now);
        }
        let mut im = RgbImage::from_pixel(
            KEY_SIZE,
            KEY_SIZE,
            Rgb(if invert { [0, 0, 0] } else { [32, 42, 51] }),
        );
        icons::draw(&mut im, Icon::CoverFrame, [83, 100, 114]);
        let note = if deck.artwork_loading.is_some() {
            [103, 119, 132]
        } else {
            [169, 185, 198]
        };
        icons::draw(&mut im, Icon::Album, note);
        if let Some(started) = deck.artwork_loading {
            let step = (now.saturating_duration_since(started).as_millis() / 100 % 8) as usize;
            icons::corner_spinner(&mut im, step, [199, 213, 224]);
        }
        return cover_shortcut(im, deck, snapshot, now);
    }
    let remote_wait = deck.remote.waiting(snapshot);
    let (bg, fg) = match (&deck.screen, snapshot) {
        (Screen::Player, Some(_)) if slot == 2 && remote_wait => (
            if invert { [0, 0, 0] } else { [43, 48, 55] },
            [157, 169, 180],
        ),
        (Screen::Devices { .. }, _) => (
            if invert { [0, 0, 0] } else { [21, 34, 49] },
            if invert {
                role.foreground
            } else {
                [201, 213, 223]
            },
        ),
        (_, None) => (
            if invert { [0, 0, 0] } else { [32, 39, 48] },
            [125, 136, 148],
        ),
        _ => (role.background, role.foreground),
    };
    let mut im = RgbImage::from_pixel(KEY_SIZE, KEY_SIZE, Rgb(bg));
    match &deck.screen {
        Screen::Player => match slot {
            1 => icons::draw(&mut im, Icon::Previous, fg),
            2 => {
                let icon = if snapshot.is_some_and(|s| s.playing && !s.paused) {
                    Icon::Pause
                } else {
                    Icon::Play
                };
                icons::draw(&mut im, icon, fg);
                if remote_wait {
                    let started = deck.remote.started().unwrap_or(now);
                    let step =
                        (now.saturating_duration_since(started).as_millis() / 100 % 8) as usize;
                    icons::corner_spinner(&mut im, step, role.foreground);
                }
            }
            3 => icons::draw(&mut im, Icon::Next, fg),
            4 => {
                let mode = snapshot.map_or(Repeat::Off, |s| s.repeat);
                let icon = if mode == Repeat::One {
                    Icon::RepeatOne
                } else {
                    Icon::Repeat
                };
                icons::draw(&mut im, icon, fg);
                if mode != Repeat::Off {
                    icons::draw(&mut im, Icon::EnabledFrame, role.accent);
                }
            }
            5 => {
                icons::draw(&mut im, Icon::Shuffle, fg);
                if snapshot.is_some_and(|s| s.shuffle) {
                    icons::draw(&mut im, Icon::EnabledFrame, role.accent);
                }
            }
            6 | 7 => {
                let (icon, caption) = if slot == 6 {
                    (Icon::SeekBack, "−10 s")
                } else {
                    (Icon::SeekForward, "+30 s")
                };
                icons::draw(&mut im, icon, fg);
                label(&mut im, caption, 19.0, 65, fg);
            }
            _ => {}
        },
        Screen::Picker(p) => match slot {
            0..=3 => {
                if let Some(card) = p.cards.get(slot) {
                    if let Some(cover) = &card.cover {
                        im = cover.clone();
                    } else {
                        icons::draw(&mut im, Icon::Album, fg);
                        fitted_label(&mut im, &card.seed.title, 14.0, 69, fg, 72.0);
                    }
                    let pinned = slot < p.pinned;
                    if let Some(hold) = deck.track_hold(slot) {
                        hold_frame(
                            &mut im,
                            hold.progress(now),
                            if pinned { REMOVING } else { SELECTED },
                        );
                    } else if pinned {
                        hold_frame(&mut im, 1.0, SELECTED);
                    }
                    if pinned {
                        selection_badge(&mut im);
                    }
                }
            }
            4 | 5 => {
                let enabled = deck.binding(slot, snapshot) != crate::model::Binding::Disabled;
                let color = if enabled { fg } else { [90, 101, 110] };
                let (icon, caption) = if slot == 4 {
                    (Icon::Shuffle, "Reroll")
                } else {
                    (Icon::Radio, "Start")
                };
                if slot == 5
                    && let Some(radio) = &deck.radio
                {
                    icons::spinner(
                        &mut im,
                        (now.saturating_duration_since(radio.started).as_millis() / 100 % 8)
                            as usize,
                        fg,
                    );
                } else {
                    icons::draw(&mut im, icon, color);
                }
                label(&mut im, caption, 16.0, 73, color);
            }
            7 => icons::draw(&mut im, Icon::Back, fg),
            _ => {}
        },
        Screen::Functions => match slot {
            0 => {
                let liked = snapshot
                    .and_then(|s| s.track.as_ref())
                    .and_then(|t| t.liked);
                let fill = deck
                    .heart
                    .as_ref()
                    .map_or(if liked == Some(true) { 1.0 } else { 0.0 }, |h| h.fill(now));
                let color = if liked.is_some() { fg } else { [88, 101, 112] };
                if fill > 0.0 {
                    let interior = std::array::from_fn(|c| {
                        (f32::from(role.background[c]) * (1.0 - fill) + f32::from(color[c]) * fill)
                            .round() as u8
                    });
                    icons::draw(&mut im, Icon::HeartFill, interior);
                }
                icons::draw(&mut im, Icon::Heart, color);
            }
            2 => {
                if let Some(radio) = &deck.radio {
                    let step = (now.saturating_duration_since(radio.started).as_millis() / 100 % 8)
                        as usize;
                    icons::spinner(&mut im, step, fg);
                    label(&mut im, "Starting", 14.0, 73, fg);
                } else {
                    icons::draw(&mut im, Icon::Radio, fg);
                    label(&mut im, "Radio", 16.0, 73, fg);
                }
            }
            3 => icons::draw(
                &mut im,
                Icon::Sparkle,
                if matches!(
                    deck.binding(slot, snapshot),
                    crate::model::Binding::LikedRadio | crate::model::Binding::OpenPicker
                ) {
                    fg
                } else {
                    [88, 101, 112]
                },
            ),
            1 => {
                icons::draw(&mut im, Icon::Devices, fg);
                let role_label = match snapshot.map(|s| s.role) {
                    Some(Role::Active) => "ACTIVE",
                    Some(Role::Control) => "CONTROL",
                    Some(Role::Jam) => "JAM",
                    None => "OFFLINE",
                };
                label(&mut im, role_label, 14.0, 57, fg);
                label(
                    &mut im,
                    snapshot
                        .and_then(|s| s.active_device_name.as_deref())
                        .unwrap_or("Furumi"),
                    14.0,
                    77,
                    fg,
                );
            }
            7 => icons::draw(&mut im, Icon::Back, fg),
            _ => {
                im = RgbImage::from_pixel(
                    KEY_SIZE,
                    KEY_SIZE,
                    Rgb(if invert { [0, 0, 0] } else { [13, 19, 26] }),
                )
            }
        },
        Screen::Devices {
            page,
            targets,
            name_since,
        } => match slot {
            0..=5 => {
                if let Some(device) = targets.get(page * DEVICES_PER_PAGE + slot) {
                    let active = themed_palette(Role::Active, invert);
                    let color = if device.active {
                        im = RgbImage::from_pixel(KEY_SIZE, KEY_SIZE, Rgb(active.background));
                        icons::draw(&mut im, Icon::Check, active.foreground);
                        if invert {
                            icons::draw(&mut im, Icon::EnabledFrame, active.accent);
                        }
                        active.foreground
                    } else if device.can_transfer {
                        fg
                    } else {
                        let disabled = [125, 138, 151];
                        icons::draw(&mut im, Icon::Unavailable, disabled);
                        disabled
                    };
                    icons::draw(&mut im, Icon::Devices, color);
                    let name = match (device.name.trim(), device.is_self) {
                        ("", true) => "This PC",
                        ("", false) => "Device",
                        (name, _) => name,
                    };
                    if device.is_self && name != "This PC" {
                        label(&mut im, "This PC", 12.0, 53, color);
                    }
                    device_name(
                        &mut im,
                        name,
                        now.saturating_duration_since(name_since[slot]),
                        color,
                        if invert && device.active { 8 } else { 4 },
                    );
                } else {
                    im = RgbImage::from_pixel(
                        KEY_SIZE,
                        KEY_SIZE,
                        Rgb(if invert { [0, 0, 0] } else { [13, 19, 26] }),
                    );
                }
            }
            6 => {
                let pages = targets.len().div_ceil(DEVICES_PER_PAGE).max(1);
                let color = if pages > 1 { fg } else { [90, 103, 117] };
                icons::draw(&mut im, Icon::NextPage, color);
                label(&mut im, &format!("{}/{}", page + 1, pages), 14.0, 74, color);
            }
            7 => icons::draw(&mut im, Icon::Back, fg),
            _ => {}
        },
    }
    if deck.pending.is_some() {
        rect(&mut im, 0, 92, 96, 4, [80, 67, 23]);
    }
    im
}

fn duration(seconds: f64) -> String {
    let total = if seconds.is_finite() {
        seconds.max(0.0) as u64
    } else {
        0
    };
    if total >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            total / 3600,
            (total / 60) % 60,
            total % 60
        )
    } else {
        format!("{}:{:02}", total / 60, total % 60)
    }
}

pub fn metadata(snapshot: &Snapshot) -> String {
    let Some(track) = &snapshot.track else {
        return "No track".into();
    };
    let mut parts = vec![
        track.title.clone(),
        track.artist.clone(),
        track.album.clone(),
    ];
    if let Some(year) = track.year {
        parts.push(year.to_string());
    }
    parts.retain(|s| !s.trim().is_empty());
    parts.join(" · ").chars().take(1024).collect()
}

pub fn message_bar(
    message: &str,
    countdown: Option<f32>,
    role: Role,
    invert: bool,
    age: Duration,
) -> RgbImage {
    let mut im = RgbImage::from_pixel(
        BAR_WIDTH,
        BAR_HEIGHT,
        Rgb(if invert { [0, 0, 0] } else { [8, 10, 13] }),
    );
    let distance = (measure(message, 26.0) - 232.0).ceil();
    let offset = if distance > 0.0 {
        let period = distance / 35.0 + 2.0;
        (((age.as_secs_f32() % period) - 0.3).max(0.0) * 35.0).min(distance) as i32
    } else {
        0
    };
    text(
        &mut im,
        message,
        26.0,
        8 - offset,
        14,
        (8, 4, 232, 44),
        [226, 232, 238],
    );
    if let Some(left) = countdown {
        rect(
            &mut im,
            8,
            PROGRESS_Y,
            (232.0 * left.clamp(0.0, 1.0)).round() as i32,
            PROGRESS_HEIGHT,
            palette(role).accent,
        );
    }
    im
}

pub fn bar(
    deck: &Deck,
    snapshot: Option<&Snapshot>,
    since_track: Duration,
    since_snapshot: Duration,
) -> RgbImage {
    bar_with_spectrum(deck, snapshot, since_track, since_snapshot, None)
}

pub fn bar_with_spectrum(
    deck: &Deck,
    snapshot: Option<&Snapshot>,
    since_track: Duration,
    since_snapshot: Duration,
    spectrum: Option<&crate::spectrum::History>,
) -> RgbImage {
    if let Screen::Picker(p) = &deck.screen {
        let (message, age) = if !snapshot.is_some_and(|s| s.radio_picker_supported) {
            ("Update Furumi to 0.7.0-rc1 or later", since_track)
        } else if let Some((notice, since)) = &deck.notice {
            (notice.as_str(), since.elapsed())
        } else if p.loading.is_some() {
            ("Loading liked tracks…", Duration::ZERO)
        } else if deck.radio.is_some() {
            ("Starting radio…", Duration::ZERO)
        } else {
            ("Tap for title · hold to select", since_track)
        };
        return message_bar(
            message,
            None,
            snapshot.map_or(Role::Active, |s| s.role),
            deck.preferences.invert_colors,
            age.saturating_mul(3),
        );
    }
    if matches!(deck.screen, Screen::Functions) {
        let now = Instant::now();
        let age = deck
            .liked_radio
            .as_ref()
            .map(|a| now.saturating_duration_since(a.widget_since))
            .or_else(|| {
                deck.notice
                    .as_ref()
                    .map(|(_, since)| now.saturating_duration_since(*since))
            })
            .unwrap_or_default();
        let (message, countdown) = if snapshot.is_none() {
            ("Furumi offline".into(), None)
        } else if let Some(attempt) = &deck.liked_radio {
            if let crate::liked_radio::Phase::Starting { id, .. } = &attempt.phase
                && snapshot.is_some_and(|s| {
                    s.radio.request_id.as_deref() == Some(id)
                        && s.radio.state == furumi_control_protocol::RadioState::Searching
                })
            {
                ("Finding similar…".into(), None)
            } else {
                attempt.message(now)
            }
        } else if let Some((message, _)) = &deck.notice {
            (message.clone(), None)
        } else if deck.radio.is_some() {
            ("Starting radio…".into(), None)
        } else {
            ("Choose a function".into(), None)
        };
        return message_bar(
            &message,
            countdown,
            snapshot.map_or(Role::Active, |s| s.role),
            deck.preferences.invert_colors,
            age,
        );
    }
    let mut im = RgbImage::from_pixel(
        BAR_WIDTH,
        BAR_HEIGHT,
        Rgb(if deck.preferences.invert_colors {
            [0, 0, 0]
        } else {
            [8, 10, 13]
        }),
    );
    let Some(s) = snapshot else {
        text(
            &mut im,
            "Furumi offline",
            22.0,
            8,
            16,
            (8, 4, 232, 50),
            [166, 176, 190],
        );
        return im;
    };
    let mut position = s.position_secs;
    if s.playing && !s.paused {
        position += since_snapshot.as_secs_f64().min(2.0);
    }
    if s.duration_secs > 0.0 {
        position = position.min(s.duration_secs);
    }
    let elapsed = duration(position);
    let total = if s.duration_secs > 0.0 {
        duration(s.duration_secs)
    } else {
        "–:–".into()
    };
    let time_width = measure(&elapsed, 17.0).max(measure(&total, 17.0)).ceil() as i32;
    let time_x = 240 - time_width;
    let clip_width = time_x - 16;
    if let Some(spectrum) = spectrum {
        let mode = deck.preferences.infobar_background;
        // A two-pixel gap separates the base of the bars from track progress.
        let bottom = if mode == InfobarBackground::Bars {
            PROGRESS_Y - 2
        } else {
            PROGRESS_Y
        };
        spectrum.paint(
            &mut im,
            (8, 4, clip_width.max(0) as u32, (bottom - 4) as u32),
            mode,
        );
    }
    let value = if deck.pending.is_some() {
        "Transferring…".into()
    } else if let Some((notice, _)) = &deck.notice {
        notice.clone()
    } else {
        metadata(s)
    };
    let width = measure(&value, 26.0);
    let moving = width > clip_width as f32;
    let travel = width + 35.0;
    let cycle = 2.0 + travel as f64 / 25.0;
    let marquee_age = deck
        .pending
        .as_ref()
        .map(|pending| pending.started.elapsed())
        .or_else(|| deck.notice.as_ref().map(|(_, at)| at.elapsed()))
        .unwrap_or(since_track);
    let t = marquee_age.as_secs_f64() % cycle;
    let offset = if moving {
        ((t - 2.0).max(0.0) * 25.0) as i32
    } else {
        0
    };
    text(
        &mut im,
        &value,
        26.0,
        8 - offset,
        15,
        (8, 4, clip_width, 43),
        [255, 255, 255],
    );
    if moving && offset > 0 {
        text(
            &mut im,
            &value,
            26.0,
            8 - offset + travel as i32,
            15,
            (8, 4, clip_width, 43),
            [255, 255, 255],
        );
    }
    text(
        &mut im,
        &elapsed,
        17.0,
        time_x,
        6,
        (time_x, 4, time_width, 23),
        [255, 255, 255],
    );
    text(
        &mut im,
        &total,
        17.0,
        time_x,
        28,
        (time_x, 27, time_width, PROGRESS_Y - 27),
        [174, 185, 199],
    );
    rect(&mut im, 8, PROGRESS_Y, 232, PROGRESS_HEIGHT, [39, 48, 60]);
    if s.duration_secs > 0.0 {
        let width = (position / s.duration_secs).clamp(0.0, 1.0) * 232.0;
        rect(
            &mut im,
            8,
            PROGRESS_Y,
            width as i32,
            PROGRESS_HEIGHT,
            palette(s.role).accent,
        );
    }
    im
}

pub fn png(image: &RgbImage) -> Result<Vec<u8>> {
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png)?;
    Ok(bytes.into_inner())
}
pub fn data_uri(image: &RgbImage) -> Result<String> {
    Ok(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png(image)?)
    ))
}

pub fn preview_label(im: &mut RgbImage, value: &str, x: i32, y: i32, width: i32) {
    text(im, value, 14.0, x, y, (x, y, width, 24), [201, 213, 223]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::fixture;

    #[test]
    fn function_message_widget_uses_full_width_and_shrinks_only_from_right() {
        let long = "A long explanatory error message that must remain readable";
        assert_ne!(
            message_bar(long, None, Role::Active, false, Duration::ZERO),
            message_bar(long, None, Role::Active, false, Duration::from_secs(2))
        );
        let deck = Deck {
            screen: Screen::Functions,
            ..Default::default()
        };
        assert_eq!(
            bar(&deck, None, Duration::ZERO, Duration::ZERO),
            message_bar("Furumi offline", None, Role::Active, false, Duration::ZERO)
        );
        let full = message_bar(
            "Choose a function",
            Some(1.0),
            Role::Active,
            false,
            Duration::ZERO,
        );
        let half = message_bar(
            "Choose a function",
            Some(0.5),
            Role::Active,
            false,
            Duration::ZERO,
        );
        let empty = message_bar(
            "Choose a function",
            Some(0.0),
            Role::Active,
            false,
            Duration::ZERO,
        );
        assert_eq!(full.dimensions(), (248, 58));
        for y in PROGRESS_Y..PROGRESS_Y + PROGRESS_HEIGHT {
            assert_eq!(full.get_pixel(8, y as u32).0, palette(Role::Active).accent);
            assert_eq!(half.get_pixel(8, y as u32).0, palette(Role::Active).accent);
            assert_eq!(
                half.get_pixel(123, y as u32).0,
                palette(Role::Active).accent
            );
            assert_eq!(half.get_pixel(124, y as u32).0, [8, 10, 13]);
            assert_eq!(empty.get_pixel(8, y as u32).0, [8, 10, 13]);
        }
        let inverted = message_bar("Choose a function", None, Role::Jam, true, Duration::ZERO);
        assert_eq!(inverted.get_pixel(247, 57).0, [0, 0, 0]);
    }

    #[test]
    fn inverted_heart_fade_keeps_black_background_and_stable_outline_after_send() {
        let now = Instant::now();
        let mut snapshot = fixture();
        snapshot.track.as_mut().unwrap().liked = Some(true);
        let mut deck = Deck {
            screen: Screen::Functions,
            ..Default::default()
        };
        deck.preferences.invert_colors = true;
        deck.heart = Some(crate::heart::Heart {
            key: "preview-track".into(),
            liked: false,
            phase: crate::heart::Phase::Fading(now - crate::heart::REMOVE_DELAY),
        });
        let faded = key(0, &deck, Some(&snapshot), None, now);
        assert_eq!(faded.get_pixel(0, 0).0, [0, 0, 0]);
        deck.heart.as_mut().unwrap().phase = crate::heart::Phase::Waiting("like".into(), now);
        assert_eq!(key(0, &deck, Some(&snapshot), None, now), faded);
        deck.heart.as_mut().unwrap().phase = crate::heart::Phase::Confirmed(now);
        assert_eq!(key(0, &deck, Some(&snapshot), None, now), faded);
    }

    #[test]
    fn two_by_two_cover_preserves_real_gap_and_original_bindings() {
        use crate::model::Binding;
        use furumi_control_protocol::Command;
        let source = RgbImage::from_fn(226, 226, |x, y| Rgb([x as u8, y as u8, 77]));
        let prepared = crate::artwork::PreparedArt::new(source);
        let mut deck = Deck::default();
        deck.preferences.album_art_2x2 = true;
        let mut snapshot = fixture();
        snapshot.repeat = Repeat::One;
        snapshot.shuffle = true;
        let now = Instant::now();
        assert_eq!(prepared.square().dimensions(), (226, 226));
        assert_eq!(crate::artwork::ART_GAP_PX, 34);
        assert_eq!(crate::canvas::GAP_PX, 41);
        for (slot, x, y) in [(0, 0, 0), (1, 130, 0), (4, 0, 130), (5, 130, 130)] {
            let tile = key_prepared(slot, &deck, Some(&snapshot), Some(&prepared), now);
            assert_eq!(tile.dimensions(), (96, 96));
            assert_eq!(tile.get_pixel(0, 0).0, [x as u8, y as u8, 77]);
            assert_eq!(
                tile.get_pixel(40, 40).0,
                [(x + 40) as u8, (y + 40) as u8, 77]
            );
        }
        assert_eq!(
            deck.binding(1, Some(&snapshot)),
            Binding::Command(Command::Previous)
        );
        assert_eq!(
            deck.binding(4, Some(&snapshot)),
            Binding::Command(Command::CycleRepeat)
        );
        assert_eq!(
            deck.binding(5, Some(&snapshot)),
            Binding::Command(Command::ToggleShuffle)
        );
        let left = key_prepared(0, &deck, Some(&snapshot), Some(&prepared), now);
        let right = key_prepared(1, &deck, Some(&snapshot), Some(&prepared), now);
        assert_eq!(left.get_pixel(95, 0)[0], 95);
        assert_eq!(right.get_pixel(0, 0)[0], 130);
        assert_eq!(right.get_pixel(0, 0)[0] - left.get_pixel(95, 0)[0] - 1, 34);
        assert_ne!(
            key_prepared(4, &deck, Some(&snapshot), Some(&prepared), now),
            image::imageops::crop_imm(prepared.square(), 0, 130, 96, 96).to_image(),
            "repeat-one corner glyph remains visible"
        );
    }

    #[test]
    fn all_cover_pixels_clear_the_physical_gaps_controls_and_takeover_hint() {
        use crate::artwork::{COVER_SIZE, PreparedArt};
        let source = RgbImage::from_fn(COVER_SIZE, COVER_SIZE, |x, y| Rgb([x as u8, y as u8, 255]));
        let art = PreparedArt::new(source);
        let mut deck = Deck::default();
        deck.preferences.album_art_2x2 = true;
        deck.preferences.animate_album_art = true;
        let mut snapshot = crate::preview::controlled_fixture();
        snapshot.repeat = Repeat::One;
        snapshot.shuffle = true;
        let mut seen = vec![false; (COVER_SIZE * COVER_SIZE) as usize];
        for step in 0..=40 {
            let now = art.since + Duration::from_millis(step * 500);
            for slot in [0, 1, 4, 5] {
                let tile = key_prepared(slot, &deck, Some(&snapshot), Some(&art), now);
                for pixel in tile.pixels() {
                    let [x, y, marker] = pixel.0;
                    if marker == 255 && u32::from(x) < COVER_SIZE && u32::from(y) < COVER_SIZE {
                        seen[(u32::from(x) + COVER_SIZE * u32::from(y)) as usize] = true;
                    }
                }
            }
        }
        assert!(seen.into_iter().all(|visible| visible));
    }

    #[test]
    fn mosaic_controls_use_glyph_contours_and_only_enabled_corner_triangles() {
        for background in [[245, 245, 245], [8, 8, 8]] {
            for invert in [false, true] {
                let mut im = RgbImage::from_pixel(96, 96, Rgb(background));
                art_control(
                    &mut im,
                    Icon::Previous,
                    1,
                    palette(Role::Active).accent,
                    false,
                    invert,
                );
                assert!(
                    im.pixels().any(|p| p[0] < 65 && p[1] < 65 && p[2] < 65),
                    "dark contour survives light and dark covers"
                );
                let foreground = if invert {
                    palette(Role::Active).accent
                } else {
                    [222, 229, 232]
                };
                assert!(
                    im.pixels().any(|p| p
                        .0
                        .iter()
                        .zip(foreground)
                        .all(|(a, b)| a.abs_diff(b) < 20))
                );
            }
        }
        let source = RgbImage::from_pixel(384, 384, Rgb([70, 90, 110]));
        let art = crate::artwork::PreparedArt::new(source);
        let mut deck = Deck::default();
        deck.preferences.album_art_2x2 = true;
        let mut snapshot = fixture();
        snapshot.repeat = Repeat::Off;
        snapshot.shuffle = false;
        let now = Instant::now();
        for (slot, bounds) in [
            (1, (73, 2, 93, 22)),
            (4, (2, 73, 22, 93)),
            (5, (73, 73, 93, 93)),
        ] {
            let off = key_prepared(slot, &deck, Some(&snapshot), Some(&art), now);
            let mut changed = 0;
            for (x, y, pixel) in off.enumerate_pixels() {
                if pixel.0 != [70, 90, 110] {
                    changed += 1;
                    assert!(x >= bounds.0 && y >= bounds.1 && x <= bounds.2 && y <= bounds.3);
                }
            }
            assert!(changed > 20);
            assert_eq!(off.get_pixel(0, 95).0, [70, 90, 110]);
            assert_eq!(off.get_pixel(95, 95).0, [70, 90, 110]);
        }
        for role in [Role::Active, Role::Control, Role::Jam] {
            snapshot.role = role;
            snapshot.repeat = Repeat::One;
            snapshot.shuffle = true;
            let accent = palette(role).accent;
            let left = key_prepared(4, &deck, Some(&snapshot), Some(&art), now);
            let right = key_prepared(5, &deck, Some(&snapshot), Some(&art), now);
            for (x, y) in [(0, 95), (39, 95), (0, 56)] {
                assert_eq!(left.get_pixel(x, y).0, accent);
                assert_eq!(right.get_pixel(95 - x, y).0, accent);
            }
            assert_eq!(left.get_pixel(39, 75).0, [70, 90, 110]);
            assert_eq!(right.get_pixel(56, 75).0, [70, 90, 110]);
            let clean = key_prepared(0, &deck, Some(&snapshot), Some(&art), now);
            assert!(clean.pixels().all(|p| p.0 == [70, 90, 110]));
            let previous = key_prepared(1, &deck, Some(&snapshot), Some(&art), now);
            assert_eq!(previous.get_pixel(0, 0).0, [70, 90, 110]);
        }
    }

    #[test]
    fn inverted_theme_keeps_black_bases_role_icons_and_intact_artwork() {
        let now = Instant::now();
        let mut deck = Deck::default();
        deck.preferences.invert_colors = true;
        let mut snapshot = fixture();
        for role in [Role::Active, Role::Control, Role::Jam] {
            snapshot.role = role;
            for slot in 1..8 {
                let im = key(slot, &deck, Some(&snapshot), None, now);
                assert_eq!(im.get_pixel(0, 0).0, [0, 0, 0]);
                assert!(im.pixels().any(|p| p.0 == palette(role).accent));
            }
        }
        let art = RgbImage::from_pixel(96, 96, Rgb([120, 40, 190]));
        assert_eq!(key(0, &deck, Some(&snapshot), Some(&art), now), art);
        assert_eq!(key(0, &deck, None, None, now).get_pixel(0, 0).0, [0, 0, 0]);
        deck.screen = Screen::Functions;
        assert_eq!(
            key(1, &deck, Some(&snapshot), None, now).get_pixel(0, 0).0,
            [0, 0, 0]
        );
        deck.release(crate::model::Binding::Devices, Some(&snapshot));
        assert_eq!(
            key(0, &deck, Some(&snapshot), None, now).get_pixel(0, 0).0,
            [0, 0, 0]
        );
    }

    #[test]
    fn both_audio_backgrounds_are_confined_to_the_marquee() {
        let mut history = crate::spectrum::History::default();
        for sequence in 1..=232 {
            history.ingest(crate::spectrum::Frame {
                epoch: 1,
                sequence,
                bands: Some([220; 31]),
            });
        }
        let mut deck = Deck::default();
        let snapshot = fixture();
        let plain = bar(&deck, Some(&snapshot), Duration::ZERO, Duration::ZERO);
        let time_x = 240 - measure("1:23", 17.0).max(measure("4:05", 17.0)).ceil() as u32;
        for mode in [InfobarBackground::Spectrogram, InfobarBackground::Bars] {
            deck.preferences.infobar_background = mode;
            let drawn = bar_with_spectrum(
                &deck,
                Some(&snapshot),
                Duration::ZERO,
                Duration::ZERO,
                Some(&history),
            );
            assert_ne!(plain, drawn);
            for (x, y, pixel) in drawn.enumerate_pixels() {
                if x >= time_x || y >= PROGRESS_Y as u32 {
                    assert_eq!(plain.get_pixel(x, y), pixel);
                }
            }
        }
        deck.preferences.invert_colors = true;
        assert_eq!(
            bar_with_spectrum(
                &deck,
                Some(&snapshot),
                Duration::ZERO,
                Duration::ZERO,
                Some(&history)
            )
            .get_pixel(0, 0)
            .0,
            [0, 0, 0]
        );
    }

    #[test]
    fn missing_cover_is_identical_and_neutral_for_all_roles_and_offline() {
        let deck = Deck::default();
        let now = Instant::now();
        let mut snapshot = fixture();
        let neutral = key(0, &deck, None, None, now);
        assert_eq!(neutral.get_pixel(0, 0).0, [32, 42, 51]);
        for role in [Role::Active, Role::Control, Role::Jam] {
            snapshot.role = role;
            assert_eq!(key(0, &deck, Some(&snapshot), None, now), neutral);
        }
        assert!(
            neutral.pixels().any(|p| p.0 != [32, 42, 51]),
            "genuine note and thin frame remain visible"
        );
    }

    #[test]
    fn cover_loading_has_its_own_animation_without_disabling_functions_or_transport() {
        use crate::model::Binding;
        use furumi_control_protocol::Command;
        let now = Instant::now();
        let snapshot = fixture();
        let mut deck = Deck {
            artwork_loading: Some(now),
            ..Deck::default()
        };
        let a = key(0, &deck, Some(&snapshot), None, now);
        let b = key(
            0,
            &deck,
            Some(&snapshot),
            None,
            now + Duration::from_millis(100),
        );
        assert_ne!(a, b);
        assert_eq!(a.get_pixel(0, 0).0, [32, 42, 51]);
        assert_eq!(
            deck.binding(2, Some(&snapshot)),
            Binding::Command(Command::PlayPause)
        );
        assert_eq!(deck.binding(0, Some(&snapshot)), Binding::Functions);
        assert_eq!(deck.binding(0, None), Binding::Functions);
        deck.release(Binding::Functions, None);
        assert!(matches!(deck.screen, Screen::Functions));
    }

    #[test]
    fn control_pending_key_is_grey_and_only_corner_badge_animates() {
        use furumi_control_protocol::{RemoteCommand, RemoteCommandState};
        let now = Instant::now();
        let mut snapshot = fixture();
        snapshot.role = Role::Control;
        snapshot.paused = true;
        let mut deck = Deck::default();
        deck.remote.begin(&snapshot, "play".into(), now);
        let a = key(2, &deck, Some(&snapshot), None, now);
        let b = key(
            2,
            &deck,
            Some(&snapshot),
            None,
            now + Duration::from_millis(100),
        );
        assert_eq!(a.get_pixel(0, 0).0, [43, 48, 55]);
        assert_ne!(a, b);
        for y in 0..96 {
            for x in 0..96 {
                if x < 72 || y < 72 {
                    assert_eq!(a.get_pixel(x, y), b.get_pixel(x, y));
                }
            }
        }
        snapshot.remote_command = Some(RemoteCommand {
            id: 1,
            state: RemoteCommandState::Confirmed,
            error: None,
        });
        deck.remote.observe(&snapshot, now);
        let confirmed = key(2, &deck, Some(&snapshot), None, now);
        assert_eq!(
            confirmed.get_pixel(0, 0).0,
            palette(Role::Control).background
        );
        // Jam preserves its normal button, even if an unrelated gate exists.
        snapshot.role = Role::Jam;
        assert_eq!(
            key(2, &deck, Some(&snapshot), None, now).get_pixel(0, 0).0,
            palette(Role::Jam).background
        );
    }
    #[test]
    fn hardware_dimensions_and_reserved_time_region_are_stable_during_marquee() {
        let s = fixture();
        let d = Deck::default();
        let a = bar(&d, Some(&s), Duration::ZERO, Duration::ZERO);
        let b = bar(&d, Some(&s), Duration::from_secs(9), Duration::ZERO);
        assert_eq!(a.dimensions(), (248, 58));
        assert_eq!(
            key(0, &d, Some(&s), None, Instant::now()).dimensions(),
            (96, 96)
        );
        let time_x = 240 - measure("1:23", 17.0).max(measure("4:05", 17.0)).ceil() as u32;
        for y in 0..50 {
            for x in time_x..248 {
                assert_eq!(a.get_pixel(x, y), b.get_pixel(x, y));
            }
        }
        assert_ne!(a, b);
        for y in 48..54 {
            assert_eq!(a.get_pixel(8, y).0, palette(s.role).accent);
            assert_eq!(a.get_pixel(239, y).0, [39, 48, 60]);
        }
        assert_eq!(a.get_pixel(8, 47).0, [8, 10, 13]);
        assert_eq!(a.get_pixel(8, 54).0, [8, 10, 13]);
    }
    #[test]
    fn hour_long_podcast_keeps_time_inside_safe_bounds() {
        let mut s = fixture();
        s.position_secs = 5000.0;
        s.duration_secs = 10000.0;
        let a = bar(&Deck::default(), Some(&s), Duration::ZERO, Duration::ZERO);
        assert_eq!(a.dimensions(), (248, 58));
        assert_eq!(duration(5000.0), "1:23:20");
        for y in 0..58 {
            for x in 240..248 {
                assert_eq!(a.get_pixel(x, y).0, [8, 10, 13]);
            }
        }
    }

    #[test]
    fn cover_key_is_clean_and_other_keys_never_use_artwork() {
        let snapshot = fixture();
        let deck = Deck::default();
        let now = Instant::now();
        let art = RgbImage::from_fn(96, 96, |x, y| Rgb([x as u8, y as u8, 88]));
        assert_eq!(key(0, &deck, Some(&snapshot), Some(&art), now), art);
        for slot in 1..8 {
            assert_eq!(
                key(slot, &deck, Some(&snapshot), Some(&art), now),
                key(slot, &deck, Some(&snapshot), None, now)
            );
        }
    }

    #[test]
    fn enabled_frames_follow_repeat_and_shuffle_independently_in_every_role() {
        let now = Instant::now();
        let d = Deck::default();
        let mut s = fixture();
        for role in [Role::Active, Role::Control, Role::Jam] {
            s.role = role;
            let colors = palette(role);
            for repeat in [Repeat::Off, Repeat::All, Repeat::One] {
                s.repeat = repeat;
                for shuffle in [false, true] {
                    s.shuffle = shuffle;
                    for (slot, selected) in [(4, repeat != Repeat::Off), (5, shuffle)] {
                        let tile = key(slot, &d, Some(&s), None, now);
                        for inset in 0..9 {
                            let expected = if selected && (4..8).contains(&inset) {
                                colors.accent
                            } else {
                                colors.background
                            };
                            assert_eq!(tile.get_pixel(inset, 48).0, expected);
                        }
                    }
                }
            }
        }
        s.repeat = Repeat::All;
        let all = key(4, &d, Some(&s), None, now);
        s.repeat = Repeat::One;
        let one = key(4, &d, Some(&s), None, now);
        assert_ne!(
            image::imageops::crop_imm(&all, 38, 38, 20, 20).to_image(),
            image::imageops::crop_imm(&one, 38, 38, 20, 20).to_image()
        );
    }

    #[test]
    fn only_long_device_names_scroll_and_pause_at_both_ends() {
        let mut s = fixture();
        let name = "Студийный компьютер A";
        s.devices[0].name = name.into();
        let mut d = Deck::default();
        d.release(crate::model::Binding::Devices, Some(&s));
        let Screen::Devices { name_since, .. } = &d.screen else {
            unreachable!()
        };
        let start = name_since[0];
        let frame = |slot, age| {
            key(
                slot,
                &d,
                Some(&s),
                None,
                start + Duration::from_secs_f64(age),
            )
        };
        let leg = 2.0 + (measure(name, 16.0).ceil() as f64 - 88.0) / 20.0;
        let first = frame(0, 0.0);
        let last = frame(0, leg);
        assert_eq!(first, frame(0, 1.9));
        assert_ne!(first, last);
        assert_eq!(last, frame(0, leg + 1.9));
        assert_eq!(first, frame(0, 2.0 * leg));
        assert_eq!(frame(1, 0.0), frame(1, leg));
        for (x, y, p) in first.enumerate_pixels() {
            if !(4..92).contains(&x) || !(64..90).contains(&y) {
                assert_eq!(p, last.get_pixel(x, y));
            }
        }
        let mut renamed = s.clone();
        renamed.devices[0].name = name.replace('A', "B");
        let mut d2 = Deck::default();
        d2.release(crate::model::Binding::Devices, Some(&renamed));
        let Screen::Devices { name_since, .. } = &d2.screen else {
            unreachable!()
        };
        let renamed_frame = |age| {
            key(
                0,
                &d2,
                Some(&renamed),
                None,
                name_since[0] + Duration::from_secs_f64(age),
            )
        };
        assert_eq!(first, renamed_frame(0.0));
        assert_ne!(last, renamed_frame(leg + 1.0));
    }
}
