//! ScoreArt Reader: the same app, only for reading. One bar with open, save as PDF, play, zoom
//! and view; the score cannot be changed (the session refuses every editing command), clicks
//! only select, and an opened PDF is shown with the music read from it.

use egui::{Key, Modifiers, RichText, Sense, Vec2};
use serde_json::json;

use crate::ScoreApp;
use crate::i18n::{self, t};
use crate::icons::{self, Ico};
use crate::ribbon::{disabled, frame_for};
use crate::theme::Tokens;

/// One icon button of the bar.
fn button(ui: &mut egui::Ui, ico: Ico, tip: &str, on: bool, enabled: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::splat(30.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let resp = resp.on_hover_text(i18n::keys(tip));
    let resp = if enabled { resp } else { disabled(resp) };
    let (fg, bg) = frame_for(ui, &resp, on);
    ui.painter().rect_filled(rect, 5.0, bg);
    icons::paint(ui.painter(), rect.shrink(6.0), ico, fg);
    resp.clicked()
}

/// The reader's only bar.
pub fn bar(app: &mut ScoreApp, ui: &mut egui::Ui) {
    let tk = Tokens::get(ui.ctx());
    egui::Panel::top("reader_bar")
        .exact_size(42.0)
        .frame(
            egui::Frame::NONE
                .fill(tk.toolbar)
                .inner_margin(egui::Margin::symmetric(10, 5)),
        )
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(RichText::new("ScoreArt Reader").strong().color(tk.accent));
                ui.add_space(10.0);
                if !app.host.embedded() && button(ui, Ico::Open, t("Open…    Ctrl+O"), false, true) {
                    app.host.request_open();
                }
                if button(ui, Ico::Export, t("Save as PDF"), false, true) {
                    crate::panels::export(app, "pdf");
                }
                ui.separator();
                let playing = app.is_playing();
                let tip = if playing {
                    t("Stop (Space)")
                } else {
                    t("Play from the selection (Space)")
                };
                if button(
                    ui,
                    if playing { Ico::Stop } else { Ico::Play },
                    tip,
                    playing,
                    true,
                ) {
                    app.toggle_playback();
                }
                ui.separator();
                if button(ui, Ico::ZoomOut, t("Zoom out    Ctrl+-"), false, true) {
                    app.set_zoom(app.zoom / 1.15);
                }
                if button(ui, Ico::ZoomIn, t("Zoom in    Ctrl+="), false, true) {
                    app.set_zoom(app.zoom * 1.15);
                }
                if button(ui, Ico::Zoom100, t("Zoom 100%    Ctrl+0"), false, true) {
                    app.set_zoom(7.5);
                }
                ui.separator();
                for (v, ico, tip) in [
                    (scoreart_engine::View::Page, Ico::Page, t("Page")),
                    (
                        scoreart_engine::View::Horizontal,
                        Ico::Horizontal,
                        t("Continuous"),
                    ),
                    (scoreart_engine::View::Vertical, Ico::Vertical, t("Vertical")),
                ] {
                    if button(ui, ico, tip, app.session.view == v, true) {
                        let mode = match v {
                            scoreart_engine::View::Page => "page",
                            scoreart_engine::View::Horizontal => "horizontal",
                            scoreart_engine::View::Vertical => "vertical",
                        };
                        app.run("view.mode", json!({ "mode": mode }));
                    }
                }
                if app.session.reference.is_some() {
                    ui.separator();
                    if ui
                        .selectable_label(app.reference.show, "PDF")
                        .on_hover_text(t("Show the PDF next to the score"))
                        .clicked()
                    {
                        crate::reference::toggle(app);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for l in i18n::Lang::ALL.into_iter().rev() {
                        if ui
                            .selectable_label(i18n::lang() == l, l.code().to_uppercase())
                            .on_hover_text(l.name())
                            .clicked()
                        {
                            app.set_language(l);
                        }
                    }
                    ui.add_space(ui.available_width() / 2.0 - 160.0);
                    ui.label(RichText::new(&app.session.file_name).strong());
                });
            });
        });
}

/// Keys in the reader: playing, moving the selection, zoom, open and copy.
pub fn key(app: &mut ScoreApp, ctx: &egui::Context, key: Key, m: Modifiers) {
    let plain = !m.command && !m.alt && !m.shift;
    let cmd_only = m.command && !m.alt && !m.shift;
    match key {
        Key::Space if plain => app.toggle_playback(),
        Key::Escape if app.is_playing() => app.stop_playback(),
        Key::Escape => app.run("edit.escape", json!({})),
        Key::ArrowRight if plain => app.run("select.next", json!({})),
        Key::ArrowLeft if plain => app.run("select.prev", json!({})),
        Key::ArrowRight if cmd_only => app.run("select.next-measure", json!({})),
        Key::ArrowLeft if cmd_only => app.run("select.prev-measure", json!({})),
        Key::ArrowDown if m.command && m.alt => app.run("select.staff-down", json!({})),
        Key::ArrowUp if m.command && m.alt => app.run("select.staff-up", json!({})),
        Key::A if cmd_only => app.run("select.all", json!({})),
        Key::C if cmd_only => app.copy(ctx, false),
        Key::O if cmd_only && !app.host.embedded() => app.host.request_open(),
        Key::Equals | Key::Plus if m.command => app.set_zoom(app.zoom * 1.15),
        Key::Minus if m.command => app.set_zoom(app.zoom / 1.15),
        Key::Num0 if cmd_only => app.set_zoom(7.5),
        _ => {}
    }
}

/// An opened PDF: its music read into a score and the PDF shown beside it; when no music can
/// be read from it (a scan), only the PDF.
pub fn open_pdf(app: &mut ScoreApp, name: &str, bytes: &[u8]) {
    app.stop_playback();
    let converted = app.session.open_pdf(name, bytes, true);
    let result = match converted {
        Ok(()) => Ok(()),
        Err(_) => app.session.open_pdf(name, bytes, false),
    };
    match result {
        Ok(()) => {
            app.session.dirty = false;
            app.reference.show = true;
            app.scroll_to_cursor = true;
        }
        Err(e) => app.session.status = e.to_string(),
    }
}
