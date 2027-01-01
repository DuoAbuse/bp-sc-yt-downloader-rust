//! Layout (b): topbar / 268px control rail / planbar + table + compare
//! strip / log strip. Dark by default, light as a setting.
//!
//! Painting is mostly absolute (gallop text + pills) so the table keeps
//! maximum width while every control stays one click away in the rail.

use egui::{
    Color32, Context, FontData, FontDefinitions, FontFamily, FontId, FontSelection, Frame, Margin,
    RichText, Rounding, ScrollArea, SidePanel, Stroke, Style, TextWrapMode, TopBottomPanel, Ui,
    Visuals, Vec2, WidgetText,
};

use crate::config::Config;
use crate::links;
use crate::matcher::{self, Batch};
use crate::mock;
use crate::model::{MatchTier, PlanRow, Platform};
use crate::plan::Plan;
use crate::routing::Routed;
use crate::tools;
use std::sync::{mpsc, Arc, Mutex};

const RAIL_W: f32 = 268.0;
const TOPBAR_H: f32 = 42.0;
const LOG_H: f32 = 36.0;
const PLANBAR_H: f32 = 44.0;
const STRIP_H: f32 = 150.0;
const PITCH: f32 = 34.0;
const HDR_H: f32 = 26.0;

// ---------------------------------------------------------------- palette

struct Pal {
    bg: Color32,
    bg2: Color32,
    band: Color32,
    line: Color32,
    text: Color32,
    text2: Color32,
    text3: Color32,
    accent: Color32,
    sel: Color32,
    cut: Color32,
    ask: Color32,
    weak: Color32,
    bp: Color32,
    bp_dim: Color32,
    sc: Color32,
    sc_dim: Color32,
    yt: Color32,
    yt_dim: Color32,
    green: Color32,
    blue: Color32,
    red: Color32,
    logbg: Color32,
}

fn pal_light() -> Pal {
    Pal {
        bg: Color32::from_rgb(0xf3, 0xf4, 0xf7),
        bg2: Color32::from_rgb(0xff, 0xff, 0xff),
        band: Color32::from_rgb(0xec, 0xed, 0xf2),
        line: Color32::from_rgb(0xd8, 0xda, 0xe2),
        text: Color32::from_rgb(0x22, 0x25, 0x2c),
        text2: Color32::from_rgb(0x4a, 0x4e, 0x5a),
        text3: Color32::from_rgb(0x66, 0x6b, 0x78),
        accent: Color32::from_rgb(0x3b, 0x63, 0xe0),
        sel: Color32::from_rgba_unmultiplied(0x3b, 0x63, 0xe0, 22),
        cut: Color32::from_rgb(0xd2, 0x5a, 0x4e),
        ask: Color32::from_rgb(0xb0, 0x83, 0x2e),
        weak: Color32::from_rgb(0xa8, 0x84, 0x2f),
        bp: Color32::from_rgb(0x1e, 0x85, 0x4a),
        bp_dim: Color32::from_rgba_unmultiplied(0x1e, 0x85, 0x4a, 24),
        sc: Color32::from_rgb(0xc2, 0x4d, 0x11),
        sc_dim: Color32::from_rgba_unmultiplied(0xc2, 0x4d, 0x11, 24),
        yt: Color32::from_rgb(0xc8, 0x38, 0x3e),
        yt_dim: Color32::from_rgba_unmultiplied(0xc8, 0x38, 0x3e, 24),
        green: Color32::from_rgb(0x22, 0x86, 0x4c),
        blue: Color32::from_rgb(0x3b, 0x63, 0xe0),
        red: Color32::from_rgb(0xc8, 0x38, 0x3e),
        logbg: Color32::from_rgb(0x22, 0x24, 0x2b),
    }
}

fn pal_dark() -> Pal {
    Pal {
        bg: Color32::from_rgb(0x1b, 0x1d, 0x22),
        bg2: Color32::from_rgb(0x25, 0x27, 0x2e),
        band: Color32::from_rgb(0x1a, 0x1c, 0x21),
        line: Color32::from_rgb(0x31, 0x34, 0x3d),
        text: Color32::from_rgb(0xe6, 0xe8, 0xee),
        text2: Color32::from_rgb(0x9a, 0xa0, 0xae),
        text3: Color32::from_rgb(0x76, 0x7c, 0x8a),
        accent: Color32::from_rgb(0x4f, 0x7c, 0xff),
        sel: Color32::from_rgb(0x2b, 0x3a, 0x52),
        cut: Color32::from_rgb(0xe5, 0x76, 0x6b),
        ask: Color32::from_rgb(0xc9, 0x9a, 0x3f),
        weak: Color32::from_rgb(0xe8, 0xc4, 0x6a),
        bp: Color32::from_rgb(0x2e, 0xa8, 0x64),
        bp_dim: Color32::from_rgba_unmultiplied(0x2e, 0xa8, 0x64, 26),
        sc: Color32::from_rgb(0xf2, 0x65, 0x22),
        sc_dim: Color32::from_rgba_unmultiplied(0xf2, 0x65, 0x22, 26),
        yt: Color32::from_rgb(0xe8, 0x48, 0x4f),
        yt_dim: Color32::from_rgba_unmultiplied(0xe8, 0x48, 0x4f, 26),
        green: Color32::from_rgb(0x53, 0xc0, 0x8a),
        blue: Color32::from_rgb(0x8f, 0xb2, 0xff),
        red: Color32::from_rgb(0xe5, 0x76, 0x6b),
        logbg: Color32::from_rgb(0x13, 0x15, 0x1a),
    }
}

// ------------------------------------------------------------------ fonts

fn setup_fonts(cx: &Context) {
    // egui/epaint 0.29 has no font-weight resolution (epaint text/fonts.rs:
    // "TODO(emilk): weight (bold), italics") - the first family key wins for
    // all text, so regular sits at index 0 and bold resolves automatically
    // once egui grows weight support.
    let mut f = FontDefinitions::default();
    f.font_data.insert(
        "__jbmono".into(),
        FontData::from_static(include_bytes!("fonts/JetBrainsMono-Regular.ttf")).into(),
    );
    f.font_data.insert(
        "__jbmono_b".into(),
        FontData::from_static(include_bytes!("fonts/JetBrainsMono-Bold.ttf")).into(),
    );
    for fam in [FontFamily::Proportional, FontFamily::Monospace] {
        let e = f.families.entry(fam).or_default();
        e.insert(0, "__jbmono".into());
        e.push("__jbmono_b".into());
    }
    f.families
        .entry(FontFamily::Name("__jbmono".into()))
        .or_default()
        .push("__jbmono".into());
    f.families
        .entry(FontFamily::Name("__jbmono_b".into()))
        .or_default()
        .push("__jbmono_b".into());
    cx.set_fonts(f);
}

fn apply_style(mut s: Style, p: &Pal) -> Style {
    s.spacing.item_spacing = Vec2::new(8.0, 6.0);
    s.spacing.window_margin = Margin::same(10.0);
    s.visuals.panel_fill = p.bg;
    s.visuals.faint_bg_color = p.band;
    s.visuals.window_fill = p.bg2;
    s.visuals.extreme_bg_color = p.band;
    s.visuals.selection.bg_fill = p.sel;
    s.visuals.override_text_color = Some(p.text);
    s
}

// ------------------------------------------------------------- text tools

fn measure(ui: &Ui, rt: RichText) -> f32 {
    WidgetText::from(rt)
        .into_galley(ui, Some(TextWrapMode::Extend), 1e6, FontSelection::Default)
        .size()
        .x
}

/// Shorten `s` with a trailing ellipsis until it paints on ONE line
/// within `max_w` (Extend wrap would otherwise bleed into neighbours).
fn fit1(ui: &Ui, s: &str, size: f32, max_w: f32) -> String {
    if measure(ui, RichText::new(s).size(size).monospace()) <= max_w {
        return s.to_string();
    }
    let mut n = s.chars().count();
    while n > 1 {
        n -= 1;
        let t: String = s.chars().take(n).collect();
        if measure(ui, RichText::new(format!("{t}\u{2026}")).size(size).monospace()) <= max_w {
            return format!("{t}\u{2026}");
        }
    }
    "\u{2026}".to_string()
}

/// Paint text vertically centered on `cy`; returns painted width.
fn paint_t(ui: &Ui, x: f32, cy: f32, rt: RichText, max_w: f32) -> f32 {
    let gal = WidgetText::from(rt)
        .into_galley(ui, Some(TextWrapMode::Extend), max_w, FontSelection::Default);
    let (w, h) = (gal.size().x, gal.size().y);
    ui.painter()
        .galley(egui::pos2(x, cy - h / 2.0), gal, Color32::TRANSPARENT);
    w.min(max_w)
}

/// Galley height of `rt` wrapped at `max_w` - the cy step for stacked
/// lines. paint_t returns WIDTH (the table's x-advancers need it), so a
/// stacked strip line must ask here, not reuse the return value.
fn text_h(ui: &Ui, rt: RichText, max_w: f32) -> f32 {
    WidgetText::from(rt)
        .into_galley(ui, Some(TextWrapMode::Extend), max_w, FontSelection::Default)
        .size()
        .y
}

fn pill(ui: &Ui, rect: egui::Rect, fill: Color32, border: Option<Color32>, r: f32) {
    ui.painter().rect_filled(rect, Rounding::same(r), fill);
    if let Some(c) = border {
        ui.painter()
            .rect_stroke(rect, Rounding::same(r), Stroke::new(1.0_f32, c));
    }
}

/// Left-anchored pill with text; returns its width.
fn pill_text(ui: &Ui, x: f32, cy: f32, txt: RichText, fill: Color32, border: Option<Color32>, pad: f32) -> f32 {
    let w = measure(ui, txt.clone()) + pad * 2.0;
    let rect = egui::Rect::from_min_size(egui::pos2(x, cy - 11.0), Vec2::new(w, 22.0));
    pill(ui, rect, fill, border, 11.0);
    paint_t(ui, rect.min.x + pad, cy, txt, w - pad * 2.0);
    w
}

fn btn_w(ui: &Ui, label: &str) -> f32 {
    measure(ui, RichText::new(label).size(11.5).monospace()) + 22.0
}

/// Left-anchored outlined button; returns (width, clicked).
fn button_pill(ui: &mut Ui, pal: &Pal, x: f32, cy: f32, label: &str, col: Color32, id: &str) -> (f32, bool) {
    let txt = RichText::new(label).size(11.5).color(col).monospace();
    let w = measure(ui, txt.clone()) + 22.0;
    let rect = egui::Rect::from_min_size(egui::pos2(x, cy - 14.0), Vec2::new(w, 28.0));
    let resp = ui.interact(rect, ui.make_persistent_id(id), egui::Sense::click());
    pill(ui, rect, pal.bg2, Some(col), 7.0);
    if resp.hovered() {
        ui.painter()
            .rect_stroke(rect, Rounding::same(7.0), Stroke::new(1.6_f32, col));
    }
    paint_t(ui, rect.center().x - measure(ui, txt.clone()) / 2.0, cy, txt, w);
    (w, resp.clicked())
}

fn table_cols(w: f32) -> [f32; 9] {
    let idx = 34.0;
    let frm = 92.0;
    let dur = 56.0;
    let fmt = 52.0;
    let quota = 112.0;
    let why = (w * 0.24).clamp(170.0, 340.0);
    let x0 = 14.0;
    let mid = ((w - x0 - idx - frm - dur * 2.0 - fmt - quota - why - 14.0) / 2.0).max(90.0);
    let mut xs = [0.0f32; 9];
    xs[0] = x0;
    xs[1] = x0 + idx;
    xs[2] = x0 + idx + frm;
    xs[3] = xs[2] + mid;
    xs[4] = xs[3] + mid;
    xs[5] = xs[4] + dur;
    xs[6] = xs[5] + dur;
    xs[7] = xs[6] + fmt;
    xs[8] = xs[7] + quota;
    xs
}

// ------------------------------------------------------------------- app

pub struct App {
    cfg: Config,
    plan: Plan,
    sel: usize,
    accepted: bool,
    log: Vec<(String, String)>,
    light: bool,
    // rail controls, mirrored from cfg
    save_to: String,
    folder: bool,
    format: usize,
    quality: usize,
    embed_tags: bool,
    embed_cover: bool,
    retry_drm: bool,
    skip_dl: bool,
    random_pause: bool,
    pause_min: f64,
    pause_max: f64,
    retry_rl: bool,
    cookie_src: usize,
    cookie_file: String,
    weak_edit_sc: bool,
    auto_weak: bool,
    beatport_aac: bool,
    beatport_only: bool,
    overflow: usize,
    dur_tol: f64,
    bp_throttle: f64,
    redo_flac: bool,
    clean: [bool; 9],
    rb_sync: bool,
    rb_folder: String,
    // state
    url: String,
    /// A worker is resolving the pasted links; the rx arrives with the
    /// Batch (plan + routed rows + events).
    busy: bool,
    rx: Option<mpsc::Receiver<Batch>>,
    /// Startup tool-check log lines (a queue, drained by update()).
    startup_log: Arc<Mutex<Vec<(String, String)>>>,
    /// The routed rows behind the current plan (empty for the mock).
    routed: Vec<Routed>,
}

const FORMATS: [&str; 6] = ["flac", "mp3", "m4a", "opus", "keep", "mp4"];
const QUALITIES: [&str; 5] = ["best", "320", "256", "192", "128"];
const COOKIES: [&str; 5] = ["zen", "firefox", "chrome", "edge", "file"];
const OVERFLOWS: [&str; 3] = ["sc", "aac", "wait"];
const LANES: [(&str, &str); 3] = [
    ("auto", "auto"),
    ("my_streaming", "my streaming"),
    ("pro_demo", "pro (demo)"),
];
const CLEAN_LABELS: [&str; 9] = [
    "freedl", "premiere", "credit", "censor", "mangled", "buymark", "official", "promoout", "fold",
];

fn idx_of(list: &[&str], val: &str) -> usize {
    list.iter().position(|s| *s == val).unwrap_or(0)
}

impl App {
    pub fn new(cc: &eframe::CreationContext, cfg: Config) -> Self {
        setup_fonts(&cc.egui_ctx);
        let clean = [
            cfg.clean_freedl,
            cfg.clean_premiere,
            cfg.clean_credit,
            cfg.clean_censor,
            cfg.clean_mangled,
            cfg.clean_buymark,
            cfg.clean_official,
            cfg.clean_promoout,
            cfg.clean_fold,
        ];
        let app = Self {
            startup_log: {
                // pyw _startup_updates (L13818) + grill q5/q13 install-if-
                // missing: one best-effort startup pass - ensure both tools
                // exist, version-check both, warn about Node. It logs a
                // stream of lines rather than one Batch, so the thread
                // pushes into a shared queue that update() drains.
                let startup_log = Arc::new(Mutex::new(Vec::new()));
                let sl = Arc::clone(&startup_log);
                std::thread::spawn(move || {
                    tools::startup_tool_check(&mut |msg| {
                        if let Ok(mut q) = sl.lock() {
                            q.push(("info".to_string(), msg.to_string()));
                        }
                    });
                });
                startup_log
            },
            light: cfg.theme == "light",
            save_to: cfg.save_to.clone(),
            folder: cfg.subfolder_per_playlist,
            format: idx_of(&FORMATS, &cfg.format),
            quality: idx_of(&QUALITIES, &cfg.quality),
            embed_tags: cfg.embed_tags,
            embed_cover: cfg.embed_cover,
            retry_drm: cfg.retry_drm_youtube,
            skip_dl: cfg.skip_downloaded,
            random_pause: cfg.random_pause,
            pause_min: cfg.pause_min,
            pause_max: cfg.pause_max,
            retry_rl: cfg.retry_rate_limited,
            cookie_src: idx_of(&COOKIES, &cfg.cookie_source),
            cookie_file: cfg.cookie_file.clone(),
            weak_edit_sc: cfg.weak_edit_to_sc,
            auto_weak: cfg.auto_confirm_weak,
            beatport_aac: cfg.beatport_aac_256,
            beatport_only: cfg.beatport_only,
            overflow: idx_of(&OVERFLOWS, &cfg.overflow),
            dur_tol: cfg.duration_tol_s,
            bp_throttle: cfg.bp_throttle_s,
            redo_flac: cfg.beatport_redo_flac,
            clean,
            rb_sync: cfg.rekordbox_sync,
            rb_folder: cfg.rekordbox_folder.clone(),
            url: String::new(),
            plan: Plan {
                rows: mock::rows(),
                doc: None,
                conf: vec![true; 8],
            },
            sel: 0,
            accepted: false,
            log: mock::log(),
            busy: false,
            rx: None,
            routed: Vec::new(),
            cfg,
        };
        app
    }

    fn push_cfg(&mut self) {
        self.cfg.save_to = self.save_to.clone();
        self.cfg.subfolder_per_playlist = self.folder;
        self.cfg.format = FORMATS[self.format].into();
        self.cfg.quality = QUALITIES[self.quality].into();
        self.cfg.mp3_bitrate = if QUALITIES[self.quality] == "best" {
            "320".into()
        } else {
            QUALITIES[self.quality].into()
        };
        self.cfg.embed_tags = self.embed_tags;
        self.cfg.embed_cover = self.embed_cover;
        self.cfg.retry_drm_youtube = self.retry_drm;
        self.cfg.skip_downloaded = self.skip_dl;
        self.cfg.random_pause = self.random_pause;
        self.cfg.pause_min = self.pause_min;
        self.cfg.pause_max = self.pause_max;
        self.cfg.retry_rate_limited = self.retry_rl;
        self.cfg.cookie_source = COOKIES[self.cookie_src].into();
        self.cfg.cookie_file = self.cookie_file.clone();
        self.cfg.weak_edit_to_sc = self.weak_edit_sc;
        self.cfg.auto_confirm_weak = self.auto_weak;
        self.cfg.beatport_aac_256 = self.beatport_aac;
        self.cfg.beatport_only = self.beatport_only;
        self.cfg.overflow = OVERFLOWS[self.overflow].into();
        self.cfg.duration_tol_s = self.dur_tol;
        self.cfg.bp_throttle_s = self.bp_throttle;
        self.cfg.beatport_redo_flac = self.redo_flac;
        self.cfg.clean_freedl = self.clean[0];
        self.cfg.clean_premiere = self.clean[1];
        self.cfg.clean_credit = self.clean[2];
        self.cfg.clean_censor = self.clean[3];
        self.cfg.clean_mangled = self.clean[4];
        self.cfg.clean_buymark = self.clean[5];
        self.cfg.clean_official = self.clean[6];
        self.cfg.clean_promoout = self.clean[7];
        self.cfg.clean_fold = self.clean[8];
        self.cfg.rekordbox_sync = self.rb_sync;
        self.cfg.rekordbox_folder = self.rb_folder.clone();
    }

    fn log(&mut self, tag: &str, msg: &str) {
        self.log.push((tag.into(), msg.into()));
        if self.log.len() > 200 {
            self.log.drain(..self.log.len() - 200);
        }
    }

    fn accept_all(&mut self) {
        let mut n = 0;
        for r in &mut self.plan.rows {
            if r.tier.is_weak() {
                r.tier = MatchTier::Strong;
                n += 1;
            }
        }
        self.accepted = true;
        self.log("ok", &format!("[plan] {n} weak confirmed - plan locked"));
    }

    fn reject_all(&mut self) {
        let mut n = 0;
        for r in &mut self.plan.rows {
            if r.tier.is_weak() {
                r.tier = MatchTier::Exact;
                r.quota = "F \u{2192} SC".into();
                n += 1;
            }
        }
        self.accepted = true;
        self.log("ok", &format!("[plan] {n} weak rejected - SC fallback"));
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        let pal = if self.light { pal_light() } else { pal_dark() };
        let base = if self.light {
            Style {
                visuals: Visuals::light(),
                ..Default::default()
            }
        } else {
            Style {
                visuals: Visuals::dark(),
                ..Default::default()
            }
        };
        let style = apply_style(base, &pal);
        ctx.set_style(style);

        // ----------------------------------------- startup tool-check log
        let startup_lines: Vec<(String, String)> = {
            let mut q = self.startup_log.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *q)
        };
        for (tag, msg) in &startup_lines {
            self.log(tag, msg);
        }

        // ------------------------------------------- matcher worker poll
        if let Some(rx) = self.rx.as_ref() {
            match rx.try_recv() {
                Ok(b) => {
                    self.rx = None;
                    self.busy = false;
                    for (tag, msg) in &b.events {
                        self.log(tag, msg);
                    }
                    self.routed = b.routed;
                    self.plan = b.plan;
                    self.sel = 0;
                    self.accepted = false;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    // keep the UI hot while the worker resolves
                    ctx.request_repaint();
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.busy = false;
                    self.log("warn", "[plan] worker died without a plan");
                }
            }
        }

        // ---------------------------------------------------- log strip
        TopBottomPanel::bottom("log")
            .frame(
                Frame::none().fill(pal.logbg)
                    .inner_margin(Margin::same(0.0))
                    .stroke(Stroke::new(1.0_f32, pal.line))
                    .shadow(egui::epaint::Shadow::NONE),
            )
            .show(ctx, |ui| {
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), LOG_H), egui::Sense::hover());
                if let Some((tag, msg)) = self.log.last().cloned() {
                    let cy = rect.center().y;
                    let mut x = rect.min.x + 12.0;
                    let col = match tag.as_str() {
                        "ok" => pal.green,
                        "dl" => pal.blue,
                        "skip" => pal.text3,
                        _ => pal.text2,
                    };
                    let t1 = RichText::new(format!("[{tag}]")).size(11.5).color(col).monospace();
                    x += paint_t(ui, x, cy, t1.clone(), 200.0) + 6.0;
                    paint_t(
                        ui,
                        x,
                        cy,
                        RichText::new(msg).size(11.5).color(pal.text2).monospace(),
                        rect.max.x - x - 24.0,
                    );
                }
            });

        // --------------------------------------------------------- rail
        SidePanel::left("rail")
            .exact_width(RAIL_W)
            .resizable(false)
            .frame(
                Frame::none().fill(pal.bg)
                    .inner_margin(Margin {
                        left: 12.0,
                        right: 10.0,
                        top: 8.0,
                        bottom: 8.0,
                    })
                    .stroke(Stroke::new(1.0_f32, pal.line))
                    .shadow(egui::epaint::Shadow::NONE),
            )
            .show(ctx, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.rail(ui, &pal);
                    });
            });

        // ------------------------------------------------------- topbar
        TopBottomPanel::top("topbar")
            .frame(
                Frame::none().fill(pal.bg2)
                    .inner_margin(Margin::same(0.0))
                    .stroke(Stroke::new(1.0_f32, pal.line))
                    .shadow(egui::epaint::Shadow::NONE),
            )
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), TOPBAR_H),
                    egui::Sense::hover(),
                );
                let cy = rect.center().y;
                let mut x = rect.min.x + 14.0;
                // brand mark
                ui.painter().rect_filled(
                    egui::Rect::from_center_size(egui::pos2(x + 11.0, cy), Vec2::splat(22.0)),
                    Rounding::same(6.0),
                    pal.accent,
                );
                let logo = RichText::new("\u{25bc}").size(12.0).color(Color32::WHITE).monospace();
                let lw = measure(ui, logo.clone());
                paint_t(ui, x + 11.0 - lw / 2.0, cy, logo, 40.0);
                x += 32.0;
                let brand = RichText::new("bpdl").size(16.0).strong().color(pal.text).monospace();
                x += paint_t(ui, x, cy, brand.clone(), 200.0) + 8.0;
                let sub = RichText::new("beatport \u{00b7} soundcloud \u{00b7} youtube")
                    .size(11.0)
                    .color(pal.text3)
                    .monospace();
                paint_t(ui, x, cy + 1.0, sub, 400.0);

                // right cluster
                let mut rx = rect.max.x - 14.0;
                // theme circle
                let theme_rect =
                    egui::Rect::from_center_size(egui::pos2(rx - 13.0, cy), Vec2::splat(26.0));
                let resp = ui.interact(theme_rect, ui.make_persistent_id("theme"), egui::Sense::click());
                ui.painter().circle_filled(theme_rect.center(), 13.0, pal.band);
                ui.painter().circle_stroke(
                    theme_rect.center(),
                    13.0,
                    Stroke::new(1.0_f32, if resp.hovered() { pal.accent } else { pal.line }),
                );
                let icon = RichText::new(if self.light { "\u{263e}" } else { "\u{2600}" })
                    .size(13.0)
                    .color(pal.text2)
                    .monospace();
                let iw = measure(ui, icon.clone());
                paint_t(ui, theme_rect.center().x - iw / 2.0, cy, icon, 40.0);
                if resp.clicked() {
                    self.light = !self.light;
                    self.cfg.theme = if self.light { "light".into() } else { "dark".into() };
                    self.push_cfg();
                    self.cfg.save();
                    ctx.request_repaint();
                }
                rx -= 26.0 + 16.0;
                // sign-in pill
                let signin = RichText::new("Sign in \u{2197}").size(11.5).color(pal.text2).monospace();
                let sw = measure(ui, signin.clone()) + 20.0;
                let pill_rect =
                    egui::Rect::from_center_size(egui::pos2(rx - sw / 2.0, cy), Vec2::new(sw, 26.0));
                let resp = ui.interact(pill_rect, ui.make_persistent_id("signin"), egui::Sense::click());
                pill(ui, pill_rect, pal.band, Some(if resp.hovered() { pal.accent } else { pal.line }), 13.0);
                paint_t(ui, pill_rect.center().x - measure(ui, signin.clone()) / 2.0, cy, signin, sw);
                rx -= sw + 16.0;
                // quota pill
                let quota = RichText::new("BP quota 8/10 \u{00b7} 2 credits")
                    .size(11.5)
                    .color(pal.text2)
                    .monospace();
                let qw = measure(ui, quota.clone()) + 20.0;
                let q_rect =
                    egui::Rect::from_center_size(egui::pos2(rx - qw / 2.0, cy), Vec2::new(qw, 26.0));
                pill(ui, q_rect, pal.band, Some(pal.line), 13.0);
                paint_t(ui, q_rect.center().x - measure(ui, quota.clone()) / 2.0, cy, quota, qw);
                rx -= qw + 22.0;
                // lane segmented - content-width cells (the design's .seg
                // buttons). The fixed 75px thirds clipped "my streaming"
                // (mono 11 ~= 86px) into the next label.
                let seg_h = 28.0;
                let mut widths = Vec::new();
                for (_, lab) in LANES.iter() {
                    let t = RichText::new(*lab).size(11.0).color(pal.text2).monospace();
                    widths.push(measure(ui, t) + 18.0);
                }
                let seg_w: f32 = widths.iter().sum::<f32>() + 4.0;
                let seg_rect = egui::Rect::from_center_size(
                    egui::pos2(rx - seg_w / 2.0, cy),
                    Vec2::new(seg_w, seg_h),
                );
                pill(ui, seg_rect, pal.band, Some(pal.line), 8.0);
                let mut cx = seg_rect.min.x + 2.0;
                for (i, (val, lab)) in LANES.iter().enumerate() {
                    let cw = widths[i];
                    let cr = egui::Rect::from_min_size(
                        egui::pos2(cx, seg_rect.min.y + 2.0),
                        Vec2::new(cw, seg_rect.height() - 4.0),
                    );
                    let active = self.cfg.lane == *val;
                    let resp =
                        ui.interact(cr, ui.make_persistent_id(("lane", i)), egui::Sense::click());
                    if active {
                        ui.painter().rect_filled(cr, Rounding::same(6.0), pal.accent);
                    }
                    let t = RichText::new(*lab)
                        .size(11.0)
                        .color(if active { Color32::WHITE } else { pal.text2 })
                        .monospace();
                    let tw = measure(ui, t.clone());
                    paint_t(ui, cr.center().x - tw / 2.0, cr.center().y, t, cw);
                    if resp.clicked() && !active {
                        self.cfg.lane = val.to_string();
                        self.cfg.save();
                        ctx.request_repaint();
                    }
                    cx += cw;
                }
            });

        // ------------------------------------------------------ central
        CentralPanelish::show(ctx, &pal, self);
    }
}

/// Central panel split out so `update` stays readable. Takes `&mut App`.
struct CentralPanelish;

impl CentralPanelish {
    fn show(ctx: &Context, pal: &Pal, app: &mut App) {
        egui::CentralPanel::default()
            .frame(
                Frame::central_panel(&ctx.style())
                    .fill(pal.bg)
                    .inner_margin(Margin::same(0.0)),
            )
            .show(ctx, |ui| {
                let all = ui.available_rect_before_wrap();
                let rows = app.plan.rows.clone();
                let (bp, sc, yt, weak, dup) = app.plan.counts();

                // ---- planbar
                let pb = egui::Rect::from_min_size(all.min, Vec2::new(all.width(), PLANBAR_H));
                ui.painter().rect_filled(pb, Rounding::ZERO, pal.band);
                ui.painter().rect_stroke(
                    egui::Rect::from_min_max(
                        egui::pos2(pb.min.x, pb.max.y - 1.0),
                        pb.max,
                    ),
                    Rounding::ZERO,
                    Stroke::new(1.0_f32, pal.line),
                );
                let cy = pb.center().y;
                let mut x = pb.min.x + 12.0;
                x += pill_text(ui, x, cy, RichText::new(format!("\u{25cf} {bp} beatport")).size(11.0).color(pal.bp).monospace(), pal.bp_dim, Some(pal.bp), 8.0) + 8.0;
                x += pill_text(ui, x, cy, RichText::new(format!("\u{25cf} {sc} soundcloud")).size(11.0).color(pal.sc).monospace(), pal.sc_dim, Some(pal.sc), 8.0) + 8.0;
                x += pill_text(ui, x, cy, RichText::new(format!("\u{25cf} {yt} youtube")).size(11.0).color(pal.yt).monospace(), pal.yt_dim, Some(pal.yt), 8.0) + 8.0;
                if dup > 0 {
                    pill_text(ui, x, cy, RichText::new(format!("{dup} dup")).size(11.0).color(pal.text2).monospace(), pal.band, Some(pal.line), 8.0);
                }
                // right: weak chip + buttons (right-anchored)
                let mut right = pb.max.x - 12.0;
                if weak > 0 {
                    let t = RichText::new(format!("{weak} weak")).size(11.0).color(pal.weak).monospace();
                    let w = measure(ui, t.clone()) + 16.0;
                    right -= w;
                    let rect = egui::Rect::from_min_size(egui::pos2(right, cy - 11.0), Vec2::new(w, 22.0));
                    pill(ui, rect, pal.band, Some(pal.weak), 11.0);
                    paint_t(ui, rect.min.x + 8.0, cy, t, w - 16.0);
                    right -= 8.0;
                }
                let wr = btn_w(ui, "Reject all weak");
                right -= wr;
                let (_, c) = button_pill(ui, pal, right, cy, "Reject all weak", pal.red, "rejall");
                if c {
                    app.reject_all();
                    ctx.request_repaint();
                }
                right -= 8.0;
                let wa = btn_w(ui, "Accept all weak");
                right -= wa;
                let (_, c) = button_pill(ui, pal, right, cy, "Accept all weak", pal.green, "accall");
                if c {
                    app.accept_all();
                    ctx.request_repaint();
                }

                // ---- table region
                let tb = egui::Rect::from_min_max(
                    egui::pos2(all.min.x, pb.max.y),
                    egui::pos2(all.max.x, all.max.y - STRIP_H - 2.0),
                );
                // header
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(tb.min, Vec2::new(tb.width(), HDR_H)),
                    Rounding::ZERO,
                    pal.band,
                );
                ui.painter().line_segment(
                    [
                        egui::pos2(tb.min.x, tb.min.y + HDR_H),
                        egui::pos2(tb.max.x, tb.min.y + HDR_H),
                    ],
                    Stroke::new(1.0_f32, pal.line),
                );
                // cols are table-relative; paint_t works in absolute coords
                let cols = table_cols(tb.width()).map(|c| c + tb.min.x);
                {
                    let y = tb.min.y + HDR_H / 2.0;
                    let heads = ["#", "from", "soundcloud track", "beatport track", "sc dur", "bp dur", "fmt", "quota", "why / verdict"];
                    for (i, h) in heads.iter().enumerate() {
                        paint_t(
                            ui,
                            cols[i],
                            y,
                            RichText::new(*h).size(10.0).color(pal.text3).monospace(),
                            300.0,
                        );
                    }
                }
                // rows
                let n = rows.len();
                for (i, row) in rows.iter().enumerate() {
                    let r = egui::Rect::from_min_size(
                        egui::pos2(tb.min.x, tb.min.y + HDR_H + i as f32 * PITCH),
                        Vec2::new(tb.width(), PITCH),
                    );
                    if r.max.y > tb.max.y {
                        break;
                    }
                    let resp = ui.interact(r, ui.make_persistent_id(("row", i)), egui::Sense::click());
                    if i == app.sel {
                        ui.painter().rect_filled(r, Rounding::ZERO, pal.sel);
                        ui.painter().rect_filled(
                            egui::Rect::from_min_max(r.min, egui::pos2(r.min.x + 3.0, r.max.y)),
                            Rounding::ZERO,
                            pal.accent,
                        );
                    } else if resp.hovered() {
                        ui.painter().rect_filled(
                            r,
                            Rounding::ZERO,
                            Color32::from_rgba_unmultiplied(pal.text3.r(), pal.text3.g(), pal.text3.b(), 10),
                        );
                    }
                    if i + 1 < n {
                        ui.painter().line_segment(
                            [
                                egui::pos2(r.min.x, r.max.y),
                                egui::pos2(r.max.x, r.max.y),
                            ],
                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(
                                pal.line.r(), pal.line.g(), pal.line.b(), 120)),
                        );
                    }
                    paint_row(ui, pal, row, r, cols);
                    if resp.clicked() {
                        app.sel = i;
                    }
                }

                // ---- compare strip
                let st = egui::Rect::from_min_max(
                    egui::pos2(all.min.x, tb.max.y + 2.0),
                    all.max,
                );
                paint_strip(ui, pal, st, rows.get(app.sel), app);
            });
    }
}

// ------------------------------------------------------------- row paint

fn paint_row(ui: &Ui, pal: &Pal, row: &PlanRow, r: egui::Rect, cols: [f32; 9]) {
    let cy = r.center().y;
    // idx
    paint_t(
        ui,
        cols[0],
        cy,
        RichText::new(format!("{}", row.idx)).size(11.0).color(pal.text3).monospace(),
        30.0,
    );
    // platform badge
    let (pc, pcd) = match row.from {
        Platform::Beatport => (pal.bp, pal.bp_dim),
        Platform::SoundCloud => (pal.sc, pal.sc_dim),
        Platform::YouTube => (pal.yt, pal.yt_dim),
    };
    let code = RichText::new(row.from.code()).size(10.5).strong().color(pc).monospace();
    let cw = measure(ui, code.clone()) + 14.0;
    let br = egui::Rect::from_min_size(egui::pos2(cols[1], cy - 9.0), Vec2::new(cw, 18.0));
    pill(ui, br, pcd, None, 5.0);
    paint_t(ui, br.min.x + 7.0, cy, code, cw - 14.0);

    // before (+ red cut span)
    let bx = cols[2];
    let bw = cols[3] - cols[2] - 14.0;
    let (pre, cut) = match row.cut_from {
        Some(k) => {
            let k = k.min(row.before.chars().count());
            let (a, b) = row.before.split_at(k);
            (a.to_string(), b.to_string())
        }
        None => (row.before.clone(), String::new()),
    };
    let mut x = bx;
    let cut_w = if !cut.is_empty() {
        measure(ui, RichText::new(&cut).size(12.0).color(pal.cut).monospace())
    } else {
        0.0
    };
    if !pre.is_empty() {
        let pre_fit = fit1(ui, &pre, 12.0, (bw - cut_w - 4.0).max(30.0));
        x += paint_t(
            ui,
            x,
            cy,
            RichText::new(pre_fit).size(12.0).color(pal.text).monospace(),
            bw,
        ) + 2.0;
    }
    if !cut.is_empty() {
        let cut_fit = fit1(ui, &cut, 12.0, (bw - (x - bx)).max(20.0));
        paint_t(
            ui,
            x,
            cy,
            RichText::new(cut_fit).size(12.0).color(pal.cut).monospace(),
            bw - (x - bx),
        );
    }

    // after (+ chips)
    let ax = cols[3];
    let aw = cols[4] - cols[3] - 14.0;
    let chip_w = row
        .after_ask
        .as_ref()
        .map(|ch| {
            let label = if ch == "dup" {
                "dup"
            } else {
                row.ask.as_deref().unwrap_or(ch)
            };
            measure(ui, RichText::new(label).size(10.0).monospace()) + 12.0
        })
        .unwrap_or(0.0);
    let mut x = ax;
    if !row.after.is_empty() {
        let after_fit = fit1(ui, &row.after, 12.0, (aw - chip_w - 8.0).max(30.0));
        x += paint_t(
            ui,
            x,
            cy,
            RichText::new(after_fit).size(12.0).color(pal.text).monospace(),
            aw,
        ) + 8.0;
    }
    if let Some(ch) = &row.after_ask {
        let label = if ch == "dup" {
            "dup".to_string()
        } else {
            row.ask.clone().unwrap_or_else(|| ch.clone())
        };
        let col = if ch == "dup" { pal.text3 } else { pal.ask };
        let t = RichText::new(label).size(10.0).color(col).monospace();
        let cw2 = measure(ui, t.clone()) + 12.0;
        let cr = egui::Rect::from_min_size(
            egui::pos2(x, cy - 8.5),
            Vec2::new(cw2, 17.0),
        );
        pill(
            ui,
            cr,
            Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 26),
            Some(col),
            8.0,
        );
        paint_t(ui, cr.min.x + 6.0, cy, t, cw2 - 12.0);
    }

    // durations
    paint_t(
        ui,
        cols[4],
        cy,
        RichText::new(row.sc_dur.as_deref().unwrap_or("\u{2013}"))
            .size(11.5)
            .color(if row.sc_dur.is_some() { pal.text2 } else { pal.text3 })
            .monospace(),
        dur_w(cols),
    );
    paint_t(
        ui,
        cols[5],
        cy,
        RichText::new(row.bp_dur.as_deref().unwrap_or("\u{2013}"))
            .size(11.5)
            .color(if row.bp_dur.is_some() { pal.text2 } else { pal.text3 })
            .monospace(),
        dur_w(cols),
    );
    // fmt
    paint_t(
        ui,
        cols[6],
        cy,
        RichText::new(&row.fmt).size(10.5).color(pal.text2).monospace(),
        48.0,
    );
    // quota
    let q_fit = fit1(ui, &row.quota, 10.5, cols[8] - cols[7] - 12.0);
    paint_t(
        ui,
        cols[7],
        cy,
        RichText::new(q_fit).size(10.5).color(pal.text2).monospace(),
        cols[8] - cols[7] - 12.0,
    );
    // why
    let why_fit = fit1(ui, &row.why, 10.5, r.max.x - cols[8] - 14.0);
    paint_t(
        ui,
        cols[8],
        cy,
        RichText::new(why_fit).size(10.5).color(pal.text3).monospace(),
        r.max.x - cols[8] - 14.0,
    );
}

fn dur_w(cols: [f32; 9]) -> f32 {
    cols[5] - cols[4] - 10.0
}

// ------------------------------------------------------------ strip paint

fn paint_strip(ui: &mut Ui, pal: &Pal, st: egui::Rect, row: Option<&PlanRow>, app: &mut App) {
    let gap = 8.0;
    let pad = 12.0;
    let card = |ui: &Ui, pal: &Pal, r: egui::Rect| {
        ui.painter().rect_filled(r, Rounding::same(8.0), pal.bg2);
        ui.painter().rect_stroke(r, Rounding::same(8.0), Stroke::new(1.0_f32, pal.line));
    };

    let Some(row) = row else {
        card(ui, pal, st);
        return;
    };

    // Always three cards: source | verdict | BP-or-"no match". A
    // delivery-only row (no BP candidate) keeps the same shape - the
    // source card stands alone, the verdict stays empty, and the right
    // card says "no match" with the reason underneath.
    let total_w = st.width() - pad * 2.0;
    let sc_w = total_w * 0.30;
    let vd_w = total_w * 0.34;
    let bp_w = total_w - sc_w - vd_w - gap * 2.0;
    let x0 = st.min.x + pad;
    let y0 = st.min.y + pad;
    let h = st.height() - pad * 2.0;

    // source card (left): the delivery as-is - SC or YouTube
    let sc_r = egui::Rect::from_min_size(egui::pos2(x0, y0), Vec2::new(sc_w, h));
    card(ui, pal, sc_r);
    let (plat_label, plat_col) = match row.from {
        Platform::SoundCloud => ("SOUNDCLOUD", pal.sc),
        Platform::YouTube => ("YOUTUBE", pal.yt),
        Platform::Beatport => ("BEATPORT", pal.bp),
    };
    let mut cy = sc_r.min.y + 16.0;
    let sc_tw = sc_w - pad * 2.0;
    paint_t(ui, sc_r.min.x + pad, cy, RichText::new(plat_label).size(9.5).color(plat_col).strong().monospace(), sc_w);
    cy += 20.0;
    let sc_t = RichText::new(fit1(ui, &row.before, 12.0, sc_tw)).size(12.0).color(pal.text).monospace();
    paint_t(ui, sc_r.min.x + pad, cy, sc_t.clone(), sc_tw);
    cy += text_h(ui, sc_t, sc_tw).max(16.0) + 4.0;
    paint_t(ui, sc_r.min.x + pad, cy, RichText::new(fit1(ui, &row.sc_sub, 10.5, sc_tw)).size(10.5).color(pal.text3).monospace(), sc_tw);

    // verdict card (middle): empty when there is no BP match to judge
    let vd_r = egui::Rect::from_min_size(egui::pos2(sc_r.max.x + gap, y0), Vec2::new(vd_w, h));
    card(ui, pal, vd_r);
    let mut cy = vd_r.min.y + 16.0;
    let vx = vd_r.min.x + pad;
    paint_t(ui, vx, cy, RichText::new("VERDICT").size(9.5).color(pal.text3).strong().monospace(), vd_w);
    cy += 18.0;
    if !row.bp_title.is_empty() {
            if row.weak_pending {
                let ver = RichText::new("WEAK \u{00b7} pending confirm").size(12.0).color(pal.weak).strong().monospace();
                let ver_tw = vd_w - pad * 2.0;
                paint_t(ui, vx, cy, ver.clone(), ver_tw);
                cy += text_h(ui, ver, ver_tw).max(16.0) + 6.0;
                // signature chips (single row, truncated)
                let mut sx = vx;
                let max_x = vd_r.max.x - pad;
                for sig in row.why.split(';').map(str::trim).filter(|t| !t.is_empty()) {
                    let t = RichText::new(sig).size(9.5).color(pal.text2).monospace();
                    let w = measure(ui, t.clone()) + 12.0;
                    if sx + w > max_x {
                        break;
                    }
                    let cr = egui::Rect::from_min_size(egui::pos2(sx, cy - 8.5), Vec2::new(w, 17.0));
                    pill(ui, cr, pal.band, Some(pal.line), 8.0);
                    paint_t(ui, cr.min.x + 6.0, cy, t, w - 12.0);
                    sx += w + 5.0;
                }
                // buttons bottom-left of card
                let by = vd_r.max.y - 22.0;
                let bx = vd_r.min.x + pad;
                let (w1, c1) = button_pill(ui, pal, bx, by, "Accept BP", pal.green, "strip_acc");
                if c1 {
                    if let Some(r) = app.plan.rows.get_mut(app.sel) {
                        r.tier = MatchTier::Strong;
                        r.weak_pending = false;
                    }
                    app.log("ok", &format!("[plan] #{} weak accepted - BP {}", row.idx, row.bp_title));
                    ctx_repaint(ui);
                }
                let (_, c2) = button_pill(ui, pal, bx + w1 + 8.0, by, "Reject \u{2192} SC", pal.red, "strip_rej");
                if c2 {
                    if let Some(r) = app.plan.rows.get_mut(app.sel) {
                        r.tier = MatchTier::Exact;
                        r.quota = "F \u{2192} SC".into();
                        r.weak_pending = false;
                    }
                    app.log("ok", &format!("[plan] #{} weak rejected - SC fallback", row.idx));
                    ctx_repaint(ui);
                }
            } else {
                let tier_txt = match row.tier {
                    MatchTier::Exact => "EXACT",
                    MatchTier::Strong => "STRONG",
                    MatchTier::Weak => "WEAK",
                    MatchTier::None => "NONE",
                };
                let tier_col = match row.tier {
                    MatchTier::Exact => pal.green,
                    MatchTier::Strong => pal.blue,
                    MatchTier::Weak => pal.weak,
                    MatchTier::None => pal.text2,
                };
                let tier = RichText::new(tier_txt).size(12.0).color(tier_col).strong().monospace();
                let tier_tw = vd_w - pad * 2.0;
                paint_t(ui, vx, cy, tier.clone(), tier_tw);
                cy += text_h(ui, tier, tier_tw).max(16.0) + 6.0;
                let g = RichText::new(&row.why).size(10.5).color(pal.text2).monospace();
                let gal = WidgetText::from(g)
                    .into_galley(ui, Some(TextWrapMode::Extend), vd_w - pad * 2.0, FontSelection::Default);
                let gy = gal.size().y;
                ui.painter().galley(egui::pos2(vx, cy - gy / 2.0), gal, Color32::TRANSPARENT);
            }
    }

    // right card: the BP match, or "no match" with the reason
    let bp_r = egui::Rect::from_min_size(egui::pos2(vd_r.max.x + gap, y0), Vec2::new(bp_w, h));
    card(ui, pal, bp_r);
    let mut cy = bp_r.min.y + 16.0;
    let bp_tw = bp_w - pad * 2.0;
    let bx = bp_r.min.x + pad;
    if !row.bp_title.is_empty() {
        paint_t(ui, bx, cy, RichText::new("BEATPORT").size(9.5).color(pal.bp).strong().monospace(), bp_w);
        cy += 20.0;
        let bp_t = RichText::new(fit1(ui, &row.bp_title, 12.0, bp_tw)).size(12.0).color(pal.text).monospace();
        paint_t(ui, bx, cy, bp_t.clone(), bp_tw);
        cy += text_h(ui, bp_t, bp_tw).max(16.0) + 4.0;
        let bp_s1 = RichText::new(fit1(ui, &row.bp_sub1, 10.5, bp_tw)).size(10.5).color(pal.text3).monospace();
        paint_t(ui, bx, cy, bp_s1.clone(), bp_tw);
        cy += text_h(ui, bp_s1, bp_tw).max(14.0) + 3.0;
        paint_t(ui, bx, cy, RichText::new(fit1(ui, &row.bp_sub2, 10.5, bp_tw)).size(10.5).color(pal.text3).monospace(), bp_tw);
    } else {
        paint_t(ui, bx, cy, RichText::new("NO MATCH").size(9.5).color(pal.text2).strong().monospace(), bp_w);
        cy += 20.0;
        let nm = RichText::new(fit1(ui, &row.why, 12.0, bp_tw)).size(12.0).color(pal.text).monospace();
        paint_t(ui, bx, cy, nm.clone(), bp_tw);
        cy += text_h(ui, nm, bp_tw).max(16.0) + 4.0;
        let label = match row.from {
            Platform::YouTube => "delivery \u{00b7} youtube",
            Platform::Beatport => "delivery \u{00b7} beatport",
            Platform::SoundCloud => "delivery \u{00b7} soundcloud",
        };
        let t = RichText::new(label).size(9.5).color(pal.text2).monospace();
        let w = measure(ui, t.clone()) + 12.0;
        let cr = egui::Rect::from_min_size(egui::pos2(bx, cy - 8.5), Vec2::new(w, 17.0));
        pill(ui, cr, pal.band, Some(pal.line), 8.0);
        paint_t(ui, cr.min.x + 6.0, cy, t, w - 12.0);
    }
}

fn ctx_repaint(ui: &Ui) {
    ui.ctx().request_repaint();
}

// ------------------------------------------------------------------- rail

impl App {
    fn group(ui: &mut Ui, pal: &Pal, title: &str, body: impl FnOnce(&mut Ui, &Pal)) {
        ui.add_space(10.0);
        ui.label(RichText::new(title).size(10.0).strong().color(pal.text3).monospace());
        ui.add_space(4.0);
        body(ui, pal);
        ui.add_space(3.0);
        ui.separator();
    }

    fn field(ui: &mut Ui, pal: &Pal, label: &str, val: &mut String, hint: &str) {
        ui.label(RichText::new(label).size(10.5).color(pal.text3).monospace());
        ui.add_sized(
            Vec2::new(ui.available_width(), 24.0),
            egui::TextEdit::singleline(val)
                .hint_text(hint.to_string())
                .font(FontId::new(11.0, FontFamily::Name("__jbmono".into()))),
        );
        ui.add_space(5.0);
    }

    fn combo(ui: &mut Ui, pal: &Pal, id: &str, sel: &mut usize, opts: &[&str]) {
        egui::ComboBox::from_id_salt(id)
            .selected_text(RichText::new(opts[*sel]).size(11.5).monospace())
            .width(160.0)
            .show_ui(ui, |ui| {
                for (i, o) in opts.iter().enumerate() {
                    if ui
                        .selectable_label(*sel == i, RichText::new(*o).size(11.5).color(pal.text2).monospace())
                        .clicked()
                    {
                        *sel = i;
                    }
                }
            });
    }

    fn cb(ui: &mut Ui, pal: &Pal, label: &str, v: &mut bool) {
        ui.checkbox(v, RichText::new(label).size(11.5).color(pal.text2).monospace());
        ui.add_space(2.0);
    }

    fn rail(&mut self, ui: &mut Ui, pal: &Pal) {
        Self::group(ui, pal, "PLAYLISTS", |ui, pal| {
            ui.label(
                RichText::new("\u{25be} Technik Alarms \u{00b7} 8 tracks")
                    .size(11.5)
                    .color(pal.text2)
                    .monospace(),
            );
            ui.add_space(5.0);
            ui.add_sized(
                Vec2::new(ui.available_width(), 26.0),
                egui::TextEdit::singleline(&mut self.url)
                    .hint_text("paste bp / sc / yt link\u{2026}".to_string())
                    .font(FontId::new(10.5, FontFamily::Name("__jbmono".into()))),
            );
            ui.add_space(5.0);
            let btn = egui::Button::new(RichText::new(if self.busy {
                "resolving\u{2026}"
            } else {
                "Add links"
            })
            .size(12.0)
            .color(Color32::WHITE)
            .monospace())
            .fill(pal.accent)
            .min_size(Vec2::new(ui.available_width(), 28.0));
            if ui.add(btn).clicked() && !self.busy {
                let parsed = links::parse_urls(&self.url);
                if parsed.is_empty() {
                    self.log(
                        "info",
                        "[url] nothing recognised - paste bp / sc / yt links",
                    );
                } else {
                    // rail mirrors into cfg - the policy reads cfg
                    self.cfg.save_to = self.save_to.clone();
                    self.cfg.subfolder_per_playlist = self.folder;
                    self.cfg.weak_edit_to_sc = self.weak_edit_sc;
                    self.cfg.auto_confirm_weak = self.auto_weak;
                    self.cfg.beatport_only = self.beatport_only;
                    self.cfg.overflow = OVERFLOWS[self.overflow].to_string();
                    self.cfg.duration_tol_s = self.dur_tol;
                    self.cfg.bp_throttle_s = self.bp_throttle;
                    let (tx, rx) = mpsc::channel();
                    self.rx = Some(rx);
                    self.busy = true;
                    self.log(
                        "info",
                        &format!(
                            "[plan] {} link{} queued - resolving",
                            parsed.len(),
                            if parsed.len() == 1 { "" } else { "s" }
                        ),
                    );
                    let cfg = self.cfg.clone();
                    std::thread::spawn(move || matcher::run_batch(&cfg, parsed, tx));
                    ui.ctx().request_repaint();
                }
            }
        });

        Self::group(ui, pal, "DESTINATION", |ui, pal| {
            Self::field(ui, pal, "save to", &mut self.save_to, r"C:\Music");
            Self::cb(ui, pal, "subfolder per playlist", &mut self.folder);
        });

        Self::group(ui, pal, "OUTPUT", |ui, pal| {
            ui.label(RichText::new("format").size(10.5).color(pal.text3).monospace());
            Self::combo(ui, pal, "fmt", &mut self.format, &FORMATS);
            ui.add_space(5.0);
            ui.label(RichText::new("quality").size(10.5).color(pal.text3).monospace());
            Self::combo(ui, pal, "qual", &mut self.quality, &QUALITIES);
            ui.add_space(6.0);
            Self::cb(ui, pal, "embed tags", &mut self.embed_tags);
            Self::cb(ui, pal, "embed cover", &mut self.embed_cover);
            Self::cb(ui, pal, "retry DRM-blocked on YouTube", &mut self.retry_drm);
            Self::cb(ui, pal, "skip already-downloaded", &mut self.skip_dl);
        });

        Self::group(ui, pal, "TIMING & RETRY", |ui, pal| {
            Self::cb(ui, pal, "random pause between downloads", &mut self.random_pause);
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut self.pause_min)
                        .range(0.0..=10.0)
                        .speed(0.05)
                        .suffix("s"),
                );
                ui.label(RichText::new("\u{2013}").color(pal.text3));
                ui.add(
                    egui::DragValue::new(&mut self.pause_max)
                        .range(0.0..=30.0)
                        .speed(0.05)
                        .suffix("s"),
                );
            });
            ui.add_space(2.0);
            Self::cb(ui, pal, "retry rate-limited", &mut self.retry_rl);
        });

        Self::group(ui, pal, "TITLE CLEANING", |ui, _pal| {
            ui.horizontal_wrapped(|ui| {
                for (i, lab) in CLEAN_LABELS.iter().enumerate() {
                    let active = self.clean[i];
                    if ui
                        .selectable_label(active, RichText::new(*lab).size(10.5).monospace())
                        .clicked()
                    {
                        self.clean[i] = !active;
                    }
                }
            });
        });

        Self::group(ui, pal, "DOWNLOAD OPTIONS", |ui, pal| {
            Self::cb(ui, pal, "weak match \u{2192} edit to SC", &mut self.weak_edit_sc);
            Self::cb(ui, pal, "auto-confirm weak", &mut self.auto_weak);
            Self::cb(ui, pal, "beatport AAC 256", &mut self.beatport_aac);
            Self::cb(ui, pal, "beatport only", &mut self.beatport_only);
            ui.add_space(3.0);
            ui.label(RichText::new("quota overflow").size(10.5).color(pal.text3).monospace());
            Self::combo(ui, pal, "ovf", &mut self.overflow, &OVERFLOWS);
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("dur tol").size(10.5).color(pal.text3).monospace());
                ui.add(
                    egui::DragValue::new(&mut self.dur_tol)
                        .range(0.0..=60.0)
                        .speed(0.1)
                        .suffix("s"),
                );
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("bp throttle").size(10.5).color(pal.text3).monospace());
                ui.add(
                    egui::DragValue::new(&mut self.bp_throttle)
                        .range(0.0..=10.0)
                        .speed(0.05)
                        .suffix("s"),
                );
            });
            ui.add_space(2.0);
            Self::cb(ui, pal, "redo FLAC when quota frees", &mut self.redo_flac);
        });

        Self::group(ui, pal, "COOKIES", |ui, pal| {
            ui.label(RichText::new("source").size(10.5).color(pal.text3).monospace());
            Self::combo(ui, pal, "ck", &mut self.cookie_src, &COOKIES);
            if self.cookie_src == 4 {
                ui.add_space(5.0);
                Self::field(ui, pal, "cookies file", &mut self.cookie_file, "Netscape cookies.txt");
            }
        });

        Self::group(ui, pal, "REKORDBOX", |ui, pal| {
            Self::cb(ui, pal, "sync after download", &mut self.rb_sync);
            Self::field(ui, pal, "rekordbox folder", &mut self.rb_folder, "Soundcloud Playlists");
        });

        // railfoot
        ui.add_space(10.0);
        let btn = egui::Button::new(
            RichText::new("Save config").size(12.0).color(pal.text).monospace(),
        )
        .fill(pal.bg2)
        .stroke(Stroke::new(1.0_f32, pal.accent))
        .min_size(Vec2::new(ui.available_width(), 28.0));
        if ui.add(btn).clicked() {
            self.push_cfg();
            self.cfg.save();
            self.log("ok", "[cfg] saved to %APPDATA%\\bpdl\\config.json");
        }
        ui.add_space(5.0);
        ui.label(
            RichText::new("%APPDATA%\\bpdl\\config.json")
                .size(9.5)
                .color(pal.text3)
                .monospace(),
        );
    }
}