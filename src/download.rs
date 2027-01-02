//! The download run - pyw `Downloader.run` (1177-1508), `_confirm_plan`
//! (10756-10843), `_bp_worker` (10845-11090) and the `_yt_worker` DRM/preview
//! fallback thread, ported to one orchestrator.
//!
//! A run takes a [`RunSource`]: the plan's routed rows plus the confirm
//! checkboxes (pyw `_confirm_plan`'s split into per-playlist SoundCloud jobs
//! and Beatport row batches), or a verbatim replay of failed items (the
//! retry button). Splitting groups SC jobs and BP jobs by (folder, archive);
//! a weak-rejected BP row (unchecked in the confirm dialog) falls back to its
//! SoundCloud url, exactly as pyw does.
//!
//! Each SC job runs pyw's entry loop: archive + on-disk skip branches (with
//! the redo bypass), the random throttle pause, one `yt-dlp` child per track
//! with the 4-attempt rate-limit backoff, and DRM/preview-only errors handed
//! to the per-job YouTube retry worker thread. A cancel mid-download ends the
//! job with the interrupted tidy; a cancel between tracks gets the full tidy
//! and the "Cancelled - remaining tracks skipped." line. The BP phase runs
//! after the SC jobs unless they cancelled: per-row redo ladder, stream/pro
//! lane pick, the PRO quota halt, the `_replaced` move and the Beatport tag
//! tail. Quota bookkeeping (pyw's confirm-time `bp_quota` write) happens at
//! run start: policy base + the pending-confirmed BP rows' costs.
//!
//! Progress, logs and the final result ride one [`RunMsg`] channel back to
//! the GUI thread; cancel/pause are two [`AtomicBool`]s the buttons flip.

#![allow(dead_code)] // RunResult parity fields; the GUI reads a subset
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::archive::{append_line, archive_id_for, drop_line, load_ids};
use crate::bp_client::{resolve_lanes, LaneClients};
use crate::bp_download::{
    pro_download_track_hooks as pro_download_track, redo_engine_hit, redo_find_existing,
    redo_keeps_existing, stream_download_track, DlError,
};
use crate::config::{BpQuota, Config};
use crate::download_yt::{run_download, yt_opts, yt_retry, YtOpts, YtOutcome};
use crate::library::{disk_match, folder_stems};
use crate::routing::{Quota, Routed, Source};
use crate::sc_client::{ScClient, ScMeta};
use crate::tidy::{
    fix_artist_tags, snapshot_files, tidy_interrupted, tidy_run, tidy_tags, AskItem,
};

// ---------------------------------------------------------------------------
// Public surface
// ---------------------------------------------------------------------------

/// What a run downloads: the plan's rows + confirm state, or a verbatim
/// replay of previously failed items (retry). `quota_used` is the plan
/// document's policy base for the quota write; a verbatim replay keeps the
/// config's current counters.
#[derive(Clone)]
pub enum RunSource {
    Plan {
        routed: Vec<Routed>,
        /// Confirm checkbox per row, aligned with `routed`.
        conf: Vec<bool>,
        quota_used: Quota,
    },
    Verbatim(Vec<Routed>),
}

/// The cancel/pause flags the GUI buttons flip; the run thread reads them.
#[derive(Clone)]
pub struct RunCtl {
    pub cancel: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
}

impl RunCtl {
    pub fn new() -> Self {
        RunCtl {
            cancel: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Default for RunCtl {
    fn default() -> Self {
        Self::new()
    }
}

/// One channel message from the run thread to the GUI.
#[derive(Clone)]
pub enum RunMsg {
    Log(String),
    /// Current track + 0..1 fraction (the progress strip).
    Progress { title: String, frac: f64 },
    Finished(RunResult),
}

#[derive(Clone)]
pub struct RunResult {
    pub cancelled: bool,
    pub failed: Vec<FailedItem>,
    /// Uncensor chooser asks from the tidy tail (empty when interrupted).
    pub asks: Vec<AskItem>,
    /// The quota counters the run stamped at confirm (pyw writes the same
    /// value into its in-memory cfg - the pill's local count must follow).
    pub bp_quota: BpQuota,
}

/// One failed track. `routed` carries everything a verbatim retry needs (the
/// SC entry, or the BP row's full routed row with its chosen candidate).
#[derive(Clone)]
pub struct FailedItem {
    pub url: String,
    pub routed: Option<Routed>,
}

/// An SC playlist job: every SoundCloud entry sharing (folder, archive).
struct ScJob {
    folder: String,
    arch: Option<PathBuf>,
    entries: Vec<Routed>,
}

/// A Beatport batch: every BP row sharing (folder, archive).
struct BpJob {
    folder: String,
    arch: Option<PathBuf>,
    rows: Vec<Routed>,
}

// ---------------------------------------------------------------------------
// run()
// ---------------------------------------------------------------------------

/// pyw `run()` + `_confirm_plan` + `_bp_worker`. Blocks until the run ends;
/// every log line, progress tick and the final result go through `tx`.
#[allow(clippy::too_many_arguments)]
pub fn run(
    cfg: &Config,
    ytdlp: &Path,
    ffmpeg: Option<&Path>,
    source: RunSource,
    no_clean: &[String],
    ctl: &RunCtl,
    tx: Sender<RunMsg>,
) -> RunResult {
    // A window left open across midnight must not carry yesterday's
    // counters into a Verbatim retry's base (pyw rolls at every policy
    // read; the confirm write re-stamps the day either way).
    let mut base = cfg.clone();
    base.bp_quota.roll();
    let (routed, conf, quota_base) = match &source {
        RunSource::Plan {
            routed,
            conf,
            quota_used,
        } => (routed.clone(), conf.clone(), *quota_used),
        RunSource::Verbatim(v) => (
            v.clone(),
            vec![true; v.len()],
            Quota {
                flac: base.bp_quota.flac,
                aac: base.bp_quota.aac,
            },
        ),
    };

    // -- _confirm_plan split -------------------------------------------------
    let split = split_jobs(cfg, &routed, &conf);
    let send = |s: &str| {
        let _ = tx.send(RunMsg::Log(s.to_string()));
    };

    // -- quota bookkeeping (pyw's confirm-time cfg["bp_quota"] write) --------
    let mut qsum = Quota::default();
    for (r, c) in routed.iter().zip(conf.iter()) {
        if *c && r.pending_confirm && r.source.is_bp() {
            qsum.flac += r.quota_cost.flac;
            qsum.aac += r.quota_cost.aac;
        }
    }
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mut scfg = base;
    scfg.bp_quota = BpQuota {
        flac: quota_base.flac + qsum.flac,
        aac: quota_base.aac + qsum.aac,
        day: today,
    };
    scfg.save();

    // -- "Plan confirmed" line -----------------------------------------------
    let n_bp: usize = split.bp.iter().map(|j| j.rows.len()).sum();
    let n_sc: usize = split.sc.iter().map(|j| j.entries.len()).sum();
    let n_gate: usize = split.gate.iter().map(|j| j.entries.len()).sum();
    let mut tail = String::new();
    if split.n_skip > 0 {
        tail += &format!(" ({} skipped)", split.n_skip);
    }
    if split.n_wait > 0 {
        tail += &format!(" ({} waiting)", split.n_wait);
    }
    send(&format!(
        "Plan confirmed: {n_bp} Beatport + {n_sc} SoundCloud{}{tail}.",
        if n_gate > 0 {
            format!(" + {n_gate} gated")
        } else {
            String::new()
        }
    ));

    // -- SoundCloud jobs (pyw's per-run worker loop) --------------------------
    let mut failed: Vec<FailedItem> = Vec::new();
    let mut asks: Vec<AskItem> = Vec::new();
    let mut cancelled = false;
    for job in &split.sc {
        let (c, f, a) = run_sc_job(&scfg, ytdlp, ffmpeg, job, no_clean, ctl, &tx);
        failed.extend(f);
        asks.extend(a);
        if c {
            cancelled = true;
            break;
        }
    }

    // -- Gate phase (sc-gate-dl CLI; unmetered, after the SC jobs) ------------
    if !cancelled && !split.gate.is_empty() {
        let (gf, g_cancelled) = run_gate_jobs(&scfg, &split.gate, ctl, &tx);
        failed.extend(gf);
        if g_cancelled {
            cancelled = true;
        }
    }

    // -- Beatport phase (skipped only when the SC phase cancelled) ------------
    if !cancelled && !split.bp.is_empty() {
        let (bf, bp_cancelled) = run_bp_jobs(&scfg, &split.bp, ctl, &tx);
        failed.extend(bf);
        if bp_cancelled {
            cancelled = true;
        }
    }

    let result = RunResult {
        cancelled,
        failed,
        asks,
        bp_quota: scfg.bp_quota.clone(),
    };
    let _ = tx.send(RunMsg::Finished(result.clone()));
    result
}

/// pyw `_confirm_plan`'s grouping: Skip/Wait rows are counted only, BP rows
/// go to their (folder, archive) batch unless weak-rejected (unchecked in
/// the confirm dialog) - then they fall back to their SoundCloud url. SC
/// rows always join an SC job (pyw's `else` arm). Insertion order preserved.
fn split_jobs(cfg: &Config, routed: &[Routed], conf: &[bool]) -> SplitOut {
    let mut sc: Vec<(String, Option<PathBuf>, Vec<Routed>)> = Vec::new();
    let mut bp: Vec<(String, Option<PathBuf>, Vec<Routed>)> = Vec::new();
    let mut gate: Vec<(String, Option<PathBuf>, Vec<Routed>)> = Vec::new();
    let (mut n_skip, mut n_wait) = (0usize, 0usize);
    for (r, c) in routed.iter().zip(conf.iter()) {
        let folder = if r.entry.sub.is_empty() {
            cfg.save_to.clone()
        } else {
            r.entry.sub.clone()
        };
        let arch = r.entry.arch.clone();
        match r.source {
            Source::Skip => n_skip += 1,
            Source::Wait => n_wait += 1,
            Source::Sc => push_job(&mut sc, folder, arch, r),
            Source::ScGate => push_job(&mut gate, folder, arch, r),
            Source::BpFlac | Source::BpAac => {
                let weak_rejected = !c;
                if weak_rejected {
                    push_job(&mut sc, folder, arch, r);
                } else {
                    push_job(&mut bp, folder, arch, r);
                }
            }
        }
    }
    SplitOut {
        sc: sc
            .into_iter()
            .map(|(folder, arch, entries)| ScJob {
                folder,
                arch,
                entries,
            })
            .collect(),
        gate: gate
            .into_iter()
            .map(|(folder, arch, entries)| ScJob {
                folder,
                arch,
                entries,
            })
            .collect(),
        bp: bp
            .into_iter()
            .map(|(folder, arch, rows)| BpJob {
                folder,
                arch,
                rows,
            })
            .collect(),
        n_skip,
        n_wait,
    }
}

struct SplitOut {
    sc: Vec<ScJob>,
    gate: Vec<ScJob>,
    bp: Vec<BpJob>,
    n_skip: usize,
    n_wait: usize,
}

fn push_job(
    list: &mut Vec<(String, Option<PathBuf>, Vec<Routed>)>,
    folder: String,
    arch: Option<PathBuf>,
    r: &Routed,
) {
    for (f, a, v) in list.iter_mut() {
        if *f == folder && *a == arch {
            v.push(r.clone());
            return;
        }
    }
    list.push((folder, arch, vec![r.clone()]));
}

// ---------------------------------------------------------------------------
// Gate jobs (sc-gate-dl CLI)
// ---------------------------------------------------------------------------

/// One gate folder job: every gate row sharing (folder, archive), delivered
/// by ONE CLI invocation - the fork walks each gate and writes the SC
/// original into the folder. The gate rows carry no SC track id (no
/// resolve), so the archive write is the SC worker's id-None skip; a
/// re-paste re-walks the gate. Returns (failed, cancelled).
fn run_gate_jobs(
    cfg: &Config,
    jobs: &[ScJob],
    ctl: &RunCtl,
    tx: &Sender<RunMsg>,
) -> (Vec<FailedItem>, bool) {
    let mut failed: Vec<FailedItem> = Vec::new();
    let mut cancelled = false;
    for job in jobs {
        let folder = PathBuf::from(&job.folder);
        let _ = fs::create_dir_all(&folder);
        let n = job.entries.len();
        let _ = tx.send(RunMsg::Log(format!(
            "Gate: {n} gated track{} -> {} (sc-gate-dl)",
            if n == 1 { "" } else { "s" },
            job.folder
        )));
        let urls: Vec<String> = job
            .entries
            .iter()
            .map(|r| r.entry.url.clone())
            .collect();
        let out = match crate::sc_gate::run_gate_batch(cfg, &urls, &folder, &ctl.cancel) {
            Ok(o) => o,
            Err(e) => {
                let _ = tx.send(RunMsg::Log(format!("gate: {e}")));
                for r in &job.entries {
                    failed.push(FailedItem {
                        url: r.entry.url.clone(),
                        routed: Some(r.clone()),
                    });
                }
                continue;
            }
        };
        for w in &out.warnings {
            let _ = tx.send(RunMsg::Log(format!("gate warn: {w}")));
        }
        if let Some(e) = &out.envelope_error {
            let _ = tx.send(RunMsg::Log(format!("gate: CLI error - {e}")));
        }
        let downloaded: BTreeSet<String> = out
            .tracks
            .iter()
            .filter(|t| t.status == "downloaded")
            .map(|t| t.url.clone())
            .collect();
        for (i, t) in out.tracks.iter().enumerate() {
            let frac = (i + 1) as f64 / n.max(1) as f64;
            let prov = t.provider.as_deref().unwrap_or("?");
            if t.status == "downloaded" {
                let title = t.title.as_deref().unwrap_or(t.url.as_str()).to_string();
                let _ = tx.send(RunMsg::Log(format!("gate ok [{prov}]: {title}")));
                let _ = tx.send(RunMsg::Progress { title, frac });
            } else {
                // "planned" is the dry-run artifact - with our flags it only
                // appears on a hole, so it fails like any other.
                let why = if t.status == "planned" {
                    "planned, not fetched".to_string()
                } else {
                    t.error
                        .clone()
                        .unwrap_or_else(|| "no error detail".into())
                };
                let _ = tx.send(RunMsg::Log(format!(
                    "gate failed [{prov}]: {} - {why}",
                    t.url
                )));
            }
        }
        // entries the envelope never answered (killed mid-batch) fail too.
        for r in &job.entries {
            if downloaded.contains(&r.entry.url) {
                continue;
            }
            if !out.tracks.iter().any(|t| t.url == r.entry.url) {
                let _ = tx.send(RunMsg::Log(format!(
                    "gate failed: {} - no result",
                    r.entry.url
                )));
            }
            failed.push(FailedItem {
                url: r.entry.url.clone(),
                routed: Some(r.clone()),
            });
        }
        match out.outcome {
            crate::sc_gate::GateOutcome::Cancelled => cancelled = true,
            crate::sc_gate::GateOutcome::Timeout => {
                let _ = tx.send(RunMsg::Log(format!(
                    "gate: per-track budget ran out after {}s - tree killed",
                    out.seconds
                )));
            }
            crate::sc_gate::GateOutcome::Done => {
                let _ = tx.send(RunMsg::Log(format!(
                    "gate: {} of {n} delivered in {}s",
                    downloaded.len(),
                    out.seconds
                )));
            }
            crate::sc_gate::GateOutcome::Spawn => {} // the Err path already logged
        }
        if !out.stderr_tail.trim().is_empty() && out.failed_count() > 0 {
            let _ = tx.send(RunMsg::Log(format!(
                "gate stderr: {}",
                out.stderr_tail.trim()
            )));
        }
    }
    (failed, cancelled)
}

// ---------------------------------------------------------------------------
// SoundCloud job
// ---------------------------------------------------------------------------

/// pyw's SC worker loop for one playlist job. Returns
/// (cancelled, failed, uncensor asks).
#[allow(clippy::too_many_arguments)]
fn run_sc_job(
    cfg: &Config,
    ytdlp: &Path,
    ffmpeg: Option<&Path>,
    job: &ScJob,
    no_clean: &[String],
    ctl: &RunCtl,
    tx: &Sender<RunMsg>,
) -> (bool, Vec<FailedItem>, Vec<AskItem>) {
    let folder = PathBuf::from(&job.folder);
    let _ = fs::create_dir_all(&folder);
    let opts = yt_opts(cfg, ffmpeg, &folder, job.arch.as_deref(), "sc");
    let redo = cfg.beatport_redo_flac;
    let send = |s: &str| {
        let _ = tx.send(RunMsg::Log(s.to_string()));
    };
    if redo && job.arch.is_some() {
        send("Beatport redo: archive + on-disk skips bypassed - this run re-downloads the playlist fresh.");
    }
    let mut arch_ids: BTreeSet<String> = match &job.arch {
        Some(a) => load_ids(a),
        None => BTreeSet::new(),
    };
    // pyw: stems only when the playlist has an archive (the on-disk check
    // exists to protect archive-seen tracks).
    let stems: BTreeMap<String, String> = if job.arch.is_some() {
        folder_stems(&folder)
    } else {
        BTreeMap::new()
    };
    let before = snapshot_files(&folder);
    let run_start = SystemTime::now();

    // -- DRM/preview YouTube retry worker (pyw's _yt_worker thread) ----------
    let (yrx, yrx_rx) = mpsc::channel::<Option<Routed>>();
    let (yfx, yfx_rx) = mpsc::channel::<FailedItem>();
    let wexe = ytdlp.to_path_buf();
    let wcfg = cfg.clone();
    // The retry worker downloads from YouTube: under "auto" the format
    // flips to m4a (the SC job's own opts keep the SoundCloud original),
    // so the worker gets yt-flavoured opts; every other format builds
    // identical args either way.
    let wopts = yt_opts(&wcfg, ffmpeg, &folder, job.arch.as_deref(), "yt");
    let wbefore = before.clone();
    let wtx = tx.clone();
    let wcancel = ctl.cancel.clone();
    let wpaused = ctl.paused.clone();
    let worker = std::thread::spawn(move || {
        while let Ok(item) = yrx_rx.recv() {
            let Some(r) = item else { break }; // sentinel
            if wcancel.load(Ordering::Relaxed) {
                continue;
            }
            wait_pause(&wpaused, &wcancel);
            let meta = sc_meta_of(&r);
            let reason = if r.entry.drm {
                "DRM-protected on SoundCloud"
            } else {
                "SoundCloud Go+ track - only a 30-second preview is available"
            };
            let mut logf = |s: &str| {
                let _ = wtx.send(RunMsg::Log(s.to_string()));
            };
            let outcome = yt_retry(&wexe, &wcfg, &wopts, &meta, reason, &wbefore, &wcancel, &mut logf);
            match outcome {
                YtOutcome::Failed { .. } | YtOutcome::NoMatch { .. } => {
                    let _ = yfx.send(FailedItem {
                        url: r.entry.url.clone(),
                        routed: Some(r),
                    });
                }
                YtOutcome::Cancelled => break,
                _ => {}
            }
        }
    });

    // -- the entry loop -------------------------------------------------------
    let mut failed: Vec<FailedItem> = Vec::new();
    let mut arch_skipped = 0usize;
    let mut first_sc = true; // no throttle before the very first track
    let mut rng = Rng::new();
    let mut cancelled = false;
    let mut mid_cancel = false;
    let total = job.entries.len() as f64;
    let mut done = 0usize;

    for r in &job.entries {
        if ctl.cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        wait_pause(&ctl.paused, &ctl.cancel);
        // api-v2 form: yt-dlp's watch-URL resolve path 404s on SC's
        // /resolve for tracks/ URLs (see yt_watch_url).
        let url = crate::download_yt::yt_watch_url(&r.entry.url);
        send(&format!(">> {url}"));

        // DRM / Go+ entry: straight to the YouTube worker (no throttle, no
        // skips) — the SC side can only serve a 30s preview.
        if r.entry.drm || r.entry.go_plus {
            let _ = yrx.send(Some(r.clone()));
            done += 1;
            let _ = tx.send(RunMsg::Progress {
                title: entry_label(r),
                frac: done as f64 / total,
            });
            continue;
        }

        // Archive + on-disk skip branches (bypassed entirely by a redo).
        let mut title = r.entry.title.clone();
        if title.is_empty() && url.contains("soundcloud.com") {
            // Flat entries carry no title; resolve it so the on-disk check
            // can work without downloading.
            let sc = ScClient::new();
            let m = sc.track_meta(&url);
            title = m.title.clone();
        }
        let label = if title.is_empty() {
            url.clone()
        } else {
            title.clone()
        };
        if job.arch.is_some() && !redo {
            let aid = r
                .entry
                .id
                .as_deref()
                .and_then(|id| archive_id_for(&url, id));
            let archived = aid
                .as_ref()
                .is_some_and(|a| arch_ids.contains(a));
            let (kind, fname) =
                disk_match(&stems, &title, r.entry.duration, Some(&folder), cfg.duration_tol_s);
            if !kind.is_empty() {
                if archived {
                    if kind != "near" {
                        // Plain archive skip: no per-track line - one summary
                        // line closes the job.
                        arch_skipped += 1;
                        continue;
                    }
                    send(&format!(
                        "Skipped (in playlist archive - similar file on disk): \"{label}\" - on disk as \"{fname}\""
                    ));
                    continue;
                }
                let near = if kind == "near" { " - similar file" } else { "" };
                let tail = if kind == "near" {
                    format!(" - on disk as \"{fname}\"")
                } else {
                    String::new()
                };
                send(&format!("Skipped (already on disk{near}): \"{label}\"{tail}"));
                continue;
            }
            if archived {
                if title.is_empty() {
                    // Both lookups failed: the on-disk check can't run. The
                    // track IS archived - never re-download on a guess.
                    send(&format!(
                        "Skipped (title lookup failed - already in archive): \"{label}\""
                    ));
                    continue;
                }
                // Archived, but the file is gone: drop the archive line so
                // the track downloads again.
                if let (Some(ap), Some(a)) = (&job.arch, aid.as_ref())
                    && drop_line(ap, a) {
                        arch_ids.remove(a);
                    }
                send(&format!("Re-downloading (file was deleted): \"{label}\""));
            }
        }

        // Throttle between tracks (not before the first one that downloads).
        if opts.throttle && !first_sc {
            let (mut lo, mut hi) = (opts.throttle_min, opts.throttle_max);
            if hi < lo {
                std::mem::swap(&mut lo, &mut hi);
            }
            sleep_run(
                Duration::from_secs_f64(rng.uniform(lo, hi)),
                &ctl.cancel,
                &ctl.paused,
            );
        }
        first_sc = false;

        // The download itself (403/429 backoff inside).
        let dl = download_sc_entry(ytdlp, &opts, &url, ctl, &mut |s| {
            let _ = tx.send(RunMsg::Log(s.to_string()));
        });
        match dl {
            Ok(()) => {
                if let (Some(ap), Some(id)) = (&job.arch, r.entry.id.as_deref())
                    && let Some(a) = archive_id_for(&url, id) {
                        append_line(ap, &a);
                        arch_ids.insert(a);
                    }
                done += 1;
                let _ = tx.send(RunMsg::Progress {
                    title: entry_label(r),
                    frac: done as f64 / total,
                });
            }
            Err(e) => {
                if ctl.cancel.load(Ordering::Relaxed) {
                    // Cancelled mid-download: the child was killed, the error
                    // text is the kill tail. Interrupted tidy, no full pass.
                    send("Cancelled.");
                    mid_cancel = true;
                    break;
                }
                let le = e.to_lowercase();
                if cfg.retry_drm_youtube
                    && (le.contains("drm") || le.contains("requested format is not available"))
                {
                    let _ = yrx.send(Some(r.clone()));
                } else {
                    failed.push(FailedItem {
                        url: url.clone(),
                        routed: Some(r.clone()),
                    });
                    send(&format!("{url}: {e}"));
                }
                done += 1;
                let _ = tx.send(RunMsg::Progress {
                    title: entry_label(r),
                    frac: done as f64 / total,
                });
            }
        }
    }
    if arch_skipped > 0 {
        send(&format!(
            "{arch_skipped} track(s) skipped - already in playlist archive."
        ));
    }

    // -- worker join -----------------------------------------------------------
    let _ = yrx.send(None);
    let _ = worker.join();
    let mut yfail: Vec<FailedItem> = Vec::new();
    while let Ok(f) = yfx_rx.try_recv() {
        yfail.push(f);
    }

    // -- tidy tails -------------------------------------------------------------
    if mid_cancel {
        // pyw's finally: the SC tidy block is skipped, but the YouTube worker
        // may already have landed files - tidy those too.
        tidy_interrupted(&before, &folder, &mut |s| {
            let _ = tx.send(RunMsg::Log(s.to_string()));
        });
        failed.extend(yfail);
        return (true, failed, Vec::new());
    }
    if cancelled {
        send("Cancelled - remaining tracks skipped.");
    }
    let excl: BTreeSet<String> = no_clean.iter().cloned().collect();
    let sum = tidy_run(&before, run_start, &folder, cfg, &excl, &mut |s| {
        let _ = tx.send(RunMsg::Log(s.to_string()));
    });
    failed.extend(yfail);
    (cancelled, failed, sum.asks)
}

/// The progress strip's title for one SC entry.
fn entry_label(r: &Routed) -> String {
    if r.entry.title.is_empty() {
        r.entry.url.clone()
    } else {
        r.entry.title.clone()
    }
}

/// pyw `sc_entry_meta`'s ScMeta for the retry worker - everything the plan
/// already resolved rides through; `reason` is the trigger text.
fn sc_meta_of(r: &Routed) -> ScMeta {
    ScMeta {
        id: r.entry.id.clone(),
        title: r.entry.title.clone(),
        author: r.entry.author.clone(),
        duration_s: r.entry.duration,
        artist: r.entry.artist.clone(),
        isrc: r.entry.isrc.clone(),
        year: r.entry.date.get(..4).unwrap_or_default().to_string(),
        date: r.entry.date.clone(),
        go_plus: r.entry.go_plus,
        permalink: Some(r.entry.url.clone()),
        artwork_url: r.entry.artwork_url.clone(),
    }
}

/// pyw `_download_sc`: the 403/429 backoff wrapper (4 attempts, 10s x the
/// attempt number between them) around one `yt-dlp` child.
fn download_sc_entry(
    exe: &Path,
    opts: &YtOpts,
    url: &str,
    ctl: &RunCtl,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let attempts = if opts.rl_retry { 4 } else { 1 };
    let mut last = String::new();
    for attempt in 1..=attempts {
        match run_download(exe, opts, url, &ctl.cancel, log) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if ctl.cancel.load(Ordering::Relaxed) {
                    return Err(e);
                }
                last = e;
                if attempt < attempts && is_rate_limited(&last) {
                    sleep_run(
                        Duration::from_secs(10 * attempt as u64),
                        &ctl.cancel,
                        &ctl.paused,
                    );
                    continue;
                }
                break;
            }
        }
    }
    Err(last)
}

fn is_rate_limited(e: &str) -> bool {
    let l = e.to_lowercase();
    l.contains("403")
        || l.contains("429")
        || l.contains("too many requests")
        || l.contains("rate-limit")
        || l.contains("rate limit")
}

// ---------------------------------------------------------------------------
// Beatport phase
// ---------------------------------------------------------------------------

/// pyw `_bp_worker`: the BP batches after the SC jobs. Returns (failed,
/// cancelled). The PRO quota halt stops the whole phase; the tail tidies
/// every file this phase wrote, once.
fn run_bp_jobs(
    cfg: &Config,
    jobs: &[BpJob],
    ctl: &RunCtl,
    tx: &Sender<RunMsg>,
) -> (Vec<FailedItem>, bool) {
    let total = jobs.iter().map(|j| j.rows.len()).sum::<usize>();
    let mut send = |s: &str| {
        let _ = tx.send(RunMsg::Log(s.to_string()));
    };
    let mut lanes = resolve_lanes(cfg);
    let stream_s = if lanes.stream.is_some() {
        "ok".to_string()
    } else {
        lane_note(&lanes, "stream").unwrap_or_else(|| "no token cache".to_string())
    };
    send(&format!(
        "Beatport phase: {total} track(s) - lanes: stream={stream_s} pro=ok"
    ));

    let mut failed: Vec<FailedItem> = Vec::new();
    let mut written: Vec<PathBuf> = Vec::new();
    let mut done_n = 0usize;
    let mut cancelled = false;
    'jobs: for job in jobs {
        let folder = PathBuf::from(&job.folder);
        let _ = fs::create_dir_all(&folder);
        // pyw's "no existing file matched" line needs the folder's stems.
        let job_has_files = !folder_stems(&folder).is_empty();
        for r in &job.rows {
            if ctl.cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break 'jobs;
            }
            done_n += 1;
            let row = r.chosen.clone().unwrap_or_default();
            let tid = row.id.clone().unwrap_or_default();
            let lane = r.lane.clone().unwrap_or_else(|| "auto".to_string());
            let want_flac = r.source == Source::BpFlac;
            let mut title = row.title.clone();
            if title.is_empty() {
                title = r.entry.title.clone();
            }
            if title.is_empty() {
                title = "?".to_string();
            }
            let want_fmt = if want_flac { "FLAC" } else { "AAC_256" };

            // -- redo ladder (pyw _bp_worker 10900-10960) ----------------------
            let mut force = false;
            let mut old_hit: Option<(PathBuf, String)> = None;
            if cfg.beatport_redo_flac {
                let mut pairs = vec![(row.artist.clone(), row.title.clone())];
                if !row.mix_name.is_empty()
                    && !row.title.to_lowercase().contains(&row.mix_name.to_lowercase())
                {
                    pairs.push((
                        row.artist.clone(),
                        format!("{} ({})", row.title, row.mix_name),
                    ));
                }
                old_hit = redo_find_existing(&folder, &pairs)
                    .or_else(|| redo_engine_hit(&folder, &row.artist, &row.title, &row.mix_name));
                if let Some((_, old_ext)) = &old_hit {
                    if redo_keeps_existing(old_ext, want_flac) {
                        send(&format!(
                            "already {} on disk, left alone.",
                            old_ext.to_uppercase()
                        ));
                        let _ = tx.send(RunMsg::Progress {
                            title: title.clone(),
                            frac: done_n as f64 / total as f64,
                        });
                        continue;
                    }
                    force = true;
                    send(&format!(
                        "redo: FILE on disk, re-downloading as {}.",
                        if want_flac { "FLAC" } else { "AAC 256" }
                    ));
                } else if job_has_files {
                    send("no existing file matched; downloaded fresh.");
                }
            }

            if tid.is_empty() {
                failed.push(FailedItem {
                    url: row
                        .stream_url
                        .clone()
                        .unwrap_or_else(|| r.entry.url.clone()),
                    routed: Some(r.clone()),
                });
                send(&format!(
                    "BP failed [{done_n}/{total}] {title} - error: no track id on the planned row"
                ));
                continue;
            }

            // -- meta + track payloads (pyw's meta dict build) ------------------
            let meta = json!({
                "name": row.title,
                "artists": [{ "name": row.artist }],
                "mix_name": row.mix_name,
                "slug": "",
                "image": row.artwork_url.clone().unwrap_or_default(),
                "publish_date": row.year.clone(),
                "release": { "label": { "name": row.label.clone() }, "name": row.album.clone() },
                "genre": { "name": row.genre.clone() },
                "key": if row.key.is_empty() { Value::Null } else { json!({ "name": row.key }) },
                "bpm": row.bpm,
                "isrc": row.isrc,
            });
            let track = json!({
                "id": tid,
                "title": row.title,
                "artist": row.artist,
                "mix_name": row.mix_name,
            });
            let use_pro = lane == "pro" || (lane != "stream" && lanes.stream.is_none());

            let prog_tx = tx.clone();
            let prog_title = title.clone();
            let mut on_pr = move |done_b: u64, tot: Option<u64>| {
                let frac = tot
                    .filter(|t| *t > 0)
                    .map(|t| (done_b as f64 / t as f64).min(1.0))
                    .unwrap_or(0.0);
                let _ = prog_tx.send(RunMsg::Progress {
                    title: prog_title.clone(),
                    frac,
                });
            };
            let mut eng_log = |s: String| {
                let _ = tx.send(RunMsg::Log(s));
            };

            let res: Result<(PathBuf, bool, String), DlError> = if use_pro {
                pro_download_track(
                    &lanes.pro,
                    &track,
                    &folder,
                    want_fmt,
                    r.strict,
                    force,
                    &mut on_pr,
                    &mut eng_log,
                )
                .map(|pr| {
                    (
                        pr.path,
                        pr.skipped,
                        pr.format_served.unwrap_or_else(|| "?".to_string()),
                    )
                })
            } else {
                match lanes.stream.as_mut() {
                    Some(sc) => stream_download_track(
                        sc,
                        &tid,
                        &folder,
                        if want_flac { "lossless" } else { "high" },
                        Some(&meta),
                        false,
                        force,
                        &mut on_pr,
                        &mut eng_log,
                    )
                    .map(|sr| (sr.path, sr.skipped, sr.quality_served.clone())),
                    None => Err(DlError::Msg(
                        "stream lane requested but no stream token resolved".to_string(),
                    )),
                }
            };

            match res {
                Err(DlError::Quota(msg)) => {
                    send(&format!(
                        "PRO quota exceeded ({}) - the rest of this Beatport batch stops; re-plan after the 24 h window or switch the FLAC overflow.",
                        msg.chars().take(160).collect::<String>()
                    ));
                    break 'jobs;
                }
                Err(DlError::Msg(msg)) => {
                    failed.push(FailedItem {
                        url: row
                            .stream_url
                            .clone()
                            .unwrap_or_else(|| r.entry.url.clone()),
                        routed: Some(r.clone()),
                    });
                    send(&format!(
                        "BP failed [{done_n}/{total}] {title} - error: {}",
                        msg.chars().take(200).collect::<String>()
                    ));
                }
                Ok((path, skipped, served)) => {
                    if skipped {
                        send("already on disk, skipped.");
                    } else {
                        written.push(path.clone());
                        // Redo: the old file moves to _replaced\ so the fresh
                        // download owns the canonical name.
                        if let Some((old, _)) = &old_hit {
                            move_to_replaced(&folder, old, &mut send);
                        }
                        let base = path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| path.display().to_string());
                        send(&format!("BP [{done_n}/{total}] {title} - {served} => {base}"));
                        // The BP row's SC id joins the archive.
                        if let (Some(ap), Some(id)) = (&job.arch, r.entry.id.as_deref()) {
                            append_line(ap, &format!("soundcloud {id}"));
                        }
                    }
                }
            }
            let _ = tx.send(RunMsg::Progress {
                title: title.clone(),
                frac: done_n as f64 / total as f64,
            });
        }
    }

    // -- Beatport tag tail (pyw 11060-11080) -----------------------------------
    if !written.is_empty() {
        let n = tidy_tags(&written);
        if n > 0 {
            send(&format!(
                "Cleaned {n} Beatport file(s): removed playlist-creator, source-URL and playlist-title album tags."
            ));
        }
        let (na, _) = fix_artist_tags(&written, false);
        if na > 0 {
            send(&format!(
                "Corrected the artist credit on {na} Beatport file(s) from the filename's artist list."
            ));
        }
    }
    (failed, cancelled)
}

fn lane_note(lanes: &LaneClients, key: &str) -> Option<String> {
    lanes
        .notes
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.clone())
}

/// pyw's redo move: old file => `<folder>\_replaced\<name>`, collision =>
/// `<stem>_<epoch><ext>`. An OSError keeps the old file in place.
fn move_to_replaced(folder: &Path, old: &Path, send: &mut dyn FnMut(&str)) {
    let dir = folder.join("_replaced");
    let name = old
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "old-file".to_string());
    let mut dest = dir.join(&name);
    if dest.exists() {
        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let stem = old
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "old".to_string());
        let ext = old
            .extension()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_default();
        dest = dir.join(if ext.is_empty() {
            format!("{stem}_{epoch}")
        } else {
            format!("{stem}_{epoch}.{ext}")
        });
    }
    let moved = fs::create_dir_all(&dir)
        .and_then(|_| fs::rename(old, &dest))
        .map(|_| ());
    match moved {
        Ok(()) => {
            let dn = dest
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            send(&format!("Redo: {name} => _replaced\\{dn}"));
        }
        Err(exc) => send(&format!(
            "Redo move failed ({}: {exc}) - old file kept in place.",
            io_kind_name(&exc)
        )),
    }
}

fn io_kind_name(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::PermissionDenied => "PermissionError",
        K::NotFound => "FileNotFoundError",
        _ => "OSError",
    }
}

// ---------------------------------------------------------------------------
// Sleeps (pyw _sleep 1640-1657 / _wait_pause 1659-1665)
// ---------------------------------------------------------------------------

/// pyw `_sleep`: a countdown that freezes while paused and yields to cancel.
fn sleep_run(d: Duration, cancel: &AtomicBool, paused: &AtomicBool) {
    let tick = Duration::from_millis(200);
    let mut left = d;
    while !left.is_zero() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if paused.load(Ordering::Relaxed) {
            std::thread::sleep(tick.min(left));
            continue;
        }
        let step = tick.min(left);
        std::thread::sleep(step);
        left -= step;
    }
}

/// pyw `_wait_pause`: hold between tracks while paused; cancel wins.
fn wait_pause(paused: &AtomicBool, cancel: &AtomicBool) {
    while paused.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(200));
    }
}

// ---------------------------------------------------------------------------
// Rng (pyw's random.uniform for the throttle)
// ---------------------------------------------------------------------------

/// xorshift64* - no rand dependency for one uniform draw per track.
struct Rng(u64);

impl Rng {
    fn new() -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x2545F4914F6CDD1D);
        Rng(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }

    fn uniform(&mut self, lo: f64, hi: f64) -> f64 {
        if hi <= lo {
            return lo;
        }
        lo + (self.next_u64() as f64 / u64::MAX as f64) * (hi - lo)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ScEntry;

    fn routed(source: Source, sub: &str, arch: Option<&str>, pending: bool) -> Routed {
        Routed {
            idx: "0".into(),
            entry: ScEntry {
                title: "T".into(),
                url: format!("https://soundcloud.com/a/{sub}-{source:?}"),
                sub: sub.to_string(),
                arch: arch.map(PathBuf::from),
                ..Default::default()
            },
            source,
            format: "best".into(),
            tier: None,
            reason: String::new(),
            quota_cost: Quota { flac: 1, aac: 0 },
            lane: None,
            query: None,
            n_candidates: 0,
            chosen: None,
            gates: None,
            day: 0,
            pending_confirm: pending,
            sc_yt_expected: false,
            strict: false,
        }
    }

    #[test]
    fn split_groups_by_folder_archive() {
        let cfg = Config::default();
        let routed = vec![
            routed(Source::Sc, "PL A", Some("a.txt"), false),
            routed(Source::Sc, "PL A", Some("a.txt"), false),
            routed(Source::BpFlac, "PL A", Some("a.txt"), true),
            routed(Source::BpAac, "PL B", None, true),
            routed(Source::Skip, "PL A", Some("a.txt"), false),
            routed(Source::Sc, "", None, false),
        ];
        let conf = vec![true, true, true, true, true, true];
        let s = split_jobs(&cfg, &routed, &conf);
        assert_eq!(s.n_skip, 1);
        assert_eq!(s.n_wait, 0);
        // PL A: 2 SC + 1 flat SC = one job of 2; PL B flat SC joins it? no -
        // PL B's SC row has sub "" -> separate job.
        let sc_entries: usize = s.sc.iter().map(|j| j.entries.len()).sum();
        assert_eq!(sc_entries, 3);
        assert_eq!(s.bp.len(), 2);
        assert_eq!(s.bp.iter().map(|j| j.rows.len()).sum::<usize>(), 2);
    }

    #[test]
    fn weak_rejected_bp_falls_back_to_sc() {
        let cfg = Config::default();
        let routed = vec![
            routed(Source::BpFlac, "PL A", None, true),
            routed(Source::Sc, "PL A", None, false),
        ];
        let conf = vec![false, true]; // BP row unchecked -> weak-rejected
        let s = split_jobs(&cfg, &routed, &conf);
        assert!(s.bp.is_empty());
        assert_eq!(s.sc.iter().map(|j| j.entries.len()).sum::<usize>(), 2);
    }

    #[test]
    fn rate_limit_classifier() {
        assert!(is_rate_limited("ERROR: unable to download - HTTP 429"));
        assert!(is_rate_limited("Too Many Requests"));
        assert!(is_rate_limited("soundcloud: rate-limit hit"));
        assert!(!is_rate_limited("ERROR: DRM-protected track"));
        assert!(!is_rate_limited("requested format is not available"));
    }

    #[test]
    fn rng_uniform_stays_in_range() {
        let mut rng = Rng::new();
        for _ in 0..1000 {
            let v = rng.uniform(3.5, 9.0);
            assert!((3.5..=9.0).contains(&v));
        }
        assert_eq!(rng.uniform(5.0, 5.0), 5.0);
    }
}