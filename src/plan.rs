//! Plan building: routed rows in, plan rows + plan document out.
//!
//! Two products from one `Routed` list:
//! * [`Plan`] — the table's [`PlanRow`]s (pyw `_render_plan`'s per-row
//!   spec: before/after pair, fate tokens, dur pair, fmt, quota words,
//!   why, tier, dup), plus the chip counts the bar reads.
//! * [`PlanDoc`] — the pyw plan document (`bp-plan-last.json` beside the
//!   config, and source_router's `plan()` shape): generated stamp, policy,
//!   lanes, summary counts, spread lines and the full row dicts. "For the
//!   record" — nothing reads it back in phase 2.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::clean::{clean_freedl_title, uncensor_title};
use crate::config::Config;
use crate::gate::{Gates, RowInfo};
use crate::library::LibraryHit;
use crate::model::{MatchTier, PlanRow, Platform, Row, ScEntry};
use crate::routing::{self, Policy, Quota, Routed, Source};

/// pyw source_router.ENGINE_VERSION.
pub const ENGINE_VERSION: &str = "0.1.0";

/// pyw `_fmtd`: seconds → "m:ss" ("3:54"); "" when absent or unparseable.
pub fn fmt_dur(d: Option<f64>) -> String {
    match d {
        Some(v) if v.is_finite() && v >= 0.0 => {
            // pyw int(round(float(s))) — Python's banker's rounding vs
            // Rust's half-away-from-zero; durations never land on .5.
            let s = v.round() as i64;
            format!("{}:{:02}", s / 60, s % 60)
        }
        _ => String::new(),
    }
}

/// pyw `_disp_clean` (2.2.63): display-level cleaning — the clean core on
/// what the user READS; no-op when the title is clean or the core is
/// missing, so a name is never altered twice.
pub fn disp_clean(t: &str) -> String {
    if t.is_empty() {
        return t.to_string();
    }
    let c = clean_freedl_title(t, true);
    if c.is_empty() {
        t.to_string()
    } else {
        c
    }
}

// --------------------------------------------------------------------------
// Routed → PlanRow
// --------------------------------------------------------------------------

/// pyw tier stamp → the plan row's tier. `None` (never stamped) and
/// `MatchTier::None` (searched, nothing convincing) both ride as the
/// model's `MatchTier::None`; the chip text differs but the row does not.
fn tier_of(t: Option<MatchTier>) -> MatchTier {
    t.unwrap_or(MatchTier::None)
}

fn tier_str(t: Option<MatchTier>) -> &'static str {
    match t {
        None => "", // pyw: never tier-stamped
        Some(MatchTier::Exact) => "EXACT",
        Some(MatchTier::Strong) => "STRONG",
        Some(MatchTier::Weak) => "WEAK",
        Some(MatchTier::None) => "NONE",
    }
}

/// phase 2: the rev refinement - the preview's verdict replaces the static
/// uncensor guess once it exists; `rev_kind`/`rev_note` arrive empty until
/// the review phase wires `_plan_rev` in. In a helper so the phase-2 empty
/// literals don't fold the condition away at the call site.
fn rev_refine(bits: &mut Vec<String>, rev_kind: &str, rev_note: &str) {
    if !rev_note.is_empty() && !rev_kind.is_empty() {
        bits.retain(|b| b != "? asks");
        if rev_kind == "clean" {
            bits.push("cleaned".into());
        } else if rev_kind == "asks" {
            bits.push("? asks".into());
        }
    }
}

fn rev_note_suffix(why: String, rev_note: &str) -> String {
    if !rev_note.is_empty() {
        format!("{why}  \u{00b7}  {rev_note}")
    } else {
        why
    }
}

/// One pyw `_render_plan` row iteration (8146-8317), minus the folded
/// preview's rev machinery (`rev_kind`/`rev_note` arrive empty until the
/// review phase wires `_plan_rev` in).
///
/// Display name for the provider a chosen variant came from. The pro lane
/// delivers whatever the engine's search hit was - mostly Beatport, but the
/// engine's catalog also reaches TIDAL/QOBUZ/... - so the strip's right card
/// labels the row's actual source instead of the lane name. Empty or
/// "beatport" keeps the lane name; an unknown provider shows uppercased.
pub fn source_label(src: &str) -> String {
    match src.trim().to_ascii_lowercase().as_str() {
        "" | "beatport" => "BEATPORT".into(),
        "tidal" => "TIDAL".into(),
        "spotify" => "SPOTIFY".into(),
        "amazon" => "AMAZON".into(),
        "qobuz" => "QOBUZ".into(),
        "deezer" => "DEEZER".into(),
        other => other.to_uppercase(),
    }
}

/// `conf` — the row's accepted state (BP rows and pending weak default
/// true, 2.2.69); `is_dup` — the R3 library scan answered; `skip_why` —
/// the scan's reason (folder · kind · file), "" when the row is not a dup.
pub fn plan_row(i: usize, r: &Routed, conf: bool, is_dup: bool, skip_why: &str) -> PlanRow {
    // 2.2.69: rejected match → SC fallback - pyw rewrites the row's source
    // to "SC" before the badge, weak, pair and quota reads, so every
    // downstream gate sees the delivering platform, not the routed one.
    let rejected = !conf && r.source.is_bp();
    let src: &'static str = if rejected { "SC" } else { r.source.label() };
    // pyw 8169 reads the REWRITTEN src, so a rejected weak row's weak flag
    // dies and the 8186 "weak → SC" fate token is unreachable there; the
    // token's whole purpose is marking that delivery flip, so weak reads
    // the RAW source (accepted BP rows behave identically either way).
    let weak = r.tier == Some(MatchTier::Weak) && r.source.is_bp();
    let cv: Row = r.chosen.clone().unwrap_or_default();

    // The from badge shows the DELIVERY - what the run downloads (pyw's
    // frm expression verbatim): BP* keeps BP, a pasted YouTube URL or a
    // Go+/DRM SC row reads YT, everything else is SoundCloud.
    let from = if src.starts_with("BP") {
        Platform::Beatport
    } else if r.sc_yt_expected {
        Platform::YouTube // a pasted YouTube URL (SC source, YT extractor)
    } else {
        Platform::SoundCloud
    };
    // The entry's own platform, keyed on the pasted link's URL - routing
    // does not move it: a SC-playlist row that matched a BP variant stays
    // a SoundCloud upload. The compare bar's left card (the source) reads
    // this; the right card reads the delivery (`from`).
    let entry_plat = if r.entry.url.contains("youtu") {
        Platform::YouTube
    } else if r.entry.url.contains("beatport") {
        Platform::Beatport
    } else {
        Platform::SoundCloud
    };

    // 2.3.7 (v8): the pair title - a BP row's pair is the Beatport title
    // (name + mix name), an SC/YT row's is the upload's own. "Same
    // platform, else any": a BP row whose variant carries no title falls
    // back to the upload's. (pyw keys this on the delivery, so a rejected
    // BP row's pair is the SC upload's, not the rejected variant's.)
    let mut pair_raw = r.entry.title.clone();
    if from == Platform::Beatport && !cv.title.is_empty() {
        pair_raw = if cv.mix_name.is_empty() {
            cv.title.clone()
        } else {
            format!("{} \u{2014} {}", cv.title, cv.mix_name)
        };
    }

    // fate tokens on the AFTER cell: what the delivery changes.
    let mut bits: Vec<String> = Vec::new();
    if weak {
        bits.push(if conf { "weak".into() } else { "weak \u{2192} SC".into() });
    }
    if r.source.is_gate() {
        bits.push("gate".into());
    }
    let (_nc, asks) = uncensor_title(&r.entry.title);
    if !asks.is_empty() {
        bits.push("? asks".into());
    }
    // rev refinement (2.3.1): the preview's verdict replaces the static
    // uncensor guess. Phase 2: no preview yet — `rev_kind` "" keeps both.
    let rev_kind = "";
    let rev_note = "";
    rev_refine(&mut bits, rev_kind, rev_note);
    if is_dup {
        bits.push("duplicate".into());
    }

    // after = the display-cleaned pair, else the search query, else "?".
    let after0 = {
        let d = disp_clean(&pair_raw);
        if !d.is_empty() {
            d
        } else if let Some(q) = r.query.as_deref() {
            if !q.is_empty() {
                q.to_string()
            } else {
                "?".into()
            }
        } else {
            "?".into()
        }
    };
    // 2.3.4 (v8): the ask parenthetical (the popup settles it) or, on a
    // clean verdict, the trimmed trailing parenthetical come off the after
    // cell; the before cell keeps the raw title and carries the mark -
    // dotted amber for the ask, the red span for the cut. Indices are
    // byte offsets (pyw str indices); the lowercase map is 1:1 per char
    // for every character a title carries in practice.
    let mut after_t = after0.clone();
    let mut cut_from: Option<usize> = None;
    let fc = after0.to_lowercase();
    if !asks.is_empty() {
        for a in &asks {
            let tok = a.token.to_lowercase();
            if tok.is_empty() {
                continue;
            }
            if let Some(at) = fc.find(&tok)
                && let Some(lo) = fc[..at].rfind('(')
                    && let Some(rel) = fc[at..].find(')') {
                        let hi = at + rel;
                        if hi > lo {
                            let head = after_t[..lo].trim_end();
                            let tail = after_t[hi + 1..].trim_start();
                            after_t = format!("{head}{tail}");
                            cut_from = Some(lo);
                        }
                    }
            break; // pyw: the first token found wins
        }
    } else if rev_kind == "clean" {
        let s = after_t.trim_end();
        if s.ends_with(')')
            && let Some(lo) = s.rfind('(')
                && lo > 0 && !s[..lo].trim().is_empty() {
                    after_t = s[..lo].trim_end().to_string();
                    cut_from = Some(lo);
                }
    }

    // quota (2.3.4 v8): speaks in words. A BP row with no cost still says
    // "credit aac" (pyw's else branch — faithful, stream rows included);
    // an accepted weak row says so next to the credit.
    let quota_txt = if src.starts_with("BP") {
        let mut q = if r.quota_cost.flac > 0 {
            "credit full"
        } else {
            "credit aac"
        }
        .to_string();
        if weak && conf {
            q.push_str(" \u{00b7} weak");
        }
        q
    } else if conf {
        "as-is".into()
    } else if r.sc_yt_expected {
        // SC row expecting a YouTube delivery (DRM / Go+): the FLAC slot
        // is not what lands.
        "F \u{2192} YT".into()
    } else {
        // 2.3.0: a rejected BP row falls back to SC's FLAC slot.
        "F \u{2192} SC".into()
    };

    let fmt = match r.format.as_str() {
        "flac" => "FLAC",
        "aac" => "AAC",
        "best" => "MP3",
        "original" => "ORIGINAL",
        _ => &r.format,
    }
    .to_string();

    let sc_dur = fmt_dur(r.entry.duration);
    let bdur = if src.starts_with("BP") {
        fmt_dur(cv.duration)
    } else {
        "\u{2014}".into()
    };

    let why = rev_note_suffix(r.reason.clone(), rev_note);

    let after_ask = if bits.iter().any(|b| b == "? asks") {
        Some("ask".to_string())
    } else if bits.iter().any(|b| b == "duplicate") {
        Some("dup".to_string())
    } else {
        None
    };

    // compare-strip data: a BP row compares the chosen variant against the
    // upload (sub1 = credit/label/year, sub2 = bpm/key/genre/duration/fmt);
    // SC/YT/rejected rows leave bp_title empty and the strip degrades to the
    // as-is card. sc_sub is the entry's credit line + duration.
    let (bp_title, bp_sub1, bp_sub2) = if from == Platform::Beatport && !cv.title.is_empty() {
        let mut s1: Vec<String> = Vec::new();
        if !cv.artist.is_empty() {
            s1.push(cv.artist.clone());
        }
        if !cv.label.is_empty() {
            s1.push(cv.label.clone());
        }
        if !cv.year.is_empty() {
            s1.push(cv.year.clone());
        }
        let mut s2: Vec<String> = Vec::new();
        if let Some(b) = cv.bpm
            && b > 0.0 {
                s2.push(format!("{} BPM", b as i64));
            }
        if !cv.key.is_empty() {
            s2.push(cv.key.clone());
        }
        if !cv.genre.is_empty() {
            s2.push(cv.genre.clone());
        }
        let cd = fmt_dur(cv.duration);
        if !cd.is_empty() {
            s2.push(cd);
        }
        s2.push(fmt.clone());
        (pair_raw.clone(), s1.join(" \u{00b7} "), s2.join(" \u{00b7} "))
    } else {
        (String::new(), String::new(), String::new())
    };
    let sc_sub = {
        let who = if !r.entry.artist.is_empty() {
            &r.entry.artist
        } else {
            &r.entry.author
        };
        let mut s: Vec<String> = Vec::new();
        if !who.is_empty() {
            s.push(who.to_string());
        }
        if !sc_dur.is_empty() {
            s.push(sc_dur.clone());
        }
        s.join(" \u{00b7} ")
    };

    PlanRow {
        idx: r.idx.parse::<usize>().unwrap_or(i + 1),
        from,
        entry_plat,
        // the before cell keeps the RAW entry title (pyw 8146-8317: "the
        // before cell keeps the raw title and carries the mark"); pair_raw
        // is the after side's pair source - identical text for SC rows, the
        // variant's title+mix for BP rows, so the fallback only matters
        // when the entry title itself is blank.
        before: if r.entry.title.trim().is_empty() {
            if pair_raw.is_empty() { "?".into() } else { pair_raw }
        } else {
            r.entry.title.clone()
        },
        cut_from,
        after: after_t,
        ask: asks.first().map(|a| a.token.clone()),
        after_ask,
        fate: bits.join("  \u{00b7}  "),
        sc_dur: Some(sc_dur),
        bp_dur: Some(bdur),
        fmt,
        quota: quota_txt,
        why,
        tier: tier_of(r.tier),
        dup: is_dup,
        skip_why: skip_why.to_string(),
        gate: r.source.is_gate(),
        gate_provider: r.entry.gate.clone(),
        sc_sub,
        bp_title,
        bp_sub1,
        bp_sub2,
        bp_source: cv.source.clone(),
        // R1: the gate surface rides the plan row - the verdict card
        // renders it per gate instead of the flat `why`, and the candidate
        // inspector reads its rows. Cloned once per row; the plan is built
        // once per resolve and every mutation afterwards touches the
        // table's copy, not this.
        gates: r.gates.clone(),
        // build()'s conf defaults every BP row to accepted, so the pending
        // flag (not !conf) is what marks a weak match awaiting confirm -
        // the same predicate the weak_pending tally keys on.
        weak_pending: weak && r.pending_confirm,
    }
}

// --------------------------------------------------------------------------
// the plan document
// --------------------------------------------------------------------------

fn quota_json(q: &Quota) -> Value {
    json!({"flac": q.flac, "aac": q.aac})
}

fn state_strs(g: &Gates) -> Value {
    json!({
        "remix": g.remix.as_str(),
        "duration": g.duration.as_str(),
        "year": g.year.as_str(),
        "isrc": g.isrc.as_str(),
    })
}

/// pyw chosen_variant row dict (track_from_result superset).
fn chosen_json(cv: &Option<Row>) -> Value {
    match cv {
        None => Value::Null,
        Some(c) => json!({
            "id": c.id,
            "title": c.title,
            "mix_name": c.mix_name,
            "artist": c.artist,
            "label": c.label,
            "album": c.album,
            "genre": c.genre,
            "bpm": c.bpm,
            "key": c.key,
            "isrc": c.isrc,
            "year": c.year,
            "duration": c.duration,
            "duration_raw": c.duration_raw,
            "preview_url": c.preview_url,
            "stream_url": c.stream_url,
            "artwork_url": c.artwork_url,
            "source": c.source,
            "lane": c.lane,
            "channel": c.channel,
        }),
    }
}

fn gates_json(g: &Option<Gates>) -> Value {
    match g {
        None => Value::Null,
        Some(g) => {
            let states = state_strs(g);
            json!({
                "n_candidates": g.n_candidates,
                "pool": g.pool,
                "credit": g.credit,
                "identity": g.identity,
                "remix": states["remix"],
                "duration": states["duration"],
                "dur_diff": g.dur_diff,
                "year": states["year"],
                "isrc": states["isrc"],
                "bpm_diff": g.bpm_diff,
                "score": g.score,
                "edit_mismatch": g.edit_mismatch,
                "edit_sc": g.edit_sc,
                "edit_bp": g.edit_bp,
                "title_exact": g.title_exact,
                "author_ok": g.author_ok,
                "author_known": g.author_known,
                "swap": g.swap,
                "lane": g.lane,
                "reason_note": g.reason_note,
                // R1: the phase-3 row inspector's per-candidate verdicts,
                // selected-order (pool head first) - was the one part of
                // the gate surface the document dropped.
                "rows": row_infos_json(&g.rows),
            })
        }
    }
}

fn row_infos_json(rows: &[RowInfo]) -> Value {
    rows.iter()
        .map(|r| {
            json!({
                "id": r.id,
                "title": r.title,
                "mix_name": r.mix_name,
                "artist": r.artist,
                "duration": r.duration,
                "year": r.year,
                "credit": r.credit,
                "identity": r.identity,
                "remix": r.remix.as_str(),
                "duration_state": r.duration_state.as_str(),
                "year_state": r.year_state.as_str(),
                "isrc": r.isrc.as_str(),
                "title_exact": r.title_exact,
                "author_ok": r.author_ok,
                "score": r.score,
            })
        })
        .collect()
}

fn entry_json(e: &ScEntry) -> Value {
    json!({
        "title": e.title,
        "artist": e.artist,
        "author": e.author,
        "duration": e.duration,
        "isrc": e.isrc,
        "bpm": e.bpm,
        "url": e.url,
        "drm": e.drm,
        "gate": e.gate,
    })
}

/// One pyw row dict for the document, plus the R3 dup fields: the scan's
/// verdict and its reason (folder · kind · file).
fn row_json(r: &Routed, hit: Option<&LibraryHit>) -> Value {
    json!({
        "idx": r.idx,
        "entry": entry_json(&r.entry),
        "source": r.source.label(),
        "format": r.format,
        "tier": tier_str(r.tier),
        "reason": r.reason,
        "quota_cost": quota_json(&r.quota_cost),
        "lane": r.lane,
        "query": r.query,
        "n_candidates": r.n_candidates,
        "chosen_variant": chosen_json(&r.chosen),
        "gates": gates_json(&r.gates),
        "day": r.day,
        "pending_confirm": r.pending_confirm,
        "sc_yt_expected": r.sc_yt_expected,
        "strict": r.strict,
        "dup": hit.is_some(),
        "skip_why": hit
            .map(|h| {
                format!(
                    "already in library \u{2014} {} \u{00b7} {} \u{00b7} {}",
                    h.folder.display(),
                    h.kind,
                    h.fname
                )
            })
            .unwrap_or_default(),
    })
}

fn policy_json(pol: &Policy, quota_after: &Quota) -> Value {
    json!({
        "source_mode": pol.source_mode,
        "bp_lane": pol.bp_lane,
        "auto_weak": pol.auto_weak,
        "weak_edit_sc": pol.weak_edit_sc,
        "duration_tol": pol.duration_tol,
        "bp_throttle": pol.bp_throttle,
        "bp_only": pol.bp_only,
        "bp_overflow": pol.steps,
        "strict": pol.strict,
        "subfolder": pol.subfolder,
        "quota_flac_limit": pol.quota_flac_limit,
        "quota_aac_limit": pol.quota_aac_limit,
        "quota_used": quota_json(&pol.quota_used),
        "quota_used_after": quota_json(quota_after),
    })
}

/// The plan document (pyw `plan()` doc + `bp-plan-last.json`): generated
/// stamp, engine version, policy, lanes, output hint, summary counts,
/// spread lines, full rows.
pub struct PlanDoc {
    pub generated: String,
    pub policy: Value,
    pub lanes: Value,
    pub summary: Value,
    pub spread: Vec<String>,
    pub rows: Vec<Value>,
}

impl PlanDoc {
    pub fn new(
        routed: &[Routed],
        pol: &Policy,
        lanes: Value,
        searched: usize,
        quota_after: &Quota,
        dup_hits: &[Option<LibraryHit>],
    ) -> Self {
        let s = routing::summarize(routed);
        Self {
            generated: chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
            policy: policy_json(pol, quota_after),
            lanes,
            summary: json!({
                "total": routed.len(),
                "searched": searched,
                "bp_flac": s.bp_flac,
                "bp_aac": s.bp_aac,
                "bp_flac_pending": s.bp_flac_pending,
                "bp_aac_pending": s.bp_aac_pending,
                "sc": s.sc,
                "sc_yt_expected": s.sc_yt_expected,
                "sc_gate": s.gate,
                "no_match": s.no_match,
                "skipped": s.skipped,
                "weak_pending": s.weak_pending,
                "wait": s.wait,
                "dup": dup_hits.iter().filter(|h| h.is_some()).count(),
                "quota_used_after": quota_json(quota_after),
            }),
            spread: routing::spread_lines(routed),
            rows: routed
                .iter()
                .enumerate()
                .map(|(i, r)| row_json(r, dup_hits.get(i).and_then(|h| h.as_ref())))
                .collect(),
        }
    }

    /// pyw `json.dump(doc, fh, indent=1, ensure_ascii=False, default=str)`
    /// beside the config as bp-plan-last.json. serde_json's pretty writer
    /// indents with two spaces instead of one — the only deviation.
    pub fn dump(&self, path: &Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(&self.to_json())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, text)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "generated": self.generated,
            "engine_version": ENGINE_VERSION,
            "playlist": Value::Null,
            "policy": self.policy,
            "lanes": self.lanes,
            "output": {
                "subfolder": self.policy.get("subfolder").cloned().unwrap_or(Value::Null),
                "playlist_name": Value::Null,
                "hint": "<save-to> (non-playlist: direct, R2-8)",
            },
            "summary": self.summary,
            "spread": self.spread,
            "rows": self.rows,
        })
    }
}

// --------------------------------------------------------------------------
// the plan
// --------------------------------------------------------------------------

#[derive(Default)]
pub struct Plan {
    pub rows: Vec<PlanRow>,
    /// The document beside it (dumped to bp-plan-last.json); None for the
    /// mock fallback.
    pub doc: Option<PlanDoc>,
    /// Per-row accepted state (pyw `_plan_conf`): BP rows and pending weak
    /// default true; the Download button reads it to split confirmed rows.
    pub conf: Vec<bool>,
}

impl Plan {
    /// Plan-bar chip counts: (bp, sc, yt, gate, weak, dup) - the bp/sc/yt
    /// counts are the DELIVERY breakdown (what the run downloads per
    /// platform); gate rows count as SC delivery AND carry the gate flag.
    pub fn counts(&self) -> (usize, usize, usize, usize, usize, usize) {
        let bp = self.rows.iter().filter(|r| r.from == Platform::Beatport).count();
        let sc = self.rows.iter().filter(|r| r.from == Platform::SoundCloud).count();
        let yt = self.rows.iter().filter(|r| r.from == Platform::YouTube).count();
        let gate = self.rows.iter().filter(|r| r.gate).count();
        let weak = self.rows.iter().filter(|r| r.tier.is_weak()).count();
        let dup = self.rows.iter().filter(|r| r.dup).count();
        (bp, sc, yt, gate, weak, dup)
    }

    /// Real plan: routed rows → table rows + document.
    ///
    /// * `lanes` — meta["lanes"] from the matcher (stream/pro availability).
    /// * `searched` — how many entries ran the BP search.
    /// * `quota_after` — quota spent by the routing pass.
    /// * `dup_hits` — R3: the plan-time library scan's per-row answer (pyw
    ///   2.2.63 `_plan_dup_scan`): the first folder in scan order carrying
    ///   the name, or None. The row's dup flag + skip reason read it; the
    ///   2.3.0 per-row folder-stem probe is gone — the scan answers every
    ///   folder at once, name-only like pyw's 2.2.63 index (the flat
    ///   duration key's 4.09% mismatch across 4708 rows is why).
    pub fn build(
        routed: &[Routed],
        cfg: &Config,
        lanes: Value,
        searched: usize,
        quota_after: &Quota,
        dup_hits: &[Option<LibraryHit>],
    ) -> Self {
        let pol = Policy::from_cfg(cfg);
        // 2.2.69: any row with a Beatport match is decidable, so BP rows
        // default accepted like pending weak ones; gate rows are decided
        // up front (no match to confirm - the CLI walks the gate).
        let conf: Vec<bool> = routed
            .iter()
            .map(|r| {
                r.pending_confirm
                    || r.source.label().starts_with("BP")
                    || r.source.is_gate()
            })
            .collect();
        let rows = routed
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let hit = dup_hits.get(i).and_then(|h| h.as_ref());
                let skip_why = hit
                    .map(|h| {
                        format!(
                            "already in library \u{2014} {} \u{00b7} {} \u{00b7} {}",
                            h.folder.display(),
                            h.kind,
                            h.fname
                        )
                    })
                    .unwrap_or_default();
                plan_row(i, r, conf[i], hit.is_some(), &skip_why)
            })
            .collect();
        let doc = PlanDoc::new(routed, &pol, lanes, searched, quota_after, dup_hits);
        Self { rows, doc: Some(doc), conf }
    }

    /// The doc dump path: bp-plan-last.json beside the config file.
    pub fn dump_doc(&self) -> std::io::Result<()> {
        let doc = match &self.doc {
            Some(d) => d,
            None => return Ok(()),
        };
        doc.dump(&doc_path())
    }
}

// --------------------------------------------------------------------------
// plan persistence (R2): bp-plan-last.json read back, outage survival, pins
// --------------------------------------------------------------------------

/// A match recovered from a previous plan document or carried as a per-row
/// pin: the delivering source + the chosen variant + the tier it earned.
/// R2's two survivals are both "a known match that outlives a re-resolve":
/// the outage hole (a fresh resolve that finds nothing keeps the last plan's
/// match for that entry) and the manual pin (a variant the user locked onto
/// a row, re-applied on every resolve).
#[derive(Clone, Debug)]
pub struct KnownMatch {
    pub source: Source,
    pub chosen: Option<Row>,
    pub tier: Option<MatchTier>,
    pub format: String,
    pub reason: String,
}

/// The inverse of `Source::label` — the doc stores the label.
fn source_from_label(s: &str) -> Source {
    match s {
        "BP-FLAC" => Source::BpFlac,
        "BP-AAC" => Source::BpAac,
        "SC" => Source::Sc,
        "SC-GATE" => Source::ScGate,
        "SKIP" => Source::Skip,
        "WAIT" => Source::Wait,
        _ => Source::Skip,
    }
}

/// The inverse of `tier_str` — "" is pyw's never-stamped tier (None).
fn tier_from_str(s: &str) -> Option<MatchTier> {
    match s {
        "EXACT" => Some(MatchTier::Exact),
        "STRONG" => Some(MatchTier::Strong),
        "WEAK" => Some(MatchTier::Weak),
        "NONE" => Some(MatchTier::None),
        _ => None,
    }
}

/// The inverse of `chosen_json` — a doc row's variant back to a Row.
/// Field names match chosen_json exactly; a missing field is the default.
fn row_from_json(v: &Value) -> Option<Row> {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let f = |k: &str| v.get(k).and_then(|x| x.as_f64());
    let req = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    Some(Row {
        id: s("id"),
        title: req("title"),
        mix_name: req("mix_name"),
        artist: req("artist"),
        label: req("label"),
        album: req("album"),
        genre: req("genre"),
        bpm: f("bpm"),
        key: req("key"),
        isrc: s("isrc"),
        year: req("year"),
        duration: f("duration"),
        duration_raw: s("duration_raw"),
        preview_url: s("preview_url"),
        stream_url: s("stream_url"),
        artwork_url: s("artwork_url"),
        source: req("source"),
        lane: req("lane"),
        channel: req("channel"),
    })
}

/// The plan document path: bp-plan-last.json beside the config file.
pub fn doc_path() -> PathBuf {
    let dir = Config::path();
    let dir = dir.parent().unwrap_or(Path::new("."));
    dir.join("bp-plan-last.json")
}

/// The pins file path: bp-plan-pins.json beside the config file.
pub fn pins_path() -> PathBuf {
    let dir = Config::path();
    let dir = dir.parent().unwrap_or(Path::new("."));
    dir.join("bp-plan-pins.json")
}

/// A matches map to its JSON object (the pins file shape): entry URL →
/// { source, chosen, tier, format, reason }.
fn matches_to_json(map: &HashMap<String, KnownMatch>) -> Value {
    let obj: serde_json::Map<String, Value> = map
        .iter()
        .map(|(url, k)| {
            (
                url.clone(),
                json!({
                    "source": k.source.label(),
                    "chosen": chosen_json(&k.chosen),
                    "tier": tier_str(k.tier),
                    "format": k.format,
                    "reason": k.reason,
                }),
            )
        })
        .collect();
    Value::Object(obj)
}

/// A JSON object back to a matches map (the pins file read).
fn matches_from_json(v: &Value) -> HashMap<String, KnownMatch> {
    let mut map = HashMap::new();
    let Some(obj) = v.as_object() else {
        return map;
    };
    for (url, m) in obj {
        let source = source_from_label(m.get("source").and_then(|x| x.as_str()).unwrap_or(""));
        let chosen = m.get("chosen").and_then(row_from_json);
        let tier = tier_from_str(m.get("tier").and_then(|x| x.as_str()).unwrap_or(""));
        let format = m.get("format").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let reason = m.get("reason").and_then(|x| x.as_str()).unwrap_or("").to_string();
        map.insert(
            url.clone(),
            KnownMatch {
                source,
                chosen,
                tier,
                format,
                reason,
            },
        );
    }
    map
}

/// Load the known matches from a previous bp-plan-last.json: each row's
/// entry URL → the match it carried. Only rows that actually delivered a
/// match (a non-Skip source) are kept — a no-match row restores nothing.
/// A missing, unreadable or corrupt file yields an empty map (the first
/// resolve simply has nothing to survive into).
pub fn load_known(path: &Path) -> HashMap<String, KnownMatch> {
    let mut map = HashMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return map;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return map;
    };
    let Some(rows) = doc.get("rows").and_then(|r| r.as_array()) else {
        return map;
    };
    for row in rows {
        let Some(url) = row
            .get("entry")
            .and_then(|e| e.get("url"))
            .and_then(|u| u.as_str())
        else {
            continue;
        };
        if url.is_empty() {
            continue;
        }
        let source = source_from_label(row.get("source").and_then(|x| x.as_str()).unwrap_or(""));
        if source == Source::Skip {
            continue;
        }
        let chosen = row.get("chosen_variant").and_then(row_from_json);
        let tier = tier_from_str(row.get("tier").and_then(|x| x.as_str()).unwrap_or(""));
        let format = row.get("format").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let reason = row.get("reason").and_then(|x| x.as_str()).unwrap_or("").to_string();
        map.insert(
            url.to_string(),
            KnownMatch {
                source,
                chosen,
                tier,
                format,
                reason,
            },
        );
    }
    map
}

/// Load the per-row pins (bp-plan-pins.json). Same shape as the known
/// matches; a missing/corrupt file is just "no pins".
pub fn load_pins(path: &Path) -> HashMap<String, KnownMatch> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return HashMap::new();
    };
    matches_from_json(&doc)
}

/// Save the per-row pins (bp-plan-pins.json).
pub fn save_pins(path: &Path, pins: &HashMap<String, KnownMatch>) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(&matches_to_json(pins))
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(path, text)
}

/// Restore a known match onto a routed row. The entry (and everything the
/// fresh resolve knows about it) stays; the delivering source, the chosen
/// variant, the tier and the reason come from the previous plan or the pin.
fn apply_known(r: &mut Routed, k: &KnownMatch) {
    r.source = k.source;
    r.chosen = k.chosen.clone();
    r.tier = k.tier;
    r.format = k.format.clone();
    r.reason = k.reason.clone();
}

/// R2's merge, applied to a fresh resolve's rows:
/// * a per-row PIN (by entry URL) overrides whatever the resolve found;
/// * a row the resolve matched to nothing (`tier == Some(MatchTier::None)`,
///   the same condition the summary counts as no_match) keeps the known
///   match from the previous document - the outage hole;
/// * everything else (a fresh match, an intentional skip) passes through.
pub fn merge_routed(
    routed: Vec<Routed>,
    known: &HashMap<String, KnownMatch>,
    pins: &HashMap<String, KnownMatch>,
) -> Vec<Routed> {
    routed
        .into_iter()
        .map(|mut r| {
            let url = r.entry.url.as_str();
            if let Some(pin) = pins.get(url) {
                apply_known(&mut r, pin);
                return r;
            }
            if r.tier == Some(MatchTier::None)
                && let Some(k) = known.get(url)
            {
                apply_known(&mut r, k);
            }
            r
        })
        .collect()
}

// --------------------------------------------------------------------------
// tests
// --------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::Source;

    fn routed_basic() -> Routed {
        Routed {
            idx: "001".into(),
            entry: ScEntry {
                title: "Sant - Bassface (Original Mix)".into(),
                artist: "Sant".into(),
                author: "sant".into(),
                duration: Some(242.0),
                isrc: String::new(),
                bpm: None,
                url: "https://soundcloud.com/sant/bassface".into(),
                drm: false,
                ..Default::default()
            },
            source: Source::BpFlac,
            format: "flac".into(),
            tier: Some(MatchTier::Exact),
            reason: "credit full; same recording".into(),
            quota_cost: Quota { flac: 1, aac: 0 },
            lane: Some("pro".into()),
            query: Some("sant bassface".into()),
            n_candidates: 3,
            chosen: Some(Row {
                id: Some("9999".into()),
                title: "Bassface".into(),
                mix_name: "Original Mix".into(),
                artist: "Sant".into(),
                duration: Some(242.0),
                ..Default::default()
            }),
            gates: None,
            day: 1,
            pending_confirm: false,
            sc_yt_expected: false,
            strict: false,
        }
    }

    #[test]
    fn fmt_dur_rounds_and_pads() {
        assert_eq!(fmt_dur(Some(234.4)), "3:54");
        assert_eq!(fmt_dur(Some(60.0)), "1:00");
        assert_eq!(fmt_dur(Some(5.6)), "0:06");
        assert_eq!(fmt_dur(None), "");
    }

    #[test]
    fn plan_row_bp_pair_and_quota() {
        let r = routed_basic();
        let p = plan_row(0, &r, true, false, "");
        assert_eq!(p.idx, 1);
        assert_eq!(p.from, Platform::Beatport);
        assert_eq!(p.before, "Sant - Bassface (Original Mix)");
        assert_eq!(p.after, "Bassface \u{2014} Original Mix");
        assert_eq!(p.fmt, "FLAC");
        assert_eq!(p.quota, "credit full");
        assert_eq!(p.sc_dur.as_deref(), Some("4:02"));
        assert_eq!(p.bp_dur.as_deref(), Some("4:02"));
        assert_eq!(p.tier, MatchTier::Exact);
        assert!(!p.dup);
        assert!(p.fate.is_empty());
    }

    #[test]
    fn plan_row_rejected_weak_falls_back_to_sc() {
        let mut r = routed_basic();
        r.tier = Some(MatchTier::Weak);
        r.source = Source::BpFlac;
        let p = plan_row(0, &r, false, false, ""); // rejected → conf false
        assert_eq!(p.from, Platform::SoundCloud); // SC fallback badge
        assert_eq!(p.quota, "F \u{2192} SC");
        assert_eq!(p.fate, "weak \u{2192} SC");
        assert_eq!(p.bp_dur.as_deref(), Some("\u{2014}"));
    }

    #[test]
    fn plan_row_from_badge_and_entry_plat() {
        // A Go+/DRM SC row: the from badge reads the DELIVERY - YouTube -
        // even though the entry is a SoundCloud upload (the rejected row's
        // quota reads F -> YT).
        let mut r = routed_basic();
        r.source = Source::Sc;
        r.tier = None;
        r.chosen = None;
        r.sc_yt_expected = true;
        let p = plan_row(0, &r, false, false, "");
        assert_eq!(p.from, Platform::YouTube); // delivery: YT despite the SC entry
        assert_eq!(p.quota, "F \u{2192} YT");

        // A pasted YouTube URL: from AND entry are YouTube.
        let mut r2 = routed_basic();
        r2.source = Source::Sc;
        r2.tier = None;
        r2.chosen = None;
        r2.sc_yt_expected = true;
        r2.entry.url = "https://youtu.be/abc123".into();
        let p2 = plan_row(0, &r2, true, false, "");
        assert_eq!(p2.from, Platform::YouTube);
        assert_eq!(p2.entry_plat, Platform::YouTube);

        // The compare bar's left card labels the upload, not the delivery:
        // a SC-playlist row that matched a BP variant is still a SoundCloud
        // entry even though the from badge (the delivery) reads BP.
        let p0 = plan_row(0, &routed_basic(), true, false, "");
        assert_eq!(p0.from, Platform::Beatport);
        assert_eq!(p0.entry_plat, Platform::SoundCloud);

        // A pasted Beatport link: the entry is Beatport too.
        let mut r3 = routed_basic();
        r3.entry.url = "https://beatport.com/track/x/1".into();
        let p3 = plan_row(0, &r3, true, false, "");
        assert_eq!(p3.entry_plat, Platform::Beatport);
    }

    #[test]
    fn source_label_maps_providers() {
        // the strip's right card labels the delivery's actual provider: the
        // pro lane's engine hit can come from TIDAL, not beatport.com.
        assert_eq!(source_label("tidal"), "TIDAL");
        assert_eq!(source_label("beatport"), "BEATPORT");
        assert_eq!(source_label(""), "BEATPORT");
        assert_eq!(source_label("  Qobuz "), "QOBUZ");
        assert_eq!(source_label("deezer"), "DEEZER");
        assert_eq!(source_label("some new source"), "SOME NEW SOURCE");
    }

    #[test]
    fn bp_source_carries_the_variant_provider() {
        let mut r = routed_basic();
        r.chosen.as_mut().unwrap().source = "tidal".into();
        let p = plan_row(0, &r, true, false, "");
        assert_eq!(p.bp_source, "tidal");
        assert!(!p.bp_title.is_empty());

        // no candidate: no provider to label.
        let mut r2 = routed_basic();
        r2.chosen = None;
        let p2 = plan_row(0, &r2, false, false, "");
        assert_eq!(p2.bp_source, "");
    }

    #[test]
    fn plan_row_strip_fields() {
        // clean BP match: the compare card's lines come from the routed
        // entry and the chosen variant; nothing pending, no buttons.
        let r = routed_basic();
        let p = plan_row(0, &r, true, false, "");
        assert_eq!(p.sc_sub, "Sant \u{00b7} 4:02");
        assert_eq!(p.bp_title, "Bassface \u{2014} Original Mix");
        assert_eq!(p.bp_sub1, "Sant");
        assert_eq!(p.bp_sub2, "4:02 \u{00b7} FLAC");
        assert!(!p.weak_pending);

        // weak + pending_confirm: the strip's confirm buttons light up.
        let mut r2 = routed_basic();
        r2.tier = Some(MatchTier::Weak);
        r2.pending_confirm = true;
        let p2 = plan_row(0, &r2, true, false, "");
        assert!(p2.weak_pending);
        assert!(!p2.bp_title.is_empty());

        // rejected weak → SC as-is: no BP card, no buttons.
        let mut r3 = routed_basic();
        r3.tier = Some(MatchTier::Weak);
        let p3 = plan_row(0, &r3, false, false, "");
        assert!(p3.bp_title.is_empty());
        assert!(!p3.weak_pending);
    }

    #[test]
    fn plan_row_ask_parenthetical_cut() {
        let mut r = routed_basic();
        r.entry.title = "Sant - Bassface (Original Mix) [FREE DL]".into();
        r.source = Source::Sc;
        r.tier = None;
        r.format = "best".into();
        let p = plan_row(0, &r, true, false, "");
        assert_eq!(p.from, Platform::SoundCloud);
        assert_eq!(p.from, Platform::SoundCloud);
        assert_eq!(p.fmt, "MP3");
        // the ask token locates the parenthetical; cut_from marks it
        if let Some(cut) = p.cut_from {
            assert!(p.before[cut..].starts_with('('));
        }
    }

    #[test]
    fn plan_row_dup_chip() {
        let r = routed_basic();
        let p = plan_row(
            0,
            &r,
            true,
            true,
            "already in library \u{2014} C:\\Music \u{00b7} flac \u{00b7} Sant - Bassface.flac",
        );
        assert!(p.dup);
        assert_eq!(p.after_ask.as_deref(), Some("dup"));
        assert!(p.fate.contains("duplicate"));
        // R3: the reason rides the row - chip hover + pill read it
        assert!(p.skip_why.contains("C:\\Music"));
        assert!(p.skip_why.ends_with("Sant - Bassface.flac"));
    }

    #[test]
    fn doc_shape() {
        let r = routed_basic();
        let cfg = Config::default();
        let pol = Policy::from_cfg(&cfg);
        let doc = PlanDoc::new(
            &[r],
            &pol,
            json!({"stream": null, "pro": "ok"}),
            1,
            &Quota { flac: 1, aac: 0 },
            &[],
        );
        let v = doc.to_json();
        assert_eq!(v["engine_version"], "0.1.0");
        assert_eq!(v["summary"]["total"], 1);
        assert_eq!(v["summary"]["bp_flac"], 1);
        assert_eq!(v["summary"]["searched"], 1);
        assert_eq!(v["rows"][0]["source"], "BP-FLAC");
        assert_eq!(v["rows"][0]["tier"], "EXACT");
        assert_eq!(v["rows"][0]["entry"]["title"], "Sant - Bassface (Original Mix)");
        assert_eq!(v["rows"][0]["chosen_variant"]["id"], "9999");
        assert_eq!(v["spread"][0], "day 1: 1 BP-FLAC");
        assert!(v["policy"]["quota_used_after"]["flac"] == 1);
        assert!(doc.generated.len() == 19);
    }

    #[test]
    fn plan_row_gate() {
        let mut r = routed_basic();
        r.entry.title = "droploud-gate-123".into();
        r.entry.url = "https://www.droploud.com/track/123".into();
        r.entry.gate = Some("droploud".into());
        r.source = Source::ScGate;
        r.format = "original".into();
        r.tier = None;
        r.reason = "gated droploud page \u{2192} gate-dl".into();
        let p = plan_row(0, &r, true, false, "");
        assert!(p.gate);
        assert_eq!(p.gate_provider.as_deref(), Some("droploud"));
        assert_eq!(p.from, Platform::SoundCloud);
        assert_eq!(p.entry_plat, Platform::SoundCloud);
        assert_eq!(p.fmt, "ORIGINAL");
        assert_eq!(p.quota, "as-is"); // unmetered
        assert!(p.fate.contains("gate"));
        // build() defaults gate rows to accepted
        let plan = Plan::build(
            &[r],
            &Config::default(),
            json!({}),
            0,
            &Quota::default(),
            &[],
        );
        assert_eq!(plan.conf, vec![true]);
        let (bp, sc, yt, gate, weak, dup) = plan.counts();
        assert_eq!((bp, sc, yt, gate, weak, dup), (0, 1, 0, 1, 0, 0));
    }

    #[test]
    fn plan_build_counts() {
        let cfg = Config::default();
        let rows = vec![routed_basic()];
        let plan = Plan::build(&rows, &cfg, json!({}), 1, &Quota::default(), &[]);
        let (bp, sc, yt, gate, weak, dup) = plan.counts();
        assert_eq!((bp, sc, yt, gate, weak, dup), (1, 0, 0, 0, 0, 0));
        assert_eq!(plan.conf, vec![true]);
        assert!(plan.doc.is_some());
    }

    #[test]
    fn plan_build_r3_dup_reason() {
        let cfg = Config::default();
        let rows = vec![routed_basic()];
        let hits = vec![Some(LibraryHit {
            folder: PathBuf::from("C:\\Music"),
            kind: "flac".into(),
            fname: "Sant - Bassface (Original Mix).flac".into(),
        })];
        let plan = Plan::build(&rows, &cfg, json!({}), 1, &Quota::default(), &hits);
        let (_, _, _, _, _, dup) = plan.counts();
        assert_eq!(dup, 1);
        assert!(plan.rows[0].skip_why.contains("C:\\Music"));
        assert!(plan.rows[0].skip_why.contains("Sant - Bassface (Original Mix).flac"));
        let v = plan.doc.as_ref().expect("doc").to_json();
        assert_eq!(v["summary"]["dup"], 1);
        assert_eq!(v["rows"][0]["dup"], true);
        assert!(v["rows"][0]["skip_why"]
            .as_str()
            .unwrap()
            .contains("Sant"));
    }

    // -------------------------------------------------- R2 plan persistence

    #[test]
    fn known_match_round_trips_through_json() {
        let k = KnownMatch {
            source: Source::BpFlac,
            chosen: Some(Row {
                id: Some("ti_558124645".into()),
                title: "USH".into(),
                ..Default::default()
            }),
            tier: Some(MatchTier::Weak),
            format: "flac".into(),
            reason: "gate ok".into(),
        };
        let mut map = HashMap::new();
        map.insert("u1".to_string(), k);
        let back = matches_from_json(&matches_to_json(&map));
        let g = back.get("u1").expect("url kept");
        assert_eq!(g.source, Source::BpFlac);
        assert_eq!(
            g.chosen.as_ref().and_then(|c| c.id.as_deref()),
            Some("ti_558124645")
        );
        assert_eq!(g.tier, Some(MatchTier::Weak));
        assert_eq!(g.format, "flac");
        assert_eq!(g.reason, "gate ok");
    }

    #[test]
    fn load_known_reads_rows_and_drops_skips() {
        // a doc with one BP-FLAC row + one SKIP row: only the BP row is kept
        let doc = json!({
            "rows": [
                { "entry": { "url": "u1" }, "source": "BP-FLAC", "format": "flac",
                  "tier": "STRONG", "reason": "ok",
                  "chosen_variant": { "id": "9999", "title": "T" } },
                { "entry": { "url": "u2" }, "source": "SKIP", "format": "best",
                  "tier": "NONE", "reason": "nothing", "chosen_variant": null }
            ]
        });
        let dir = std::env::temp_dir().join("bpdl_r2_load_known");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bp-plan-last.json");
        std::fs::write(&path, serde_json::to_string(&doc).unwrap()).unwrap();
        let map = load_known(&path);
        assert_eq!(map.len(), 1, "only the BP-FLAC row survives");
        let g = map.get("u1").expect("u1");
        assert_eq!(g.source, Source::BpFlac);
        assert_eq!(g.chosen.as_ref().and_then(|c| c.id.as_deref()), Some("9999"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_pin_wins_over_fresh_match() {
        let mut r = routed_basic(); // BpFlac / Exact / chosen 9999
        let mut pins = HashMap::new();
        pins.insert(
            r.entry.url.clone(),
            KnownMatch {
                source: Source::BpAac,
                chosen: Some(Row {
                    id: Some("pinned".into()),
                    ..Default::default()
                }),
                tier: Some(MatchTier::Weak),
                format: "aac".into(),
                reason: "pinned".into(),
            },
        );
        let out = merge_routed(vec![r], &HashMap::new(), &pins);
        assert_eq!(out[0].source, Source::BpAac);
        assert_eq!(
            out[0].chosen.as_ref().and_then(|c| c.id.as_deref()),
            Some("pinned")
        );
        assert_eq!(out[0].tier, Some(MatchTier::Weak));
    }

    #[test]
    fn merge_no_match_keeps_known() {
        let mut r = routed_basic();
        r.source = Source::Skip;
        r.tier = Some(MatchTier::None); // the no-match stamp
        r.chosen = None;
        let mut known = HashMap::new();
        known.insert(
            r.entry.url.clone(),
            KnownMatch {
                source: Source::BpFlac,
                chosen: Some(Row {
                    id: Some("old".into()),
                    ..Default::default()
                }),
                tier: Some(MatchTier::Strong),
                format: "flac".into(),
                reason: "prev plan".into(),
            },
        );
        let out = merge_routed(vec![r], &known, &HashMap::new());
        assert_eq!(out[0].source, Source::BpFlac);
        assert_eq!(
            out[0].chosen.as_ref().and_then(|c| c.id.as_deref()),
            Some("old")
        );
        assert_eq!(out[0].tier, Some(MatchTier::Strong));
    }

    #[test]
    fn merge_fresh_match_passes_through() {
        // a fresh EXACT match is not replaced by the old known match
        let mut r = routed_basic();
        r.chosen = Some(Row {
            id: Some("fresh".into()),
            ..Default::default()
        });
        let mut known = HashMap::new();
        known.insert(
            r.entry.url.clone(),
            KnownMatch {
                source: Source::Sc,
                chosen: Some(Row {
                    id: Some("old".into()),
                    ..Default::default()
                }),
                tier: None,
                format: "best".into(),
                reason: "prev".into(),
            },
        );
        let out = merge_routed(vec![r], &known, &HashMap::new());
        assert_eq!(out[0].source, Source::BpFlac);
        assert_eq!(
            out[0].chosen.as_ref().and_then(|c| c.id.as_deref()),
            Some("fresh")
        );
    }

    #[test]
    fn merge_unstamped_skip_without_known_passes_through() {
        // never tier-stamped (None), NOT a no-match (Some(None)): stays Skip
        let mut r = routed_basic();
        r.source = Source::Skip;
        r.tier = None;
        r.chosen = None;
        let out = merge_routed(vec![r], &HashMap::new(), &HashMap::new());
        assert_eq!(out[0].source, Source::Skip);
        assert!(out[0].chosen.is_none());
    }

    #[test]
    fn pins_save_load_round_trip() {
        let dir = std::env::temp_dir().join("bpdl_r2_pins");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bp-plan-pins.json");
        let mut pins = HashMap::new();
        pins.insert(
            "u1".to_string(),
            KnownMatch {
                source: Source::BpFlac,
                chosen: Some(Row {
                    id: Some("ti_1".into()),
                    ..Default::default()
                }),
                tier: Some(MatchTier::Weak),
                format: "flac".into(),
                reason: "pinned".into(),
            },
        );
        save_pins(&path, &pins).unwrap();
        let back = load_pins(&path);
        assert_eq!(back.len(), 1);
        let g = back.get("u1").unwrap();
        assert_eq!(g.source, Source::BpFlac);
        assert_eq!(g.chosen.as_ref().and_then(|c| c.id.as_deref()), Some("ti_1"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}