//! Source routing: which engine delivers each track.
//!
//! Port of the pyw `source_router.py` decision layer: policy normalization
//! (DEFAULTS ← config overrides), the per-entry route decision (`_sc_row`,
//! `_route_bp` and the `plan_rows` loop body), and the plan summary
//! (`_summarize`). I/O — search, SC resolve, dup probe — lives in the
//! matcher worker; this module is pure logic, so the quota/overflow/weak
//! rules are unit-testable without a network.
//!
//! Reason strings are verbatim ports (the plan table's Why column reads
//! them): "; FLAC quota full → Beatport AAC 256", "; FLAC+AAC quotas full",
//! " → SoundCloud", " → skipped (returns next window)", "; WEAK →
//! plan-preview confirm", "no BP match → SoundCloud", "no BP match →
//! skipped (bp_only|no SoundCloud opt-in)", "edit mismatch (SC '%s' vs BP
//! '%s')", "source_mode=sc_only", "no title to search (DRM/unresolved at
//! extraction)".

use crate::config::Config;
use crate::gate::{GateResult, Gates};
use crate::model::{MatchTier, Row, ScEntry};

// --------------------------------------------------------------------------
// policy
// --------------------------------------------------------------------------

/// Quota counters (pyw `quota_used` / `quota_cost` dicts).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quota {
    pub flac: i64,
    pub aac: i64,
}

/// pyw `normalize_policy` output, Rust-shaped. `bp_lane` carries the pyw
/// label (auto|stream|pro); the bp_client reads `cfg.lane` itself.
#[derive(Clone, Debug)]
pub struct Policy {
    pub source_mode: String, // auto | bp_first | sc_only | bp_only
    pub bp_lane: String,     // auto | stream | pro
    pub auto_weak: bool,
    pub weak_edit_sc: bool,
    pub duration_tol: f64,
    pub bp_throttle: f64,
    pub bp_only: bool,
    /// Opt-in overflow steps (rev-4.1): resolution order is fixed
    /// aac → sc regardless of list order; anything unknown is dropped.
    pub steps: Vec<String>,
    pub subfolder: String, // playlist | flat
    pub quota_flac_limit: i64,
    pub quota_aac_limit: i64,
    pub quota_used: Quota,
    /// Derived (preview §4): nothing but FLAC/skip can land when both
    /// opt-in steps are absent.
    pub strict: bool,
}

/// pyw LEGACY_OVERFLOW: the four rev-3 preset strings → step lists.
fn normalize_steps(raw: &str) -> Vec<String> {
    match raw {
        "flac" | "wait" => Vec::new(),
        "aac" => vec!["aac".to_string()],
        "sc" => vec!["sc".to_string()],
        _ => Vec::new(),
    }
}

impl Policy {
    /// DEFAULTS ← config. The lane mapping is my_streaming→stream,
    /// pro_demo→pro; source_mode reads the config (R4-C added the knob -
    /// the GUI keeps "auto", the CLI can set it), unknown values fall
    /// back to "auto" like the pyw's.
    pub fn from_cfg(cfg: &Config) -> Self {
        let bp_lane = match cfg.lane.as_str() {
            "my_streaming" => "stream",
            "pro_demo" => "pro",
            _ => "auto",
        }
        .to_string();
        let source_mode = match cfg.source_mode.trim() {
            "bp_first" | "sc_only" | "bp_only" => cfg.source_mode.trim().to_string(),
            _ => "auto".to_string(),
        };
        let steps = normalize_steps(&cfg.overflow);
        let strict = steps.is_empty();
        // pyw `_router_policy` @7592: the quota base rides the policy read -
        // rolled lazily so a session open across midnight never plans
        // (or re-routes a retry) against yesterday's counts.
        let mut q = cfg.bp_quota.clone();
        q.roll();
        Self {
            source_mode,
            bp_lane,
            auto_weak: cfg.auto_confirm_weak,
            weak_edit_sc: cfg.weak_edit_to_sc,
            duration_tol: cfg.duration_tol_s,
            bp_throttle: cfg.bp_throttle_s,
            bp_only: cfg.beatport_only,
            steps,
            subfolder: if cfg.subfolder_per_playlist {
                "playlist"
            } else {
                "flat"
            }
            .to_string(),
            quota_flac_limit: 10,
            quota_aac_limit: 50,
            quota_used: Quota { flac: q.flac, aac: q.aac },
            strict,
        }
    }

    pub fn has_step(&self, step: &str) -> bool {
        self.steps.iter().any(|s| s == step)
    }
}

// --------------------------------------------------------------------------
// routed rows
// --------------------------------------------------------------------------

/// pyw row["source"]: the delivering engine.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    BpFlac,
    BpAac,
    Sc,
    /// A gate address (Hypeddit/Droploud/…): the sc-gate-dl CLI walks the
    /// gate and delivers the SC original. Unmetered - no BP search, no
    /// quota, format "original".
    ScGate,
    Skip,
    /// Dormant since rev-4.1 — nothing emits WAIT; kept for the summary.
    Wait,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::BpFlac => "BP-FLAC",
            Source::BpAac => "BP-AAC",
            Source::Sc => "SC",
            Source::ScGate => "SC-GATE",
            Source::Skip => "SKIP",
            Source::Wait => "WAIT",
        }
    }

    pub fn is_bp(self) -> bool {
        matches!(self, Source::BpFlac | Source::BpAac)
    }

    pub fn is_gate(self) -> bool {
        self == Source::ScGate
    }
}

/// One planned row before the _render_plan conversion (pyw row dict).
/// `tier` None = pyw's `""` (an SC row the loop never tier-stamped).
#[derive(Clone, Debug)]
pub struct Routed {
    pub idx: String,
    pub entry: ScEntry,
    pub source: Source,
    pub format: String, // flac | aac | best
    pub tier: Option<MatchTier>,
    pub reason: String,
    pub quota_cost: Quota,
    pub lane: Option<String>,
    pub query: Option<String>,
    pub n_candidates: usize,
    pub chosen: Option<Row>,
    pub gates: Option<Gates>,
    pub day: i64,
    pub pending_confirm: bool,
    pub sc_yt_expected: bool,
    pub strict: bool,
}

/// pyw `_sc_row`: a SoundCloud-path row (source SC, format best-available).
fn sc_row(idx: &str, entry: &ScEntry, reason: &str) -> Routed {
    Routed {
        idx: idx.to_string(),
        entry: entry.clone(),
        source: Source::Sc,
        format: "best".into(),
        tier: None,
        reason: reason.to_string(),
        quota_cost: Quota::default(),
        lane: None,
        query: None,
        n_candidates: 0,
        chosen: None,
        gates: None,
        day: 1,
        pending_confirm: false,
        // A DRM *or* Go+ entry expects a SC→YT delivery; the plan shows
        // YouTube and the dispatch skips the SC attempt entirely.
        sc_yt_expected: entry.drm || entry.go_plus,
        strict: false,
    }
}

/// The gate lane: a pasted gate address routes here before any search -
/// the file only exists after the fork's CLI walks the gate, so the row
/// carries the provider in its reason, format "original", no quota.
fn gate_row(idx: &str, entry: &ScEntry, provider: &str) -> Routed {
    let mut row = sc_row(idx, entry, &format!("gated {provider} page → gate-dl"));
    row.source = Source::ScGate;
    row.format = "original".into();
    row.sc_yt_expected = false; // the CLI delivers the SC original, not YT
    row
}

/// pyw `_route_bp`: decide a confirmed BP row's source/format/quota.
/// `consume` false (pending-WEAK proposals) computes the quota impact
/// WITHOUT consuming it — the F4 confirm path re-routes with consume=true.
pub fn route_bp(
    pol: &Policy,
    idx: &str,
    entry: &ScEntry,
    res: &GateResult,
    quota: &mut Quota,
    consume: bool,
) -> Routed {
    let mut row = Routed {
        idx: idx.to_string(),
        entry: entry.clone(),
        source: Source::Skip, // set below on every path
        format: String::new(),
        tier: Some(res.tier),
        reason: res.reason.clone(),
        quota_cost: Quota::default(),
        lane: res.lane.clone(),
        query: Some(res.query.clone()),
        n_candidates: res.n_candidates,
        chosen: res.chosen.clone(),
        gates: Some(res.gates.clone()),
        day: 1,
        pending_confirm: false,
        sc_yt_expected: false,
        strict: pol.strict,
    };
    if res.lane.as_deref() != Some("pro") {
        // Lane 2 (stream) — unmetered, FLAC (§4.1-4.2). lane None with
        // rows is impossible (search returns rows only via a lane), but
        // degrade to FLAC-unmetered rather than crash.
        row.source = Source::BpFlac;
        row.format = "flac".into();
        return row;
    }
    // Lane 1 (PRO demo) — metered.
    let flac_left = pol.quota_flac_limit - quota.flac;
    if flac_left > 0 {
        row.source = Source::BpFlac;
        row.format = "flac".into();
        if consume {
            quota.flac += 1;
        }
        row.quota_cost = Quota { flac: 1, aac: 0 };
        return row;
    }
    // FLAC quota full → overflow resolution (rev-4.1, preview §4): the
    // opt-in list resolves "aac" first (its own 50/day allowance), then
    // "sc", then SKIP. Skipped rows return on the next run.
    let aac_left = pol.quota_aac_limit - quota.aac;
    if pol.has_step("aac") && aac_left > 0 {
        row.source = Source::BpAac;
        row.format = "aac".into();
        row.quota_cost = Quota { flac: 0, aac: 1 };
        if consume {
            quota.aac += 1;
        }
        row.reason.push_str("; FLAC quota full → Beatport AAC 256");
        return row;
    }
    // The quota-full clause rides the overflow/skip even with no aac
    // opt-in: it says WHY the row cannot take FLAC (the strict test pins
    // the wording).
    if aac_left <= 0 {
        row.reason.push_str("; FLAC+AAC quotas full");
    }
    if pol.has_step("sc") {
        row.source = Source::Sc;
        row.format = "best".into();
        row.reason.push_str(" → SoundCloud");
        return row;
    }
    row.source = Source::Skip;
    row.format = "flac".into();
    row.reason.push_str(" → skipped (returns next window)");
    row
}

/// pyw `plan_rows` loop body for ONE entry: the route decision given the
/// gate result. `res` None = the entry never searches (sc_only or titleless).
/// Quota mutation + `searched` tally stay with the caller (the matcher).
pub fn route_one(
    pol: &Policy,
    idx: &str,
    entry: &ScEntry,
    res: Option<&GateResult>,
    quota: &mut Quota,
    auto: bool,
) -> Routed {
    let title = entry.title.trim();
    // --- gate addresses never search: the fork's CLI owns the delivery
    if let Some(provider) = entry.gate.as_deref() {
        return gate_row(idx, entry, provider);
    }
    // --- sc_only / titleless entries never search
    let will_search = !title.is_empty() && pol.source_mode != "sc_only";
    if !will_search {
        let reason = if pol.source_mode == "sc_only" {
            "source_mode=sc_only"
        } else {
            "no title to search (DRM/unresolved at extraction)"
        };
        return sc_row(idx, entry, reason);
    }
    let res = res.expect("searched entry needs a gate result");
    if matches!(res.tier, MatchTier::Exact | MatchTier::Strong) {
        return route_bp(pol, idx, entry, res, quota, true);
    }
    if res.tier == MatchTier::Weak {
        // Edit-mismatch rule (weak_edit_sc): the SC title names an edit,
        // the best BP row names a different one — a different recording,
        // not a close variant. The SC file IS the right edit: route it
        // to SC (SKIP under bp_only / no SC opt-in, the same derivation
        // as a no-match) instead of proposing BP.
        if pol.weak_edit_sc && res.edit_mismatch {
            let g = &res.gates;
            let edit_sc = if g.edit_sc.is_empty() { "?" } else { &g.edit_sc };
            let edit_bp = if g.edit_bp.is_empty() { "?" } else { &g.edit_bp };
            let why = format!("edit mismatch (SC '{edit_sc}' vs BP '{edit_bp}')");
            let mut row = if pol.bp_only || !pol.has_step("sc") {
                let opt = if pol.bp_only { "bp_only" } else { "no SoundCloud opt-in" };
                let mut r = sc_row(idx, entry, &format!("{why} → skipped ({opt})"));
                r.source = Source::Skip;
                r.sc_yt_expected = false;
                r
            } else {
                sc_row(idx, entry, &format!("{why} → SoundCloud"))
            };
            row.tier = Some(MatchTier::Weak);
            return row;
        }
        if auto || pol.auto_weak {
            return route_bp(pol, idx, entry, res, quota, true);
        }
        // pending preview-confirm: propose, don't consume (§3.4, §5.2)
        let mut row = route_bp(pol, idx, entry, res, quota, false);
        row.pending_confirm = true;
        row.reason.push_str("; WEAK → plan-preview confirm");
        return row;
    }
    // NONE — searched, nothing convincing (§3.4). rev-4.1: the no-match
    // skip keys to the SoundCloud opt-in.
    let skip_none = pol.bp_only || !pol.has_step("sc");
    let mut row = if skip_none {
        let opt = if pol.bp_only { "bp_only" } else { "no SoundCloud opt-in" };
        let mut r = sc_row(idx, entry, &format!("no BP match → skipped ({opt})"));
        r.source = Source::Skip;
        r.sc_yt_expected = false;
        r
    } else if entry.go_plus {
        // Go+ rows deliver through YouTube (the SC transcodings are
        // encrypted-hls), so the reason names the delivering platform.
        sc_row(idx, entry, "no BP match → YouTube")
    } else {
        sc_row(idx, entry, "no BP match → SoundCloud")
    };
    row.tier = Some(MatchTier::None);
    row
}

// --------------------------------------------------------------------------
// summary
// --------------------------------------------------------------------------

/// pyw `_summarize` Counter (the day spread collapses to day 1 — WAIT and
/// multi-day are dormant since rev-4.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub sc: usize,
    pub sc_yt_expected: usize,
    pub gate: usize,
    pub skipped: usize,
    pub wait: usize,
    pub bp_flac: usize,
    pub bp_aac: usize,
    pub weak_pending: usize,
    pub bp_flac_pending: usize,
    pub bp_aac_pending: usize,
    pub no_match: usize,
}

pub fn summarize(rows: &[Routed]) -> Summary {
    let mut c = Summary::default();
    for r in rows {
        match r.source {
            Source::Sc => {
                c.sc += 1;
                if r.sc_yt_expected {
                    c.sc_yt_expected += 1;
                }
            }
            Source::ScGate => c.gate += 1,
            Source::Skip => c.skipped += 1,
            Source::Wait => c.wait += 1,
            Source::BpFlac => c.bp_flac += 1,
            Source::BpAac => c.bp_aac += 1,
        }
        if r.tier == Some(MatchTier::Weak) && r.pending_confirm {
            c.weak_pending += 1;
            match r.source {
                Source::BpFlac => c.bp_flac_pending += 1,
                Source::BpAac => c.bp_aac_pending += 1,
                _ => {}
            }
        }
        if r.tier == Some(MatchTier::None) {
            c.no_match += 1;
        }
    }
    c
}

/// pyw `_spread_lines` for the single-day case (the plan doc carries it).
pub fn spread_lines(rows: &[Routed]) -> Vec<String> {
    let mut bits = Vec::new();
    let count = |s: Source| rows.iter().filter(|r| r.source == s).count();
    for s in [
        Source::BpFlac,
        Source::BpAac,
        Source::Sc,
        Source::ScGate,
        Source::Skip,
        Source::Wait,
    ] {
        let n = count(s);
        if n > 0 {
            bits.push(format!("{n} {}", s.label()));
        }
    }
    vec![format!("day 1: {}", if bits.is_empty() { "-".into() } else { bits.join(", ") })]
}

// --------------------------------------------------------------------------
// tests
// --------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn pol() -> Policy {
        Policy::from_cfg(&Config::default()) // lane pro_demo, overflow "sc"
    }

    fn entry(title: &str) -> ScEntry {
        ScEntry {
            title: title.to_string(),
            ..Default::default()
        }
    }

    fn res(tier: MatchTier, lane: Option<&str>, reason: &str) -> GateResult {
        GateResult {
            tier,
            reason: reason.to_string(),
            chosen: None,
            edit_mismatch: false,
            gates: Gates::default(),
            lane: lane.map(|s| s.to_string()),
            query: "q".into(),
            n_candidates: 3,
        }
    }

    #[test]
    fn policy_from_cfg_maps_lane_and_steps() {
        let p = pol();
        assert_eq!(p.bp_lane, "pro");
        assert_eq!(p.steps, vec!["sc"]);
        assert!(!p.strict);
        assert!(p.weak_edit_sc);
        assert!(!p.auto_weak);
        let cfg = Config {
            lane: "my_streaming".into(),
            overflow: "flac".into(),
            ..Config::default()
        };
        let p = Policy::from_cfg(&cfg);
        assert_eq!(p.bp_lane, "stream");
        assert!(p.steps.is_empty());
        assert!(p.strict);
    }

    #[test]
    fn titleless_entry_is_sc_row() {
        let mut q = Quota::default();
        let e = entry("");
        let r = route_one(&pol(), "001", &e, None, &mut q, false);
        assert_eq!(r.source, Source::Sc);
        assert_eq!(r.format, "best");
        assert_eq!(r.reason, "no title to search (DRM/unresolved at extraction)");
        assert_eq!(r.tier, None);
        assert!(!r.sc_yt_expected);
        assert_eq!(q, Quota::default());
    }

    #[test]
    fn exact_stream_lane_is_unmetered_flac() {
        let mut q = Quota::default();
        let r = route_one(
            &pol(),
            "001",
            &entry("T"),
            Some(&res(MatchTier::Exact, Some("stream"), "identity + duration")),
            &mut q,
            false,
        );
        assert_eq!(r.source, Source::BpFlac);
        assert_eq!(r.format, "flac");
        assert_eq!(r.quota_cost, Quota::default());
        assert_eq!(q, Quota::default()); // unmetered
        assert_eq!(r.tier, Some(MatchTier::Exact));
    }

    #[test]
    fn exact_pro_lane_consumes_flac() {
        let mut q = Quota::default();
        let r = route_one(
            &pol(),
            "001",
            &entry("T"),
            Some(&res(MatchTier::Strong, Some("pro"), "credit ok")),
            &mut q,
            false,
        );
        assert_eq!(r.source, Source::BpFlac);
        assert_eq!(r.quota_cost, Quota { flac: 1, aac: 0 });
        assert_eq!(q, Quota { flac: 1, aac: 0 });
    }

    #[test]
    fn flac_full_sc_step_overflows_to_sc() {
        let mut q = Quota { flac: 10, aac: 0 };
        let r = route_one(
            &pol(),
            "001",
            &entry("T"),
            Some(&res(MatchTier::Exact, Some("pro"), "hit")),
            &mut q,
            false,
        );
        assert_eq!(r.source, Source::Sc);
        assert_eq!(r.format, "best");
        assert_eq!(r.reason, "hit → SoundCloud");
        assert_eq!(q.flac, 10);
    }

    #[test]
    fn flac_full_aac_step_consumes_aac() {
        let cfg = Config {
            overflow: "aac".into(),
            ..Config::default()
        };
        let mut q = Quota { flac: 10, aac: 0 };
        let r = route_one(
            &Policy::from_cfg(&cfg),
            "001",
            &entry("T"),
            Some(&res(MatchTier::Exact, Some("pro"), "hit")),
            &mut q,
            false,
        );
        assert_eq!(r.source, Source::BpAac);
        assert_eq!(r.format, "aac");
        assert_eq!(r.quota_cost, Quota { flac: 0, aac: 1 });
        assert_eq!(r.reason, "hit; FLAC quota full → Beatport AAC 256");
        assert_eq!(q.aac, 1);
    }

    #[test]
    fn both_quotas_full_strict_skips() {
        let cfg = Config {
            overflow: "flac".into(),
            ..Config::default()
        };
        let mut q = Quota { flac: 10, aac: 50 };
        let r = route_one(
            &Policy::from_cfg(&cfg),
            "001",
            &entry("T"),
            Some(&res(MatchTier::Exact, Some("pro"), "hit")),
            &mut q,
            false,
        );
        assert_eq!(r.source, Source::Skip);
        assert_eq!(
            r.reason,
            "hit; FLAC+AAC quotas full → skipped (returns next window)"
        );
    }

    #[test]
    fn weak_edit_mismatch_routes_sc() {
        let mut q = Quota::default();
        let mut r0 = res(MatchTier::Weak, Some("stream"), "weak-ish");
        r0.edit_mismatch = true;
        r0.gates.edit_sc = "Original Mix".into();
        r0.gates.edit_bp = "Extended Mix".into();
        let r = route_one(&pol(), "001", &entry("T"), Some(&r0), &mut q, false);
        assert_eq!(r.source, Source::Sc);
        assert_eq!(r.tier, Some(MatchTier::Weak));
        assert_eq!(
            r.reason,
            "edit mismatch (SC 'Original Mix' vs BP 'Extended Mix') → SoundCloud"
        );
        // bp_only → SKIP, sc_yt_expected false
        let cfg = Config {
            beatport_only: true,
            ..Config::default()
        };
        let r = route_one(
            &Policy::from_cfg(&cfg),
            "001",
            &entry("T"),
            Some(&r0),
            &mut q,
            false,
        );
        assert_eq!(r.source, Source::Skip);
        assert!(!r.sc_yt_expected);
        assert_eq!(
            r.reason,
            "edit mismatch (SC 'Original Mix' vs BP 'Extended Mix') → skipped (bp_only)"
        );
    }

    #[test]
    fn weak_pending_does_not_consume() {
        let mut q = Quota::default();
        let r = route_one(
            &pol(),
            "001",
            &entry("T"),
            Some(&res(MatchTier::Weak, Some("pro"), "close")),
            &mut q,
            false,
        );
        assert!(r.pending_confirm);
        assert!(r.reason.ends_with("; WEAK → plan-preview confirm"));
        assert_eq!(r.quota_cost, Quota { flac: 1, aac: 0 });
        assert_eq!(q, Quota::default()); // proposed, not consumed
    }

    #[test]
    fn weak_auto_confirm_consumes() {
        let mut q = Quota::default();
        let r = route_one(
            &pol(),
            "001",
            &entry("T"),
            Some(&res(MatchTier::Weak, Some("pro"), "close")),
            &mut q,
            true,
        );
        assert!(!r.pending_confirm);
        assert_eq!(q.flac, 1);
    }

    #[test]
    fn none_tier_routes() {
        let mut q = Quota::default();
        let r = route_one(
            &pol(),
            "001",
            &entry("T"),
            Some(&res(MatchTier::None, Some("stream"), "no candidates")),
            &mut q,
            false,
        );
        assert_eq!(r.source, Source::Sc);
        assert_eq!(r.reason, "no BP match → SoundCloud");
        assert_eq!(r.tier, Some(MatchTier::None));
        let cfg = Config {
            beatport_only: true,
            ..Config::default()
        };
        let r = route_one(
            &Policy::from_cfg(&cfg),
            "001",
            &entry("T"),
            Some(&res(MatchTier::None, Some("stream"), "no candidates")),
            &mut q,
            false,
        );
        assert_eq!(r.source, Source::Skip);
        assert_eq!(r.reason, "no BP match → skipped (bp_only)");
    }

    #[test]
    fn none_tier_go_plus_names_youtube() {
        let mut q = Quota::default();
        let mut e = entry("T");
        e.go_plus = true;
        let r = route_one(
            &pol(),
            "001",
            &e,
            Some(&res(MatchTier::None, Some("stream"), "no candidates")),
            &mut q,
            false,
        );
        assert_eq!(r.source, Source::Sc);
        assert!(r.sc_yt_expected);
        assert_eq!(r.reason, "no BP match → YouTube");
    }

    #[test]
    fn gate_entry_routes_unmetered() {
        let mut q = Quota::default();
        let mut e = entry("droploud-gate-id");
        e.gate = Some("droploud".into());
        e.drm = true; // even a DRM-marked gate row delivers the original
        let r = route_one(&pol(), "001", &e, None, &mut q, false);
        assert_eq!(r.source, Source::ScGate);
        assert_eq!(r.source.label(), "SC-GATE");
        assert!(r.source.is_gate());
        assert_eq!(r.format, "original");
        assert_eq!(r.reason, "gated droploud page → gate-dl");
        assert!(!r.sc_yt_expected);
        assert_eq!(q, Quota::default()); // unmetered
        let s = summarize(&[r.clone()]);
        assert_eq!(s.gate, 1);
        assert_eq!(spread_lines(&[r])[0], "day 1: 1 SC-GATE");
    }

    #[test]
    fn summarize_counts_every_bucket() {
        let mk = |source: Source, tier: Option<MatchTier>, pending: bool| Routed {
            idx: "1".into(),
            entry: entry("t"),
            source,
            format: "flac".into(),
            tier,
            reason: String::new(),
            quota_cost: Quota::default(),
            lane: None,
            query: None,
            n_candidates: 0,
            chosen: None,
            gates: None,
            day: 1,
            pending_confirm: pending,
            sc_yt_expected: false,
            strict: false,
        };
        let rows = vec![
            mk(Source::BpFlac, Some(MatchTier::Exact), false),
            mk(Source::BpFlac, Some(MatchTier::Weak), true),
            mk(Source::BpAac, Some(MatchTier::Strong), false),
            mk(Source::Sc, Some(MatchTier::None), false),
            mk(Source::Skip, None, false),
        ];
        let s = summarize(&rows);
        assert_eq!(s.bp_flac, 2);
        assert_eq!(s.bp_aac, 1);
        assert_eq!(s.sc, 1);
        assert_eq!(s.skipped, 1);
        assert_eq!(s.weak_pending, 1);
        assert_eq!(s.bp_flac_pending, 1);
        assert_eq!(s.no_match, 1);
        let spread = spread_lines(&rows);
        assert_eq!(spread[0], "day 1: 2 BP-FLAC, 1 BP-AAC, 1 SC, 1 SKIP");
    }
}