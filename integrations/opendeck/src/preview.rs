use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use furumi_control_protocol::{
    API_VERSION, Device, Radio, RemoteCommand, RemoteCommandState, Repeat, Role, Snapshot, Track,
};
use image::{Rgb, RgbImage};

use crate::model::{Binding, Deck, Screen};
use crate::{canvas, render};

const PANEL_WIDTH: u32 = 64 + canvas::WIDTH;
const PANEL_HEIGHT: u32 = 343;
const BAR_Y: i64 = 273;

pub fn fixture() -> Snapshot {
    let devices = [
        ("self", "This PC"),
        ("laptop", "Laptop"),
        ("studio", "Studio"),
        ("lounge", "Living room speakers"),
        ("mac", "MacBook"),
    ]
    .into_iter()
    .map(|(id, name)| Device {
        id: id.into(),
        name: name.into(),
        is_self: id == "self",
        active: id == "self",
        online: true,
        can_transfer: true,
        unavailable_reason: None,
    })
    .collect();
    Snapshot {
        api_version: API_VERSION,
        revision: 1,
        updated_at_ms: 0,
        role: Role::Active,
        self_device_id: "self".into(),
        active_device_id: Some("self".into()),
        active_device_name: Some("This PC".into()),
        playing: true,
        paused: false,
        position_secs: 83.0,
        duration_secs: 245.0,
        volume: 70,
        shuffle: false,
        repeat: Repeat::Off,
        radio: Radio::default(),
        remote_command: Some(Default::default()),
        spectrum_supported: false,
        liked_radio_supported: true,
        radio_picker_supported: true,
        track: Some(Track {
            key: "preview-track".into(),
            title: "Midnight City".into(),
            artist: "M83".into(),
            album: "Hurry Up, We're Dreaming".into(),
            year: Some(2011),
            artwork_id: None,
            liked: Some(false),
        }),
        devices,
    }
}

pub fn controlled_fixture() -> Snapshot {
    let mut snapshot = fixture();
    snapshot.role = Role::Control;
    snapshot.active_device_id = Some("laptop".into());
    snapshot.active_device_name = Some("Laptop".into());
    for device in &mut snapshot.devices {
        device.active = device.id == "laptop";
    }
    snapshot
}

/// Offline examples at device resolution. Each pair receives identical band frames.
fn infobar_backgrounds(directory: &Path) -> Result<()> {
    use crate::settings::InfobarBackground;
    use crate::spectrum::{Frame, History};
    let snapshot = fixture();
    let mut deck = Deck::default();
    let modes = [
        ("Spectrogram", InfobarBackground::Spectrogram),
        ("Bars", InfobarBackground::Bars),
    ];
    let cases = [
        ("Quiet passage", 14usize, 85.0),
        ("Bass hit", 6, 242.0),
        ("Treble hit", 24, 242.0),
    ];
    let mut sheet = RgbImage::from_pixel(2 * render::BAR_WIDTH + 36, 296, Rgb([24, 27, 32]));
    for (column, (label, _)) in modes.iter().enumerate() {
        let x = 12 + column as i32 * (render::BAR_WIDTH as i32 + 12);
        render::preview_label(&mut sheet, label, x, 8, render::BAR_WIDTH as i32);
    }
    for (row, (label, center, amplitude)) in cases.into_iter().enumerate() {
        let mut history = History::default();
        for sequence in 1..=232 {
            let phase = ((sequence + 8) % 12) as f32;
            let pulse = (-phase / 4.5).exp();
            let bands = std::array::from_fn(|band: usize| {
                let distance = band.abs_diff(center) as f32 / 3.1;
                let emphasis = (-0.5 * distance.powi(2)).exp();
                let texture = ((band as f32 * 0.94 + sequence as f32 * 0.12).sin() + 1.0) * 0.09;
                (amplitude * (0.09 + texture + emphasis * (0.2 + 0.64 * pulse))).min(255.0) as u8
            });
            history.ingest(Frame {
                epoch: 1,
                sequence,
                bands: Some(bands),
            });
        }
        let y = 32 + row as i32 * 88;
        render::preview_label(&mut sheet, label, 12, y, 240);
        for (column, (_, mode)) in modes.iter().enumerate() {
            deck.preferences.infobar_background = *mode;
            let frame = render::bar_with_spectrum(
                &deck,
                Some(&snapshot),
                Duration::ZERO,
                Duration::ZERO,
                Some(&history),
            );
            let x = 12 + column as i64 * (i64::from(render::BAR_WIDTH) + 12);
            image::imageops::overlay(&mut sheet, &frame, x, i64::from(y + 20));
        }
    }
    sheet.save(directory.join("infobar-backgrounds.png"))?;
    Ok(())
}

fn appearance(directory: &Path, artwork: &crate::artwork::PreparedArt) -> Result<()> {
    use crate::settings::InfobarBackground;
    let mut history = crate::spectrum::History::default();
    for sequence in 1..=232 {
        let bands = std::array::from_fn(|band| {
            let t = sequence as f32 * 0.075;
            let frequency = band as f32 * 0.31;
            ((t.sin() * frequency.cos() * 0.5 + 0.5) * 210.0) as u8
        });
        history.ingest(crate::spectrum::Frame {
            epoch: 1,
            sequence,
            bands: Some(bands),
        });
    }
    let mut sheet = RgbImage::from_pixel(
        PANEL_WIDTH * 2 + 48,
        (PANEL_HEIGHT + 44) * 4 + 10,
        Rgb([24, 27, 32]),
    );
    let labels = [
        "Default / plain Infobar",
        "2x2 art / 41px physical gaps",
        "Inverted Active / fixture spectrum",
        "Animated 2x2 / inverted / fixture bars",
        "Inverted Control / no local spectrum",
        "Inverted Jam host / fixture spectrum",
        "Inverted Functions",
        "Inverted Devices",
    ];
    let now = artwork.since;
    for (index, label) in labels.into_iter().enumerate() {
        let mut snapshot = if index == 4 {
            controlled_fixture()
        } else {
            fixture()
        };
        snapshot.spectrum_supported = true;
        snapshot.repeat = Repeat::One;
        snapshot.shuffle = true;
        let mut deck = Deck::default();
        deck.preferences.album_art_2x2 = matches!(index, 1 | 3);
        deck.preferences.animate_album_art = index == 3;
        deck.preferences.invert_colors = index >= 2;
        if matches!(index, 2 | 5) {
            deck.preferences.infobar_background = InfobarBackground::Spectrogram;
        } else if index == 3 {
            deck.preferences.infobar_background = InfobarBackground::Bars;
        }
        if index == 5 {
            snapshot.role = Role::Jam;
        }
        if index == 6 {
            deck.screen = Screen::Functions;
        }
        if index == 7 {
            deck.release(Binding::Devices, Some(&snapshot));
        }
        let mut panel = RgbImage::from_pixel(PANEL_WIDTH, PANEL_HEIGHT, Rgb([218, 221, 224]));
        for slot in 0..8 {
            let key = render::key_prepared(slot, &deck, Some(&snapshot), Some(artwork), now);
            let (x, y) = canvas::origin(slot);
            image::imageops::overlay(&mut panel, &key, i64::from(32 + x), i64::from(16 + y));
            key.save(directory.join(format!("appearance-{index}-key-{slot}.png")))?;
        }
        let bar = render::bar_with_spectrum(
            &deck,
            Some(&snapshot),
            Duration::ZERO,
            Duration::ZERO,
            Some(&history),
        );
        bar.save(directory.join(format!("appearance-{index}-infobar.png")))?;
        image::imageops::overlay(&mut panel, &bar, i64::from((PANEL_WIDTH - 248) / 2), BAR_Y);
        let x = 16 + (index % 2) as i64 * i64::from(PANEL_WIDTH + 16);
        let y = 10 + (index / 2) as i64 * i64::from(PANEL_HEIGHT + 44);
        render::preview_label(&mut sheet, label, x as i32, y as i32, PANEL_WIDTH as i32);
        image::imageops::overlay(&mut sheet, &panel, x, y + 24);
    }
    sheet.save(directory.join("appearance-options.png"))?;
    use crate::settings::AlbumMotion;
    let mosaic = |snapshot: &Snapshot, at, motion: Option<AlbumMotion>| {
        let mut deck = Deck::default();
        deck.preferences.album_art_2x2 = true;
        deck.preferences.animate_album_art = motion.is_some();
        deck.preferences.album_motion = motion.unwrap_or_default();
        let mut panel = RgbImage::from_pixel(canvas::HEIGHT, canvas::HEIGHT, Rgb([218, 221, 224]));
        for slot in [0, 1, 4, 5] {
            let key = render::key_prepared(slot, &deck, Some(snapshot), Some(artwork), at);
            let (x, y) = canvas::origin(slot);
            image::imageops::overlay(&mut panel, &key, i64::from(x), i64::from(y));
        }
        panel
    };
    mosaic(&fixture(), now, None).save(directory.join("album-2x2-layout.png"))?;
    for (style, seconds, name) in [
        (AlbumMotion::Bounce, [0, 6, 12, 18], "album-motion.png"),
        (AlbumMotion::Zoom, [0, 10, 20, 30], "album-zoom.png"),
    ] {
        let mut motion = RgbImage::from_pixel(4 * 249 + 16, 281, Rgb([24, 27, 32]));
        for (index, seconds) in seconds.into_iter().enumerate() {
            let x = 16 + index as i64 * 249;
            render::preview_label(&mut motion, &format!("{seconds} s"), x as i32, 8, 233);
            image::imageops::overlay(
                &mut motion,
                &mosaic(&fixture(), now + Duration::from_secs(seconds), Some(style)),
                x,
                32,
            );
        }
        motion.save(directory.join(name))?;
    }
    let mut comparison = RgbImage::from_pixel(233 * 3 + 64, 273, Rgb([24, 27, 32]));
    for (index, label) in ["Both off", "Repeat One enabled", "Shuffle enabled"]
        .into_iter()
        .enumerate()
    {
        let mut snapshot = fixture();
        snapshot.repeat = if index == 1 { Repeat::One } else { Repeat::Off };
        snapshot.shuffle = index == 2;
        let x = 16 + index as i64 * 249;
        render::preview_label(&mut comparison, label, x as i32, 8, 233);
        image::imageops::overlay(&mut comparison, &mosaic(&snapshot, now, None), x, 32);
    }
    comparison.save(directory.join("album-overlay-controls.png"))?;
    Ok(())
}

fn hold_examples(directory: &Path, art: &crate::artwork::PreparedArt) -> Result<()> {
    use crate::picker::{Card, Picker};
    let now = art.since;
    let snapshot = controlled_fixture();
    let mut sheet = RgbImage::from_pixel(576, 284, Rgb([24, 27, 32]));
    let mut deck = Deck::default();
    render::preview_label(&mut sheet, "CONTROL / hold to play here", 16, 8, 540);
    render::preview_label(&mut sheet, "Radio / pin and unpin", 16, 148, 540);
    for (column, ms) in [0, 300, 750, 1200, 1500].into_iter().enumerate() {
        if column == 1 {
            deck.capture_hold("cover", &Binding::Functions, Some(&snapshot), now);
        }
        let at = now + Duration::from_millis(ms);
        if at >= now + crate::picker::TAKE_TIME {
            deck.holds.clear();
            deck.pending = Some(crate::model::PendingTransfer {
                request_id: "preview".into(),
                device_id: snapshot.self_device_id.clone(),
                started: at,
            });
        }
        let key = render::key_prepared(0, &deck, Some(&snapshot), Some(art), at);
        image::imageops::overlay(&mut sheet, &key, 16 + column as i64 * 112, 32);
    }
    let card = Card {
        seed: furumi_control_protocol::LikedRadioSeed {
            key: "seed".into(),
            title: "Daybreak".into(),
            artist: "Preview".into(),
        },
        cover: Some(art.small().clone()),
    };
    for (column, (pinned, ms)) in [
        (0, None),
        (0, Some(250)),
        (0, Some(675)),
        (1, None),
        (1, Some(600)),
    ]
    .into_iter()
    .enumerate()
    {
        let mut deck = Deck {
            screen: Screen::Picker(Picker {
                cards: vec![card.clone()],
                pinned,
                loading: None,
            }),
            ..Deck::default()
        };
        if ms.is_some() {
            deck.capture_hold(
                "track",
                &Binding::Seed(card.seed.key.clone()),
                Some(&snapshot),
                now,
            );
        }
        let at = now + Duration::from_millis(ms.unwrap_or_default());
        let key = render::key_prepared(0, &deck, Some(&snapshot), None, at);
        image::imageops::overlay(&mut sheet, &key, 16 + column as i64 * 112, 172);
    }
    sheet.save(directory.join("hold-feedback.png"))?;
    Ok(())
}

/// Offline proof of concept. Sample a single travelling gradient in deck
/// coordinates, then paint stationary foreground masks in key coordinates.
fn gradient_keys(phase: u32) -> [RgbImage; 8] {
    use crate::icons::{self, Icon};
    let colors = [
        [9u32, 118, 127],
        [42, 67, 151],
        [125, 53, 144],
        [175, 62, 85],
    ];
    let icons = [
        Icon::Album,
        Icon::Previous,
        Icon::Pause,
        Icon::Next,
        Icon::Repeat,
        Icon::Shuffle,
        Icon::SeekBack,
        Icon::SeekForward,
    ];
    std::array::from_fn(|slot| {
        let (left, top) = canvas::origin(slot);
        let mut key = RgbImage::from_fn(render::KEY_SIZE, render::KEY_SIZE, |x, y| {
            let t = (left + x + (top + y) / 2 + phase) % 1024;
            let a = colors[(t / 256) as usize];
            let b = colors[((t / 256 + 1) % 4) as usize];
            let weight = t % 256;
            Rgb(std::array::from_fn(|i| {
                ((a[i] * (256 - weight) + b[i] * weight) / 256) as u8
            }))
        });
        icons::draw(&mut key, icons[slot], [238, 244, 249]);
        key
    })
}

fn shared_canvas(directory: &Path) -> Result<()> {
    let mut sheet = RgbImage::from_pixel(
        canvas::WIDTH + 32,
        canvas::HEIGHT * 2 + 104,
        Rgb([24, 27, 32]),
    );
    for (row, phase) in [0, 280].into_iter().enumerate() {
        let top = 40 + row as u32 * (canvas::HEIGHT + 48);
        let label = if row == 0 {
            "Shared gradient / 0 s"
        } else {
            "Shared gradient / 7 s"
        };
        render::preview_label(&mut sheet, label, 16, top as i32 - 24, canvas::WIDTH as i32);
        for (slot, key) in gradient_keys(phase).iter().enumerate() {
            let (x, y) = canvas::origin(slot);
            image::imageops::overlay(&mut sheet, key, i64::from(16 + x), i64::from(top + y));
        }
    }
    sheet.save(directory.join("shared-canvas.png"))?;
    Ok(())
}

pub fn write(directory: &Path) -> Result<()> {
    std::fs::create_dir_all(directory)?;
    let mut sheet = RgbImage::from_pixel(
        PANEL_WIDTH * 2 + 48,
        (PANEL_HEIGHT + 15) * 4 + 10,
        Rgb([24, 27, 32]),
    );
    // Deliberately synthetic cover fixture; no copyrighted album artwork is
    // bundled. It demonstrates an untinted full-bleed artwork key.
    let mut artwork = RgbImage::new(384, 384);
    for (x, y, p) in artwork.enumerate_pixels_mut() {
        let (sx, sy) = (x / 4, y / 4);
        let horizon = 52;
        *p = if sy < horizon {
            Rgb([
                20 + (sx / 3) as u8,
                35 + (sy / 2) as u8,
                90 + (sx / 2) as u8,
            ])
        } else {
            Rgb([100 + (sx / 2) as u8, 35 + (sy / 3) as u8, 65])
        };
        if (sx as i32 - 62).pow(2) + (sy as i32 - 28).pow(2) < 100 {
            *p = Rgb([244, 169, 81]);
        }
    }
    artwork.save(directory.join("cover-fixture.png"))?;
    let prepared = crate::artwork::PreparedArt::new(artwork.clone());
    for (index, name) in [
        "active",
        "control",
        "jam",
        "functions",
        "devices",
        "radio-starting",
        "control-pending",
        "control-confirmed",
    ]
    .iter()
    .enumerate()
    {
        let mut snapshot = fixture();
        let mut deck = Deck::default();
        if *name == "active" {
            snapshot.repeat = Repeat::All;
            snapshot.shuffle = true;
        }
        if name.starts_with("control") {
            snapshot = controlled_fixture();
            snapshot.paused = true;
            snapshot.shuffle = true;
        }
        if *name == "control-pending" {
            snapshot.remote_command = Some(RemoteCommand {
                id: 7,
                state: RemoteCommandState::Pending,
                error: None,
            });
            deck.remote.observe(&snapshot, Instant::now());
        }
        if *name == "control-confirmed" {
            snapshot.paused = false;
            snapshot.remote_command = Some(RemoteCommand {
                id: 7,
                state: RemoteCommandState::Confirmed,
                error: None,
            });
        }
        if *name == "jam" {
            snapshot.role = Role::Jam;
            snapshot.active_device_name = Some("Studio".into());
            snapshot.repeat = Repeat::One;
        }
        if *name == "functions" || *name == "radio-starting" {
            deck.screen = Screen::Functions;
        }
        if *name == "radio-starting" {
            deck.radio = Some(crate::model::PendingRadio {
                request_id: "preview".into(),
                baseline: 0,
                started: std::time::Instant::now(),
            });
        }
        if *name == "devices" {
            deck.release(Binding::Devices, Some(&snapshot));
        }
        let now = Instant::now();
        if let Screen::Devices { targets, .. } = &deck.screen
            && let Some(slot) = targets.iter().position(|d| d.id == "lounge")
        {
            for seconds in [0, 4, 7] {
                render::key(
                    slot,
                    &deck,
                    Some(&snapshot),
                    None,
                    now + Duration::from_secs(seconds),
                )
                .save(directory.join(format!("device-name-{seconds}s.png")))?;
            }
        }
        let mut panel = RgbImage::from_pixel(PANEL_WIDTH, PANEL_HEIGHT, Rgb([218, 221, 224]));
        for slot in 0..8 {
            let key = render::key_prepared(slot, &deck, Some(&snapshot), Some(&prepared), now);
            key.save(directory.join(format!("{name}-key-{slot}.png")))?;
            let (x, y) = canvas::origin(slot);
            image::imageops::overlay(&mut panel, &key, i64::from(32 + x), i64::from(16 + y));
        }
        let bar = render::bar(&deck, Some(&snapshot), Duration::ZERO, Duration::ZERO);
        bar.save(directory.join(format!("{name}-infobar.png")))?;
        image::imageops::overlay(&mut panel, &bar, i64::from((PANEL_WIDTH - 248) / 2), BAR_Y);
        panel.save(directory.join(format!("{name}-screen.png")))?;
        image::imageops::overlay(
            &mut sheet,
            &panel,
            16 + (index % 2) as i64 * i64::from(PANEL_WIDTH + 16),
            10 + (index / 2) as i64 * i64::from(PANEL_HEIGHT + 15),
        );
    }
    sheet.save(directory.join("all-screens.png"))?;
    appearance(directory, &prepared)?;
    hold_examples(directory, &prepared)?;
    shared_canvas(directory)?;
    let now = Instant::now();
    let mut hearts = RgbImage::from_pixel(4 * 112 + 16, 132, Rgb([24, 27, 32]));
    for (index, label) in ["Not liked", "Liked", "Unlike fade", "Saved"]
        .into_iter()
        .enumerate()
    {
        let mut snapshot = fixture();
        snapshot.track.as_mut().unwrap().liked = Some(index > 0);
        let mut deck = Deck {
            screen: Screen::Functions,
            ..Default::default()
        };
        if index >= 2 {
            deck.heart = Some(crate::heart::Heart {
                key: "preview-track".into(),
                liked: false,
                phase: if index == 2 {
                    crate::heart::Phase::Fading(now - Duration::from_millis(1500))
                } else {
                    crate::heart::Phase::Confirmed(now)
                },
            });
        }
        let key = render::key_prepared(0, &deck, Some(&snapshot), Some(&prepared), now);
        render::preview_label(&mut hearts, label, 16 + index as i32 * 112, 5, 104);
        image::imageops::overlay(&mut hearts, &key, 16 + index as i64 * 112, 28);
    }
    hearts.save(directory.join("heart-states.png"))?;
    let mut widgets = RgbImage::from_pixel(280, 6 * 98 + 8, Rgb([24, 27, 32]));
    for (index, (label, message, countdown)) in [
        ("Functions", "Choose a function", None),
        ("Choosing", "Choosing track…", None),
        ("Preview / 2 seconds", "Midnight City · M83", Some(1.0)),
        ("Preview / 1 second", "Midnight City · M83", Some(0.5)),
        ("Searching", "Finding similar…", None),
        ("Error", "Like a track first", None),
    ]
    .into_iter()
    .enumerate()
    {
        let y = 8 + index as i32 * 98;
        render::preview_label(&mut widgets, label, 16, y, 248);
        let age = countdown.map_or(Duration::ZERO, |remaining| {
            crate::liked_radio::PREVIEW_TIME.mul_f32(1.0 - remaining)
        });
        let bar = render::message_bar(message, countdown, Role::Active, false, age);
        bar.save(directory.join(format!("liked-radio-widget-{index}.png")))?;
        image::imageops::overlay(&mut widgets, &bar, 16, i64::from(y + 24));
    }
    widgets.save(directory.join("liked-radio-widgets.png"))?;
    infobar_backgrounds(directory)?;
    let mut covers = RgbImage::from_pixel(856, 168, Rgb([24, 27, 32]));
    render::preview_label(
        &mut covers,
        "Cover: missing (first four), loading (next two), ready",
        16,
        6,
        824,
    );
    let now = Instant::now();
    for (index, name) in [
        "Active",
        "Control",
        "Jam",
        "Offline",
        "Loading 1",
        "Loading 2",
        "Ready",
    ]
    .into_iter()
    .enumerate()
    {
        let mut snapshot = fixture();
        snapshot.role = match index {
            1 => Role::Control,
            2 => Role::Jam,
            _ => Role::Active,
        };
        let mut deck = Deck::default();
        if index == 4 || index == 5 {
            deck.artwork_loading = Some(now);
        }
        let snapshot = if index == 3 { None } else { Some(&snapshot) };
        let art = if index == 6 { Some(&artwork) } else { None };
        let at = if index == 5 {
            now + Duration::from_millis(100)
        } else {
            now
        };
        let key = render::key(0, &deck, snapshot, art, at);
        key.save(directory.join(format!("cover-state-{index}.png")))?;
        let x = 16 + index as i64 * 120;
        image::imageops::overlay(&mut covers, &key, x, 34);
        render::preview_label(&mut covers, name, x as i32, 140, 112);
    }
    covers.save(directory.join("artwork-states.png"))?;
    let offline = Deck::default();
    render::bar(&offline, None, Duration::ZERO, Duration::ZERO)
        .save(directory.join("offline-infobar.png"))?;
    let snapshot = fixture();
    let frames: Vec<_> = (0..100)
        .map(|i| {
            let bar = render::bar(
                &Deck::default(),
                Some(&snapshot),
                Duration::from_millis(i * 100),
                Duration::ZERO,
            );
            image::Frame::from_parts(
                image::DynamicImage::ImageRgb8(bar).into_rgba8(),
                0,
                0,
                image::Delay::from_numer_denom_ms(100, 1),
            )
        })
        .collect();
    // Individual PNG frames are sufficient to inspect the real renderer without
    // introducing an animation encoder dependency into the runtime.
    for (i, frame) in frames.into_iter().enumerate().step_by(10) {
        frame
            .buffer()
            .save(directory.join(format!("marquee-{i:03}.png")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "local timing only, run with --release --ignored --nocapture"]
    fn gradient_frame_cost() {
        let encode = |phase| {
            gradient_keys(phase)
                .iter()
                .enumerate()
                .map(|(slot, image)| {
                    let context = format!("sd-TEST.Furumi.Keypad.{slot}.0");
                    let message = crate::host::image(&context, render::data_uri(image).unwrap());
                    serde_json::to_string(&message).unwrap().len()
                })
                .sum::<usize>()
        };
        std::hint::black_box(encode(0));
        let now = Instant::now();
        let total: usize = (0..256).map(|phase| encode(phase * 4)).sum();
        println!(
            "8 keys, mean {:?} and {} JSON bytes per frame before WebSocket",
            now.elapsed() / 256,
            total / 256
        );
    }

    #[test]
    fn preview_uses_runtime_renderer_and_preserves_native_dimensions() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path()).unwrap();
        assert_eq!(
            image::image_dimensions(dir.path().join("active-key-0.png")).unwrap(),
            (96, 96)
        );
        assert_eq!(
            image::image_dimensions(dir.path().join("control-infobar.png")).unwrap(),
            (248, 58)
        );
        assert!(dir.path().join("all-screens.png").exists());
        for name in [
            "shared-canvas.png",
            "album-motion.png",
            "album-zoom.png",
            "hold-feedback.png",
        ] {
            assert!(dir.path().join(name).exists());
        }
    }
}
