//! Configuration - every control from the original GUI, persisted as JSON.
//! Defaults follow the grill-round decisions: dark theme default with light
//! as a setting, C:\Music landing spot, random pause 1.0-1.5 s, cookies from
//! the zen browser, WEAK edit -> SC asking by default. yt-dlp/ffmpeg resolve
//! over PATH first and are only installed when missing (grill q5/q13).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// pyw cfg["bp_quota"]: the PRO daily-quota counters the plan confirmed
/// against - flac/aac counts plus the day they were counted on. The run
/// writes it at start (policy base + the pending-confirmed BP rows' costs);
/// the plan's quota gate reads it back.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct BpQuota {
    pub flac: i64,
    pub aac: i64,
    pub day: String,
}

impl BpQuota {
    /// pyw's lazy day-roll (load_cfg @5746, `_router_policy` @7592,
    /// `_router_policy_cfg`): a session left open across local midnight must
    /// not plan (or re-route a retry) against yesterday's counts - F5's
    /// retry-next-day semantics live in this roll. A new calendar day zeroes
    /// both counters and stamps the new day; the same day is a no-op.
    pub fn roll(&mut self) {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        if self.day != today {
            self.flac = 0;
            self.aac = 0;
            self.day = today;
        }
    }
}

/// A playlist the user pasted into the rail. `title` and `count` stay
/// empty/zero until the first plan fills them in (the matcher knows the
/// set title from the flat extraction); the url is the dedup key.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SavedPlaylist {
    pub url: String,
    pub title: String,
    pub count: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    // Destination
    pub save_to: String,
    pub subfolder_per_playlist: bool,
    /// Pasted playlists, newest first (pyw's playlist rail, persisted).
    pub playlists: Vec<SavedPlaylist>,
    // Output
    pub format: String,       // auto | flac | mp3 | m4a | opus | keep | mp4
    pub quality: String,      // best | 320 | 256 | 192 | 128
    pub mp3_bitrate: String,  // mp3 only
    pub embed_tags: bool,
    pub embed_cover: bool,
    // Download options
    pub retry_drm_youtube: bool,
    pub skip_downloaded: bool,
    pub random_pause: bool,
    pub pause_min: f64,
    pub pause_max: f64,
    pub retry_rate_limited: bool,
    pub cookie_source: String, // zen | firefox | chrome | edge | file
    pub cookie_file: String,
    /// The sc-gate-dl fork checkout (bun repo dir); empty = the promoted
    /// default E:\Strata Workspace\Hypeddit (sc_gate::DEFAULT_REPO).
    pub sc_gate_repo: String,
    // Routing & plan
    pub weak_edit_to_sc: bool,
    pub auto_confirm_weak: bool,
    pub beatport_aac_256: bool,
    pub beatport_only: bool,
    pub overflow: String,      // sc | aac | wait
    /// Router source mode (R4-C CLI knob; the GUI keeps "auto").
    pub source_mode: String,   // auto | bp_first | sc_only | bp_only
    pub duration_tol_s: f64,
    pub bp_throttle_s: f64,
    pub beatport_redo_flac: bool,
    pub bp_quota: BpQuota,
    // Title cleaning categories
    pub clean_freedl: bool,
    pub clean_premiere: bool,
    pub clean_credit: bool,
    pub clean_censor: bool,
    pub clean_buymark: bool,
    pub clean_official: bool,
    pub clean_promoout: bool,
    pub clean_mangled: bool,
    pub clean_fold: bool,
    // Rekordbox
    pub rekordbox_sync: bool,
    pub rekordbox_folder: String,
    // Lane + theme
    pub lane: String,          // auto | my_streaming | pro_demo
    pub theme: String,         // dark | light
}

impl Default for Config {
    fn default() -> Self {
        Self {
            save_to: r"C:\Music".into(),
            subfolder_per_playlist: true,
            playlists: Vec::new(),
            format: "auto".into(),
            quality: "best".into(),
            mp3_bitrate: "320".into(),
            embed_tags: true,
            embed_cover: true,
            retry_drm_youtube: true,
            skip_downloaded: true,
            random_pause: true,
            pause_min: 1.0,
            pause_max: 1.5,
            retry_rate_limited: true,
            cookie_source: "zen".into(),
            cookie_file: String::new(),
            sc_gate_repo: String::new(),
            weak_edit_to_sc: true,
            auto_confirm_weak: false,
            beatport_aac_256: false,
            beatport_only: false,
            overflow: "sc".into(),
            source_mode: "auto".into(),
            duration_tol_s: 10.0,
            bp_throttle_s: 0.5,
            beatport_redo_flac: false,
            bp_quota: BpQuota::default(),
            clean_freedl: true,
            clean_premiere: true,
            clean_credit: true,
            clean_censor: true,
            clean_buymark: false,
            clean_official: false,
            clean_promoout: false,
            clean_mangled: true,
            clean_fold: true,
            rekordbox_sync: false,
            rekordbox_folder: "Soundcloud Playlists".into(),
            lane: "pro_demo".into(),
            theme: "dark".into(),
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        let base = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."));
        base.join("bpdl").join("config.json")
    }

    pub fn load() -> Self {
        let mut cfg = match std::fs::read_to_string(Self::path()) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
                eprintln!("bpdl: bad config ({e}); using defaults");
                Self::default()
            }),
            Err(_) => Self::default(),
        };
        cfg.bp_quota.roll();
        cfg
    }

    pub fn save(&self) {
        let p = Self::path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(&p, s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roll_same_day_keeps_counts() {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let mut q = BpQuota { flac: 3, aac: 7, day: today };
        q.roll();
        assert_eq!((q.flac, q.aac), (3, 7));
    }

    #[test]
    fn roll_new_day_zeroes_and_stamps() {
        // A day that can never be today on any machine running the suite.
        let mut q = BpQuota { flac: 9, aac: 50, day: "1999-01-01".into() };
        q.roll();
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        assert_eq!((q.flac, q.aac), (0, 0));
        assert_eq!(q.day, today);
    }
}