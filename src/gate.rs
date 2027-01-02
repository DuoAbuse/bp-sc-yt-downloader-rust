//! bp_match.py port — the match gate: entry helpers (cleaning, credit
//! split, query building), the per-candidate gate booleans, the EXACT /
//! STRONG / WEAK / NONE tier table, the selection order and the
//! Extended-sibling preference. The lane/search side lives in bp_client;
//! this module is pure computation over `Row`s.
//!
//! Matching reuses the app's battle-tested SC/YT core (`identity.rs`, the
//! scyt_match port) instead of inventing a second matcher:
//!
//!   * `same_song` carries the named-remix-group gate — the LAZARUS trap
//!     ("Anthem 2006 (LAZARUS Remix)" must not be stood in for by the bare
//!     Original) — and the leet/accent/diacritic folds come for free.
//!   * `named_remix_groups` splits edit groups on the BP side too.
//!   * `credit_in` / `artist_aliases` do the artist check.
//!   * `yt_match_candidate` ranks the rows; its score only ORDERS
//!     candidates — the tier comes from the explicit gate booleans, never
//!     from the float.
//!
//! Gate order (§3.3), evaluated per candidate: credit, identity, remix,
//! duration, year, isrc (boost only), bpm (informational).
//!
//! Tiers (§3.4):
//!   EXACT  credit full/token · identity · no remix conflict · duration ok ·
//!          year ok/unknown.
//!   STRONG credit full/token · identity · no remix conflict · year ok/unknown
//!          · duration near/unknown.
//!   WEAK   identity with any credit present AND the title-exact gate, or a
//!          LABELLED mismatch without identity (year mismatch, or both sides
//!          naming different edits).
//!   NONE   no candidates, credit absent from every row, or nothing holds.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::clean;
use crate::identity::{
    EDIT_WORDS, FAMILY, VERSION_QUALIFIERS, artist_aliases, author_tokens,
    credit_in, drop_edit_only_groups, identity_tokens, named_remix_groups,
    norm_title, same_song, tokens_in, yt_match_candidate, ScytCandidate,
};
use crate::model::{MatchTier, Row, ScEntry};

pub const DUR_OK: f64 = 10.0; // §3.3: |SC − BP| ≤ 10 s = the right edit
pub const DUR_NEAR: f64 = 45.0; // beyond this: teaser / liveset / wrong edit

// --------------------------------------------------------------------------
// regexes / vocab
// --------------------------------------------------------------------------

fn year_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\b(?:19|20)\d{2}\b").unwrap())
}

fn dash_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\s[-–—]\s").unwrap())
}

fn ws_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\s+").unwrap())
}

fn mix_group_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"[\[(]([^\])]*)[\])]").unwrap())
}

/// EDIT_WORDS ∪ FAMILY ∪ VERSION_QUALIFIERS — the vocabulary the
/// title-exact gate strips before comparing identity-token sets.
fn strip_vocab() -> &'static BTreeSet<&'static str> {
    static V: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    V.get_or_init(|| {
        EDIT_WORDS
            .iter()
            .chain(FAMILY.iter())
            .chain(VERSION_QUALIFIERS.iter())
            .copied()
            .collect()
    })
}

// --------------------------------------------------------------------------
// durations
// --------------------------------------------------------------------------

/// Seconds as f64 from a number, "M:SS", "H:MM:SS", bare "SS" or null.
/// Anything unparseable is None (unknown), never a crash — duration gates
/// degrade to "unknown" then. (Lane 1 serves "5:34" strings; lane 2 v4
/// serves integer seconds.)
pub fn parse_duration(v: Option<&Value>) -> Option<f64> {
    let v = v.filter(|v| !v.is_null())?;
    if let Some(n) = v.as_f64() {
        return Some(n);
    }
    parse_duration_s(v.as_str()?)
}

/// The string half of parse_duration (the row builders keep duration_raw
/// as a stringified value and re-parse through here).
pub fn parse_duration_s(s0: &str) -> Option<f64> {
    let s = s0.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(n) = s.parse::<f64>() {
        return Some(n);
    }
    // ASCII digits only: BP/SC serve ASCII clock strings (py's str.isdigit
    // also accepts Unicode digits — no fixture case exercises one).
    let parts: Vec<&str> = s.split(':').collect();
    if !(1..=3).contains(&parts.len()) {
        return None;
    }
    let mut total = 0.0f64;
    for p in parts {
        let p = p.trim();
        if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        total = total * 60.0 + p.parse::<f64>().ok()?;
    }
    Some(total)
}

// --------------------------------------------------------------------------
// entry helpers — cleaning, credit split, query building
// --------------------------------------------------------------------------

fn fold_alnum(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

/// NFKC-fold (bold 𝐅𝐑𝐄𝐄 → FREE), strip free-download promos, drop a
/// trailing "by <name>" credit that repeats the entry's own author field,
/// and a leftover leading separator ("| TITLE"); collapse whitespace.
///
/// The promo strip is query-side, not name-side: every caller of this
/// helper builds a search query or a gate comparison, never a filename.
///
/// The " by " suffix only goes when it names the entry's own author
/// (alphanumeric-folded compare, so "&"/case/spacing variants match) and
/// carries no closing bracket, so "(Remixed by Bob)" or "Cover by Bob"
/// under a different author field stay.
pub fn clean_entry_title(entry: &ScEntry) -> String {
    let mut t: String = entry.title.nfkc().collect();
    t = clean::clean_freedl_title(&t, true);
    t = t
        .trim_start_matches(|c: char| c.is_whitespace() || "|·•~*/#".contains(c))
        .to_string();
    t = ws_re().replace_all(&t, " ").to_string();
    let author = entry.author.trim();
    if !author.is_empty() {
        // Last " by " occurrence, case-insensitive, byte-safe (char-index
        // scan — py's rfind is codepoint-based; a lowercase-length change
        // on non-ASCII would misalign a byte-index slice).
        let lb: Vec<char> = t.to_lowercase().chars().collect();
        let tb: Vec<char> = t.chars().collect();
        let pat = [' ', 'b', 'y', ' '];
        let mut idx: Option<usize> = None;
        let mut i = 0;
        while i + 4 <= lb.len() {
            if lb[i..i + 4] == pat {
                idx = Some(i);
            }
            i += 1;
        }
        if let Some(i) = idx
            && i > 0 {
                let head: String = tb[..i].iter().collect();
                let tail: String = tb[i + 4..].iter().collect();
                let head = head.trim().to_string();
                let tail = tail.trim().to_string();
                if !head.is_empty()
                    && fold_alnum(&tail) == fold_alnum(author)
                    && !tail.chars().any(|c| ")]}".contains(c))
                {
                    t = head;
                }
            }
    }
    t
}

/// ("Artist", "Song") when the title leads with a credit before a dash
/// that sits outside brackets; else ("", title). "D-Block & S-te-Fan" never
/// splits (no spaced dash); "[Hard Edit]" never splits (bracket depth).
pub fn split_credit(title: &str) -> (String, String) {
    let t = title;
    let mut depth: i32 = 0;
    let mut first: Option<(usize, usize)> = None;
    for (i, ch) in t.char_indices() {
        if ch == '(' || ch == '[' || ch == '{' {
            depth += 1;
        } else if ch == ')' || ch == ']' || ch == '}' {
            depth = (depth - 1).max(0);
        } else if depth == 0 && first.is_none() {
            // py: _DASH_RE.match(t, i) — anchored AT i.
            if let Some(m) = dash_re().find_at(t, i)
                && m.start() == i {
                    first = Some((m.start(), m.end()));
                }
        }
    }
    let Some((s, e)) = first else {
        return (String::new(), t.to_string());
    };
    let credit = t[..s].trim_matches(|c| " |·•~/".contains(c)).to_string();
    let rest = t[e..].trim().to_string();
    if credit.is_empty()
        || credit.chars().count() > 80
        || !credit.chars().any(|c| c.is_ascii_alphanumeric())
    {
        return (String::new(), t.to_string());
    }
    (credit, rest)
}

/// The artist credit line: explicit field first, else the title's
/// "Artist - Song" left side. The SC author field feeds build_query /
/// cache_key but NOT this line — an author-fallback credit would gate the
/// whole pool by an uploader alias.
pub fn resolve_credit(entry: &ScEntry) -> String {
    let credit = entry.artist.trim();
    if !credit.is_empty() {
        return credit.to_string();
    }
    split_credit(&clean_entry_title(entry)).0
}

/// BP search query: credit + title core. Edit groups are KEPT (they are
/// identity) and the year stays (§3.6.1). When the artist field is given
/// separately and the title repeats it as a leading "Artist - " credit, the
/// credit is stripped from the title so the query is "Credit Title".
pub fn build_query(entry: &ScEntry) -> String {
    let mut t = clean_entry_title(entry);
    let credit_field = entry.artist.trim();
    let credit;
    if !credit_field.is_empty() {
        let (c2, t2) = split_credit(&t);
        if !c2.is_empty() && norm_title(&c2) == norm_title(credit_field) {
            t = t2;
        }
        credit = credit_field.to_string();
    } else {
        let (c, t2) = split_credit(&t);
        t = t2;
        // The SC author field vouches for the query too — a title-only
        // search on a generic one-word title returns the whole pool.
        credit = if c.is_empty() {
            entry.author.trim().to_string()
        } else {
            c
        };
    }
    let q = [credit, t.trim().to_string()]
        .into_iter()
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    ws_re().replace_all(&q, " ").trim().to_string()
}

/// (credit, title-without-edit-only-groups) — Extended/Radio variants of
/// one song share a cache slot because one search returns all variants.
/// Whitespace is collapsed: drop_edit_only_groups leaves the group's
/// surroundings double-spaced.
pub fn cache_key(entry: &ScEntry) -> (String, String) {
    let mut t = clean_entry_title(entry);
    let credit_field = entry.artist.trim();
    let credit;
    if credit_field.is_empty() {
        let (c, t2) = split_credit(&t);
        t = t2;
        credit = if c.is_empty() {
            entry.author.trim().to_string()
        } else {
            c
        };
    } else {
        credit = credit_field.to_string();
    }
    (
        norm_title(&credit),
        norm_title(&drop_edit_only_groups(&t))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )
}

// --------------------------------------------------------------------------
// gate state enums
// --------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RemixState {
    Aligned,
    Conflict,
    Bare,
    #[default]
    NotAsked,
}

impl RemixState {
    pub fn as_str(self) -> &'static str {
        match self {
            RemixState::Aligned => "aligned",
            RemixState::Conflict => "conflict",
            RemixState::Bare => "bare",
            RemixState::NotAsked => "not_asked",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DurState {
    Ok,
    Near,
    Off,
    #[default]
    Unknown,
}

impl DurState {
    pub fn as_str(self) -> &'static str {
        match self {
            DurState::Ok => "ok",
            DurState::Near => "near",
            DurState::Off => "off",
            DurState::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum YearState {
    Ok,
    Mismatch,
    #[default]
    Unknown,
}

impl YearState {
    pub fn as_str(self) -> &'static str {
        match self {
            YearState::Ok => "ok",
            YearState::Mismatch => "mismatch",
            YearState::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum IsrcState {
    Match,
    Diff,
    #[default]
    Unknown,
}

impl IsrcState {
    pub fn as_str(self) -> &'static str {
        match self {
            IsrcState::Match => "match",
            IsrcState::Diff => "diff",
            IsrcState::Unknown => "unknown",
        }
    }
}

// --------------------------------------------------------------------------
// credit state
// --------------------------------------------------------------------------

fn set_of_strs(s: &str) -> BTreeSet<String> {
    s.split_whitespace().map(str::to_string).collect()
}

/// full / partial / token / title / title_partial / unknown / "".
///
/// Artist field first (the release credit is authoritative); the title+mix
/// hay second — an act named only inside "(X Remix)" proves less, hence the
/// "title" states. "token": some single act token sits in the artist field
/// (credit "HYPNØTIK X GO$PEL" vs artist "Hypnotik"), or — the title vouch,
/// the Hurt You rescue — the row's artist tokens all sit in the SC entry's
/// own title while the resolved credit names nobody (uploader-credit rows:
/// author "Kobosil", title "Vlace & KSN | Hurt You").
fn credit_state(
    atoks: &[String],
    aliases: &[BTreeSet<String>],
    row: &Row,
    vouch: &BTreeSet<String>,
) -> String {
    if atoks.is_empty() {
        return "unknown".to_string();
    }
    let artist_hay = set_of_strs(&norm_title(&row.artist));
    let state = credit_in(atoks, aliases, &artist_hay);
    if !state.is_empty() {
        return state.to_string();
    }
    // An "Artist - Title" credit embedded in the row's title field IS the
    // primary artist when an act alias matches it.
    let present = aliases
        .iter()
        .flat_map(|a| a.iter())
        .filter(|t| tokens_in(&[t.to_string()].into_iter().collect(), &artist_hay))
        .count();
    if present > 0 {
        return "token".to_string();
    }
    let (c2, _t2) = split_credit(&row.title);
    if !c2.is_empty() {
        let hay = set_of_strs(&norm_title(&c2));
        let state = credit_in(atoks, aliases, &hay);
        if !state.is_empty() {
            return state.to_string();
        }
    }
    let full_hay = set_of_strs(&norm_title(&format!("{} {}", row.title, row.mix_name)));
    let state = credit_in(atoks, aliases, &full_hay);
    match state {
        "full" => "title".to_string(),
        "partial" => "title_partial".to_string(),
        _ => {
            // Title vouch: the SC entry's own title names EVERY token of
            // the row's artist field even though the resolved credit names
            // nobody — the uploader-credit shape. Without this the artist
            // gate empties the pool before tier_of sees the exact row (the
            // 2027-01-02 Hurt You misroute). Every token, not any: one
            // vouched act plus a stranger is not the vouched act.
            let row_toks = set_of_strs(&norm_title(&row.artist));
            if !row_toks.is_empty() && row_toks.iter().all(|t| vouch.contains(t)) {
                "token".to_string()
            } else {
                String::new()
            }
        }
    }
}

/// Year tokens from the release field and the RAW title/mix. Raw on
/// purpose: norm_title folds digits into lookalike letters for act-name
/// identity, which would eat "2006" whole.
fn row_years(row: &Row) -> BTreeSet<String> {
    let mut years = BTreeSet::new();
    if let Some(m) = year_re().find(&row.year) {
        years.insert(m.as_str().to_string());
    }
    for m in year_re().find_iter(&format!("{} {}", row.title, row.mix_name)) {
        years.insert(m.as_str().to_string());
    }
    years
}

/// Groups from an UNBRACKETED mix_name ("LAZARUS Remix", "Continuous
/// Mix"): a FAMILY word plus a distinguishing name -> one pseudo-group.
/// Edit-only mixes ("Original Mix", "Radio Edit") contribute nothing.
fn mix_groups(mix: &str) -> Vec<BTreeSet<String>> {
    let toks = set_of_strs(&norm_title(mix));
    if toks.is_empty() || !toks.iter().any(|t| FAMILY.contains(&t.as_str())) {
        return vec![];
    }
    let dist: BTreeSet<String> = toks
        .iter()
        .filter(|t| {
            !EDIT_WORDS.contains(&t.as_str()) && !FAMILY.contains(&t.as_str())
        })
        .cloned()
        .collect();
    if dist.is_empty() {
        vec![]
    } else {
        vec![dist]
    }
}

/// Readable names for remix/edit groups: token sets → display strings,
/// several groups joined " + ", de-duplicated.
fn edit_names(groups: &[BTreeSet<String>]) -> String {
    let mut out: Vec<String> = vec![];
    for g in groups {
        let name = g.iter().cloned().collect::<Vec<_>>().join(" ").to_titlecase_ascii();
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    out.join(" + ")
}

trait ToTitleCase {
    fn to_titlecase_ascii(&self) -> String;
}

impl ToTitleCase for str {
    /// Python str.title() over the (already folded, lowercase) tokens:
    /// each word's first char upper, rest lower. ASCII is all the folded
    /// vocabulary carries.
    fn to_titlecase_ascii(&self) -> String {
        let mut out = String::new();
        let mut start = true;
        for ch in self.chars() {
            if ch.is_whitespace() {
                start = true;
                out.push(ch);
            } else if start {
                out.extend(ch.to_uppercase());
                start = false;
            } else {
                out.extend(ch.to_lowercase());
            }
        }
        out
    }
}

/// Variant class of a BP mix_name: ext / orig / radio (club, vocal,
/// instrumental fold in) / plain.
fn mix_kind(mix: &str) -> &'static str {
    let toks = set_of_strs(&norm_title(mix));
    if toks.contains("extended") {
        "ext"
    } else if toks.contains("original") {
        "orig"
    } else if ["radio", "club", "vocal", "instrumental"]
        .iter()
        .any(|w| toks.contains(*w))
    {
        "radio"
    } else {
        "plain"
    }
}

/// True when the SC title itself names a version qualifier other than
/// extended — then an Extended sibling must NOT displace the chosen mix.
fn sc_asks_edit(sc_title: &str) -> bool {
    let toks = set_of_strs(&norm_title(sc_title));
    toks.iter()
        .any(|t| t != "extended" && VERSION_QUALIFIERS.contains(&t.as_str()))
}

/// Title-exactness for the WEAK gate (§3.4): the SC title core and the
/// BP title+mix must name the same song. Identity-token sets equal after
/// stripping edit/family/version vocabulary, or the BP side is the SC side
/// plus bracketed-group tokens only. Bare containment is NOT exact.
///
/// 4-digit year tokens are stripped from both raw strings BEFORE
/// tokenizing — years are the year gate's jurisdiction. Stripping must
/// happen pre-fold: the folded form no longer matches YEAR_RE.
fn title_exact(sc_core: &str, cand_full: &str) -> bool {
    fn idt(t: &str) -> BTreeSet<String> {
        let stripped = year_re().replace_all(t, " ");
        identity_tokens(&stripped)
            .into_iter()
            .filter(|w| !strip_vocab().contains(w.as_str()))
            .collect()
    }
    let a = idt(sc_core);
    let b = idt(cand_full);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    if a.is_subset(&b) {
        let mut grp: BTreeSet<String> = BTreeSet::new();
        for m in mix_group_re().captures_iter(cand_full) {
            for w in norm_title(&m[1]).split_whitespace() {
                if !strip_vocab().contains(w) {
                    grp.insert(w.to_string());
                }
            }
        }
        b.difference(&a).all(|t| grp.contains(t))
    } else {
        false
    }
}

// --------------------------------------------------------------------------
// per-candidate evaluation
// --------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Eval {
    row: Row,
    credit: String,
    identity: bool,
    remix: RemixState,
    duration: DurState,
    dur_diff: Option<f64>,
    year: YearState,
    isrc: IsrcState,
    bpm_diff: Option<f64>,
    score: f64,
    cand_full: String,
    sc_edit: String,
    cand_edit: String,
    title_exact: bool,
    author_known: bool,
    sc_words: usize,
    author_ok: bool,
}

/// Per-candidate gate booleans (§3.3 order). `sc_core` is the SC title
/// WITHOUT the embedded credit — the credit gate covers the artist
/// dimension, so identity compares title cores on both sides.
#[allow(clippy::too_many_arguments)]
fn eval_candidate(
    sc_core: &str,
    atoks: &[String],
    aliases: &[BTreeSet<String>],
    vouch: &BTreeSet<String>,
    sc_groups: &[BTreeSet<String>],
    want_years: &BTreeSet<String>,
    entry_isrc: &str,
    entry_bpm: Option<f64>,
    sc_dur: Option<f64>,
    row: Row,
    score: f64,
) -> Eval {
    let cand_title = row.title.clone();
    let mix = row.mix_name.trim().to_string();
    let cand_full = if !mix.is_empty()
        && !cand_title.to_lowercase().contains(&mix.to_lowercase())
    {
        format!("{cand_title} ({mix})")
    } else {
        cand_title.clone()
    };
    let credit = credit_state(atoks, aliases, &row, vouch);
    // BP rows often carry "Artist - Title" in the title field; identity
    // compares TITLE CORES on both sides.
    let (c2, t2) = split_credit(&cand_full);
    let stripped = if !c2.is_empty() && !t2.trim().is_empty() {
        t2.trim().to_string()
    } else {
        String::new()
    };
    let identity = same_song(
        sc_core,
        if stripped.is_empty() { &cand_full } else { &stripped },
        &credit,
    );

    let (remix, sc_edit, cand_edit) = if !sc_groups.is_empty() {
        let mut cand_groups = named_remix_groups(&mix);
        cand_groups.extend(named_remix_groups(&cand_title));
        cand_groups.extend(mix_groups(&mix));
        let aligned = sc_groups
            .iter()
            .any(|g| cand_groups.iter().any(|cg| !g.is_disjoint(cg)));
        if aligned {
            (RemixState::Aligned, String::new(), String::new())
        } else if !cand_groups.is_empty() {
            // Edit mismatch: the SC title names an edit and the BP row names
            // a DIFFERENT one. The names ride along so the router can label
            // the fallback.
            (
                RemixState::Conflict,
                edit_names(sc_groups),
                edit_names(&cand_groups),
            )
        } else {
            (RemixState::Bare, String::new(), String::new())
        }
    } else {
        (RemixState::NotAsked, String::new(), String::new())
    };

    let (duration, dur_diff) = match (sc_dur, row.duration) {
        (Some(s), Some(c)) => {
            let d = (c - s).abs();
            let st = if d <= DUR_OK {
                DurState::Ok
            } else if d <= DUR_NEAR {
                DurState::Near
            } else {
                DurState::Off
            };
            (st, Some(d))
        }
        _ => (DurState::Unknown, None),
    };

    let year = if want_years.is_empty() {
        YearState::Unknown
    } else {
        let cand_years = row_years(&row);
        if cand_years.iter().any(|y| want_years.contains(y)) {
            YearState::Ok
        } else if !cand_years.is_empty() {
            YearState::Mismatch
        } else {
            YearState::Unknown
        }
    };

    let e_isrc = entry_isrc.trim().to_uppercase();
    let c_isrc = row.isrc.as_deref().unwrap_or("").trim().to_uppercase();
    let isrc = if !e_isrc.is_empty() && !c_isrc.is_empty() {
        if e_isrc == c_isrc {
            IsrcState::Match
        } else {
            IsrcState::Diff
        }
    } else {
        IsrcState::Unknown
    };

    let bpm_diff = match (entry_bpm, row.bpm) {
        (Some(a), Some(b)) => Some((a - b).abs()),
        _ => None,
    };

    Eval {
        row,
        credit,
        identity,
        remix,
        duration,
        dur_diff,
        year,
        isrc,
        bpm_diff,
        score,
        cand_full,
        sc_edit,
        cand_edit,
        title_exact: false,
        author_known: false,
        sc_words: 0,
        author_ok: false,
    }
}

/// Tier table (§3.4) from the gate booleans — never from the raw score.
///
/// Caps: an unknown credit (no artist field, no splittable title) caps at
/// WEAK — title + duration alone do NOT prove the act. A "title" credit
/// (act named only inside the title) caps at WEAK too: the artist field is
/// counter-evidence. WEAK rule A' demands title-exactness (and the
/// author vouch for the near bucket); rule B' fires only on LABELLED
/// mismatches (year mismatch, both-named edit conflict).
fn tier_of(e: &Eval) -> MatchTier {
    let strong_cr = e.credit == "full" || e.credit == "token";
    if e.identity
        && strong_cr
        && e.remix != RemixState::Conflict
        && e.duration == DurState::Ok
        && (e.year == YearState::Ok || e.year == YearState::Unknown)
    {
        return MatchTier::Exact;
    }
    if strong_cr
        && e.identity
        && e.remix != RemixState::Conflict
        && (e.duration == DurState::Ok
            || e.duration == DurState::Near
            || e.duration == DurState::Unknown)
        && (e.year == YearState::Ok || e.year == YearState::Unknown)
    {
        return MatchTier::Strong;
    }
    // WEAK rule A': identity + credit present, gated by title-exactness;
    // the near bucket additionally needs the author vouching for the row.
    if e.identity
        && ["full", "token", "title", "title_partial", "partial", "unknown"]
            .contains(&e.credit.as_str())
        && e.title_exact && (e.duration != DurState::Near || e.author_ok) {
            // One-word title + unknown credit + a known SC author the row
            // side never mentions = the trivial-identity coincidence stack.
            if e.credit != "unknown"
                || e.author_ok
                || !e.author_known
                || e.sc_words > 1
            {
                return MatchTier::Weak;
            }
        }
    // WEAK rule B': no identity + credit, but a LABELLED mismatch — a year
    // that disagrees, or two sides naming different edits of one song.
    if !e.identity
        && ["full", "token", "partial", "unknown"].contains(&e.credit.as_str())
        && (e.year == YearState::Mismatch
            || (e.remix == RemixState::Conflict
                && !e.sc_edit.is_empty()
                && !e.cand_edit.is_empty()))
    {
        return MatchTier::Weak;
    }
    MatchTier::None
}

// --------------------------------------------------------------------------
// the gate surface
// --------------------------------------------------------------------------

/// One evaluated row as the gates report it (bp_match gates["rows"]).
/// The compare strip reads a subset today; the rest (id, year, credit,
/// identity flags, per-state verdicts) mirror the pyw dict for the
/// phase-3 row inspector.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct RowInfo {
    pub id: Option<String>,
    pub title: String,
    pub mix_name: String,
    pub artist: String,
    pub duration: Option<f64>,
    pub year: String,
    pub credit: String,
    pub identity: bool,
    pub remix: RemixState,
    pub duration_state: DurState,
    pub year_state: YearState,
    pub isrc: IsrcState,
    pub title_exact: bool,
    pub author_ok: bool,
    pub score: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Gates {
    pub n_candidates: usize,
    pub pool: usize,
    pub credit: String,
    pub identity: bool,
    pub remix: RemixState,
    pub duration: DurState,
    pub dur_diff: Option<f64>,
    pub year: YearState,
    pub isrc: IsrcState,
    pub bpm_diff: Option<f64>,
    pub score: f64,
    pub edit_mismatch: bool,
    pub edit_sc: String,
    pub edit_bp: String,
    pub title_exact: bool,
    pub author_ok: bool,
    pub author_known: bool,
    pub swap: Option<String>,
    pub lane: Option<String>,
    pub reason_note: Option<String>,
    pub rows: Vec<RowInfo>,
}

#[derive(Clone, Debug)]
pub struct GateResult {
    pub tier: MatchTier,
    pub reason: String,
    /// The chosen row (F3 downloads chosen.id); None on NONE.
    pub chosen: Option<Row>,
    pub edit_mismatch: bool,
    pub gates: Gates,
    /// Stamped by the search+gate convenience (match_entry).
    pub lane: Option<String>,
    pub query: String,
    pub n_candidates: usize,
}

/// {tier, reason, chosen_variant, gates} — §5.1's gate surface.
///
/// `candidates` are canonical rows (search_candidates output). `sc_dur`
/// overrides the entry's duration (seconds). Selection order: identity >
/// remix aligned > duration ok > year ok > isrc match > full credit >
/// ranker score > closest duration.
pub fn gate(entry: &ScEntry, candidates: &[Row], sc_dur: Option<f64>) -> GateResult {
    let sc_title = clean_entry_title(entry);
    let credit = resolve_credit(entry);
    let sc_dur = sc_dur.or(entry.duration);
    let rows: Vec<Row> = candidates.to_vec();

    let mut gates = Gates {
        n_candidates: rows.len(),
        ..Default::default()
    };
    if rows.is_empty() {
        gates.reason_note = Some("no candidates".to_string());
        return GateResult {
            tier: MatchTier::None,
            reason: "no candidates".to_string(),
            chosen: None,
            edit_mismatch: false,
            gates,
            lane: None,
            query: String::new(),
            n_candidates: 0,
        };
    }

    let atoks = author_tokens(&credit);
    let aliases = artist_aliases(&credit);
    let sc_groups = named_remix_groups(&sc_title);
    // RAW title for years: norm_title's digit→letter fold would turn
    // "2006" into "2oo6" and the year gate would see nothing.
    let want_years: BTreeSet<String> = year_re()
        .find_iter(&sc_title)
        .map(|m| m.as_str().to_string())
        .collect();
    // Title CORE for the identity gate.
    let (sc_cr, sc_rest) = split_credit(&sc_title);
    let _ = sc_cr;
    let sc_core = {
        let r = sc_rest.trim();
        if r.is_empty() { sc_title.clone() } else { r.to_string() }
    };

    // Title vouch hay: the entry's own title can name the act even when the
    // resolved credit does not (uploader-credit rows — credit_state).
    let vouch = set_of_strs(&norm_title(&sc_title));

    // Rank with the app's own scorer for ORDERING only. Rows get
    // channel=artist so the credit signals fire.
    let order_rows: Vec<ScytCandidate> = rows
        .iter()
        .map(|r| ScytCandidate {
            title: r.title.clone(),
            channel: if r.channel.is_empty() {
                r.artist.clone()
            } else {
                r.channel.clone()
            },
            duration: r.duration,
        })
        .collect();
    let mut score_by_idx: HashMap<usize, f64> = HashMap::new();
    let (_best, _bs, ranked) =
        yt_match_candidate(&sc_title, entry.author.trim(), &credit, &order_rows, sc_dur);
    for s in ranked {
        score_by_idx.insert(s.index, s.score);
    }

    let mut evaluated: Vec<Eval> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            eval_candidate(
                &sc_core,
                &atoks,
                &aliases,
                &vouch,
                &sc_groups,
                &want_years,
                &entry.isrc,
                entry.bpm,
                sc_dur,
                row.clone(),
                score_by_idx.get(&i).copied().unwrap_or(0.0),
            )
        })
        .collect();

    // WEAK evidence, per row: title-exactness (§3.4) and the author vouch.
    let author_toks = author_tokens(entry.author.trim());
    let author_known = !author_toks.is_empty();
    let author_set: BTreeSet<String> = author_toks.iter().cloned().collect();
    let sc_words = sc_core.split_whitespace().count();
    for e in evaluated.iter_mut() {
        e.title_exact = title_exact(&sc_core, &e.cand_full);
        e.author_known = author_known;
        e.sc_words = sc_words;
        let hay = set_of_strs(&norm_title(&format!(
            "{} {} {}",
            e.row.artist, e.row.title, e.row.mix_name
        )));
        e.author_ok = author_toks.is_empty() || tokens_in(&author_set, &hay);
    }

    // Artist gate: with a known credit, rows carrying none of it are out.
    let mut pool: Vec<&Eval> = if !atoks.is_empty() {
        evaluated.iter().filter(|e| !e.credit.is_empty()).collect()
    } else {
        evaluated.iter().collect()
    };

    fn sel_key(e: &Eval) -> (u8, u8, u8, u8, u8, u8, f64, f64) {
        (
            e.identity as u8,
            (e.remix == RemixState::Aligned) as u8,
            (e.duration == DurState::Ok) as u8,
            (e.year == YearState::Ok) as u8,
            (e.isrc == IsrcState::Match) as u8,
            (e.credit == "full") as u8,
            e.score,
            -(e.dur_diff.unwrap_or(1e9)),
        )
    }
    // sel_key holds f64 (score, -dur_diff) — py tuple sort works on floats,
    // Rust's Ord does not; partial_cmp with Equal on NaN keeps the order
    // total for the finite values that actually occur.
    pool.sort_by(|a, b| {
        sel_key(b)
            .partial_cmp(&sel_key(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut best: Option<&Eval> = pool.first().copied();

    // Extended-sibling preference (§3.4.1): SC rips of hard-techno tracks
    // are the Extended version even when the SC duration sits on the
    // Original. The swap fires only when the chosen row is orig/radio-type,
    // the SC title does not itself ask for a named version, and the sibling
    // is same-title, same-artist, credited (full/token), remix-conflict-
    // free, year-clean and duration-known; closest duration wins. 2.2.58:
    // the sibling must not be much SHORTER than the chosen mix.
    let mut swap_note: Option<String> = None;
    if let Some(b) = best
        && let Some(sd) = sc_dur
            && !sc_asks_edit(&sc_title)
                && ["orig", "radio"].contains(&mix_kind(&b.row.mix_name))
            {
                let br = &b.row;
                let bt = norm_title(&br.title).trim().to_string();
                let ba = norm_title(&br.artist).trim().to_string();
                let br_dur = br.duration;
                let sibs: Vec<&Eval> = evaluated
                    .iter()
                    .filter(|e| {
                        !std::ptr::eq(*e, b)
                            && mix_kind(&e.row.mix_name) == "ext"
                            && (e.credit == "full" || e.credit == "token")
                            && e.remix != RemixState::Conflict
                            && e.year != YearState::Mismatch
                            && e.row.duration.is_some()
                            && br_dur
                                .is_none_or(|bd| e.row.duration.unwrap() >= bd - 15.0)
                            && norm_title(&e.row.title).trim() == bt
                            && norm_title(&e.row.artist).trim() == ba
                    })
                    .collect();
                if let Some(pick) = sibs.iter().min_by(|x, y| {
                    let dx = (x.row.duration.unwrap() - sd).abs();
                    let dy = (y.row.duration.unwrap() - sd).abs();
                    dx.partial_cmp(&dy).unwrap_or(Ordering::Equal)
                })
                    && pick.row.id != br.id {
                        swap_note = Some(format!(
                            "Extended sibling '{}' preferred over '{}'",
                            if pick.row.mix_name.is_empty() {
                                "Extended Mix"
                            } else {
                                &pick.row.mix_name
                            },
                            if br.mix_name.is_empty() {
                                "chosen mix"
                            } else {
                                &br.mix_name
                            },
                        ));
                        best = Some(pick);
                    }
            }

    // Edit mismatch: the SC title names an edit, the best BP row names a
    // different one, and nothing overlaps.
    let edit_mm = best.is_some_and(|b| {
        b.remix == RemixState::Conflict && !b.sc_edit.is_empty() && !b.cand_edit.is_empty()
    });

    let (tier, reason) = match best {
        None => (
            MatchTier::None,
            format!(
                "artist credit absent from every candidate ({} rows)",
                rows.len()
            ),
        ),
        Some(b) => {
            let tier = tier_of(b);
            let rm_txt = if edit_mm {
                format!(
                    "edit mismatch (SC '{}' vs BP '{}')",
                    b.sc_edit, b.cand_edit
                )
            } else {
                b.remix.as_str().to_string()
            };
            let mut reason = format!(
                "credit {}; {}; remix {}; duration {}; year {}; isrc {}; rank {:.2}",
                b.credit,
                if b.identity {
                    "same recording"
                } else {
                    "title not identical"
                },
                rm_txt,
                b.duration.as_str(),
                b.year.as_str(),
                b.isrc.as_str(),
                b.score,
            );
            if let Some(d) = b.dur_diff {
                reason += &format!("; |Δdur| {:.1}s", d);
            }
            if let Some(s) = &swap_note {
                reason += &format!("; {s}");
            }
            (tier, reason)
        }
    };

    let chosen = best.map(|b| b.row.clone());

    gates.pool = pool.len();
    if let Some(b) = best {
        gates.credit = b.credit.clone();
        gates.identity = b.identity;
        gates.remix = b.remix;
        gates.duration = b.duration;
        gates.dur_diff = b.dur_diff;
        gates.year = b.year;
        gates.isrc = b.isrc;
        gates.bpm_diff = b.bpm_diff;
        gates.score = b.score;
        gates.title_exact = b.title_exact;
        gates.author_ok = b.author_ok;
    }
    gates.author_known = author_known;
    gates.edit_mismatch = edit_mm;
    gates.edit_sc = best.map(|b| b.sc_edit.clone()).unwrap_or_default();
    gates.edit_bp = best.map(|b| b.cand_edit.clone()).unwrap_or_default();
    gates.swap = swap_note;
    gates.rows = evaluated
        .iter()
        .map(|e| RowInfo {
            id: e.row.id.clone(),
            title: e.row.title.clone(),
            mix_name: e.row.mix_name.clone(),
            artist: e.row.artist.clone(),
            duration: e.row.duration,
            year: e.row.year.clone(),
            credit: e.credit.clone(),
            identity: e.identity,
            remix: e.remix,
            duration_state: e.duration,
            year_state: e.year,
            isrc: e.isrc,
            title_exact: e.title_exact,
            author_ok: e.author_ok,
            score: (e.score * 1000.0).round() / 1000.0,
        })
        .collect();

    GateResult {
        tier,
        reason,
        chosen,
        edit_mismatch: edit_mm,
        gates,
        lane: None,
        query: String::new(),
        n_candidates: rows.len(),
    }
}

// --------------------------------------------------------------------------
// tests
// --------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, title: &str, mix: &str, artist: &str, dur: Option<f64>) -> Row {
        Row {
            id: Some(id.to_string()),
            title: title.to_string(),
            mix_name: mix.to_string(),
            artist: artist.to_string(),
            channel: artist.to_string(),
            duration: dur,
            ..Default::default()
        }
    }

    fn entry(title: &str) -> ScEntry {
        ScEntry {
            title: title.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn parse_duration_shapes() {
        assert_eq!(parse_duration_s("5:34"), Some(334.0));
        assert_eq!(parse_duration_s("1:02:03"), Some(3723.0));
        assert_eq!(parse_duration_s("334"), Some(334.0));
        assert_eq!(parse_duration_s("249000"), Some(249000.0));
        assert_eq!(parse_duration_s(""), None);
        assert_eq!(parse_duration_s("a:b"), None);
        assert_eq!(parse_duration_s("1:2:3:4"), None);
        assert_eq!(parse_duration(Some(&serde_json::json!(249))), Some(249.0));
        assert_eq!(parse_duration(Some(&Value::Null)), None);
        assert_eq!(parse_duration(None), None);
    }

    #[test]
    fn split_credit_basics() {
        assert_eq!(
            split_credit("Anderex - Rey de Espadas"),
            ("Anderex".into(), "Rey de Espadas".into())
        );
        // no spaced dash -> no split
        assert_eq!(
            split_credit("D-Block & S-te-Fan - Ghost Towns"),
            ("D-Block & S-te-Fan".into(), "Ghost Towns".into())
        );
        // bracket depth: dash inside brackets doesn't split at depth 0...
        // "[Hard Edit] Song" has no dash at all outside brackets
        assert_eq!(
            split_credit("[Hard Edit] Song"),
            ("".into(), "[Hard Edit] Song".into())
        );
        // dash after a closed bracket splits on the credit
        assert_eq!(
            split_credit("(Intro) Anderex - Song"),
            ("(Intro) Anderex".into(), "Song".into())
        );
    }

    #[test]
    fn clean_entry_title_by_suffix() {
        let e = ScEntry {
            title: "Song by Uploader".into(),
            author: "uploader".into(),
            ..Default::default()
        };
        assert_eq!(clean_entry_title(&e), "Song");
        // different author -> stays
        let e2 = ScEntry {
            title: "Song by Uploader".into(),
            author: "Someone Else".into(),
            ..Default::default()
        };
        assert_eq!(clean_entry_title(&e2), "Song by Uploader");
        // closing bracket in the tail -> stays
        let e3 = ScEntry {
            title: "Song (Remixed by Bob)".into(),
            author: "Bob".into(),
            ..Default::default()
        };
        assert_eq!(clean_entry_title(&e3), "Song (Remixed by Bob)");
        // leading separator + promo strip
        let e4 = entry("| FREE DL Song");
        assert_eq!(clean_entry_title(&e4), "Song");
    }

    #[test]
    fn build_query_strips_repeated_credit() {
        let e = ScEntry {
            title: "Anderex - Rey de Espadas".into(),
            artist: "Anderex".into(),
            ..Default::default()
        };
        assert_eq!(build_query(&e), "Anderex Rey de Espadas");
        // no artist field: title split supplies the credit
        let e2 = entry("Anderex - Rey de Espadas");
        assert_eq!(build_query(&e2), "Anderex Rey de Espadas");
        // author fallback
        let e3 = ScEntry {
            title: "Rey de Espadas".into(),
            author: "Uploader".into(),
            ..Default::default()
        };
        assert_eq!(build_query(&e3), "Uploader Rey de Espadas");
    }

    #[test]
    fn cache_key_ignores_edit_groups() {
        let a = entry("Flexion (Original Mix)");
        let b = entry("Flexion (Extended Mix)");
        assert_eq!(cache_key(&a), cache_key(&b));
        let c = entry("Flexion");
        assert_eq!(cache_key(&a), cache_key(&c));
    }

    #[test]
    fn gate_no_candidates() {
        let e = entry("Anderex - Rey");
        let r = gate(&e, &[], None);
        assert_eq!(r.tier, MatchTier::None);
        assert_eq!(r.reason, "no candidates");
        assert_eq!(r.gates.reason_note.as_deref(), Some("no candidates"));
        assert!(r.chosen.is_none());
    }

    #[test]
    fn gate_exact_basic() {
        let e = ScEntry {
            title: "Anderex - Rey de Espadas".into(),
            duration: Some(205.0),
            ..Default::default()
        };
        let rows = vec![row("1", "Rey de Espadas", "Original Mix", "Anderex", Some(208.0))];
        let r = gate(&e, &rows, None);
        assert_eq!(r.tier, MatchTier::Exact, "reason: {}", r.reason);
        assert_eq!(r.gates.credit, "full");
        assert!(r.gates.identity);
        assert_eq!(r.chosen.as_ref().map(|c| c.id.as_deref()), Some(Some("1")));
    }

    #[test]
    fn gate_year_mismatch_caps_at_weak() {
        let e = ScEntry {
            title: "Anderex - Anthem 2006".into(),
            duration: Some(205.0),
            ..Default::default()
        };
        let rows = vec![row(
            "1",
            // pyw T10's shape: the row carries its OWN (wrong) year in title
            // and field alike — a title year matching want_years would read
            // "year ok", since row_years scans title + field like pyw 648.
            "Anthem 2019",
            "Original Mix",
            "Anderex",
            Some(207.0),
        )];
        let mut rows = rows;
        rows[0].year = "2019".into(); // wrong-year re-release shape
        // want_years {2006} from the entry title; row years {2019} -> mismatch.
        let r = gate(&e, &rows, None);
        assert_eq!(r.tier, MatchTier::Weak, "reason: {}", r.reason);
        assert_eq!(r.gates.year, YearState::Mismatch);
    }

    #[test]
    fn gate_unknown_credit_caps_at_weak() {
        // No artist field, no splittable credit: title + duration alone
        // must NOT tier STRONG ("Glow" theory-breaker).
        let e = entry("Prophecies");
        let rows = vec![row("1", "Prophecies", "Original Mix", "Vierre Cloud", Some(250.0))];
        let r = gate(&e, &rows, Some(252.0));
        assert_eq!(r.tier, MatchTier::Weak, "reason: {}", r.reason);
        assert_eq!(r.gates.credit, "unknown");
    }

    #[test]
    fn gate_credit_absent_from_every_row() {
        let e = ScEntry {
            title: "Rey de Espadas".into(),
            artist: "Anderex".into(),
            duration: Some(205.0),
            ..Default::default()
        };
        let rows = vec![row("1", "Rey de Espadas", "Original Mix", "Vierre Cloud", Some(206.0))];
        let r = gate(&e, &rows, None);
        assert_eq!(r.tier, MatchTier::None);
        assert!(r.reason.starts_with("artist credit absent"));
        assert_eq!(r.gates.pool, 0);
    }

    #[test]
    fn gate_extended_sibling_swap() {
        // Chosen row is the Original (duration sits on it); an Extended
        // sibling of the same title/artist exists and is not much shorter
        // -> the sibling wins.
        let e = ScEntry {
            title: "Anderex - Jurassic".into(),
            duration: Some(300.0),
            ..Default::default()
        };
        let rows = vec![
            row("1", "Jurassic", "Original Mix", "Anderex", Some(305.0)),
            row("2", "Jurassic", "Extended Mix", "Anderex", Some(330.0)),
        ];
        let r = gate(&e, &rows, None);
        assert_eq!(
            r.chosen.as_ref().map(|c| c.id.as_deref()),
            Some(Some("2")),
            "reason: {}",
            r.reason
        );
        assert!(r.gates.swap.is_some(), "reason: {}", r.reason);
    }

    #[test]
    fn title_exact_group_containment() {
        assert!(title_exact("Prophecies", "Prophecies (Anderex Remix)"));
        // pyw 743-748's _MIX_GROUP_RE is the same any-bracket-group regex,
        // so "(Live)" is group-covered like "(Anderex Remix)" and the row
        // stays a proper superset -> exact (an audit narrowing would want a
        // FAMILY word in the group; the rule stays pyw-wide).
        assert!(title_exact(
            "Prophecies",
            "Prophecies (Anderex Remix) (Live)"
        ));
        assert!(!title_exact("WANT ME", "Don't Tell Me You Want Me"));
    }

    #[test]
    fn edit_names_and_mix_kind() {
        let g: BTreeSet<String> = ["jathew", "edit"].iter().map(|s| s.to_string()).collect();
        assert_eq!(edit_names(&[g]), "Edit Jathew");
        assert_eq!(mix_kind("Extended Mix"), "ext");
        assert_eq!(mix_kind("Original Mix"), "orig");
        assert_eq!(mix_kind("Radio Edit"), "radio");
        assert_eq!(mix_kind("Continuous Mix"), "plain");
        assert_eq!(mix_kind(""), "plain");
        assert!(sc_asks_edit("Song (Radio Edit)"));
        assert!(!sc_asks_edit("Song (Extended Mix)"));
    }

    // --- 2027-01-02 m4a run: gate characterizations for the two rows that
    // landed on SC although the engine pool held the exact recording. ---

    /// Row 010: SC "Samuel Moriero - WATCH OUT (Extended Mix)  FREE DL"
    /// (204.05 s) vs the engine's single row (Samuel Moriero / Extended Mix /
    /// 204 s, TIER_2_EXACT_STRUCTURED). Same act, same edit, 0.05 s apart —
    /// the gate must call this Exact. A regression here is an m4a row again.
    #[test]
    fn watch_out_same_act_same_edit_is_exact() {
        let e = ScEntry {
            title: "Samuel Moriero - WATCH OUT (Extended Mix)  FREE DL".into(),
            artist: "Samuel Moriero".into(),
            author: "Samuel Moriero".into(),
            duration: Some(204.05),
            ..Default::default()
        };
        let r = gate(
            &e,
            &[row(
                "ti_1",
                "WATCH OUT",
                "Extended Mix",
                "Samuel Moriero",
                Some(204.0),
            )],
            Some(204.05),
        );
        assert_eq!(r.tier, MatchTier::Exact, "reason: {}", r.reason);
    }

    /// Row 003: SC "Vlace & KSN | Hurt You" (300.046 s) with the artist field
    /// carrying the UPLOADER ("Kobosil"), vs the engine's exact row (Vlace, KSN
    /// / Original Mix / 300 s — duration 0.046 s apart). Identity and duration
    /// both pass, but the credit names the uploader, which sits in no
    /// candidate's artist/title/mix — the artist gate used to empty the pool
    /// before tier_of ever saw the row (NONE, "artist credit absent from
    /// every candidate": the 2027-01-02 misroute). The title vouch flips it:
    /// "Vlace & KSN" in the entry title names every token of the row's artist
    /// field, so the row keeps a "token" credit and the gate says EXACT. Row
    /// 2 (AN21, Aname, Lya Adams) carries no vouch and stays out either way.
    #[test]
    fn hurt_you_uploader_credit_title_vouch_is_exact() {
        let e = ScEntry {
            title: "Vlace & KSN | Hurt You".into(),
            artist: "Kobosil".into(),
            author: "Kobosil".into(),
            duration: Some(300.046),
            ..Default::default()
        };
        let r = gate(
            &e,
            &[
                row("ti_1", "Hurt You", "Original Mix", "Vlace, KSN", Some(300.0)),
                row(
                    "ti_2",
                    "Hurt You",
                    "Extended Mix",
                    "AN21, Aname, Lya Adams",
                    Some(330.0),
                ),
            ],
            Some(300.046),
        );
        assert_eq!(r.tier, MatchTier::Exact, "reason: {}", r.reason);
        assert_eq!(
            r.chosen.as_ref().map(|c| c.id.as_deref()),
            Some(Some("ti_1")),
            "reason: {}",
            r.reason
        );
        assert_eq!(r.gates.credit, "token");
    }

    /// The vouch needs EVERY artist token: one vouched act plus a stranger
    /// ("Vlace, KSN, Somebody Else") is not vouched by "Vlace & KSN | Hurt
    /// You", or any single-token overlap would smuggle unrelated rows past
    /// the credit gate.
    #[test]
    fn title_vouch_needs_every_artist_token() {
        let e = ScEntry {
            title: "Vlace & KSN | Hurt You".into(),
            artist: "Kobosil".into(),
            author: "Kobosil".into(),
            duration: Some(300.046),
            ..Default::default()
        };
        let r = gate(
            &e,
            &[row(
                "ti_1",
                "Hurt You",
                "Original Mix",
                "Vlace, KSN, Somebody Else",
                Some(300.0),
            )],
            Some(300.046),
        );
        assert_eq!(r.tier, MatchTier::None, "reason: {}", r.reason);
        assert_eq!(r.gates.pool, 0);
    }
}