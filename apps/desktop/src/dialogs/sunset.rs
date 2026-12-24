//! Final sunset launch modal for the orange `OpenCode (Rune)` build, pointing users to the blue
//! `OpenCode Dev` build now running on Rune.
//!
//! Opens on every normal desktop launch (never persisted and no "Don't show again" control),
//! while staying out of the way of `--scene`, `--fixture`, `--playground`, `--story`, `--plan`,
//! `--drive`, `--demo`, `--launch-trace`, headless runs, and auxiliary/settings windows.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use opencode_i18n::t;
use opencode_kernel::{AppOverlays, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_ui::dialog::DialogSize;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{self, DialogKind, Fit};
use rune::machine::Effects;
use rune::{Align, Cx, El, Key, KeyEvent, Pixels, SurfaceFit, TextStyle, Tx, col, el, icon, row, text};
#[allow(deprecated)]
use rune_kit::{ButtonSize, ButtonVariant};
use rune_theme_opencode::icons as ic;

use crate::App;
use crate::pickers::PickerHost as _;
use crate::stories::{Story, Trigger, replay, stage};

/// Overlay stack identifier for the sunset migration modal.
pub const OVERLAY_ID: &str = "dialog.sunset_dev";

/// `text-[20px] font-[530] leading-7 tracking-[-0.3px]`, matching `welcome.rs` and `usage_limit.rs`.
const TITLE: TextStyle = TextStyle::new(20.0, 530.0).lh(28.0).tracking(-0.3);

const ICON_PT: f32 = 64.0;
const ICON_CACHE_MAX_BUCKETS: usize = 6;

static ORANGE_PNG: &[u8] = include_bytes!("../../assets/icon/linux/256.png");
static BLUE_PNG: &[u8] = include_bytes!("../../assets/icon/dev-256.png");

/// In-memory per-process guard so only the initial main window of this launch claims the modal
/// (opening Settings, tearing a tab, or opening a second window during the same session does not
/// re-prompt after dismissal, while every new app launch starts `false` and shows it again).
static LAUNCH_CLAIMED: AtomicBool = AtomicBool::new(false);

/// Explicit sunset modal lifecycle (never persisted across launches).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Waiting for `view::splash::SPLASH` to reach `Revealed` on this window before evaluating.
    #[default]
    PendingLaunch,
    /// Sunset modal is active on screen in this window.
    Showing,
    /// Dismissed for this window/launch (or ineligible window mode).
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    LaunchEvaluated { eligible: bool },
    DownloadPressed,
    Dismissed,
    ForceOpen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    OpenOverlay,
    CloseOverlay,
    OpenDownloadUrl(&'static str),
}

#[derive(Default)]
pub struct SunsetSlot {
    pub state: State,
}

pub(crate) static SUNSET: Slot<SunsetSlot> = Slot::new();

/// Direct platform installer URL for the blue `OpenCode Dev` app.
pub const fn download_url() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-mac-arm64.dmg"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-mac-x64.dmg"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-win-x64.exe"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-win-arm64.exe"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-linux-x86_64.AppImage"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-linux-arm64.AppImage"
    }
    #[cfg(not(any(
        all(target_os = "macos", any(target_arch = "aarch64", target_arch = "x86_64")),
        all(target_os = "windows", any(target_arch = "x86_64", target_arch = "aarch64")),
        all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
    )))]
    {
        "https://opencode.ai/download"
    }
}

/// Pure transition function for the sunset modal state machine.
pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::PendingLaunch, Event::LaunchEvaluated { eligible: true }) => {
            *state = State::Showing;
            Effects::one(Effect::OpenOverlay)
        }
        (State::PendingLaunch, Event::LaunchEvaluated { eligible: false }) => {
            *state = State::Closed;
            Effects::none()
        }
        (State::PendingLaunch | State::Closed, Event::ForceOpen) => {
            *state = State::Showing;
            Effects::one(Effect::OpenOverlay)
        }
        (State::Showing, Event::DownloadPressed) => {
            *state = State::Closed;
            Effects::two(Effect::OpenDownloadUrl(download_url()), Effect::CloseOverlay)
        }
        (State::Showing, Event::Dismissed) => {
            *state = State::Closed;
            Effects::one(Effect::CloseOverlay)
        }
        _ => Effects::none(),
    }
}

/// True while the sunset modal is open in this window.
pub fn is_open(s: &App) -> bool {
    s.kernel.slots.get(&SUNSET).state == State::Showing
}

/// Dismisses the sunset modal if open (for example when the first-quit background notice opens).
pub fn dismiss(s: &mut App, tx: &mut Tx) {
    let _ = dispatch(s, Event::Dismissed, tx);
}

fn dispatch(s: &mut App, event: Event, tx: &mut Tx) -> bool {
    let before = s.kernel.slots.untracked(&SUNSET).state;
    let effects = step(&mut s.kernel.slots.get_mut(&SUNSET).state, event);
    let changed = s.kernel.slots.untracked(&SUNSET).state != before;
    for effect in effects {
        match effect {
            Effect::OpenOverlay => {
                s.close_picker(false);
                s.composer.focused = false;
                AppOverlays::on_overlay_opened(s, OVERLAY_ID, None);
                tx.instant();
            }
            Effect::CloseOverlay => {
                AppOverlays::on_overlay_closed(s, OVERLAY_ID);
                if crate::auto_focus_composer(tx)
                    && s.has_composer()
                    && !s.settings_open()
                    && !crate::background_notice::is_open(s)
                {
                    s.composer.focused = true;
                }
                tx.animated();
            }
            Effect::OpenDownloadUrl(url) => {
                crate::open_in::open_external(tx, url);
            }
        }
    }
    changed
}

fn has_non_launch_cli_arg() -> bool {
    std::env::args().any(|a| {
        matches!(
            a.as_str(),
            "--scene" | "--list-scenes" | "--playground" | "--story" | "--plan" | "--fixture" | "--launch-trace"
        ) || a.starts_with("--scene=")
            || a.starts_with("--playground=")
            || a.starts_with("--story=")
            || a.starts_with("--plan=")
            || a.starts_with("--fixture=")
    })
}

fn eligible_for_launch(s: &App) -> bool {
    !crate::headless()
        && !crate::launch::drive::requested()
        && !crate::demo::requested()
        && !has_non_launch_cli_arg()
        && !s.window.is_settings()
        && s.window.seed.is_none()
        && rune::Tracked::untracked(&s.fixture_run.stage).is_none()
        && !crate::background_notice::is_open(s)
        && !LAUNCH_CLAIMED.swap(true, Ordering::AcqRel)
}

/// Evaluates startup eligibility once `view::splash::SPLASH` has settled into `Revealed`.
fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    if s.kernel.slots.untracked(&SUNSET).state != State::PendingLaunch {
        return false;
    }
    let revealed = s.kernel.slots.try_untracked(&crate::view::splash::SPLASH).is_none_or(|sp| sp.is_revealed());
    if !revealed {
        return false;
    }
    // Wazi is an independent distribution. Never offer an upstream replacement.
    let eligible = option_env!("WAZI_UPSTREAM_SUNSET") == Some("1") && eligible_for_launch(s);
    dispatch(s, Event::LaunchEvaluated { eligible }, tx)
}

fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_open(s) || s.fixture_run.stage.is_some() || crate::background_notice::is_open(s) {
        return false;
    }
    let has_mod = ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo;
    match ev.key {
        Key::Escape => {
            let _ = dispatch(s, Event::Dismissed, tx);
            true
        }
        Key::Enter if !has_mod => {
            let event = if tx.focused() == Some("sunset-dev-dismiss") {
                Event::Dismissed
            } else {
                Event::DownloadPressed
            };
            let _ = dispatch(s, event, tx);
            true
        }
        Key::Tab => false,
        Key::Text(ref t) if t == " " && matches!(tx.focused(), Some("sunset-dev-download" | "sunset-dev-dismiss")) => false,
        _ => true,
    }
}

#[derive(Clone, Copy)]
enum IconKind {
    Orange,
    Blue,
}

fn icon_pixels(kind: IconKind, target_px: u32) -> Option<Pixels> {
    static ORANGE_SRC: OnceLock<Option<image::RgbaImage>> = OnceLock::new();
    static BLUE_SRC: OnceLock<Option<image::RgbaImage>> = OnceLock::new();
    static ORANGE_CACHE: OnceLock<Mutex<Vec<(u32, Pixels)>>> = OnceLock::new();
    static BLUE_CACHE: OnceLock<Mutex<Vec<(u32, Pixels)>>> = OnceLock::new();

    let (src_cell, cache_cell, bytes) = match kind {
        IconKind::Orange => (&ORANGE_SRC, &ORANGE_CACHE, ORANGE_PNG),
        IconKind::Blue => (&BLUE_SRC, &BLUE_CACHE, BLUE_PNG),
    };
    let px = target_px.clamp(32, 256);
    let cache = cache_cell.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(guard) = cache.lock()
        && let Some((_, existing)) = guard.iter().find(|(k, _)| *k == px)
    {
        return Some(existing.clone());
    }
    let src = src_cell
        .get_or_init(|| image::load_from_memory(bytes).ok().map(|img| img.into_rgba8()))
        .as_ref()?;
    let rgba = if src.width() == px && src.height() == px {
        src.as_raw().clone()
    } else {
        image::imageops::resize(src, px, px, image::imageops::FilterType::Lanczos3).into_raw()
    };
    let pixels = Pixels::from_rgba(px, px, rgba);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= ICON_CACHE_MAX_BUCKETS {
            guard.remove(0);
        }
        guard.push((px, pixels.clone()));
    }
    Some(pixels)
}

fn app_icon(key: &'static str, kind: IconKind, target_px: u32) -> El {
    let base = el().key(key).size(ICON_PT, ICON_PT).a11y_hidden();
    match icon_pixels(kind, target_px) {
        Some(pixels) => base.pixels_fit(&pixels, SurfaceFit::Fit),
        None => base,
    }
}

#[allow(deprecated)]
fn build_card(p: &Pal, target_px: u32) -> El {
    let k = &kit(p);
    let icons = row()
        .key("sunset-dev-icons")
        .items_center()
        .justify_center()
        .gap(20.0)
        .child(app_icon("sunset-icon-orange", IconKind::Orange, target_px))
        .child(
            el()
                .key("sunset-icon-arrow")
                .size(24.0, 24.0)
                .center()
                .a11y_hidden()
                .child(icon(&ic::ARROW_RIGHT, 20.0).mirror_in_rtl().color(p.icon_muted)),
        )
        .child(app_icon("sunset-icon-blue", IconKind::Blue, target_px));

    let download = widgets::button(t!("rune.sunset.download"), ButtonVariant::Contrast)
        .size(ButtonSize::Large)
        .on_press(|s: &mut App, tx: &mut Tx| {
            let _ = dispatch(s, Event::DownloadPressed, tx);
        })
        .build(k)
        .key("sunset-dev-download")
        .autofocus()
        .w_full()
        .mt(28.0);

    let dismiss = widgets::button(t!("rune.sunset.dismiss"), ButtonVariant::Ghost)
        .size(ButtonSize::Large)
        .on_press(|s: &mut App, tx: &mut Tx| {
            let _ = dispatch(s, Event::Dismissed, tx);
        })
        .build(k)
        .key("sunset-dev-dismiss")
        .w_full()
        .mt(8.0);

    widgets::dialog_card(p, DialogKind::Form)
        .key("sunset-dev")
        .label_static(t!("rune.sunset.title"))
        .items_center()
        .px(32.0)
        .pt(36.0)
        .pb(28.0)
        .child(icons)
        .child(
            text(t!("rune.sunset.title"))
                .key("sunset-dev-title")
                .font(TITLE)
                .color(p.text)
                .wrap()
                .align(Align::Center)
                .mt(24.0),
        )
        .child(
            text(t!("rune.sunset.thanks"))
                .key("sunset-dev-thanks")
                .font(widgets::BODY)
                .color(p.muted)
                .wrap()
                .align(Align::Center)
                .max_w(368.0)
                .mt(10.0),
        )
        .child(
            text(t!("rune.sunset.body"))
                .key("sunset-dev-body")
                .font(widgets::BODY)
                .color(p.muted)
                .wrap()
                .align(Align::Center)
                .max_w(368.0)
                .mt(8.0),
        )
        .child(download)
        .child(dismiss)
}

fn layer(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    if !is_open(s) || s.fixture_run.stage.is_some() || crate::background_notice::is_open(s) {
        return Vec::new();
    }
    let scale = cx.env().scale * s.effective_zoom();
    let effective_scale = if scale > 0.0 { scale } else { 2.0 };
    let target_px = (ICON_PT * effective_scale).round().clamp(32.0, 256.0) as u32;
    let card = build_card(p, target_px).modal_tx(true, |s: &mut App, tx: &mut Tx| {
        let _ = dispatch(s, Event::Dismissed, tx);
    });
    widgets::sized_modal(
        "sunset-dev",
        p,
        DialogSize::Normal,
        Fit::Content,
        widgets::dialog_window(cx, s.effective_zoom()),
        card,
    )
}

/// Kernel feature registration for the final sunset launch modal.
pub struct SunsetFeature;

impl Feature<App> for SunsetFeature {
    fn id(&self) -> &'static str {
        "feature.sunset"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&SUNSET);
        builder
            .schedule(crate::tick::stage::REACT_SHELL, "sunset.poll", poll)
            .after("splash.poll");
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    layer(s, p, cx)
                })
                .above(crate::servers::remove::OVERLAY_ID)
                .with_key(key)
                .after_key(crate::background_notice::OVERLAY_ID)
                .with_dismiss(|s, tx| {
                    let _ = dispatch(s, Event::Dismissed, tx);
                }),
        );
    }
}

fn open_sunset_scene(s: &mut App) {
    *s.route = crate::Route::Home;
    let _ = dispatch(s, Event::ForceOpen, &mut Tx::default());
}

fn story_setup(s: &mut App) {
    s.finish_stream();
    let _ = dispatch(s, Event::ForceOpen, &mut Tx::default());
}

fn story_view(s: &App, p: &Pal) -> El {
    let card = is_open(s).then(|| {
        let target_px = (ICON_PT * 2.0).round() as u32;
        widgets::sized(build_card(p, target_px), DialogSize::Normal, Fit::Content, [1280.0, 640.0])
    });
    col().key("story-sunset").w_full().h(640.0).center().fill(p.bg_base).children(card)
}

const STORY_KEYS: &[Trigger] = &[replay(|s, _| story_setup(s))];

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("sunset", open_sunset_scene),
]);

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Dialogs/Sunset", scene: |s| stage(s, story_view), knobs: &[], keys: STORY_KEYS, variants: &[] },
]);
