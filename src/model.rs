//! Core data model: platforms, tracks, plan rows, match tiers.
#![allow(dead_code)] // Track/MatchTier helpers wired up in phase 2

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Platform {
    Beatport,
    SoundCloud,
    YouTube,
}

impl Platform {
    pub fn code(self) -> &'static str {
        match self {
            Platform::Beatport => "BP",
            Platform::SoundCloud => "SC",
            Platform::YouTube => "YT",
        }
    }

    pub fn from_code(s: &str) -> Option<Self> {
        match s {
            "BP" => Some(Platform::Beatport),
            "SC" => Some(Platform::SoundCloud),
            "YT" => Some(Platform::YouTube),
            _ => None,
        }
    }
}

/// Match tier from the SC/BP candidate comparison (pyw `scyt_match`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum MatchTier {
    Exact,
    Strong,
    Weak,
}

impl MatchTier {
    pub fn is_weak(self) -> bool {
        matches!(self, MatchTier::Weak)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Track {
    pub platform: Platform,
    pub title: String,
    pub artist: String,
    pub url: String,
    pub duration_s: Option<u32>,
}

/// One row of the download plan - the overlay's row spec, in Rust.
/// `before`/`after` follow the v2.3.9 render rule: the span of `before`
/// after the common prefix with `after` paints red, no strikethrough;
/// `ask` gets the amber dotted underline.
#[derive(Clone, Debug)]
pub struct PlanRow {
    pub idx: usize,
    pub from: Platform,
    pub before: String,
    /// Index in `before` where the red span starts (the removed label);
    /// None = nothing cuts red.
    pub cut_from: Option<usize>,
    pub after: String,
    pub ask: Option<String>,
    /// Chip rendered after `after`, e.g. "ask" or "dup".
    pub after_ask: Option<String>,
    pub sc_dur: Option<String>,
    pub bp_dur: Option<String>,
    pub fmt: String,
    pub quota: String,
    pub why: String,
    pub tier: MatchTier,
    pub dup: bool,
}