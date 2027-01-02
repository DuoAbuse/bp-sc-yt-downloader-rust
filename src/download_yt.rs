//! The YouTube lane (pyw L1713-2023, L2026-2127, L3268-3321): the
//! `build_options` yt-dlp argument set, the anonymous `ytsearch10:` query,
//! the localized-title recheck, the DRM/preview retry worker with its
//! variant search ladder, merged candidate pool, archive-first skips and
//! per-candidate 403 backoff, and the post-download title clean.
//!
//! pyw drives yt-dlp in-process through the Python API; bpdl shells out to
//! the bundled binary. The mapping rules, learned from the pyw comments:
//!
//! * **Search is anonymous, download is not** (pyw L1713-1730): with the
//!   exported cookies attached, YouTube answers artist+title queries with
//!   EMPTY result pages ("Domination KX CHR" -> 0 entries while the same
//!   query run anonymous lists the upload instantly). The search calls
//!   carry `--ignore-config` and no cookie args at all; only the download
//!   side gets them (age-gated videos need them there).
//! * **`process=False` maps to `--flat-playlist`** for search (id/title/
//!   duration/uploader without full extraction - one broken result cannot
//!   kill the query) and to `--print` for the single-page recheck.
//! * **The watch URL, not the search entry URL**, is what re-extracts to
//!   the real video title for filenames (pyw L1904-1907).
//!
//! The retry worker itself (pyw L1732-1986) is ported branch for branch:
//! Go+/preview reasons suppress the duration gate, the "Title by Author"
//! tail is dropped when it names the SC author, four search variants run
//! with a 0/2/5 s empty-result backoff, the merged pool is re-scored after
//! every variant plus a localized-title recheck, an early break fires only
//! on a top own-channel match that ALSO passes the same-song gate, the
//! archive is checked BEFORE scoring (an archive line names a file the
//! identity gate might not), and the pool falls through in score order
//! until one upload actually downloads.

#![allow(dead_code)] // yt-dlp outcome parity fields kept for the retry/ask surface
use std::collections::{BTreeSet, HashSet};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::archive;
use crate::clean;
use crate::config::Config;
use crate::identity;
use crate::library;
use crate::matcher;
use crate::net;
use crate::sc_client::ScMeta;
use crate::tidy;

// ---------------------------------------------------------------------------
// option set
// ---------------------------------------------------------------------------

/// pyw `build_options(cfg, ffmpeg)` (L2026-2127) with the yt-dlp side
/// expanded to CLI args, plus the flags the Rust lanes read back off the
/// dict (bp_redo, the clean toggles, rl_retry, the throttle pair).
#[derive(Clone, Debug)]
pub struct YtOpts {
    /// CLI args, outtmpl included (everything after the binary).
    pub args: Vec<String>,
    /// `<folder>/%(title)s.%(ext)s` - the outtmpl, for the folder half.
    pub outtmpl: PathBuf,
    /// The download folder (pyw: `os.path.dirname(opts["outtmpl"])`).
    pub folder: PathBuf,
    /// The playlist archive the run appends `youtube <id>` lines to, when
    /// the plan carries one (pyw: `opts["archive_path"]`).
    pub archive_path: Option<PathBuf>,
    /// pyw `bp_redo` - "already seen" may not win while a redo runs.
    pub bp_redo: bool,
    /// pyw `clean_censor` - the retry's copy clean honours it.
    pub clean_censor: bool,
    /// pyw `clean_freedl` - any title-cleaning rule but the censor one.
    pub clean_freedl: bool,
    /// pyw `rl_retry` - 403/429 backoff inside the download loop.
    pub rl_retry: bool,
    /// A cookie source actually reached the args (the age-wall hint keys
    /// on pyw's `opts.get("cookiefile") or opts.get("cookiesfrombrowser")`).
    pub has_cookies: bool,
    /// pyw `throttle` / `throttle_min` / `throttle_max` - the random pause
    /// the orchestrator sleeps between tracks.
    pub throttle: bool,
    pub throttle_min: f64,
    pub throttle_max: f64,
}

/// pyw `build_options`, yt arm. `folder` is the playlist folder (sub or
/// main); `archive` the playlist's archive.txt when skip_seen is on.
/// yt-dlp 2026.12 routes a `soundcloud.com/tracks/<id>` watch URL through the
/// DRM extractor's resolve path, which calls api-v2 `/resolve?url=<tracks
/// form>` - and SC answers that form with a 404 (caught live 2027-01-01 by
/// patching `requests.Session.send`; the pyw survives only its in-process
/// extractor path). The `api-v2.soundcloud.com/tracks/<id>` form matches the
/// plain `/tracks/{id}` fetch and extracts fine. Rewrite watch URLs for the
/// child; sets, permalinks and already-api URLs pass through untouched.
pub fn yt_watch_url(url: &str) -> String {
    let t = url.trim().trim_end_matches('/');
    for prefix in [
        "https://soundcloud.com/tracks/",
        "http://soundcloud.com/tracks/",
    ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if !id.is_empty() {
                return format!("https://api-v2.soundcloud.com/tracks/{id}");
            }
        }
    }
    url.to_string()
}

#[cfg(test)]
mod watch_url_tests {
    use super::yt_watch_url;

    #[test]
    fn tracks_watch_url_becomes_api_v2() {
        assert_eq!(
            yt_watch_url("https://soundcloud.com/tracks/2311585628"),
            "https://api-v2.soundcloud.com/tracks/2311585628"
        );
        assert_eq!(
            yt_watch_url("http://soundcloud.com/tracks/2303196062"),
            "https://api-v2.soundcloud.com/tracks/2303196062"
        );
        assert_eq!(
            yt_watch_url("https://soundcloud.com/tracks/2311585628/some-slug?in_track=x"),
            "https://api-v2.soundcloud.com/tracks/2311585628"
        );
    }

    #[test]
    fn other_forms_pass_through() {
        for u in [
            "https://api-v2.soundcloud.com/tracks/123",
            "https://soundcloud.com/artist/set-name",
            "https://soundcloud.com/artist/track-name",
            "https://www.youtube.com/watch?v=abc123",
        ] {
            assert_eq!(yt_watch_url(u), u, "{u}");
        }
    }
}

/// `source` names the site the download comes from ("sc" | "yt") and only
/// matters for `format: "auto"`: the SC side keeps the original audio, the
/// YT side takes m4a. Every explicit format ignores it.
pub fn yt_opts(cfg: &Config, ffmpeg: Option<&Path>, folder: &Path, archive: Option<&Path>, source: &str) -> YtOpts {
    let mut args: Vec<String> = vec![
        "--ignore-config".into(),
        "--windows-filenames".into(),
        // No "noplaylist" key on purpose (pyw L2031): playlist/mix/set
        // links are expanded by this app itself, so yt-dlp's playlist
        // switch is never consulted.
        "--concurrent-fragments".into(),
        "4".into(),
    ];
    // Only set the key with a real binary: an explicit empty string
    // disables yt-dlp's own PATH search and breaks postprocessing.
    if let Some(ff) = ffmpeg {
        args.push("--ffmpeg-location".into());
        args.push(ff.display().to_string());
    }
    // pyw build_options sets overwrites False unless a Beatport redo flips it
    // True: an existing file stalls the download instead of being replaced.
    if !cfg.beatport_redo_flac {
        args.push("--no-overwrites".into());
    }
    let outtmpl = folder.join("%(title)s.%(ext)s");
    args.push("-o".into());
    args.push(outtmpl.display().to_string());

    // [format_id!*=preview] keeps preview-only tracks (SoundCloud Go+ with
    // no subscription) from silently "downloading" a 30-second stub: with
    // no preview format selectable, extraction fails and the track is
    // routed to the YouTube retry like a DRM track. YouTube format ids
    // never contain "preview", so the filter is a no-op on this side.
    let fmt = cfg.format.as_str();
    match fmt {
        "mp4" => {
            args.push("--format".into());
            args.push(
                "bestvideo[ext=mp4]+bestaudio[ext=m4a]/best[ext=mp4]/best[format_id!*=preview]"
                    .into(),
            );
            args.push("--merge-output-format".into());
            args.push("mp4".into());
        }
        "auto" => {
            // Per-source best: SoundCloud keeps its original audio (mp3 V0
            // / opus - a FLAC box around a lossy stream is 2-4x the size
            // for nothing); YouTube takes m4a, the codec rekordbox and the
            // CDJ firmware actually play (opus does not).
            if source == "yt" {
                args.push("--format".into());
                args.push(
                    "bestaudio[ext=m4a]/bestaudio[format_id!*=preview]/best[format_id!*=preview]"
                        .into(),
                );
            } else {
                args.push("--format".into());
                args.push("bestaudio[format_id!*=preview]/best[format_id!*=preview]".into());
                args.push("--format-sort".into());
                args.push("acodec,asr".into());
            }
        }
        "keep" => {
            args.push("--format".into());
            args.push("bestaudio[format_id!*=preview]/best[format_id!*=preview]".into());
            args.push("--format-sort".into());
            args.push("acodec,asr".into());
        }
        "m4a" => {
            args.push("--format".into());
            args.push(
                "bestaudio[ext=m4a]/bestaudio[format_id!*=preview]/best[format_id!*=preview]"
                    .into(),
            );
        }
        _ => {
            // flac / mp3 / opus: extract-audio with the FFmpegExtractAudio
            // postprocessor. "best" (and the legacy label "0") map to
            // yt-dlp quality 0 = -q:a 0 = lame VBR V0 for mp3; numeric
            // values above 10 stay CBR bitrates. Non-MP3 ignores it.
            args.push("--format".into());
            args.push("bestaudio[format_id!*=preview]/best[format_id!*=preview]".into());
            args.push("--extract-audio".into());
            args.push("--audio-format".into());
            args.push(fmt.to_string());
            let pq = cfg.quality.trim().to_lowercase();
            let aq = if fmt == "mp3" {
                if pq == "best" || pq == "0" {
                    "0"
                } else {
                    pq.as_str()
                }
            } else {
                "0"
            };
            args.push("--audio-quality".into());
            args.push(aq.to_string());
            if cfg.embed_tags {
                args.push("--embed-metadata".into());
            }
            if cfg.embed_cover {
                args.push("--write-thumbnail".into());
                args.push("--embed-thumbnail".into());
            }
        }
    }

    // Cookies: an explicit cookies.txt wins over the browser dropdown when
    // both are set. Zen has no yt-dlp browser name: route to the Gecko
    // extractor with the profile root (matcher's probe, pyw L1048/L5945).
    let mut has_cookies = false;
    let ck_file = cfg.cookie_file.trim();
    if !ck_file.is_empty() && Path::new(ck_file).is_file() {
        args.push("--cookies".into());
        args.push(ck_file.to_string());
        has_cookies = true;
    } else {
        match cfg.cookie_source.as_str() {
            "zen" => {
                if let Some(root) = matcher::zen_profile_root() {
                    args.push("--cookies-from-browser".into());
                    args.push(format!("firefox:{}", root.display()));
                    has_cookies = true;
                }
            }
            "firefox" | "chrome" | "edge" => {
                args.push("--cookies-from-browser".into());
                args.push(cfg.cookie_source.clone());
                has_cookies = true;
            }
            _ => {} // "file" with no usable cookie_file, or unset
        }
    }

    // tv_embedded is the client that currently returns downloadable streams
    // for age-restricted videos; yt-dlp walks the list in order and falls
    // back when a client is blocked. remote_components lets the
    // JS-challenge solver download its npm package instead of being
    // skipped - without it every signatureCipher format is dropped.
    args.push("--extractor-args".into());
    args.push("youtube:player_client=tv_embedded,web,tv,mweb".into());
    args.push("--remote-components".into());
    args.push("ejs:npm".into());

    let clean_freedl = cfg.clean_freedl
        || cfg.clean_premiere
        || cfg.clean_credit
        || cfg.clean_buymark
        || cfg.clean_official
        || cfg.clean_promoout
        || cfg.clean_mangled
        || cfg.clean_fold;

    YtOpts {
        args,
        outtmpl,
        folder: folder.to_path_buf(),
        archive_path: archive.map(Path::to_path_buf),
        bp_redo: cfg.beatport_redo_flac,
        clean_censor: cfg.clean_censor,
        clean_freedl,
        rl_retry: cfg.retry_rate_limited,
        has_cookies,
        throttle: cfg.random_pause,
        throttle_min: cfg.pause_min,
        throttle_max: cfg.pause_max,
    }
}

// ---------------------------------------------------------------------------
// search + localized-title recheck
// ---------------------------------------------------------------------------

/// One flat search entry (pyw's `entries` from a `process=False`
/// `ytsearch10:` extraction: id/title/duration/uploader, no stream URLs).
#[derive(Clone, Debug)]
pub struct YtEntry {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub duration: Option<f64>,
    pub webpage_url: String,
}

/// One anonymous `ytsearch<count>:` query (pyw L1713-1730). Search must
/// NEVER ride the logged-in session: no cookie args, `--ignore-config`,
/// and `--flat-playlist` so one broken result (age-gated, dead stream)
/// cannot kill the whole query. A missing binary or unparseable output is
/// an Err the caller logs and moves past - the next variant still runs.
pub fn yt_search(exe: &Path, variant: &str, count: u32) -> Result<Vec<YtEntry>, String> {
    let q = format!("ytsearch{count}:{variant}");
    let mut cmd = Command::new(exe);
    cmd.args([
        "--ignore-config",
        "--no-warnings",
        "--quiet",
        "--flat-playlist",
        "--dump-single-json",
        &q,
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output()
        .map_err(|e| format!("yt-dlp spawn failed: {e}"))?;
    if !out.status.success() {
        let code = out
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".into());
        return Err(format!("yt-dlp exited {code}"));
    }
    let v: Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON: {e}"))?;
    let arr = v
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out_entries = Vec::new();
    for e in &arr {
        let id = e.get("id").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() {
            continue;
        }
        let channel = e
            .get("channel")
            .or_else(|| e.get("uploader"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let webpage_url = e
            .get("webpage_url")
            .or_else(|| e.get("url"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        out_entries.push(YtEntry {
            id: id.to_string(),
            title: e
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            channel: channel.to_string(),
            duration: e.get("duration").and_then(Value::as_f64),
            webpage_url: if webpage_url.is_empty() {
                format!("https://www.youtube.com/watch?v={id}")
            } else {
                webpage_url
            },
        });
    }
    Ok(out_entries)
}

/// pyw `recheck_localized_titles` (L3268-3321): patch merged entries whose
/// channel is the artist's own but whose SEARCH title shares no token with
/// the SC title. YouTube localizes search-result titles per audience
/// language while the video page keeps the original: KUKO's official
/// upload came back as "JUST BECAUSE OF YOU | OFFICIAL VISUALIZER ..." in
/// every search while its page title said "NUR WEGEN DIR" - zero shared
/// tokens, so the same-song gate rejected the artist's own upload and a
/// third-party re-upload won (2026-12-20).
///
/// Fetches the real page title for such candidates - at most three per
/// track, closest to the SC duration first - and replaces the entry's
/// title when the page differs; the caller re-scores afterwards. Returns
/// how many entries were patched. A failed fetch leaves the entry's
/// search title standing in, so nothing here can break the retry.
pub fn recheck_localized_titles(
    exe: &Path,
    merged: &mut [YtEntry],
    q: &str,
    author: &str,
    artist: &str,
    sc_dur: Option<f64>,
    log: &mut dyn FnMut(&str),
) -> usize {
    let want: BTreeSet<String> = identity::norm_title(q)
        .split_whitespace()
        .map(String::from)
        .collect();
    if want.is_empty() || merged.is_empty() {
        return 0;
    }
    let mut cands: Vec<(f64, usize)> = Vec::new();
    for (i, e) in merged.iter().enumerate() {
        if e.id.is_empty() {
            continue;
        }
        if !identity::is_own_channel(&e.channel, author, artist) {
            continue;
        }
        let cleaned = identity::drop_edit_only_groups(&clean::clean_yt_title(&e.title));
        let toks: BTreeSet<String> = identity::norm_title(&cleaned)
            .split_whitespace()
            .map(String::from)
            .collect();
        if toks.is_empty() || toks.iter().any(|t| want.contains(t)) {
            continue; // shares a token with the SC title - no recheck needed
        }
        if let (Some(sd), Some(cd)) = (sc_dur, e.duration)
            && (cd - sd).abs() > 45.0 {
                continue;
            }
        let gap = match (e.duration, sc_dur) {
            (Some(a), Some(b)) => (a - b).abs(),
            _ => 0.0,
        };
        cands.push((gap, i));
    }
    if cands.is_empty() {
        return 0;
    }
    cands.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut patched = 0;
    for (_gap, i) in cands.iter().take(3) {
        let watch = merged[*i].webpage_url.clone();
        let mut cmd = Command::new(exe);
        cmd.args([
            "--ignore-config",
            "--no-warnings",
            "--quiet",
            "--print",
            "%(title)s",
            &watch,
        ]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let out = cmd.output();
        let new_t = match out {
            Ok(o) if o.status.success() => {
                String::from_utf8_lossy(&o.stdout).trim().to_string()
            }
            _ => continue,
        };
        if !new_t.is_empty() && new_t != merged[*i].title {
            merged[*i].title = new_t.clone();
            patched += 1;
            log(&format!("Search title localized; video page says: \u{201c}{new_t}\u{201d}"));
        }
    }
    patched
}

// ---------------------------------------------------------------------------
// the retry worker
// ---------------------------------------------------------------------------

/// What one track's YouTube retry ended up doing (pyw's four exits:
/// success, the two skip returns, the no-match return, the failed append).
#[derive(Clone, Debug)]
pub enum YtOutcome {
    /// Downloaded; the match score and the winning upload's title.
    Downloaded { pct: f64, yt_title: String },
    /// The song was already on disk before the retry started.
    SkippedOnDisk,
    /// An archive line names a recorded YouTube copy that is on disk.
    ArchiveSkip,
    /// No candidate passed the 0.70 + same-song gates. `throttled`: every
    /// search variant came back empty (YouTube throttling, not a dud).
    /// `scored_any`: uploads scored but all failed the same-song gate.
    NoMatch { throttled: bool, scored_any: bool },
    /// A pool candidate was tried and every one failed to download.
    Failed { why: String, hint: String },
    /// Cancel mid-retry (the orchestrator stops the run).
    Cancelled,
}

/// pyw `_yt_retry` (L1732-1986). `meta` is the SC track's own metadata the
/// plan already resolved (pyw re-fetches it via `sc_track_meta`; bpdl's
/// orchestrator holds an `ScMeta` per SC row). `reason` is the log line's
/// trigger text - "Go+" or "preview" in it suppresses the duration gate
/// (Go+ tracks report the 30-second PREVIEW length, and the gate would
/// reject every real upload as the "wrong edit" before it is scored).
/// `before` is the run's pre-download file snapshot (the copy clean only
/// retags files this very run created).
#[allow(clippy::too_many_arguments)]
pub fn yt_retry(
    exe: &Path,
    cfg: &Config,
    opts: &YtOpts,
    meta: &ScMeta,
    reason: &str,
    before: &BTreeSet<String>,
    cancel: &AtomicBool,
    log: &mut dyn FnMut(&str),
) -> YtOutcome {
    // pyw L1735-1741: title/author/dur/artist from the SC meta; an empty
    // title falls back to the URL slug.
    let mut title = meta.title.trim().to_string();
    if title.is_empty() {
        title = slug_title_from_url(meta.permalink.as_deref().unwrap_or(""));
    }
    if title.is_empty() {
        title = meta.title.clone();
    }
    let author = meta.author.clone();
    let artist = meta.artist.clone();
    let artist_eff = if artist.is_empty() {
        author.as_str()
    } else {
        artist.as_str()
    };
    let mut sc_dur = meta.duration_s;
    let rl = reason.to_lowercase();
    if sc_dur.is_some() && (rl.contains("go+") || rl.contains("preview")) {
        sc_dur = None;
    }

    // The "Title by Artist" tail dilutes title scoring and buries the real
    // upload in search results; drop it when it names the SC author and put
    // the author into the query instead. Second chance: bare title query.
    let mut q = clean::clean_freedl_title(&title, cfg.clean_freedl);
    if let Some(m) = by_tail_re().captures(&q) {
        let tail = m.get(1).map(|g| g.as_str()).unwrap_or("");
        if !author.is_empty() && !tail.is_empty() {
            let atoks: BTreeSet<String> = identity::norm_title(&author)
                .split_whitespace()
                .map(String::from)
                .collect();
            let ctoks: BTreeSet<String> = identity::norm_title(tail)
                .split_whitespace()
                .map(String::from)
                .collect();
            if (!atoks.is_empty() && atoks.iter().all(|t| ctoks.contains(t)))
                || (!ctoks.is_empty() && ctoks.iter().all(|t| atoks.contains(t)))
            {
                let head = q[..m.get(0).map(|g| g.start()).unwrap_or(q.len())].trim();
                if !head.is_empty() {
                    q = head.to_string();
                }
            }
        }
    }
    log(&format!(
        "{reason}: \u{201c}{q}\u{201d} \u{2014} trying YouTube\u{2026}"
    ));

    // DRM entries skip the SC-side on-disk check, so repeat it here before
    // spending three searches: the song may already be in the library from
    // an earlier run (possibly a different YouTube upload of the same
    // song). YouTube rotates search results per request, so without this a
    // re-run downloads a second copy under a different filename.
    let stems = library::folder_stems(&opts.folder);
    if library::already_on_disk(&stems, &title, sc_dur, &opts.folder, cfg.duration_tol_s) {
        log(&format!(
            "\u{201c}{q}\u{201d} is already on disk \u{2014} skipping the YouTube retry."
        ));
        return YtOutcome::SkippedOnDisk;
    }

    // YouTube search is order-sensitive: "Domination KX CHR" can return
    // zero results while "KX CHR Domination" surfaces the upload - try the
    // author-first phrasing before falling back to the bare title. The
    // publisher credit line is searched too: the SC uploader account is
    // frequently NOT the artist (a label uploads under its own name).
    let mut variants: Vec<String> = Vec::new();
    for v in [
        format!("{q} {artist}").trim().to_string(),
        format!("{q} {author}").trim().to_string(),
        format!("{author} {q}").trim().to_string(),
        q.clone(),
    ] {
        if !v.is_empty() && !variants.contains(&v) {
            variants.push(v);
        }
    }

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut merged: Vec<YtEntry> = Vec::new();
    let mut ranked = Vec::new();
    for variant in &variants {
        // YouTube search is flaky: the same query can return an empty
        // result page one minute and a full list the next (observed on
        // "Domination": every variant came back empty and the track was
        // reported unmatched although the right upload existed). Retry an
        // empty variant with a short backoff before moving on.
        let mut entries: Vec<YtEntry> = Vec::new();
        for delay in [0u64, 2, 5] {
            if delay > 0 && !sleep_cancellable(Duration::from_secs(delay), cancel) {
                return YtOutcome::Cancelled;
            }
            match yt_search(exe, variant, 10) {
                Ok(list) => {
                    entries = list;
                    if !entries.is_empty() {
                        break;
                    }
                }
                Err(e) => {
                    // One failing query (age-gate, network blip) must not
                    // kill the track: fall through and try the next variant.
                    log(&format!(
                        "YouTube search failed for \u{201c}{variant}\u{201d}: {e}"
                    ));
                    entries = Vec::new();
                    break;
                }
            }
        }
        for e in entries {
            if seen_ids.insert(e.id.clone()) {
                merged.push(e);
            }
        }
        let cands: Vec<identity::ScytCandidate> = merged
            .iter()
            .map(|e| identity::ScytCandidate {
                title: e.title.clone(),
                channel: e.channel.clone(),
                duration: e.duration,
            })
            .collect();
        let (_best, top_score, r) =
            identity::yt_match_candidate(&q, &author, &artist, &cands, sc_dur);
        ranked = r;
        // Stop early only when the top match sits on the artist's or the
        // uploader's own channel AND passes the same-song gate (the pool
        // below enforces it anyway): a label re-upload scores high just by
        // repeating the song name, and search results rotate per request -
        // breaking on it ended the search before the artist's own upload
        // was ever looked for (the N4C/YuB "Like This" miss of 2026-12-18).
        if top_score >= 0.70
            && let Some(top) = ranked.first()
                && identity::is_own_channel(&top.channel, &author, &artist)
                    && identity::same_song(&title, &top.title, artist_eff)
                {
                    break;
                }
    }

    // YouTube localizes search-result titles per audience language while
    // the video page keeps the original, so an artist's own upload can
    // come back under a translated title that shares no token with the SC
    // one - the same-song gate would then reject the artist's own channel
    // and a re-upload wins. Re-check the real page titles first and
    // re-score when any entry was patched.
    if recheck_localized_titles(exe, &mut merged, &q, &author, &artist, sc_dur, log) > 0 {
        let cands: Vec<identity::ScytCandidate> = merged
            .iter()
            .map(|e| identity::ScytCandidate {
                title: e.title.clone(),
                channel: e.channel.clone(),
                duration: e.duration,
            })
            .collect();
        let (_best, _s, r) = identity::yt_match_candidate(&q, &author, &artist, &cands, sc_dur);
        ranked = r;
    }

    // The top match can be an upload with no playable audio at all (age-
    // gated, storyboard-only, removed). Fall through the ranked pool in
    // score order until one actually downloads instead of betting on #1.
    // But only uploads that ARE this song may enter the pool: score alone
    // let "\u{2026}(Vieze Asbak Remix)" fall through to "\u{2026}(DJ Snake Remix)"
    // at 77% and download a different remix (2026-12-18).
    let scored: Vec<&identity::ScoredCandidate> =
        ranked.iter().filter(|s| s.score >= 0.70).collect();

    // Recorded-copy skipping goes first: an archive line means an earlier
    // run already downloaded this exact upload. Check the disk for it even
    // when the candidate's title would fail the identity gate below -
    // short titles like "HMF" vs "XVI - HMF" miss the subset floor, yet
    // the archive names that file.
    let mut arch_ids: Option<BTreeSet<String>> = opts
        .archive_path
        .as_ref()
        .filter(|_| !opts.bp_redo)
        .map(|p| archive::load_ids(p));
    if let Some(ids) = &arch_ids {
        for s in &scored {
            let e = &merged[s.index];
            let yt_line = format!("youtube {}", e.id);
            if !ids.contains(&yt_line) {
                continue;
            }
            let raw_t = e.title.clone();
            if library::already_on_disk(&stems, &raw_t, None, &opts.folder, cfg.duration_tol_s)
                || library::already_on_disk(
                    &stems,
                    &clean::clean_yt_title(&raw_t),
                    None,
                    &opts.folder,
                    cfg.duration_tol_s,
                )
            {
                log(&format!(
                    "Skipped: YouTube copy of \u{201c}{q}\u{201d} already recorded in the playlist archive."
                ));
                return YtOutcome::ArchiveSkip;
            }
        }
    }

    let pool: Vec<(f64, usize)> = scored
        .iter()
        .filter(|s| {
            identity::same_song(&title, &merged[s.index].title, artist_eff)
        })
        .map(|s| (s.score, s.index))
        .collect();

    if pool.is_empty() {
        if merged.is_empty() {
            // Every search variant came back empty - YouTube throttling,
            // not a missing match. Say so instead of looking like a dud.
            log("    (YouTube search returned no results at all \u{2014} \
               it was likely throttling; Retry failed may succeed later.)");
        }
        for s in ranked.iter().take(3) {
            let e = &merged[s.index];
            log(&format!(
                "    closest {}: \u{201c}{}\u{201d} by {}{}",
                pct(s.score),
                s.title,
                e.channel,
                e.duration.map(dur_s).map(|d| format!(" ({d}s)")).unwrap_or_default()
            ));
        }
        if !scored.is_empty() {
            log("    (those uploads carry different titles or \
               credits \u{2014} refusing to substitute a different song)");
        }
        log(&format!(
            "No confident YouTube match for \u{201c}{q}\u{201d} \u{2014} skipped."
        ));
        return YtOutcome::NoMatch {
            throttled: merged.is_empty(),
            scored_any: !scored.is_empty(),
        };
    }

    for (ci, (cs, idx)) in pool.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return YtOutcome::Cancelled;
        }
        let e = &merged[*idx];
        let yt_line = format!("youtube {}", e.id);
        if let Some(ids) = arch_ids.as_mut()
            && ids.contains(&yt_line) {
                // The archive line can name a different upload than the file
                // on disk carries (search results rotate, titles get cleaned
                // after download), so check both the raw and the cleaned
                // title.
                let raw_t = e.title.clone();
                if library::already_on_disk(&stems, &raw_t, None, &opts.folder, cfg.duration_tol_s)
                    || library::already_on_disk(
                        &stems,
                        &clean::clean_yt_title(&raw_t),
                        None,
                        &opts.folder,
                        cfg.duration_tol_s,
                    )
                {
                    log(&format!(
                        "Skipped: YouTube copy of \u{201c}{q}\u{201d} already recorded in the playlist archive."
                    ));
                    return YtOutcome::ArchiveSkip;
                }
                // The file is gone: drop the archive line so the retry
                // downloads.
                if let Some(p) = &opts.archive_path
                    && archive::drop_line(p, &yt_line) {
                        ids.remove(&yt_line);
                        log(&format!(
                            "Re-downloading deleted YouTube copy of \u{201c}{q}\u{201d}\u{2026}"
                        ));
                    }
            }
        // Search entries carry a resolved stream URL in 'url'; the watch
        // URL is what re-extracts to the real video title (for filenames).
        let watch = e.webpage_url.clone();
        let mut last: Option<String> = None;
        for attempt in 1u64..=3 {
            match run_download(exe, opts, &watch, cancel, log) {
                Ok(()) => {
                    last = None;
                    break;
                }
                Err(err) => {
                    // YouTube occasionally 403s a delivery URL for a while;
                    // back off and retry instead of giving up on a transient
                    // blip - only while the rate-limit-retry option is on.
                    let low = err.to_lowercase();
                    let transient = low.contains("403")
                        || low.contains("429")
                        || low.contains("too many requests")
                        || low.contains("unable to download");
                    if !transient || !opts.rl_retry {
                        last = Some(err);
                        break;
                    }
                    last = Some(err);
                    // Pause-aware, cancel-interruptible backoff (was a bare
                    // sleep that ignored both for up to 9 s).
                    if !sleep_cancellable(Duration::from_secs(3 * attempt), cancel) {
                        return YtOutcome::Cancelled;
                    }
                }
            }
        }
        if last.is_none() {
            log(&format!(
                "Retried on YouTube (match {}): \u{201c}{q}\u{201d} \u{21d2} \u{201c}{}\u{201d}",
                pct(*cs),
                e.title
            ));
            // Audit trail: the runner-up pool with scores, so a future
            // "why did it pick THIS upload" question is answerable from
            // the log instead of re-running searches by hand.
            for s in ranked.iter().take(3) {
                let e2 = &merged[s.index];
                log(&format!(
                    "    candidate {}: \u{201c}{}\u{201d} by {}{}",
                    pct(s.score),
                    s.title,
                    e2.channel,
                    e2.duration.map(dur_s).map(|d| format!(" ({d}s)")).unwrap_or_default()
                ));
            }
            // The SC title may name an edit type the winner cannot carry
            // (no "Extended" upload on YouTube): say it once instead of
            // letting a different edit land under the same name silently.
            let qual = identity::missing_version_qualifier(&q, &e.title);
            if !qual.is_empty() {
                log(&format!(
                    "    Note: \u{201c}{q}\u{201d} asks for the {qual} version, but \
                     \u{201c}{}\u{201d} is the best YouTube match \u{2014} that edit \
                     may not exist there.",
                    e.title
                ));
            }
            if let Some(p) = &opts.archive_path {
                archive::append_line(p, &yt_line);
            }
            // The SC resolve's identity (title/artist/date/cover) is what a
            // SoundCloud download carries: stamp it onto the copy and rename
            // to the SC stem. No SC title (URL-slug fallback): the old
            // clean_yt_copy path.
            let sc_title = meta.title.trim();
            if sc_title.is_empty() {
                clean_yt_copy(opts, before, &e.title, log);
            } else {
                stamp_sc_copy(opts, before, &e.title, sc_title, &meta.artist, meta, log);
            }
            return YtOutcome::Downloaded {
                pct: *cs,
                yt_title: e.title.clone(),
            };
        }
        let last = last.unwrap_or_default();
        let why = if last.contains("Requested format is not available")
            || last.contains("Sign in to confirm your age")
        {
            "no playable streams / age-restricted".to_string()
        } else if last.contains("403") {
            "rate-limited (403)".to_string()
        } else {
            last.chars().take(90).collect()
        };
        // The actionable hints only land on the LAST candidate (pyw
        // L1960-1984): earlier ones just say "trying next match".
        let hint = if ci != pool.len() - 1 {
            String::new()
        } else if last.contains("403") {
            " \u{2014} YouTube is rate-limiting this connection; wait a few \
             minutes and try again"
                .to_string()
        } else if last.contains("Requested format is not available") {
            " \u{2014} YouTube currently exposes no playable streams for this \
             video (removed, private, or storyboard-only); cookies can't fix \
             that"
                .to_string()
        } else if last.contains("Sign in to confirm your age") {
            // Age-restricted upload: the configured cookies did not pass
            // YouTube's sign-in/age check. Say what fixes it instead of
            // dumping the raw yt-dlp wall text on the user.
            if opts.has_cookies {
                " \u{2014} YouTube's age check rejected the configured cookies: \
                 open the video in Chrome signed in (set/verify the account \
                 birthday if Chrome shows an age wall), re-export the cookie \
                 file, then press Test cookies and download again"
                    .to_string()
            } else {
                " \u{2014} age-restricted video: set Login cookies (a cookies.txt \
                 exported from signed-in Chrome) so the retry can pass \
                 YouTube's sign-in check"
                    .to_string()
            }
        } else {
            String::new()
        };
        if ci == pool.len() - 1 {
            log(&format!(
                "YouTube retry failed for \u{201c}{q}\u{201d}: {last}{hint}"
            ));
            return YtOutcome::Failed { why, hint };
        }
        log(&format!(
            "Match \u{201c}{}\u{201d} unusable ({why}) \u{2014} trying next match\u{2026}",
            e.title
        ));
    }
    YtOutcome::Failed {
        why: "no playable match".into(),
        hint: String::new(),
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

static BY_TAIL_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
/// pyw L1752: `(?i)\s+by\s+(.{1,60})$`.
fn by_tail_re() -> &'static regex::Regex {
    BY_TAIL_RE.get_or_init(|| regex::Regex::new(r"(?i)\s+by\s+(.{1,60})$").unwrap())
}

/// pyw L1740-1741: the URL slug fallback when the SC meta carried no
/// title - last path segment, dashes and underscores back to spaces.
pub fn slug_title_from_url(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    match u.rsplit_once('/') {
        Some((_, last)) => last.replace(['-', '_'], " ").trim().to_string(),
        None => url.to_string(),
    }
}

/// pyw's `f"{s:.0%}"`.
fn pct(s: f64) -> String {
    format!("{:.0}%", s * 100.0)
}

/// Whole seconds when the duration is one, one decimal otherwise (pyw
/// prints the raw float; the log reads better rounded).
fn dur_s(d: f64) -> String {
    if d.fract() == 0.0 {
        format!("{}", d as i64)
    } else {
        format!("{:.1}", d)
    }
}

/// pyw `self._sleep(d)`: pause-aware, cancel-interruptible. Returns false
/// when the cancel flag fired first.
fn sleep_cancellable(d: Duration, cancel: &AtomicBool) -> bool {
    let step = Duration::from_millis(100);
    let mut left = d;
    while left > Duration::ZERO {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let nap = step.min(left);
        std::thread::sleep(nap);
        left -= nap;
    }
    !cancel.load(Ordering::Relaxed)
}

/// One `yt-dlp <opts> <watch>` download (pyw's in-process `ydl.download`).
/// Stderr streams line by line into the log (pyw's hook did the same with
/// its progress events; `--newline` keeps the progress line-separated
/// instead of one carriage-return soup). A cancel flag kills the child;
/// the last stderr lines come back as the error text the retry classifies.
pub fn run_download(
    exe: &Path,
    opts: &YtOpts,
    watch: &str,
    cancel: &AtomicBool,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let mut cmd = Command::new(exe);
    cmd.args(&opts.args).arg("--newline").arg(watch);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("yt-dlp spawn failed: {e}"))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    // Drain stdout (yt-dlp writes progress to stderr; stdout stays empty
    // but a blocking pipe would stall the child if anything ever wrote).
    let drain = std::thread::spawn(move || {
        if let Some(s) = stdout {
            for _line in std::io::BufReader::new(s).lines() {
            }
        }
    });
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let pump = std::thread::spawn(move || {
        if let Some(s) = stderr {
            use std::io::BufRead;
            let mut r = std::io::BufReader::new(s);
            loop {
                let mut line = String::new();
                match r.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = line.trim_end_matches(['\r', '\n']).to_string();
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });
    let mut tail: Vec<String> = Vec::new();
    let status: Option<std::process::ExitStatus> = loop {
        // Log whatever the child has emitted so far.
        while let Ok(line) = rx.try_recv() {
            if !line.trim().is_empty() {
                log(&line);
            }
            tail.push(line);
            if tail.len() > 60 {
                tail.remove(0);
            }
        }
        if let Ok(Some(st)) = child.try_wait() {
            break Some(st);
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            break None; // killed by the cancel flag
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    // Final drain so the error text has the child's last words.
    while let Ok(line) = rx.try_recv() {
        tail.push(line);
        if tail.len() > 60 {
            tail.remove(0);
        }
    }
    let _ = pump.join();
    let _ = drain.join();
    if status.map(|s| s.success()).unwrap_or(false) {
        return Ok(());
    }
    let start = tail.len().saturating_sub(30);
    Err(tail[start..].join("\n"))
}

/// The SC identity stamp on the YouTube copy: find the fresh file the
/// retry just produced (its stem normalizes to the raw YouTube title and
/// it is absent from the pre-run snapshot - the same protection
/// clean_yt_copy carries against the concurrent SC worker), fetch the SC
/// artwork from the resolve's URL, then `tidy::stamp_sc` writes
/// title/artist/date/cover and renames to the SC stem. No fresh file
/// (already_on_disk caught it, or the video landed under a name the raw
/// title does not normalize to): the old clean_yt_copy path.
fn stamp_sc_copy(
    opts: &YtOpts,
    before: &BTreeSet<String>,
    raw_title: &str,
    sc_title: &str,
    sc_artist: &str,
    meta: &ScMeta,
    log: &mut dyn FnMut(&str),
) {
    let Ok(names) = std::fs::read_dir(&opts.folder) else {
        return;
    };
    let want = library::norm_stem(raw_title);
    let mut target: Option<PathBuf> = None;
    for ent in names.flatten() {
        let path = ent.path();
        let name = ent.file_name().to_string_lossy().to_string();
        let (stem, ext) = library::split_ext(&name);
        if !library::AUDIO_EXTS.contains(&ext.to_lowercase().as_str()) {
            continue;
        }
        if want.is_empty() || library::norm_stem(&stem) != want {
            continue;
        }
        if before.contains(&tidy::norm_key(&path)) {
            continue; // pre-existing - not ours
        }
        target = Some(path);
        break;
    }
    let Some(path) = target else {
        clean_yt_copy(opts, before, raw_title, log);
        return;
    };
    let cover = meta
        .artwork_url
        .as_deref()
        .and_then(|url| {
            net::Http::new()
                .get_bytes(
                    url,
                    &[("User-Agent", "Mozilla/5.0"), ("Referer", "https://soundcloud.com/")],
                )
                .ok()
                .map(|(_, bytes)| bytes)
        })
        .filter(|b| !b.is_empty());
    match tidy::stamp_sc(&path, sc_title, sc_artist, &meta.date, cover.as_deref()) {
        Ok(new) if new != path => log(&format!(
            "SC stamp: \u{201c}{raw_title}\u{201d} \u{21d2} \u{201c}{sc_title}\u{201d} (SC identity + filename)"
        )),
        Ok(_) => log(&format!("SC stamp: \u{201c}{sc_title}\u{201d} written")),
        Err(x) => log(&format!("SC stamp: {x}")),
    }
}

/// pyw `_clean_yt_copy` (L1988-2023): retag + rename the YouTube copy just
/// downloaded when its title ends in junk like "(Official Video)" or
/// carries censored words. Ambiguous uncensor candidates are not touched
/// here - the end-of-run pass re-scans the fresh files and hands them to
/// the chooser popup.
///
/// The SoundCloud worker downloads into the same folder concurrently, so
/// a plain "fresh file" scan can grab one of ITS files and stamp this
/// track's title onto it. The file this retry downloaded is named after
/// the YouTube title just fetched, so only retag a file whose stem
/// normalizes to that exact title - and that is absent from the pre-run
/// snapshot, i.e. created by this very run.
pub fn clean_yt_copy(
    opts: &YtOpts,
    before: &BTreeSet<String>,
    raw_title: &str,
    log: &mut dyn FnMut(&str),
) {
    let mut cleaned = clean::clean_yt_title(raw_title);
    if opts.clean_censor {
        // censor toggle off = no repair
        let (c, _asks) = clean::uncensor_title(&cleaned);
        cleaned = c;
    }
    if cleaned.is_empty() || cleaned == raw_title {
        return;
    }
    let Ok(names) = std::fs::read_dir(&opts.folder) else {
        return;
    };
    let want = library::norm_stem(raw_title);
    for ent in names.flatten() {
        let path = ent.path();
        let name = ent.file_name().to_string_lossy().to_string();
        let (stem, ext) = library::split_ext(&name);
        if !library::AUDIO_EXTS.contains(&ext.to_lowercase().as_str()) {
            continue;
        }
        if want.is_empty() || library::norm_stem(&stem) != want {
            continue;
        }
        if before.contains(&tidy::norm_key(&path)) {
            continue; // pre-existing - not ours
        }
        if tidy::retag_rename(&path, &cleaned) {
            log(&format!(
                "Cleaned YouTube title: \u{201c}{raw_title}\u{201d} \u{21d2} \u{201c}{cleaned}\u{201d} (filename + tags)"
            ));
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config::default()
    }

    #[test]
    fn flac_opts_carry_extract_audio() {
        // pin the format: the config default is "auto" (per-source best),
        // and this test is about the FLAC mapping, not the default
        let mut c = cfg();
        c.format = "flac".into();
        let o = yt_opts(&c, None, Path::new(r"C:\Music\PL"), None, "sc");
        let j = o.args.join(" ");
        assert!(j.contains("--extract-audio"), "{j}");
        assert!(j.contains("--audio-format flac"), "{j}");
        assert!(j.contains("--audio-quality 0"), "{j}");
        assert!(j.contains("--windows-filenames"), "{j}");
        assert!(j.contains("--ignore-config"), "{j}");
        assert!(j.contains("%(title)s.%(ext)s"), "{j}");
        // Search-side flags never ride the download opts.
        assert!(!j.contains("ytsearch"), "{j}");
        assert!(!j.contains("--flat-playlist"), "{j}");
    }

    #[test]
    fn mp3_quality_maps_best_to_zero() {
        let mut c = cfg();
        c.format = "mp3".into();
        c.quality = "best".into();
        let o = yt_opts(&c, None, Path::new(r"C:\Music"), None, "sc");
        let j = o.args.join(" ");
        assert!(j.contains("--audio-quality 0"), "{j}");
        c.quality = "320".into();
        let o = yt_opts(&c, None, Path::new(r"C:\Music"), None, "sc");
        assert!(o.args.join(" ").contains("--audio-quality 320"));
    }

    #[test]
    fn mp4_and_keep_formats() {
        let mut c = cfg();
        c.format = "mp4".into();
        let o = yt_opts(&c, None, Path::new(r"C:\Music"), None, "sc");
        let j = o.args.join(" ");
        assert!(j.contains("--merge-output-format mp4"), "{j}");
        c.format = "keep".into();
        let o = yt_opts(&c, None, Path::new(r"C:\Music"), None, "sc");
        let j = o.args.join(" ");
        assert!(j.contains("--format-sort acodec,asr"), "{j}");
        assert!(!j.contains("--extract-audio"), "{j}");
    }

    #[test]
    fn auto_format_follows_the_source() {
        let mut c = cfg();
        c.format = "auto".into();
        // SC side: the original audio, no re-encode box.
        let sc = yt_opts(&c, None, Path::new(r"C:\Music"), None, "sc");
        let j = sc.args.join(" ");
        assert!(j.contains("--format-sort acodec,asr"), "{j}");
        assert!(!j.contains("--extract-audio"), "{j}");
        // YT side: m4a, the codec rekordbox and CDJs play.
        let yt = yt_opts(&c, None, Path::new(r"C:\Music"), None, "yt");
        let j = yt.args.join(" ");
        assert!(j.contains("bestaudio[ext=m4a]"), "{j}");
        assert!(!j.contains("--extract-audio"), "{j}");
    }

    #[test]
    fn slug_fallback() {
        assert_eq!(
            slug_title_from_url("https://soundcloud.com/a/b/some-track/"),
            "some track"
        );
        assert_eq!(slug_title_from_url(""), "");
    }

    #[test]
    fn variant_dedup_keeps_order() {
        // pyw dict.fromkeys: duplicates collapse, first occurrence wins.
        let q = "Song".to_string();
        let artist = "Anderex".to_string();
        let author = "gearbox digital".to_string();
        let mut variants: Vec<String> = Vec::new();
        for v in [
            format!("{q} {artist}").trim().to_string(),
            format!("{q} {author}").trim().to_string(),
            format!("{author} {q}").trim().to_string(),
            q.clone(),
        ] {
            if !v.is_empty() && !variants.contains(&v) {
                variants.push(v);
            }
        }
        assert_eq!(variants.len(), 4);
        assert_eq!(variants[0], "Song Anderex");
        assert_eq!(variants[3], "Song");
        // Empty artist collapses variant 1 onto the bare title.
        let artist = String::new();
        let mut variants2: Vec<String> = Vec::new();
        for v in [
            format!("{q} {artist}").trim().to_string(),
            format!("{q} {author}").trim().to_string(),
            format!("{author} {q}").trim().to_string(),
            q.clone(),
        ] {
            if !v.is_empty() && !variants2.contains(&v) {
                variants2.push(v);
            }
        }
        assert_eq!(variants2.len(), 3);
    }

    #[test]
    fn pct_and_dur() {
        assert_eq!(pct(0.88), "88%");
        assert_eq!(dur_s(213.0), "213");
        assert_eq!(dur_s(213.4), "213.4");
    }
}