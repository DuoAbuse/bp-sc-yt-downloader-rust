//! Plan building: tracks in, routed plan rows out.
#![allow(dead_code)] // plan builder wired up in phase 2 (engine runners)

use crate::model::{MatchTier, PlanRow, Platform, Track};
use crate::{config::Config, routing};

#[derive(Default)]
pub struct Plan {
    pub rows: Vec<PlanRow>,
}

impl Plan {
    /// Plan-bar chip counts: (bp, sc, yt, weak, dup).
    pub fn counts(&self) -> (usize, usize, usize, usize, usize) {
        let bp = self.rows.iter().filter(|r| r.from == Platform::Beatport).count();
        let sc = self.rows.iter().filter(|r| r.from == Platform::SoundCloud).count();
        let yt = self.rows.iter().filter(|r| r.from == Platform::YouTube).count();
        let weak = self.rows.iter().filter(|r| r.tier.is_weak()).count();
        let dup = self.rows.iter().filter(|r| r.dup).count();
        (bp, sc, yt, weak, dup)
    }

    /// Foundation build: one row per track, routed by the stub router.
    /// Replaced row-by-row as the engines are ported (plan overlay parity).
    pub fn build(tracks: &[Track], cfg: &Config) -> Self {
        let rows = tracks
            .iter()
            .enumerate()
            .map(|(i, t)| PlanRow {
                idx: i + 1,
                from: routing::route(t, cfg),
                before: format!("{} - {}", t.artist, t.title),
                cut_from: None,
                after: t.title.clone(),
                ask: None,
                after_ask: None,
                sc_dur: None,
                bp_dur: None,
                fmt: cfg.format.clone(),
                quota: "as-is".into(),
                why: "foundation stub - engines pending".into(),
                tier: MatchTier::Strong,
                dup: false,
            })
            .collect();
        Self { rows }
    }
}