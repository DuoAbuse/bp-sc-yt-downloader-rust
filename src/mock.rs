//! Mock plan data - the 8 rows from design/layout-b-preview.html
//! (row 1 real plan data, rows 2-8 synthetic), plus the compare strip
//! and log lines. Replaced by real plan output as the engines are ported.

use crate::model::{MatchTier, PlanRow, Platform};

pub fn rows() -> Vec<PlanRow> {
    vec![
        PlanRow {
            idx: 1, from: Platform::Beatport,
            before: "Klangkuenstler ft. Sant - Toter Schmetterling (Original Mix)".into(),
            cut_from: None,
            after: "Toter Schmetterling (Extended Mix)".into(),
            ask: Some("(Original Mix)".into()),
            after_ask: Some("ask".into()),
            fate: "weak  \u{00b7}  ? asks".into(),
            sc_dur: Some("3:54".into()), bp_dur: Some("5:13".into()),
            fmt: "flac".into(), quota: "credit full \u{00b7} weak".into(),
            why: "credit full; same recording; |dur| 79.1s; ISRC diff; rank 0.65".into(),
            tier: MatchTier::Weak, dup: false,
        },
        PlanRow {
            idx: 2, from: Platform::Beatport,
            before: "Sant - Bassface (Original Mix)".into(),
            cut_from: Some(16),
            after: "Bassface (Original Mix)".into(),
            ask: None, after_ask: None, fate: String::new(),
            sc_dur: Some("4:02".into()), bp_dur: Some("4:02".into()),
            fmt: "flac".into(), quota: "credit full".into(),
            why: "credit full; same recording; duration match; ISRC match; rank 0.94".into(),
            tier: MatchTier::Exact, dup: false,
        },
        PlanRow {
            idx: 3, from: Platform::Beatport,
            before: "Klangkuenstler - Totenbeschauer".into(),
            after: "Totenbeschauer (Original Mix)".into(),
            cut_from: None, ask: None, after_ask: None, fate: String::new(),
            sc_dur: Some("3:58".into()), bp_dur: Some("3:58".into()),
            fmt: "flac".into(), quota: "credit full".into(),
            why: "credit full; same recording; duration match; rank 0.88".into(),
            tier: MatchTier::Strong, dup: false,
        },
        PlanRow {
            idx: 4, from: Platform::SoundCloud,
            before: "Drumcorruption - Kopfnicker".into(),
            after: "Drumcorruption - Kopfnicker".into(),
            cut_from: None, ask: None, after_ask: None, fate: String::new(),
            sc_dur: Some("3:41".into()), bp_dur: None,
            fmt: "mp3".into(), quota: "as-is".into(),
            why: "no BP match in 100 candidates; duration 3:41".into(),
            tier: MatchTier::Strong, dup: false,
        },
        PlanRow {
            idx: 5, from: Platform::SoundCloud,
            before: "Sant & Dorkeda - Rottweiler (Extended)".into(),
            cut_from: None,
            after: "Sant & Dorkeda - Rottweiler".into(),
            ask: Some("(Extended)".into()), after_ask: None,
            fate: "weak \u{2192} SC".into(),
            sc_dur: Some("4:15".into()), bp_dur: Some("4:15".into()),
            fmt: "mp3".into(), quota: "F \u{2192} SC".into(),
            why: "BP WEAK rejected - SC fallback; duration match".into(),
            tier: MatchTier::Weak, dup: false,
        },
        PlanRow {
            idx: 6, from: Platform::Beatport,
            before: "Act of Fools - Hammer".into(),
            after: "Hammer (Original Mix)".into(),
            cut_from: None, ask: None,
            after_ask: Some("dup".into()),
            fate: "duplicate".into(),
            sc_dur: Some("3:33".into()), bp_dur: Some("3:33".into()),
            fmt: "flac".into(), quota: "credit partial".into(),
            why: "duplicate of #2 - on disk, archive hit".into(),
            tier: MatchTier::Strong, dup: true,
        },
        PlanRow {
            idx: 7, from: Platform::YouTube,
            before: "Schattenfaenger - Nachtfalter (Premiere)".into(),
            cut_from: None,
            after: "Nachtfalter".into(),
            ask: Some("(Premiere)".into()), after_ask: None,
            fate: String::new(),
            sc_dur: Some("4:48".into()), bp_dur: None,
            fmt: "mp3".into(), quota: "as-is".into(),
            why: "DRM-blocked on SC - YouTube fallback; premiere label stripped".into(),
            tier: MatchTier::Strong, dup: false,
        },
        PlanRow {
            idx: 8, from: Platform::Beatport,
            before: "Acid Hans - Treiber".into(),
            after: "Treiber (Extended Mix)".into(),
            cut_from: None, ask: None, after_ask: None, fate: String::new(),
            sc_dur: Some("3:29".into()), bp_dur: Some("3:29".into()),
            fmt: "aac".into(), quota: "credit aac".into(),
            why: "FLAC quota hit - AAC 256 overflow".into(),
            tier: MatchTier::Strong, dup: false,
        },
    ]
}

pub struct CompareStrip {
    pub sc_title: &'static str,
    pub sc_sub: &'static str,
    pub bp_title: &'static str,
    pub bp_sub1: &'static str,
    pub bp_sub2: &'static str,
    pub weak: bool,
    pub sigs: &'static [&'static str],
}

/// Compare-strip data; only row 1 carries a full BP candidate compare
/// (like the preview). None = no BP candidate for that row.
pub fn strip(row_idx: usize) -> Option<CompareStrip> {
    if row_idx != 0 {
        return None;
    }
    Some(CompareStrip {
        sc_title: "Klangkuenstler ft. Sant - Toter Schmetterling",
        sc_sub: "klangkuenstler \u{00b7} 2024 \u{00b7} 3:54",
        bp_title: "Toter Schmetterling (Extended Mix)",
        bp_sub1: "Sant, KlangKuenstler \u{00b7} Outworld \u{00b7} 2025",
        bp_sub2: "156 BPM \u{00b7} 8A \u{00b7} Hard Techno \u{00b7} 5:13 \u{00b7} FLAC",
        weak: true,
        sigs: &[
            "credit full",
            "same recording",
            "duration off 79.1s",
            "ISRC diff",
            "year unknown",
            "rank 0.65",
        ],
    })
}

pub fn log() -> Vec<(String, String)> {
    vec![
        (
            "ok".into(),
            "[plan] 8 rows routed \u{2014} BP 5 \u{00b7} SC 2 \u{00b7} YT 1 \u{00b7} weak 2 pending".into(),
        ),
        (
            "dl".into(),
            "Treiber (Extended Mix) \u{2014} 62% \u{00b7} 4.1 MB/s \u{00b7} eta 11s".into(),
        ),
        ("skip".into(), "Kopfnicker \u{2014} on disk (archive hit)".into()),
        ("info".into(), "plan written \u{2014} bp-plan-last.json".into()),
    ]
}