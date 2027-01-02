//! Library / archive: what is already on disk.
//!
//! Port of the pyw dup-probe stack — `folder_stems`, `_norm_stem`,
//! `_norm_words`, `_core_title`, `_tok_same`, `_near_tokens`,
//! `_audio_duration`, `_disk_match` and `already_on_disk`. The plan's dup
//! chip runs one [`disk_match`] per row against the destination folder;
//! the on-disk skip check (phase 3) reads the same tiers.
//!
//! Three tiers of evidence, strongest first:
//! * **exact** — a filename stem equals the title (raw or free-dl cleaned,
//!   with or without a " by Artist" tail). Always counts.
//! * **contained** — the filename merely CONTAINS the title (>= 6-char
//!   containment floor), or an "Artist - Title" file whose tail equals the
//!   title (or its bracket-stripped CORE). Duration-gated when the entry
//!   carries a duration and a folder is given, so a same-named different
//!   edit still downloads.
//! * **near** — every title word appears in the filename's words (one-to-
//!   one, small suffix variants allowed) or the reverse (title drift);
//!   needs >= 2 words / >= 12 letters plus the duration gate.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::clean::{clean_freedl_title, uncensor_fold};
use crate::identity::fold_identity;
use crate::tools;

/// pyw AUDIO_EXTS — the extensions the folder scan indexes.
pub const AUDIO_EXTS: &[&str] =
    &[".mp3", ".m4a", ".mp4", ".flac", ".ogg", ".opus", ".wav", ".webm", ".mkv"];

// --------------------------------------------------------------------------
// folding
// --------------------------------------------------------------------------

/// pyw `_norm_stem`: filename-stem key for the on-disk skip check. Folds
/// accents and lookalikes exactly like the identity tokens (NFKD, strip
/// combining marks, casefold, hand-mapped ø/æ/đ/ł/þ/ę/…) before keeping
/// alphanumerics only, so the same song stored under a differently-styled
/// title still matches its file ("NIMERO – Härtere" ≡ "NIMERO - Hartere",
/// "KØTZ" ≡ "KOTZ", "B＊tch" ≡ "Bitch") instead of being downloaded twice.
/// Confident censored words are restored first (the uncensor engine's fast,
/// deterministic path).
pub fn norm_stem(t: &str) -> String {
    let t = uncensor_fold(t);
    let t = fold_identity(&t);
    t.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// pyw `_norm_words`: word tokens of a title/filename, folded exactly like
/// [`norm_stem`] but KEEPING word boundaries — the near-match tier compares
/// whole words, so a one-letter title difference ("Summer Dream" vs
/// "Summer Dreams") still finds its file instead of downloading a second
/// copy.
pub fn norm_words(t: &str) -> Vec<String> {
    let t = uncensor_fold(t);
    let t = fold_identity(&t);
    t.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

fn bracket_group_rx() -> &'static Regex {
    static RX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\(\[][^\)\]]*[\)\]]").unwrap());
    &RX
}

fn by_tail_rx() -> &'static Regex {
    static RX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\s+by\s+\S.*$").unwrap());
    &RX
}

/// pyw `_core_title`: title with parenthesised/bracketed suffix groups
/// removed — the part stable between a SoundCloud upload name and a
/// Beatport match name ("Härtere (Club Edit)" ≡ "Härtere (SoundCloud
/// Upload)"), so the redo scan still finds the old file under a
/// differently-styled match.
pub fn core_title(t: &str) -> String {
    let t = bracket_group_rx().replace_all(t, " ");
    t.trim_matches(|c| c == ' ' || c == '-' || c == '–' || c == '_' || c == '—')
        .to_string()
}

/// pyw `folder_stems`: normalized stems of the audio files already in a
/// folder (top level only; subfolders and non-audio names fail the
/// extension check).
pub fn folder_stems(folder: &Path) -> BTreeMap<String, String> {
    let mut stems = BTreeMap::new();
    let rd = match std::fs::read_dir(folder) {
        Ok(rd) => rd,
        Err(_) => return stems,
    };
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        let (stem, ext) = split_ext(&name);
        if AUDIO_EXTS.contains(&ext.to_lowercase().as_str()) {
            stems.insert(norm_stem(&stem), name);
        }
    }
    stems
}

/// os.path.splitext: the last '.' that is not the very first character.
pub fn split_ext(name: &str) -> (String, String) {
    let chars: Vec<char> = name.chars().collect();
    let cut = (1..chars.len()).rev().find(|&i| chars[i] == '.');
    match cut {
        Some(i) => (
            chars[..i].iter().collect(),
            chars[i..].iter().collect(),
        ),
        None => (name.to_string(), String::new()),
    }
}

// --------------------------------------------------------------------------
// duration probe
// --------------------------------------------------------------------------

/// pyw `_audio_duration`: seconds of audio in one file, measured with
/// ffprobe; None when unprobeable (no ffprobe, unreadable file, exotic
/// container). Lets the on-disk skip check tell two recordings of one song
/// apart by length.
pub fn audio_duration(path: &str) -> Option<f64> {
    let rep = tools::ffprobe_report(path, None)?;
    let d = rep.get("format")?.get("duration")?.as_str()?;
    d.trim().parse::<f64>().ok()
}

// --------------------------------------------------------------------------
// token comparison (near tier)
// --------------------------------------------------------------------------

/// pyw `_tok_same`: two word tokens are the same word modulo a small
/// suffix variant — identical, or one is the other plus 1-2 trailing
/// letters ("dream"/"dreams", "schranz"/"schranze"). Both tokens need >= 4
/// letters so short words stay strict ("of" is never "off") and the gap
/// caps at 2 letters ("hard" is not "hardcore").
fn tok_same(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.chars().count().min(b.chars().count()) < 4 {
        return false;
    }
    let (s, lng) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    lng.starts_with(s) && lng.chars().count() - s.chars().count() <= 2
}

/// pyw `_near_tokens`: every word of the title appears in the filename's
/// words (one-to-one, small suffix variants allowed) — the title is fully
/// present, the filename only adds artist prefixes / edit suffixes.
fn near_tokens(wtk: &[String], stoks: &[String]) -> bool {
    let mut used: Vec<usize> = Vec::new();
    for w in wtk {
        let mut hit = false;
        for (i, g) in stoks.iter().enumerate() {
            if used.contains(&i) {
                continue;
            }
            if tok_same(w, g) {
                used.push(i);
                hit = true;
                break;
            }
        }
        if !hit {
            return false;
        }
    }
    true
}

// --------------------------------------------------------------------------
// disk_match
// --------------------------------------------------------------------------

/// pyw `_disk_match`: (kind, filename) of the best on-disk match for one
/// entry — kind is "exact", "contained", "near", or "" when nothing in the
/// folder matches. `dur` is the entry's duration in seconds (the router's
/// "duration"); `folder` the destination folder (needed for the ffprobe
/// duration gate — without it the tiers keep the old name-only behaviour).
pub fn disk_match(
    stems: &BTreeMap<String, String>,
    title: &str,
    dur: Option<f64>,
    folder: Option<&Path>,
    dur_tol: f64,
) -> (String, String) {
    let no = (String::new(), String::new());
    let title = title.trim();
    if title.is_empty() {
        return no;
    }
    // pyw: clean_freedl_title(title) is the legacy cleaner (force=true).
    let base = clean_freedl_title(title, true);
    let stripped = by_tail_rx().replace_all(&base, "").trim().to_string();
    let variants = [title.to_string(), base, stripped];

    let mut wanted: Vec<String> = Vec::new();
    for t in &variants {
        if t.is_empty() {
            continue;
        }
        let w = norm_stem(t);
        if !w.is_empty() && !wanted.contains(&w) {
            wanted.push(w);
        }
    }
    // Core stems: the title with parenthesised/bracketed edit names removed
    // ("Poltergeist (Extended Mix)" -> "poltergeist"). The "Artist - Title"
    // tail tier also accepts these, so a YouTube re-upload saved under the
    // video title is still recognised as the playlist's edited name.
    let mut core_wanted: Vec<String> = Vec::new();
    for t in &variants {
        let c = norm_stem(&core_title(t));
        if !c.is_empty() && !core_wanted.contains(&c) {
            core_wanted.push(c);
        }
    }
    // Word-level view of the title for the near tier: enough words and
    // enough letters to be specific, so one-word titles ("TECHNO") never
    // match by token overlap alone.
    let mut near_wanted: Vec<Vec<String>> = Vec::new();
    for t in &variants {
        let wtk: Vec<String> = if t.is_empty() { Vec::new() } else { norm_words(t) };
        let letters: usize = wtk.concat().chars().count();
        if wtk.len() >= 2 && letters >= 12 && !near_wanted.contains(&wtk) {
            near_wanted.push(wtk);
        }
    }
    let near_ok = dur.is_some() && folder.is_some() && !near_wanted.is_empty();

    for (s, fname) in stems {
        // Exact stem match: the file IS this track under its own name.
        if wanted.iter().any(|w| w == s) {
            return ("exact".into(), fname.clone());
        }
        // Containment match: weaker — confirm by duration when known, so a
        // same-named but differently-edited recording doesn't suppress the
        // download ("GOT YOU A BASS" vs a 28 s longer kick EDIT of it).
        let mut contained = false;
        for w in &wanted {
            let (short, lng) = if w.chars().count() <= s.chars().count() {
                (w.as_str(), s.as_str())
            } else {
                (s.as_str(), w.as_str())
            };
            if short.chars().count() >= 6 && lng.contains(short) {
                contained = true;
                break;
            }
        }
        if contained {
            if let (Some(wd), Some(folder)) = (dur, folder) {
                let full = folder.join(fname);
                let got = audio_duration(&full.to_string_lossy());
                if got.is_none() || (got.unwrap() - wd).abs() <= dur_tol {
                    return ("contained".into(), fname.clone());
                }
                continue; // a different recording — not "already there"
            }
            return ("contained".into(), fname.clone());
        }
        // Near match: filename = title + small word variants + artist/edit
        // extras. Same duration gate as containment.
        if near_ok {
            // Tokenize the raw filename WITHOUT the extension: word
            // boundaries must survive, and ".mp3" must never become a bogus
            // required word token in the reverse-subset direction. (The
            // stems[] KEY won't work: it is norm_stem's separator-free
            // join, one giant token.)
            let raw = split_ext(fname).0;
            let stoks = norm_words(&raw);
            let mut hit = near_wanted.iter().any(|wtk| near_tokens(wtk, &stoks));
            if !hit && stoks.len() >= 2 && stoks.concat().chars().count() >= 12 {
                // Reverse subset: the filename's words are a subset of the
                // title's (title drift). Same specificity floor, same gate.
                hit = near_wanted.iter().any(|wtk| near_tokens(&stoks, wtk));
            }
            if hit {
                let full = folder.unwrap().join(fname);
                let got = audio_duration(&full.to_string_lossy());
                if got.is_none() || (got.unwrap() - dur.unwrap()).abs() <= dur_tol {
                    return ("near".into(), fname.clone());
                }
            }
        }
        // "Artist - Title" filenames (the app's own template): the part
        // after the last " - " is the title itself. A one-word title
        // ("Papi") never clears the containment or near floors, so the
        // tail must equal the title (or its core) exactly, behind the same
        // duration gate as containment.
        let raw = split_ext(fname).0;
        if let Some((_, tail_raw)) = raw.rsplit_once(" - ") {
            let tail = norm_stem(tail_raw);
            if !tail.is_empty() && (wanted.contains(&tail) || core_wanted.contains(&tail)) {
                if let (Some(wd), Some(folder)) = (dur, folder) {
                    let full = folder.join(fname);
                    let got = audio_duration(&full.to_string_lossy());
                    if got.is_none() || (got.unwrap() - wd).abs() <= dur_tol {
                        return ("contained".into(), fname.clone());
                    }
                } else {
                    return ("contained".into(), fname.clone());
                }
            }
        }
    }
    no
}

/// pyw `already_on_disk`: true when a file matching this entry's title
/// exists in the destination folder.
pub fn already_on_disk(
    stems: &BTreeMap<String, String>,
    title: &str,
    dur: Option<f64>,
    folder: &Path,
    dur_tol: f64,
) -> bool {
    !disk_match(stems, title, dur, Some(folder), dur_tol).0.is_empty()
}

// --------------------------------------------------------------------------
// the caller-owned library
// --------------------------------------------------------------------------

/// Destination-folder knowledge: one stem map per folder, cached for the
/// session (pyw caches `stems` per render; the matcher caches per worker).
#[derive(Default)]
pub struct Library {
    cache: HashMap<PathBuf, BTreeMap<String, String>>,
}

impl Library {
    /// Normalized stems of the audio files in a folder, scanned once and
    /// cached.
    pub fn stems(&mut self, folder: &Path) -> &BTreeMap<String, String> {
        if !self.cache.contains_key(folder) {
            let s = folder_stems(folder);
            self.cache.insert(folder.to_path_buf(), s);
        }
        &self.cache[folder]
    }

    /// Does this title already sit in the destination folder? (The plan's
    /// dup probe: one [`disk_match`] per row, dur_tol 10.0 like pyw's
    /// `_plan_dup`.)
    pub fn already_on_disk(&mut self, folder: &Path, title: &str, dur: Option<f64>) -> bool {
        let stems = self.stems(folder).clone();
        already_on_disk(&stems, title, dur, folder, 10.0)
    }
}

// --------------------------------------------------------------------------
// tests
// --------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_stem_folds_like_identity() {
        assert_eq!(norm_stem("NIMERO – Härtere"), norm_stem("NIMERO - Hartere"));
        assert_eq!(norm_stem("KØTZ"), "kotz");
        assert_eq!(norm_stem("B＊tch"), "bitch");
        assert_eq!(norm_stem("GO$PEL"), "gospel");
        assert_eq!(norm_stem("  "), "");
    }

    #[test]
    fn norm_words_keeps_boundaries() {
        assert_eq!(
            norm_words("Summer Dream Of Love"),
            vec!["summer", "dream", "of", "love"]
        );
        assert_eq!(norm_words("A/B - C"), vec!["a", "b", "c"]);
    }

    #[test]
    fn tok_same_rules() {
        assert!(tok_same("dream", "dreams"));
        assert!(tok_same("schranz", "schranze"));
        assert!(tok_same("of", "of"));
        assert!(!tok_same("of", "off")); // min length < 4
        assert!(!tok_same("hard", "hardcore")); // gap > 2
    }

    #[test]
    fn near_tokens_is_one_to_one() {
        let w = || vec!["summer".to_string(), "dream".to_string()];
        let s = || vec![
            "summer".to_string(),
            "dreams".to_string(),
            "of".to_string(),
            "love".to_string(),
        ];
        assert!(near_tokens(&w(), &s()));
        // the second "summer" has no unused counterpart
        let s2 = vec!["summer".to_string()];
        assert!(!near_tokens(&w(), &s2));
    }

    fn stems(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn disk_match_exact() {
        let st = stems(&[("summerdreamoflove", "Summer Dream Of Love.mp3")]);
        let (kind, fn_) = disk_match(&st, "Summer Dream Of Love", None, None, 10.0);
        assert_eq!(kind, "exact");
        assert_eq!(fn_, "Summer Dream Of Love.mp3");
    }

    #[test]
    fn disk_match_by_tail_core() {
        // "Artist - Title" file, tail equals the title's bracket-stripped
        // core: the 2026-12-20 YT-reupload-vs-SC-edit pair.
        let st = stems(&[(
            "anderextoxicmachinerypoltergeist",
            "Anderex, Toxic Machinery - Poltergeist.mp3",
        )]);
        let (kind, _) = disk_match(&st, "Poltergeist (Extended Mix)", None, None, 10.0);
        assert_eq!(kind, "contained");
    }

    #[test]
    fn disk_match_near_one_letter_drift() {
        // The 2026-12-20 duplicate: "Summer Dream Of Love" vs the other
        // downloader's "Summer Dreams Of Love". Unprobeable folder path ->
        // duration gate passes on None (same as pyw without ffprobe).
        let st = stems(&[("summerdreamsoflove", "Summer Dreams Of Love.mp3")]);
        let (kind, _) = disk_match(
            &st,
            "Summer Dream Of Love",
            Some(200.0),
            Some(Path::new("Z:\\nope")),
            10.0,
        );
        assert_eq!(kind, "near");
    }

    #[test]
    fn disk_match_reverse_subset() {
        // Title drift the other way: the old file's words all sit inside
        // the new title ("Nachtigaller - Nie Mehr Zuruck [TG41]" file vs
        // "Nachtigaller, Njasti - Nie Mehr Zurück [TG41]" entry).
        let st = stems(&[(
            "achtigallerniemehrzurucktg41",
            "Nachtigaller - Nie Mehr Zuruck [TG41].mp3",
        )]);
        let (kind, _) = disk_match(
            &st,
            "Nachtigaller, Njasti - Nie Mehr Zurück [TG41]",
            Some(200.0),
            Some(Path::new("Z:\\nope")),
            10.0,
        );
        assert!(!kind.is_empty());
    }

    #[test]
    fn disk_match_misses() {
        let st = stems(&[("othersong", "Some Other Song.mp3")]);
        let (kind, _) = disk_match(&st, "Summer Dream Of Love", None, None, 10.0);
        assert_eq!(kind, "");
        // empty title never matches
        let (kind, _) = disk_match(&st, "", None, None, 10.0);
        assert_eq!(kind, "");
    }

    #[test]
    fn split_ext_matches_splitext() {
        assert_eq!(split_ext("a.mp3"), ("a".into(), ".mp3".into()));
        assert_eq!(split_ext(".bashrc"), (".bashrc".into(), String::new()));
        assert_eq!(split_ext("noext"), ("noext".into(), String::new()));
    }
}