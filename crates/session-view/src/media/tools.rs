//! Tool-call image gallery aware of the timeline media experiment (`opencode#68464`):
//! hides images already claimed by a reply (`dedupe == Reply`) and renders 88 pt `Fill` tiles
//! while keeping Rune's default bento grid untouched whenever `transcript_media` is off.

use std::sync::Arc;

use opencode_kit::model::Attachment;
use rune::{El, SurfaceFit, col, el, row};

use crate::TimelineHost;
use crate::images::{
    Strip as LightboxStrip, TileState, bento, classify_tile, failed_tile_icon, failed_tile_label,
    gallery, opens, shows, tile_ring, unavailable_chip,
};
use crate::media::turn::shown_tool_images;
use crate::palette::Pal;
const SMALL: rune::TextStyle = rune::TextStyle::new(12.0, 440.0).lh(16.0);

const TILE_H: f32 = 88.0;

pub(crate) fn gallery_for_tool<S: TimelineHost>(
    s: &S,
    p: &Pal,
    key: &str,
    files: &[Attachment],
    named: &[String],
) -> Option<El> {
    if !s.transcript_media() {
        return gallery(s, p, key, files, false, 0.0, None);
    }
    let images: Vec<&Attachment> = shown_tool_images(files, named)
        .into_iter()
        .filter(|&f| shows(std::slice::from_ref(f)))
        .collect();
    if images.is_empty() {
        return None;
    }

    let hide_key = format!("img-hidden:{key}");
    let images_visible = crate::disclosure::is_open(s, &hide_key, true);
    let count = images.len();
    let label = if count == 1 { "1 image".to_owned() } else { format!("{count} images") };
    let toggle_text = if images_visible { format!("Hide {label}") } else { format!("Show {label}") };
    let toggle = row()
        .key(format!("{key}-img-toggle"))
        .role("button")
        .label(toggle_text.clone())
        .help(if images_visible { "Hide images" } else { "Show images" })
        .cursor(rune::Cursor::Pointer)
        .gap(6.0)
        .center_y()
        .px(8.0)
        .h(26.0)
        .radius(8.0)
        .hover_group()
        .hover_motion(crate::style::HOVER_FADE, crate::style::HOVER_FADE)
        .on_press(crate::disclosure::set_instant::<S>(hide_key.clone(), true, hide_key.clone()))
        .child(rune::icon(&crate::images::OUTLINE_PHOTO, 13.0).color(p.icon_muted))
        .child(rune::text(toggle_text).font(SMALL).color(p.muted));
    let toggle_row = row().key(format!("{key}-img-toggle-row")).w_full().child(toggle);
    if !images_visible {
        return Some(col().key(format!("{key}-hidden")).w_full().pb(4.0).child(toggle_row));
    }

    let strip: Arc<[Attachment]> = images.iter().map(|&f| f.clone()).collect();
    let store = s.media_store();
    let mut items = row().key(key.to_owned()).w_full().gap(8.0).flex_wrap().items_end();
    let mut has_tiles = false;
    let mut chips = Vec::new();
    for (i, f) in images.into_iter().enumerate() {
        let k = format!("img-{i}");
        let (nat_w, nat_h) = store.thumbnail_size(f);
        let aspect = (nat_w / nat_h.max(1.0)).clamp(0.5, 2.5);
        let max_w = crate::genui::width(s).max(TILE_H);
        let w = (TILE_H * aspect).clamp(TILE_H * 0.6, max_w).round();
        let h = TILE_H;
        let max_pt = w.max(h).max(240.0);
        let ring = tile_ring("border", p.border);
        let base = el().key(k.clone()).label(f.name.clone()).size(w, h).radius(bento::RADIUS).fill(p.layer2);
        match classify_tile(store, f, max_pt) {
            TileState::Ready(img) => {
                has_tiles = true;
                let thumb = base.pixels_fit(img.pixels(), SurfaceFit::Fill).child(ring);
                let held = el().key(format!("{k}-held")).size(w, h);
                items = items.child(
                    opens(s, thumb, held, LightboxStrip::new(key, strip.clone(), i), img, None)
                        .cursor(rune::Cursor::ZoomIn),
                );
            }
            TileState::Loading => {
                has_tiles = true;
                items = items.child(base.child(ring));
            }
            TileState::Failed => {
                has_tiles = true;
                let err_label = failed_tile_label();
                let failed = base.center().child(failed_tile_icon(p)).child(ring);
                if f.media.is_some() {
                    let retry = f.clone();
                    items = items.child(
                        failed
                            .role("button")
                            .label(err_label)
                            .cursor(rune::Cursor::Pointer)
                            .on_press(move |s: &mut S, tx: &mut rune::Tx| {
                                tx.instant();
                                s.media_store().retry(&retry);
                            }),
                    );
                } else {
                    items = items.child(failed.role("img").label(err_label));
                }
            }
            TileState::Unavailable => chips.push(unavailable_chip(p, k, f)),
        }
    }
    let mut out = col().w_full().pb(8.0).gap(8.0);
    out = out.child(toggle_row);
    if has_tiles {
        out = out.child(items);
    }
    if !chips.is_empty() {
        out = out.child(row().key(format!("{key}-chips")).w_full().gap(8.0).flex_wrap().children(chips));
    }
    Some(out)
}
