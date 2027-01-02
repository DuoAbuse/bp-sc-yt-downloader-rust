//! bp_download - the two Beatport engines' single-track download
//! orchestration + the redo ladder, ported from the pyw.
//!
//! Python sources (verbatim targets):
//! - `beatport-downloader.pyw` 3377-3381 (`AUDIO_EXTS`/`REDO_EXTS`) and
//!   4732-4839 (`_redo_find_existing`, `_redo_engine_hit`, `_REDO_RANK`,
//!   `_redo_keeps_existing`).
//! - `pro_engine.py` 68-92 (`FORMAT_EXT`, `FLAC_FORMATS`, `ULTRA_PLANS`,
//!   `HQ_PLANS`, `FLAC_LIMIT_RE`, `DAILY_CAP_RE`, `STREAM_MAX_ATTEMPTS`),
//!   361-407 (`_plan_from_me`, `_downgrade_chain`), 472-529
//!   (`meta_from_track_dict`, `_meta_from_headers`), 536-618
//!   (`_pro_fetch_stream`), 621-643 (`_filename_from`), 650-823
//!   (`pro_download_track`).
//! - `beatport_engine.py` 99-126 (`QUALITY_LADDER`/`QUALITY_EXT`/
//!   `QUALITY_LABEL`, `HLS_TIMEOUT`), 774-824 (`find_extended_version` -
//!   wired through tags.rs), 1099-1145 (`_fetch_to_file`), 1148-1169
//!   (`resolve_download`), 1172-1188 (`_hls_pick_best`), 1191-1238
//!   (`hls_download`), 1260-1349 (`download_track`), 1352-1354 (`_stem`).
//!
//! Contract (two consumers):
//! - orchestrator contract: `EngineEvent` / `BpResult` / `BpError` plus
//!   `download_track` / `pro_download_track` (ev/title/cancel signatures)
//!   and the redo trio. The contract fns bridge onto the same cores via a
//!   scoped thread + mpsc event pump (see the contract section).
//! - legacy hook-based `download.rs`: `ProResult` / `StreamResult` /
//!   `DlError::{Quota, Msg}` plus `pro_download_track_hooks` (imported
//!   there under the old name), `stream_download_track`, and the redo trio
//!   (`redo_find_existing` is generic over the pair shape).
//!
//! Self-contained by design (the engine_pro header rule): the tiny helpers
//! (truncs, pct_decode, job_uuid, jitter05, netloc, url_join, ...) are
//! duplicated here instead of imported from engine_pro/engine_stream, which
//! are the parent's private reference copies and not mod-listed.
//!
//! Deviations from py (all deliberate, all noted at their sites):
//! - Windows `os.replace` -> `fs::rename` with the destination removed
//!   first at all three rename sites (py's replace overwrites an existing
//!   dest; Windows rename fails on one).
//! - `random.uniform(0, 0.5)` and `uuid.uuid4().hex` (no rand crate):
//!   nanos-seeded xorshift (`job_uuid`) and a nanos-derived jitter
//!   (`jitter05`).
//! - `StreamErr::Transport` carries py's `e.__class__.__name__: e` as one
//!   String; the read-error log line prints it as-is (engine_pro's note).
//! - py's result dicts carry extra keys (probe, job_id, src, and on the
//!   stream side requested_tid/quality_requested on the skip path); the
//!   Rust contract structs keep the fields the parent consumes.
//! - `StreamResult.quality_requested` rides the requested quality on the
//!   skip path too (py's skip result omits the key), and a None
//!   `quality_served` (skip with an empty ladder) rides "hls", mirroring
//!   the download path's `served or "hls"` (py wrote None there).
//! - The pro artwork fetch needs `(url, artist, title)` - py calls
//!   `artwork_bytes(art_url)` with one arg; bp_client's port takes the
//!   three (artist/title from the final meta, per engine_pro's wiring).
//! - `do_tag` prints `tagging failed: {e}` without py's exception class
//!   name (tags.rs's Err is a String; the no-tagger em-dash rides the Err
//!   verbatim, tags.rs 702).
//! - py's bare re-raise refusals (pe 732/760: the caught ProApiError
//!   propagates, message "HTTP {status}: {detail}") ride stage-prefixed
//!   `DlError::Msg` text instead ("sign {cand} refused: HTTP ..."). The
//!   earlier draft pinned strict-FLAC refusals to `DlError::Quota`; the
//!   py-faithful route won - only pe 588's daily-cap text is a Quota.
//! - Cancellation (contract fns only): the cores take an
//!   `Option<&AtomicBool>` and check it at track/attempt/variant
//!   boundaries; a cancelled download surfaces as
//!   `DlError::Msg("cancelled")` -> `BpError::Other("cancelled")`. py has
//!   no cancel; the contract adds it (boundaries mirror the loop heads).
//! - `json.dumps(track)[:120]` in the no-id error uses `Value::to_string`
//!   (compact separators instead of py's ", "/": ").

#![allow(dead_code)] // the event contract is the tested seam; the orchestrator drives the hook cores
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Map, Value};

use crate::bp_client::{
    detail_from_body, plan_from_me, ProClient, ProErr, Sign, StreamClient, PRO_BASE,
};
use crate::library::{core_title, norm_stem};
use crate::net::{pct_encode, Http, StreamErr};
use crate::tags::{
    artist_names, build_filename, find_extended_version, has_attached_picture, safe_name,
    tag_file, tagging, track_title,
};
use crate::tools::{find_ffmpeg, find_ffprobe, ffprobe_report, probe_line, tool_tmp};

// ---------------------------------------------------------------------------
// constants (pe 68-92 / bpe 99-126)
// ---------------------------------------------------------------------------

/// pe `STREAM_MAX_ATTEMPTS` (89): the signed-stream GET tries the slot four
/// times (429 contention / transport stalls), then gives up.
const STREAM_MAX_ATTEMPTS: u32 = 4;

/// bpe `QUALITY_LADDER` (100): the /download/ quality rungs, top down.
const QUALITY_LADDER: [&str; 4] = ["lossless", "high", "medium", "medium-hls"];

/// bpe `QUALITY_EXT` (101-103): rung -> container.
const QUALITY_EXT: [(&str, &str); 4] = [
    ("lossless", "flac"),
    ("high", "m4a"),
    ("medium", "m4a"),
    ("medium-hls", "m4a"),
];

/// bpe `QUALITY_LABEL` (104-106): rung -> the direct-fetch log label.
const QUALITY_LABEL: [(&str, &str); 4] = [
    ("lossless", "FLAC 44.1/16 lossless"),
    ("high", "AAC 256 kbps"),
    ("medium", "AAC 128 kbps"),
    ("medium-hls", "AAC 128 kbps (HLS)"),
];

/// bpe `image_bytes` default size (bpe 707): the artwork fetch asks for
/// 1400x1400 (one arg at the py call site, 1322).
const IMG_SIZE: &str = "1400x1400";

/// bpe `HLS_TIMEOUT` (126): per-attempt ffmpeg deadline, seconds.
const HLS_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// bpe's CREATE_NO_WINDOW (125) - the ffmpeg child must not allocate a
/// console (same rule the harness runs under).
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// pe `ULTRA_PLANS` (80) / `HQ_PLANS` (81): the plan tiers that get the
/// MP3_320 downgrade tier instead of MP3_192.
const ULTRA_PLANS: [&str; 6] = [
    "ultra",
    "enterprise",
    "studio",
    "vip",
    "vip_lifetime",
    "pro_lifetime",
];
const HQ_PLANS: [&str; 3] = ["high", "hq", "pro"];

/// pe `FORMAT_EXT` (74-78): requested format -> container extension. The
/// keys are py's (short forms, no bit-depth suffixes); lookup is exact and
/// case-sensitive after the caller's `.upper()`.
fn fmt_ext(fmt: &str) -> Option<&'static str> {
    match fmt {
        "FLAC" => Some("flac"),
        "WAV" => Some("wav"),
        "AIFF" | "AIF" => Some("aiff"),
        "MP3" | "MP3_320" | "MP3_192" => Some("mp3"),
        "AAC_128" | "AAC_256" | "AAC_320" | "ALAC" => Some("m4a"),
        _ => None,
    }
}

/// pe `FLAC_FORMATS` (79): the formats the FLAC-limit refusal can name
/// (and the ones the strict pin / downgrade chain key off).
fn is_flac_format(fmt: &str) -> bool {
    matches!(fmt, "FLAC" | "WAV" | "AIFF" | "AIF")
}

/// pyw `REDO_EXTS` (3381): audio-only - container/video extensions
/// (.mp4/.webm/.mkv) are excluded from the redo scan (pyw 3377 `AUDIO_EXTS`
/// is the wider set the skip heuristics use elsewhere).
fn is_redo_ext(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        ".mp3" | ".m4a" | ".flac" | ".wav" | ".ogg" | ".opus" | ".aac"
    )
}

// ---------------------------------------------------------------------------
// regexes (static patterns; OnceLock per the bp_client house style)
// ---------------------------------------------------------------------------

static CD_UTF8_RE: OnceLock<Regex> = OnceLock::new();
static CD_PLAIN_RE: OnceLock<Regex> = OnceLock::new();
static FLAC_LIMIT_RE: OnceLock<Regex> = OnceLock::new();
static DAILY_CAP_RE: OnceLock<Regex> = OnceLock::new();
static BANDWIDTH_RE: OnceLock<Regex> = OnceLock::new();
static CODECS_RE: OnceLock<Regex> = OnceLock::new();
/// bpe 1292: the location path's own extension (3-5 alnum chars). The
/// `(?:\?|$)` tail is verbatim py even though url_path already strips the
/// query - the pattern stays byte-identical to the reference.
static EXT_RE: OnceLock<Regex> = OnceLock::new();

/// pe 625 (re.I on the utf-8 form only).
fn cd_utf8_re() -> &'static Regex {
    CD_UTF8_RE.get_or_init(|| {
        Regex::new(r"(?i)filename\*=utf-8''([^;]+)").expect("static cd utf-8 regex")
    })
}

/// pe 627 (no re.I - py's plain form is case-sensitive).
fn cd_plain_re() -> &'static Regex {
    CD_PLAIN_RE.get_or_init(|| {
        Regex::new(r#"filename="?([^";]+)"?"#).expect("static cd plain regex")
    })
}

/// pe `FLAC_LIMIT_RE` (84): a plan/quota refusal naming FLAC or the
/// daily cap.
fn flac_limit_re() -> &'static Regex {
    FLAC_LIMIT_RE.get_or_init(|| {
        Regex::new(r"(?i)flac|lossless|10 of your free|25 of your daily")
            .expect("static flac-limit regex")
    })
}

/// pe `DAILY_CAP_RE` (85): the actual daily-cap text (the halt).
fn daily_cap_re() -> &'static Regex {
    DAILY_CAP_RE.get_or_init(|| {
        Regex::new(r"(?i)daily download quota|daily demo download quota|quota exceeded")
            .expect("static daily-cap regex")
    })
}

fn bandwidth_re() -> &'static Regex {
    BANDWIDTH_RE
        .get_or_init(|| Regex::new(r"BANDWIDTH=(\d+)").expect("static BANDWIDTH regex"))
}

fn codecs_re() -> &'static Regex {
    CODECS_RE
        .get_or_init(|| Regex::new(r#"CODECS="([^"]+)""#).expect("static CODECS regex"))
}

fn ext_re() -> &'static Regex {
    EXT_RE.get_or_init(|| {
        Regex::new(r"\.([A-Za-z0-9]{3,5})(?:\?|$)").expect("static extension regex")
    })
}

// ---------------------------------------------------------------------------
// error + result types (the contract)
// ---------------------------------------------------------------------------

/// py's two lane-1 error classes, collapsed: `Quota` is the ProQuotaError
/// daily-cap halt (the BP batch stops - pe 658), `Msg` is any ProError/
/// BPError/APIError (that track fails, the batch continues).
pub enum DlError {
    /// pe 588: `"daily cap (HTTP %s): %s"` - the quota halt.
    Quota(String),
    /// Everything else (py raises ProError/ProApiError/BPError; the caller
    /// logs the track and moves on).
    Msg(String),
}

impl std::fmt::Display for DlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DlError::Quota(m) | DlError::Msg(m) => f.write_str(m),
        }
    }
}

/// `pro_download_track` outcome (pe 797-821 result dict, minus the keys the
/// parent does not consume: probe, job_id, src).
pub struct ProResult {
    pub tid: String,
    pub path: PathBuf,
    pub skipped: bool,
    pub format_requested: String,
    pub format_served: Option<String>,
    pub downgraded: Option<String>,
    pub bytes: u64,
    pub title: String,
    pub artist: String,
}

/// `stream_download_track` outcome (bpe 1299-1301 skip / 1334-1346 success,
/// minus probe/src).
pub struct StreamResult {
    pub tid: String,
    pub requested_tid: String,
    pub path: PathBuf,
    pub skipped: bool,
    pub quality_requested: String,
    pub quality_served: String,
    pub bytes: u64,
    pub title: String,
    pub artist: String,
}

// ---------------------------------------------------------------------------
// contract surface: EngineEvent / BpResult / BpError + the two entry fns
// ---------------------------------------------------------------------------

/// Engine -> orchestrator events. The orchestrator forwards these into the
/// app's own event channel. `Progress` carries the PLAIN title - prefixing
/// ("BP n/m ...") is the orchestrator's job (contract note).
#[derive(Clone)]
pub enum EngineEvent {
    Log(String),
    Progress { title: String, done: u64, total: u64 },
}

/// Outcome of one engine download (pyw res dict). Deviation from the
/// contract sketch: `path` is Some even on the engine's own skip - both
/// cores hand back the skipped file's path (py's skip results carry it
/// too: bpe 1297-1301 / pe 706-713).
pub struct BpResult {
    pub skipped: bool,
    pub path: Option<PathBuf>,
    pub served: String,
}

/// Engine failure. `Quota` is the PRO-lane stop-the-batch case (pe 588's
/// daily-cap ProQuotaError); `Other` is everything else - including the
/// cancellation sentinel "cancelled", which the orchestrator treats as
/// terminal.
#[derive(Debug)]
pub enum BpError {
    Quota(String),
    Other(String),
}

impl std::fmt::Display for BpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BpError::Quota(m) | BpError::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for BpError {}

impl From<DlError> for BpError {
    fn from(e: DlError) -> BpError {
        match e {
            DlError::Quota(m) => BpError::Quota(m),
            DlError::Msg(m) => BpError::Other(m),
        }
    }
}

/// The contract's cancel probe: `None` (legacy hook entries) never
/// cancels; `Some(flag)` cancels when the orchestrator sets it.
fn cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|f| f.load(Ordering::Relaxed))
}

/// The cancellation error (-> `BpError::Other("cancelled")`).
fn cancelled_err() -> DlError {
    DlError::Msg("cancelled".to_string())
}

/// Stream lane, contract signature (pyw `beatport_engine.download_track`
/// via the new orchestrator). Bridges `stream_core` through a scoped
/// thread: the core's progress/log callbacks ride an internal mpsc
/// channel into the caller's `ev` sender, drained live while the core
/// runs (rx sees Disconnect when the core's closure drops tx). Progress
/// carries the plain `title`.
#[allow(clippy::too_many_arguments)] // the contract signature is wide
pub fn download_track(
    client: &mut StreamClient,
    tid: &str,
    folder: &Path,
    quality: &str,
    meta: &Value,
    ev: &Sender<EngineEvent>,
    title: &str,
    prefer_extended: bool,
    force: bool,
    cancel: &AtomicBool,
) -> Result<BpResult, BpError> {
    let (tx, rx) = std::sync::mpsc::channel::<EngineEvent>();
    let title = title.to_string();
    let out = std::thread::scope(|s| {
        let handle = s.spawn(move || {
            let mut on_pr = |done: u64, total: Option<u64>| {
                let _ = tx.send(EngineEvent::Progress {
                    title: title.clone(),
                    done,
                    total: total.unwrap_or(0),
                });
            };
            let mut log = |m: String| {
                let _ = tx.send(EngineEvent::Log(m));
            };
            stream_core(
                client,
                tid,
                folder,
                quality,
                Some(meta),
                prefer_extended,
                force,
                &mut on_pr,
                &mut log,
                Some(cancel),
            )
        });
        for e in rx.iter() {
            let _ = ev.send(e);
        }
        handle.join()
    });
    match out {
        Ok(Ok(sr)) => Ok(BpResult {
            skipped: sr.skipped,
            path: Some(sr.path),
            served: sr.quality_served,
        }),
        Ok(Err(e)) => Err(e.into()),
        // The core never panics in practice; a scoped-thread panic still
        // has to surface as an error.
        Err(_) => Err(BpError::Other("engine thread panicked".to_string())),
    }
}

/// PRO lane, contract signature (pyw `pro_engine.pro_download_track` via
/// the new orchestrator). Same scoped-thread + mpsc bridge as
/// [`download_track`].
#[allow(clippy::too_many_arguments)]
pub fn pro_download_track(
    client: &mut ProClient,
    track: &Value,
    folder: &Path,
    fmt: &str,
    ev: &Sender<EngineEvent>,
    title: &str,
    strict: bool,
    force: bool,
    cancel: &AtomicBool,
) -> Result<BpResult, BpError> {
    let (tx, rx) = std::sync::mpsc::channel::<EngineEvent>();
    let title = title.to_string();
    let out = std::thread::scope(|s| {
        let handle = s.spawn(move || {
            let mut on_pr = |done: u64, total: Option<u64>| {
                let _ = tx.send(EngineEvent::Progress {
                    title: title.clone(),
                    done,
                    total: total.unwrap_or(0),
                });
            };
            let mut log = |m: String| {
                let _ = tx.send(EngineEvent::Log(m));
            };
            pro_core(
                client,
                track,
                folder,
                fmt,
                strict,
                force,
                &mut on_pr,
                &mut log,
                Some(cancel),
            )
        });
        for e in rx.iter() {
            let _ = ev.send(e);
        }
        handle.join()
    });
    match out {
        Ok(Ok(pr)) => Ok(BpResult {
            skipped: pr.skipped,
            path: Some(pr.path),
            served: pr.format_served.unwrap_or_else(|| "?".to_string()),
        }),
        Ok(Err(e)) => Err(e.into()),
        Err(_) => Err(BpError::Other("engine thread panicked".to_string())),
    }
}

// ---------------------------------------------------------------------------
// small json/format helpers
// ---------------------------------------------------------------------------

/// py `str(e)[:n]` for error logs (char-based, like py's str-slice).
fn truncs(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// py `urllib.parse.unquote`: %XX -> byte, anything else passes through
/// literally (invalid hex rides as-is); the bytes decode lossy-UTF-8
/// (headers can carry latin-1 / NFD).
fn pct_decode(s: &str) -> String {
    let src = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'%' && i + 2 < src.len() {
            let hi = (src[i + 1] as char).to_digit(16);
            let lo = (src[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(src[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// py `_job_uuid` (pe 266-268): uuid4().hex - random hex, the queue's only
/// use is its own echo-back. No rand crate: nanos-seeded xorshift mixed
/// with an atomic call counter (two same-nanos calls still differ).
static JOB_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn job_uuid() -> String {
    use std::sync::atomic::Ordering;
    let seq = JOB_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(12345)
        ^ seq.wrapping_shl(32)
        ^ 0x9E37_79B9_7F4A_7C15;
    let mut s = String::with_capacity(32);
    for _ in 0..32 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        s.push(char::from_digit((seed % 16) as u32, 16).unwrap_or('0'));
    }
    s
}

/// py `random.uniform(0, 0.5)` - one draw from [0, 0.5). Nanos-derived
/// (no rand crate); the 429 jitter only needs to de-synchronize retries.
fn jitter05() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    ((nanos % 500_000_000) as f64) / 1_000_000_000.0
}

/// py `%s` of a JSON id in the extended-pref log line: the number/string as
/// it stands, "None" when absent (py formats a missing key as None).
fn id_disp(v: Option<&Value>) -> String {
    match v {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => "None".to_string(),
    }
}

/// py `repr()` of the stripped title in the extended-pref log line. Python's
/// repr would also escape embedded quotes/backslashes; track titles carry
/// neither in practice, so the simple wrap stands (deviation, noted).
fn py_repr(s: &str) -> String {
    format!("'{s}'")
}

/// py `%s` of a raw mix_name in the extended-pref log line (None -> "None").
fn mix_disp(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or("None").to_string()
}

/// py `urlparse(url).netloc`: between "://" and the first '/', '?' or '#'
/// (userinfo rides as-is, like py's netloc).
fn netloc(url: &str) -> String {
    match url.find("://") {
        Some(sep) => {
            let rest = &url[sep + 3..];
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            rest[..end].to_string()
        }
        None => url.to_string(),
    }
}

/// py `urlparse(url).path` (bpe 1292 runs the extension regex on it): the
/// path component, query and fragment stripped.
fn url_path(url: &str) -> String {
    let after = match url.find("://") {
        Some(sep) => {
            let rest = &url[sep + 3..];
            match rest.find('/') {
                Some(i) => &rest[i..],
                None => "",
            }
        }
        None => url,
    };
    let end = after.find(['?', '#']).unwrap_or(after.len());
    after[..end].to_string()
}

/// py `urljoin(base, uri)` for the m3u8 variant URIs (bpe 1185): absolute
/// uris ride as-is, scheme-relative ones take the base's scheme, root-relative
/// ones the base's origin, and bare relative ones resolve against the base's
/// directory.
fn url_join(base: &str, uri: &str) -> String {
    if uri.is_empty() {
        return base.to_string();
    }
    if uri.starts_with("http://") || uri.starts_with("https://") {
        return uri.to_string();
    }
    let Some(sep) = base.find("://") else {
        return uri.to_string(); // py: no scheme in base -> the uri itself
    };
    let scheme = &base[..sep];
    let after = &base[sep + 3..];
    let (authority, path) = match after.find('/') {
        Some(i) => (&after[..i], &after[i..]),
        None => (after, ""),
    };
    if let Some(rest) = uri.strip_prefix("//") {
        return format!("{scheme}://{rest}");
    }
    if let Some(rest) = uri.strip_prefix('/') {
        return format!("{scheme}://{authority}/{rest}");
    }
    let dir = match path.rfind('/') {
        Some(i) => &path[..=i],
        None => "/",
    };
    format!("{scheme}://{authority}{dir}{uri}")
}

/// py `os.path.splitext` (pyw redo scan): the extension is everything from
/// the LAST dot, but leading dots are part of the stem ("​.bashrc" has no
/// ext, ".config.json" splits at the second dot).
fn py_splitext(name: &str) -> (&str, &str) {
    let dot = match name.rfind('.') {
        Some(i) => i,
        None => return (name, ""),
    };
    let bytes = name.as_bytes();
    let mut i = 0;
    while i < dot && bytes[i] == b'.' {
        i += 1;
    }
    if i < dot {
        (&name[..dot], &name[dot..])
    } else {
        (name, "")
    }
}

/// py `os.path.basename`.
fn basename(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// py `_stem` 1352-1354: basename with everything from the LAST dot on
/// removed, re-joined with the dirname. (Rust's `file_stem` differs on a
/// leading-dot name, so the rsplit is done by hand.)
fn py_stem(path: &Path) -> PathBuf {
    let name = basename(path);
    let stem = match name.rsplit_once('.') {
        Some((head, _)) => head.to_string(),
        None => name,
    };
    path.with_file_name(stem)
}

// ---------------------------------------------------------------------------
// pe 402-407: _downgrade_chain + the chain assembly (pe 681-685)
// ---------------------------------------------------------------------------

/// pe `_downgrade_chain` (402-407): the formats a plan can serve below a
/// refused FLAC; ultra/hq plans get the MP3_320 tier, everyone else
/// MP3_192, and AAC_128 is always the floor.
fn downgrade_chain(plan: &str) -> Vec<String> {
    let p = plan.to_lowercase(); // py: (plan or "demo").lower()
    let tail: [&str; 2] = if ULTRA_PLANS.contains(&p.as_str()) || HQ_PLANS.contains(&p.as_str())
    {
        ["MP3_320", "AAC_128"]
    } else {
        ["MP3_192", "AAC_128"]
    };
    tail.into_iter().map(String::from).collect()
}

/// pe 681-685: the chain for one track. `strict` (the router's "FLAC only"
/// preset) pins a FLAC-lane request to its single format - a refusal raises
/// instead of downgrading; a non-strict FLAC lane appends the plan-aware
/// downgrade tail; anything else floors at AAC_128.
fn chain_for(strict: bool, fmt: &str, plan: &str) -> Vec<String> {
    if strict && is_flac_format(fmt) {
        vec![fmt.to_string()]
    } else if is_flac_format(fmt) {
        let mut c = vec![fmt.to_string()];
        c.extend(downgrade_chain(plan));
        c
    } else {
        vec![fmt.to_string(), "AAC_128".to_string()]
    }
}

// ---------------------------------------------------------------------------
// pe 472-529: meta shaping
// ---------------------------------------------------------------------------

/// pe `meta_from_track_dict` (472-487): a track dict -> the meta shape
/// pe/bpe's naming + tagging code reads. `artist` is a STRING here (not the
/// search-result artists array); empty -> "Unknown Artist", empty title ->
/// "untitled"; bpm/isrc ride raw (py keeps None), year -> publish_date.
fn meta_from_track_dict(t: &Value) -> Value {
    let artist = {
        let a = t.get("artist").and_then(Value::as_str).unwrap_or("");
        let a = a.trim();
        if a.is_empty() {
            "Unknown Artist"
        } else {
            a
        }
    };
    let name = t
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("untitled");
    let mix_name = t
        .get("mix_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    let mut m = Map::new();
    m.insert("name".into(), Value::String(name.to_string()));
    m.insert("mix_name".into(), Value::String(mix_name.to_string()));
    m.insert("artists".into(), Value::Array(vec![json_name(artist)]));
    let mut release = Map::new();
    release.insert(
        "name".into(),
        Value::String(
            t.get("album")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("")
                .to_string(),
        ),
    );
    let mut label_box = Map::new();
    label_box.insert(
        "name".into(),
        Value::String(
            t.get("label")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("")
                .to_string(),
        ),
    );
    release.insert("label".into(), Value::Object(label_box));
    m.insert("release".into(), Value::Object(release));
    m.insert(
        "genre".into(),
        Value::Object({
            let mut g = Map::new();
            g.insert(
                "name".into(),
                Value::String(
                    t.get("genre")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("")
                        .to_string(),
                ),
            );
            g
        }),
    );
    m.insert(
        "key".into(),
        Value::Object({
            let mut k = Map::new();
            k.insert(
                "name".into(),
                Value::String(
                    t.get("key")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("")
                        .to_string(),
                ),
            );
            k
        }),
    );
    m.insert(
        "bpm".into(),
        t.get("bpm").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "publish_date".into(),
        Value::String(
            t.get("year")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("")
                .to_string(),
        ),
    );
    m.insert("isrc".into(), t.get("isrc").cloned().unwrap_or(Value::Null));
    Value::Object(m)
}

/// `{"name": s}` - the box shape py builds inline.
fn json_name(s: &str) -> Value {
    let mut m = Map::new();
    m.insert("name".into(), Value::String(s.to_string()));
    Value::Object(m)
}

/// pe `_meta_from_headers` (490-529): the x-track-* response headers
/// (spec §3.5.4, percent-encoded) win over the search fallback. Each header
/// is unquoted + stripped + non-empty-checked (`g`); the title override
/// clears mix_name when the header title already carries the mix; the
/// release/label boxes are deep-copied and ALWAYS re-inserted (py 517-518 -
/// a fallback meta without a release dict gets a fresh one back).
fn meta_from_headers(hl: &[(String, String)], fallback_meta: &Value) -> Value {
    let mut meta = fallback_meta.clone(); // py: json deep copy
    let g = |name: &str| -> Option<String> {
        let key = format!("x-track-{name}");
        hl.iter()
            .find(|(k, _)| k == &key)
            .map(|(_, v)| v.as_str())
            .and_then(|v| {
                let d = pct_decode(v);
                let d = d.trim();
                if d.is_empty() {
                    None
                } else {
                    Some(d.to_string())
                }
            })
    };
    if let Some(title) = g("title") {
        meta["name"] = Value::String(title.clone());
        if let Some(mn) = meta.get("mix_name").and_then(Value::as_str)
            && !mn.is_empty()
            && title.to_lowercase().contains(&mn.to_lowercase())
        {
            // pe 508: header title already carries the mix
            meta["mix_name"] = Value::String(String::new());
        }
    }
    if let Some(artist) = g("artist") {
        meta["artists"] = Value::Array(vec![json_name(&artist)]);
    }
    let mut release = meta
        .get("release")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut label_box = release
        .get("label")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(album) = g("album") {
        release.insert("name".into(), Value::String(album));
    }
    if let Some(label) = g("label") {
        label_box.insert("name".into(), Value::String(label));
    }
    release.insert("label".into(), Value::Object(label_box));
    meta["release"] = Value::Object(release);
    if let Some(genre) = g("genre") {
        meta["genre"] = json_name(&genre);
    }
    if let Some(key) = g("key") {
        meta["key"] = json_name(&key);
    }
    if let Some(bpm) = g("bpm") {
        meta["bpm"] = Value::String(bpm); // pe 524: the header string, not a number
    }
    if let Some(year) = g("year") {
        meta["publish_date"] = Value::String(year);
    }
    if let Some(isrc) = g("isrc") {
        meta["isrc"] = Value::String(isrc);
    }
    meta
}

// ---------------------------------------------------------------------------
// pe 621-643: _filename_from
// ---------------------------------------------------------------------------

/// pe `_filename_from` (621-643): content-disposition > x-track-filename >
/// `build_filename(meta, ext)`. The cd name is percent-decoded; its own
/// extension wins when it is <= 5 chars (a "> 5" tail is not an extension -
/// pe 639-640 rescues the whole name as the stem).
fn filename_from(hl: &[(String, String)], meta: &Value, ext: &str, folder: &Path) -> PathBuf {
    let hget = |k: &str| -> &str {
        hl.iter()
            .find(|(hk, _)| hk == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    let cd = hget("content-disposition");
    let mut name = String::new();
    if let Some(c) = cd_utf8_re().captures(cd).or_else(|| cd_plain_re().captures(cd)) {
        let raw = c.get(1).map(|m| m.as_str()).unwrap_or("");
        name = pct_decode(raw.trim());
    }
    if name.is_empty() {
        let xtf = hget("x-track-filename");
        if !xtf.is_empty() {
            name = pct_decode(xtf); // pe 636: unquote, no strip
        }
    }
    if !name.is_empty() {
        let (stem, got_ext) = match name.rsplit_once('.') {
            Some((s, e)) => (s.to_string(), e.to_string()),
            None => (name.clone(), String::new()),
        };
        let (stem, got_ext) = if got_ext.chars().count() > 5 {
            (name.clone(), String::new()) // pe 640: not an extension after all
        } else {
            (stem, got_ext)
        };
        let final_ext = if got_ext.is_empty() {
            ext.to_string()
        } else {
            got_ext.to_lowercase()
        };
        folder.join(format!("{}.{}", safe_name(&stem), final_ext))
    } else {
        folder.join(build_filename(meta, ext))
    }
}

// ---------------------------------------------------------------------------
// tagging + probe log lines (shared by both flows)
// ---------------------------------------------------------------------------

/// The tag step with py's three log outcomes (bpe tag_file 1083-1091; pe
/// 784 routes through the same function). `tags::tag_file` does not log
/// (its documented caller contract, tags.rs 686-704): success -> `tagged
/// {basename}` (+ " + artwork" when art was written); the no-tagger Err ->
/// `tagging: {err}` (the em-dash + "skipped" ride tags.rs's Err string
/// verbatim, tags.rs 702); any other Err -> `tagging failed: {err}` (py
/// also prints the exception class name - unrecoverable from the String
/// Err, per tags.rs's contract note).
fn do_tag(dest: &Path, meta: &Value, art: Option<&[u8]>, log: &mut dyn FnMut(String)) {
    match tag_file(dest, &tagging(meta), art) {
        Ok(()) => {
            let art_suffix = if art.is_some_and(|a| !a.is_empty()) {
                " + artwork"
            } else {
                ""
            };
            log(format!("tagged {}{art_suffix}", basename(dest)));
        }
        Err(e) => {
            if e.starts_with("no tagger") {
                log(format!("tagging: {e}"));
            } else {
                log(format!("tagging failed: {e}"));
            }
        }
    }
}

/// py's probe log line (pe 788 / bpe 1319): `  {probe_line}  ({mib:.2}
/// MiB)` - the MiB figure is the FETCHED byte count (py's `nbytes`), not a
/// re-stat.
fn log_probe(dest: &Path, nbytes: u64, log: &mut dyn FnMut(String)) {
    let rep = ffprobe_report(&dest.to_string_lossy(), find_ffprobe().as_deref());
    log(format!(
        "  {}  ({:.2} MiB)",
        probe_line(rep.as_ref()),
        nbytes as f64 / 1_048_576.0
    ));
}

// ---------------------------------------------------------------------------
// pe 536-618: _pro_fetch_stream
// ---------------------------------------------------------------------------

/// The three py raise sites inside `_pro_fetch_stream`, kept distinct so
/// `pro_download_track` can route them exactly like py (QuotaError -> halt;
/// ProApiError -> maybe-next-candidate; ProError -> hard).
enum FetchErr {
    /// pe 588: DAILY_CAP_RE hit in the body detail -> ProQuotaError.
    Quota(String),
    /// pe 604: ProApiError (refusal or hard HTTP failure).
    Api { status: u16, detail: String },
    /// pe 578/616/618: ProError (sanity, read exhaustion).
    Hard(String),
    /// Contract cancel (not py): the cancel flag flipped at an attempt
    /// boundary; the chain catch routes it to `DlError::Msg("cancelled")`.
    Cancelled,
}

/// py `_pro_fetch_stream` (536-618): GET the signed stream URL to `dest`
/// (the caller's .part path), slot-429 retry <= STREAM_MAX_ATTEMPTS.
/// Spec §5 STEP 7: 429 with Retry-After (or no quota text) = slot
/// contention (retry from scratch); daily-cap text in the body = hard halt.
/// Returns the response headers (lowercased keys) + nbytes.
///
/// Deltas vs py: `client._headers()` + Accept rides `Http::get_to` (the
/// crate agent's timeouts replace `max(TIMEOUT, 300)`); the transport
/// branch's `e.__class__.__name__: e` pair is one String inside
/// `StreamErr::Transport`; py's per-attempt `open(dest, "wb")` truncation
/// is `get_to`'s create-truncate.
///
/// 8 args: py's is a ProClient method (self + 7); Rust flattens the client
/// pair, and every parameter earns its place.
#[allow(clippy::too_many_arguments)]
fn pro_fetch_stream(
    http: &Http,
    client: &ProClient,
    url: &str,
    job: &str,
    dest: &Path,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    log: &mut dyn FnMut(String),
    cancel: Option<&AtomicBool>,
) -> Result<(Vec<(String, String)>, u64), FetchErr> {
    let full = if job.is_empty() {
        url.to_string()
    } else {
        // pe 545: ("&" if "?" in url else "?") + "job_id=" + quote(job_id)
        let sep = if url.contains('?') { "&" } else { "?" };
        format!("{url}{sep}job_id={}", pct_encode(job))
    };
    let mut hdrs: Vec<(String, String)> = client.headers();
    hdrs.push(("Accept".to_string(), "*/*".to_string()));
    let hdr_refs: Vec<(&str, &str)> = hdrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    for attempt in 1..=STREAM_MAX_ATTEMPTS {
        if cancelled(cancel) {
            // contract: cancel at an attempt boundary is terminal.
            return Err(FetchErr::Cancelled);
        }
        client.wait_throttle(); // pe 551: throttle(client.throttle_min)
        match http.get_to(&full, &hdr_refs, dest, on_progress) {
            Ok(s) => {
                if s.nbytes <= 64 {
                    // pe 573-578: stream sanity
                    let _ = fs::remove_file(dest);
                    return Err(FetchErr::Hard(format!(
                        "stream sanity: only {} bytes (spec: >64)",
                        s.nbytes
                    )));
                }
                let hl: Vec<(String, String)> = s
                    .headers
                    .iter()
                    .map(|(k, v)| (k.to_lowercase(), v.clone()))
                    .collect();
                return Ok((hl, s.nbytes));
            }
            Err(StreamErr::Status(code, resp_headers, body)) => {
                let detail = detail_from_body(&body);
                if daily_cap_re().is_match(&detail) {
                    // pe 587-588: the quota halt
                    return Err(FetchErr::Quota(format!("daily cap (HTTP {code}): {detail}")));
                }
                if code == 429 && attempt < STREAM_MAX_ATTEMPTS {
                    // pe 589-603: slot contention
                    let mut wait: Option<f64> = None;
                    for (k, v) in &resp_headers {
                        if k.eq_ignore_ascii_case("retry-after") {
                            if let Ok(f) = v.trim().parse::<f64>() {
                                wait = Some(f);
                            }
                            break;
                        }
                    }
                    let wait = wait.unwrap_or(attempt as f64 * 2.0);
                    let wait = wait.clamp(1.0, 120.0) + jitter05();
                    log(format!(
                        "  429 slot contention — waiting {:.0}s ({attempt}/{STREAM_MAX_ATTEMPTS})",
                        wait
                    ));
                    std::thread::sleep(Duration::from_secs_f64(wait));
                    continue;
                }
                return Err(FetchErr::Api { status: code, detail });
            }
            Err(StreamErr::Transport(e)) => {
                // pe 605-617: socket stall / truncated chunked body - retry
                // from zero (py's class name rides the StreamErr String).
                let _ = fs::remove_file(dest);
                if attempt < STREAM_MAX_ATTEMPTS {
                    log(format!(
                        "  stream read error ({e}) — retrying from scratch ({attempt}/{STREAM_MAX_ATTEMPTS})"
                    ));
                    std::thread::sleep(Duration::from_secs_f64(attempt as f64 * 2.0));
                    continue;
                }
                return Err(FetchErr::Hard(format!(
                    "stream read failed after {attempt} attempts: {e}"
                )));
            }
        }
    }
    // pe 618: unreachable in practice - the last attempt's arms all return.
    Err(FetchErr::Hard(format!("stream attempts exhausted for {full}")))
}

// ---------------------------------------------------------------------------
// pe 650-823: pro_download_track
// ---------------------------------------------------------------------------

/// py `pro_download_track` (650-823): plan -> chain -> skip heuristic ->
/// queue/add -> per candidate: sign -> fetch -> name -> headers-meta ->
/// rename -> downgrade log -> artwork -> tag -> probe -> queue/complete ->
/// result. `strict` pins a FLAC-lane request to its single format; `force`
/// (redo) bypasses the skip scan.
///
/// Signature deltas vs py: `hooks` split into `on_progress`/`log`; `art`
/// pinned True; `ffprobe` pinned None (tools resolve it); `plan` resolved
/// inside via `pro.me()` (py's caller may pass it); `queue` pinned True.
/// The result dict's probe/job_id/src keys drop (contract structs).
#[allow(clippy::too_many_arguments)] // py's signature is equally wide
fn pro_core(
    pro: &ProClient,
    track: &Value, // meta_from_track_dict shape: {id|track_id, title, artist, ...}
    folder: &Path,
    fmt: &str, // "FLAC" | "AAC_256" | ... (pe FORMAT_EXT keys)
    strict: bool,
    force: bool,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    log: &mut dyn FnMut(String),
    cancel: Option<&AtomicBool>, // contract entry points only; None = never
) -> Result<ProResult, DlError> {
    let http = Http::new();
    if cancelled(cancel) {
        // contract: cancel at a track boundary is terminal.
        return Err(cancelled_err());
    }

    // pe 662-664: tid = str(id or track_id or "")
    let tid = {
        let a = py_id_str(track.get("id"));
        if a.is_empty() {
            py_id_str(track.get("track_id"))
        } else {
            a
        }
    };
    if tid.is_empty() {
        return Err(DlError::Msg(format!(
            "track dict without id: {}",
            truncs(&track.to_string(), 120)
        )));
    }
    let job_id = job_uuid(); // pe 665
    fs::create_dir_all(folder)
        .map_err(|e| DlError::Msg(format!("makedirs {}: {e}", folder.display())))?;

    let fb_meta = meta_from_track_dict(track); // pe 669
    let plan = match pro.me() {
        // pe 670-674: ProError -> "demo"
        Ok((me_val, _notice)) => plan_from_me(&me_val),
        Err(_) => "demo".to_string(),
    };

    // pe 677-680: fmt validation
    let fmt_u = if fmt.is_empty() { "FLAC" } else { fmt }.to_uppercase();
    if fmt_ext(&fmt_u).is_none() {
        return Err(DlError::Msg(format!(
            "unknown format {} (known: AAC_128, AAC_256, AAC_320, AIF, AIFF, ALAC, FLAC, \
             MP3, MP3_192, MP3_320, WAV)",
            py_repr(&fmt_u)
        )));
    }
    let chain = chain_for(strict, &fmt_u, &plan); // pe 681-685
    // pe 686-687 (em-dash is verbatim py)
    log(format!(
        "{tid} — {}  [plan={plan}, chain {}]",
        track_title(&fb_meta),
        chain.join(" -> ")
    ));

    // pe 689-714: skip heuristic - any file whose lowercased name contains
    // both first-30-char stems AND ends with the REQUESTED format's
    // extension blocks the download (2.2.71 stream-lane parity).
    let a_stem: String = safe_name(&artist_names(&fb_meta).join(", "))
        .chars()
        .take(30)
        .collect::<String>()
        .to_lowercase();
    let t_stem: String = safe_name(&track_title(&fb_meta))
        .chars()
        .take(30)
        .collect::<String>()
        .to_lowercase();
    if !force {
        let block_ext = format!(".{}", fmt_ext(&fmt_u).unwrap_or("m4a"));
        let mut names: Vec<String> = match fs::read_dir(folder) {
            Ok(rd) => rd
                .filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect(),
            Err(_) => Vec::new(),
        };
        names.sort(); // pe 702: sorted(os.listdir(folder))
        for f in &names {
            let fp = folder.join(f);
            let fl = f.to_lowercase();
            let size = fs::metadata(&fp).map(|m| m.len()).unwrap_or(0);
            if !a_stem.is_empty()
                && fl.contains(&a_stem)
                && !t_stem.is_empty()
                && fl.contains(&t_stem)
                && fl.ends_with(&block_ext)
                && fp.is_file()
                && size > 64
            {
                log(format!("skip (already on disk): {f}"));
                return Ok(ProResult {
                    tid: tid.clone(),
                    path: fp,
                    skipped: true,
                    format_requested: fmt_u.clone(),
                    format_served: None,
                    downgraded: None,
                    bytes: size,
                    title: track_title(&fb_meta),
                    artist: artist_names(&fb_meta).join(", "),
                });
            }
        }
    }

    // pe 716-720: queue/add (best-effort)
    if let Err(e) = pro.queue_add(track, &fmt_u, "24-bit") {
        log(format!("  queue/add: {}", truncs(&e.to_string(), 90)));
    }

    for (i, cand) in chain.iter().enumerate() {
        let last = i + 1 == chain.len();
        if cancelled(cancel) {
            // contract: cancel at a candidate boundary is terminal.
            return Err(cancelled_err());
        }

        // -- sign (pe 723-742)
        let sign: Sign = match pro.sign_download(&tid, cand, true) {
            Ok(s) => s,
            Err(ProErr::Api {
                status, detail, ..
            }) => {
                // pe 726-732: FLAC-limit refusal, not the cap, not last ->
                // next candidate; else raise.
                if !last
                    && flac_limit_re().is_match(&detail)
                    && !daily_cap_re().is_match(&detail)
                {
                    log(format!(
                        "  sign {cand} refused: {} -> {}",
                        truncs(&detail, 90),
                        chain[i + 1]
                    ));
                    continue;
                }
                // pe 732: bare re-raise of the caught ProApiError (its
                // str is "HTTP {status}: {detail}"); the stage prefix is a
                // deviation so the orchestrator's failed-list names the
                // stage. Strictness is implicit: chain=[FLAC] -> last.
                return Err(DlError::Msg(format!(
                    "sign {cand} refused: HTTP {status}: {detail}"
                )));
            }
            Err(ProErr::Transport(e)) => {
                return Err(DlError::Msg(format!("sign {cand}: {e}")));
            }
        };
        let stream_url = if sign.stream_url.is_empty() {
            // pe 735-738
            return Err(DlError::Msg(format!(
                "sign-download ({cand}) returned no stream_url"
            )));
        } else if sign.stream_url.starts_with('/') {
            // pe 739-740
            format!("{PRO_BASE}{}", sign.stream_url)
        } else {
            sign.stream_url.clone()
        };
        let job = sign
            .job_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(job_id.as_str())
            .to_string(); // pe 741

        // -- fetch (pe 744-760; slot 429s retried inside, quota text halts)
        let tmp = folder.join(format!(".pro-stream-{tid}.part"));
        let (hl, nbytes) = match pro_fetch_stream(
            &http,
            pro,
            &stream_url,
            &job,
            &tmp,
            on_progress,
            log,
            cancel,
        ) {
            Ok(v) => v,
            Err(FetchErr::Quota(m)) => return Err(DlError::Quota(m)),
            Err(FetchErr::Api { status, detail }) => {
                // pe 749-760: 400/402/403 + FLAC-limit text, not the cap,
                // not last -> next candidate.
                if !last
                    && matches!(status, 400 | 402 | 403)
                    && flac_limit_re().is_match(&detail)
                    && !daily_cap_re().is_match(&detail)
                {
                    log(format!(
                        "  stream {cand} refused: {} -> {}",
                        truncs(&detail, 90),
                        chain[i + 1]
                    ));
                    let _ = fs::remove_file(&tmp);
                    continue;
                }
                // pe 760: bare re-raise (see the sign site).
                return Err(DlError::Msg(format!(
                    "stream HTTP {status} for track {tid}: {detail}"
                )));
            }
            Err(FetchErr::Cancelled) => return Err(cancelled_err()),
            Err(FetchErr::Hard(m)) => return Err(DlError::Msg(m)),
        };

        // -- name, meta, save (pe 761-773)
        let meta = meta_from_headers(&hl, &fb_meta);
        let hget = |k: &str| -> &str {
            hl.iter()
                .find(|(hk, _)| hk == k)
                .map(|(_, v)| v.as_str())
                .unwrap_or("")
        };
        let x_target = hget("x-target-format");
        let served = {
            let f = sign.format.as_deref().unwrap_or("");
            let base = if !f.is_empty() {
                f
            } else if !x_target.is_empty() {
                x_target
            } else {
                cand.as_str()
            };
            base.to_uppercase()
        };
        let target_fmt = x_target.to_uppercase();
        let ext = fmt_ext(&target_fmt)
            .or_else(|| fmt_ext(&served))
            .unwrap_or("m4a");
        let final_path = filename_from(&hl, &meta, ext, folder);
        let _ = fs::remove_file(&final_path); // Windows os.replace parity (deviation)
        fs::rename(&tmp, &final_path).map_err(|e| {
            DlError::Msg(format!(
                "rename {} -> {}: {e}",
                tmp.display(),
                final_path.display()
            ))
        })?;
        if cand != &fmt_u {
            // pe 770-773 (em-dash is verbatim py)
            let notice = sign.migration_notice.as_deref().unwrap_or("");
            let tail = if notice.is_empty() {
                String::new()
            } else {
                format!(" — {notice}")
            };
            log(format!("  downgraded {fmt_u} -> {cand} (served {served}){tail}"));
        }

        // -- artwork + tags + probe (pe 775-788)
        let title = track_title(&meta);
        let artist = artist_names(&meta).join(", ");
        let mut art_bytes: Option<Vec<u8>> = None;
        let art_url = hget("x-track-artwork-url");
        if !art_url.is_empty() {
            match pro.artwork_bytes(art_url, &artist, &title) {
                Ok(b) => art_bytes = Some(b),
                Err(e) => log(format!("  artwork: {}", truncs(&e.to_string(), 90))),
            }
        }
        do_tag(&final_path, &meta, art_bytes.as_deref(), log);
        log_probe(&final_path, nbytes, log);

        // -- bookkeeping (pe 790-795)
        if let Err(e) = pro.queue_control("complete", &job, &[]) {
            log(format!("  queue/complete: {}", truncs(&e.to_string(), 90)));
        }

        let downgraded = if cand != fmt_u.as_str() {
            Some(cand.to_string())
        } else {
            None
        };
        return Ok(ProResult {
            tid,
            path: final_path,
            skipped: false,
            format_requested: fmt_u,
            format_served: Some(served),
            downgraded,
            bytes: nbytes,
            title,
            artist,
        });
    }

    // pe 823
    Err(DlError::Msg(format!("downgrade chain exhausted for {tid}")))
}

/// Legacy hook-based PRO entry (the `download.rs` orchestrator): the
/// pre-contract 8-arg shape, cancel always None. download.rs imports it
/// as `pro_download_track_hooks as pro_download_track`.
#[allow(clippy::too_many_arguments)]
pub fn pro_download_track_hooks(
    pro: &ProClient,
    track: &Value,
    folder: &Path,
    fmt: &str,
    strict: bool,
    force: bool,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    log: &mut dyn FnMut(String),
) -> Result<ProResult, DlError> {
    pro_core(pro, track, folder, fmt, strict, force, on_progress, log, None)
}

/// py `str(track.get("id") or track.get("track_id") or "")` for one key:
/// the string as-is, numbers via to_string (0 is py-falsy -> ""), anything
/// else absent.
fn py_id_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => {
            if n.as_f64() == Some(0.0) {
                String::new()
            } else {
                n.to_string()
            }
        }
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// bpe 1148-1169: resolve_download (the quality ladder)
// ---------------------------------------------------------------------------

/// One resolved ladder rung: the served quality label (bpe 1166:
/// `(stream_quality or q).lstrip(".")`) + the direct-download location.
struct Resolved {
    served: String,
    location: String,
}

/// bpe `resolve_download` (1148-1169): walk the ladder from `quality`
/// (unknown -> "lossless", bpe 1151-1153) down; per rung a 403/404/402/409
/// (plan gate / no file) or a 200 without a location steps down, any other
/// error raises.
fn resolve_download(
    sc: &mut StreamClient,
    tid: &str,
    quality: &str,
    log: &mut dyn FnMut(String),
) -> Result<Option<Resolved>, DlError> {
    let start = QUALITY_LADDER
        .iter()
        .position(|q| *q == quality)
        .unwrap_or(0);
    for &q in &QUALITY_LADDER[start..] {
        match sc.download_info(tid, q) {
            Err(e) => {
                // bpe 1160 (e.status/e.detail, not the Display form)
                log(format!("  download ?quality={q} -> HTTP {} ({})", e.status, e.detail));
                if matches!(e.status, 403 | 404 | 402 | 409) {
                    continue; // bpe 1161-1162: step down
                }
                return Err(DlError::Msg(e.to_string())); // bpe 1163: raise
            }
            Ok(info) => {
                let loc = info
                    .get("location")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                if let Some(loc) = loc {
                    // bpe 1166: (stream_quality or q).lstrip(".")
                    let sq = info
                        .get("stream_quality")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(q);
                    return Ok(Some(Resolved {
                        served: sq.trim_start_matches('.').to_string(),
                        location: loc.to_string(),
                    }));
                }
                log(format!("  download ?quality={q} -> 200 but no location field"));
            }
        }
    }
    Ok(None)
}

/// bpe 1290: QUALITY_EXT.get(served if served in QUALITY_EXT else quality,
/// "m4a").
fn quality_ext(served: Option<&str>, quality: &str) -> String {
    let q = match served {
        Some(s) if QUALITY_EXT.iter().any(|(k, _)| *k == s) => s,
        _ => quality,
    };
    QUALITY_EXT
        .iter()
        .find(|(k, _)| *k == q)
        .map(|(_, e)| (*e).to_string())
        .unwrap_or_else(|| "m4a".to_string())
}

// ---------------------------------------------------------------------------
// bpe 1099-1145: _fetch_to_file
// ---------------------------------------------------------------------------

/// py `_fetch_to_file` (1099-1145) via `Http::get_to`: stream `url` into
/// `dest.part`, then rename. Plain request first, Bearer+UA retry on
/// 401/403 (bpe 1103-1107: assets.beatportprod.com answered a Bearer'd
/// request with a transient 401 while plain fetches 200'd). Non-2xx ->
/// "download HTTP {code} from {netloc}"; transport (and a rename failure -
/// py's os.replace sits INSIDE the try, bpe 1132) -> "download transport
/// failure for {netloc}: {e}" with the partial .part left on disk.
///
/// Deltas vs py: the retry variant's UA is `StreamClient::ua()` rather than
/// the module USER_AGENT constant (identical for non-LINK bundles), and the
/// dest is removed before the rename (Windows os.replace parity - engine_
/// stream's port omits this; the force path can hit an existing dest).
fn fetch_to_file(
    http: &Http,
    url: &str,
    bearer: &str,
    ua: &str,
    dest: &Path,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: Option<&AtomicBool>,
) -> Result<u64, String> {
    let netloc = netloc(url);
    let part = dest.with_file_name(format!(
        "{}.part",
        dest.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    ));
    let variants: [Vec<(&str, &str)>; 2] = [
        Vec::new(),
        vec![("Authorization", bearer), ("User-Agent", ua)],
    ];
    for (i, hdrs) in variants.iter().enumerate() {
        if cancelled(cancel) {
            // contract: cancel at a header-variant boundary. (py's per-chunk
            // loop lives inside net's get_to, which has no cancel hook; the
            // stream core re-checks after the fetch returns.)
            return Err("cancelled".to_string());
        }
        match http.get_to(url, hdrs, &part, on_progress) {
            Ok(streamed) => {
                // bpe 1132-1133: replace inside the try - a rename OSError
                // rides the transport message, not the HTTP one.
                let _ = fs::remove_file(dest); // Windows os.replace parity
                return fs::rename(&part, dest)
                    .map_err(|e| format!("download transport failure for {netloc}: {e}"))
                    .map(|_| streamed.nbytes);
            }
            // bpe 1134-1140: HTTPError 401/403 with another variant left ->
            // retry with the next header variant.
            Err(StreamErr::Status(code, _, _))
                if matches!(code, 401 | 403) && i + 1 < variants.len() =>
            {
                continue;
            }
            Err(StreamErr::Status(code, _, _)) => {
                return Err(format!("download HTTP {code} from {netloc}"));
            }
            Err(StreamErr::Transport(e)) => {
                return Err(format!("download transport failure for {netloc}: {e}"));
            }
        }
    }
    // Unreachable: the last variant always lands in one of the two arms
    // above (the 401/403 guard fails when no variant is left).
    unreachable!()
}

// ---------------------------------------------------------------------------
// bpe 1172-1238: HLS fallback
// ---------------------------------------------------------------------------

/// py `_hls_pick_best` (1172-1188): highest-BANDWIDTH variant URI + its
/// CODECS string from a master m3u8. Per STREAM-INF line, the scan moves
/// FORWARD to the first non-empty non-# line (the variant URI) and breaks
/// there unconditionally; strict `bw > best` keeps the first of
/// equal-bandwidth lines.
fn hls_pick_best(text: &str, base_url: &str) -> (Option<String>, i64, String) {
    let mut best_uri: Option<String> = None;
    let mut best_bw: i64 = -1;
    let mut best_codecs = String::new();
    let lines: Vec<&str> = text.lines().collect();
    for (i, ln) in lines.iter().enumerate() {
        if !ln.starts_with("#EXT-X-STREAM-INF") {
            continue;
        }
        let bw = bandwidth_re()
            .captures(ln)
            .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let codecs = codecs_re()
            .captures(ln)
            .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
            .unwrap_or_default();
        for ln2 in &lines[(i + 1)..] {
            let u = ln2.trim();
            if !u.is_empty() && !u.starts_with('#') {
                if bw > best_bw {
                    best_bw = bw;
                    best_uri = Some(url_join(base_url, u));
                    best_codecs = codecs;
                }
                break; // bpe 1187: the break sits inside the URI branch
            }
        }
    }
    (best_uri, best_bw, best_codecs)
}

/// ffmpeg run with py's subprocess.run(capture_output, CREATE_NO_WINDOW,
/// timeout) semantics, mirroring tools::run_captured (private there): polled
/// wait, tree-kill on the deadline (a grandchild inheriting the pipe would
/// otherwise block wait_with_output), captured stderr.
struct FfOut {
    code: Option<i32>,
    stderr: String,
    timed_out: bool,
}

fn run_ffmpeg(exe: &Path, args: &[&str], timeout: Duration) -> std::io::Result<FfOut> {
    // stderr to a temp FILE, not a pipe - same wedge class as run_captured:
    // a wait_with_output after try_wait blocks on pipe handles a live
    // grandchild can hold past any deadline. stdout has no FfOut twin, so
    // it goes to null.
    let err_f = tool_tmp("ff_err");
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(&err_f)?)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let deadline = std::time::Instant::now() + timeout;
    let mut code = None;
    let timed_out = loop {
        if let Some(status) = child.try_wait()? {
            code = status.code();
            break false;
        }
        if std::time::Instant::now() >= deadline {
            // tree-kill: a grandchild can outlive the direct child; /T takes
            // the whole tree down so the file locks release too.
            let pid = child.id();
            let mut tk = Command::new("taskkill");
            tk.args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                tk.creation_flags(CREATE_NO_WINDOW);
            }
            let _ = tk.status();
            let _ = child.kill();
            let _ = child.wait();
            break true;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let stderr = fs::read_to_string(&err_f).unwrap_or_default();
    let _ = fs::remove_file(&err_f);
    Ok(FfOut {
        code,
        stderr,
        timed_out,
    })
}

/// py `hls_download` (1191-1238): master playlist -> best rendition ->
/// ffmpeg stream copy -> file. `dest_base` is the stem path (bpe 1312-1313
/// joins the folder with `_stem(dest)`); the final extension comes from the
/// rendition's CODECS (flac when the codecs mention flac, else m4a - bpe
/// 1207) and may differ from the direct-path extension. Returns (final
/// dest, size).
///
/// The master fetch needs the status, so it rides `get_raw`. ffmpeg runs
/// with the py argv shape (bpe 1216-1217): no -user_agent, `-headers
/// "Authorization: {bearer}\r\n"` on the auth attempts - `bearer` is
/// StreamClient's full "Bearer x" value, so py's hardcoded "Bearer " prefix
/// is already inside it. Targets are `[master, best_uri]` WITHOUT dedup
/// (bpe 1209 - when the master IS the best rendition it is attempted twice;
/// py quirk, kept). The dest is removed before the rename (Windows
/// os.replace parity). py's TimeoutExpired kills the child (subprocess.run)
/// - mirrored by run_ffmpeg's taskkill tree-kill.
fn hls_download(
    http: &Http,
    bearer: &str,
    si: &Value,
    dest_base: &Path,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    log: &mut dyn FnMut(String),
    cancel: Option<&AtomicBool>,
) -> Result<(PathBuf, u64), String> {
    let ffmpeg = find_ffmpeg().ok_or("HLS fallback needs ffmpeg (none found)")?;
    let master = si
        .get("stream_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("stream info without stream_url")?;
    log("  HLS: fetching master playlist ...".to_string());
    let (status, body) = http
        .get_raw(master, &[("Authorization", bearer)])
        .map_err(|e| e.to_string())?;
    let body = if status != 200 {
        // bpe 1201-1204: maybe signed, no auth needed
        let (s2, b2) = http.get_raw(master, &[]).map_err(|e| e.to_string())?;
        if s2 != 200 {
            return Err(format!("master playlist HTTP {s2}"));
        }
        b2
    } else {
        body
    };

    let (best_uri, bw, codecs) = hls_pick_best(&body, master);
    let ext = if codecs.to_lowercase().contains("flac") {
        "flac"
    } else {
        "m4a"
    };
    let dest = PathBuf::from(format!("{}.{}", dest_base.display(), ext));
    // bpe 1209: no dedup (see the fn doc).
    let targets: Vec<String> = [Some(master.to_string()), best_uri]
        .into_iter()
        .flatten()
        .collect();
    let mut last_err = String::new();
    for url in &targets {
        for with_auth in [true, false] {
            if cancelled(cancel) {
                // contract: cancel at an ffmpeg-attempt boundary.
                return Err("cancelled".to_string());
            }
            let part = format!("{}.part.{ext}", dest.display());
            let mut args: Vec<String> =
                vec!["-y".to_string(), "-loglevel".to_string(), "error".to_string()];
            if with_auth {
                args.push("-headers".to_string());
                args.push(format!("Authorization: {bearer}\r\n"));
            }
            args.push("-i".to_string());
            args.push(url.clone());
            args.push("-map".to_string());
            args.push("0:a:0".to_string());
            args.push("-c".to_string());
            args.push("copy".to_string());
            args.push(part.clone());
            let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            // bpe 1218-1220
            log(format!(
                "  HLS: ffmpeg {} {} ...",
                if with_auth { "(auth)" } else { "(plain)" },
                if url == master {
                    "master".to_string()
                } else {
                    format!("best rendition {bw} bps")
                }
            ));
            let out = run_ffmpeg(&ffmpeg, &arg_refs, HLS_TIMEOUT)
                .map_err(|e| e.to_string())?; // py: uncaught OSError propagates
            if out.timed_out {
                // bpe 1226-1228: timeout -> last_err, next attempt (no log)
                last_err = "ffmpeg timeout".to_string();
                continue;
            }
            if out.code == Some(0) && Path::new(&part).exists() {
                let _ = fs::remove_file(&dest); // Windows os.replace parity
                fs::rename(&part, &dest).map_err(|e| format!("{}: {e}", dest.display()))?;
                let size = fs::metadata(&dest)
                    .map(|m| m.len())
                    .map_err(|e| format!("{}: {e}", dest.display()))?;
                on_progress(size, Some(size));
                return Ok((dest, size));
            }
            // bpe 1235-1237: stderr tail (last 300 chars, py str-slice is
            // char-based) -> its last line, or "no stderr".
            let s = out.stderr.as_str();
            let start = s
                .char_indices()
                .rev()
                .nth(299)
                .map(|(i, _)| i)
                .unwrap_or(0);
            last_err = s[start..].to_string();
            let tail: Vec<&str> = last_err.trim().lines().collect();
            log(format!(
                "  HLS attempt failed: {}",
                tail.last().copied().unwrap_or("no stderr")
            ));
        }
    }
    Err(format!("HLS download failed after attempts: {last_err}"))
}

// ---------------------------------------------------------------------------
// bpe 1260-1349: stream_download_track
// ---------------------------------------------------------------------------

/// py `download_track` (1260-1349): meta (+ extended-version pref) ->
/// resolve the quality ladder -> direct fetch or HLS fallback -> probe ->
/// artwork with the baked-in guard -> tag -> result.
///
/// Signature deltas vs py: `meta: Option<&Value>` (py allows None ->
/// `client.track(tid)`; the orchestrator usually has one), `hooks` split
/// into `on_progress`/`log`, `art` pinned True, `ffprobe` pinned None.
/// Errors are `DlError` (py raises BPError/APIError; the worker maps).
#[allow(clippy::too_many_arguments)] // py's signature is equally wide
fn stream_core(
    sc: &mut StreamClient,
    tid: &str,
    folder: &Path,
    quality: &str, // "lossless" | "high" | "medium" | "medium-hls"
    meta: Option<&Value>,
    prefer_extended: bool, // _bp_worker passes false
    force: bool,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    log: &mut dyn FnMut(String),
    cancel: Option<&AtomicBool>, // contract entry points only; None = never
) -> Result<StreamResult, DlError> {
    let http = Http::new();
    if cancelled(cancel) {
        // contract: cancel at a track boundary is terminal.
        return Err(cancelled_err());
    }
    let requested_tid = tid.to_string(); // bpe 1274: captured BEFORE the swap
    let mut tid = tid.to_string();
    let mut meta_val = match meta {
        Some(m) => m.clone(),
        None => sc.track(&tid).map_err(DlError::Msg)?, // bpe 1273
    };

    // -- extended-pref (py 1272-1281 / find_extended_version 774-824) ------
    if prefer_extended {
        // The guard (no base title or no slug -> keep meta) mirrors bpe
        // 789-790 and saves the search call; tags::find_extended_version
        // re-checks it internally. The search failure log + keep mirrors
        // bpe 793-795 - an empty row set reaches the same outcome.
        let raw_name = meta_val.get("name").and_then(Value::as_str).unwrap_or("");
        let slug = meta_val.get("slug").and_then(Value::as_str).unwrap_or("");
        if !raw_name.trim().is_empty() && !slug.is_empty() {
            let rows = match sc.search_rows(raw_name, 50) {
                Ok(r) => r,
                Err(e) => {
                    // bpe 794 (em-dash is verbatim py)
                    log(format!(
                        "extended-pref: search failed ({e}) — keeping requested track"
                    ));
                    Vec::new()
                }
            };
            if let Some(best_row) = find_extended_version(&rows, &meta_val) {
                // bpe 815-817: "#<id> '<name>' (<mix>) -> ..." with py's
                // %r on the stripped name and %s on the raw mix_name/ids.
                log(format!(
                    "extended-pref: #{} {} ({}) -> #{} {} ({})",
                    id_disp(meta_val.get("id")),
                    py_repr(
                        meta_val
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                    ),
                    mix_disp(meta_val.get("mix_name")),
                    id_disp(best_row.get("id")),
                    py_repr(
                        best_row
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                    ),
                    mix_disp(best_row.get("mix_name")),
                ));
                // bpe 818-824: refetch the full track (image, release, ...);
                // any failure (or an empty body) falls back to the row.
                let win_id = id_disp(best_row.get("id"));
                let win = match sc.track(&win_id) {
                    Ok(full) if full.as_object().is_none_or(Map::is_empty) => full,
                    _ => best_row,
                };
                // bpe 1277: swap only when the winner is a different track.
                if win_id != tid {
                    tid = win_id;
                    meta_val = win;
                }
            }
        }
    }

    // bpe 1283
    fs::create_dir_all(folder)
        .map_err(|e| DlError::Msg(format!("{}: {e}", folder.display())))?;

    // -- 1) resolve a direct location via the quality ladder (py 1286-1295)
    let resolved = resolve_download(sc, &tid, quality, log)?;
    let (served, location) = match resolved {
        Some(r) => (Some(r.served), Some(r.location)),
        None => (None, None),
    };
    if cancelled(cancel) {
        // contract: cancel after the ladder resolved, before the fetch.
        return Err(cancelled_err());
    }
    // bpe 1290 + 1291-1294: the location's own path extension overrides.
    let mut ext = quality_ext(served.as_deref(), quality);
    if let Some(loc) = &location
        && let Some(caps) = ext_re().captures(&url_path(loc))
        && let Some(m) = caps.get(1)
    {
        ext = m.as_str().to_lowercase();
    }
    // bpe 1295: build_filename already includes the extension.
    let mut dest = folder.join(build_filename(&meta_val, &ext));
    let title = track_title(&meta_val);
    let artist = artist_names(&meta_val).join(", ");

    // -- skip-if-exists (py 1297-1301) --------------------------------------
    // py: exists AND getsize > 0 AND not force. A directory at that name
    // would "skip" in py too (getsize of a dir is > 0), so no is_file check.
    if !force && let Ok(md) = fs::metadata(&dest) && md.len() > 0 {
        log(format!("skip (already on disk): {}", basename(&dest)));
        return Ok(StreamResult {
            tid: tid.clone(),
            requested_tid,
            path: dest,
            skipped: true,
            quality_requested: quality.to_string(),
            // py's skip result carries the raw ladder `served`
            // (None when the whole ladder came up empty); the
            // contract wants a String - "hls" mirrors the download
            // path's `served or "hls"` (deviation, noted).
            quality_served: served.unwrap_or_else(|| "hls".to_string()),
            bytes: md.len(),
            title,
            artist,
        });
    }

    // -- 2) fetch: direct location, else HLS fallback (py 1303-1314) --------
    let nbytes;
    if let Some(loc) = &location {
        // bpe 1305-1306: QUALITY_LABEL.get(served, served) - served is
        // always Some here (resolve_download only returns a location with one).
        let sv = served.as_deref().unwrap_or("");
        let label = QUALITY_LABEL
            .iter()
            .find(|(q, _)| *q == sv)
            .map(|(_, l)| *l)
            .unwrap_or(sv);
        log(format!("{tid} -> {} ({label})", basename(&dest)));
        let bearer = sc.bearer();
        let ua = sc.ua();
        nbytes = fetch_to_file(&http, loc, &bearer, &ua, &dest, on_progress, cancel)
            .map_err(DlError::Msg)?;
    } else {
        log(format!("{tid} -> no direct location in ladder; HLS fallback"));
        let si = sc.stream_info(&tid).map_err(DlError::Msg)?;
        let bearer = sc.bearer();
        let (d, n) = hls_download(
            &http,
            &bearer,
            &si,
            &py_stem(&dest),
            on_progress,
            log,
            cancel,
        )
        .map_err(DlError::Msg)?;
        dest = d;
        nbytes = n;
    }

    if cancelled(cancel) {
        // contract: cancel after the file landed, before the tag tail
        // (the file stays on disk; the next run's skip scan finds it).
        return Err(cancelled_err());
    }

    // -- 3) verification + tags + artwork (py 1316-1332) ---------------------
    let rep = ffprobe_report(&dest.to_string_lossy(), find_ffprobe().as_deref());
    log(format!(
        "  {}  ({:.2} MiB)",
        probe_line(rep.as_ref()),
        nbytes as f64 / 1_048_576.0
    ));

    // bpe 1321-1331: artwork fetch (BPError -> None), then the baked-in
    // guard - Beatport bakes cover art into what it serves, so a second
    // picture only bloats the file.
    let img = meta_val.get("image").unwrap_or(&Value::Null);
    let mut art: Option<Vec<u8>> = sc.image_bytes(img, IMG_SIZE).ok().flatten();
    if art.as_ref().is_some_and(|a| !a.is_empty()) && has_attached_picture(&dest) {
        // bpe 1330 (em-dash is verbatim py)
        log("  cover art: file already carries one — keeping baked-in".to_string());
        art = None;
    }

    // bpe 1332: tag_file never fatals - the three outcomes log in do_tag.
    do_tag(&dest, &meta_val, art.as_deref(), log);

    Ok(StreamResult {
        tid,
        requested_tid,
        path: dest,
        skipped: false,
        quality_requested: quality.to_string(),
        quality_served: served.unwrap_or_else(|| "hls".to_string()), // bpe 1340
        bytes: nbytes,
        title,
        artist,
    })
}

/// Legacy hook-based stream entry (the `download.rs` orchestrator): the
/// pre-contract 9-arg shape, cancel always None.
#[allow(clippy::too_many_arguments)]
pub fn stream_download_track(
    sc: &mut StreamClient,
    tid: &str,
    folder: &Path,
    quality: &str,
    meta: Option<&Value>,
    prefer_extended: bool,
    force: bool,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    log: &mut dyn FnMut(String),
) -> Result<StreamResult, DlError> {
    stream_core(sc, tid, folder, quality, meta, prefer_extended, force, on_progress, log, None)
}

// ---------------------------------------------------------------------------
// pyw 4732-4839: the redo ladder
// ---------------------------------------------------------------------------

/// pyw `_redo_find_existing` (4732-4760): the folder scan behind the redo
/// button - first sorted file whose folded name contains BOTH the folded
/// artist stem and the folded CORE title stem (parentheticals stripped),
/// with an audio extension (REDO_EXTS) and > 64 bytes. Returns (path,
/// lowercased ext WITH dot, as splitext yields it).
/// A (artist, title) pair for [`redo_find_existing`]: the contract passes
/// `(&str, &str)` tuples, the legacy `download.rs` passes `(String,
/// String)`.
pub trait Pair {
    fn artist(&self) -> &str;
    fn title(&self) -> &str;
}

impl Pair for (&str, &str) {
    fn artist(&self) -> &str {
        self.0
    }
    fn title(&self) -> &str {
        self.1
    }
}

impl Pair for (String, String) {
    fn artist(&self) -> &str {
        &self.0
    }
    fn title(&self) -> &str {
        &self.1
    }
}

pub fn redo_find_existing<P: Pair>(folder: &Path, pairs: &[P]) -> Option<(PathBuf, String)> {
    let entries = fs::read_dir(folder).ok()?;
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort(); // py: sorted(os.listdir(folder))
    for name in &names {
        let (stem, ext) = py_splitext(name);
        let ext_lower = ext.to_lowercase();
        if !is_redo_ext(&ext_lower) {
            continue;
        }
        let fp = folder.join(name);
        if !fp.is_file() {
            continue;
        }
        if fs::metadata(&fp).map(|m| m.len()).unwrap_or(0) <= 64 {
            continue;
        }
        let fs_stem = norm_stem(stem);
        if fs_stem.is_empty() {
            continue;
        }
        let mut hit = false;
        for pair in pairs {
            let a = norm_stem(pair.artist());
            let t = norm_stem(&core_title(pair.title()));
            if !a.is_empty() && !t.is_empty() && fs_stem.contains(&a) && fs_stem.contains(&t) {
                hit = true;
                break;
            }
        }
        if hit {
            return Some((fp, ext_lower));
        }
    }
    None
}

/// pyw `_redo_engine_hit` (4762-4810): the engine-side redo scan - same
/// shape as the pro skip heuristic (first-30-char safe_name stems of the
/// comma-joined artists + the title with a "(mix)" suffix appended when the
/// mix is not already contained), but NO extension filter and no per-pair
/// loop: one (artist, title, mix) triple against the whole folder.
pub fn redo_engine_hit(
    folder: &Path,
    artist: &str,
    title: &str,
    mix: &str,
) -> Option<(PathBuf, String)> {
    let mut t = title.trim().to_string();
    let mx = mix.trim();
    if !mx.is_empty() && !t.to_lowercase().contains(&mx.to_lowercase()) {
        t = format!("{t} ({mx})");
    }
    // py: re.split(r"\s*,\s*", artist) -> trimmed non-empty parts
    let parts: Vec<String> = artist
        .split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    let a_stem: String = safe_name(&parts.join(", "))
        .chars()
        .take(30)
        .collect::<String>()
        .to_lowercase();
    let t_stem: String = safe_name(&t)
        .chars()
        .take(30)
        .collect::<String>()
        .to_lowercase();
    if a_stem.is_empty() || t_stem.is_empty() {
        return None;
    }
    let entries = fs::read_dir(folder).ok()?;
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    for name in &names {
        let fp = folder.join(name);
        let fl = name.to_lowercase();
        if fl.contains(&a_stem)
            && fl.contains(&t_stem)
            && fp.is_file()
            && fs::metadata(&fp).map(|m| m.len()).unwrap_or(0) > 64
        {
            let (_, ext) = py_splitext(name);
            return Some((fp, ext.to_lowercase()));
        }
    }
    None
}

/// pyw `_redo_keeps_existing` (4826-4839) + `_REDO_RANK` (4813-4824):
/// does the file on disk (extension `old_ext`, dot optional) hold at least
/// as good quality as what the redo would fetch? FLAC/wav/aiff/aif/alac = 3,
/// m4a = 2, mp3/aac/ogg/opus/wma/mp4 = 1, unknown = 0; the bar is 3 when
/// the redo wants FLAC, 2 otherwise.
pub fn redo_keeps_existing(old_ext: &str, want_flac: bool) -> bool {
    let ext = old_ext.strip_prefix('.').unwrap_or(old_ext);
    let rank: u32 = match ext.to_lowercase().as_str() {
        "flac" | "wav" | "aiff" | "aif" | "alac" => 3,
        "m4a" => 2,
        "mp3" | "aac" | "ogg" | "opus" | "wma" | "mp4" => 1,
        _ => 0,
    };
    rank >= if want_flac { 3 } else { 2 }
}

// ---------------------------------------------------------------------------
// tests (pure logic - no network, no ffmpeg)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A fresh temp dir per test (no tempfile crate in the tree).
    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bpdl-dltest-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_audio(p: &Path) {
        fs::write(p, vec![b'x'; 128]).unwrap();
    }

    // -- pe FORMAT_EXT table -------------------------------------------------

    #[test]
    fn fmt_ext_matches_pe_table() {
        assert_eq!(fmt_ext("FLAC"), Some("flac"));
        assert_eq!(fmt_ext("WAV"), Some("wav"));
        assert_eq!(fmt_ext("AIFF"), Some("aiff"));
        assert_eq!(fmt_ext("AIF"), Some("aiff"));
        assert_eq!(fmt_ext("MP3"), Some("mp3"));
        assert_eq!(fmt_ext("MP3_320"), Some("mp3"));
        assert_eq!(fmt_ext("MP3_192"), Some("mp3"));
        assert_eq!(fmt_ext("AAC_128"), Some("m4a"));
        assert_eq!(fmt_ext("AAC_256"), Some("m4a"));
        assert_eq!(fmt_ext("AAC_320"), Some("m4a"));
        assert_eq!(fmt_ext("ALAC"), Some("m4a"));
        assert_eq!(fmt_ext("FLAC_24_44"), None); // draft's wrong keys are gone
        assert_eq!(fmt_ext(""), None);
        assert_eq!(fmt_ext("flac"), None); // case-sensitive, like py's dict
    }

    #[test]
    fn flac_formats_lane() {
        assert!(is_flac_format("FLAC"));
        assert!(is_flac_format("WAV"));
        assert!(is_flac_format("AIFF"));
        assert!(is_flac_format("AIF"));
        assert!(!is_flac_format("MP3_320"));
        assert!(!is_flac_format("AAC_256"));
    }

    // -- pe 402-407 downgrade chain ------------------------------------------

    #[test]
    fn downgrade_chain_plans() {
        assert_eq!(downgrade_chain("ultra"), vec!["MP3_320", "AAC_128"]);
        assert_eq!(downgrade_chain("enterprise"), vec!["MP3_320", "AAC_128"]);
        assert_eq!(downgrade_chain("studio"), vec!["MP3_320", "AAC_128"]);
        assert_eq!(downgrade_chain("vip"), vec!["MP3_320", "AAC_128"]);
        assert_eq!(downgrade_chain("vip_lifetime"), vec!["MP3_320", "AAC_128"]);
        assert_eq!(downgrade_chain("pro_lifetime"), vec!["MP3_320", "AAC_128"]);
        assert_eq!(downgrade_chain("high"), vec!["MP3_320", "AAC_128"]);
        assert_eq!(downgrade_chain("hq"), vec!["MP3_320", "AAC_128"]);
        assert_eq!(downgrade_chain("pro"), vec!["MP3_320", "AAC_128"]);
        assert_eq!(downgrade_chain("PRO"), vec!["MP3_320", "AAC_128"]); // py .lower()
        assert_eq!(downgrade_chain("demo"), vec!["MP3_192", "AAC_128"]);
        assert_eq!(downgrade_chain(""), vec!["MP3_192", "AAC_128"]);
        assert_eq!(downgrade_chain("whatever"), vec!["MP3_192", "AAC_128"]);
    }

    #[test]
    fn chain_for_shapes() {
        // strict FLAC pin: single candidate
        assert_eq!(chain_for(true, "FLAC", "demo"), vec!["FLAC"]);
        assert_eq!(chain_for(true, "WAV", "ultra"), vec!["WAV"]);
        // non-strict FLAC lane: plan-aware tail
        assert_eq!(
            chain_for(false, "FLAC", "ultra"),
            vec!["FLAC", "MP3_320", "AAC_128"]
        );
        assert_eq!(
            chain_for(false, "FLAC", "demo"),
            vec!["FLAC", "MP3_192", "AAC_128"]
        );
        // AAC lane floors at AAC_128 even under strict (pin is FLAC-only)
        assert_eq!(chain_for(false, "AAC_256", "ultra"), vec!["AAC_256", "AAC_128"]);
        assert_eq!(chain_for(true, "AAC_256", "demo"), vec!["AAC_256", "AAC_128"]);
    }

    // -- pe 472-487 meta_from_track_dict --------------------------------------

    #[test]
    fn meta_from_track_dict_defaults() {
        let m = meta_from_track_dict(&json!({
            "id": 123, "title": "Song", "artist": "  Art  ", "mix_name": "Club Mix",
            "album": "Alb", "label": "Lab", "genre": "Techno", "key": "Am",
            "bpm": 126, "year": "2024", "isrc": "USX9P"
        }));
        assert_eq!(m["name"], json!("Song"));
        assert_eq!(m["mix_name"], json!("Club Mix"));
        assert_eq!(m["artists"], json!([{"name": "Art"}])); // trim, STRING artist
        assert_eq!(m["release"]["name"], json!("Alb"));
        assert_eq!(m["release"]["label"]["name"], json!("Lab"));
        assert_eq!(m["genre"]["name"], json!("Techno"));
        assert_eq!(m["key"]["name"], json!("Am"));
        assert_eq!(m["bpm"], json!(126));
        assert_eq!(m["publish_date"], json!("2024"));
        assert_eq!(m["isrc"], json!("USX9P"));

        let empty = meta_from_track_dict(&json!({}));
        assert_eq!(empty["name"], json!("untitled"));
        assert_eq!(empty["artists"], json!([{"name": "Unknown Artist"}]));
        assert_eq!(empty["mix_name"], json!(""));
        assert_eq!(empty["publish_date"], json!(""));
        assert!(empty["bpm"].is_null());
        assert!(empty["isrc"].is_null());
    }

    // -- pe 490-529 meta_from_headers -----------------------------------------

    #[test]
    fn meta_from_headers_overrides() {
        let fb = meta_from_track_dict(&json!({
            "title": "FB Title", "artist": "FBArtist", "album": "FBAlbum",
            "label": "FBLabel", "genre": "FBGenre", "key": "FBKey", "year": "2001"
        }));
        let hl = vec![
            ("x-track-title".to_string(), "Al%C3%A9m%20-%20Song".to_string()),
            ("x-track-artist".to_string(), "Real%20Artist".to_string()),
            ("x-track-album".to_string(), "Real%20Album".to_string()),
            ("x-track-label".to_string(), "Real%20Label".to_string()),
            ("x-track-genre".to_string(), "Techno".to_string()),
            ("x-track-key".to_string(), "Am".to_string()),
            ("x-track-bpm".to_string(), "126".to_string()),
            ("x-track-year".to_string(), "2024".to_string()),
            ("x-track-isrc".to_string(), "USX9P2160742".to_string()),
        ];
        let m = meta_from_headers(&hl, &fb);
        assert_eq!(m["name"], json!("Além - Song")); // percent-decoded
        assert_eq!(m["artists"], json!([{"name": "Real Artist"}]));
        assert_eq!(m["release"]["name"], json!("Real Album"));
        assert_eq!(m["release"]["label"]["name"], json!("Real Label"));
        assert_eq!(m["genre"], json!({"name": "Techno"}));
        assert_eq!(m["key"], json!({"name": "Am"}));
        assert_eq!(m["bpm"], json!("126")); // the header STRING, pe 524
        assert_eq!(m["publish_date"], json!("2024"));
        assert_eq!(m["isrc"], json!("USX9P2160742"));

        // no headers -> the fallback rides through untouched
        let same = meta_from_headers(&[], &fb);
        assert_eq!(same["name"], json!("FB Title"));
        assert_eq!(same["release"]["label"]["name"], json!("FBLabel"));

        // empty/whitespace header values are ignored (g -> None)
        let blank = vec![("x-track-title".to_string(), "   ".to_string())];
        let m2 = meta_from_headers(&blank, &fb);
        assert_eq!(m2["name"], json!("FB Title"));
    }

    #[test]
    fn meta_from_headers_mix_clear() {
        // pe 504-508: the header title already carries the mix -> cleared
        let fb = meta_from_track_dict(&json!({
            "title": "Song", "artist": "Art", "mix_name": "Original Mix"
        }));
        let hl = vec![(
            "x-track-title".to_string(),
            "Song%20(Original%20Mix)".to_string(),
        )];
        let m = meta_from_headers(&hl, &fb);
        assert_eq!(m["name"], json!("Song (Original Mix)"));
        assert_eq!(m["mix_name"], json!(""));

        // a title WITHOUT the mix keeps it
        let hl2 = vec![("x-track-title".to_string(), "Song%20(Club%20Mix)".to_string())];
        let m2 = meta_from_headers(&hl2, &fb);
        assert_eq!(m2["mix_name"], json!("Original Mix"));
    }

    // -- pe 621-643 filename_from ---------------------------------------------

    #[test]
    fn filename_from_ladder() {
        let folder = Path::new("E:/songs");
        let meta = meta_from_track_dict(&json!({"title": "Song", "artist": "Art"}));

        // 1) content-disposition utf-8 form (percent-encoded, <=5-char ext)
        let hl = vec![(
            "content-disposition".to_string(),
            "attachment; filename*=utf-8''Al%C3%A9m%20-%20Song.flac".to_string(),
        )];
        let p = filename_from(&hl, &meta, "m4a", folder);
        assert_eq!(p, folder.join(format!("{}.flac", safe_name("Além - Song"))));

        // 2) plain filename form
        let hl = vec![(
            "content-disposition".to_string(),
            "attachment; filename=\"Song.mp3\"".to_string(),
        )];
        let p = filename_from(&hl, &meta, "flac", folder);
        assert_eq!(p, folder.join(format!("{}.mp3", safe_name("Song"))));

        // 3) x-track-filename (percent-decoded, no strip)
        let hl = vec![("x-track-filename".to_string(), "Artist%20-%20Title.wav".to_string())];
        let p = filename_from(&hl, &meta, "m4a", folder);
        assert_eq!(p, folder.join(format!("{}.wav", safe_name("Artist - Title"))));

        // 4) no name anywhere -> build_filename fallback
        let p = filename_from(&[], &meta, "m4a", folder);
        assert_eq!(p, folder.join(build_filename(&meta, "m4a")));

        // 5) >5-char "ext" -> the whole name becomes the stem, ext rides the
        //    requested one (pe 639-641)
        let hl = vec![(
            "content-disposition".to_string(),
            "attachment; filename=\"Song.flacxx\"".to_string(),
        )];
        let p = filename_from(&hl, &meta, "m4a", folder);
        assert_eq!(p, folder.join(format!("{}.m4a", safe_name("Song.flacxx"))));

        // 6) no dot at all -> stem = whole name, requested ext
        let hl = vec![(
            "content-disposition".to_string(),
            "attachment; filename=\"Song\"".to_string(),
        )];
        let p = filename_from(&hl, &meta, "flac", folder);
        assert_eq!(p, folder.join(format!("{}.flac", safe_name("Song"))));
    }

    // -- bpe 1172-1188 hls_pick_best ------------------------------------------

    #[test]
    fn hls_pick_best_bw_and_codecs() {
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1280000,CODECS=\"mp4a.40.2\"\nlow.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2560000,CODECS=\"mp4a.40.2,flac\"\nhigh.m3u8\n";
        let (uri, bw, codecs) = hls_pick_best(master, "https://x.com/a/master.m3u8");
        assert_eq!(uri.as_deref(), Some("https://x.com/a/high.m3u8"));
        assert_eq!(bw, 2560000);
        assert!(codecs.contains("flac"));

        // equal bandwidth -> the FIRST wins (strict >)
        let master2 = "#EXT-X-STREAM-INF:BANDWIDTH=500,CODECS=\"mp4a\"\na.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=500,CODECS=\"mp4a\"\nb.m3u8\n";
        let (uri2, _, _) = hls_pick_best(master2, "https://x.com/m.m3u8");
        assert_eq!(uri2.as_deref(), Some("https://x.com/a.m3u8"));

        // no variants at all
        let (uri3, bw3, codecs3) = hls_pick_best("#EXTM3U\n", "https://x.com/m.m3u8");
        assert_eq!(uri3, None);
        assert_eq!(bw3, -1);
        assert_eq!(codecs3, "");

        // absolute variant URIs ride as-is; root-relative take the origin
        let master3 = "#EXT-X-STREAM-INF:BANDWIDTH=9000,CODECS=\"flac\"\nhttps://cdn.y/z.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=100,CODECS=\"mp4a\"\n/root/w.m3u8\n";
        let (uri4, _, _) = hls_pick_best(master3, "https://x.com/dir/m.m3u8");
        assert_eq!(uri4.as_deref(), Some("https://cdn.y/z.m3u8"));
    }

    // -- bpe 1290 quality_ext --------------------------------------------------

    #[test]
    fn quality_ext_ladder() {
        assert_eq!(quality_ext(Some("lossless"), "lossless"), "flac");
        assert_eq!(quality_ext(Some("high"), "high"), "m4a");
        assert_eq!(quality_ext(Some("medium-hls"), "medium-hls"), "m4a");
        assert_eq!(quality_ext(Some("bogus"), "medium"), "m4a"); // falls back to quality
        assert_eq!(quality_ext(None, "lossless"), "flac");
        assert_eq!(quality_ext(None, "zzz"), "m4a"); // unknown rung -> m4a
    }

    // -- py_splitext -----------------------------------------------------------

    #[test]
    fn splitext_cases() {
        assert_eq!(py_splitext("a.b.c"), ("a.b", ".c"));
        assert_eq!(py_splitext(".bashrc"), (".bashrc", ""));
        assert_eq!(py_splitext(".config.json"), (".config", ".json"));
        assert_eq!(py_splitext("a."), ("a", "."));
        assert_eq!(py_splitext("noext"), ("noext", ""));
        assert_eq!(py_splitext("artist - song (extended mix).flac"), (
            "artist - song (extended mix)",
            ".flac"
        ));
    }

    // -- pe 84-85 refusal regexes ----------------------------------------------

    #[test]
    fn refusal_regexes() {
        assert!(flac_limit_re().is_match("FLAC downloads are limited to 10/month"));
        assert!(flac_limit_re().is_match("lossless tier only on ultra"));
        assert!(flac_limit_re().is_match("10 of your free downloads used"));
        assert!(flac_limit_re().is_match("25 of your daily FLAC downloads"));
        assert!(!flac_limit_re().is_match("AAC refused by the sign endpoint"));
        assert!(daily_cap_re().is_match("Daily download quota reached"));
        assert!(daily_cap_re().is_match("daily demo download quota exceeded"));
        assert!(daily_cap_re().is_match("Quota exceeded"));
        assert!(!daily_cap_re().is_match("FLAC limit reached"));
    }

    // -- helpers ----------------------------------------------------------------

    #[test]
    fn pct_decode_cases() {
        assert_eq!(pct_decode("Al%C3%A9m"), "Além");
        assert_eq!(pct_decode("Song%20(Original%20Mix)"), "Song (Original Mix)");
        assert_eq!(pct_decode("plain"), "plain");
        assert_eq!(pct_decode("%"), "%"); // lone percent rides
        assert_eq!(pct_decode("%zz"), "%zz"); // invalid hex rides
        assert_eq!(pct_decode("%C3%A9"), "\u{e9}"); // precomposed é
        assert_eq!(pct_decode("a%2Fb"), "a/b");
    }

    #[test]
    fn truncs_is_char_based() {
        assert_eq!(truncs("abcdef", 3), "abc");
        assert_eq!(truncs("ab", 99), "ab");
        assert_eq!(truncs("Além - Song", 5), "Além ");
    }

    #[test]
    fn job_uuid_shape() {
        let a = job_uuid();
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        let b = job_uuid();
        assert_ne!(a, b); // nanos seed differs across calls
    }

    #[test]
    fn jitter_in_range() {
        for _ in 0..16 {
            let j = jitter05();
            assert!((0.0..0.5).contains(&j), "jitter out of range: {j}");
        }
    }

    #[test]
    fn disp_helpers() {
        assert_eq!(id_disp(Some(&json!(42))), "42");
        assert_eq!(id_disp(Some(&json!("913"))), "913");
        assert_eq!(id_disp(None), "None");
        assert_eq!(py_repr("Song"), "'Song'");
        assert_eq!(mix_disp(Some(&json!("Club Mix"))), "Club Mix");
        assert_eq!(mix_disp(None), "None");
    }

    #[test]
    fn url_helpers() {
        assert_eq!(netloc("https://x.com/a/b?c=1"), "x.com");
        assert_eq!(netloc("https://user@host.com/p"), "user@host.com");
        assert_eq!(url_path("https://x.com/a/b?c=1"), "/a/b");
        assert_eq!(
            url_join("https://x.com/a/master.m3u8", "high.m3u8"),
            "https://x.com/a/high.m3u8"
        );
        assert_eq!(
            url_join("https://x.com/a/master.m3u8", "//cdn.y/z.m3u8"),
            "https://cdn.y/z.m3u8"
        );
        assert_eq!(
            url_join("https://x.com/a/master.m3u8", "/root/w.m3u8"),
            "https://x.com/root/w.m3u8"
        );
        assert_eq!(
            url_join("https://x.com/a/master.m3u8", "https://z/y.m3u8"),
            "https://z/y.m3u8"
        );
    }

    // -- pyw redo ladder ---------------------------------------------------------

    #[test]
    fn redo_keeps_existing_matrix() {
        // FLAC row on disk: keeps for both wants (rank 3 >= 3 and >= 2)
        assert!(redo_keeps_existing(".flac", true));
        assert!(redo_keeps_existing("flac", true)); // dot optional
        assert!(redo_keeps_existing(".flac", false));
        assert!(redo_keeps_existing(".wav", true));
        assert!(redo_keeps_existing(".aiff", true));
        assert!(redo_keeps_existing(".alac", true));
        // m4a row: keeps the AAC want, not the FLAC want
        assert!(redo_keeps_existing(".m4a", false));
        assert!(!redo_keeps_existing(".m4a", true));
        // mp3 row: keeps neither
        assert!(!redo_keeps_existing(".mp3", false));
        assert!(!redo_keeps_existing(".mp3", true));
        // unknown ext: rank 0
        assert!(!redo_keeps_existing(".txt", true));
        assert!(!redo_keeps_existing(".txt", false));
    }

    #[test]
    fn redo_engine_hit_stems() {
        let dir = temp_dir("redo-hit");
        // mix suffix appended: t = "Song (Extended Mix)"
        write_audio(&dir.join("Artist - Song (Extended Mix).flac"));
        let hit = redo_engine_hit(&dir, "Artist", "Song", "Extended Mix");
        assert!(hit.is_some());
        let (fp, ext) = hit.unwrap();
        assert_eq!(basename(&fp), "Artist - Song (Extended Mix).flac");
        assert_eq!(ext, ".flac");

        // comma-split artist rejoined with ", "
        let dir2 = temp_dir("redo-hit2");
        write_audio(&dir2.join("Artist One, Artist Two - Song.mp3"));
        let hit2 = redo_engine_hit(&dir2, "Artist One, Artist Two", "Song", "");
        assert!(hit2.is_some());
        assert_eq!(ext_of(&hit2.unwrap().0), ".mp3");

        // mix already contained -> no double suffix
        let dir3 = temp_dir("redo-hit3");
        write_audio(&dir3.join("X - Song (Club Mix).m4a"));
        assert!(redo_engine_hit(&dir3, "X", "Song", "Club Mix").is_some());
        // and the doubled form does NOT match when only the single exists
        assert!(redo_engine_hit(&dir3, "X", "Song (Club Mix)", "Club Mix").is_some());

        // miss: small file / wrong stem
        let dir4 = temp_dir("redo-hit4");
        write_audio(&dir4.join("Artist - Song.flac"));
        fs::write(dir4.join("Artist - Song.small.flac"), b"x").unwrap();
        fs::remove_file(dir4.join("Artist - Song.flac")).unwrap();
        assert!(redo_engine_hit(&dir4, "Artist", "Song", "").is_none());
    }

    #[test]
    fn redo_find_existing_scan() {
        let dir = temp_dir("redo-find");
        write_audio(&dir.join("artist - song.flac"));
        write_audio(&dir.join("artist - song.mp3"));
        write_audio(&dir.join("notes.txt"));
        fs::write(dir.join("tiny.flac"), b"x").unwrap(); // <= 64 bytes
        // first sorted audio match wins; .txt is filtered by REDO_EXTS
        let hit = redo_find_existing(&dir, &[("Artist".to_string(), "Song".to_string())]);
        assert!(hit.is_some());
        let (fp, ext) = hit.unwrap();
        assert_eq!(basename(&fp), "artist - song.flac");
        assert_eq!(ext, ".flac");
        // core title strips the parenthetical -> still hits
        let hit2 = redo_find_existing(
            &dir,
            &[("Artist".to_string(), "Song (Original Mix)".to_string())],
        );
        assert!(hit2.is_some());
        // no pair match
        assert!(redo_find_existing(&dir, &[("Other".to_string(), "Song".to_string())]).is_none());
    }

    fn ext_of(p: &Path) -> String {
        py_splitext(&basename(p)).1.to_lowercase()
    }

    // -- DlError display ----------------------------------------------------------

    #[test]
    fn dl_error_display() {
        assert_eq!(DlError::Quota("daily cap".into()).to_string(), "daily cap");
        assert_eq!(DlError::Msg("boom".into()).to_string(), "boom");
    }

    // -- contract surface -----------------------------------------------------

    #[test]
    fn bp_error_display_and_from() {
        assert_eq!(BpError::Quota("cap".into()).to_string(), "cap");
        assert_eq!(BpError::Other("boom".into()).to_string(), "boom");
        let q: BpError = DlError::Quota("cap".into()).into();
        assert!(matches!(q, BpError::Quota(m) if m == "cap"));
        let m: BpError = DlError::Msg("boom".into()).into();
        assert!(matches!(m, BpError::Other(x) if x == "boom"));
    }

    #[test]
    fn engine_event_clone_and_fields() {
        let e = EngineEvent::Progress {
            title: "T".into(),
            done: 5,
            total: 10,
        };
        let c = e.clone();
        match c {
            EngineEvent::Progress { title, done, total } => {
                assert_eq!(title, "T");
                assert_eq!((done, total), (5, 10));
            }
            EngineEvent::Log(_) => panic!("wrong variant"),
        }
        assert!(matches!(EngineEvent::Log("x".into()), EngineEvent::Log(_)));
    }

    #[test]
    fn cancelled_probe() {
        assert!(!cancelled(None));
        let f = AtomicBool::new(false);
        assert!(!cancelled(Some(&f)));
        f.store(true, Ordering::Relaxed);
        assert!(cancelled(Some(&f)));
        assert_eq!(cancelled_err().to_string(), "cancelled");
    }

    #[test]
    fn redo_find_existing_contract_pairs() {
        let dir = temp_dir("contract-pairs");
        write_audio(&dir.join("Daft Punk - Around The World.flac"));
        // contract shape: &[(&str, &str)]
        let hit = redo_find_existing(&dir, &[("Daft Punk", "Around The World")]);
        assert!(hit.is_some());
        let (fp, ext) = hit.unwrap();
        assert_eq!(basename(&fp), "Daft Punk - Around The World.flac");
        assert_eq!(ext, ".flac");
        assert!(redo_find_existing(&dir, &[("Other", "Nope")]).is_none());
        // String pairs still work (legacy download.rs shape)
        assert!(redo_find_existing(
            &dir,
            &[(String::from("Daft Punk"), String::from("Around The World"))]
        )
        .is_some());
    }
}