//! matcher.rs — the worker thread behind the plan.
//!
//! Pasted links in, routed plan out. The pyw ran one cascade: yt-dlp flat
//! extraction for every URL, `router_entry_for` resolving the SC rows
//! through api-v2 (oEmbed fallback), then `source_router.plan_rows`
//! (search + gate + route per entry). The rewrite keeps the same shape
//! (phase 3c restored the flat-extract step for every URL):
//!
//! * Every link → `yt-dlp --flat-playlist -J`; N>1 entries means a
//!   playlist: each entry becomes its own routed row stamped with the
//!   playlist's sub-folder + archive.txt (pyw `_plan_worker` L7918-7935).
//! * SoundCloud entry → [`ScClient::track_meta`] (api-v2 resolve with the
//!   oEmbed fallback — the pyw's `sc_track_meta` + publisher-metadata
//!   path); the flat title survives a resolve miss.
//! * Beatport / YouTube entry → the flat title drives the search; a
//!   standalone link resolves through `yt-dlp -J` when the flat pass
//!   yielded nothing.
//!
//! Then per entry: [`bp_client::match_entry`] (search + gate, lane order
//! per §5.1, bare-title retry, cache) and [`routing::route_one`] (tier →
//! source/format/quota, the weak-confirm and edit-mismatch rules), and
//! [`Plan::build`] folds the routed rows into table rows + the document
//! (dup probe included). Events ride back on the channel; the UI appends
//! them to the log strip and swaps the plan in.
//!
//! Phase 2 stops here: no preview-confirm popup (weak rows route on the
//! auto_weak flag like the pyw's F4 path), no downloads, no archive
//! writes — the dup probe reads the folder only.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;

use serde_json::{json, Value};

use crate::bp_client::{self, BpCache};
use crate::config::Config;
use crate::download::FailedItem;
use crate::links::{LinkKind, ParsedLink};
use crate::library::{self, LibraryHit};
use crate::model::ScEntry;
use crate::plan::{self, Plan};
use crate::routing::{self, Policy, Quota, Routed, Source};
use crate::sc_client::ScClient;
use crate::tools;

/// What the worker sends back: the finished plan, the routed rows it was
/// built from (the compare strip and the summary read these later), and
/// the log lines in order.
pub struct Batch {
    pub plan: Plan,
    pub routed: Vec<Routed>,
    pub events: Vec<(String, String)>,
    /// Post-route quota counter (the stamped base + this plan's
    /// consumption) - pyw's `meta["quota_used"]`: the confirm stamp and
    /// the retry's metering both ride these numbers.
    pub quota: Quota,
}

// --------------------------------------------------------------------------
// yt-dlp metadata
// --------------------------------------------------------------------------

/// pyw `_zen_profile_dir` + ZEN_PROFILE_CANDIDATES (L1048/L5945): the
/// first known Zen install root whose tree holds a cookies.sqlite. pyw
/// persisted the resolved root in cfg; bpdl re-probes (same answer, no
/// save path to drive).
pub fn zen_profile_root() -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in ["APPDATA", "LOCALAPPDATA"] {
        if let Ok(v) = std::env::var(var) {
            roots.push(PathBuf::from(v).join("Zen"));
        }
    }
    if let Ok(v) = std::env::var("LOCALAPPDATA") {
        roots.push(PathBuf::from(v).join("Programs").join("Zen"));
    }
    if let Ok(v) = std::env::var("ProgramFiles") {
        roots.push(PathBuf::from(v).join("Zen Browser"));
    }
    roots.into_iter().filter(|r| r.is_dir()).find(|r| holds_cookies_sqlite(r))
}

fn holds_cookies_sqlite(root: &Path) -> bool {
    if root.join("cookies.sqlite").is_file() {
        return true;
    }
    let Ok(rd) = std::fs::read_dir(root) else {
        return false;
    };
    rd.filter_map(|e| e.ok()).any(|e| {
        let p = e.path();
        if !p.is_dir() {
            return false;
        }
        if p.join("cookies.sqlite").is_file() {
            return true; // pyw glob root/*/cookies.sqlite
        }
        p.file_name().is_some_and(|n| n == "Profiles")
            && std::fs::read_dir(&p)
                .map(|rd2| {
                    rd2.filter_map(|e| e.ok())
                        .any(|e2| {
                            e2.path().is_dir() && e2.path().join("cookies.sqlite").is_file()
                        })
                })
                .unwrap_or(false) // pyw glob root/Profiles/*/cookies.sqlite
    })
}

/// pyw build_options cookie trio (L2086-2101): cookie file first, else
/// --cookies-from-browser (Zen has no yt-dlp browser name - route to the
/// Gecko extractor with the profile root, pyw L1048/L5945).
fn cookie_args(cfg: &Config) -> Vec<String> {
    let ck_file = cfg.cookie_file.trim();
    if !ck_file.is_empty() && Path::new(ck_file).is_file() {
        return vec!["--cookies".into(), ck_file.to_string()];
    }
    match cfg.cookie_source.as_str() {
        "zen" => zen_profile_root()
            .map(|root| {
                vec![
                    "--cookies-from-browser".to_string(),
                    format!("firefox:{}", root.display()),
                ]
            })
            .unwrap_or_default(),
        "firefox" | "chrome" | "edge" => {
            vec!["--cookies-from-browser".into(), cfg.cookie_source.clone()]
        }
        _ => Vec::new(), // "file" with no usable cookie_file, or unset
    }
}

/// `yt-dlp -J URL` → (title, duration seconds, id). Never errors: a dead
/// extractor, a missing binary or unparseable output all yield ("", None,
/// "") and the caller routes the entry titleless (the pyw's no-title path).
fn ytdlp_meta(exe: &Path, url: &str, cfg: &Config) -> (String, Option<f64>, String) {
    let empty = (String::new(), None, String::new());
    // pyw _extract_plan_entries (L7975) built the extraction ydl from
    // build_options - cookies included (L2086-2101). A bare -J gets the
    // Beatport WAF's 403 (measured 2027-01-01: every BP track page).
    let mut args: Vec<String> = vec!["-J".into(), "--no-warnings".into()];
    args.extend(cookie_args(cfg));
    args.push(url.to_string());
    let mut cmd = Command::new(exe);
    cmd.args(&args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = match cmd.output() {
        Ok(o) => o,
        Err(_) => return empty,
    };
    if !out.status.success() {
        return empty;
    }
    let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else {
        return empty;
    };
    let title = v
        .get("title")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let dur = v.get("duration").and_then(|d| d.as_f64()).filter(|d| *d > 0.0);
    let id = v.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
    (title, dur, id)
}

// --------------------------------------------------------------------------
// flat extraction (pyw _extract_plan_entries L7975-7983)
// --------------------------------------------------------------------------

/// One flat entry (pyw `Downloader._entries_for` L1701-1706): the url plus
/// whatever the extractor handed over - no duration in pyw's port, kept
/// here because yt-dlp's flat JSON does carry one when it has it.
#[derive(Clone, Debug)]
struct FlatEntry {
    url: String,
    title: Option<String>,
    duration: Option<f64>,
    id: Option<String>,
}

/// A flat-extract result: the playlist title (None for a standalone URL,
/// which pyw's `extract_flat="in_playlist"` fully extracts - no entries
/// key - and which falls through to the per-kind resolve) + the entries.
struct Flat {
    title: Option<String>,
    entries: Vec<FlatEntry>,
}

/// `yt-dlp --flat-playlist -J URL` (pyw opts["extract_flat"] =
/// "in_playlist", L7981). Playlists yield their entries; a single track
/// yields None (the no-entries JSON falls through to the per-kind resolve
/// below); a dead extractor or unparseable output yields None too - the
/// caller routes the link as-is. Pure parse split off for tests.
fn flat_extract(exe: &Path, url: &str, cfg: &Config) -> Option<Flat> {
    let mut args: Vec<String> =
        vec!["-J".into(), "--flat-playlist".into(), "--no-warnings".into()];
    args.extend(cookie_args(cfg));
    args.push(url.to_string());
    let mut cmd = Command::new(exe);
    cmd.args(&args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    parse_flat(&v)
}

fn parse_flat(v: &Value) -> Option<Flat> {
    let arr = v.get("entries").and_then(|e| e.as_array())?;
    let mut entries = Vec::new();
    for e in arr {
        // pyw L1705: `if e and e.get("url")` - url-less entries drop.
        let Some(url) = e.get("url").and_then(|u| u.as_str()) else {
            continue;
        };
        if url.trim().is_empty() {
            continue;
        }
        entries.push(FlatEntry {
            url: url.to_string(),
            title: e
                .get("title")
                .and_then(|t| t.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            duration: e
                .get("duration")
                .and_then(|d| d.as_f64())
                .filter(|d| *d > 0.0),
            id: e
                .get("id")
                .and_then(|i| i.as_str())
                .map(str::to_string),
        });
    }
    if entries.is_empty() {
        return None;
    }
    Some(Flat {
        title: v
            .get("title")
            .and_then(|t| t.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        entries,
    })
}

// --------------------------------------------------------------------------
// playlist folder naming (pyw _playlist_folder_name L7990-8033)
// --------------------------------------------------------------------------

/// pyw `safe_folder_name` (L12364-12366): Windows-illegal chars out, edge
/// spaces/dots trimmed, empty → "Playlist".
fn safe_folder_name(s: &str) -> String {
    let kept: String = s
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect();
    let trimmed = kept.trim_matches(|c| c == ' ' || c == '.');
    if trimmed.is_empty() {
        "Playlist".to_string()
    } else {
        trimmed.to_string()
    }
}

/// pyw `sc_set_slug` (L2637-2646): the last path segment, query/fragment
/// and trailing slash stripped - the folder-name fallback when the set
/// title is missing (oEmbed failure in pyw; no title in the flat JSON here).
fn url_slug(url: &str) -> String {
    let clean = url.split(['?', '#']).next().unwrap_or("").trim_end_matches('/');
    clean.rsplit('/').next().unwrap_or("").trim().to_string()
}

/// pyw dupes in `_playlist_folder_name` (L8012-8015): "name (2)",
/// "name (3)"... until unique within the batch.
fn unique_folder(base: &str, used: &mut BTreeSet<String>) -> String {
    let mut name = base.to_string();
    let mut n = 2u32;
    while used.contains(&name.to_lowercase()) {
        name = format!("{base} ({n})");
        n += 1;
    }
    used.insert(name.to_lowercase());
    name
}

/// One flat entry → a router entry (pyw `router_entry_for` L14108-14161):
/// SC urls enrich through api-v2 and keep the flat title as the resolve-miss
/// fallback; BP/YT urls carry the flat data as-is (the flat title drives
/// the BP search, a YouTube entry carries the sc_yt_expected mark).
fn flat_entry(
    sc: &ScClient,
    fe: &FlatEntry,
    kind: LinkKind,
    sub: &str,
    arch: Option<PathBuf>,
    events: &mut Vec<(String, String)>,
) -> ScEntry {
    // A gate address inside a playlist: no resolve, no search - the CLI
    // walks the gate at download time (defensive: gates are single links,
    // but a flat playlist could in principle carry one).
    if kind == LinkKind::ScGate {
        let provider = crate::sc_gate::gate_provider(&fe.url).unwrap_or("gate");
        events.push(("ok".into(), format!("{} - gated ({provider})", fe.url)));
        return ScEntry {
            title: url_slug(&fe.url),
            url: fe.url.clone(),
            gate: Some(provider.to_string()),
            sub: sub.to_string(),
            arch,
            ..Default::default()
        };
    }
    if fe.url.contains("soundcloud.com") {
        let mut e = sc_entry(sc, &fe.url);
        if e.title.is_empty() {
            // pyw L14128: `if t: ent["title"] = t` - the flat title stays
            // when the resolve misses; only a doubly title-less entry is
            // the DRM/unresolvable case.
            e.title = fe.title.clone().unwrap_or_default();
            if e.title.is_empty() {
                e.drm = true;
                events.push((
                    "warn".into(),
                    format!("{} - unresolved (routes as-is)", fe.url),
                ));
            } else {
                events.push(("ok".into(), format!("{} - {}", fe.url, e.title)));
            }
        }
        e.sub = sub.to_string();
        e.arch = arch;
        return e;
    }
    if fe.title.is_none() {
        events.push((
            "warn".into(),
            format!("{} - no title extracted", fe.url),
        ));
    }
    ScEntry {
        title: fe.title.clone().unwrap_or_default(),
        duration: fe.duration,
        url: fe.url.clone(),
        id: fe.id.clone(),
        drm: kind == LinkKind::YouTube,
        sub: sub.to_string(),
        arch,
        ..Default::default()
    }
}

// --------------------------------------------------------------------------
// the worker
// --------------------------------------------------------------------------

/// pyw `router_entry_for`, SoundCloud arm: api-v2 meta with the author
/// fallback and the DRM/unresolvable mark (an empty title is the no-title
/// signal every router path already handles).
fn sc_entry(sc: &ScClient, url: &str) -> ScEntry {
    let meta = sc.track_meta(url);
    let artist = if meta.artist.is_empty() {
        meta.author.clone()
    } else {
        meta.artist.clone()
    };
    ScEntry {
        title: meta.title,
        artist,
        author: meta.author,
        duration: meta.duration_s,
        isrc: meta.isrc,
        bpm: None,
        url: url.to_string(),
        id: meta.id,
        // pyw: the yt-dlp flat entry carried the drm flag; here a resolve
        // miss IS the DRM/unresolvable case.
        drm: false, // set by the caller when the title stayed empty
        // gate URLs never reach the SC resolve arm (links.rs classifies
        // them ScGate first); the plan stamps `gate` on those entries.
        gate: None,
        // Go+/date/artwork ride the resolve: plan-time SC→YT routing for
        // Go+ tracks, and the identity stamp on the YouTube copy.
        go_plus: meta.go_plus,
        date: meta.date,
        artwork_url: meta.artwork_url,
        // sub/arch are stamped by the caller (run_batch): the flat
        // pasted-URL rule or the playlist sub-folder + its archive.
        sub: String::new(),
        arch: None,
    }
}

/// One batch: resolve every link, search + route every titled entry,
/// build the plan, dump the document. Runs on its own thread; `tx`
/// carries the [`Batch`] back.
pub fn run_batch(cfg: &Config, links: Vec<ParsedLink>, tx: mpsc::Sender<Batch>) {
    let mut events: Vec<(String, String)> = Vec::new();
    let mut entries: Vec<ScEntry> = Vec::new();

    // ---- tool check (pyw startup_tool_check + _plan_worker: EVERY url is
    // flat-extracted, so yt-dlp is wanted for SC links too; a missing
    // binary just degrades to the per-kind resolve below)
    let mut log = |m: &str| events.push(("info".into(), m.to_string()));
    let ytdlp: Option<PathBuf> = match tools::ensure_ytdlp(&mut log) {
        Ok(()) => tools::find_ytdlp(),
        Err(e) => {
            events.push(("warn".into(), format!("yt-dlp: {e}")));
            None
        }
    };

    // ---- resolve every link into entries (pyw `_plan_worker` L7906-7973:
    // flat-extract every URL; a playlist becomes N entries stamped with
    // their sub-folder + archive, everything else lands flat in save-to)
    let sc = ScClient::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    for l in &links {
        // pyw: the extractor is the first stop for every URL (L7918-7935).
        // A playlist is the N>1 result; a single track, a missing yt-dlp
        // or a failed extract all fall through to the per-kind resolve.
        let flat = ytdlp
            .as_deref()
            .and_then(|exe| flat_extract(exe, &l.url, cfg))
            .filter(|f| f.entries.len() > 1);
        if let Some(f) = flat {
            // pyw `_playlist_folder_name`: set title → slug → "Playlist",
            // uniquified; save-to sub-folder (subfolder off → flat root).
            let base = f
                .title
                .as_deref()
                .map(safe_folder_name)
                .filter(|s| s != "Playlist")
                .unwrap_or_else(|| safe_folder_name(&url_slug(&l.url)));
            let sub = if cfg.subfolder_per_playlist {
                Path::new(&cfg.save_to)
                    .join(unique_folder(&base, &mut used_names))
                    .to_string_lossy()
                    .into_owned()
            } else {
                cfg.save_to.clone()
            };
            // pyw L7922: archive.txt inside the playlist's own folder
            // (skip_seen defaults on - the Rust config pins it).
            let arch = Some(Path::new(&sub).join("archive.txt"));
            events.push((
                "ok".into(),
                format!("{} - {} tracks -> {}", l.url, f.entries.len(), sub),
            ));
            for fe in &f.entries {
                entries.push(flat_entry(&sc, fe, l.kind, &sub, arch.clone(), &mut events));
            }
            continue;
        }
        // one entry: pyw's pasted-URL rule (L7929-7931) - save-to root,
        // archive.txt there.
        let sub = cfg.save_to.clone();
        let arch = Some(Path::new(&sub).join("archive.txt"));
        let mut entry = match l.kind {
            LinkKind::ScGate => {
                // A gate address: the title only exists after the CLI walks
                // the gate - the URL slug is the placeholder, the envelope's
                // title replaces it in the finished row. No resolve, no
                // search, no yt-dlp probe.
                let provider = crate::sc_gate::gate_provider(&l.url).unwrap_or("gate");
                events.push(("ok".into(), format!("{} - gated ({provider})", l.url)));
                ScEntry {
                    title: url_slug(&l.url),
                    url: l.url.clone(),
                    gate: Some(provider.to_string()),
                    ..Default::default()
                }
            }
            LinkKind::SoundCloud => {
                let mut e = sc_entry(&sc, &l.url);
                if e.title.is_empty() {
                    e.drm = true;
                    events.push((
                        "warn".into(),
                        format!("{} - unresolved (routes as-is)", l.url),
                    ));
                } else {
                    events.push((
                        "ok".into(),
                        format!(
                            "{}{} - {}",
                            l.url,
                            if e.duration.is_some() {
                                format!("  {}", crate::plan::fmt_dur(e.duration))
                            } else {
                                String::new()
                            },
                            e.title
                        ),
                    ));
                }
                e
            }
            LinkKind::Beatport | LinkKind::YouTube => {
                let Some(exe) = ytdlp.as_deref() else {
                    events.push((
                        "warn".into(),
                        format!("{} - yt-dlp missing, no title", l.url),
                    ));
                    entries.push(ScEntry {
                        url: l.url.clone(),
                        drm: true,
                        sub,
                        arch,
                        ..Default::default()
                    });
                    continue;
                };
                let (title, dur, id) = ytdlp_meta(exe, &l.url, cfg);
                if title.is_empty() {
                    events.push((
                        "warn".into(),
                        format!("{} - no title extracted", l.url),
                    ));
                }
                ScEntry {
                    title,
                    duration: dur,
                    url: l.url.clone(),
                    id: if id.is_empty() { None } else { Some(id) },
                    // a YouTube row extracts through yt-dlp, the pyw's
                    // sc_yt_expected mark.
                    drm: l.kind == LinkKind::YouTube,
                    ..Default::default()
                }
            }
        };
        entry.sub = sub;
        entry.arch = arch;
        entries.push(entry);
    }

    if entries.is_empty() {
        let _ = tx.send(Batch {
            plan: Plan::default(),
            routed: Vec::new(),
            events,
            quota: Quota::default(),
        });
        return;
    }

    // ---- search + route (pyw plan_rows loop)
    let pol = Policy::from_cfg(cfg);
    // pyw consumes `policy["quota_used"]` in place: the meter starts at
    // the stamped base, so a second plan the same day meters on top of
    // the first instead of restarting from zero.
    let mut quota = pol.quota_used;
    let mut cache = BpCache::new();
    let mut bucket = RateBucket::new(cfg.bp_throttle_s);
    let mut routed: Vec<Routed> = Vec::new();
    let mut searched = 0usize;
    for (i, e) in entries.iter().enumerate() {
        let idx = format!("{:03}", i + 1);
        // gate entries never search: the CLI owns their delivery.
        let will_search =
            e.gate.is_none() && !e.title.trim().is_empty() && pol.source_mode != "sc_only";
        let res = if will_search {
            bucket.wait();
            let mut log = |m: &str| events.push(("info".into(), m.to_string()));
            let r = bp_client::match_entry(cfg, e, &mut cache, Some(&mut log));
            searched += 1;
            Some(r)
        } else {
            None
        };
        routed.push(routing::route_one(&pol, &idx, e, res.as_ref(), &mut quota, pol.auto_weak));
    }

    // ---- R2 merge: a per-row pin overrides whatever the fresh resolve
    // found; a row that resolved to nothing keeps the previous plan's match
    // (outage survival). Both stores live beside the config.
    let known = plan::load_known(&plan::doc_path());
    let pins = plan::load_pins(&plan::pins_path());
    let routed = plan::merge_routed(routed, &known, &pins);

    // ---- R3: plan-time library dedup (pyw 2.2.63 `_library_scan` +
    // `_plan_dup_scan`): one walk of the playlist folders + save-to +
    // C:\Music builds the name index; every row's title is answered
    // against it, the first folder in order winning. The skip reason
    // names folder + kind + file; the plan bar's dup pill and the row
    // chip hover read it.
    let mut folders: Vec<PathBuf> = Vec::new();
    for r in &routed {
        let p = PathBuf::from(&r.entry.sub);
        if !folders.contains(&p) {
            folders.push(p);
        }
    }
    let save_to = PathBuf::from(&cfg.save_to);
    if !folders.contains(&save_to) {
        folders.push(save_to);
    }
    let music = PathBuf::from(r"C:\Music");
    if !folders.contains(&music) {
        folders.push(music);
    }
    let lib_scan = library::scan_library(&folders);
    let dup_hits: Vec<Option<LibraryHit>> = routed
        .iter()
        .map(|r| lib_scan.plan_dup_scan(&folders, &r.entry.title))
        .collect();

    // ---- lanes for the doc (pyw resolved clients once and passed them;
    // the search re-resolves per entry, so this second resolve only feeds
    // the document's lanes block)
    let lanes = bp_client::resolve_lanes(cfg);
    let lanes_json = json!({
        "stream": lanes.stream.is_some(),
        "pro": true,
        "notes": lanes.notes.iter().map(|(k, v)| json!({"lane": k, "note": v})).collect::<Vec<_>>(),
    });

    // ---- plan + document (R3: the dup verdicts ride in from the scan)
    let plan = Plan::build(&routed, cfg, lanes_json, searched, &quota, &dup_hits);
    if let Err(e) = plan.dump_doc() {
        events.push(("warn".into(), format!("plan doc: {e}")));
    }

    // ---- the tail line (pyw's plan log)
    let s = routing::summarize(&routed);
    let bp = s.bp_flac + s.bp_aac + s.bp_flac_pending + s.bp_aac_pending;
    let gate_bit = if s.gate > 0 {
        format!("gate {} \u{00b7} ", s.gate)
    } else {
        String::new()
    };
    let dup_n = dup_hits.iter().filter(|h| h.is_some()).count();
    let dup_bit = if dup_n > 0 {
        format!("\u{00b7} dup {dup_n}")
    } else {
        String::new()
    };
    events.push((
        "ok".into(),
        format!(
            "[plan] {} rows routed - BP {bp} \u{00b7} {gate_bit}SC {} \u{00b7} YT {} \u{00b7} weak {} pending{dup_bit}",
            routed.len(),
            s.sc,
            s.sc_yt_expected,
            s.weak_pending,
        ),
    ));

    let _ = tx.send(Batch {
        plan,
        routed,
        events,
        quota,
    });
}

// --------------------------------------------------------------------------
// Planning throttle (pyw `_RateBucket`, §4)
// --------------------------------------------------------------------------

/// Minimum spacing between Beatport planning calls. pyw runs three
/// planning workers under one bucket; the Rust worker is serial, so the
/// bucket alone gives the site the same cadence either way - every
/// `match_entry` waits out the spacing before firing.
pub struct RateBucket {
    spacing: std::time::Duration,
    last: Option<std::time::Instant>,
}

impl RateBucket {
    pub fn new(spacing_secs: f64) -> Self {
        Self {
            spacing: std::time::Duration::from_secs_f64(spacing_secs.max(0.0)),
            last: None,
        }
    }

    /// Block until the spacing since the last call has elapsed.
    pub fn wait(&mut self) {
        if let Some(last) = self.last {
            let elapsed = last.elapsed();
            if elapsed < self.spacing {
                std::thread::sleep(self.spacing - elapsed);
            }
        }
        self.last = Some(std::time::Instant::now());
    }
}

// --------------------------------------------------------------------------
// Retry re-routing (pyw `_on_retry_failed` @13637 + `_retry_worker` @13667)
// --------------------------------------------------------------------------

/// What the reroute thread sends back: the fresh routed rows, the log
/// lines in order, and the quota the accepted pendings stamp.
pub struct RerouteBatch {
    pub routed: Vec<Routed>,
    pub events: Vec<(String, String)>,
    pub quota: Quota,
}

/// The failed set leaves the drain and re-enters the router. The Rust
/// `Routed` already carries the entry, so recovery needs no re-extract
/// (pyw re-extracts the SC rows flat - same entries, different plumbing).
/// A fresh BP cache, the day-rolled quota policy, and every pending-WEAK
/// accepted up front: the retry IS the confirm moment (the drain has no
/// conf gate). Rows landing Skip/Wait return in the next window.
pub fn reroute_failed(cfg: &Config, failed: Vec<FailedItem>, tx: mpsc::Sender<RerouteBatch>) {
    let mut events: Vec<(String, String)> = Vec::new();
    let mut log = |m: &str| events.push(("info".into(), m.to_string()));

    // ---- recover the entries (pyw @13645: BP rows keep `r["entry"]`,
    // SC rows re-extract; a row without entry data is skipped)
    let mut bp_entries: Vec<ScEntry> = Vec::new();
    let mut sc_entries: Vec<ScEntry> = Vec::new();
    let mut skipped = 0usize;
    for f in &failed {
        match &f.routed {
            Some(r) if r.source.is_bp() => bp_entries.push(r.entry.clone()),
            Some(r) => sc_entries.push(r.entry.clone()),
            None => skipped += 1,
        }
    }
    log(&format!(
        "Retrying {} SoundCloud + {} Beatport failed track(s) - re-routing through the router...",
        sc_entries.len(),
        bp_entries.len()
    ));

    // ---- the router pass (pyw `plan_rows` under the retry policy)
    let pol = Policy::from_cfg(cfg);
    log(&format!(
        "Re-routing {} failed track(s) through the router - {}, lane {}, quota flac={} aac={} used",
        bp_entries.len() + sc_entries.len(),
        pol.source_mode,
        pol.bp_lane,
        pol.quota_used.flac,
        pol.quota_used.aac,
    ));
    let mut quota = pol.quota_used;
    let mut cache = BpCache::new();
    let mut bucket = RateBucket::new(cfg.bp_throttle_s);
    let mut routed: Vec<Routed> = Vec::new();
    for (i, e) in bp_entries.iter().chain(sc_entries.iter()).enumerate() {
        let idx = format!("{:03}", i + 1);
        let will_search =
            e.gate.is_none() && !e.title.trim().is_empty() && pol.source_mode != "sc_only";
        let res = if will_search {
            bucket.wait();
            Some(bp_client::match_entry(cfg, e, &mut cache, Some(&mut log)))
        } else {
            None
        };
        // pyw routes under the policy's own auto_weak (pendings stay
        // pending), then the drain accepts every one - the retry IS the
        // confirm moment.
        let r = routing::route_one(&pol, &idx, e, res.as_ref(), &mut quota, pol.auto_weak);
        if r.pending_confirm {
            // pyw @13684: the accepted pending's cost rides the stamp
            quota.flac += r.quota_cost.flac;
            quota.aac += r.quota_cost.aac;
            log(&format!("Retry: pending-WEAK row {} accepted - Beatport.", idx));
        }
        routed.push(r);
    }

    // ---- summary (pyw @13704)
    let bp_n = routed.iter().filter(|r| r.source.is_bp()).count();
    let sc_n = routed.len() - bp_n;
    let mut s = format!("Retry re-routed: {bp_n} Beatport + {sc_n} SoundCloud");
    if skipped > 0 {
        s += &format!(", {skipped} skipped");
    }
    let waiting = routed
        .iter()
        .filter(|r| matches!(r.source, Source::Skip | Source::Wait))
        .count();
    if waiting > 0 {
        let day = (chrono::Local::now() + chrono::Duration::days(1)).format("%Y-%m-%d");
        s += &format!(", {waiting} waiting (day {day})");
    }
    log(&s);

    let _ = tx.send(RerouteBatch { routed, events, quota });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live smoke: three real links through the whole worker - SC resolves
    /// over api-v2, BP/YT titles extract through yt-dlp, every entry routes,
    /// the plan + doc come back intact. Network + yt-dlp; run with --ignored.
    #[test]
    #[ignore]
    fn live_run_batch() {
        let links = crate::links::parse_urls(concat!(
            "https://soundcloud.com/samuel-moriero/samuel-moriero-watch-out-2\n",
            "https://www.beatport.com/track/x/31118766\n",
            "https://www.youtube.com/watch?v=jNQXAC9IVRw\n",
        ));
        assert_eq!(links.len(), 3, "all three hosts parse");
        let (tx, rx) = mpsc::channel();
        run_batch(&Config::default(), links, tx);
        let b = rx.recv().expect("batch");
        assert_eq!(b.routed.len(), 3);
        assert_eq!(b.plan.rows.len(), 3);
        assert!(b.plan.doc.is_some(), "plan doc dumped");
        println!("--- events ---");
        for (tag, msg) in &b.events {
            println!("[{tag}] {msg}");
        }
        println!("--- rows ---");
        for r in &b.plan.rows {
            println!(
                "{:03} {:?}  {:?}  | {:?} | {} | tier {:?} | quota {:?} | {}",
                r.idx, r.from, r.before, r.after, r.fate, r.tier, r.quota, r.why
            );
        }
    }

    // -- phase 3c: flat extraction + playlist folder naming --------------

    #[test]
    fn safe_folder_names() {
        assert_eq!(safe_folder_name("a/b:c*d?e|f\\g<h>i\"j"), "abcdefghij");
        assert_eq!(safe_folder_name("  .Technik Alarms.  "), "Technik Alarms");
        assert_eq!(safe_folder_name("***"), "Playlist");
        assert_eq!(safe_folder_name(""), "Playlist");
        assert_eq!(safe_folder_name("test"), "test");
    }

    #[test]
    fn slug_and_unique_folders() {
        assert_eq!(url_slug("https://soundcloud.com/kenzo-meservey/sets/test/"), "test");
        assert_eq!(url_slug("https://soundcloud.com/a/b?x=1#f"), "b");
        let mut used = BTreeSet::new();
        assert_eq!(unique_folder("test", &mut used), "test");
        assert_eq!(unique_folder("test", &mut used), "test (2)");
        assert_eq!(unique_folder("test", &mut used), "test (3)");
        assert_eq!(unique_folder("Test", &mut used), "Test (4)"); // case-blind
    }

    #[test]
    fn parse_flat_shapes() {
        // playlist: entries array + title
        let v = json!({
            "title": "test",
            "entries": [
                {"url": "https://soundcloud.com/a/b", "id": "1", "title": "B"},
                {"url": "https://soundcloud.com/a/c"},
                {"title": "no url - drops"}
            ]
        });
        let f = parse_flat(&v).expect("playlist");
        assert_eq!(f.title.as_deref(), Some("test"));
        assert_eq!(f.entries.len(), 2); // url-less entry dropped
        assert_eq!(f.entries[0].title.as_deref(), Some("B"));
        assert_eq!(f.entries[1].title, None);
        // single track: no entries key (extract_flat="in_playlist" leaves
        // it fully extracted) - falls through to the per-kind resolve
        assert!(parse_flat(&json!({"title": "x", "url": "https://soundcloud.com/a/b"})).is_none());
        // entries present but all url-less
        assert!(parse_flat(&json!({"entries": [{"title": "no url"}]})).is_none());
    }

    /// Live smoke: a real /sets/ URL through the whole worker - the flat
    /// extract must yield N>1 entries, every routed row carries the
    /// playlist sub-folder + archive, and the plan doc dumps. Network +
    /// yt-dlp; set BPDL_TEST_SET to the playlist URL, run with --ignored.
    #[test]
    #[ignore]
    fn live_playlist_batch() {
        let Ok(url) = std::env::var("BPDL_TEST_SET") else {
            eprintln!("set BPDL_TEST_SET=<soundcloud sets url> first");
            return;
        };
        let links = crate::links::parse_urls(&url);
        assert_eq!(links.len(), 1);
        let (tx, rx) = mpsc::channel();
        run_batch(&Config::default(), links, tx);
        let b = rx.recv().expect("batch");
        assert!(!b.routed.is_empty());
        for r in &b.routed {
            assert!(!r.entry.sub.is_empty(), "playlist row without sub-folder");
            assert!(
                r.entry.sub.starts_with(&Config::default().save_to),
                "sub outside save-to: {}",
                r.entry.sub
            );
            assert_eq!(
                r.entry.arch.as_deref(),
                Some(Path::new(&r.entry.sub).join("archive.txt").as_path()),
                "archive not inside the playlist folder"
            );
        }
        println!("--- events ---");
        for (tag, msg) in &b.events {
            println!("[{tag}] {msg}");
        }
        println!("--- rows ---");
        for r in &b.routed {
            println!("{:?} | {} | sub {}", r.source, r.entry.title, r.entry.sub);
        }
    }
}