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

use std::path::Path;

use serde_json::{json, Value};

use crate::clean::{clean_freedl_title, uncensor_title};
use crate::config::Config;
use crate::gate::{Gates, RowInfo};
use crate::library::Library;
use crate::model::{MatchTier, PlanRow, Platform, Row, ScEntry};
use crate::routing::{self, Policy, Quota, Routed};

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
/// true, 2.2.69); `is_dup` — the folder probe answered.
pub fn plan_row(i: usize, r: &Routed, conf: bool, is_dup: bool) -> PlanRow {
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

/// One pyw row dict for the document.
fn row_json(r: &Routed) -> Value {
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
                "quota_used_after": quota_json(quota_after),
            }),
            spread: routing::spread_lines(routed),
            rows: routed.iter().map(row_json).collect(),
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
    /// * `folder` — the destination for the dup probe (pyw `_plan_dup`:
    ///   entry sub when present, else the cfg folder; phase 2 is flat).
    /// * `lanes` — meta["lanes"] from the matcher (stream/pro availability).
    /// * `searched` — how many entries ran the BP search.
    /// * `quota_after` — quota spent by the routing pass.
    pub fn build(
        routed: &[Routed],
        cfg: &Config,
        folder: &Path,
        lanes: Value,
        searched: usize,
        quota_after: &Quota,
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
        // 2.3.0: one folder-stem pass per plan, shared by every row's dup
        // probe (pyw caches stems per sub; phase 2 has one folder).
        let mut lib = Library::default();
        let dup: Vec<bool> = routed
            .iter()
            .map(|r| {
                let title = r.entry.title.trim();
                if title.is_empty() || !folder.is_dir() {
                    return false;
                }
                lib.already_on_disk(folder, title, r.entry.duration)
            })
            .collect();
        let rows = routed
            .iter()
            .enumerate()
            .map(|(i, r)| plan_row(i, r, conf[i], dup[i]))
            .collect();
        let doc = PlanDoc::new(routed, &pol, lanes, searched, quota_after);
        Self { rows, doc: Some(doc), conf }
    }

    /// The doc dump path: bp-plan-last.json beside the config file.
    pub fn dump_doc(&self) -> std::io::Result<()> {
        let doc = match &self.doc {
            Some(d) => d,
            None => return Ok(()),
        };
        let dir = Config::path();
        let dir = dir.parent().unwrap_or(Path::new("."));
        doc.dump(&dir.join("bp-plan-last.json"))
    }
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
        let p = plan_row(0, &r, true, false);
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
        let p = plan_row(0, &r, false, false); // rejected → conf false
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
        let p = plan_row(0, &r, false, false);
        assert_eq!(p.from, Platform::YouTube); // delivery: YT despite the SC entry
        assert_eq!(p.quota, "F \u{2192} YT");

        // A pasted YouTube URL: from AND entry are YouTube.
        let mut r2 = routed_basic();
        r2.source = Source::Sc;
        r2.tier = None;
        r2.chosen = None;
        r2.sc_yt_expected = true;
        r2.entry.url = "https://youtu.be/abc123".into();
        let p2 = plan_row(0, &r2, true, false);
        assert_eq!(p2.from, Platform::YouTube);
        assert_eq!(p2.entry_plat, Platform::YouTube);

        // The compare bar's left card labels the upload, not the delivery:
        // a SC-playlist row that matched a BP variant is still a SoundCloud
        // entry even though the from badge (the delivery) reads BP.
        let p0 = plan_row(0, &routed_basic(), true, false);
        assert_eq!(p0.from, Platform::Beatport);
        assert_eq!(p0.entry_plat, Platform::SoundCloud);

        // A pasted Beatport link: the entry is Beatport too.
        let mut r3 = routed_basic();
        r3.entry.url = "https://beatport.com/track/x/1".into();
        let p3 = plan_row(0, &r3, true, false);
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
        let p = plan_row(0, &r, true, false);
        assert_eq!(p.bp_source, "tidal");
        assert!(!p.bp_title.is_empty());

        // no candidate: no provider to label.
        let mut r2 = routed_basic();
        r2.chosen = None;
        let p2 = plan_row(0, &r2, false, false);
        assert_eq!(p2.bp_source, "");
    }

    #[test]
    fn plan_row_strip_fields() {
        // clean BP match: the compare card's lines come from the routed
        // entry and the chosen variant; nothing pending, no buttons.
        let r = routed_basic();
        let p = plan_row(0, &r, true, false);
        assert_eq!(p.sc_sub, "Sant \u{00b7} 4:02");
        assert_eq!(p.bp_title, "Bassface \u{2014} Original Mix");
        assert_eq!(p.bp_sub1, "Sant");
        assert_eq!(p.bp_sub2, "4:02 \u{00b7} FLAC");
        assert!(!p.weak_pending);

        // weak + pending_confirm: the strip's confirm buttons light up.
        let mut r2 = routed_basic();
        r2.tier = Some(MatchTier::Weak);
        r2.pending_confirm = true;
        let p2 = plan_row(0, &r2, true, false);
        assert!(p2.weak_pending);
        assert!(!p2.bp_title.is_empty());

        // rejected weak → SC as-is: no BP card, no buttons.
        let mut r3 = routed_basic();
        r3.tier = Some(MatchTier::Weak);
        let p3 = plan_row(0, &r3, false, false);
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
        let p = plan_row(0, &r, true, false);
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
        let p = plan_row(0, &r, true, true);
        assert!(p.dup);
        assert_eq!(p.after_ask.as_deref(), Some("dup"));
        assert!(p.fate.contains("duplicate"));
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
        let p = plan_row(0, &r, true, false);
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
            Path::new("Z:\\nope"),
            json!({}),
            0,
            &Quota::default(),
        );
        assert_eq!(plan.conf, vec![true]);
        let (bp, sc, yt, gate, weak, dup) = plan.counts();
        assert_eq!((bp, sc, yt, gate, weak, dup), (0, 1, 0, 1, 0, 0));
    }

    #[test]
    fn plan_build_counts() {
        let cfg = Config::default();
        let rows = vec![routed_basic()];
        let plan = Plan::build(&rows, &cfg, Path::new("Z:\\nope"), json!({}), 1, &Quota::default());
        let (bp, sc, yt, gate, weak, dup) = plan.counts();
        assert_eq!((bp, sc, yt, gate, weak, dup), (1, 0, 0, 0, 0, 0));
        assert_eq!(plan.conf, vec![true]);
        assert!(plan.doc.is_some());
    }
}