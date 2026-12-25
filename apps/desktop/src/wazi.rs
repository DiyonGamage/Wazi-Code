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
}
static SHELF: Slot<Shelf> = Slot::new();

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
    let jailbreak = cur_jailbreak(s);
    let shelf = s.kernel.slots.get_mut(&SHELF);
    let body = shelf
        .custom
        .as_deref()
        .unwrap_or(PROFILES[shelf.profile].body);
    if !body.is_empty() || shelf.next.is_some() || jailbreak.is_some() {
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
    if let Some(block) = jailbreak {
        prompt.push_str(&block);
    }
    prompt
}

/// The jailbreak prompt for the model that will answer this message (the composer's picked
/// model, or the selection when nothing is picked yet).
fn cur_jailbreak(s: &App) -> Option<String> {
    let model = s.picked_choice().1.unwrap_or_else(|| s.selection().model);
    crate::jailbreak::injection(s, &model)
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

pub(crate) fn header(p: &Pal, width: f32, compact: bool, reduced: bool) -> El {
    use rune::{Beat, Sequence};
    const INTRO: &[Beat] = &[
        Beat::new(0.).opacity(0.).translate(0., 12.).scale(0.96),
        Beat::new(0.36).opacity(0.82).translate(0., 2.).scale(0.993),
        Beat::new(0.72).opacity(1.).translate(0., 0.).scale(1.),
    ];
    const TWINKLE: &[Beat] = &[
        Beat::new(0.).opacity(0.76).scale(0.85),
        Beat::new(0.74).opacity(1.).scale(1.13).rotate(0.14),
        Beat::new(1.54).opacity(0.86).scale(0.95),
        Beat::new(3.00).opacity(0.58).scale(0.72).rotate(-0.08),
        Beat::new(4.20).opacity(0.76).scale(0.85),
    ];
    let w = ((width - 48.0).max(0.0) * 0.79).min(if compact { 410.0 } else { 620.0 });
    let unit = w / 45.;
    // The i begins at column 20. Keep the spark on its own small surface.
    let mut spark = el().key("wazi-ember").size(unit * 1.8, unit * 1.8)
        .pin(Some(unit * 19.6), Some(0.), None, None)
        .pixels_fit(ember(p.dark), SurfaceFit::Fit).inert();
    if !reduced {
        spark = spark.sequence(Sequence::new(TWINKLE).repeating().fps(30.));
    }
    let mut mark = el().key("wazi-wordmark").role("img").label("Wazi Code")
        .size(w, unit * 7.).pixels_fit(wordmark(p.dark), SurfaceFit::Fit).child(spark);
    if !reduced {
        mark = mark.sequence(Sequence::new(INTRO).release().fps(60.));
    }
    row().key("wazi-header").center().w_full().child(mark)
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
        format!("Free models · {free}")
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
