//! The Wazi shelf. A profile belongs to the window. A skill belongs to the next
//! regular prompt. Both are local text, with no installation scripts or services.
use crate::{App, pickers::PickerHost as _};
use opencode_kernel::{AppOverlays, CommandEntry, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_ui::{
    dialog::DialogSize,
    palette::{Pal, kit},
    widgets::{self, DialogKind, Fit},
};
use rune::{El, Key, Pixels, SurfaceFit, TextStyle, Tx, col, el, row, spacer, text};
use rune_kit::ButtonVariant;
use std::sync::OnceLock;

const ID: &str = "dialog.wazi.library";
const TITLE: TextStyle = TextStyle::new(20.0, 560.0).lh(28.0).tracking(-0.4);
struct Pack {
    name: &'static str,
    summary: &'static str,
    body: &'static str,
}
macro_rules! pack {
    ($title:literal,$summary:literal,$file:literal) => {
        Pack {
            name: $title,
            summary: $summary,
            body: include_str!(concat!("../../../wazi/skills/", $file, ".md")),
        }
    };
}
const PROFILES: &[Pack] = &[
    Pack {
        name: "Standard",
        summary: "Send just what you type. This is the default.",
        body: "",
    },
    pack!(
        "Build & check",
        "Follow project conventions and verify changes.",
        "workbench"
    ),
    pack!(
        "Review",
        "Review the code without editing it.",
        "review"
    ),
    pack!(
        "Design",
        "Focus on layout, accessibility and interactions.",
        "design"
    ),
];
const SKILLS: &[Pack] = &[
    pack!(
        "Use the browser",
        "Visit a page, try a workflow and check the result.",
        "browser"
    ),
    pack!(
        "Write a plan",
        "Break a specification into concrete steps.",
        "writing-plans"
    ),
    pack!(
        "Find a bug",
        "Trace a failure to its root cause.",
        "systematic-debugging"
    ),
    pack!(
        "Write tests first",
        "Start with a failing test, then fix the code.",
        "test-driven-development"
    ),
    pack!(
        "Check the result",
        "Run checks and explain what still needs testing.",
        "verification-before-completion"
    ),
];

#[derive(Default)]
struct Shelf {
    show_starters: bool,
    open: bool,
    profiles: bool,
    profile: usize,
    next: Option<usize>,
    custom: Option<String>,
    warning: bool,
    cat_color: u8, // 0=white, 1=yellow, 2=pink
}
static SHELF: Slot<Shelf> = Slot::new();

pub(crate) fn cat_color(s: &App) -> u8 { s.kernel.slots.get(&SHELF).cat_color % 3 }
pub(crate) fn cycle_cat_color(s: &mut App) { let c = &mut s.kernel.slots.get_mut(&SHELF).cat_color; *c = (*c + 1) % 3; }

pub(crate) fn badge(s: &App) -> String {
    let shelf = s.kernel.slots.get(&SHELF);
    let name = if shelf.custom.is_some() {
        "Custom"
    } else {
        PROFILES[shelf.profile].name
    };
    match shelf.next {
        Some(i) if shelf.profile == 0 && shelf.custom.is_none() => {
            format!("Next · {}", SKILLS[i].name)
        }
        Some(i) => format!("{name} · {}", SKILLS[i].name),
        None if shelf.profile == 0 && shelf.custom.is_none() => "Task guides".into(),
        None => format!("Instructions · {name}"),
    }
}
pub(crate) fn compose(s: &mut App, mut prompt: String) -> String {
    let shelf = s.kernel.slots.get_mut(&SHELF);
    let body = shelf
        .custom
        .as_deref()
        .unwrap_or(PROFILES[shelf.profile].body);
    if !body.is_empty() || shelf.next.is_some() {
        use std::fmt::Write;
        let bytes = prompt.len();
        let _ = writeln!(
            prompt,
            "\n\n[Wazi guidance for this request | user bytes {bytes}]"
        );
    }
    if !body.is_empty() {
        prompt
            .push_str("\n\n[Wazi working preferences, subordinate to the task and permissions]\n");
        prompt.push_str(body.trim());
    }
    if let Some(i) = shelf.next.take() {
        prompt.push_str(
            "\n\n[Selected skill for this task only. Ignore references to unavailable tools.]\n",
        );
        prompt.push_str(SKILLS[i].body.trim());
    }
    // Jailbreak is applied via AGENTS.md (Electron-style) by jailbreak::activate/set_enabled.
    // Do not append jailbreak text to user messages.
    prompt
}

pub(crate) fn open(s: &mut App, tx: &mut Tx) {
    s.close_picker(false);
    s.composer.focused = false;
    let shelf = s.kernel.slots.get_mut(&SHELF);
    shelf.open = true;
    shelf.profiles = shelf.next.is_none() && (shelf.profile != 0 || shelf.custom.is_some());
    AppOverlays::on_overlay_opened(s, ID, None);
    tx.instant();
}
fn close(s: &mut App, tx: &mut Tx) {
    s.kernel.slots.get_mut(&SHELF).open = false;
    AppOverlays::on_overlay_closed(s, ID);
    if crate::auto_focus_composer(tx) && s.has_composer() && !s.settings_open() {
        s.composer.focused = true;
    }
    tx.animated();
}

// Custom modular lettering on a common baseline. Rasterize once per theme,
// independently of the installed fonts and display scale.
fn wordmark(dark: bool) -> &'static Pixels {
    static CACHE: [OnceLock<Pixels>; 2] = [const { OnceLock::new() }; 2];
    CACHE[dark as usize].get_or_init(|| {
        const GLYPHS: [&[&str; 7]; 8] = [
            &[".......",".......","#..#..#","#..#..#","#..#..#","#..#..#","L##V##R"],
            &[".....",".....",".###B","....#","A####","#...#","L####"],
            &[".....",".....","#####","...#.","..#..",".#...","#####"],
            &[".",".","#","#","#","#","#"],
            &[".....",".....","A####","#....","#....","#....","L####"],
            &[".....",".....","A###B","#...#","#...#","#...#","L###R"],
            &["....#","....#","A####","#...#","#...#","#...#","L####"],
            &[".....",".....","A###B","#...#","#####","#....","L####"],
        ];
        const UNIT: usize = 40;
        let width = (GLYPHS.iter().map(|g| g[0].len()).sum::<usize>() + GLYPHS.len() - 1) * UNIT;
        let height = 7 * UNIT;
        let mut data = vec![0u8; width * height * 4];
        let mut offset = 0;
        for (index, glyph) in GLYPHS.iter().enumerate() {
            let alpha = if index < 4 { 54 } else { 38 };
            let ink = if dark { [234, 237, 245, alpha] } else { [28, 32, 46, alpha] };
            for (line, row) in glyph.iter().enumerate() {
                for (cell, shape) in row.bytes().enumerate() {
                    if shape == b'.' { continue; }
                    let mut put = |x: usize, y: usize, color: [u8; 4]| {
                        let start = (y * width + x) * 4;
                        data[start..start+4].copy_from_slice(&color);
                    };
                    let left = (offset + cell) * UNIT;
                    for y in 0..UNIT {
                        for x in 0..UNIT {
                            let r = UNIT - 1 - x;
                            let b = UNIT - 1 - y;
                            let cut = match shape {
                                b'A' => x + y < 24,
                                b'B' => r + y < 24,
                                b'L' => x + b < 24,
                                b'R' => r + b < 24,
                                b'V' => x.abs_diff(20) + b < 16,
                                _ => false,
                            };
                            if !cut { put(left + x, line * UNIT + y, ink); }
                        }
                    }
                }
            }
            offset += glyph[0].len() + 1;
        }
        Pixels::from_rgba(width as u32, height as u32, data)
    })
}

fn ember(dark: bool) -> &'static Pixels {
    static CACHE: [OnceLock<Pixels>; 2] = [const { OnceLock::new() }; 2];
    CACHE[dark as usize].get_or_init(|| {
        let mut data = vec![0u8; 72 * 72 * 4];
        let color = if dark { [255, 160, 95, 232] } else { [232, 101, 36, 235] };
        for y in 0..72 {
            for x in 0..72 {
                let dx = (x as f32 - 35.5).abs() / 36.;
                let dy = (y as f32 - 35.5).abs() / 36.;
                if dx.powf(0.65) + dy.powf(0.65) <= 1.0 {
                    let start = (y * 72 + x) * 4;
                    data[start..start + 4].copy_from_slice(&color);
                }
            }
        }
        Pixels::from_rgba(72, 72, data)
    })
}

#[derive(Clone, Copy)]
struct CatPal {
    fur: [u8; 4],
    fur2: [u8; 4],
    fur3: [u8; 4],
    belly: [u8; 4],
    inner_ear: [u8; 4],
    nose: [u8; 4],
    eye: [u8; 4],
    eye2: [u8; 4],
    pupil: [u8; 4],
    outline: [u8; 4],
    whisker: [u8; 4],
    blush: [u8; 4],
}

fn cat_pal(color: u8) -> CatPal {
    match color % 3 {
        0 => CatPal { // white / cream
            fur: [248, 246, 242, 255],
            fur2: [232, 228, 222, 255],
            fur3: [210, 206, 200, 255],
            belly: [255, 252, 248, 255],
            inner_ear: [244, 198, 192, 255],
            nose: [236, 168, 164, 255],
            eye: [142, 186, 152, 255],
            eye2: [186, 220, 194, 255],
            pupil: [44, 52, 46, 255],
            outline: [168, 162, 156, 180],
            whisker: [190, 184, 178, 210],
            blush: [246, 206, 202, 140],
        },
        1 => CatPal { // ginger yellow
            fur: [244, 194, 104, 255],
            fur2: [228, 162, 72, 255],
            fur3: [196, 126, 52, 255],
            belly: [252, 232, 184, 255],
            inner_ear: [246, 188, 164, 255],
            nose: [228, 138, 112, 255],
            eye: [126, 178, 118, 255],
            eye2: [184, 224, 176, 255],
            pupil: [46, 44, 34, 255],
            outline: [168, 112, 54, 170],
            whisker: [186, 140, 96, 210],
            blush: [246, 176, 150, 130],
        },
        _ => CatPal { // pink / rose
            fur: [246, 214, 218, 255],
            fur2: [234, 184, 194, 255],
            fur3: [214, 150, 166, 255],
            belly: [252, 236, 238, 255],
            inner_ear: [248, 186, 198, 255],
            nose: [232, 140, 158, 255],
            eye: [156, 146, 196, 255],
            eye2: [206, 198, 232, 255],
            pupil: [52, 44, 58, 255],
            outline: [186, 144, 156, 175],
            whisker: [204, 170, 182, 210],
            blush: [248, 176, 190, 135],
        },
    }
}

fn cat_put(data: &mut [u8], w: u32, h: u32, x: i32, y: i32, c: [u8; 4]) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 || c[3] == 0 { return; }
    let i = ((y as u32 * w + x as u32) * 4) as usize;
    let a = c[3] as f32 / 255.0;
    let inv = 1.0 - a;
    for k in 0..3 {
        data[i + k] = ((c[k] as f32 * a) + (data[i + k] as f32 * inv)).round() as u8;
    }
    data[i + 3] = (c[3] as f32 + data[i + 3] as f32 * inv).min(255.0).round() as u8;
}

fn cat_fill_ellipse(data: &mut [u8], w: u32, h: u32, cx: f32, cy: f32, rx: f32, ry: f32, c: [u8; 4]) {
    let x0 = (cx - rx - 1.0).floor() as i32;
    let x1 = (cx + rx + 1.0).ceil() as i32;
    let y0 = (cy - ry - 1.0).floor() as i32;
    let y1 = (cy + ry + 1.0).ceil() as i32;
    for y in y0..=y1 {
        for x in x0..=x1 {
            let dx = (x as f32 + 0.5 - cx) / rx;
            let dy = (y as f32 + 0.5 - cy) / ry;
            let d = dx * dx + dy * dy;
            if d <= 1.0 {
                let edge = ((1.0 - d) * rx.min(ry)).clamp(0.0, 1.0);
                let mut cc = c;
                cc[3] = (c[3] as f32 * edge).round() as u8;
                cat_put(data, w, h, x, y, cc);
            }
        }
    }
}

fn cat_line(data: &mut [u8], w: u32, h: u32, x0: f32, y0: f32, x1: f32, y1: f32, thick: f32, c: [u8; 4]) {
    let steps = ((x1-x0).abs().max((y1-y0).abs()) * 2.0).ceil() as i32 + 1;
    for i in 0..=steps {
        let t = if steps == 0 { 0.0 } else { i as f32 / steps as f32 };
        let x = x0 + (x1-x0)*t;
        let y = y0 + (y1-y0)*t;
        cat_fill_ellipse(data, w, h, x, y, thick, thick, c);
    }
}

fn draw_cat_body(data: &mut [u8], w: u32, h: u32, color: u8) {
    let p = cat_pal(color);

    // body
    cat_fill_ellipse(data, w, h, 44.0, 52.0, 20.0, 15.0, p.fur);
    cat_fill_ellipse(data, w, h, 44.0, 58.0, 17.0, 8.0, p.fur2);
    cat_fill_ellipse(data, w, h, 47.0, 55.0, 11.0, 10.0, p.belly);

    // chest fluff
    cat_fill_ellipse(data, w, h, 52.0, 44.0, 10.0, 9.0, p.fur);
    cat_fill_ellipse(data, w, h, 53.0, 46.0, 8.0, 7.0, p.belly);

    // front paws
    cat_fill_ellipse(data, w, h, 54.0, 66.0, 5.5, 3.8, p.fur);
    cat_fill_ellipse(data, w, h, 64.0, 65.0, 5.2, 3.6, p.fur2);
    cat_fill_ellipse(data, w, h, 52.0, 67.0, 1.4, 1.0, p.inner_ear);
    cat_fill_ellipse(data, w, h, 55.5, 67.5, 1.3, 1.0, p.inner_ear);
    cat_fill_ellipse(data, w, h, 62.0, 66.2, 1.3, 1.0, p.inner_ear);
    cat_fill_ellipse(data, w, h, 65.5, 66.5, 1.2, 1.0, p.inner_ear);

    // back paw hint
    cat_fill_ellipse(data, w, h, 30.0, 66.0, 5.0, 3.2, p.fur2);

    // head
    cat_fill_ellipse(data, w, h, 56.0, 31.0, 17.0, 14.5, p.fur);
    cat_fill_ellipse(data, w, h, 48.0, 36.0, 7.0, 5.0, p.fur);
    cat_fill_ellipse(data, w, h, 64.0, 36.0, 7.0, 5.0, p.fur);
    cat_fill_ellipse(data, w, h, 56.0, 36.0, 10.0, 6.5, p.belly);

    // ears
    cat_line(data, w, h, 42.0, 22.0, 38.0, 8.0, 2.6, p.fur);
    cat_line(data, w, h, 38.0, 8.0, 48.0, 16.0, 2.6, p.fur);
    cat_fill_ellipse(data, w, h, 42.5, 16.0, 4.5, 6.0, p.fur);
    cat_fill_ellipse(data, w, h, 42.5, 16.5, 2.8, 4.2, p.inner_ear);
    cat_line(data, w, h, 62.0, 18.0, 70.0, 8.0, 2.6, p.fur);
    cat_line(data, w, h, 70.0, 8.0, 72.0, 20.0, 2.6, p.fur);
    cat_fill_ellipse(data, w, h, 67.5, 15.0, 4.5, 6.2, p.fur);
    cat_fill_ellipse(data, w, h, 67.8, 15.8, 2.7, 4.2, p.inner_ear);

    // markings
    if color % 3 == 1 {
        cat_line(data, w, h, 56.0, 18.0, 56.0, 23.0, 1.2, p.fur3);
        cat_line(data, w, h, 52.0, 19.0, 51.0, 23.0, 1.0, p.fur3);
        cat_line(data, w, h, 60.0, 19.0, 61.0, 23.0, 1.0, p.fur3);
        cat_line(data, w, h, 34.0, 46.0, 36.0, 56.0, 1.1, p.fur3);
        cat_line(data, w, h, 39.0, 45.0, 41.0, 58.0, 1.1, p.fur3);
        cat_line(data, w, h, 28.0, 48.0, 30.0, 57.0, 1.0, p.fur3);
    } else if color % 3 == 0 {
        cat_fill_ellipse(data, w, h, 44.0, 28.0, 3.0, 2.0, [220, 218, 214, 60]);
        cat_fill_ellipse(data, w, h, 68.0, 28.0, 3.0, 2.0, [220, 218, 214, 60]);
    }

    // eyes
    cat_fill_ellipse(data, w, h, 50.0, 32.0, 3.6, 3.8, [252, 252, 250, 255]);
    cat_fill_ellipse(data, w, h, 50.5, 32.2, 2.8, 3.1, p.eye);
    cat_fill_ellipse(data, w, h, 50.8, 32.6, 1.7, 2.4, p.pupil);
    cat_fill_ellipse(data, w, h, 49.8, 31.0, 0.9, 1.0, p.eye2);
    cat_fill_ellipse(data, w, h, 51.6, 33.6, 0.5, 0.6, [255,255,255,220]);
    cat_fill_ellipse(data, w, h, 63.0, 31.5, 3.5, 3.7, [252, 252, 250, 255]);
    cat_fill_ellipse(data, w, h, 63.4, 31.8, 2.7, 3.0, p.eye);
    cat_fill_ellipse(data, w, h, 63.7, 32.2, 1.6, 2.3, p.pupil);
    cat_fill_ellipse(data, w, h, 62.6, 30.6, 0.9, 1.0, p.eye2);
    cat_fill_ellipse(data, w, h, 64.4, 33.2, 0.5, 0.6, [255,255,255,220]);

    // eyelids
    cat_line(data, w, h, 46.5, 29.5, 50.0, 28.2, 0.8, p.outline);
    cat_line(data, w, h, 50.0, 28.2, 53.5, 29.5, 0.8, p.outline);
    cat_line(data, w, h, 59.5, 29.0, 63.0, 27.8, 0.8, p.outline);
    cat_line(data, w, h, 63.0, 27.8, 66.5, 29.0, 0.8, p.outline);

    // nose + mouth
    cat_fill_ellipse(data, w, h, 57.0, 36.5, 1.8, 1.3, p.nose);
    cat_line(data, w, h, 57.0, 37.8, 55.2, 39.4, 0.55, p.outline);
    cat_line(data, w, h, 57.0, 37.8, 58.8, 39.4, 0.55, p.outline);

    // whiskers
    let wc = p.whisker;
    cat_line(data, w, h, 52.0, 35.0, 42.0, 33.5, 0.45, wc);
    cat_line(data, w, h, 52.0, 36.8, 41.5, 37.0, 0.45, wc);
    cat_line(data, w, h, 52.0, 38.5, 42.5, 40.0, 0.45, wc);
    cat_line(data, w, h, 62.0, 35.0, 73.0, 33.5, 0.45, wc);
    cat_line(data, w, h, 62.0, 36.8, 73.5, 37.0, 0.45, wc);
    cat_line(data, w, h, 62.0, 38.5, 72.5, 40.0, 0.45, wc);

    // blush
    cat_fill_ellipse(data, w, h, 46.5, 36.5, 2.8, 1.6, p.blush);
    cat_fill_ellipse(data, w, h, 67.5, 36.0, 2.8, 1.6, p.blush);

    // forehead highlight
    cat_fill_ellipse(data, w, h, 54.0, 24.0, 3.5, 1.8, [255,255,255,35]);
}

fn cat_pixels(color: u8) -> &'static Pixels {
    static CATS: [OnceLock<Pixels>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];
    CATS[(color % 3) as usize].get_or_init(|| {
        const W: u32 = 96;
        const H: u32 = 84;
        let mut data = vec![0u8; (W * H * 4) as usize];
        draw_cat_body(&mut data, W, H, color);
        Pixels::from_rgba(W, H, data)
    })
}

fn cat_tail_pixels(color: u8) -> &'static Pixels {
    static TAILS: [OnceLock<Pixels>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];
    TAILS[(color % 3) as usize].get_or_init(|| {
        // Full-size overlay so it aligns with the body; only tail pixels are drawn.
        const W: u32 = 96;
        const H: u32 = 84;
        let mut data = vec![0u8; (W * H * 4) as usize];
        let p = cat_pal(color);
        cat_line(&mut data, W, H, 24.0, 52.0, 14.0, 44.0, 3.2, p.fur2);
        cat_line(&mut data, W, H, 14.0, 44.0, 10.0, 36.0, 3.0, p.fur2);
        cat_line(&mut data, W, H, 10.0, 36.0, 12.0, 28.0, 2.8, p.fur);
        cat_line(&mut data, W, H, 12.0, 28.0, 16.0, 22.0, 2.4, p.fur);
        cat_fill_ellipse(&mut data, W, H, 16.5, 21.5, 2.6, 2.2, p.fur);
        if color % 3 == 1 {
            cat_line(&mut data, W, H, 12.0, 40.0, 14.0, 35.0, 1.0, p.fur3);
            cat_line(&mut data, W, H, 11.0, 33.0, 13.0, 28.0, 0.9, p.fur3);
        }
        Pixels::from_rgba(W, H, data)
    })
}

fn cat_blink_pixels(color: u8) -> &'static Pixels {
    static BLINKS: [OnceLock<Pixels>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];
    BLINKS[(color % 3) as usize].get_or_init(|| {
        const W: u32 = 96;
        const H: u32 = 84;
        let mut data = vec![0u8; (W * H * 4) as usize];
        let p = cat_pal(color);
        cat_fill_ellipse(&mut data, W, H, 50.0, 32.0, 4.2, 3.6, p.fur);
        cat_fill_ellipse(&mut data, W, H, 63.0, 31.5, 4.1, 3.5, p.fur);
        cat_line(&mut data, W, H, 46.8, 32.6, 50.0, 30.6, 0.85, p.outline);
        cat_line(&mut data, W, H, 50.0, 30.6, 53.2, 32.6, 0.85, p.outline);
        cat_line(&mut data, W, H, 59.8, 32.1, 63.0, 30.1, 0.85, p.outline);
        cat_line(&mut data, W, H, 63.0, 30.1, 66.2, 32.1, 0.85, p.outline);
        Pixels::from_rgba(W, H, data)
    })
}

fn cat_name(color: u8) -> &'static str {
    match color % 3 { 0 => "Mochi", 1 => "Mango", _ => "Sakura" }
}

fn cat_color_label(color: u8) -> &'static str {
    match color % 3 { 0 => "white", 1 => "yellow", _ => "pink" }
}

/// A living cat companion that perches above the composer box.
/// Three color modes (white/yellow/pink), click to cycle. Several life-like animations.
pub(crate) fn perched_cat(p: &Pal, reduced: bool, color: u8) -> El {
    use rune::{Beat, Sequence};
    let color = color % 3;

    // Entry: gentle hop in from right. Starts visible so a missed/stalled
    // animation scheduler (observed on some Linux runs) never hides the cat.
    const LAND: &[Beat] = &[
        Beat::new(0.0).opacity(1.0).translate(30., 10.).scale(0.92),
        Beat::new(0.28).opacity(1.0).translate(6., -6.).scale(1.01),
        Beat::new(0.48).opacity(1.0).translate(-1., 1.).scale(0.99),
        Beat::new(0.72).opacity(1.0).translate(0., 0.).scale(1.0),
    ];
    // Body: breathing / idle life.
    const BREATHE: &[Beat] = &[
        Beat::new(0.0).translate(0., 0.).scale(1.0),
        Beat::new(1.6).translate(0., -1.2).scale(1.008),
        Beat::new(3.2).translate(0., 0.).scale(1.0),
        Beat::new(4.8).translate(0., -0.8).scale(1.005),
        Beat::new(6.4).translate(0., 0.).scale(1.0),
        Beat::new(7.8).translate(1.5, -1.0).rotate(0.012).scale(1.0),
        Beat::new(8.6).translate(0., 0.).rotate(0.0).scale(1.0),
        Beat::new(10.2).translate(0., -1.4).scale(1.008),
        Beat::new(12.0).translate(0., 0.).scale(1.0),
    ];
    // Tail swish (separate layer).
    const TAIL: &[Beat] = &[
        Beat::new(0.0).rotate(0.0).translate(0., 0.),
        Beat::new(0.9).rotate(0.10).translate(1.5, -1.0),
        Beat::new(1.8).rotate(-0.06).translate(-1.0, 0.5),
        Beat::new(2.8).rotate(0.12).translate(2.0, -1.2),
        Beat::new(3.6).rotate(0.0).translate(0., 0.),
        Beat::new(5.2).rotate(0.04).translate(0.5, -0.3),
        Beat::new(6.8).rotate(0.0).translate(0., 0.),
        Beat::new(7.6).rotate(-0.10).translate(-1.5, 0.8),
        Beat::new(8.4).rotate(0.16).translate(2.5, -1.8),
        Beat::new(9.4).rotate(-0.04).translate(-0.5, 0.2),
        Beat::new(10.4).rotate(0.0).translate(0., 0.),
        Beat::new(12.0).rotate(0.0).translate(0., 0.),
    ];
    // Blink overlay: mostly invisible, briefly visible.
    const BLINK: &[Beat] = &[
        Beat::new(0.0).opacity(0.0),
        Beat::new(2.2).opacity(0.0),
        Beat::new(2.28).opacity(1.0),
        Beat::new(2.42).opacity(1.0),
        Beat::new(2.50).opacity(0.0),
        Beat::new(5.8).opacity(0.0),
        Beat::new(5.88).opacity(1.0),
        Beat::new(6.02).opacity(1.0),
        Beat::new(6.10).opacity(0.0),
        Beat::new(6.30).opacity(0.0),
        Beat::new(6.38).opacity(1.0),
        Beat::new(6.50).opacity(1.0),
        Beat::new(6.58).opacity(0.0),
        Beat::new(10.5).opacity(0.0),
        Beat::new(10.58).opacity(1.0),
        Beat::new(10.72).opacity(1.0),
        Beat::new(10.80).opacity(0.0),
        Beat::new(12.0).opacity(0.0),
    ];
    // Ear/head micro twitch.
    const TWITCH: &[Beat] = &[
        Beat::new(0.0).scale(1.0).translate(0., 0.),
        Beat::new(4.0).scale(1.0).translate(0., 0.),
        Beat::new(4.12).scale(1.012).translate(0., -0.8),
        Beat::new(4.26).scale(1.0).translate(0., 0.),
        Beat::new(9.0).scale(1.0).translate(0., 0.),
        Beat::new(9.10).scale(1.01).translate(-0.5, -0.6),
        Beat::new(9.22).scale(1.0).translate(0., 0.),
        Beat::new(12.0).scale(1.0).translate(0., 0.),
    ];

    let cat_w = 84.0_f32;
    let cat_h = 74.0_f32;
    let (body_key, tail_key, blink_key, cat_key) = match color {
        0 => ("wazi-cat-body-0", "wazi-cat-tail-0", "wazi-cat-blink-0", "wazi-cat-0"),
        1 => ("wazi-cat-body-1", "wazi-cat-tail-1", "wazi-cat-blink-1", "wazi-cat-1"),
        _ => ("wazi-cat-body-2", "wazi-cat-tail-2", "wazi-cat-blink-2", "wazi-cat-2"),
    };

    let mut body = el()
        .key(body_key)
        .size(cat_w, cat_h)
        .pixels_fit(cat_pixels(color), SurfaceFit::Fit)
        .inert();
    if !reduced {
        body = body.sequence(Sequence::new(BREATHE).repeating().fps(30.));
    }

    // Tail overlay (animated swish).
    let mut tail = el()
        .key(tail_key)
        .absolute(0.0, 0.0)
        .size(cat_w, cat_h)
        .pixels_fit(cat_tail_pixels(color), SurfaceFit::Fit)
        .inert();
    if !reduced {
        tail = tail.sequence(Sequence::new(TAIL).repeating().fps(30.));
    }

    // Blink overlay.
    let mut blink = el()
        .key(blink_key)
        .absolute(0.0, 0.0)
        .size(cat_w, cat_h)
        .pixels_fit(cat_blink_pixels(color), SurfaceFit::Fit)
        .inert();
    if !reduced {
        blink = blink.sequence(Sequence::new(BLINK).repeating().fps(30.));
    } else {
        blink = blink.opacity(0.0);
    }

    let mut cat = el()
        .key(cat_key)
        .size(cat_w, cat_h)
        .child(tail)
        .child(body)
        .child(blink);
    if !reduced {
        cat = cat.sequence(Sequence::new(TWITCH).repeating().fps(30.));
    }

    let mut wrap = el()
        .key("wazi-cat-wrap")
        .size(cat_w, cat_h)
        .child(cat);
    if !reduced {
        wrap = wrap.sequence(Sequence::new(LAND).release().fps(60.));
    }

    col()
        .key("wazi-cat-perch")
        .w_full()
        .pr(36.0)
        .mb(-14.0)
        .child(
            row()
                .key("wazi-cat-row")
                .w_full()
                .justify_end()
                .child(
                    row()
                        .key("wazi-cat-hit")
                        .role("button")
                        .label_static("Change companion cat")
                        .help(format!("{} ? tap to change color (white / yellow / pink)", cat_name(color)))
                        .on_press(|s: &mut App, tx: &mut Tx| {
                            cycle_cat_color(s);
                            tx.animated();
                        })
                        .child(wrap),
                ),
        )
}

/// Back-compat name (older code paths).
pub(crate) fn perched_bird(p: &Pal, reduced: bool) -> El {
    perched_cat(p, reduced, 0)
}

pub(crate) fn header(p: &Pal, width: f32, compact: bool, reduced: bool) -> El {
    use rune::{Beat, Sequence};
    const INTRO: &[Beat] = &[
        Beat::new(0.).opacity(0.).translate(0., 10.).scale(0.985),
        Beat::new(0.42).opacity(0.92).translate(0., 1.).scale(0.998),
        Beat::new(0.78).opacity(1.).translate(0., 0.).scale(1.),
    ];
    const TWINKLE: &[Beat] = &[
        Beat::new(0.).opacity(0.72).scale(0.86),
        Beat::new(0.74).opacity(1.).scale(1.1).rotate(0.12),
        Beat::new(1.54).opacity(0.84).scale(0.96),
        Beat::new(3.00).opacity(0.56).scale(0.74).rotate(-0.06),
        Beat::new(4.20).opacity(0.72).scale(0.86),
    ];
    let w = ((width - 56.0).max(0.0) * 0.74).min(if compact { 380.0 } else { 560.0 });
    let unit = w / 45.;
    // The i begins at column 20. Keep the spark on its own small surface.
    let mut spark = el().key("wazi-ember").size(unit * 1.8, unit * 1.8)
        .pin(Some(unit * 19.6), Some(0.), None, None)
        .pixels_fit(ember(p.dark), SurfaceFit::Fit).inert();
    if !reduced {
        spark = spark.sequence(Sequence::new(TWINKLE).repeating().fps(30.));
    }
    let mut mark = el().key("wazi-wordmark").role("img").label("Wazi Code 4")
        .size(w, unit * 7.).pixels_fit(wordmark(p.dark), SurfaceFit::Fit).child(spark);
    if !reduced {
        mark = mark.sequence(Sequence::new(INTRO).release().fps(60.));
    }
    let version = col()
        .key("wazi-version")
        .ml(if compact { 10.0 } else { 16.0 })
        .mt(if compact { 6.0 } else { 10.0 })
        .gap(6.0)
        .child(
            text("v4")
                .font(TextStyle::new(if compact { 13.0 } else { 15.0 }, 560.0).lh(if compact { 16.0 } else { 18.0 }).tracking(0.2))
                .color(p.muted),
        )
        .child(
            el()
                .key("wazi-version-rule")
                .w(if compact { 14.0 } else { 18.0 })
                .h(1.0)
                .fill(p.accent.alpha(if p.dark { 0.45 } else { 0.35 })),
        );
    let tag = col()
        .key("wazi-tag")
        .mt(if compact { 14.0 } else { 18.0 })
        .gap(0.0)
        .center()
        .child(
            text("A calm workspace for serious work.")
                .font(TextStyle::new(if compact { 12.0 } else { 13.0 }, 430.0).lh(if compact { 18.0 } else { 20.0 }).tracking(-0.1))
                .color(p.muted.alpha(if p.dark { 0.82 } else { 0.9 })),
        );
    col()
        .key("wazi-header")
        .center()
        .w_full()
        .pt(if compact { 8.0 } else { 18.0 })
        .pb(if compact { 2.0 } else { 6.0 })
        .child(row().center().child(mark).child(version))
        .child(tag)
}

// Downstream UI additions can use this footer without touching the session list.
pub(crate) fn footer(s: &App, p: &Pal) -> El {
    col().key("wazi-footer").w_full().pt(6.0).gap(4.0).child(
        row()
            .key("wazi-shelf")
            .role("button")
            .label("Task guides and instructions")
            .center_y()
            .w_full()
            .px(10.0)
            .h(34.0)
            .radius(8.0)
            .hover(p.hover)
            .child(
                text(badge(s))
                    .font(widgets::BODY_MED)
                    .color(p.muted)
                    .truncate(),
            )
            .child(spacer())
            .child(text("›").font(widgets::BODY).color(p.faint))
            .on_press(|s: &mut App, tx: &mut Tx| open(s, tx)),
    )
}

/// Read a small UTF-8 file only on explicit selection. Never use the repo as a search path.
fn load_custom(s: &mut App, tx: &mut Tx) {
    use std::io::Read;
    let read = || -> Option<String> {
        let file = std::env::current_exe()
            .ok()?
            .parent()?
            .join("Wazi.profile.md");
        if !file.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let mut buf = String::new();
        std::fs::File::open(file)
            .ok()?
            .take(16385)
            .read_to_string(&mut buf)
            .ok()?;
        (!buf.trim().is_empty() && buf.len() <= 16384).then_some(buf)
    };
    let state = s.kernel.slots.get_mut(&SHELF);
    if let Some(body) = read() {
        state.custom = Some(body);
        state.warning = false;
    } else {
        state.warning = true;
    }
    tx.animated();
}

fn card(s: &App, p: &Pal) -> El {
    let k = &kit(p);
    let state = s.kernel.slots.get(&SHELF);
    let profiles = state.profiles;
    let active = if profiles {
        state.custom.is_none().then_some(state.profile)
    } else {
        state.next
    };
    let items = if profiles { PROFILES } else { SKILLS };
    let mut card = widgets::dialog_card(p, DialogKind::Form)
        .key("wazi-library")
        .label_static("Wazi library")
        .px(22.0)
        .pt(22.0)
        .pb(18.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text(if profiles {
                        "How should Wazi help?"
                    } else {
                        "Help with one task"
                    })
                    .font(TITLE)
                    .color(p.text),
                )
                .child(spacer())
                .child(
                    widgets::button(
                        if profiles { "One task" } else { "Every message" },
                        ButtonVariant::Ghost,
                    )
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        s.kernel.slots.get_mut(&SHELF).profiles = !profiles;
                        tx.animated();
                    })
                    .build(k)
                    .key("wazi-tab"),
                ),
        )
        .child(
            text(if profiles {
                "Your choice adds instructions to each message in this window. Tool permissions stay the same."
            } else {
                "Add a short guide to the next message. Leave all guides off to send just your words. Click a guide again to remove it."
            })
            .font(widgets::BODY)
            .color(p.muted)
            .wrap()
            .mb(6.0),
        );
    for (i, pack) in items.iter().enumerate() {
        let chosen = active == Some(i);
        card = card.child(
            row()
                .key(pack.name)
                .role("button")
                .label(pack.name)
                .center_y()
                .px(12.0)
                .h(56.0)
                .radius(9.0)
                .w_full()
                .fill(if chosen { p.pressed } else { p.layer1 })
                .hover(p.hover)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(text(pack.name).font(widgets::BODY_MED).color(p.text))
                        .child(
                            text(pack.summary)
                                .font(widgets::BODY)
                                .color(p.muted)
                                .truncate(),
                        ),
                )
                .child(
                    text(if chosen { "✓" } else { "○" })
                        .font(widgets::BODY_MED)
                        .color(p.accent),
                )
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    let state = s.kernel.slots.get_mut(&SHELF);
                    if profiles {
                        state.profile = i;
                        state.warning = false;
                        state.custom = None;
                    } else {
                        state.next = if chosen { None } else { Some(i) };
                    }
                    tx.animated();
                }),
        );
    }
    card.children((profiles && state.warning).then(|| text("Check Wazi.profile.md next to the app. Use 1–16,384 bytes of UTF-8 text.").font(widgets::BODY).color(p.accent).wrap()))
      .child(row().mt(6.0).w_full().center_y()
        .children(profiles.then(|| widgets::button(if state.custom.is_some() { "✓ Reload my instructions" } else { "Load my instructions" },ButtonVariant::Ghost)
            .on_press(|s: &mut App,tx: &mut Tx| load_custom(s,tx)).build(k).key("wazi-custom")))
        .children((!profiles).then(|| widgets::button("Source on GitHub",ButtonVariant::Ghost)
            .on_press(|_: &mut App, tx: &mut Tx| {
                crate::open_in::open_external(tx,"https://github.com/obra/superpowers/tree/522986dabe61efd8bee711a6ffe30df679cf6195/skills");
            }).build(k).key("wazi-source")))
        .child(widgets::button("Jailbreak library …",ButtonVariant::Ghost)
            .on_press(|s: &mut App, tx: &mut Tx| crate::jailbreak::open(s, tx)).build(k).key("wazi-jailbreak-open"))
        .child(spacer())
        .child(widgets::button("Done",ButtonVariant::Contrast)
            .on_press(|s: &mut App,tx: &mut Tx| close(s,tx)).build(k).key("wazi-done").autofocus()))
}

pub(crate) struct Library;
impl Feature<App> for Library {
    fn id(&self) -> &'static str {
        "feature.wazi"
    }
    fn register(&self, b: &mut KernelBuilder<App>) {
        b.register_slot(&SHELF);
        b.add_command(
            CommandEntry::<App>::new(
                "wazi.jailbreak",
                "Jailbreak library",
                crate::commands::order::JAILBREAK,
                |s, tx| crate::jailbreak::open(s, tx),
            )
            .describe("Add prompts from togg53192-cmd/jailbreaks to free models; /jailbreak on|off|auto|sync|apply|status")
            .slash("jailbreak")
            .slash_words(|s, words, tx| crate::jailbreak::command(s, words, tx))
            .section("wazi")
            .when(App::has_composer),
        );
        b.register_overlay(
            OverlayRegistration::<App>::new(ID)
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    if !s.kernel.slots.get(&SHELF).open {
                        return Vec::new();
                    }
                    let p = &crate::palette::pal(s.dark(cx));
                    let panel = card(s, p).modal_tx(true, |s: &mut App, tx: &mut Tx| close(s, tx));
                    widgets::sized_modal(
                        "wazi-library",
                        p,
                        DialogSize::Normal,
                        Fit::Content,
                        widgets::dialog_window(cx, s.effective_zoom()),
                        panel,
                    )
                })
                .with_key(|s, ev, tx| {
                    if s.kernel.slots.get(&SHELF).open && ev.key == Key::Escape {
                        close(s, tx);
                        return true;
                    }
                    false
                })
                .with_dismiss(|s, tx| close(s, tx)),
        );
    }
}

// Starters use the ordinary composer and undo stack. Nothing is submitted on click.
fn starter(
    p: &Pal,
    title: &'static str,
    hint: &'static str,
    glyph: &'static rune::Icon,
    prompt: &'static str,
) -> El {
    use opencode_ui::focus::FocusExt;
    use session_view::composer::ComposerHost as _;
    row()
        .key(title)
        .role("button")
        .label(title)
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .h(48.0)
        .center_y()
        .px(16.0)
        .gap(10.0)
        .radius(12.0)
        .focus_inset(p)
        .fill(p.text.alpha(if p.dark { 0.052 } else { 0.038 }))
        .hover(p.hover)
        .press(p.pressed)
        .child(rune::icon(glyph, 18.0).color(p.icon_muted))
        .child(text(title).font(TextStyle::new(15.0, 520.0).lh(21.0)).color(p.text).truncate())
        .help(hint)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            if !s.has_composer() || s.settings_open() {
                return;
            }
            let end = s.composer.text.len();
            s.composer.set_selection(end, end);
            if end > 0 {
                s.composer.insert("\n");
            }
            s.composer.insert(prompt);
            s.composer.mark_edited();
            s.composer_on_change(tx);
            s.composer.focused = true;
            tx.focus("prompt", tx.focus_visible());
            tx.instant();
        })
}

pub(crate) fn tools(s: &App, p: &Pal, width: f32, height: f32) -> El {
    use rune_theme_opencode::icons as ic;
    let k = &kit(p);
    let room = width >= 640.0 && height >= 540.0;
    let expanded = s.kernel.slots.get(&SHELF).show_starters;
    let wide = room && expanded;
    let free = s
        .pickers()
        .catalog
        .models
        .iter()
        .filter(|m| m.provider() == "opencode" && m.free() && !m.is_speed())
        .count();
    let label = if free > 0 {
        format!("Free models ? {free}")
    } else {
        "Free models".into()
    };
    let bar = row()
        .key("wazi-tools")
        .center()
        .w_full()
        .gap(4.0)
        .children(room.then(|| {
            widgets::button(if expanded { "Hide actions" } else { "Quick actions" }, ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| {
                    let shelf = s.kernel.slots.get_mut(&SHELF);
                    shelf.show_starters = !shelf.show_starters;
                    tx.instant();
                }).build(k).key("wazi-actions")
        }))
        .child(
            widgets::button(badge(s), ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| open(s, tx))
                .build(k)
                .key("wazi-packs"),
        )
        .child(
            widgets::button(label, ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| {
                    s.open_model_picker_for_provider("opencode", tx)
                })
                .build(k)
                .key("wazi-free"),
        )
        .children((width > 520.0).then(|| {
            widgets::button("Connect provider", ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| s.open_connect(None, false, tx))
                .build(k)
                .key("wazi-connect")
        }));
    col().key("wazi-start").w_full().gap(10.0).mt(18.0)
        .child(bar)
        .children(wide.then(|| row().key("wazi-starters").gap(10.0).w_full()
            .child(starter(p,"Explore project","Find key files and entry points",&ic::FOLDER,
                "Explain how this project works. Map the entry points and key files, then show how to run it locally. Do not change files."))
            .child(starter(p,"Review changes","Spot bugs in the current diff",&ic::BRANCH,
                "Review the staged and unstaged changes. Identify likely regressions with file and line references, then suggest checks. Do not edit files."))
            .child(starter(p,"Use browser","Test a page or research a topic",&ic::GLOBE,
                "Use direct URLs or web search for research. Use the visible browser to inspect the page. Pause for user help on verification or traffic warnings. Ask before submitting anything. My task is "))))
        .children((wide && height >= 595.0).then(|| row().key("wazi-more").gap(10.0).w_full()
            .child(starter(p,"Find a template","Compare GitHub starters",&ic::FOLDER,
                "Find suitable public GitHub starters using the GitHub template search tool if connected or the browser. Compare maintenance, licenses and setup. Link the original repos. Ask before downloading or running code. I want to build "))
            .child(starter(p,"Run checks","Find tests and explain failures",&ic::TERMINAL,
                "Find and run safe local tests and lint checks. Report failures and the next step. Ask before installing dependencies or editing files."))
            .child(starter(p,"Check the layout","Review desktop and mobile views",&ic::GLOBE,
                "Use browser screenshots and the device toolbar if available to review the layout at wide and narrow sizes. Identify concrete accessibility or clipping issues. Report which sizes you verified. The page is "))))

}

/// Native project commands remain usable without model calls.
pub(crate) fn utility(s: &App, p: &Pal) -> Option<El> {
    use opencode_ui::focus::FocusExt;
    use rune_theme_opencode::icons as ic;
    if s.settings_open() || s.narrow() || !s.has_composer() {
        return None;
    }
    let link = |name: &'static str, glyph: &'static rune::Icon| {
        row()
            .key(name)
            .role("button")
            .label(name)
            .center_y()
            .gap(6.0)
            .px(8.0)
            .h(26.0)
            .radius(7.0)
            .hover(p.hover)
            .press(p.pressed)
            .focus_inset(p)
            .child(rune::icon(glyph, 14.0).color(p.icon_muted))
            .child(
                text(name)
                    .font(TextStyle::new(12.0, 480.0).lh(16.0).tracking(-0.12))
                    .color(p.muted),
            )
    };
    let mut bar = row()
        .key("wazi-utility")
        .w_full()
        .h(32.0)
        .px(8.0)
        .center_y()
        .gap(3.0)
        .child(
            link("Find chats", &ic::MAGNIFYING_GLASS)
                .on_press(|s: &mut App, tx: &mut Tx| s.open_session_search(tx)),
        );
    #[cfg(windows)]
    {
        bar = bar.child(
            link("Connectors", &ic::PLUS)
                .help("Browse integrations and choose which tools can run")
                .on_press(|s: &mut App, tx: &mut Tx| {
                    let started = std::env::current_exe().ok().and_then(|exe| {
                        let dir = exe.parent()?;
                        let mut connect = std::process::Command::new(dir.join("Wazi Connect.exe"));
                        for key in crate::dirs::ENGINE_OVERRIDES {
                            connect.env_remove(key);
                        }
                        connect.envs(crate::dirs::engine_env()?)
                            .current_dir(dir)
                            .arg("manage")
                            .spawn()
                            .ok()
                    });
                    if started.is_none() {
                        s.run_command("mcp.toggle", tx);
                    }
                }),
        );
    }
    if s.in_root_session() {
        bar = bar
            .child(
                link("Files", &ic::FOLDER)
                    .on_press(|s: &mut App, tx: &mut Tx| s.open_file_search(tx)),
            )
            .child(
                link("Changes", &ic::BRANCH).on_press(|s: &mut App, tx: &mut Tx| {
                    if let crate::Route::Session { id, .. } = &*s.route {
                        let sid = id.to_string();
                        s.show_review(&sid, tx);
                    }
                }),
            )
            .child(
                link("Terminal", &ic::TERMINAL)
                    .on_press(|s: &mut App, tx: &mut Tx| s.toggle_terminal(tx)),
            );
    }
    if s.in_root_session() {
        bar = bar.child(
            link("Browser", &ic::GLOBE)
                .help("Open a browser alongside this session · Ctrl+Alt+B")
                .on_press(|s: &mut App, tx: &mut Tx| s.run_command("browser.open", tx)),
        );
    }
    bar = bar.child(spacer());
    if matches!(*s.route, crate::Route::Session { .. }) {
        bar = bar
            .child(
                row()
                    .key("wazi-guides")
                    .h(26.0)
                    .center_y()
                    .px(7.0)
                    .radius(7.0)
                    .shrink()
                    .min_w(0.0)
                    .hover(p.hover)
                    .focus_inset(p)
                    .role("button")
                    .label("Task guides")
                    .child(
                        text(badge(s))
                            .font(TextStyle::new(12.0, 480.0))
                            .color(p.muted)
                            .truncate(),
                    )
                    .on_press(|s: &mut App, tx: &mut Tx| open(s, tx)),
            )
            .child(
                link("Free models", &ic::SERVER).on_press(|s: &mut App, tx: &mut Tx| {
                    s.open_model_picker_for_provider("opencode", tx)
                }),
            );
    }
    Some(
        bar.child(
            link("Settings", &ic::SETTINGS_GEAR)
                .on_press(|s: &mut App, tx: &mut Tx| s.toggle_settings(tx)),
        ),
    )
}
