//! matcher.rs — the worker thread behind the plan.
//!
//! Pasted links in, routed plan out. The pyw ran one cascade: yt-dlp flat
//! extraction for every URL, `router_entry_for` resolving the SC rows
//! through api-v2 (oEmbed fallback), then `source_router.plan_rows`
//! (search + gate + route per entry). The rewrite keeps the same shape
//! with the cheaper resolver where one exists:
//!
//! * SoundCloud link → [`ScClient::track_meta`] (api-v2 resolve with the
//!   oEmbed fallback — the pyw's `sc_track_meta` + publisher-metadata path).
//! * Beatport / YouTube link → `yt-dlp -J` for the title + duration (the
//!   pyw's flat-extract step; the SC links never needed it).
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

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;

use serde_json::{json, Value};

use crate::bp_client::{self, BpCache};
use crate::config::Config;
use crate::links::{LinkKind, ParsedLink};
use crate::model::ScEntry;
use crate::plan::Plan;
use crate::routing::{self, Policy, Quota, Routed};
use crate::sc_client::ScClient;
use crate::tools;

/// What the worker sends back: the finished plan, the routed rows it was
/// built from (the compare strip and the summary read these later), and
/// the log lines in order.
pub struct Batch {
    pub plan: Plan,
    pub routed: Vec<Routed>,
    pub events: Vec<(String, String)>,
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

/// `yt-dlp -J URL` → (title, duration seconds, id). Never errors: a dead
/// extractor, a missing binary or unparseable output all yield ("", None,
/// "") and the caller routes the entry titleless (the pyw's no-title path).
fn ytdlp_meta(exe: &Path, url: &str, cfg: &Config) -> (String, Option<f64>, String) {
    let empty = (String::new(), None, String::new());
    // pyw _extract_plan_entries (L7975) built the extraction ydl from
    // build_options - cookies included (L2086-2101). A bare -J gets the
    // Beatport WAF's 403 (measured 2027-01-01: every BP track page).
    let mut args: Vec<String> = vec!["-J".into(), "--no-warnings".into()];
    let ck_file = cfg.cookie_file.trim();
    if !ck_file.is_empty() && Path::new(ck_file).is_file() {
        args.push("--cookies".into());
        args.push(ck_file.to_string());
    } else {
        match cfg.cookie_source.as_str() {
            // pyw: Zen has no yt-dlp browser name - route to the Gecko
            // extractor with the profile root (pyw L1048/L5945).
            "zen" => {
                if let Some(root) = zen_profile_root() {
                    args.push("--cookies-from-browser".into());
                    args.push(format!("firefox:{}", root.display()));
                }
            }
            "firefox" | "chrome" | "edge" => {
                args.push("--cookies-from-browser".into());
                args.push(cfg.cookie_source.clone());
            }
            _ => {} // "file" with no usable cookie_file, or unset
        }
    }
    args.push(url.to_string());
    let out = match Command::new(exe).args(&args).output() {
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
        // Flat paste: no playlist sub-folder, no per-playlist archive (the
        // confirm split groups by (sub, arch); both are the pyw defaults).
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

    // ---- tool check (pyw startup_tool_check, narrowed: only when a BP/YT
    // link needs yt-dlp; SC links resolve through api-v2 alone)
    let need_yt = links.iter().any(|l| l.kind != LinkKind::SoundCloud);
    let ytdlp: Option<PathBuf> = if need_yt {
        let mut log = |m: &str| events.push(("info".into(), m.to_string()));
        match tools::ensure_ytdlp(&mut log) {
            Ok(()) => tools::find_ytdlp(),
            Err(e) => {
                events.push(("warn".into(), format!("yt-dlp: {e}")));
                None
            }
        }
    } else {
        None
    };

    // ---- resolve every link into an entry
    let sc = ScClient::new();
    for l in &links {
        let entry = match l.kind {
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
        entries.push(entry);
    }

    if entries.is_empty() {
        let _ = tx.send(Batch {
            plan: Plan::default(),
            routed: Vec::new(),
            events,
        });
        return;
    }

    // ---- search + route (pyw plan_rows loop)
    let pol = Policy::from_cfg(cfg);
    let mut quota = Quota::default();
    let mut cache = BpCache::new();
    let mut routed: Vec<Routed> = Vec::new();
    let mut searched = 0usize;
    for (i, e) in entries.iter().enumerate() {
        let idx = format!("{:03}", i + 1);
        let will_search = !e.title.trim().is_empty() && pol.source_mode != "sc_only";
        let res = if will_search {
            let mut log = |m: &str| events.push(("info".into(), m.to_string()));
            let r = bp_client::match_entry(cfg, e, &mut cache, Some(&mut log));
            searched += 1;
            Some(r)
        } else {
            None
        };
        routed.push(routing::route_one(&pol, &idx, e, res.as_ref(), &mut quota, pol.auto_weak));
    }

    // ---- lanes for the doc (pyw resolved clients once and passed them;
    // the search re-resolves per entry, so this second resolve only feeds
    // the document's lanes block)
    let lanes = bp_client::resolve_lanes(cfg);
    let lanes_json = json!({
        "stream": lanes.stream.is_some(),
        "pro": true,
        "notes": lanes.notes.iter().map(|(k, v)| json!({"lane": k, "note": v})).collect::<Vec<_>>(),
    });

    // ---- plan + document
    let folder = Path::new(&cfg.save_to);
    let plan = Plan::build(&routed, cfg, folder, lanes_json, searched, &quota);
    if let Err(e) = plan.dump_doc() {
        events.push(("warn".into(), format!("plan doc: {e}")));
    }

    // ---- the tail line (pyw's plan log)
    let s = routing::summarize(&routed);
    let bp = s.bp_flac + s.bp_aac + s.bp_flac_pending + s.bp_aac_pending;
    events.push((
        "ok".into(),
        format!(
            "[plan] {} rows routed - BP {bp} \u{00b7} SC {} \u{00b7} YT {} \u{00b7} weak {} pending",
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
    });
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
}