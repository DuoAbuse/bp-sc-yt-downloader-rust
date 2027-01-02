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

use crate::bp_auth;
use crate::bp_client::{self, ProQuota};
use crate::config::{Config, SavedPlaylist};
use crate::download::{self, FailedItem, RunCtl, RunMsg, RunResult, RunSource};
use crate::gate::{DurState, Gates, IsrcState, RemixState, YearState};
use crate::links;
use crate::matcher::{self, Batch};
use crate::model::{MatchTier, PlanRow, Platform};
use crate::plan::{source_label, KnownMatch, Plan, load_pins, pins_path, save_pins};
use crate::routing::{Quota, Routed};
use crate::tidy::{retag_rename, AskItem};
use crate::tools;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const RAIL_W: f32 = 268.0;
const TOPBAR_H: f32 = 42.0;
const LOG_H: f32 = 36.0;
const PLANBAR_H: f32 = 44.0;
/// The compare strip is taller than phase 2's three title cards: the R1
/// verdict card carries the per-gate breakdown and the candidate inspector
/// opens as an overlay panel over the right-hand cards when requested.
const STRIP_H: f32 = 212.0;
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
    gate: Color32,
    gate_dim: Color32,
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
        gate: Color32::from_rgb(0x6d, 0x4f, 0xc4),
        gate_dim: Color32::from_rgba_unmultiplied(0x6d, 0x4f, 0xc4, 24),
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
        gate: Color32::from_rgb(0xa7, 0x8b, 0xfa),
        gate_dim: Color32::from_rgba_unmultiplied(0xa7, 0x8b, 0xfa, 26),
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
        FontData::from_static(include_bytes!("fonts/JetBrainsMono-Regular.ttf")),
    );
    f.font_data.insert(
        "__jbmono_b".into(),
        FontData::from_static(include_bytes!("fonts/JetBrainsMono-Bold.ttf")),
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
    /// The per-row pins (R2): entry URL → the locked variant. A pin wins
    /// over every re-resolve; the verdict card pins/unpins the selected
    /// row and the file lives beside the config (bp-plan-pins.json).
    pins: HashMap<String, KnownMatch>,
    /// Pasted playlists mirrored from cfg (the rail list, newest first).
    playlists: Vec<SavedPlaylist>,
    /// Saved playlist urls still to resolve at startup, in rail order;
    /// drained one batch at a time by resume_playlists.
    pl_queue: Vec<String>,
    /// The single playlist url whose arriving plan backfills title+count.
    pending_pl: Option<String>,
    /// Vertical scroll offset (px) of the plan table body.
    tab_scroll: f32,
    // ---- run state (pyw's Downloader.run + progress strip + asks)
    /// A download run is in flight; run_rx carries its messages.
    run_busy: bool,
    run_rx: Option<mpsc::Receiver<RunMsg>>,
    /// Cancel/pause flags shared with the run thread (None once it ends).
    run_ctl: Option<RunCtl>,
    /// Current track + 0..1 fraction for the progress strip.
    prog_title: String,
    prog_frac: Option<f64>,
    /// Failed tracks from the last run - retryable verbatim.
    failed: Vec<FailedItem>,
    /// Retry re-routing (pyw `_retry_worker`): the router thread's
    /// channel, the in-flight guard, and the failed-set snapshot the
    /// verbatim fallback replays when the router dies.
    reroute_rx: Option<mpsc::Receiver<matcher::RerouteBatch>>,
    reroute_busy: bool,
    reroute_snap: Vec<FailedItem>,
    /// Post-route quota of the current plan (the confirm stamp's base).
    plan_quota: Quota,
    /// The candidate inspector's open state (R1): the verdict card's
    /// "candidates" button toggles it; the overlay lists the selected
    /// row's gate `rows` by selection order.
    insp_open: bool,
    /// Uncensor chooser: the pending asks + per-ask choice (None = leave).
    asks: Vec<AskItem>,
    ask_choices: Vec<Option<usize>>,
    ask_open: bool,
    // sign-in (streaming account) - the topbar pill toggles the popover
    signin_open: bool,
    signin_user: String,
    signin_pass: String,
    signin_show: bool,
    /// A sign-in worker is running (the pill says "signing in...").
    signin_busy: bool,
    /// Per-account status line shown in the topbar ghost text.
    signin_status: String,
    signin_verdict: Option<(bool, String)>,
    signin_rx: Option<mpsc::Receiver<SigninResult>>,
    /// The pro lane's quota state (pe.me() flatten) - the quota pill
    /// renders it; None = not signed in / not yet probed.
    pro_verified: Option<ProQuota>,
    pro_rx: Option<mpsc::Receiver<Option<ProQuota>>>,
}

/// Sign-in worker result: log events + the per-account status line.
struct SigninResult {
    events: Vec<(String, String)>,
    status: String,
    verdict: String,
    ok: bool,
    /// "sign in" closes the popover on completion; "test" keeps it open.
    close: bool,
}

const FORMATS: [&str; 7] = ["auto", "flac", "mp3", "m4a", "opus", "keep", "mp4"];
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

// Hover tips (pyw's _bind_tip hover cards, one per rail option).
const TIP_SUBFOLDER: &str = "Subfolder per playlist\nOn (default): every playlist gets its own subfolder under the save-to folder, with its own archive.txt. Off: all playlists share the main folder and one archive.\n\nExample — Save to C:\\Music, two playlists: On: C:\\Music\\Hard Techno Pack\\ + C:\\Music\\Throwback Pack\\ each with their own archive.txt. Off: everything lands in C:\\Music directly; one archive.txt covers every playlist.";
const TIP_FORMATS: &str = "Output format\nauto: per-source best — SoundCloud keeps its original audio (mp3 V0 / opus), YouTube takes m4a (the codec rekordbox and CDJs play), Beatport stays native FLAC.\nFLAC: lossless where available. MP3: best quality, re-encoded — the bitrate box applies. M4A: original codec, no re-encode. Opus: best for streaming. Original: the source's own audio, no conversion. Video MP4: keeps the picture.";
const TIP_QUALITY: &str = "MP3 bitrate\nOnly applies when the format is mp3. best = yt-dlp -q 0 (VBR V0, ~245 kbps); 320/256/192/128 = CBR at that bitrate.";
const TIP_EMBED_TAGS: &str = "Embed tags\nWrites the track's info — title, artist, album and any other tags the source provides — into the file itself, so it carries its own metadata in players and DJ software.";
const TIP_EMBED_COVER: &str = "Embed cover art\nDownloads the track's artwork and embeds it into the file as cover art, so it shows in players, in rekordbox and on screen. Off: files stay without artwork.";
const TIP_RETRY_DRM: &str = "Retry DRM-blocked on YouTube\nWhen a SoundCloud track is DRM-protected or preview-only, instead of failing it the downloader searches YouTube for the same track and downloads that version. YouTube junk like \"(Official Video)\" is stripped from the name.\n\nExample — \"FUCK THE SPEAKERZ UP (Vieze Asbak Remix)\": SoundCloud answers 403 DRM → the YouTube search finds the 158 s upload → downloaded instead of failing.";
const TIP_SKIP: &str = "Skip already-downloaded\nEach playlist folder keeps an archive.txt of everything downloaded into it. On: re-running a playlist skips the tracks already in its archive, so only new ones are fetched. Off: every run downloads the whole playlist again.\n\nExample — re-run the same playlist a week later, 5 new tracks added: On → 5 downloads; the 139 archived tracks are skipped.";
const TIP_PAUSE: &str = "Random pause between downloads\nInserts a random pause (the range below, default 1.0–1.5 s) between consecutive tracks instead of firing them back-to-back — a big playlist then loads at a human pace and is less likely to trigger rate limits. Off: no pause.";
const TIP_PAUSE_RANGE: &str = "Pause range\nRandom lower/upper bound in seconds for the per-track pause.";
const TIP_RL: &str = "Retry rate-limited\nWhen the server answers with a rate-limit error (\"too many requests\"), the track is retried automatically up to 4 times instead of failing. Off: one attempt only, and a rate-limited track is logged as failed.";
const TIP_WEAK_EDIT: &str = "Weak match → edit to SC\nA WEAK Beatport match whose best row names a DIFFERENT edit than the SoundCloud title (SC '[Jathew Edit]' vs BP 'Alex Dreamz Remix') is a different recording, not a close variant. On (default): the row takes the SoundCloud path — no quota spent, the right edit downloads. Off: it waits as a WEAK preview-confirm like any other weak.";
const TIP_AUTO_WEAK: &str = "Auto-confirm weak\nOff (default): a WEAK Beatport match is proposed in the plan table and arrives accepted — right-click a row to opt it out (falls back to SoundCloud), right-click again to opt it back in. On: WEAK matches are consumed immediately, no preview confirm.";
const TIP_AAC: &str = "Beatport AAC 256\n10 FLACs per 24 h, then the remainder continues as Beatport AAC 256 — served by your beatport-downloader.com PRO demo account, with its own 50/day allowance. It resolves before SoundCloud: a matched track takes AAC while its allowance lasts. Once the AAC allowance is also full, the track takes SoundCloud (when checked) or is skipped.";
const TIP_BP_ONLY: &str = "Beatport only\nBeatport searches every track and misses skip instead of taking the SoundCloud path. With SoundCloud also enabled, misses fall back to SC.";
const TIP_REDO: &str = "Redo FLAC when quota frees\nChecked, every Beatport row is checked against the folder and upgraded when the row's file is better: FLAC or AAC 256 over mp3, FLAC over m4a — the old file moves to _replaced\\. A file already at the row's quality or better is left alone, and a track with no file downloads fresh. Unchecked: the new download lands next to the existing files, and a row skips only when its own format is already on disk. Only the FLAC upgrades touch the daily quota.";
const TIP_OVF: &str = "Quota overflow\nWhat happens when the daily FLAC quota runs out: sc = take the SoundCloud path, aac = continue as Beatport AAC 256 (PRO demo account), wait = hold the track until the quota resets.";
const TIP_COOKIES: &str = "yt-dlp cookie source\nBrowser cookies so yt-dlp can pass age-gates and logins: zen/firefox/chrome/edge read that browser's cookie store, file = an exported Netscape cookies.txt.";
const TIP_COOKIE_FILE: &str = "Cookies file\nNetscape-format cookies.txt. An explicit file wins over the browser dropdown.";
const TIP_RB: &str = "Rekordbox sync\nAfter each download, writes the track into the rekordbox database under the playlist folder picked below (when that folder exists).";
const TIP_RB_FOLDER: &str = "Rekordbox playlist folder\nTop-level folder name inside the rekordbox DB where playlists are written.";
const TIP_SAVE_TO: &str = "Destination\nPlaylists land inside this folder (subfolder per playlist when checked). Singles go to the folder root.";
const TIP_DUR_TOL: &str = "Duration tolerance\nSeconds of allowed duration mismatch between the SC track and a Beatport candidate when matching.";
const TIP_BP_THROTTLE: &str = "BP throttle\nSeconds to wait between Beatport search/resolve requests (quota-friendly).";

// One tip per title-cleaning chip, in CLEAN_LABELS order.
const CLEAN_TIPS: [&str; 9] = [
    "Strip free-dl promo tags\nRemoves free-download promo markers from titles and renames the file to match: [FREE DL], {FREE DOWNLOAD}, # FREE DOWNLOAD, \"limited free download\", trailing REUPLOAD tags. Never touches a bare (Limited).",
    "Strip leading PREMIERE tag\nRemoves a leading PREMIERE label tag — \"PREMIERE - \", \"Premiere: \", \"[PREMIERE] \", †PREMIERE†, \"PREMIERE III \". A title merely starting with the word Premiere is never touched.",
    "Strip source credits\nRemoves a leading upload-source credit — \"fullclip - \" at the start of a title. Only the leading credit is stripped.",
    "Repair censored words\nRestores confidently-censored words in title tags: B*tch → Bitch, f-k → Fuck, s*ck → Suck, F*tze → Fotze, D**gen → Drogen, $uicideboy$ → Suicideboys, FE!N → FEIN, L4ZARUS → LAZARUS. Slurs are never restored; ambiguous words open a chooser.",
    "Fix mangled glyphs\nRepairs mangled text — Ҳ+combining-overlay pairs, lone ᒼ and fullwidth commas become plain text. Stylization (hearts, stars, CJK, Cyrillic) is never touched.",
    "Strip buy/thanks spam\nRemoves buy-marketing and thanks spam — *Downloadbar*, ' IN BUY', '( = BUY)', '[BUY = ]', '{BUY TO DL}', '!!! THANKS FOR 500K PLAYS !!!'. A bare (Buy) is never touched.",
    "Strip Official/Video junk\nRemoves official-media junk — (Official Video), | Official Visualizer, - Official Audio, [HQ], Music Video, Lyric Video, Remastered (bar, bracket and dash forms).",
    "Strip OUT NOW promo\nRemoves release/link promo tails — (OUT NOW), [OUT ON SPOTIFY ETC!], '... OUT NOW EVERYWHERE', AVAILABLE / STREAM tails and discord.gg links.",
    "Normalise Unicode names\nFolds Unicode to plain ASCII — diacritics (German äöüß/ẞ kept), fullwidth→ASCII, zero-width removed, smart quotes, Ø/Å/Ł→O/A/L, en/em-dash→'-'. Off by default to keep names exactly as downloaded.",
];

fn idx_of(list: &[&str], val: &str) -> usize {
    list.iter().position(|s| *s == val).unwrap_or(0)
}

/// Rail display name for a not-yet-resolved playlist: the URL's last
/// path segment (".../sets/tes…-my-remixes" -> "tes…-my-remixes").
fn url_name(url: &str) -> String {
    let tail = url
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(url);
    tail.split(['?', '#']).next().unwrap_or(tail).to_string()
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
        // pro quota probe: a session file means the pro lane can be live -
        // fetch /api/account/me (pe.me) so the quota pill renders real
        // numbers; a rotated Set-Cookie is persisted back.
        let pro_rx = if bp_client::session_file().is_file() {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let (tok, ck) = bp_client::load_session(&bp_client::session_file());
                let Some(tok) = tok else {
                    let _ = tx.send(None);
                    return;
                };
                let pro = bp_client::ProClient::new(Some(tok), ck);
                match pro.me() {
                    Ok((me, cookie)) => {
                        if let Some(c) = cookie {
                            let _ = bp_client::save_session_cookie(&c, &bp_client::session_file());
                        }
                        let _ = tx.send(Some(bp_client::quota_view(&me)));
                    }
                    Err(_) => {
                        let _ = tx.send(None);
                    }
                }
            });
            Some(rx)
        } else {
            None
        };
        let mut app = Self {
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
                rows: Vec::new(),
                doc: None,
                conf: vec![true; 8],
            },
            sel: 0,
            accepted: false,
            log: Vec::new(),
            busy: false,
            rx: None,
            routed: Vec::new(),
            pins: load_pins(&pins_path()),
            playlists: cfg.playlists.clone(),
            pl_queue: cfg.playlists.iter().map(|p| p.url.clone()).collect(),
            pending_pl: None,
            tab_scroll: 0.0,
            run_busy: false,
            run_rx: None,
            run_ctl: None,
            prog_title: String::new(),
            prog_frac: None,
            failed: Vec::new(),
            reroute_rx: None,
            reroute_busy: false,
            reroute_snap: Vec::new(),
            plan_quota: Quota::default(),
            insp_open: false,
            asks: Vec::new(),
            ask_choices: Vec::new(),
            ask_open: false,
            signin_open: false,
            signin_user: String::new(),
            signin_pass: String::new(),
            signin_show: false,
            signin_busy: false,
            signin_status: String::new(),
            signin_verdict: None,
            signin_rx: None,
            pro_verified: None,
            pro_rx,
            cfg,
        };
        // saved playlists resolve at startup, so a persisted rail is
        // plan-ready (and downloadable) without re-pasting; the old mock
        // seed made a stale 8-row table look planned while Download
        // stayed grey behind the empty `routed`
        app.resume_playlists();
        app
    }

    /// Resolve the next saved playlist still waiting in the startup
    /// queue (`pl_queue`, seeded from cfg.playlists; the matcher-worker
    /// arrival handler calls this again until the queue drains).
    /// Sequential - one batch per playlist - so each rail chip gets its
    /// own exact track count backfilled by the pending_pl handler.
    fn resume_playlists(&mut self) {
        while let Some(u) = self.pl_queue.first().cloned() {
            self.pl_queue.remove(0);
            let mut parsed = links::parse_urls(&u);
            if let Some(l) = parsed.drain(..).next() {
                self.pending_pl = Some(u);
                let (tx, rx) = mpsc::channel();
                self.rx = Some(rx);
                self.busy = true;
                self.log("info", "[plan] resuming saved playlist - resolving");
                let cfg = self.cfg.clone();
                std::thread::spawn(move || matcher::run_batch(&cfg, vec![l], tx));
                return;
            }
        }
    }

    fn push_cfg(&mut self) {
        self.cfg.save_to = self.save_to.clone();
        self.cfg.subfolder_per_playlist = self.folder;
        self.cfg.playlists = self.playlists.clone();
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

    /// pyw `_on_retry_failed` @13637: the failed set leaves the drain and
    /// re-enters the router - fresh match, day-rolled quota, pending-WEAKs
    /// auto-accepted. A dead router thread replays the set verbatim.
    fn retry_failed(&mut self) {
        if self.run_busy || self.reroute_busy {
            self.log("warn", "[retry] a run is already in flight");
            return;
        }
        if self.failed.is_empty() {
            return;
        }
        self.reroute_snap = std::mem::take(&mut self.failed);
        self.log(
            "info",
            &format!(
                "[retry] {} failed track(s) - re-routing",
                self.reroute_snap.len()
            ),
        );
        let (tx, rx) = mpsc::channel();
        self.reroute_rx = Some(rx);
        self.reroute_busy = true;
        let cfg = self.cfg.clone();
        let items = self.reroute_snap.clone();
        std::thread::spawn(move || matcher::reroute_failed(&cfg, items, tx));
    }

    /// Spawn the run thread for a rerouted or verbatim-replayed set (the
    /// ytdlp guard the old verbatim retry carried).
    fn launch_rerun(&mut self, source: RunSource) {
        match tools::find_ytdlp() {
            None => self.log(
                "warn",
                "[run] yt-dlp not found - the SC/YouTube lane needs it",
            ),
            Some(ytdlp) => self.start_run(source, ytdlp, tools::find_ffmpeg()),
        }
    }

    /// Spawn the download worker (pyw `Downloader.run` + `_confirm_plan`
    /// split + `_bp_worker`): the thread logs, ticks progress and sends
    /// the final result through the channel; update() drains it.
    fn start_run(&mut self, source: RunSource, ytdlp: PathBuf, ffmpeg: Option<PathBuf>) {
        let (tx, rx) = mpsc::channel();
        let ctl = RunCtl::new();
        self.run_ctl = Some(ctl.clone());
        self.run_rx = Some(rx);
        self.run_busy = true;
        self.prog_title.clear();
        self.prog_frac = None;
        self.failed.clear();
        self.asks.clear();
        self.ask_choices.clear();
        self.ask_open = false;
        let cfg = self.cfg.clone();
        std::thread::spawn(move || {
            let ff = ffmpeg.as_deref();
            let _ = download::run(&cfg, &ytdlp, ff, source, &[], &ctl, tx);
        });
    }

    /// pyw 12215-12343's uncensor popup: one section per ask (the file
    /// plus the token in its old title), radios to leave as is or pick a
    /// candidate; Apply re-tags and renames each chosen file, the X /
    /// "Leave all" keeps the applied (censor-fragment) title.
    fn ask_modal(&mut self, ctx: &Context, pal: &Pal) {
        if !self.ask_open {
            return;
        }
        let mut open = self.ask_open;
        let mut apply = false;
        let mut leave_all = false;
        egui::Window::new("uncensor asks")
            .collapsible(false)
            .resizable(true)
            .default_width(620.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                for (i, item) in self.asks.iter().enumerate() {
                    let name = item
                        .target
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| item.target.to_string_lossy().into_owned());
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(&name)
                            .size(11.5)
                            .color(pal.text)
                            .monospace()
                            .strong(),
                    );
                    ui.label(
                        RichText::new(format!("  {} in \"{}\"", item.ask.token, item.ask.title))
                            .size(11.0)
                            .color(pal.text2)
                            .monospace(),
                    );
                    ui.radio_value(&mut self.ask_choices[i], None, "leave as is");
                    for (j, cand) in item.ask.candidates.iter().enumerate() {
                        ui.radio_value(&mut self.ask_choices[i], Some(j), cand);
                    }
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let apply_btn = egui::Button::new(
                        RichText::new("Apply choices")
                            .size(11.5)
                            .color(Color32::WHITE)
                            .monospace(),
                    )
                    .fill(pal.accent)
                    .min_size(Vec2::new(110.0, 26.0));
                    if ui.add(apply_btn).clicked() {
                        apply = true;
                    }
                    let leave_btn = egui::Button::new(
                        RichText::new("Leave all").size(11.5).color(pal.text2).monospace(),
                    )
                    .fill(pal.band)
                    .stroke(Stroke::new(1.0_f32, pal.line))
                    .min_size(Vec2::new(90.0, 26.0));
                    if ui.add(leave_btn).clicked() {
                        leave_all = true;
                    }
                });
            });
        if apply {
            // (base, token, candidate, target) per chosen ask - cloned so
            // the apply loop can log without borrowing self.asks.
            let picks: Vec<(String, String, String, PathBuf)> = self
                .asks
                .iter()
                .enumerate()
                .filter_map(|(i, item)| {
                    let j = self.ask_choices[i]?;
                    let cand = item.ask.candidates.get(j)?;
                    Some((
                        item.base.clone(),
                        item.ask.token.clone(),
                        cand.clone(),
                        item.target.clone(),
                    ))
                })
                .collect();
            for (base, token, cand, target) in picks {
                let resolved = base.replace(&token, &match_case(&token, &cand));
                let ok = retag_rename(&target, &resolved);
                self.log(
                    if ok { "ok" } else { "warn" },
                    &format!("Uncensored: \"{base}\" \u{21d2} \"{resolved}\""),
                );
            }
        }
        self.ask_open = open && !apply && !leave_all;
    }

    /// Spawn the sign-in worker (the engine's login dance). "sign in"
    /// closes the popover on completion; "test" keeps it open with a
    /// checking verdict. Writes to the plain token file (engine parity:
    /// the LINK file still wins on read).
    fn spawn_signin(&mut self, close: bool) {
        let user = self.signin_user.trim().to_string();
        if user.is_empty() || self.signin_pass.is_empty() {
            self.signin_verdict =
                Some((false, "enter a username and password first.".to_string()));
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.signin_rx = Some(rx);
        self.signin_busy = true;
        self.signin_status = "signing in...".to_string();
        if !close {
            self.signin_verdict =
                Some((true, "checking the login - nothing downloads...".to_string()));
        }
        let pass = self.signin_pass.clone();
        std::thread::spawn(move || {
            let mut events: Vec<(String, String)> = Vec::new();
            let mut log = |s: String| events.push(("bp_auth".to_string(), s));
            let (ok, status, verdict) = match bp_auth::login(
                &crate::net::Http::new(),
                &user,
                &pass,
                &bp_client::token_file(),
                &mut log,
            ) {
                Ok(_) => (
                    true,
                    format!("{user} - signed in"),
                    format!("{user} - signed in (lane: My Streaming)"),
                ),
                Err(e) => (
                    false,
                    format!("{user} - failed"),
                    format!("{user} - failed: {e}"),
                ),
            };
            let _ = tx.send(SigninResult {
                events,
                status,
                verdict,
                ok,
                close,
            });
        });
    }

    /// pyw's quota pill, three variants (@11279): the site's rolling-24 h
    /// meter when a verify/me snapshot says authenticated, the local day
    /// count when no snapshot exists yet, and the bare not-signed-in line
    /// when the snapshot does. Both counter variants carry the window
    /// countdown; the not-signed-in variant has no counters, so no
    /// countdown.
    fn quota_label(&self) -> String {
        match self.pro_verified.as_ref() {
            None => format!(
                "Local count: {} FLAC \u{00b7} {} AAC today \u{00b7} resets in {}",
                self.cfg.bp_quota.flac,
                self.cfg.bp_quota.aac,
                quota_countdown()
            ),
            Some(q) if q.authenticated => {
                let fl = |v: i64| if v != 0 { v.to_string() } else { "?".to_string() };
                let lo = |v: Option<i64>| match v {
                    Some(n) if n != 0 => n.to_string(),
                    _ => "?".to_string(),
                };
                format!(
                    "PRO demo: {}/{} FLAC \u{00b7} {}/{} downloads (site meter, 24 h) \u{00b7} resets in {}",
                    fl(q.flac_used_today),
                    lo(q.flac_daily_limit),
                    fl(q.used_today),
                    lo(q.daily_limit),
                    quota_countdown()
                )
            }
            Some(_) => "PRO: not signed in".to_string(),
        }
    }
}

/// pyw `_quota_countdown` @11328: "window open" at zero, "Xh Ym" / "Xm" /
/// "<1m" above it - derived from the clock on every paint, never saved
/// state, so restarts and midnight crossings need no bookkeeping.
fn quota_countdown() -> String {
    let Some(ms) = until_midnight_ms() else {
        return "window open".to_string();
    };
    let h = ms / 3_600_000;
    let m = (ms % 3_600_000) / 60_000;
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        "<1m".to_string()
    }
}

/// pyw's countdown: milliseconds until local midnight.
fn until_midnight_ms() -> Option<u64> {
    let now = chrono::Local::now();
    let next = now.date_naive().succ_opt()?.and_time(chrono::NaiveTime::MIN);
    let ms = (next - now.naive_local()).num_milliseconds();
    (ms > 0).then_some(ms as u64)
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
                    // the confirm stamp's base: post-route quota of this plan
                    self.plan_quota = b.quota;
                    self.sel = 0;
                    self.accepted = false;
                    self.tab_scroll = 0.0;
                    // a single-playlist batch fills its rail entry's title
                    // (the set folder name) and track count
                    if let Some(u) = self.pending_pl.take() {
                        let title = self
                            .routed
                            .iter()
                            .find_map(|r| (!r.entry.sub.is_empty()).then(|| r.entry.sub.clone()));
                        if let Some(pl) = self.playlists.iter_mut().find(|p| p.url == u) {
                            if let Some(t) = title {
                                pl.title = t;
                            }
                            pl.count = self.routed.len();
                            self.cfg.playlists = self.playlists.clone();
                            self.cfg.save();
                        }
                    }
                    // the startup queue may hold more saved playlists
                    self.resume_playlists();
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

        // ------------------------------------------- download run worker poll
        // Drain every queued message per tick: eframe never wakes on a channel
        // send, so handling one Ok per tick and sleeping left Finished stuck
        // behind queued lines (strip frozen at the last Progress).
        if let Some(rx) = self.run_rx.take() {
            let mut fin: Option<RunResult> = None;
            let mut died = false;
            while fin.is_none() && !died {
                match rx.try_recv() {
                    Ok(m) => match m {
                        RunMsg::Log(s) => {
                            let tag = run_log_tag(&s);
                            self.log(tag, &s);
                        }
                        RunMsg::Progress { title, frac } => {
                            self.prog_title = title;
                            self.prog_frac = Some(frac);
                        }
                        RunMsg::Finished(res) => fin = Some(res),
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => died = true,
                }
            }
            if let Some(res) = fin {
                self.run_rx = None;
                self.run_ctl = None;
                self.run_busy = false;
                self.prog_title.clear();
                self.prog_frac = None;
                self.failed = res.failed;
                self.asks = res.asks;
                self.ask_choices = vec![None; self.asks.len()];
                // pyw's in-memory quota write (@10818): the run stamped the
                // day and the pending costs - the pill's local count follows.
                self.cfg.bp_quota = res.bp_quota;
                if res.cancelled {
                    self.log("warn", "[run] cancelled");
                } else if self.failed.is_empty() {
                    self.log("ok", "[run] done - everything landed");
                } else {
                    self.log(
                        "warn",
                        &format!("[run] done - {} track(s) failed", self.failed.len()),
                    );
                    // pyw's drain note (@13727): the retry is the way out
                    self.log(
                        "warn",
                        &format!(
                            "{} track(s) failed - \"Retry failed\" re-routes them through the router (quota may have reset).",
                            self.failed.len()
                        ),
                    );
                }
                if !self.asks.is_empty() {
                    self.ask_open = true;
                    self.log(
                        "info",
                        &format!(
                            "[uncensor] {} ask(s) - pick replacements or leave them",
                            self.asks.len()
                        ),
                    );
                }
            } else if died {
                self.run_rx = None;
                self.run_ctl = None;
                self.run_busy = false;
                self.log("warn", "[run] worker died without a result");
            } else {
                self.run_rx = Some(rx);
                // keep the strip hot while the run streams
                ctx.request_repaint();
            }
        }

        // ------------------------------------------- reroute worker poll
        if let Some(rx) = self.reroute_rx.as_ref() {
            match rx.try_recv() {
                Ok(b) => {
                    self.reroute_rx = None;
                    self.reroute_busy = false;
                    for (tag, msg) in &b.events {
                        self.log(tag, msg);
                    }
                    self.reroute_snap.clear();
                    if b.routed.is_empty() {
                        self.log("info", "[retry] nothing to reroute");
                    } else {
                        // pyw's drain: every rerouted row rides the run
                        // thread, pending-WEAKs already accepted
                        let n = b.routed.len();
                        self.launch_rerun(RunSource::Plan {
                            routed: b.routed,
                            conf: vec![true; n],
                            quota_used: b.quota,
                        });
                    }
                }
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint(),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.reroute_rx = None;
                    self.reroute_busy = false;
                    // pyw @13712: the router died - replay verbatim
                    self.log(
                        "warn",
                        "[retry] re-route failed (router thread died) - replaying the failed set verbatim",
                    );
                    let items = std::mem::take(&mut self.reroute_snap);
                    self.failed = items.clone();
                    self.log("info", "[retry] Replay (verbatim fallback).");
                    let routed: Vec<Routed> =
                        items.iter().filter_map(|f| f.routed.clone()).collect();
                    self.launch_rerun(RunSource::Verbatim(routed));
                }
            }
        }

        // ------------------------------------------- sign-in worker poll
        if let Some(rx) = self.signin_rx.as_ref() {
            match rx.try_recv() {
                Ok(res) => {
                    self.signin_rx = None;
                    self.signin_busy = false;
                    for (tag, msg) in &res.events {
                        self.log(tag, msg);
                    }
                    self.signin_status = res.status.clone();
                    self.signin_verdict = Some((res.ok, res.verdict.clone()));
                    if res.close {
                        self.signin_open = false;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint();
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.signin_rx = None;
                    self.signin_busy = false;
                    self.log("warn", "[sign-in] worker died without a result");
                }
            }
        }

        // --------------------------------------------- pro quota worker poll
        if self.pro_rx.is_some() {
            let mut keep = true;
            if let Some(rx) = self.pro_rx.as_ref() {
                match rx.try_recv() {
                    Ok(q) => {
                        self.pro_verified = q;
                        if self.pro_verified.is_none() {
                            self.log(
                                "warn",
                                "[pro] account/me failed - quota pill shows not signed in",
                            );
                        }
                        keep = false;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        // worker died (panicked) - stop polling
                        keep = false;
                    }
                }
            }
            if keep {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
        // the quota countdown repaints every 30 s (pyw parity)
        if self
            .pro_verified
            .as_ref()
            .is_some_and(|q| q.authenticated)
        {
            ctx.request_repaint_after(Duration::from_secs(30));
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

                // Left-anchored cluster: the brand cluster used to own the
                // left edge, and the native title bar carries the name now,
                // so the strip starts at the same x it did. Order: segment,
                // quota, sign-in, ghost, theme.
                let mut x = rect.min.x + 14.0;
                // version readout - compile-time CARGO_PKG_VERSION (the same
                // string --version prints), dim and pill-less at the left
                // edge: the native titlebar carries the name, this carries
                // the number.
                let ver = RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                    .size(11.0)
                    .color(pal.text2)
                    .monospace();
                let vw = measure(ui, ver.clone());
                paint_t(ui, x, cy, ver, vw + 4.0);
                x += vw + 18.0;
                // lane ghost + sign-in status (the ghost paints at the END
                // of the strip, sized to the space left of the theme pin)
                let mut ghost = bp_client::lane_status(&self.cfg.lane);
                if !self.signin_status.is_empty() {
                    ghost.push_str("  ");
                    ghost.push_str(&self.signin_status);
                }
                // sign-in pill - toggles the popover
                let signin = RichText::new(if self.signin_busy {
                    "Signing in..."
                } else {
                    "Sign in"
                })
                .size(11.5)
                .color(pal.text2)
                .monospace();
                let sw = measure(ui, signin.clone()) + 20.0;
                let pill_rect =
                    egui::Rect::from_min_size(egui::pos2(x, cy - 13.0), Vec2::new(sw, 26.0));
                let resp = ui.interact(pill_rect, ui.make_persistent_id("signin"), egui::Sense::click());
                pill(ui, pill_rect, pal.band, Some(if resp.hovered() { pal.accent } else { pal.line }), 13.0);
                paint_t(ui, pill_rect.center().x - measure(ui, signin.clone()) / 2.0, cy, signin, sw);
                if resp.clicked() {
                    self.signin_open = !self.signin_open;
                }
                x += sw + 16.0;
                // quota pill - the live pro meter (pe.quota_view)
                let quota = RichText::new(self.quota_label()).size(11.5).color(pal.text2).monospace();
                let qw = measure(ui, quota.clone()) + 20.0;
                let q_rect =
                    egui::Rect::from_min_size(egui::pos2(x, cy - 13.0), Vec2::new(qw, 26.0));
                pill(ui, q_rect, pal.band, Some(pal.line), 13.0);
                paint_t(ui, q_rect.min.x + 10.0, cy, quota, qw);
                x += qw + 22.0;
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
                let seg_rect = egui::Rect::from_min_size(
                    egui::pos2(x, cy - seg_h / 2.0),
                    Vec2::new(seg_w, seg_h),
                );
                pill(ui, seg_rect, pal.band, Some(pal.line), 8.0);
                x += seg_w + 14.0;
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
                // the ghost closes the left cluster: it takes every pixel
                // between the segment and the theme pin, truncated
                // word-safe (paint_t's Extend galley paints through its
                // max_w instead of truncating, so cut at the last space
                // whose prefix + ellipsis still fits). The theme circle is
                // the strip's right pin, 14 px in from the edge.
                let gslot = ((rect.max.x - 54.0) - x).max(80.0);
                if measure(ui, RichText::new(ghost.clone()).size(10.5).color(pal.text3).monospace())
                    > gslot
                {
                    let bytes = ghost.as_bytes();
                    let mut best = None;
                    for i in (1..ghost.len()).rev() {
                        if bytes[i] == b' ' {
                            let cand = format!("{}…", &ghost[..i]);
                            if measure(
                                ui,
                                RichText::new(cand.clone())
                                    .size(10.5)
                                    .color(pal.text3)
                                    .monospace(),
                            ) <= gslot
                            {
                                best = Some(cand);
                                break;
                            }
                        }
                    }
                    ghost = best.unwrap_or_else(|| format!("{}…", &ghost[..20.min(ghost.len())]));
                }
                let gt = RichText::new(ghost).size(10.5).color(pal.text3).monospace();
                paint_t(ui, x, cy, gt, gslot);
                let theme_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.max.x - 40.0, cy - 13.0),
                    Vec2::splat(26.0),
                );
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

        // ------------------------------------------------- sign-in popover
        if self.signin_open {
            egui::Window::new("Sign in with Beatport")
                .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-14.0, TOPBAR_H + 8.0))
                .resizable(false)
                .collapsible(false)
                .title_bar(false)
                .frame(
                    Frame::group(&ctx.style())
                        .fill(pal.bg2)
                        .stroke(Stroke::new(1.0_f32, pal.line))
                        .shadow(egui::epaint::Shadow::NONE),
                )
                .show(ctx, |ui| {
                    ui.set_width(300.0);
                    ui.label(
                        RichText::new("beatport account")
                            .size(12.5)
                            .strong()
                            .color(pal.text)
                            .monospace(),
                    );
                    ui.label(
                        RichText::new("streaming login - the engine's --login dance")
                            .size(10.0)
                            .color(pal.text3)
                            .monospace(),
                    );
                    ui.add_space(6.0);
                    ui.label(RichText::new("username / email").size(10.5).color(pal.text3).monospace());
                    ui.add_sized(
                        Vec2::new(ui.available_width(), 26.0),
                        egui::TextEdit::singleline(&mut self.signin_user)
                            .font(FontId::new(11.0, FontFamily::Name("__jbmono".into()))),
                    );
                    ui.add_space(4.0);
                    ui.label(RichText::new("password").size(10.5).color(pal.text3).monospace());
                    ui.add_sized(
                        Vec2::new(ui.available_width(), 26.0),
                        egui::TextEdit::singleline(&mut self.signin_pass)
                            .password(!self.signin_show)
                            .font(FontId::new(11.0, FontFamily::Name("__jbmono".into()))),
                    );
                    ui.checkbox(
                        &mut self.signin_show,
                        RichText::new("show password").size(10.5).color(pal.text2).monospace(),
                    );
                    if let Some((ok, msg)) = &self.signin_verdict {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "{} {msg}",
                                if *ok { "\u{2713}" } else { "\u{2717}" }
                            ))
                            .size(10.5)
                            .color(if *ok {
                                Color32::from_rgb(0x7e, 0xc8, 0x8a)
                            } else {
                                Color32::from_rgb(0xe5, 0x76, 0x6b)
                            })
                            .monospace(),
                        );
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let sign = egui::Button::new(
                            RichText::new(if self.signin_busy {
                                "signing in..."
                            } else {
                                "Sign in"
                            })
                            .size(11.5)
                            .color(Color32::WHITE)
                            .monospace(),
                        )
                        .fill(pal.accent)
                        .min_size(Vec2::new(90.0, 26.0));
                        if ui.add_enabled(!self.signin_busy, sign).clicked() {
                            self.spawn_signin(true);
                        }
                        let test = egui::Button::new(
                            RichText::new("Test").size(11.5).color(pal.text2).monospace(),
                        )
                        .fill(pal.band)
                        .stroke(Stroke::new(1.0_f32, pal.line))
                        .min_size(Vec2::new(70.0, 26.0));
                        if ui.add_enabled(!self.signin_busy, test).clicked() {
                            self.spawn_signin(false);
                        }
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                let cancel = egui::Button::new(
                                    RichText::new("Cancel").size(11.5).color(pal.text2).monospace(),
                                )
                                .fill(pal.band)
                                .stroke(Stroke::new(1.0_f32, pal.line))
                                .min_size(Vec2::new(70.0, 26.0));
                                if ui.add_enabled(!self.signin_busy, cancel).clicked() {
                                    self.signin_open = false;
                                }
                            },
                        );
                    });
                });
        }

        // ------------------------------------------------------ central
        CentralPanelish::show(ctx, &pal, self);

        // ------------------------------------------- uncensor ask modal
        self.ask_modal(ctx, &pal);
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
                let (bp, sc, yt, gate, weak, dup) = app.plan.counts();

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
                if gate > 0 {
                    // gated SC rows: the gate lane's own colour - the
                    // delivery IS a SoundCloud original, but sc-gate-dl
                    // walks the gate for it, not yt-dlp. Hover breaks the
                    // count down by provider.
                    let txt = RichText::new(format!("\u{25cf} {gate} gated")).size(11.0).color(pal.gate).monospace();
                    let w = measure(ui, txt.clone()) + 16.0;
                    let rect = egui::Rect::from_min_size(egui::pos2(x, cy - 11.0), Vec2::new(w, 22.0));
                    let resp = ui.interact(rect, ui.make_persistent_id("gate_pill"), egui::Sense::hover());
                    pill(ui, rect, pal.gate_dim, Some(pal.gate), 11.0);
                    paint_t(ui, rect.min.x + 8.0, cy, txt, w - 16.0);
                    let mut provs: Vec<(&str, usize)> = Vec::new();
                    for r in &rows {
                        if let (true, Some(p)) = (r.gate, r.gate_provider.as_deref()) {
                            match provs.iter_mut().find(|(n, _)| *n == p) {
                                Some((_, c)) => *c += 1,
                                None => provs.push((p, 1)),
                            }
                        }
                    }
                    provs.sort_by_key(|&(_, c)| std::cmp::Reverse(c));
                    let rows_s = if gate == 1 { "" } else { "s" };
                    let tip = if provs.is_empty() {
                        format!(
                            "{gate} gated SoundCloud row{rows_s} - sc-gate-dl walks the gate page at download time"
                        )
                    } else {
                        let list: Vec<String> = provs
                            .iter()
                            .map(|(n, c)| {
                                if *c > 1 {
                                    format!("{n} \u{00d7}{c}")
                                } else {
                                    n.to_string()
                                }
                            })
                            .collect();
                        format!(
                            "{gate} gated SoundCloud row{rows_s} - sc-gate-dl walks the gate page at download time. Providers: {}.",
                            list.join(", ")
                        )
                    };
                    resp.on_hover_text(tip);
                    x += w + 8.0;
                }
                if dup > 0 {
                    // R3: the skipped rows carry the library reason -
                    // the hover breaks the count down by folder.
                    let txt = RichText::new(format!("{dup} dup"))
                        .size(11.0)
                        .color(pal.text2)
                        .monospace();
                    let w = measure(ui, txt.clone()) + 16.0;
                    let rect = egui::Rect::from_min_size(
                        egui::pos2(x, cy - 11.0),
                        Vec2::new(w, 22.0),
                    );
                    let resp = ui.interact(
                        rect,
                        ui.make_persistent_id("dup_pill"),
                        egui::Sense::hover(),
                    );
                    pill(ui, rect, pal.band, Some(pal.line), 8.0);
                    paint_t(ui, rect.min.x + 8.0, cy, txt, w - 16.0);
                    let mut folders: Vec<(String, usize)> = Vec::new();
                    for r in &rows {
                        if !r.dup {
                            continue;
                        }
                        let f = r
                            .skip_why
                            .split(" \u{00b7} ")
                            .next()
                            .unwrap_or("")
                            .trim_start_matches("already in library \u{2014} ")
                            .trim()
                            .to_string();
                        match folders.iter_mut().find(|(n, _)| *n == f) {
                            Some((_, c)) => *c += 1,
                            None => folders.push((f, 1)),
                        }
                    }
                    folders.sort_by_key(|&(_, c)| std::cmp::Reverse(c));
                    let rows_s = if dup == 1 { "" } else { "s" };
                    let tip = if folders.is_empty() {
                        format!(
                            "{dup} row{rows_s} already in the library - skipped at plan time"
                        )
                    } else {
                        let list: Vec<String> = folders
                            .iter()
                            .map(|(n, c)| {
                                if *c > 1 {
                                    format!("{n} \u{00d7}{c}")
                                } else {
                                    n.clone()
                                }
                            })
                            .collect();
                        format!(
                            "{dup} row{rows_s} already in the library - skipped at plan time.\nFolders: {}",
                            list.join(", ")
                        )
                    };
                    resp.on_hover_text(tip);
                }
                // right: download/retry + weak chip + buttons (right-anchored)
                let mut right = pb.max.x - 12.0;
                // rightmost: Download (greyed while a run is in flight;
                // clicks are guarded) and Retry-failed when the last run
                // left failures behind.
                if !app.failed.is_empty() && !app.run_busy {
                    let lbl = format!("Retry {} failed", app.failed.len());
                    let wr2 = btn_w(ui, &lbl);
                    right -= wr2;
                    let (_, c2) = button_pill(ui, pal, right, cy, &lbl, pal.weak, "retry");
                    if c2 {
                        app.retry_failed();
                        ctx.request_repaint();
                    }
                }
                let dl = if app.run_busy {
                    "downloading\u{2026}"
                } else {
                    "Download"
                };
                let wd = btn_w(ui, dl);
                right -= wd;
                let dl_col = if app.run_busy || app.busy || app.routed.is_empty() {
                    pal.text3
                } else {
                    pal.accent
                };
                let (_, cd) = button_pill(ui, pal, right, cy, dl, dl_col, "download");
                if cd && !app.run_busy && !app.busy && !app.routed.is_empty() {
                    app.push_cfg();
                    match tools::find_ytdlp() {
                        None => app.log(
                            "warn",
                            "[run] yt-dlp not found - the SC/YouTube lane needs it",
                        ),
                        Some(ytdlp) => {
                            // gate rows need the sc-gate-dl fork + bun; a
                            // missing toolchain warns here and the run's
                            // gate phase fails those rows into the retry
                            // list rather than blocking the whole plan.
                            let gate_rows = app.routed.iter().filter(|r| r.source.is_gate()).count();
                            if gate_rows > 0
                                && let Err(e) = crate::sc_gate::preflight(&app.cfg)
                            {
                                app.log(
                                    "warn",
                                    &format!(
                                        "[run] gate-dl unavailable for {gate_rows} gated row(s): {e}"
                                    ),
                                );
                            }
                            // pyw's lazy day-roll at the confirm read: a
                            // window left open across midnight must not
                            // confirm against yesterday's counts (the run's
                            // own write re-stamps the day).
                            app.cfg.bp_quota.roll();
                            let source = RunSource::Plan {
                                routed: app.routed.clone(),
                                conf: app.plan.conf.clone(),
                                quota_used: app.plan_quota,
                            };
                            app.start_run(source, ytdlp, tools::find_ffmpeg());
                        }
                    }
                    ctx.request_repaint();
                }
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
                // rows (wheel-scrollable body: absolute rows, self-clipped)
                let n = rows.len();
                let body = egui::Rect::from_min_max(
                    egui::pos2(tb.min.x, tb.min.y + HDR_H),
                    egui::pos2(tb.max.x, tb.max.y),
                );
                let max_off = (n as f32 * PITCH - body.height()).max(0.0);
                let body_resp = ui.allocate_rect(body, egui::Sense::hover());
                if body_resp.contains_pointer() {
                    let d = ui.input(|i| i.raw_scroll_delta.y);
                    if d != 0.0 {
                        app.tab_scroll = (app.tab_scroll + d).clamp(0.0, max_off);
                    }
                }
                // overlay scrollbar: allocated before the rows so a click
                // on the thumb does not also select the row beneath it
                let sb_on = max_off > 0.0 && n > 0;
                let sb_w = 6.0_f32;
                let (sb_track, sb_resp) = if sb_on {
                    let track = egui::Rect::from_min_max(
                        egui::pos2(body.max.x - sb_w - 3.0, body.min.y + 3.0),
                        egui::pos2(body.max.x - 3.0, body.max.y - 3.0),
                    );
                    let resp = ui.interact(track, ui.make_persistent_id("tab_scrollbar"), egui::Sense::drag());
                    (track, resp)
                } else {
                    let dead = egui::Rect::from_min_size(egui::pos2(-100.0, -100.0), egui::vec2(0.0, 0.0));
                    (dead, ui.interact(dead, ui.make_persistent_id("tab_scrollbar"), egui::Sense::drag()))
                };
                let sb_hot = sb_resp.hovered() || sb_resp.dragged();
                let prev_clip = ui.clip_rect();
                ui.set_clip_rect(body);
                for (i, row) in rows.iter().enumerate() {
                    let r = egui::Rect::from_min_size(
                        egui::pos2(
                            tb.min.x,
                            tb.min.y + HDR_H + i as f32 * PITCH - app.tab_scroll,
                        ),
                        Vec2::new(tb.width(), PITCH),
                    );
                    if r.max.y <= body.min.y {
                        continue;
                    }
                    if r.min.y >= body.max.y {
                        break;
                    }
                    let mut resp = ui.interact(r, ui.make_persistent_id(("row", i)), egui::Sense::click());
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
                    if row.gate {
                        let prov = row.gate_provider.as_deref().unwrap_or("gate");
                        resp = resp.on_hover_text(format!(
                            "gated {prov} page - sc-gate-dl walks the gate and delivers the SoundCloud original"
                        ));
                    }
                    if resp.clicked() && !sb_hot {
                        app.sel = i;
                    }
                }
                ui.set_clip_rect(prev_clip);

                if sb_on {
                    // thumb height = visible fraction of the content;
                    // position follows tab_scroll through max_off
                    let frac = (body.height() / (n as f32 * PITCH)).clamp(0.1, 1.0);
                    let thumb_h = sb_track.height() * frac;
                    let thumb = egui::Rect::from_min_size(
                        egui::pos2(
                            sb_track.min.x,
                            sb_track.min.y + (app.tab_scroll / max_off) * (sb_track.height() - thumb_h),
                        ),
                        Vec2::new(sb_w, thumb_h),
                    );
                    ui.painter().rect_filled(
                        sb_track,
                        Rounding::same(sb_w * 0.5),
                        Color32::from_rgba_unmultiplied(pal.line.r(), pal.line.g(), pal.line.b(), 60),
                    );
                    let thumb_col = if sb_resp.dragged() {
                        Color32::from_rgba_unmultiplied(pal.text2.r(), pal.text2.g(), pal.text2.b(), 215)
                    } else if sb_resp.hovered() {
                        Color32::from_rgba_unmultiplied(pal.text2.r(), pal.text2.g(), pal.text2.b(), 170)
                    } else {
                        Color32::from_rgba_unmultiplied(pal.text2.r(), pal.text2.g(), pal.text2.b(), 115)
                    };
                    ui.painter().rect_filled(thumb, Rounding::same(sb_w * 0.5), thumb_col);
                    if sb_resp.dragged() {
                        let pos = ui.input(|i| i.pointer.latest_pos());
                        if let Some(p) = pos {
                            let span = (sb_track.height() - thumb_h).max(1.0);
                            let f = (p.y - sb_track.min.y - thumb_h * 0.5) / span;
                            app.tab_scroll = (f * max_off).clamp(0.0, max_off);
                        }
                    }
                }

                // ---- compare strip (the run's progress strip replaces
                // it while a download is in flight)
                let st = egui::Rect::from_min_max(
                    egui::pos2(all.min.x, tb.max.y + 2.0),
                    all.max,
                );
                if app.run_busy {
                    paint_run_strip(ui, pal, st, app);
                } else {
                    paint_strip(ui, pal, st, rows.get(app.sel), app);
                }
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
    // platform badge - a gate row wears the gate lane's colour and its own
    // SC-GATE code: the delivery is a SoundCloud original, but sc-gate-dl
    // walks the gate for it instead of yt-dlp.
    let (code_txt, pc, pcd) = if row.gate {
        ("SC-GATE", pal.gate, pal.gate_dim)
    } else {
        let (pc, pcd) = match row.from {
            Platform::Beatport => (pal.bp, pal.bp_dim),
            Platform::SoundCloud => (pal.sc, pal.sc_dim),
            Platform::YouTube => (pal.yt, pal.yt_dim),
        };
        (row.from.code(), pc, pcd)
    };
    let code = RichText::new(code_txt).size(10.5).strong().color(pc).monospace();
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
        // R3: the dup chip carries the library reason - folder, kind,
        // file name of the first hit in scan order.
        if ch == "dup" && !row.skip_why.is_empty() {
            let resp = ui.interact(
                cr,
                ui.make_persistent_id(("dupwhy", row.idx)),
                egui::Sense::hover(),
            );
            resp.on_hover_text(format!("dup\n\n{}", row.skip_why));
        }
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

/// Tags an untagged run log line for the strip (run() sends plain
/// strings; the strip colours by tag).
fn run_log_tag(s: &str) -> &'static str {
    let l = s.to_lowercase();
    if l.starts_with("skipped") {
        "skip"
    } else if l.contains("fail")
        || l.contains("error")
        || l.contains("gave up")
        || l.contains("interrupt")
    {
        "warn"
    } else if l.starts_with("plan confirmed") || l.contains("tidy") {
        "info"
    } else {
        "dl"
    }
}

/// pyw 3639 `_match_case`: the chosen candidate takes the token's
/// casing - an ALLCAPS token goes upper, a Capitalized one gets its
/// first letter capped, anything else lowercases.
fn match_case(token: &str, cand: &str) -> String {
    let cased: Vec<char> = token.chars().filter(|c| c.is_alphabetic()).collect();
    if !cased.is_empty() && cased.iter().all(|c| c.is_uppercase()) {
        cand.to_uppercase()
    } else if token.chars().next().is_some_and(|c| c.is_uppercase()) {
        let mut it = cand.chars();
        match it.next() {
            Some(f) => f.to_uppercase().collect::<String>() + it.as_str(),
            None => String::new(),
        }
    } else {
        cand.to_lowercase()
    }
}

/// The compare strip's run-time face: current track + fraction bar with
/// the cancel/pause controls right-anchored (pyw's progress strip).
fn paint_run_strip(ui: &mut Ui, pal: &Pal, st: egui::Rect, app: &mut App) {
    ui.painter().rect_filled(st, Rounding::same(8.0), pal.bg2);
    ui.painter().rect_stroke(st, Rounding::same(8.0), Stroke::new(1.0_f32, pal.line));
    let pad = 12.0;
    let cy = st.center().y;
    let x0 = st.min.x + pad;
    let btn_area = 210.0;
    let bar_w = (st.width() - pad * 2.0 - btn_area).max(80.0);
    // track title
    let title = if app.prog_title.is_empty() {
        "starting\u{2026}"
    } else {
        app.prog_title.as_str()
    };
    paint_t(
        ui,
        x0,
        cy - 18.0,
        RichText::new(title).size(12.0).color(pal.text).monospace(),
        st.width() - pad * 2.0 - btn_area,
    );
    // fraction bar
    let bar = egui::Rect::from_min_size(egui::pos2(x0, cy + 2.0), Vec2::new(bar_w, 10.0));
    ui.painter().rect_filled(bar, Rounding::same(5.0), pal.band);
    ui.painter().rect_stroke(bar, Rounding::same(5.0), Stroke::new(1.0_f32, pal.line));
    if let Some(f) = app.prog_frac {
        let f = f.clamp(0.0, 1.0) as f32;
        ui.painter().rect_filled(
            egui::Rect::from_min_size(bar.min, Vec2::new(bar_w * f, 10.0)),
            Rounding::same(5.0),
            pal.accent,
        );
        paint_t(
            ui,
            x0 + bar_w + 8.0,
            cy + 7.0,
            RichText::new(format!("{}%", (f * 100.0) as u32))
                .size(10.5)
                .color(pal.text3)
                .monospace(),
            46.0,
        );
    }
    // controls, right-anchored
    let mut rx = st.max.x - pad;
    let wc = btn_w(ui, "Cancel");
    rx -= wc;
    let (_, cc) = button_pill(ui, pal, rx, cy, "Cancel", pal.red, "runcancel");
    if cc {
        if let Some(c) = app.run_ctl.as_ref() {
            c.cancel.store(true, Ordering::Relaxed);
        }
        app.log("info", "[run] cancel requested");
    }
    rx -= 8.0;
    let paused = app
        .run_ctl
        .as_ref()
        .is_some_and(|c| c.paused.load(Ordering::Relaxed));
    let (pl, pc) = if paused {
        ("Resume", pal.green)
    } else {
        ("Pause", pal.weak)
    };
    let wp = btn_w(ui, pl);
    rx -= wp;
    let (_, cp) = button_pill(ui, pal, rx, cy, pl, pc, "runpause");
    if cp
        && let Some(c) = app.run_ctl.as_ref() {
            c.paused.fetch_xor(true, Ordering::Relaxed);
        }
}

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
    // The inspector's toggle writes the flag through the paint (absolute
    // painting, no widget tree) - read it back before the inspector
    // overlay paints below.
    let mut insp_open = app.insp_open;

    // Always three cards: source | verdict | delivery. The left card is the
    // pasted link's platform - where the row came from. The right card is
    // what the run downloads from: the chosen variant's provider for a match
    // (the pro lane's engine hit can come from TIDAL, not beatport.com),
    // SOUNDCLOUD for an SC fallback, YOUTUBE for a DRM/Go+ flip or a pasted
    // YT URL. The verdict stays empty on delivery-only rows.
    let total_w = st.width() - pad * 2.0;
    let sc_w = total_w * 0.30;
    let vd_w = total_w * 0.34;
    let bp_w = total_w - sc_w - vd_w - gap * 2.0;
    let x0 = st.min.x + pad;
    let y0 = st.min.y + pad;
    let h = st.height() - pad * 2.0;

    // source card (left): the pasted link's platform - where the row came
    // from. A SC-playlist upload that matched a BP variant, or that flips
    // to a YT download, still labels SoundCloud here; the right card
    // carries the delivery platform.
    let sc_r = egui::Rect::from_min_size(egui::pos2(x0, y0), Vec2::new(sc_w, h));
    card(ui, pal, sc_r);
    let (plat_label, plat_col) = match row.entry_plat {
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

    // verdict card (middle): the gate's verdict surface (R1). `gates`
    // present = the matcher ran and this is its report - the per-gate
    // breakdown renders (matched or not); absent = a delivery-only row
    // (SC/YT/gate lane never searched) and the card degrades to the
    // delivery label + flat why.
    let vd_r = egui::Rect::from_min_size(egui::pos2(sc_r.max.x + gap, y0), Vec2::new(vd_w, h));
    card(ui, pal, vd_r);
    let mut cy = vd_r.min.y + 16.0;
    let vx = vd_r.min.x + pad;
    paint_t(ui, vx, cy, RichText::new("VERDICT").size(9.5).color(pal.text3).strong().monospace(), vd_w);
    cy += 18.0;
    match row.gates.as_ref() {
        Some(g) => paint_verdict(ui, pal, app, vd_r, row, g, &mut cy, &mut insp_open),
        None => {
            // delivery-only row: the flat why under the tier word (the
            // phase-2 render), kept for rows the matcher never saw.
            let tier = RichText::new(row.tier.as_str()).size(12.0).color(pal.text2).strong().monospace();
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

    // right card: the delivery - what the run actually downloads from. A
    // match shows the chosen variant under its own provider's label (the
    // pro lane's engine hit can come from TIDAL, not beatport.com); an SC
    // fallback or a YT flip shows the upload's cleansed title and credit
    // line under the delivery's platform label.
    let bp_r = egui::Rect::from_min_size(egui::pos2(vd_r.max.x + gap, y0), Vec2::new(bp_w, h));
    card(ui, pal, bp_r);
    let mut cy = bp_r.min.y + 16.0;
    let bp_tw = bp_w - pad * 2.0;
    let bx = bp_r.min.x + pad;
    if !row.bp_title.is_empty() {
        let label = source_label(&row.bp_source);
        let col = match label.as_str() {
            "TIDAL" => pal.text,
            "SPOTIFY" => pal.green,
            "AMAZON" => pal.weak,
            "QOBUZ" => pal.sc,
            "DEEZER" => pal.blue,
            _ => pal.bp,
        };
        paint_t(ui, bx, cy, RichText::new(label).size(9.5).color(col).strong().monospace(), bp_w);
        cy += 20.0;
        let bp_t = RichText::new(fit1(ui, &row.bp_title, 12.0, bp_tw)).size(12.0).color(pal.text).monospace();
        paint_t(ui, bx, cy, bp_t.clone(), bp_tw);
        cy += text_h(ui, bp_t, bp_tw).max(16.0) + 4.0;
        let bp_s1 = RichText::new(fit1(ui, &row.bp_sub1, 10.5, bp_tw)).size(10.5).color(pal.text3).monospace();
        paint_t(ui, bx, cy, bp_s1.clone(), bp_tw);
        cy += text_h(ui, bp_s1, bp_tw).max(14.0) + 3.0;
        paint_t(ui, bx, cy, RichText::new(fit1(ui, &row.bp_sub2, 10.5, bp_tw)).size(10.5).color(pal.text3).monospace(), bp_tw);
    } else {
        // a gate row's delivery is the gate walk itself: the card reads
        // SC-GATE and names the provider under the title.
        let (plat_label, plat_col) = if row.gate {
            ("SC-GATE", pal.gate)
        } else {
            match row.from {
                Platform::SoundCloud => ("SOUNDCLOUD", pal.sc),
                Platform::YouTube => ("YOUTUBE", pal.yt),
                Platform::Beatport => ("BEATPORT", pal.bp),
            }
        };
        paint_t(ui, bx, cy, RichText::new(plat_label).size(9.5).color(plat_col).strong().monospace(), bp_w);
        cy += 20.0;
        let dl_t = RichText::new(fit1(ui, &row.after, 12.0, bp_tw)).size(12.0).color(pal.text).monospace();
        paint_t(ui, bx, cy, dl_t.clone(), bp_tw);
        cy += text_h(ui, dl_t, bp_tw).max(16.0) + 4.0;
        let sub = if row.gate {
            format!(
                "sc-gate-dl \u{00b7} {}",
                row.gate_provider.as_deref().unwrap_or("gate")
            )
        } else {
            row.sc_sub.clone()
        };
        paint_t(ui, bx, cy, RichText::new(fit1(ui, &sub, 10.5, bp_tw)).size(10.5).color(pal.text3).monospace(), bp_tw);
    }

    // the candidate inspector overlay (R1): over the right-hand cards when
    // open, listing the gate's rows in selection order.
    if insp_open {
        paint_inspector(ui, pal, row.gates.as_ref(), st);
    }
    app.insp_open = insp_open;
}

/// One verdict-card line: label column + value column, state-coloured.
/// `vx` is the card's left text edge, `cy` the line's centre (advanced by
/// one row pitch). The dot column at the card's right edge repeats the
/// state's colour so ok/fail reads at a glance without the text.
#[allow(clippy::too_many_arguments)] // one cell per arg: the card's line columns
fn verdict_line(ui: &Ui, pal: &Pal, vx: f32, cy: &mut f32, card_w: f32, label: &str, value: &str, col: Color32) {
    let lab = RichText::new(label).size(9.5).color(pal.text3).monospace();
    let tw = card_w * 0.30;
    let val_w = card_w - tw - 18.0;
    let val = fit1(ui, value, 10.5, val_w);
    let v = RichText::new(&val).size(10.5).color(col).monospace();
    paint_t(ui, vx, *cy, lab, tw);
    paint_t(ui, vx + tw, *cy, v, val_w);
    let mark = '\u{00b7}';
    paint_t(ui, vx + card_w - 12.0, *cy, RichText::new(mark).size(10.5).color(col).monospace(), 12.0);
    *cy += 17.0;
}

/// The verdict card's matched/unmatched body: header (tier + row idx),
/// the per-gate lines, the score/pool footer, and the controls row
/// (candidates toggle; Accept/Reject when a weak match pends). `cy`
/// arrives below the VERDICT header and advances per painted line.
#[allow(clippy::too_many_arguments)] // the card paints from the row, its gates, and the layout state
fn paint_verdict(
    ui: &mut Ui,
    pal: &Pal,
    app: &mut App,
    vd_r: egui::Rect,
    row: &PlanRow,
    g: &Gates,
    cy: &mut f32,
    insp_open: &mut bool,
) {
    let pad = 12.0;
    let card_w = vd_r.width() - pad * 2.0;
    let vx = vd_r.min.x + pad;

    // header: the tier word, the row it judges, the pending flag
    let mut header = match row.tier {
        MatchTier::Exact => "EXACT".to_string(),
        MatchTier::Strong => "STRONG".to_string(),
        MatchTier::Weak => "WEAK".to_string(),
        MatchTier::None => "NO MATCH".to_string(),
    };
    header.push_str(&format!("  \u{00b7}  row #{}", row.idx));
    if row.weak_pending {
        header.push_str("  \u{00b7}  pending");
    }
    let hcol = match row.tier {
        MatchTier::Exact => pal.green,
        MatchTier::Strong => pal.blue,
        MatchTier::Weak => pal.weak,
        MatchTier::None => pal.text2,
    };
    let ht = RichText::new(&header).size(12.0).color(hcol).strong().monospace();
    paint_t(ui, vx, *cy, ht.clone(), card_w);
    *cy += text_h(ui, ht, card_w).max(16.0) + 5.0;

    // per-gate lines. A NONE row's Gates still carries the states the
    // gate computed before rejecting - the artist credit line is the
    // row's own resolved credit, so it renders under the entry, and the
    // reason_note (if any) lands in the footer.
    let credit_val = if g.credit.is_empty() {
        "credit unknown".to_string()
    } else {
        format!("credit {}", g.credit)
    };
    let credit_col = match g.credit.as_str() {
        "full" | "token" => pal.green,
        "partial" | "title" | "title_partial" => pal.weak,
        "unknown" | "" => pal.text3,
        _ => pal.text2,
    };
    verdict_line(ui, pal, vx, cy, card_w, "artist", &credit_val, credit_col);
    let (idtxt, idcol): (&str, Color32) = if g.title_exact {
        ("title exact", pal.green)
    } else if g.identity {
        ("same recording", pal.green)
    } else {
        ("title not identical", pal.text2)
    };
    verdict_line(ui, pal, vx, cy, card_w, "title", idtxt, idcol);
    let edit_mismatch_txt = format!("edit mismatch: SC {} vs BP {}", g.edit_sc, g.edit_bp);
    let (rm_txt, rm_col) = match g.remix {
        RemixState::Aligned => ("remix aligned", pal.green),
        RemixState::Conflict if g.edit_mismatch => (edit_mismatch_txt.as_str(), pal.red),
        RemixState::Conflict => ("remix conflict", pal.weak),
        RemixState::Bare => ("no edit asked", pal.text3),
        RemixState::NotAsked => ("edit not asked", pal.text3),
    };
    verdict_line(ui, pal, vx, cy, card_w, "remix", rm_txt, rm_col);
    let dur_ok_txt = format!("duration ok  (Δ {:.1}s)", g.dur_diff.unwrap_or(0.0));
    let dur_near_txt = format!("duration near  (Δ {:.1}s)", g.dur_diff.unwrap_or(0.0));
    let dur_off_txt = format!("duration off  (Δ {:.1}s)", g.dur_diff.unwrap_or(0.0));
    let (dur_txt, dur_col) = match g.duration {
        DurState::Ok => (dur_ok_txt.as_str(), pal.green),
        DurState::Near => (dur_near_txt.as_str(), pal.weak),
        DurState::Off => (dur_off_txt.as_str(), pal.red),
        DurState::Unknown => ("duration unknown", pal.text3),
    };
    verdict_line(ui, pal, vx, cy, card_w, "duration", dur_txt, dur_col);
    let (yr_txt, yr_col) = match g.year {
        YearState::Ok => ("year ok", pal.green),
        YearState::Mismatch => ("year mismatch", pal.weak),
        YearState::Unknown => ("year unknown", pal.text3),
    };
    verdict_line(ui, pal, vx, cy, card_w, "year", yr_txt, yr_col);
    let (is_txt, is_col) = match g.isrc {
        IsrcState::Match => ("isrc match", pal.green),
        IsrcState::Diff => ("isrc diff", pal.red),
        IsrcState::Unknown => ("isrc unknown", pal.text3),
    };
    verdict_line(ui, pal, vx, cy, card_w, "isrc", is_txt, is_col);

    // footer: score + pool context, then the swap / reason notes
    let foot = format!("score {:.2}  \u{00b7}  pool {}/{}", g.score, g.pool, g.n_candidates);
    let ft = RichText::new(foot).size(9.5).color(pal.text3).monospace();
    paint_t(ui, vx, *cy, ft.clone(), card_w);
    *cy += text_h(ui, ft, card_w).max(13.0) + 3.0;
    if let Some(s) = &g.swap {
        let stt = RichText::new(fit1(ui, s, 9.5, card_w)).size(9.5).color(pal.text2).monospace();
        paint_t(ui, vx, *cy, stt.clone(), card_w);
        *cy += text_h(ui, stt, card_w).max(13.0) + 2.0;
    }
    if let Some(n) = &g.reason_note {
        let nt = RichText::new(fit1(ui, n, 9.5, card_w)).size(9.5).color(pal.weak).monospace();
        paint_t(ui, vx, *cy, nt.clone(), card_w);
        *cy += text_h(ui, nt, card_w).max(13.0) + 2.0;
    }

    // controls: Accept/Reject (weak pending), then the candidates toggle
    let by = vd_r.max.y - 22.0;
    let bx = vd_r.min.x + pad;
    let mut next_x = bx;
    if row.weak_pending {
        let (w1, c1) = button_pill(ui, pal, next_x, by, "Accept BP", pal.green, "strip_acc");
        if c1 {
            if let Some(r) = app.plan.rows.get_mut(app.sel) {
                r.tier = MatchTier::Strong;
                r.weak_pending = false;
            }
            app.log("ok", &format!("[plan] #{} weak accepted - BP {}", row.idx, row.bp_title));
            ctx_repaint(ui);
        }
        next_x += w1 + 8.0;
        let (w2, c2) = button_pill(ui, pal, next_x, by, "Reject \u{2192} SC", pal.red, "strip_rej");
        if c2 {
            if let Some(r) = app.plan.rows.get_mut(app.sel) {
                r.tier = MatchTier::Exact;
                r.quota = "F \u{2192} SC".into();
                r.weak_pending = false;
            }
            app.log("ok", &format!("[plan] #{} weak rejected - SC fallback", row.idx));
            ctx_repaint(ui);
        }
        next_x += w2 + 8.0;
    }
    let label = if *insp_open { "hide candidates" } else { "candidates" };
    let (_, c3) = button_pill(ui, pal, next_x, by, label, pal.accent, "strip_insp");
    if c3 {
        *insp_open = !*insp_open;
        ctx_repaint(ui);
    }

    // R2 pin (right-aligned in the control row): lock this row's chosen
    // variant so a re-resolve can't replace it; a pin beats the
    // outage-survival merge and the fresh match alike.
    let pin_url = app
        .routed
        .get(app.sel)
        .map(|r| r.entry.url.clone())
        .unwrap_or_default();
    let pinned = !pin_url.is_empty() && app.pins.contains_key(&pin_url);
    let (plabel, pcol) = if pinned {
        ("pinned", pal.weak)
    } else {
        ("pin", pal.accent)
    };
    let pw = btn_w(ui, plabel);
    let (_, cp) = button_pill(ui, pal, vd_r.max.x - pad - pw, by, plabel, pcol, "strip_pin");
    if cp && !pin_url.is_empty() {
        let mut msg = String::new();
        if let Some(r) = app.routed.get(app.sel) {
            if pinned {
                app.pins.remove(&pin_url);
                msg = format!("[plan] #{} unpinned", r.idx);
            } else {
                let k = KnownMatch {
                    source: r.source,
                    chosen: r.chosen.clone(),
                    tier: r.tier,
                    format: r.format.clone(),
                    reason: r.reason.clone(),
                };
                app.pins.insert(pin_url.clone(), k);
                msg = format!("[plan] #{} pinned - {} {}", r.idx, r.source.label(), r.format);
            }
        }
        if !msg.is_empty() {
            app.log("ok", &msg);
        }
        let _ = save_pins(&pins_path(), &app.pins);
        ctx_repaint(ui);
    }
}

/// The candidate inspector: the gate's per-candidate verdicts (R1's
/// RowInfo mirror finally read), in selection order, over the right-hand
/// cards of the strip.
fn paint_inspector(ui: &mut Ui, pal: &Pal, gates: Option<&Gates>, st: egui::Rect) {
    let pad = 12.0;
    let r = egui::Rect::from_min_max(
        egui::pos2(st.min.x + 4.0, st.max.y - 320.0),
        egui::pos2(st.max.x - 4.0, st.max.y - 4.0),
    );
    // overlay panel
    ui.painter()
        .rect_filled(r, Rounding::same(8.0), pal.bg2);
    ui.painter()
        .rect_stroke(r, Rounding::same(8.0), Stroke::new(1.0_f32, pal.line));
    let x = r.min.x + pad;
    let mut cy = r.min.y + 16.0;
    let hdr = RichText::new("CANDIDATES").size(9.5).color(pal.text3).strong().monospace();
    paint_t(ui, x, cy, hdr, r.width());
    cy += 18.0;
    let Some(g) = gates else {
        paint_t(ui, x, cy, RichText::new("no candidates recorded").size(10.5).color(pal.text3).monospace(), r.width() - pad * 2.0);
        return;
    };
    if g.rows.is_empty() {
        paint_t(ui, x, cy, RichText::new("search returned no rows").size(10.5).color(pal.text3).monospace(), r.width() - pad * 2.0);
        return;
    }
    // columns: score / id / title+mix / artist / states
    let row_h = 17.0;
    let max_rows = ((r.height() - 40.0) / row_h).floor() as usize;
    let shown = g.rows.iter().take(max_rows.min(24));
    let tw = r.width() - pad * 2.0;
    for (n, ri) in shown.enumerate() {
        let bg = if n % 2 == 0 { pal.band } else { pal.bg2 };
        ui.painter()
            .rect_filled(egui::Rect::from_min_size(egui::pos2(x - 4.0, cy - 9.0), Vec2::new(tw + 8.0, row_h)), Rounding::same(3.0), bg);
        let states = format!(
            "{} {} {} {}",
            ri.remix.as_str(),
            ri.duration_state.as_str(),
            ri.year_state.as_str(),
            ri.isrc.as_str(),
        );
        let title = if ri.mix_name.is_empty() {
            ri.title.clone()
        } else {
            format!("{} ({})", ri.title, ri.mix_name)
        };
        let line = format!(
            "{:.3}  {}  {}  \u{00b7}  {}",
            ri.score,
            ri.id.as_deref().unwrap_or("-"),
            title,
            states,
        );
        let t = RichText::new(fit1(ui, &line, 10.0, tw - 8.0)).size(10.0).color(pal.text2).monospace();
        paint_t(ui, x, cy, t, tw - 8.0);
        cy += row_h;
    }
    if g.rows.len() > max_rows.min(24) {
        paint_t(ui, x, cy, RichText::new(format!("{} of {} rows shown", max_rows.min(24), g.rows.len())).size(9.5).color(pal.text3).monospace(), tw);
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

    fn field(ui: &mut Ui, pal: &Pal, label: &str, val: &mut String, hint: &str, tip: &str) {
        ui.label(RichText::new(label).size(10.5).color(pal.text3).monospace());
        ui.add_sized(
            Vec2::new(ui.available_width(), 24.0),
            egui::TextEdit::singleline(val)
                .hint_text(hint.to_string())
                .font(FontId::new(11.0, FontFamily::Name("__jbmono".into()))),
        )
        .on_hover_text(tip);
        ui.add_space(5.0);
    }

    fn combo(ui: &mut Ui, pal: &Pal, id: &str, sel: &mut usize, opts: &[&str], tip: &str) {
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
            })
            .response
            .on_hover_text(tip);
    }

    fn cb(ui: &mut Ui, pal: &Pal, label: &str, v: &mut bool, tip: &str) {
        ui.checkbox(v, RichText::new(label).size(11.5).color(pal.text2).monospace())
            .on_hover_text(tip);
        ui.add_space(2.0);
    }

    fn rail(&mut self, ui: &mut Ui, pal: &Pal) {
        Self::group(ui, pal, "PLAYLISTS", |ui, pal| {
            let mut removed: Option<usize> = None;
            let mut idx = 0usize;
            while idx < self.playlists.len() {
                let pl = &self.playlists[idx];
                let name = if pl.title.is_empty() {
                    format!("\u{25be} {}", url_name(&pl.url))
                } else {
                    format!(
                        "\u{25be} {} \u{00b7} {} track{}",
                        pl.title,
                        pl.count,
                        if pl.count == 1 { "" } else { "s" }
                    )
                };
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(name)
                            .size(11.5)
                            .color(pal.text2)
                            .monospace(),
                    );
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("\u{2715}").size(10.0).color(pal.text3).monospace(),
                            )
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE),
                        )
                        .on_hover_text("remove this playlist from the rail")
                        .clicked()
                    {
                        removed = Some(idx);
                    }
                });
                idx += 1;
            }
            if let Some(i) = removed {
                self.playlists.remove(i);
                self.cfg.playlists = self.playlists.clone();
                self.cfg.save();
            }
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
                    // remember the pasted links in the rail (deduped by
                    // url, newest first); a single-playlist batch gets its
                    // title + count backfilled when the plan arrives
                    let mut added = false;
                    for l in &parsed {
                        if !self.playlists.iter().any(|p| p.url == l.url) {
                            self.playlists.insert(
                                0,
                                SavedPlaylist {
                                    url: l.url.clone(),
                                    title: String::new(),
                                    count: 0,
                                },
                            );
                            added = true;
                        }
                    }
                    if added {
                        self.cfg.playlists = self.playlists.clone();
                        self.cfg.save();
                    }
                    if parsed.len() == 1 {
                        // set even when the url was already listed, so a
                        // re-paste still refreshes title + count
                        self.pending_pl = Some(parsed[0].url.clone());
                    }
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
            ui.label(RichText::new("save to").size(10.5).color(pal.text3).monospace());
            ui.horizontal(|ui| {
                ui.add_sized(
                    Vec2::new(ui.available_width() - 34.0, 24.0),
                    egui::TextEdit::singleline(&mut self.save_to)
                        .hint_text(r"C:\Music".to_string())
                        .font(FontId::new(11.0, FontFamily::Name("__jbmono".into()))),
                )
                .on_hover_text(TIP_SAVE_TO);
                // pyw's folder browse: native pick-folder, starting where
                // the field already points when that is a real directory.
                if ui
                    .add_sized(
                        Vec2::new(28.0, 24.0),
                        egui::Button::new(RichText::new("\u{2026}").size(13.0).monospace()),
                    )
                    .clicked()
                {
                    let mut d = rfd::FileDialog::new();
                    if std::path::Path::new(&self.save_to).is_dir() {
                        d = d.set_directory(self.save_to.as_str());
                    }
                    if let Some(p) = d.pick_folder() {
                        self.save_to = p.to_string_lossy().into_owned();
                    }
                }
            });
            ui.add_space(5.0);
            Self::cb(ui, pal, "subfolder per playlist", &mut self.folder, TIP_SUBFOLDER);
        });

        Self::group(ui, pal, "OUTPUT", |ui, pal| {
            ui.label(RichText::new("format").size(10.5).color(pal.text3).monospace());
            Self::combo(ui, pal, "fmt", &mut self.format, &FORMATS, TIP_FORMATS);
            ui.add_space(5.0);
            ui.label(RichText::new("quality").size(10.5).color(pal.text3).monospace());
            Self::combo(ui, pal, "qual", &mut self.quality, &QUALITIES, TIP_QUALITY);
            ui.add_space(6.0);
            Self::cb(ui, pal, "embed tags", &mut self.embed_tags, TIP_EMBED_TAGS);
            Self::cb(ui, pal, "embed cover", &mut self.embed_cover, TIP_EMBED_COVER);
            Self::cb(ui, pal, "retry DRM-blocked on YouTube", &mut self.retry_drm, TIP_RETRY_DRM);
            Self::cb(ui, pal, "skip already-downloaded", &mut self.skip_dl, TIP_SKIP);
        });

        Self::group(ui, pal, "TIMING & RETRY", |ui, pal| {
            Self::cb(ui, pal, "random pause between downloads", &mut self.random_pause, TIP_PAUSE);
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut self.pause_min)
                        .range(0.0..=10.0)
                        .speed(0.05)
                        .suffix("s"),
                )
                .on_hover_text(TIP_PAUSE_RANGE);
                ui.label(RichText::new("\u{2013}").color(pal.text3));
                ui.add(
                    egui::DragValue::new(&mut self.pause_max)
                        .range(0.0..=30.0)
                        .speed(0.05)
                        .suffix("s"),
                )
                .on_hover_text(TIP_PAUSE_RANGE);
            });
            ui.add_space(2.0);
            Self::cb(ui, pal, "retry rate-limited", &mut self.retry_rl, TIP_RL);
        });

        Self::group(ui, pal, "TITLE CLEANING", |ui, _pal| {
            ui.horizontal_wrapped(|ui| {
                for (i, lab) in CLEAN_LABELS.iter().enumerate() {
                    let active = self.clean[i];
                    if ui
                        .selectable_label(active, RichText::new(*lab).size(10.5).monospace())
                        .on_hover_text(CLEAN_TIPS[i])
                        .clicked()
                    {
                        self.clean[i] = !active;
                    }
                }
            });
        });

        Self::group(ui, pal, "DOWNLOAD OPTIONS", |ui, pal| {
            Self::cb(ui, pal, "weak match \u{2192} edit to SC", &mut self.weak_edit_sc, TIP_WEAK_EDIT);
            Self::cb(ui, pal, "auto-confirm weak", &mut self.auto_weak, TIP_AUTO_WEAK);
            Self::cb(ui, pal, "beatport AAC 256", &mut self.beatport_aac, TIP_AAC);
            Self::cb(ui, pal, "beatport only", &mut self.beatport_only, TIP_BP_ONLY);
            ui.add_space(3.0);
            ui.label(RichText::new("quota overflow").size(10.5).color(pal.text3).monospace());
            Self::combo(ui, pal, "ovf", &mut self.overflow, &OVERFLOWS, TIP_OVF);
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("dur tol").size(10.5).color(pal.text3).monospace());
                ui.add(
                    egui::DragValue::new(&mut self.dur_tol)
                        .range(0.0..=60.0)
                        .speed(0.1)
                        .suffix("s"),
                )
                .on_hover_text(TIP_DUR_TOL);
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("bp throttle").size(10.5).color(pal.text3).monospace());
                ui.add(
                    egui::DragValue::new(&mut self.bp_throttle)
                        .range(0.0..=10.0)
                        .speed(0.05)
                        .suffix("s"),
                )
                .on_hover_text(TIP_BP_THROTTLE);
            });
            ui.add_space(2.0);
            Self::cb(ui, pal, "redo FLAC when quota frees", &mut self.redo_flac, TIP_REDO);
        });

        Self::group(ui, pal, "COOKIES", |ui, pal| {
            ui.label(RichText::new("source").size(10.5).color(pal.text3).monospace());
            Self::combo(ui, pal, "ck", &mut self.cookie_src, &COOKIES, TIP_COOKIES);
            if self.cookie_src == 4 {
                ui.add_space(5.0);
                Self::field(ui, pal, "cookies file", &mut self.cookie_file, "Netscape cookies.txt", TIP_COOKIE_FILE);
            }
        });

        Self::group(ui, pal, "REKORDBOX", |ui, pal| {
            Self::cb(ui, pal, "sync after download", &mut self.rb_sync, TIP_RB);
            Self::field(ui, pal, "rekordbox folder", &mut self.rb_folder, "Soundcloud Playlists", TIP_RB_FOLDER);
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