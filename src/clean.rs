//! Title-cleaning core + uncensor engine — verbatim Rust port of the
//! cleaning half of `reference/scyt_match.py` (F1 extraction from
//! beatport-downloader.pyw lines 1451-2449; provenance: FUSED_APP_ROADMAP.md
//! §7 F1).
//!
//! Ports: `clean_yt_title`, `strip_premiere_label` (+`_strip_premiere_prefix`),
//! `clean_freedl_title` / `_clean_freedl_title_legacy`, the FREEDL_* regex
//! vocabulary, the per-rule cleaning toggles (`_DEFAULT_CATS` /
//! `_CLEAN_CATS` / `_set_clean_cats`), and the full uncensor engine
//! (`CENSOR_CHARS`, `CURATED`, `_build_curated`, `_CENS_GATE`, `_DASH_RX`,
//! `_match_case`, `_NEVER_TOKENS`, the word list, `uncensor_title`,
//! `_uncensor_fold`).
//!
//! # Deliberate deviations from the Python (all documented at use sites)
//!
//! * **Lookahead rewrites** — the `regex` crate has no lookaround:
//!   * `FREEDL_PROMO`'s `download(?![a-z0-9])` alternative is matched as
//!     `(?P<dl>download)` and the guard is applied manually after the match.
//!   * `FREEDL_BARE`'s mid-pattern `(?![a-z0-9])` becomes a `(?P<bare>…)`
//!     group around the promo alternatives; the guard checks the char right
//!     after that group's end (exactly where the lookahead sat — NOT after
//!     the trailing separator, which the lookahead did not cover).
//!   * `CURATED`'s `(?<![A-Za-z])…(?![A-Za-z])` guards become manual
//!     boundary checks around each `find_at` match; a failed guard advances
//!     one codepoint and rescans, mirroring Python's per-position
//!     backtracking.
//! * **Word list** — `_WORDS_B64` (base64+zlib) is extracted once to
//!   `assets/words.txt` (one word per line, frequency order preserved, rank
//!   = line index) and embedded with `include_str!` instead of decoded at
//!   runtime.
//! * **casefold()** — Rust `to_lowercase()` keeps ß where Python casefolds to
//!   "ss"; the identity translate map carries ß→ss, applied after lowering,
//!   so the fold result matches (see identity.rs).
//! * **`$` anchor** — Rust `$` is end-of-text only; Python also matches
//!   before a trailing newline. Titles are single-line in practice.
//! * **Combining-char strip** — `unicodedata.combining()` is replaced by a
//!   generated range table (202 ranges, codepoints where combining() != 0),
//!   binary-searched (table lives in identity.rs).

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, OnceLock};

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

// ---------------------------------------------------------------------------
// Free-download promo vocabulary for the cleaner.
// ---------------------------------------------------------------------------

/// Content test for wrapped markers: any bracket pair holding one of these
/// phrases gets rewritten (leftover kept, e.g. "[FREE DL 06]" -> "[06]") or
/// dropped entirely when nothing is left ("{FREE DOWNLOAD}", "＂FREE
/// DOWNLOAD＂", "*CLICK BUY FOR FREE DOWNLOAD*", "(Limited Free Download)").
///
/// Deviation: the last Python alternative carried `download(?![a-z0-9])`;
/// the regex crate has no lookahead, so the alternative is a named group and
/// [`promo_guarded`] applies the guard manually (char after the match must
/// not be ASCII alphanumeric — the pattern is case-insensitive).
fn freedl_promo() -> &'static Regex {
    static RX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)limited[\s._\-]+(?:edition[\s._\-]+)?free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)",
            r"|free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)",
            r"|click[\s._\-]*buy(?:[\s._\-]*for)?",
            r"|(?P<dl>download)",
        ))
        .unwrap()
    });
    &RX
}

/// Strips the same phrases outside wrappers plus one separator on either side
/// ("# FREE DOWNLOAD", "I FREE DL", "~ free dl"). A bare "(Limited)" with no
/// promo words is never touched.
///
/// Deviation: the mid-pattern `(?![a-z0-9])` lookahead sits between the promo
/// alternatives and the trailing `\s*(?:sep\s*)?`, so the guard is checked at
/// the end of the `bare` group — not at the end of the whole match.
fn freedl_bare() -> &'static Regex {
    static RX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)\s*(?:[|/~#>:\-–—⧸]\s*)?",
            r"(?P<bare>limited[\s._\-]+(?:edition[\s._\-]+)?free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)",
            r"|free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)",
            r"|click[\s._\-]*buy(?:[\s._\-]*for)?)",
            r"\s*(?:[|/~#>:\-–—⧸]\s*)?",
        ))
        .unwrap()
    });
    &RX
}

fn freedl_lone_free() -> &'static Regex {
    static RX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)([\]\)\}])\s+free\s*$").unwrap());
    &RX
}

fn freedl_dangling_i() -> &'static Regex {
    static RX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"([\]\)\}])\s+I\s*$").unwrap());
    &RX
}

fn freedl_leftover() -> &'static Regex {
    static RX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bfree\b|\bfreedl\b|\bdl\b|\bd/l\b|\bdownload\b").unwrap()
    });
    &RX
}

fn freedl_edge_trim() -> &'static Regex {
    static RX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\s|/~#>:,\-–—⧸]+|[\s|/~#>:,\-–—⧸]+$").unwrap());
    &RX
}

fn freedl_spaces() -> &'static Regex {
    static RX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s{2,}").unwrap());
    &RX
}

/// Leading "PREMIERE" label prefix that labels/uploaders put on premiere
/// tracks: "PREMIERE - ", "PREMIERE I ", "Premiere： ", "Premiere: ",
/// "[PREMIERE] " and the bare "Premiere Artist - ..." form. It is a label
/// tag, not part of the artist or title — SoundCloud's "Premiere: Nancy -
/// El Ritmo (Edit)" by Techno Wereld used to land as "Premiere Nancy - El
/// Ritmo (Edit)". The bare form is only stripped when the rest still reads
/// "Artist - Title", so titles merely starting with the word "Premiere"
/// (e.g. "Premier Dance ...") are left alone. NFKC runs before this, so the
/// fullwidth ： and ｜ forms have already folded to : and |.
fn freedl_premiere() -> &'static Regex {
    static RX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\s*(?:\[\s*PREMIERE\s*\]\s*|PREMIERE\s*(?:[-–—|｜:：]\s*|I\s+))").unwrap()
    });
    &RX
}

fn freedl_premiere_bare() -> &'static Regex {
    static RX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\s*PREMIERE\s+").unwrap());
    &RX
}

/// Known source-credit prefixes ("FULLCLIP - ...").
fn freedl_source_credit() -> &'static Regex {
    static RX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\s*fullclip\s*[-–—:]\s*").unwrap());
    &RX
}

/// Wrapper characters the pair scanner understands (post-NFKC; fullwidth
/// forms fold to these already). Pairs whose content holds no promo phrase
/// are copied through untouched, so real titles like "(Limited )" or
/// "( Juliën Moureau Schranz Edit )" are never re-spaced.
/// Python: FREEDL_PAIRS = {"[": "]", "(": ")", "{": "}", "*": "*", '"': '"',
/// "'": "'", "<": ">"} — single-char keys, so a fn replaces the dict.
fn pair_close(ch: char) -> Option<char> {
    Some(match ch {
        '[' => ']',
        '(' => ')',
        '{' => '}',
        '*' => '*',
        '"' => '"',
        '\'' => '\'',
        '<' => '>',
        _ => return None,
    })
}

/// Python: FREEDL_ILLEGAL = set('<>:"/\\|?*').
const FREEDL_ILLEGAL: &str = "<>:\"/\\|?*";

/// `FREEDL_PROMO.search` with the manual `download(?![a-z0-9])` guard.
/// On a failed guard the scan advances ONE codepoint and retries, mirroring
/// Python's per-position backtracking at the same start offset.
fn promo_search(s: &str) -> bool {
    let rx = freedl_promo();
    let mut cursor = 0usize;
    while let Some(caps) = rx.captures_at(s, cursor) {
        let m = caps.get(0).expect("whole match");
        let ok = caps.name("dl").is_none_or(|_| {
            s[m.end()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric())
        });
        if ok {
            return true;
        }
        cursor = m.start() + s[m.start()..].chars().next().unwrap().len_utf8();
    }
    false
}

/// `FREEDL_PROMO.sub(" ", s)` with the same guard rewrite.
fn sub_promo(s: &str) -> String {
    let rx = freedl_promo();
    let mut out = String::new();
    let mut pos = 0usize;
    let mut cursor = 0usize;
    while let Some(caps) = rx.captures_at(s, cursor) {
        let m = caps.get(0).expect("whole match");
        let ok = caps.name("dl").is_none_or(|_| {
            s[m.end()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric())
        });
        if !ok {
            cursor = m.start() + s[m.start()..].chars().next().unwrap().len_utf8();
            continue;
        }
        out.push_str(&s[pos..m.start()]);
        out.push(' ');
        pos = m.end();
        cursor = m.end();
    }
    out.push_str(&s[pos..]);
    out
}

/// `FREEDL_BARE.sub(" ", s)` with the guard at the `bare` group end.
fn sub_bare(s: &str) -> String {
    let rx = freedl_bare();
    let mut out = String::new();
    let mut pos = 0usize;
    let mut cursor = 0usize;
    while let Some(caps) = rx.captures_at(s, cursor) {
        let m = caps.get(0).expect("whole match");
        let bare_end = caps.name("bare").expect("bare group").end();
        let ok = s[bare_end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if !ok {
            cursor = m.start() + s[m.start()..].chars().next().unwrap().len_utf8();
            continue;
        }
        out.push_str(&s[pos..m.start()]);
        out.push(' ');
        pos = m.end();
        cursor = m.end();
    }
    out.push_str(&s[pos..]);
    out
}

// ---------------------------------------------------------------------------
// clean_freedl_title + legacy cleaner
// ---------------------------------------------------------------------------

/// Strip free-download promo markers from a track title and apply the
/// other enabled cleaning rules.
///
/// Delegates to the shared cleaning core (clean_core.py) so this downloader
/// and the Rekordbox Library Fixer clean names identically. Which rules run
/// is controlled by the per-rule toggles ([`CLEAN_CATS`], from the config
/// file). Censored-word repair is handled separately by [`uncensor_title`].
/// If the shared core is unavailable the original implementation
/// ([`clean_freedl_title_legacy`]) is used instead, so nothing ever breaks.
/// `force` turns the freedl rule on for this one call even when the config
/// keeps every rule off — query-side callers need the promo gone for recall
/// regardless of the filename toggles (the legacy path always stripped it,
/// so forcing keeps the two paths agreeing).
///
/// **Port status:** the clean_core delegation machinery lands later with the
/// gate module. Mirror of `_core_clean_title` behaviour with NO rules
/// enabled: `force == false` returns the title unchanged (the core path with
/// every toggle off is the identity), `force == true` runs the legacy
/// cleaner — exactly what the Python does when `_cc` is absent or every
/// category is off plus `force_freedl`.
pub fn clean_freedl_title(title: &str, force: bool) -> String {
    if force {
        clean_freedl_title_legacy(title)
    } else {
        title.to_string()
    }
}

/// Strip free-download promo markers from a track title — bracketed
/// ([FREE DL], {FREE DOWNLOAD}, ＂FREE DOWNLOAD＂, ＊CLICK BUY FOR FREE
/// DOWNLOAD＊), bare (trailing "# FREE DOWNLOAD", "I FREE DL", leftovers
/// of "-＞[FreeDL]"), "(Limited Free Download)" -> "(Limited)",
/// "[FREE DL 06]" -> "[06]" — leading "PREMIERE" label prefixes — and
/// normalize fancy Unicode to plain ASCII.
/// Without any marker the name is only normalized when NFKC introduces no
/// character a filename may not contain, so decorative names (egosh＊t,
/// C：ØDE, 𝐄𝐃𝐓-style titles stay as they are on disk) are not mangled.
/// Returns the original when cleaning would empty it.
fn clean_freedl_title_legacy(title: &str) -> String {
    let orig = title.trim().to_string();
    let mut t = orig.nfkc().collect::<String>();
    let mut marker = false;

    // Known source-credit prefixes ("FULLCLIP - ...").
    let t2 = freedl_source_credit().replace_all(&t, "").to_string();
    if t2 != t {
        marker = true;
        t = t2;
    }

    // Leading "PREMIERE" label prefix ("PREMIERE - ", "Premiere： ",
    // "[PREMIERE] ", bare "Premiere " before "Artist - Title").
    let (t2, premiere_changed) = strip_premiere_prefix(&t);
    if premiere_changed {
        marker = true;
        t = t2;
    }

    // Wrapper pass: rewrite bracket pairs whose content holds a promo
    // phrase; keep the leftover ("[06]", "(Limited)"), drop empty pairs.
    // Pairs with nested wrappers are skipped so the inner pair handles it.
    let chars: Vec<char> = t.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(close) = pair_close(ch)
            && let Some(off) = chars[i + 1..].iter().position(|&c| c == close) {
                let j = i + 1 + off;
                let content: String = chars[i + 1..j].iter().collect();
                if promo_search(&content)
                    && !content.chars().any(|k| pair_close(k).is_some())
                {
                    let mut inner = sub_promo(&content);
                    inner = freedl_edge_trim().replace_all(&inner, "").to_string();
                    if freedl_leftover().is_match(&inner) {
                        // Still promo-ish after stripping (e.g. "[FREE
                        // SCHRANZ DOWNLOAD]" -> "FREE SCHRANZ"): the whole
                        // pair is junk, drop it including its brackets.
                        inner.clear();
                    }
                    marker = true;
                    if !inner.is_empty() {
                        out.push(ch);
                        out.push_str(&inner);
                        out.push(close);
                    }
                    i = j + 1;
                    continue;
                }
            }
        out.push(ch);
        i += 1;
    }
    t = out;

    // Bare pass, standalone trailing FREE, dangling lone "I" before it.
    let t2 = sub_bare(&t);
    if t2 != t {
        marker = true;
        t = t2;
    }
    let t2 = freedl_lone_free().replace_all(&t, "$1").to_string();
    if t2 != t {
        marker = true;
        t = t2;
    }
    let t2 = freedl_dangling_i().replace_all(&t, "$1").to_string();
    if t2 != t {
        marker = true;
        t = t2;
    }

    if !marker {
        // No promo anywhere: normalize only when the NFKC result stays a
        // valid filename (otherwise <>:"/\|?* would be silently dropped
        // later and the decorative name would change meaning).
        if t == orig || t.chars().any(|c| FREEDL_ILLEGAL.contains(c)) {
            return orig;
        }
        return t;
    }
    t = freedl_spaces()
        .replace_all(freedl_edge_trim().replace_all(&t, "").as_ref(), " ")
        .to_string();
    let trimmed = t.trim().to_string();
    if trimmed.is_empty() {
        orig
    } else {
        trimmed
    }
}

// ---------------------------------------------------------------------------
// YouTube junk tails + premiere label
// ---------------------------------------------------------------------------

/// Trailing junk YouTube uploads carry; stripped from retry copies so the
/// library keeps SoundCloud-style clean names.
fn yt_junk() -> &'static Regex {
    static RX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)\s*[\[(]\s*(?:official(?:\s+(?:music|hardstyle))?\s+(?:video|audio|audio\s+track|visuali[sz]er)",
            r"|music\s+video|lyric(?:s)?\s+video|lyrics|visuali[sz]er|official",
            r"|hd|hq|4k|remastered(?:\s*\d{4})?)\s*[\])]\s*$",
        ))
        .unwrap()
    });
    &RX
}

/// Strip trailing '(Official Video)'-style junk from a YouTube title.
/// Returns the original when nothing matches.
pub fn clean_yt_title(title: &str) -> String {
    let orig = title.trim().to_string();
    let mut t = orig.clone();
    loop {
        let new = yt_junk().replace_all(&t, "").trim().to_string();
        if new == t {
            return if t.is_empty() { orig } else { t };
        }
        t = new;
    }
}

/// Strip a leading PREMIERE label prefix from an NFKC-normalized title.
/// Returns (title, changed). The bare "Premiere " form is only stripped
/// when the rest still contains " - " (Artist - Title), so names merely
/// starting with that word are untouched.
fn strip_premiere_prefix(t: &str) -> (String, bool) {
    let mut t2 = freedl_premiere().replace_all(t, "").to_string();
    if t2 == t {
        let t3 = freedl_premiere_bare().replace_all(t, "").to_string();
        if t3 != t && t3.contains(" - ") {
            t2 = t3;
        }
    }
    if t2 != t && !t2.trim().is_empty() {
        (t2, true)
    } else {
        (t.to_string(), false)
    }
}

/// Strip only a leading PREMIERE label prefix ("PREMIERE - ",
/// "Premiere： ", "[PREMIERE] ", bare "Premiere " before "Artist - Title").
/// Returns the original title when there is no such prefix. Used by the
/// free-dl cleaner and by the one-off library cleanup.
pub fn strip_premiere_label(title: &str) -> String {
    let orig = title.trim().to_string();
    let nfkc = orig.nfkc().collect::<String>();
    let (t, changed) = strip_premiere_prefix(&nfkc);
    if changed {
        let trimmed = t.trim().to_string();
        if trimmed.is_empty() {
            orig
        } else {
            trimmed
        }
    } else {
        orig
    }
}

// ---------------------------------------------------------------------------
// per-rule cleaning toggles
// ---------------------------------------------------------------------------

/// Which cleaning rules run on future downloads. Mirrors clean_core's
/// CATEGORIES; the GUI checkboxes and yt-dlp-gui-config.json drive this.
/// 2.2.13: a new user starts with NO cleansing at all — every rule off,
/// names exactly as downloaded. (The rewiring block in the .pyw copies this
/// dict over its own copy, so this is the one that actually wins.) Saved
/// configs keep their stored clean_cats.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanCats {
    pub freedl: bool,
    pub premiere: bool,
    pub credit: bool,
    pub censor: bool,
    pub buymark: bool,
    pub official: bool,
    pub promoout: bool,
    pub fold: bool,
    pub mangled: bool,
}

impl CleanCats {
    /// Python `_DEFAULT_CATS`: every rule off.
    const fn all_off() -> Self {
        Self {
            freedl: false,
            premiere: false,
            credit: false,
            censor: false,
            buymark: false,
            official: false,
            promoout: false,
            fold: false,
            mangled: false,
        }
    }
}

impl Default for CleanCats {
    fn default() -> Self {
        Self::all_off()
    }
}

/// Python `_CLEAN_CATS` — module-level mutable toggle dict.
static CLEAN_CATS: Mutex<CleanCats> = Mutex::new(CleanCats::all_off());

/// Categories enabled for core cleaning (censor runs via uncensor_title).
/// Python `_active_clean_cats`, in `_DEFAULT_CATS` key order.
pub fn active_clean_cats() -> Vec<&'static str> {
    let g = CLEAN_CATS.lock().unwrap();
    let mut out = Vec::new();
    for (name, on) in [
        ("freedl", g.freedl),
        ("premiere", g.premiere),
        ("credit", g.credit),
        ("censor", g.censor),
        ("buymark", g.buymark),
        ("official", g.official),
        ("promoout", g.promoout),
        ("fold", g.fold),
        ("mangled", g.mangled),
    ] {
        if on && name != "censor" {
            out.push(name);
        }
    }
    out
}

/// Point the module-level rule dict at a toggle mapping (config or GUI).
/// Unknown keys are ignored, missing keys keep their current value.
pub fn set_clean_cats(mapping: &[(&str, bool)]) {
    let mut g = CLEAN_CATS.lock().unwrap();
    for (k, v) in mapping {
        match *k {
            "freedl" => g.freedl = *v,
            "premiere" => g.premiere = *v,
            "credit" => g.credit = *v,
            "censor" => g.censor = *v,
            "buymark" => g.buymark = *v,
            "official" => g.official = *v,
            "promoout" => g.promoout = *v,
            "fold" => g.fold = *v,
            "mangled" => g.mangled = *v,
            _ => {}
        }
    }
}

/// Current toggle snapshot (for the GUI / tests).
pub fn clean_cats() -> CleanCats {
    CLEAN_CATS.lock().unwrap().clone()
}

// ---------------------------------------------------------------------------
// uncensor engine: restore censored words in titles ("B*tch" -> "Bitch",
// "F-K" -> "Fuck"). The curated profanity map always resolves; an embedded
// frequency list (top-5000 English words, slurs removed at build time)
// resolves unique dictionary matches only — ambiguous fragments become
// asks for the user instead of guesses. Powers the end-of-run cleanup and
// the "Clean free-dl" repair pass.
// ---------------------------------------------------------------------------

/// Censor stand-ins seen in real titles: ASCII *, fullwidth ＊ (what yt-dlp's
/// sanitizer produces), #, and !. Dash censoring ("f-k") is curated-only —
/// real hyphenated words must never be touched.
const CENSOR_CHARS: &str = "*＊#!";

/// Curated censored forms -> the word they hide. Profanity only, no slurs.
/// Keys are lowercase; matching is case-insensitive and casing is restored
/// from the matched text. Plural/past suffixes ride along via the suffix
/// group, so "b*tches" -> "Bitches", "f*cked" -> "fucked".
/// Order matters: pass 1 iterates in dict (insertion) order.
const CURATED: &[(&str, &str)] = &[
    ("b*tch", "bitch"),
    ("b-tch", "bitch"),
    ("b!tch", "bitch"),
    ("f*ck", "fuck"),
    ("f-k", "fuck"),
    ("f**k", "fuck"),
    ("f!ck", "fuck"),
    ("f*cking", "fucking"),
    ("sh*t", "shit"),
    ("sh-t", "shit"),
    ("sh!t", "shit"),
    ("a**", "ass"),
    ("a*s", "ass"),
    ("d*mn", "damn"),
    ("d-mn", "damn"),
    ("h*ll", "hell"),
    ("h-ll", "hell"),
    ("cr*p", "crap"),
    ("cr-p", "crap"),
    ("d*ck", "dick"),
    ("d-ck", "dick"),
    ("d!ck", "dick"),
    ("c*ck", "cock"),
    ("c--k", "cock"),
    ("c-k", "cock"),
    ("c!ck", "cock"),
    ("s*ck", "suck"),
    ("s!ck", "suck"),
    ("pr*ck", "prick"),
    ("pr-ck", "prick"),
    ("pr!ck", "prick"),
    ("p*ssy", "pussy"),
    ("p-ssy", "pussy"),
    ("p*ss", "piss"),
    ("p!ss", "piss"),
    ("sl*t", "slut"),
    ("sl-t", "slut"),
    ("sl!t", "slut"),
    ("wh*re", "whore"),
    ("wh-re", "whore"),
    ("wh!re", "whore"),
    ("bullsh*t", "bullshit"),
    ("bullsh-t", "bullshit"),
    ("bullsh!t", "bullshit"),
    ("motherf*cker", "motherfucker"),
    ("m*therf*cker", "motherfucker"),
];

/// A curated censored fragment with more than one plausible dictionary word:
/// the caller decides (popup) or leaves it. Python dict shape:
/// {"token", "candidates", "context"}.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub token: String,
    pub candidates: Vec<String>,
    pub context: String,
}

/// Compile each curated key: letters escaped, each censor slot matches
/// any censor char, optional suffix, word-boundary guards.
///
/// Deviation: the guards `(?<![A-Za-z])` / `(?![A-Za-z])` are dropped from
/// the pattern (the regex crate has no lookaround) and applied manually
/// around each match in [`curated_sub`].
fn build_curated() -> Vec<(Regex, &'static str)> {
    CURATED
        .iter()
        .map(|&(key, word)| {
            let mut parts = String::new();
            for ch in key.chars() {
                if CENSOR_CHARS.contains(ch) {
                    parts.push_str("[*＊#!]");
                } else if ch == '-' {
                    parts.push('-');
                } else {
                    parts.push_str(&regex::escape(&ch.to_string()));
                }
            }
            let pat = format!("(?i){parts}(?P<suf>es|s|ed|ing)?");
            (Regex::new(&pat).unwrap(), word)
        })
        .collect()
}

fn curated() -> &'static Vec<(Regex, &'static str)> {
    static RX: LazyLock<Vec<(Regex, &'static str)>> =
        LazyLock::new(build_curated);
    &RX
}

/// Fast-path gates: censor chars, and the curated dash forms only — ordinary
/// hyphenated words ("Artist - Title", "well-known") must not trigger a scan.
fn cens_gate() -> &'static Regex {
    static RX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[*＊#!]").unwrap());
    &RX
}

fn dash_rx() -> &'static Regex {
    static RX: LazyLock<Regex> = LazyLock::new(|| {
        let pats: Vec<String> = CURATED
            .iter()
            .filter(|&&(k, _)| k.contains('-'))
            .map(|&(k, _)| regex::escape(k))
            .collect();
        Regex::new(&format!("(?i){}", pats.join("|"))).unwrap()
    });
    &RX
}

/// Apply src's casing pattern to word: ALLCAPS -> ALLCAPS, Capitalized ->
/// Capitalized, else lowercase.
pub fn match_case(src: &str, word: &str) -> String {
    let letters: Vec<char> = src.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.is_empty() {
        return word.to_string();
    }
    if letters.iter().all(|c| c.is_uppercase()) {
        return word.to_uppercase();
    }
    if letters[0].is_uppercase() {
        return match word.chars().next() {
            Some(c) => {
                let up: String = c.to_uppercase().collect();
                format!("{up}{}", &word[c.len_utf8()..])
            }
            None => String::new(),
        };
    }
    word.to_string()
}

/// Tokens that must never be auto-resolved even when the dictionary offers a
/// unique word: the hidden word is a slur (excluded by design) or too close to
/// one, and a wrong "restore" is worse than leaving the censor mark.
const NEVER_TOKENS: &[&str] = &[
    "c*nt", "c!nt", "c-t", "n*gger", "n!gger", "n-gger", "n**ger", "f*gget",
    "f!gget", "f-gget", "f**get", "k*ke", "k!ke", "k-k", "sp*ck", "sp!ck",
    "ch*nk", "ch!nk", "d*ke", "d!ke", "d-k",
];

/// The frequency word list: rank map + by-length buckets, lazily built from
/// `assets/words.txt` (the decompressed `_WORDS_B64`; one word per line,
/// frequency order preserved, rank = line index).
struct Words {
    rank: HashMap<&'static str, usize>,
    by_len: HashMap<usize, Vec<&'static str>>,
}

static WORDS: OnceLock<Words> = OnceLock::new();

fn words() -> &'static Words {
    WORDS.get_or_init(|| {
        let raw: Vec<&'static str> =
            include_str!("../assets/words.txt").split_whitespace().collect();
        let mut rank = HashMap::with_capacity(raw.len());
        let mut by_len: HashMap<usize, Vec<&'static str>> = HashMap::new();
        for (i, &w) in raw.iter().enumerate() {
            // Python: rank = {w: i for i, w in enumerate(raw)} — later
            // duplicates overwrite, so plain insert matches.
            rank.insert(w, i);
            by_len.entry(w.chars().count()).or_default().push(w);
        }
        Words { rank, by_len }
    })
}

/// Pass-2 fallback for one remaining censored token. Returns the replacement
/// (== token when untouched) plus an [`Ask`] when the fragment is ambiguous.
fn fallback(token: &str) -> (String, Option<Ask>) {
    let w = words();
    let n_cens = token.chars().filter(|c| CENSOR_CHARS.contains(*c)).count();
    let n_let = token.chars().filter(|c| c.is_alphabetic()).count();
    let tlen = token.chars().count();
    if n_cens == 0 || n_cens > 2 || n_let < 2 || tlen < 3 {
        return (token.to_string(), None);
    }
    // "!" is sentence punctuation far more often than a censor mark:
    // "Crash It!" must stay, "Come On!" must not become "Come One".
    // Known "!"-censored words (b!tch, d!ck…) resolve via the curated
    // map; everything else carrying "!" is left alone.
    if token.contains('!') {
        return (token.to_string(), None);
    }
    if NEVER_TOKENS.iter().any(|n| n.eq_ignore_ascii_case(token)) {
        return (token.to_string(), None);
    }
    let tl = token.to_lowercase();
    let mut cands: Vec<&'static str> = Vec::new();
    if let Some(list) = w.by_len.get(&tlen) {
        for word in list {
            // zip stops at the shorter; by_len is keyed by char count so the
            // lengths agree (words are ASCII).
            let ok = tl
                .chars()
                .zip(word.chars())
                .all(|(a, b)| CENSOR_CHARS.contains(a) || a == b);
            if ok {
                cands.push(word);
            }
        }
    }
    if cands.is_empty() {
        return (token.to_string(), None);
    }
    if cands.len() == 1 {
        return (match_case(token, cands[0]), None);
    }
    cands.sort_by_key(|word| w.rank.get(*word).copied().unwrap_or(1_000_000_000));
    let cands: Vec<String> = cands
        .into_iter()
        .take(MAX_ASKS)
        .map(|s| s.to_string())
        .collect();
    (
        token.to_string(),
        Some(Ask {
            token: token.to_string(),
            candidates: cands,
            context: String::new(),
        }),
    )
}

/// Python `max_asks=6` default.
const MAX_ASKS: usize = 6;

/// Pass 1 — curated forms, one `sub` sweep per pattern in CURATED order.
/// Each match carries the manual ASCII boundary guards; a failed guard
/// advances one codepoint and rescans (Python's per-position backtracking).
fn curated_sub(work: &str) -> String {
    let mut work = work.to_string();
    for (rx, word) in curated() {
        let mut out = String::new();
        let mut pos = 0usize;
        let mut cursor = 0usize;
        while let Some(caps) = rx.captures_at(&work, cursor) {
            let m = caps.get(0).expect("whole match");
            let left_ok = work[..m.start()]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphabetic());
            let right_ok = work[m.end()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphabetic());
            if !left_ok || !right_ok {
                cursor = m.start() + work[m.start()..].chars().next().unwrap().len_utf8();
                continue;
            }
            out.push_str(&work[pos..m.start()]);
            let suf = caps
                .name("suf")
                .map_or("", |g| g.as_str())
                .to_lowercase();
            let repl = match_case(&work[m.start()..m.end()], &format!("{word}{suf}"));
            out.push_str(&repl);
            pos = m.end();
            cursor = m.end();
        }
        out.push_str(&work[pos..]);
        work = out;
    }
    work
}

fn token_rx() -> &'static Regex {
    static RX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[A-Za-z*＊#!]+").unwrap());
    &RX
}

/// Find `needle` in `hay` (char-indexed, as Python does).
fn find_chars(hay: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > hay.len() {
        return None;
    }
    (0..=hay.len() - needle.len())
        .find(|&i| hay[i..i + needle.len()] == *needle)
}

/// Restore censored words in a title.
///
/// Returns (new_title, asks). `asks` is a list of [`Ask`]s for censored
/// fragments where more than one plausible word fits — the caller decides
/// (popup) or leaves them. Curated forms (b*tch, f-k, s*ck…) always resolve;
/// the frequency-list fallback resolves only unique matches. Fragments with
/// >2 censor chars or more than [`MAX_ASKS`] candidates are left untouched.
pub fn uncensor_title(title: &str) -> (String, Vec<Ask>) {
    if title.is_empty() {
        return (title.to_string(), Vec::new());
    }
    // Fast path: nothing to do unless a censor char or one of the curated
    // dash forms ("f-k", "b-tch"…) is present.
    if !(cens_gate().is_match(title) || dash_rx().is_match(title)) {
        return (title.to_string(), Vec::new());
    }
    let mut work = curated_sub(title);
    let mut asks: Vec<Ask> = Vec::new();

    // Pass 2 — frequency-list fallback for the remaining censored tokens.
    let mut out = String::new();
    let mut pos = 0usize;
    for m in token_rx().find_iter(&work) {
        let tok = m.as_str();
        out.push_str(&work[pos..m.start()]);
        if tok.chars().any(|c| CENSOR_CHARS.contains(c)) {
            let (rep, ask) = fallback(tok);
            out.push_str(&rep);
            if let Some(a) = ask {
                asks.push(a);
            }
        } else {
            out.push_str(tok);
        }
        pos = m.end();
    }
    out.push_str(&work[pos..]);
    work = out;

    // Context windows (±18 chars with "…" ellipses) are filled AFTER the
    // pass-2 rewrite, matching the Python (the token may itself have been
    // replaced by then — the find simply fails and the whole string is used).
    let wc: Vec<char> = work.chars().collect();
    let lc: Vec<char> = work.to_lowercase().chars().collect();
    for a in asks.iter_mut() {
        let tl: Vec<char> = a.token.to_lowercase().chars().collect();
        match find_chars(&lc, &tl) {
            Some(i) => {
                let s = i.saturating_sub(18);
                let e = (i + tl.len() + 18).min(wc.len());
                let seg: String = wc[s..e].iter().collect();
                a.context = format!(
                    "{}{}{}",
                    if s == 0 { "" } else { "…" },
                    seg,
                    if e < wc.len() { "…" } else { "" }
                );
            }
            None => a.context = work.clone(),
        }
    }
    (work, asks)
}

/// Confident-only uncensoring for identity comparison: censored forms
/// fold to their plain word ("B*tch", "B＊atch" and "Bitch" all normalize
/// to the same stem) so the on-disk skip check keeps matching after the
/// one-time cleanup renames a file. Ambiguous fragments are left as they
/// are — the fold must stay deterministic, so no user input can change
/// matching between runs.
pub fn uncensor_fold(t: &str) -> String {
    uncensor_title(t).0
}

// ---------------------------------------------------------------------------
// Cross-language verification against reference/scyt_match.py.
// Fixture: tests/fixtures/scyt_reference.json, generated windowless by
// _scyt_port/gen_fixture.py from the Python reference module.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../tests/fixtures/scyt_reference.json"))
            .expect("scyt_reference.json parses")
    }

    #[test]
    fn words_list_matches_reference() {
        let f = fixture();
        let count = f["words_meta"]["count"].as_u64().unwrap() as usize;
        let first = f["words_meta"]["first"].as_str().unwrap();
        let raw: Vec<&str> = include_str!("../assets/words.txt").split_whitespace().collect();
        assert_eq!(raw.len(), count, "word count matches decompressed _WORDS_B64");
        assert_eq!(raw[0], first, "rank-0 word matches");
        let w = words();
        assert_eq!(w.rank.values().max().copied(), Some(count - 1));
        assert_eq!(w.rank.get(first), Some(&0));
        // spot-check the rank order is preserved (first ten lines ascending)
        for (i, word) in raw.iter().take(10).enumerate() {
            assert_eq!(w.rank.get(word), Some(&i));
        }
    }

    #[test]
    fn clean_yt_title_matches_reference() {
        let f = fixture();
        for row in f["clean_yt_title"].as_array().unwrap() {
            let input = row[0].as_str().unwrap();
            let expected = row[1].as_str().unwrap();
            assert_eq!(clean_yt_title(input), expected, "clean_yt_title({input:?})");
        }
    }

    #[test]
    fn strip_premiere_label_matches_reference() {
        let f = fixture();
        for row in f["strip_premiere_label"].as_array().unwrap() {
            let input = row[0].as_str().unwrap();
            let expected = row[1].as_str().unwrap();
            assert_eq!(strip_premiere_label(input), expected, "strip_premiere_label({input:?})");
        }
    }

    #[test]
    fn clean_freedl_legacy_matches_reference() {
        let f = fixture();
        for row in f["clean_freedl_legacy"].as_array().unwrap() {
            let input = row[0].as_str().unwrap();
            let expected = row[1].as_str().unwrap();
            // force == true runs the legacy cleaner (clean_core not ported yet)
            assert_eq!(clean_freedl_title(input, true), expected, "legacy({input:?})");
        }
    }

    #[test]
    fn clean_freedl_unforced_is_identity_until_clean_core_lands() {
        // clean_core delegation has no Rust counterpart yet: force == false
        // must return the title unchanged (mirror of _core_clean_title with
        // every toggle off).
        for input in [
            "[FREE DL 06] Song",
            "(Limited Free Download) Song",
            "Premiere - Nancy - El Ritmo (Edit)",
            "egosh＊t",
        ] {
            assert_eq!(clean_freedl_title(input, false), input, "unforced({input:?})");
        }
    }

    #[test]
    fn uncensor_matches_reference() {
        let f = fixture();
        for row in f["uncensor"].as_array().unwrap() {
            let input = row[0].as_str().unwrap();
            let expected = row[1].as_str().unwrap();
            let (got, asks) = uncensor_title(input);
            assert_eq!(got, expected, "uncensor_title({input:?})");
            let exp_asks = row[2].as_array().unwrap();
            assert_eq!(asks.len(), exp_asks.len(), "ask count for {input:?}");
            for (a, e) in asks.iter().zip(exp_asks) {
                assert_eq!(a.token, e["token"].as_str().unwrap(), "ask token {input:?}");
                let exp_c: Vec<&str> = e["candidates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect();
                assert_eq!(a.candidates, exp_c, "ask candidates {input:?}");
                assert_eq!(a.context, e["context"].as_str().unwrap(), "ask context {input:?}");
            }
        }
    }

    #[test]
    fn uncensor_fold_is_confident_only() {
        assert_eq!(uncensor_fold("Song B*tch (Extended Mix)"), "Song Bitch (Extended Mix)");
        assert_eq!(uncensor_fold("B*tch"), "Bitch");
        // ambiguous fragment: fold leaves it as it is
        assert_eq!(uncensor_fold("L*ck"), "L*ck");
    }

    #[test]
    fn match_case_casing_rules() {
        assert_eq!(match_case("F-K", "fuck"), "FUCK");
        assert_eq!(match_case("f-k", "fuck"), "fuck");
        assert_eq!(match_case("B*tch", "bitch"), "Bitch");
        assert_eq!(match_case("*", "ass"), "ass"); // no letters -> word
    }

    #[test]
    fn clean_cats_toggles() {
        set_clean_cats(&[("freedl", true), ("censor", true), ("bogus", true)]);
        assert_eq!(active_clean_cats(), vec!["freedl"], "censor never active-listed");
        let snap = clean_cats();
        assert!(snap.freedl && snap.censor);
        set_clean_cats(&[("freedl", false)]);
        assert!(active_clean_cats().is_empty());
        let snap = clean_cats();
        assert!(!snap.freedl && snap.censor);
        // restore defaults
        set_clean_cats(&[("censor", false)]);
        assert!(active_clean_cats().is_empty());
    }
}