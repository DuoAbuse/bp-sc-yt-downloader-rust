//! Source routing: which engine delivers each track.
#![allow(dead_code)] // stubs wired up in phase 2 (engine runners)

use crate::{config::Config, model::{Platform, Track}};

/// Overflow behaviour when Beatport misses (grill round 1).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Overflow {
    #[default]
    Sc,
    Aac,
    Wait,
}

impl Overflow {
    pub fn from_str(s: &str) -> Self {
        match s {
            "aac" => Overflow::Aac,
            "wait" => Overflow::Wait,
            _ => Overflow::Sc,
        }
    }
}

/// Stub router: YouTube stays YouTube; everything else follows lane/flags.
/// The real port brings the WEAK-edit ask, duration tolerance and the
/// quota-aware candidate comparison (pyw `source_router` + `scyt_match`).
pub fn route(t: &Track, cfg: &Config) -> Platform {
    if t.platform == Platform::YouTube {
        return Platform::YouTube;
    }
    if cfg.beatport_only {
        return Platform::Beatport;
    }
    match cfg.lane.as_str() {
        "pro_demo" => Platform::SoundCloud,
        _ => t.platform,
    }
}