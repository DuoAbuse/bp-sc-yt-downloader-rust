//! Core data model: platforms, tracks, plan rows, match tiers.
#![allow(dead_code)] // Track/MatchTier helpers wired up in phase 2

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Platform {
    Beatport,
    SoundCloud,
    YouTube,
}

/// A platform without a platform: the row's field default before routing
/// stamps one (PlanRow::default); never rendered.
impl Default for Platform {
    fn default() -> Self {
        Platform::Beatport
    }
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

/// Match tier from the SC/BP candidate comparison (pyw `bp_match._tier_of`).
/// `None` is a real verdict: no candidates, the credit absent from every
/// row, or nothing above EXACT/STRONG/WEAK holds — the router sends the
/// entry down its own platform lane.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum MatchTier {
    Exact,
    Strong,
    Weak,
    None,
}

/// pyw's never-stamped tier ("" / no candidates) is the default.
impl Default for MatchTier {
    fn default() -> Self {
        MatchTier::None
    }
}

impl MatchTier {
    pub fn is_weak(self) -> bool {
        matches!(self, MatchTier::Weak)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            MatchTier::Exact => "EXACT",
            MatchTier::Strong => "STRONG",
            MatchTier::Weak => "WEAK",
            MatchTier::None => "NONE",
        }
    }
}

/// The router's per-entry view of a pasted link (bp_match entry shape:
/// everything but title optional). Built from the SC resolve (ScMeta) for
/// SoundCloud links, from the link itself for BP/YT ones.
#[derive(Clone, Debug, Default)]
pub struct ScEntry {
    pub title: String,
    /// publisher_metadata.artist — the real credit line; "" when absent.
    pub artist: String,
    /// The uploader's username (SC author field).
    pub author: String,
    /// Seconds (SC duration; yt-dlp seconds for YT).
    pub duration: Option<f64>,
    pub isrc: String,
    pub bpm: Option<f64>,
    pub url: String,
    /// api-v2 track id (SC resolve); None for BP/YT links without one.
    /// pyw's `_SC_PM` per-URL id, carried on the entry for the compare
    /// strip's cover slot and the download run loop.
    pub id: Option<String>,
    /// pyw entry["drm"]: a DRM YouTube URL — the SC row it lands on expects
    /// a SC→YT delivery (sc_yt_expected).
    pub drm: bool,
    /// Go+/DRM catalog track (api-v2 serves encrypted-hls transcodings
    /// only): the SC row expects a SC→YT delivery exactly like `drm`, but
    /// the mark is known at plan time from the resolve.
    pub go_plus: bool,
    /// Upload date YYYYMMDD from the SC resolve ("" when absent) — the
    /// YT-fallback stamp writes it as the date tag.
    pub date: String,
    /// Artwork URL from the SC resolve, None when the track has none —
    /// the YT-fallback stamp embeds it as cover art.
    pub artwork_url: Option<String>,
    /// pyw ent["sub"]: the playlist sub-folder the entry was extracted with
    /// ("" flat). The confirm split groups SC jobs by (folder, sub).
    pub sub: String,
    /// pyw ent["arch"]: archive.txt inside sub, None for the flat root.
    pub arch: Option<PathBuf>,
    /// The gate provider when the pasted URL is a gate address (Hypeddit,
    /// Droploud, …) — stamped by the matcher from sc_gate::gate_provider.
    /// Some(_) routes the row to the gate lane (sc-gate-dl CLI), unmetered:
    /// no BP search, no quota, format "original".
    pub gate: Option<String>,
}

/// Canonical Beatport candidate row — both lanes normalise to this (bp_match
/// "Canonical candidate row"; superset of pro_engine.track_from_result).
/// Stringly-typed on purpose: the gate reads fields defensively
/// (`row.get(k) or ""`), and the plan row rides them straight through.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    /// Track id; None when the row carried none (id-less rows still gate).
    pub id: Option<String>,
    pub title: String,
    pub mix_name: String,
    pub artist: String,
    pub label: String,
    pub album: String,
    pub genre: String,
    pub bpm: Option<f64>,
    pub key: String,
    pub isrc: Option<String>,
    pub year: String,
    /// Parsed seconds; None when neither side said.
    pub duration: Option<f64>,
    /// The raw value before parsing ("5:34", 249000, ...).
    pub duration_raw: Option<String>,
    pub preview_url: Option<String>,
    pub stream_url: Option<String>,
    pub artwork_url: Option<String>,
    pub source: String,
    /// "stream" (lane 2, own account) | "pro" (lane 1, PRO demo).
    pub lane: String,
    /// yt_match_candidate reads channel/uploader — the artist name.
    pub channel: String,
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
/// `ask` gets the amber dotted underline. `fate` carries the delivery
/// tokens the AFTER cell appends ("weak", "weak → SC", "? asks",
/// "duplicate", joined "  ·  " - pyw's `bits`).
#[derive(Clone, Debug, Default)]
pub struct PlanRow {
    pub idx: usize,
    /// The from badge: what the run will DOWNLOAD - the delivery. BP*
    /// keeps BP, a pasted YouTube URL or a Go+/DRM SC row reads YT,
    /// everything else is SoundCloud.
    pub from: Platform,
    /// The platform of the pasted link the row came from, keyed on the
    /// entry URL - a SC-playlist row that matched a BP variant is still a
    /// SoundCloud upload. The compare bar's left card (the source) labels
    /// with this; the right card labels the delivery (`from`).
    pub entry_plat: Platform,
    pub before: String,
    /// Index in `before` where the red span starts (the removed label);
    /// None = nothing cuts red. Byte index (pyw str-index equivalent).
    pub cut_from: Option<usize>,
    pub after: String,
    pub ask: Option<String>,
    /// Chip rendered after `after`, e.g. "ask" or "dup".
    pub after_ask: Option<String>,
    /// Fate tokens after `after` ("  ·  "-joined); "" when none.
    pub fate: String,
    pub sc_dur: Option<String>,
    pub bp_dur: Option<String>,
    pub fmt: String,
    pub quota: String,
    pub why: String,
    pub tier: MatchTier,
    pub dup: bool,
    /// R3 plan-time dedup reason (pyw 2.2.63 `_plan_dup_scan`): "already in
    /// library — <folder> · <kind> · <file>" naming the first folder in scan
    /// order that carries the name. "" when the row is not a dup. The dup
    /// chip's hover and the plan bar's dup pill read it.
    pub skip_why: String,
    /// The row is a gate address (sc-gate-dl lane): the from badge still
    /// reads SoundCloud, the fate token says "gate", and the run delivers
    /// through the fork's CLI instead of yt-dlp.
    pub gate: bool,
    /// The gate provider name ("droploud", "downloadgater", ...) when the
    /// row is a gate address - stamped from the entry. The plan bar's pill
    /// tooltip breaks the gated count down by provider; the compare strip's
    /// delivery card names it under the SC-GATE label.
    pub gate_provider: Option<String>,
    /// Compare-strip data (the detail strip under the table). The SC card's
    /// title is `before`; these are its sub-line and the BP card's lines.
    /// Empty `bp_title` = no BP candidate: the strip degrades to the as-is
    /// card. `weak_pending` shows the verdict card's confirm buttons.
    pub sc_sub: String,
    pub bp_title: String,
    pub bp_sub1: String,
    pub bp_sub2: String,
    /// The chosen variant's raw provider string ("tidal", "beatport", ""
    /// when there is no candidate). The pro lane delivers whatever the
    /// engine's search hit was - the engine's catalog reaches TIDAL/QOBUZ/...
    /// too - so the strip's right card reads this and labels the delivery
    /// with the row's actual source instead of the lane name.
    pub bp_source: String,
    /// The gate's full verdict surface (R1): the compare strip's verdict
    /// card renders it per gate instead of the flat `why` string, and the
    /// candidate inspector reads its rows. Some even on NONE (the gates ran
    /// and rejected everything - the no-match card renders the rejection);
    /// None only on delivery-only rows (SC/YT/gate lanes never searched),
    /// where the verdict card degrades to the flat `why` render.
    pub gates: Option<crate::gate::Gates>,
    pub weak_pending: bool,
}