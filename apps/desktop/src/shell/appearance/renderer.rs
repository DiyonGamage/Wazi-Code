//! Launch renderer resolution (`--renderer`, `RUNE_CPU_FIRST`, saved `settings.renderer`),
//! `wasm32` `globalThis.RUNE_CPU_FIRST` parity, and crash-safe GPU startup recovery.

use std::sync::OnceLock;

use opencode_feature_settings::{Renderer, RendererOverride};

/// Explicit `--renderer auto|gpu|cpu` (or `--renderer=...`) CLI override, last flag wins.
pub fn explicit_renderer_arg() -> Option<Renderer> {
    let args = rune::extra_args();
    args.iter().enumerate().rev().find_map(|(i, arg)| {
        let raw = if arg == "--renderer" {
            args.get(i + 1).map(String::as_str)
        } else {
            arg.strip_prefix("--renderer=")
        }?;
        Renderer::parse_flag(raw)
    })
}

/// Recognized `RUNE_CPU_FIRST` override active for this session, cached once at launch
/// (matching Rune's `CpuFirst::parse_env`: process env on desktop, `globalThis.RUNE_CPU_FIRST`
/// on web).
fn env_renderer_override() -> Option<Renderer> {
    static OVERRIDE: OnceLock<Option<Renderer>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        #[cfg(not(target_arch = "wasm32"))]
        let raw = std::env::var_os("RUNE_CPU_FIRST").and_then(|v| v.into_string().ok());
        #[cfg(target_arch = "wasm32")]
        let raw = js_sys::Reflect::get(&js_sys::global(), &"RUNE_CPU_FIRST".into())
            .ok()
            .and_then(|v| v.as_string());
        raw.as_deref().and_then(Renderer::from_cpu_first_env)
    })
}

/// Active session override from `RUNE_CPU_FIRST` or `--renderer` (`RUNE_CPU_FIRST` takes
/// precedence, matching Rune's `CpuFirst::resolve`).
pub fn renderer_override() -> Option<RendererOverride> {
    env_renderer_override()
        .map(RendererOverride::Env)
        .or_else(|| explicit_renderer_arg().map(RendererOverride::Flag))
}

/// The renderer preference resolved once at launch: `--renderer auto|gpu|cpu` when passed,
/// otherwise the saved setting (defaulting to [`Renderer::Auto`] in fixture, demo, and non-live
/// headless runs). Cached in a [`OnceLock`] so Settings can compare against what this session
/// launched with and offer an inline restart action.
///
/// When a real attended launch resolves to a saved [`Renderer::Gpu`] (`CpuFirst::Gpu`, which
/// opens on the CPU renderer and hands over to the GPU in the background), an explicit startup
/// probe guard (`gpu_probe`) still protects against startup crashes: if the previous saved-GPU
/// launch exited before presenting a settled GPU (or final CPU fallback) frame, this launch
/// automatically recovers to [`Renderer::Auto`] and persists the reset before clearing the guard.
pub fn launch_renderer() -> Renderer {
    static LAUNCH: OnceLock<Renderer> = OnceLock::new();
    *LAUNCH.get_or_init(|| {
        crate::init_features();
        if let Some(renderer) = explicit_renderer_arg() {
            return renderer;
        }
        if crate::arg("--fixture").is_some()
            || crate::demo::requested()
            || (crate::headless() && !crate::flag("--live") && !crate::launch::deferred())
        {
            return Renderer::default();
        }
        #[cfg(not(target_arch = "wasm32"))]
        let saved = match boot_marker::read() {
            Some(renderer) => renderer,
            None => {
                let renderer = super::load_cached_settings().renderer;
                boot_marker::sync(renderer, crate::attended());
                renderer
            }
        };
        #[cfg(target_arch = "wasm32")]
        let saved = super::load_cached_settings().renderer;
        #[cfg(not(target_arch = "wasm32"))]
        if env_renderer_override().is_none() && crate::attended() {
            if saved == Renderer::Cpu {
                gpu_probe::on_launch_cpu();
                return saved;
            }
            // A fatal graphics-stack fault (D3D11/DXGI/driver or RivaTuner/MSI Afterburner overlay
            // hook) in the previous session forces the CPU compatibility renderer until the user
            // explicitly picks another renderer in Settings.
            if crash_guard::force_for_graphics_fault() {
                gpu_probe::on_launch_cpu();
                return Renderer::Cpu;
            }
            if saved == Renderer::Gpu {
                return gpu_probe::on_launch_saved_gpu();
            }
            // `Renderer::Auto` can also die during background GPU handover; guard it the same way
            // (falls back to CPU compatibility mode if the previous Automatic launch never settled).
            return gpu_probe::on_launch_auto();
        }
        saved
    })
}

/// Reconciles hydrated `Settings::renderer` with any pending GPU startup recovery and the
/// 1-byte launch renderer marker (`renderer-boot`).
pub fn reconcile_settings_renderer(settings: &mut opencode_feature_settings::Settings, persists: bool) {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(target) = gpu_probe::recovery_renderer() {
        settings.renderer = target;
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if crash_guard::forced_cpu() {
        settings.renderer = Renderer::Cpu;
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    boot_marker::sync_hydrated(settings.renderer, persists);
    #[cfg(target_arch = "wasm32")]
    let _ = (settings, persists);
}

/// Synchronizes the 1-byte launch renderer marker (`renderer-boot`) only after the changed
/// `Settings::renderer` is confirmed durable in SQLite, preventing marker/SQLite divergence on a
/// crash before write-behind commits.
pub fn sync_renderer_boot_marker_on_save(renderer: Renderer, persists: bool) {
    #[cfg(not(target_arch = "wasm32"))]
    if persists {
        let cancelled = gpu_probe::on_user_saved_renderer(renderer);
        crash_guard::on_user_saved_renderer(renderer);
        if cancelled || !gpu_probe::recovery_pending() {
            boot_marker::sync_on_save(renderer);
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (renderer, persists);
}

/// Effective renderer driving this launch after applying `RUNE_CPU_FIRST` over [`launch_renderer`].
pub fn effective_launch_renderer() -> Renderer {
    env_renderer_override().unwrap_or_else(launch_renderer)
}

/// Speculative effect-pipeline prewarm for a new window (`App::prewarm_effects`).
///
/// Requests `BACKDROP_BLUR | ISOLATION | LAYER_BLUR` unless this launch is explicitly CPU-only
/// (`Renderer::Cpu` / `CpuFirst::Only`). Under `Auto`, Rune only compiles prewarmed effects once a
/// window actually commits a GPU renderer, so `SoftwareDeferred` windows do zero speculative
/// effect prewarming while the first hardware window still prewarms the full pipeline mask with
/// no cross-window state.
pub fn launch_prewarm_effects() -> rune::PrewarmEffects {
    if effective_launch_renderer() == Renderer::Cpu {
        rune::PrewarmEffects::NONE
    } else {
        rune::PrewarmEffects::BACKDROP_BLUR
            | rune::PrewarmEffects::ISOLATION
            | rune::PrewarmEffects::LAYER_BLUR
    }
}

/// Rune's [`rune::CpuFirst`] startup policy for this launch, derived from [`launch_renderer`].
///
/// [`Renderer::Gpu`] passes [`rune::CpuFirst::Gpu`] so startup opens on the CPU renderer until
/// the GPU is ready in the background. `RUNE_CPU_FIRST` overrides this value inside Rune's
/// `CpuFirst::resolve`, preserving `0`/`off` as the explicit [`rune::CpuFirst::Off`] debug
/// opt-out alongside `gpu`/`prefer-gpu`, `auto`, and `only`.
pub fn launch_cpu_first() -> rune::CpuFirst {
    launch_renderer().cpu_first()
}

/// Marks that a window frame drew cleanly with `active_renderer` and `render_tier`, clearing an
/// armed GPU startup probe guard once the renderer settles on GPU (or falls back permanently to
/// [`rune::RenderTier::SoftwareCpu`]) and finalizing a recovered `Auto` reset once storage is
/// ready.
#[cfg(not(target_arch = "wasm32"))]
pub fn confirm_renderer_frame(
    active_renderer: rune::RendererKind,
    render_tier: Option<rune::RenderTier>,
) {
    gpu_probe::confirm_frame(active_renderer, render_tier);
}

/// Finalizes a recovered `Auto` reset (or any deferred durable renderer-marker sync) once backing
/// storage finishes joining, flushing durably before updating the on-disk markers.
pub fn poll_renderer_recovery() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        gpu_probe::poll_recovered();
        crash_guard::poll_forced();
        boot_marker::poll_pending();
    }
}

/// One-shot non-modal notice when this launch fell back to the CPU compatibility renderer
/// (previous graphics-stack fatal fault or an Automatic/GPU launch that never settled).
pub fn take_safety_notice() -> Option<(&'static str, &'static str)> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crash_guard::take_notice()
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// Clears an armed GPU startup probe marker on orderly shutdown so quitting cleanly while
/// background GPU init is still pending is not misclassified as a crash on the next launch.
/// Retains any recovery marker until its `Auto` settings reset is confirmed flushed on disk.
pub fn disarm_gpu_probe_on_quit() {
    #[cfg(not(target_arch = "wasm32"))]
    gpu_probe::disarm_on_quit();
}

#[cfg(not(target_arch = "wasm32"))]
mod boot_marker {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU8, Ordering};

    use opencode_feature_settings::Renderer;

    const MARKER: &str = "renderer-boot";
    const UNKNOWN: u8 = 0;

    static CACHED: AtomicU8 = AtomicU8::new(UNKNOWN);
    static PENDING_SYNC: AtomicU8 = AtomicU8::new(UNKNOWN);

    fn path() -> Option<PathBuf> {
        crate::dirs::data().map(|d| d.join(MARKER))
    }

    const fn encode(renderer: Renderer) -> u8 {
        match renderer {
            Renderer::Auto => b'a',
            Renderer::Gpu => b'g',
            Renderer::Cpu => b'c',
        }
    }

    const fn decode(byte: u8) -> Option<Renderer> {
        match byte {
            b'a' => Some(Renderer::Auto),
            b'g' => Some(Renderer::Gpu),
            b'c' => Some(Renderer::Cpu),
            _ => None,
        }
    }

    pub(super) fn read() -> Option<Renderer> {
        if let Some(cached) = decode(CACHED.load(Ordering::Acquire)) {
            return Some(cached);
        }
        let path = path()?;
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() != 1 {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        let renderer = decode(*bytes.first()?)?;
        CACHED.store(encode(renderer), Ordering::Release);
        Some(renderer)
    }

    pub(super) fn sync(renderer: Renderer, persists: bool) {
        if !persists {
            return;
        }
        let byte = encode(renderer);
        if CACHED.load(Ordering::Acquire) == byte {
            return;
        }
        let Some(path) = path() else {
            return;
        };
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() {
                return;
            }
            if meta.is_file()
                && meta.len() == 1
                && std::fs::read(&path).is_ok_and(|b| b.as_slice() == [byte].as_slice())
            {
                CACHED.store(byte, Ordering::Release);
                return;
            }
        }
        if let Some(parent) = path.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return;
        }
        let mut tmp = path.as_os_str().to_os_string();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let tmp = PathBuf::from(tmp);
        if std::fs::write(&tmp, [byte]).is_ok() {
            if std::fs::rename(&tmp, &path).is_ok() {
                CACHED.store(byte, Ordering::Release);
            } else {
                drop(std::fs::remove_file(&tmp));
            }
        } else {
            drop(std::fs::remove_file(&tmp));
        }
    }

    pub(super) fn sync_hydrated(renderer: Renderer, persists: bool) {
        PENDING_SYNC.store(UNKNOWN, Ordering::Release);
        sync(renderer, persists);
    }

    pub(super) fn sync_on_save(renderer: Renderer) {
        let byte = encode(renderer);
        if CACHED.load(Ordering::Acquire) == byte {
            PENDING_SYNC.store(UNKNOWN, Ordering::Release);
            return;
        }
        if crate::storage::flush_confirmed(opencode_storage::FlushReason::Close) {
            PENDING_SYNC.store(UNKNOWN, Ordering::Release);
            sync(renderer, true);
        } else {
            PENDING_SYNC.store(byte, Ordering::Release);
        }
    }

    pub(super) fn poll_pending() {
        let Some(renderer) = decode(PENDING_SYNC.load(Ordering::Acquire)) else {
            return;
        };
        if !crate::storage::on_disk() || !crate::storage::boot_writes_drained() {
            return;
        }
        if crate::storage::flush_confirmed(opencode_storage::FlushReason::Close) {
            let byte = encode(renderer);
            if PENDING_SYNC.compare_exchange(byte, UNKNOWN, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                sync(renderer, true);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_probe {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU8, Ordering};

    use opencode_feature_settings::Renderer;

    /// Tiny marker file in `dirs::data()` armed before opening a saved `Renderer::Gpu` window and
    /// removed once a settled GPU (or final `RenderTier::SoftwareCpu` fallback) frame draws
    /// cleanly, on orderly quit, or after a recovered `Auto` reset is confirmed flushed on disk.
    const MARKER: &str = "renderer-gpu-probe";

    /// Explicit startup-probe state machine guarding saved `Renderer::Gpu` (`CpuFirst::Gpu`)
    /// launches against crashes before GPU handover (or final CPU fallback) settles.
    #[repr(u8)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum State {
        /// Not launched from a saved `Renderer::Gpu` preference (or arming fell back to `Auto`).
        #[default]
        Inactive = 0,
        /// Marker written to disk; cleared once a settled GPU (or final CPU fallback) frame draws
        /// or on orderly quit.
        Armed = 1,
        /// Previous saved `Renderer::Gpu` launch died before settling; fell back to `Auto` and
        /// keeping the marker on disk until the reset flushes durably to storage.
        Recovered = 2,
        /// Synchronously flushing the recovered `Auto` reset to on-disk storage.
        FlushingRecovery = 3,
        /// Flush of the recovered `Auto` reset timed out or reported write trouble; marker stays
        /// on disk so the next launch still recovers cleanly without spinning on the UI thread.
        RecoveryUnconfirmed = 4,
        /// Settled frame drew cleanly, app quit cleanly, or recovered reset flushed durably;
        /// marker was removed.
        Cleared = 5,
        /// Previous `Renderer::Auto` launch died before settling; fell back to CPU compatibility
        /// mode and kept the marker on disk until the reset flushes durably to storage.
        RecoveredCpu = 6,
        /// Synchronously flushing the recovered CPU compatibility reset to on-disk storage.
        FlushingCpuRecovery = 7,
        /// Flush of the CPU compatibility reset timed out or reported write trouble; marker stays
        /// on disk so the next launch still recovers cleanly.
        CpuRecoveryUnconfirmed = 8,
    }

    impl State {
        const fn from_u8(v: u8) -> Self {
            match v {
                1 => Self::Armed,
                2 => Self::Recovered,
                3 => Self::FlushingRecovery,
                4 => Self::RecoveryUnconfirmed,
                5 => Self::Cleared,
                6 => Self::RecoveredCpu,
                7 => Self::FlushingCpuRecovery,
                8 => Self::CpuRecoveryUnconfirmed,
                _ => Self::Inactive,
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Event {
        LaunchSavedGpu { previous_marker_present: bool },
        LaunchAuto { previous_marker_present: bool },
        ArmFailed,
        SettledFrameDrawn,
        OrderlyQuit,
        BeginRecoveryFlush,
        RecoveryFlushSucceeded,
        RecoveryFlushFailed,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Effect {
        None,
        ArmMarker,
        RecoverToAuto,
        RecoverToCpu,
        FlushRecovery,
        ClearMarker,
    }

    fn step(state: &mut State, event: Event) -> Effect {
        match (*state, event) {
            (
                State::Inactive,
                Event::LaunchSavedGpu {
                    previous_marker_present: false,
                },
            ) => {
                *state = State::Armed;
                Effect::ArmMarker
            }
            (
                State::Inactive,
                Event::LaunchSavedGpu {
                    previous_marker_present: true,
                },
            ) => {
                *state = State::Recovered;
                Effect::RecoverToAuto
            }
            (
                State::Inactive,
                Event::LaunchAuto {
                    previous_marker_present: false,
                },
            ) => {
                *state = State::Armed;
                Effect::ArmMarker
            }
            (
                State::Inactive,
                Event::LaunchAuto {
                    previous_marker_present: true,
                },
            ) => {
                *state = State::RecoveredCpu;
                Effect::RecoverToCpu
            }
            (State::Armed, Event::ArmFailed) => {
                *state = State::Inactive;
                Effect::None
            }
            (State::Armed, Event::SettledFrameDrawn | Event::OrderlyQuit) => {
                *state = State::Cleared;
                Effect::ClearMarker
            }
            (State::Recovered, Event::BeginRecoveryFlush) => {
                *state = State::FlushingRecovery;
                Effect::FlushRecovery
            }
            (State::FlushingRecovery, Event::RecoveryFlushSucceeded) => {
                *state = State::Cleared;
                Effect::ClearMarker
            }
            (State::FlushingRecovery, Event::RecoveryFlushFailed) => {
                *state = State::RecoveryUnconfirmed;
                Effect::None
            }
            (State::RecoveredCpu, Event::BeginRecoveryFlush) => {
                *state = State::FlushingCpuRecovery;
                Effect::FlushRecovery
            }
            (State::FlushingCpuRecovery, Event::RecoveryFlushSucceeded) => {
                *state = State::Cleared;
                Effect::ClearMarker
            }
            (State::FlushingCpuRecovery, Event::RecoveryFlushFailed) => {
                *state = State::CpuRecoveryUnconfirmed;
                Effect::None
            }
            _ => Effect::None,
        }
    }

    static PROBE: AtomicU8 = AtomicU8::new(State::Inactive as u8);

    fn marker_path() -> Option<PathBuf> {
        crate::dirs::data().map(|d| d.join(MARKER))
    }

    fn marker_exists() -> bool {
        marker_path().is_some_and(|p| std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()))
    }

    fn write_marker() -> bool {
        let Some(path) = marker_path() else {
            return false;
        };
        if let Some(parent) = path.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return false;
        }
        // `create_new(true)` uses O_CREAT|O_EXCL so an existing symlink is never followed.
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .is_ok()
    }

    fn remove_marker() {
        if let Some(path) = marker_path() {
            drop(std::fs::remove_file(&path));
        }
    }

    pub(super) fn on_launch_saved_gpu() -> Renderer {
        let previous_marker_present = marker_exists();
        let mut state = State::from_u8(PROBE.load(Ordering::Acquire));
        let effect = step(
            &mut state,
            Event::LaunchSavedGpu {
                previous_marker_present,
            },
        );
        PROBE.store(state as u8, Ordering::Release);
        match effect {
            Effect::ArmMarker => {
                if write_marker() {
                    Renderer::Gpu
                } else {
                    let mut failed = state;
                    let _arm_effect = step(&mut failed, Event::ArmFailed);
                    debug_assert_eq!(_arm_effect, Effect::None);
                    PROBE.store(failed as u8, Ordering::Release);
                    eprintln!(
                        "renderer: could not arm GPU startup guard; falling back to Automatic"
                    );
                    Renderer::Auto
                }
            }
            Effect::RecoverToAuto => {
                // Return `Auto` immediately without calling `settings::load()` synchronously so
                // `prewarm_gpu` never blocks on `Opening::boot()`. `State::Recovered` defers
                // persisting the `Auto` reset and updating `renderer-boot` to `poll_recovered()`
                // once backing storage finishes joining.
                eprintln!(
                    "renderer: previous GPU launch did not settle; fell back to Automatic"
                );
                Renderer::Auto
            }
            Effect::None | Effect::RecoverToCpu | Effect::FlushRecovery | Effect::ClearMarker => {
                Renderer::Gpu
            }
        }
    }

    /// Startup guard for a saved [`Renderer::Auto`] launch: arms the marker so a crash during
    /// background GPU init/handover recovers to CPU compatibility mode next launch instead of
    /// looping on the same crash.
    pub(super) fn on_launch_auto() -> Renderer {
        let previous_marker_present = marker_exists();
        let mut state = State::from_u8(PROBE.load(Ordering::Acquire));
        let effect = step(
            &mut state,
            Event::LaunchAuto {
                previous_marker_present,
            },
        );
        PROBE.store(state as u8, Ordering::Release);
        match effect {
            Effect::ArmMarker => {
                if write_marker() {
                    Renderer::Auto
                } else {
                    let mut failed = state;
                    let _arm_effect = step(&mut failed, Event::ArmFailed);
                    debug_assert_eq!(_arm_effect, Effect::None);
                    PROBE.store(failed as u8, Ordering::Release);
                    eprintln!(
                        "renderer: could not arm GPU startup guard; continuing with Automatic"
                    );
                    Renderer::Auto
                }
            }
            Effect::RecoverToCpu => {
                eprintln!(
                    "renderer: previous Automatic GPU launch did not settle; fell back to CPU compatibility mode"
                );
                super::crash_guard::note_cpu_recovery();
                Renderer::Cpu
            }
            Effect::None | Effect::RecoverToAuto | Effect::FlushRecovery | Effect::ClearMarker => {
                Renderer::Auto
            }
        }
    }

    /// Launched on the CPU renderer (saved preference or forced compatibility mode): clear any
    /// stale startup-probe marker left by an earlier launch.
    pub(super) fn on_launch_cpu() {
        if marker_exists() {
            remove_marker();
        }
    }

    pub(super) fn confirm_frame(
        active_renderer: rune::RendererKind,
        render_tier: Option<rune::RenderTier>,
    ) {
        match State::from_u8(PROBE.load(Ordering::Acquire)) {
            State::Armed => {
                // Under `CpuFirst::Gpu`, frame 1 paints on `CpuPainter` with `render_tier == None`
                // while background GPU init runs. Keep the guard armed until either a GPU frame
                // presents or `render_tier` settles (such as permanent `RenderTier::SoftwareCpu`
                // fallback, so a clean no-GPU run does not falsely trip recovery on next launch).
                if active_renderer.is_cpu() && render_tier.is_none() {
                    return;
                }
                let mut next = State::Armed;
                let effect = step(&mut next, Event::SettledFrameDrawn);
                if PROBE
                    .compare_exchange(
                        State::Armed as u8,
                        next as u8,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                    && effect == Effect::ClearMarker
                {
                    remove_marker();
                }
            }
            State::Recovered | State::RecoveredCpu => poll_recovered(),
            State::Inactive
            | State::FlushingRecovery
            | State::RecoveryUnconfirmed
            | State::FlushingCpuRecovery
            | State::CpuRecoveryUnconfirmed
            | State::Cleared => {}
        }
    }

    pub(super) fn disarm_on_quit() {
        let mut next = State::Armed;
        let effect = step(&mut next, Event::OrderlyQuit);
        if PROBE
            .compare_exchange(
                State::Armed as u8,
                next as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
            && effect == Effect::ClearMarker
        {
            remove_marker();
        }
    }

    /// Renderer the pending startup-probe recovery will persist, or `None` when no recovery is
    /// pending. Saved-GPU launches recover to `Auto`; `Auto` launches recover to `Cpu`.
    pub(super) fn recovery_renderer() -> Option<Renderer> {
        match State::from_u8(PROBE.load(Ordering::Acquire)) {
            State::Recovered | State::FlushingRecovery | State::RecoveryUnconfirmed => {
                Some(Renderer::Auto)
            }
            State::RecoveredCpu
            | State::FlushingCpuRecovery
            | State::CpuRecoveryUnconfirmed => Some(Renderer::Cpu),
            _ => None,
        }
    }

    pub(super) fn recovery_pending() -> bool {
        recovery_renderer().is_some()
    }

    /// The user explicitly saved a renderer in Settings. An explicit choice made while a startup
    /// recovery is still pending honors that choice and clears the pending guard, so the deferred
    /// recovery cannot overwrite it when storage finishes flushing.
    pub(super) fn on_user_saved_renderer(renderer: Renderer) -> bool {
        let state = State::from_u8(PROBE.load(Ordering::Acquire));
        let supersedes = match state {
            State::Recovered | State::FlushingRecovery | State::RecoveryUnconfirmed => true,
            State::RecoveredCpu | State::FlushingCpuRecovery | State::CpuRecoveryUnconfirmed => {
                renderer != Renderer::Cpu
            }
            State::Inactive | State::Armed | State::Cleared => false,
        };
        if supersedes {
            PROBE.store(State::Cleared as u8, Ordering::Release);
            remove_marker();
        }
        supersedes
    }

    pub(super) fn poll_recovered() {
        let probe = State::from_u8(PROBE.load(Ordering::Acquire));
        let (mut flushing, target) = match probe {
            State::Recovered => (State::FlushingRecovery, Renderer::Auto),
            State::RecoveredCpu => (State::FlushingCpuRecovery, Renderer::Cpu),
            _ => return,
        };
        if !crate::storage::on_disk() || !crate::storage::boot_writes_drained() {
            return;
        }
        if step(&mut flushing, Event::BeginRecoveryFlush) != Effect::FlushRecovery {
            return;
        }
        if PROBE
            .compare_exchange(
                probe as u8,
                flushing as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        let mut saved = crate::appearance::load_cached_settings();
        if saved.renderer != target {
            saved.renderer = target;
            crate::settings::save(&saved);
            crate::appearance::invalidate_settings_cache();
        }
        let confirmed = crate::storage::flush_confirmed(opencode_storage::FlushReason::Close);
        let mut next = flushing;
        let finish_effect = step(
            &mut next,
            if confirmed {
                Event::RecoveryFlushSucceeded
            } else {
                Event::RecoveryFlushFailed
            },
        );
        PROBE.store(next as u8, Ordering::Release);
        if finish_effect == Effect::ClearMarker {
            super::boot_marker::sync(target, true);
            remove_marker();
        } else {
            eprintln!(
                "renderer: could not confirm {} reset on disk; keeping GPU startup guard",
                if target == Renderer::Cpu {
                    "CPU compatibility"
                } else {
                    "Automatic"
                }
            );
        }
    }
}

/// Graphics-crash safety latch: when the previous session wrote a fatal fault that implicates the
/// graphics stack (D3D11/DXGI/D3D12/Vulkan, GPU drivers, or the RivaTuner/MSI Afterburner
/// `RTSSHooks64.dll` overlay), the next attended launch runs on the CPU renderer instead of
/// risking another driver/overlay crash. The user's explicit renderer choice in Settings
/// acknowledges the recorded fault so the choice is honored on the next launch.
#[cfg(not(target_arch = "wasm32"))]
mod crash_guard {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

    use opencode_feature_settings::Renderer;

    const LATCH: &str = "renderer-safe-mode";
    const MAX_FAULT_BYTES: u64 = 256 * 1024;
    const MAX_ACKS: usize = 16;

    /// DLL / module tokens in `<logs>/last-fault.txt` that mark a graphics-stack fault.
    const GRAPHICS_MODULES: &[&str] = &[
        "d3d11.dll",
        "d3d10.dll",
        "d3d12.dll",
        "dxgi.dll",
        "d3d9.dll",
        "vulkan-1.dll",
        "rtsshooks",
        "nvwgf2um",
        "nvoglv",
        "nvldumd",
        "atiumd",
        "atio6axx",
        "amdvlk",
        "igxelpg",
        "igd10iumd",
        "igd12umd",
        "igddx",
    ];

    const NOTICE_NONE: u8 = 0;
    const NOTICE_GRAPHICS_FAULT: u8 = 1;
    const NOTICE_GPU_RECOVERY: u8 = 2;

    const PERSIST_IDLE: u8 = 0;
    const PERSIST_PENDING: u8 = 1;
    const PERSIST_FLUSHING: u8 = 2;
    const PERSIST_DONE: u8 = 3;
    const PERSIST_UNCONFIRMED: u8 = 4;

    static FORCED: AtomicBool = AtomicBool::new(false);
    static PERSIST: AtomicU8 = AtomicU8::new(PERSIST_IDLE);
    static NOTICE: AtomicU8 = AtomicU8::new(NOTICE_NONE);

    fn fault_path() -> Option<PathBuf> {
        crate::dirs::logs().map(|d| d.join("last-fault.txt"))
    }

    fn fnv1a(bytes: &[u8]) -> u64 {
        let mut h = 0xCBF2_9CE4_8422_2325u64;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01B3);
        }
        h
    }

    /// Fingerprint of `<logs>/last-fault.txt` when it records a fatal graphics-stack fault.
    fn graphics_fault_fingerprint() -> Option<u64> {
        let path = fault_path()?;
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if meta.file_type().is_symlink()
            || !meta.is_file()
            || meta.len() == 0
            || meta.len() > MAX_FAULT_BYTES
        {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        let lower = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
        if !GRAPHICS_MODULES.iter().any(|m| lower.contains(m)) {
            return None;
        }
        Some(fnv1a(&bytes))
    }

    fn latch_path() -> Option<PathBuf> {
        crate::dirs::data().map(|d| d.join(LATCH))
    }

    fn valid_token(line: &str) -> bool {
        !line.is_empty()
            && line.len() <= 64
            && line
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b':' || b == b'_' || b == b'-')
    }

    fn read_acks() -> Vec<String> {
        let Some(path) = latch_path() else {
            return Vec::new();
        };
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            return Vec::new();
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 4096 {
            return Vec::new();
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        text.lines()
            .map(str::trim)
            .filter(|l| valid_token(l))
            .map(str::to_owned)
            .take(MAX_ACKS)
            .collect()
    }

    fn write_acks(acks: &[String]) {
        let Some(path) = latch_path() else {
            return;
        };
        if let Some(parent) = path.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return;
        }
        let mut tmp = path.as_os_str().to_os_string();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let tmp = PathBuf::from(tmp);
        let body: String = acks.iter().take(MAX_ACKS).map(|a| format!("{a}\n")).collect();
        if std::fs::write(&tmp, body).is_ok() {
            if std::fs::rename(&tmp, &path).is_err() {
                drop(std::fs::remove_file(&tmp));
            }
        } else {
            drop(std::fs::remove_file(&tmp));
        }
    }

    fn ack_token(fp: u64) -> String {
        format!("fault:{fp:016x}")
    }

    fn acknowledge(fp: u64) {
        let token = ack_token(fp);
        let mut acks = read_acks();
        if acks.iter().any(|a| a == &token) {
            return;
        }
        acks.push(token);
        if acks.len() > MAX_ACKS {
            let drop = acks.len() - MAX_ACKS;
            acks.drain(..drop);
        }
        write_acks(&acks);
    }

    /// True when this attended launch must stay on the CPU renderer because the previous
    /// session's fatal fault implicates the graphics stack and has not been acknowledged.
    pub(super) fn force_for_graphics_fault() -> bool {
        let Some(fp) = graphics_fault_fingerprint() else {
            return false;
        };
        let token = ack_token(fp);
        if read_acks().iter().any(|a| a == &token) {
            return false;
        }
        FORCED.store(true, Ordering::Release);
        PERSIST.store(PERSIST_PENDING, Ordering::Release);
        if NOTICE.load(Ordering::Acquire) == NOTICE_NONE {
            NOTICE.store(NOTICE_GRAPHICS_FAULT, Ordering::Release);
        }
        true
    }

    pub(super) fn forced_cpu() -> bool {
        FORCED.load(Ordering::Acquire)
    }

    /// Called by the GPU startup probe when an Automatic launch died before settling.
    pub(super) fn note_cpu_recovery() {
        if NOTICE.load(Ordering::Acquire) == NOTICE_NONE {
            NOTICE.store(NOTICE_GPU_RECOVERY, Ordering::Release);
        }
    }

    /// The user explicitly saved a renderer in Settings. Choosing anything other than CPU
    /// acknowledges the recorded graphics fault so the choice is honored on the next launch, and
    /// cancels this session's pending forced-CPU persistence.
    pub(super) fn on_user_saved_renderer(renderer: Renderer) {
        if renderer == Renderer::Cpu {
            return;
        }
        FORCED.store(false, Ordering::Release);
        PERSIST.store(PERSIST_DONE, Ordering::Release);
        if let Some(fp) = graphics_fault_fingerprint() {
            acknowledge(fp);
        }
    }

    /// Persists the CPU compatibility renderer once backing storage joins and flushes durably.
    pub(super) fn poll_forced() {
        if PERSIST.load(Ordering::Acquire) != PERSIST_PENDING {
            return;
        }
        if !crate::storage::on_disk() || !crate::storage::boot_writes_drained() {
            return;
        }
        if PERSIST
            .compare_exchange(
                PERSIST_PENDING,
                PERSIST_FLUSHING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        let mut saved = crate::appearance::load_cached_settings();
        if saved.renderer != Renderer::Cpu {
            saved.renderer = Renderer::Cpu;
            crate::settings::save(&saved);
            crate::appearance::invalidate_settings_cache();
        }
        let confirmed = crate::storage::flush_confirmed(opencode_storage::FlushReason::Close);
        if confirmed {
            super::boot_marker::sync(Renderer::Cpu, true);
            PERSIST.store(PERSIST_DONE, Ordering::Release);
        } else {
            eprintln!("renderer: could not confirm CPU compatibility fallback on disk");
            PERSIST.store(PERSIST_UNCONFIRMED, Ordering::Release);
        }
    }

    pub(super) fn take_notice() -> Option<(&'static str, &'static str)> {
        match NOTICE.swap(NOTICE_NONE, Ordering::AcqRel) {
            NOTICE_GRAPHICS_FAULT => Some((
                "Graphics crash protection",
                "The last session crashed in the graphics driver or an overlay (such as RivaTuner / MSI Afterburner), so Wazi started in CPU compatibility mode. Switch back anytime in Settings › Appearance.",
            )),
            NOTICE_GPU_RECOVERY => Some((
                "Graphics crash protection",
                "The last GPU launch closed before it finished starting, so Wazi started in CPU compatibility mode. Switch back anytime in Settings › Appearance.",
            )),
            _ => None,
        }
    }
}
