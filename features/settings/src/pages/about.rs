//! Wazi Code Settings › About. Keeps the version copy action and third-party notices.
pub mod notices;

use std::cell::Cell;

use opencode_i18n::t;
use rune::{Cursor, El, Icon, Link, LinkPaint, TextStyle, Tx, col, el, icon, row, text};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;

pub use self::notices::{NoticesState, close as close_notices, dialog as notices_dialog};
use crate::host::SettingsHost;

/// `.settings-about-content`: 13 on 20 at 440, -0.04 tracking.
const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

/// `FALLBACK_OTHER_CONTRIBUTORS`, until GitHub answers.
pub const FALLBACK_OTHERS: u32 = 935;

/// The 16 credited writers on Settings › About (hosts subtract `WRITERS_COUNT` from total contributors).
pub const WRITERS_COUNT: u32 = WRITERS.len() as u32;

const WRITERS: [&str; 16] = [
    "thdxr", "adamdotdev", "rekram1-node", "kitlangton", "iamdavidhill", "jayair", "fwang", "brendonovich", "nexxeln", "hona", "kommander", "jlongster", "vimtor", "r44vcorp", "simonklee", "arvsrn",
];
fn copy_version(host: &mut dyn SettingsHost, value: &str, tx: &mut Tx) {
    tx.copy(value.to_owned());
    host.mark_copied("settings-about-version", tx);
}

fn open_notices(host: &mut dyn SettingsHost, tx: &mut Tx) {
    notices::open(host, tx);
}

fn credit_line<H: SettingsHost + 'static>(p: &Pal, key: &str, words: String, entries: &[(String, String)]) -> El {
    let hover = LinkPaint::new().color(p.text).underline(p.text);
    let mut el = text(words.clone()).key(key.to_owned()).font(BODY).color(p.faint).wrap().align(rune::Align::Center);
    let mut cursor = 0usize;
    for (label, url) in entries {
        if let Some(rel) = words[cursor..].find(label.as_str()) {
            let start = cursor + rel;
            let end = start + label.len();
            el = el.link(Link::new(start..end, url.clone()).role("link").label(label.clone()).hover(hover));
            cursor = end;
        }
    }
    el.on_link(|s: &mut H, url: &str, tx: &mut Tx| crate::open_external(s, url, tx))
}

pub fn view<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    let info = s.about_info();
    let version = if info.version.is_empty() { crate::build_version().to_owned() } else { info.version };
    let label = t!("settings.about.version", version = version);
    let copied = s.is_copied("settings-about-version");
    let copy = label.clone();
    let version_button = row()
        .key("settings-about-version")
        .role("button")
        .label(if copied { t!("common.copied") } else { t!("ui.message.copy") })
        .help(if copied { t!("common.copied") } else { t!("ui.message.copy") })
        .help_above()
        .help_open(copied)
        .h(24.0)
        .my(-2.0)
        .px(6.0)
        .mx(-6.0)
        .radius(4.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .hover_group_focus()
        .hover(p.layer2)
        // The ring follows the hover fill, which reaches past the label (`settings.css`, opencode#65215).
        .focus_default(p)
        .on_press(move |s: &mut H, tx: &mut Tx| copy_version(s, &copy, tx))
        .child(text(label).font(BODY).color(p.muted).group_color(p.text));
    let link_hover = LinkPaint::new().color(p.text).underline(p.text);
    let site_words = "lfrstudio.pages.dev ↗";
    let site = text(site_words)
        .key("settings-about-site")
        .dir(rune::Direction::Ltr)
        .font(BODY)
        .color(p.accent)
        .link(Link::new(0..site_words.len(), "https://lfrstudio.pages.dev/").role("link").label(site_words).hover(link_hover))
        .on_link(|s: &mut H, url: &str, tx: &mut Tx| crate::open_external(s, url, tx));
    let notices_words = t!("settings.about.notices.title");
    let notices = text(notices_words)
        .key("settings-about-notices")
        .font(BODY)
        .color(p.muted)
        .link(Link::new(0..notices_words.len(), "notices").role("button").label(notices_words).hover(link_hover))
        .on_link(|s: &mut H, _: &str, tx: &mut Tx| open_notices(s, tx));
    build_about_page::<H>(s, p, info.other_contributors, version_button, site, notices)
}

fn build_about_page<H: SettingsHost + 'static>(_s: &H, p: &Pal, _others: u32, version_button: El, site: El, notices: El) -> El {
    let line = |key: &str, words: &str, faint: bool| {
        text(words.to_owned())
            .key(key.to_owned())
            .font(BODY)
            .color(if faint { p.faint } else { p.muted })
            .wrap()
            .align(rune::Align::Center)
    };
    static LOGO: std::sync::OnceLock<rune::Pixels> = std::sync::OnceLock::new();
    let logo = LOGO.get_or_init(|| rune::Pixels::from_rgba(128, 128, include_bytes!("../../assets/wazi.rgba").to_vec()));
    let content = col()
        .key("settings-about-content").w_full().max_w(480.0)
        .pt(64.0).pb(56.0).gap(30.0).items_center()
        .child(col().key("settings-about-intro").items_center().gap(6.0)
            .child(el().size(68.0,68.0).mb(10.0).pixels_fit(logo, rune::SurfaceFit::Fit))
            .child(text("Wazi Code").font(TextStyle::new(26.0, 580.0).lh(34.0).tracking(-0.7)).color(p.text))
            .child(version_button))
        .child(col().key("settings-about-credits").w_full().items_center().gap(8.0)
            .child(text("Created by zyfex : Lfr studios").font(TextStyle::new(15.0, 540.0).lh(22.0)).color(p.text).wrap().align(rune::Align::Center))
            .child(line("services", "I build business automations and websites.", false))
            .child(site))
        .child(col().key("settings-about-details").items_center().gap(5.0)
            .child(credit_line::<H>(p, "upstream", "Built on OpenCode Rune · MIT License".into(),
                &[("OpenCode Rune".into(), "https://github.com/anomalyco/opencode-rune".into())]))
            .child(notices));
    col().key("settings-about").w_full().px(24.0).items_center().child(content)
}

/// The wordmark's letters, as `AnimatedWordmark` spells it: o p e n c o d e.
const TARGET: [u8; 8] = [0, 1, 2, 3, 4, 0, 5, 2];
/// The letters a scramble draws from: o, p, e, n, c, d.
const CHOICES: u8 = 6;
/// Each letter's rects in its 24 by 42 cell (`settings-about-letter-*`), `true` for its shadow.
type LetterRect = (f32, f32, f32, f32, bool);

const LETTERS: [&[LetterRect]; 6] = [
    &[(0., 6., 24., 6., false), (0., 12., 6., 24., false), (18., 12., 6., 24., false), (6., 30., 12., 6., false), (6., 18., 12., 12., true)],
    &[(0., 6., 24., 6., false), (0., 12., 6., 30., false), (18., 12., 6., 24., false), (6., 30., 12., 6., false), (6., 18., 12., 12., true)],
    &[(0., 6., 24., 6., false), (0., 12., 6., 24., false), (18., 12., 6., 12., false), (6., 18., 12., 6., false), (6., 30., 18., 6., false), (6., 24., 18., 6., true)],
    &[(0., 6., 18., 6., false), (0., 12., 6., 24., false), (18., 12., 6., 24., false), (6., 18., 12., 18., true)],
    &[(0., 6., 24., 6., false), (0., 12., 6., 18., false), (0., 30., 24., 6., false), (6., 18., 18., 12., true)],
    &[(0., 6., 18., 6., false), (18., 0., 6., 36., false), (0., 12., 6., 24., false), (6., 30., 12., 6., false), (6., 18., 12., 12., true)],
];
/// A scramble's step (`tick * 75` ms).
const TICK: f64 = 0.075;

/// The wordmark's letters while the page shows (`AnimatedWordmark`'s `active`): each opening
/// starts every letter on a random one, which changes each 75 ms tick until its own settle tick,
/// 6 to 13, then stays right. Under Reduce Motion it is spelled at once.
#[derive(Clone)]
pub struct Wordmark {
    pub letters: [u8; 8],
    scramble: Scramble,
    /// Interior-mutable so idle `poll` frames update the clock without dirtying `SETTINGS_PAGES`.
    clock: Cell<f64>,
    #[cfg(target_arch = "wasm32")]
    brush_rev: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Scramble {
    Still,
    Pending { since: f64 },
    Running { start: f64, settles: [u8; 8], drawn: u8 },
}

enum Event {
    Active(bool),
    Poll { now: f64, reduced: bool },
}

#[derive(Default)]
struct Effects {
    drew: bool,
    wake: Option<f64>,
}

impl Default for Wordmark {
    fn default() -> Self {
        Wordmark {
            letters: TARGET,
            scramble: Scramble::Still,
            clock: Cell::new(0.0),
            #[cfg(target_arch = "wasm32")]
            brush_rev: 0,
        }
    }
}

impl Wordmark {
    pub fn activate(&mut self, active: bool, now: f64) {
        self.clock.set(now);
        self.step(Event::Active(active), |_| 0.0);
    }

    /// Formats the current 8 letters as a string (for diagnostic traces).
    pub fn letters_string(&self) -> String {
        const NAMES: [char; 6] = ['o', 'p', 'e', 'n', 'c', 'd'];
        self.letters.iter().map(|&l| NAMES[usize::from(l) % NAMES.len()]).collect()
    }

    fn step(&mut self, event: Event, mut next_unit: impl FnMut(u64) -> f64) -> Effects {
        match (self.scramble, event) {
            (_, Event::Active(active)) => {
                self.scramble = if active { Scramble::Pending { since: self.clock.get() } } else { Scramble::Still };
                self.letters = TARGET;
                Effects::default()
            }
            (Scramble::Still, Event::Poll { .. }) => Effects::default(),
            (_, Event::Poll { reduced: true, .. }) => {
                self.scramble = Scramble::Still;
                let drew = self.letters != TARGET;
                self.letters = TARGET;
                Effects { drew, wake: None }
            }
            (Scramble::Pending { since }, Event::Poll { now, .. }) => {
                let seed = now.to_bits();
                let starts: [u8; 8] = std::array::from_fn(|_| pick(&mut next_unit, seed, CHOICES));
                let settles: [u8; 8] = std::array::from_fn(|_| 6 + pick(&mut next_unit, seed, 8));
                self.letters = starts;
                self.scramble = Scramble::Running { start: since, settles, drawn: 0 };
                let fx = self.step(Event::Poll { now, reduced: false }, next_unit);
                Effects { drew: true, wake: fx.wake }
            }
            (Scramble::Running { start, settles, drawn }, Event::Poll { now, .. }) => {
                let tick = ((now - start + 1e-9) / TICK).floor().clamp(0.0, 255.0) as u8;
                let last = settles.iter().copied().max().unwrap_or(0);
                let tick = tick.min(last);
                let seed = now.to_bits();
                for at in drawn + 1..=tick {
                    for i in 0..8 {
                        self.letters[i] = if at >= settles[i] { TARGET[i] } else { pick(&mut next_unit, seed, CHOICES) };
                    }
                }
                let drew = tick > drawn;
                if tick >= last {
                    self.scramble = Scramble::Still;
                    return Effects { drew, wake: None };
                }
                self.scramble = Scramble::Running { start, settles, drawn: tick.max(drawn) };
                Effects { drew, wake: Some(start + f64::from(tick + 1) * TICK) }
            }
        }
    }
}

thread_local! {
    static LOCAL_RNG: Cell<u64> = const { Cell::new(0) };
}

fn local_unit(seed: u64) -> f64 {
    LOCAL_RNG.with(|cell| {
        let mut s = cell.get();
        if s == 0 {
            s = seed | 1;
        }
        s ^= s >> 12;
        s ^= s << 25;
        s ^= s >> 27;
        cell.set(s);
        (s.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    })
}

fn pick(next_unit: &mut impl FnMut(u64) -> f64, seed: u64, below: u8) -> u8 {
    (next_unit(seed).clamp(0.0, 0.999_999_999_999) * f64::from(below)).floor() as u8
}

/// Runs the scramble on the app's clock: an opening's first letters, then each tick's.
pub fn poll(s: &mut dyn SettingsHost, now: f64, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    let web_changed = poll_web_assets(s, tx);
    #[cfg(not(target_arch = "wasm32"))]
    let web_changed = false;
    let reduced = s.reduced_motion();
    let wm = &s.settings_pages().wordmark;
    if wm.scramble == Scramble::Still {
        wm.clock.set(now);
        return web_changed;
    }
    let mut w = wm.clone();
    let fx = w.step(Event::Poll { now, reduced }, |seed| s.about_random_unit(seed).unwrap_or_else(|| local_unit(seed)));
    w.clock.set(now);
    let letters = w.letters_string();
    s.settings_pages_mut().wordmark = w;
    s.on_wordmark_tick(now, &letters);
    if fx.drew {
        tx.instant();
    }
    if let Some(due) = fx.wake {
        tx.wake_after(std::time::Duration::from_secs_f64((due - now).max(0.001)));
    }
    fx.drew || web_changed
}

#[cfg(target_arch = "wasm32")]
pub(super) fn request_brush_on_open(waker: Option<rune::Waker>) {
    brush_web::request_on_open(waker);
}

#[cfg(target_arch = "wasm32")]
fn poll_web_assets(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    let mut changed = false;
    let rev = brush_web::revision();
    if s.settings_pages().wordmark.brush_rev != rev {
        s.settings_pages_mut().wordmark.brush_rev = rev;
        changed = true;
    }
    if notices::poll(s) {
        changed = true;
    }
    if changed {
        tx.instant();
    }
    changed
}

#[cfg(target_arch = "wasm32")]
mod brush_web {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, PoisonError};

    use rune::{OwnedIcon, SvgLimits, Waker};

    const URL: &str = "assets/anomaly-brush.svg.body";
    /// Leaves room for the `<svg viewBox="0 0 110 110">...</svg>` wrapper within `LIMITS.max_svg_bytes`.
    const MAX_BYTES: u64 = (256 * 1024 - 64) as u64;
    /// Restricted sanitizer limits sized for `anomaly-brush.svg.body` (~92.5 KiB, 5 paths, max 2,411 cmds).
    const LIMITS: SvgLimits = SvgLimits {
        max_svg_bytes: 256 * 1024,
        max_output_bytes: 256 * 1024,
        max_path_bytes: 64 * 1024,
        max_path_commands: 4096,
        ..SvgLimits::DEFAULT_ICON
    };

    enum State {
        Unloaded,
        Loading(Option<Waker>),
        Ready(OwnedIcon),
        Failed,
    }

    enum Event {
        Request(Option<Waker>),
        Retry(Option<Waker>),
        Loaded(OwnedIcon),
        Failed,
    }

    enum Effect {
        None,
        Fetch,
        Wake(Option<Waker>),
    }

    fn step(state: &mut State, event: Event) -> Effect {
        match (std::mem::replace(state, State::Unloaded), event) {
            (State::Unloaded, Event::Request(waker) | Event::Retry(waker))
            | (State::Failed, Event::Retry(waker)) => {
                *state = State::Loading(waker);
                Effect::Fetch
            }
            (State::Loading(existing), Event::Request(waker) | Event::Retry(waker)) => {
                *state = State::Loading(waker.or(existing));
                Effect::None
            }
            (State::Loading(waker), Event::Loaded(icon)) => {
                *state = State::Ready(icon);
                Effect::Wake(waker)
            }
            (State::Loading(_), Event::Failed) => {
                *state = State::Failed;
                Effect::None
            }
            (cur, _) => {
                *state = cur;
                Effect::None
            }
        }
    }

    static STATE: Mutex<State> = Mutex::new(State::Unloaded);
    static REV: AtomicU64 = AtomicU64::new(0);

    pub(super) fn revision() -> u64 {
        REV.load(Ordering::Acquire)
    }

    pub(super) fn request_on_open(waker: Option<Waker>) {
        let effect = {
            let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
            step(&mut state, Event::Retry(waker))
        };
        if matches!(effect, Effect::Fetch) {
            spawn_fetch();
        }
    }

    pub(super) fn icon_for(waker: Option<Waker>) -> Option<OwnedIcon> {
        let effect = {
            let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
            if let State::Ready(ic) = &*state {
                return Some(ic.clone());
            }
            step(&mut state, Event::Request(waker))
        };
        if matches!(effect, Effect::Fetch) {
            spawn_fetch();
        }
        None
    }

    fn spawn_fetch() {
        let started = rune::task::spawn("about-brush", || {
            let fetched = opencode_kit::client::Server::anonymous("")
                .get_bytes_with_limit(URL, MAX_BYTES)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .and_then(|body| {
                    let trimmed = body.trim();
                    if trimmed.is_empty() {
                        return None;
                    }
                    let wrapped = ["<svg viewBox=\"0 0 110 110\">", trimmed, "</svg>"].concat();
                    OwnedIcon::from_restricted_svg_with_limits("about-anomaly-brush", &wrapped, &LIMITS).ok()
                });
            let event = match fetched {
                Some(ic) => Event::Loaded(ic),
                None => Event::Failed,
            };
            let effect = {
                let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
                step(&mut state, event)
            };
            if let Effect::Wake(waker) = effect {
                REV.fetch_add(1, Ordering::Release);
                if let Some(wake) = waker {
                    wake();
                }
            }
        });
        if started.is_err() {
            let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
            drop(step(&mut state, Event::Failed));
        }
    }
}

/// The wordmark spelling `letters`, `k` points a unit of its 234 by 42 grid, each letter 30 on.
/// Matches `.settings-about-wordmark { width: 178px; height: 32px; }` (avoiding `42 * 178/234 = 31.95`
/// flooring by 1 px at 1.5x scale).
fn wordmark(letters: &[u8; 8], k: f32, stem: rune::Color, weak: rune::Color) -> El {
    let mut logo = el().size((234.0 * k).round(), (42.0 * k).round()).dir(rune::Direction::Ltr).pixel_snap(false);
    for (i, &letter) in letters.iter().enumerate() {
        for &(x, y, w, h, shadow) in LETTERS[usize::from(letter) % LETTERS.len()] {
            logo = logo.child(
                el().key(format!("l{i}-{x}-{y}-{w}-{h}"))
                    .absolute((x + i as f32 * 30.0) * k, y * k)
                    .size(w * k, h * k)
                    .fill(if shadow { weak } else { stem }),
            );
        }
    }
    logo
}
