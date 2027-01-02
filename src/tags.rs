//! File naming + audio tagging — Rust port of the naming/tagging layer of the
//! Python app (`Beatport Downloader\beatport_engine.py`, "bpe"). The py source
//! is the parity authority; bpe line references throughout.
//!
//! Regions ported:
//! - bpe 729–756 — `_BAD_FN_CHARS`, `safe_name`, `artist_names`, `track_title`,
//!   `build_filename`
//! - bpe 759–824 — `_norm_title`, `_mix_rank`, `find_extended_version`
//!   (the py version calls the Beatport client for a track lookup; here the
//!   caller supplies the already-fetched rows and re-fetches on its own when
//!   this returns `Some`)
//! - bpe 914–952 — `_tagging` (meta dict → tag values)
//! - bpe 955–1093 — `tag_file` (flac / m4a-mp4-aac / mp3 writers; mutagen → lofty)
//! - bpe 1241–1257 — `_has_attached_picture`
//!
//! lofty notes (0.22.4):
//! - flac: `FlacFile` — Vorbis comments (all string values) + `metadata_block_picture`
//!   (picture data moved into `FlacFile.pictures` at parse time, chained back on
//!   save, so `remove_pictures` + `insert_picture` reproduces py's replace).
//! - mp4: `Mp4File` — `ilst` atoms written via `Atom::new`/`replace_atom`; the
//!   comment field is one `©cmt` joined with ` · ` (U+00B7).
//! - mp3: `MpegFile` — ID3v2 text frames forced to v2.3 via
//!   `WriteOptions::use_id3v23(true)`; APIC cover.
//!
//! # Deviations from py (all documented in the report)
//! - `Tags.key` folds py's separate `key` + `camelot` strings into one
//!   `"A min 8A"` string. flac `KEY` and mp3 `TKEY` stay byte-exact; the mp4
//!   `©cmt` key part becomes `"A min 8A"` where py writes `"A min (8A)"` (no
//!   parens — the combined string is written verbatim).
//! - mp4 `©day`: py passes the year through `int(...)` (raising on garbage →
//!   `year=None`); here a malformed publish_date is dropped (`None`).
//! - mp4 `trkn`: lofty's `Accessor::set_track` preserves an existing track
//!   total; py zeroes it. (py's whole-`ilst` replace also discards atoms this
//!   port leaves in place — extra atoms survive a re-tag.)
//! - mp3 frames are UTF-8 text frames written as v2.3 UCS-2 (lofty converts).
//! - `tag_file` errors carry the message only; py's failure log also prints the
//!   python exception class name.

use std::collections::HashSet;
use std::path::Path;

use serde_json::Value;

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::AudioFile;
use lofty::flac::FlacFile;
use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::{OggPictureStorage, OpusFile, VorbisComments, VorbisFile};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::Accessor;

// ---------------------------------------------------------------------------
// py safe_name / artist_names / track_title / build_filename (bpe 729–756)
// ---------------------------------------------------------------------------

/// py `safe_name(s, limit=180)`: replace `\/:*?"<>|` + CR/LF/TAB with spaces,
/// collapse whitespace runs to one space, strip leading/trailing spaces and
/// dots, cap at 180 chars, fall back to "untitled" when empty.
pub fn safe_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        // py runs two regex subs — `[\\/:*?"<>|\r\n\t]+` → " " and `\s+` → " " —
        // so bad-char runs AND whitespace runs each collapse to one space;
        // one uniform pass reproduces both.
        let bad = matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || matches!(ch, '\r' | '\n' | '\t');
        if bad || ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
            }
            prev_ws = true;
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    let trimmed = out.trim().trim_matches([' ', '.']);
    let capped: String = trimmed.chars().take(180).collect();
    if capped.is_empty() {
        "untitled".to_string()
    } else {
        capped
    }
}

/// py `artist_names(meta)`: every truthy `artists[].name`, or
/// `["Unknown Artist"]` when the list is missing/empty/names all blank.
pub fn artist_names(meta: &Value) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(arr) = meta.get("artists").and_then(Value::as_array) {
        for a in arr {
            let name = a.get("name").and_then(Value::as_str).unwrap_or("");
            if !name.is_empty() {
                names.push(name.to_string());
            }
        }
    }
    if names.is_empty() {
        names.push("Unknown Artist".to_string());
    }
    names
}

/// py `track_title(meta)`: `name`, plus `" (mix_name)"` when the mix name is
/// absent from the title (case-insensitive containment).
pub fn track_title(meta: &Value) -> String {
    let name = meta
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("untitled")
        .trim();
    let mix = meta
        .get("mix_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if mix.is_empty() || name.to_lowercase().contains(&mix.to_lowercase()) {
        name.to_string()
    } else {
        format!("{name} ({mix})")
    }
}

/// py `build_filename(meta, ext)`: `"{safe(artists joined ', ')} - {safe(title)}.{ext}"`.
pub fn build_filename(meta: &Value, ext: &str) -> String {
    let artists = artist_names(meta).join(", ");
    format!(
        "{} - {}.{}",
        safe_name(&artists),
        safe_name(&track_title(meta)),
        ext
    )
}

// ---------------------------------------------------------------------------
// py _mix_rank / find_extended_version (bpe 759–824)
// ---------------------------------------------------------------------------

/// py `_norm_title(s)`: collapse whitespace, strip, lowercase.
fn norm_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = true; // leading whitespace collapses to nothing via strip
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
            }
            prev_ws = true;
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_lowercase()
}

/// py `_mix_rank(meta)`: 0 = "extended mix" (exact), 1 = contains
/// "extended", 2 = everything else (on the trimmed lowercased mix name).
pub fn mix_rank(name: &str) -> u8 {
    let mx = name.trim().to_lowercase();
    if mx == "extended mix" {
        0
    } else if mx.contains("extended") {
        1
    } else {
        2
    }
}

/// py `find_extended_version(client, meta)` (bpe 774–824), with the client
/// search replaced by the `rows` the caller already has.
///
/// Among `rows` + `meta` itself, the candidates are those matching meta on:
/// normalized track name, slug, and artist-id set (and not the same id). The
/// best candidate wins on the py key `(mix_rank(name), -length_ms, -id)`;
/// ties keep the first occurrence (py `min` stability). Returns the best
/// row **only when it strictly beats meta on mix rank** — otherwise `None`,
/// i.e. "keep the original". (py returns meta itself in that case.)
///
/// When this returns `Some(best)`, the caller re-fetches the full track via
/// the client (py: `client.track(best["id"])`) and tags with that.
pub fn find_extended_version(rows: &[Value], meta: &Value) -> Option<Value> {
    let base = norm_title(
        meta.get("name")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let slug = meta
        .get("slug")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    if base.is_empty() || slug.is_empty() {
        return None; // py: no base/slug → nothing to match (caller keeps meta)
    }
    let meta_id = meta.get("id");
    let meta_aids: HashSet<Value> = meta
        .get("artists")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("id"))
                .filter(|v| !v.is_null())
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let mut cands: Vec<&Value> = Vec::new();
    for r in rows {
        if !r.is_object() {
            continue; // py: `isinstance(r, dict)`
        }
        if meta_id.is_some() && meta_id == r.get("id") {
            continue; // py: r.id == meta.id
        }
        if norm_title(r.get("name").and_then(Value::as_str).unwrap_or("")) != base {
            continue;
        }
        if r.get("slug").and_then(Value::as_str).unwrap_or("").to_lowercase() != slug {
            continue;
        }
        let aids: HashSet<Value> = r
            .get("artists")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| a.get("id"))
                    .filter(|v| !v.is_null())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if aids == meta_aids {
            cands.push(r);
        }
    }

    // pool = cands + meta (meta always in the pool; py appends it unconditionally)
    let mut best: Option<(&Value, u8, i64, i64)> = None;
    for r in cands.iter().map(|r| *r).chain(std::iter::once(meta)) {
        let rank = mix_rank(
            r.get("mix_name")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        let length = r.get("length_ms").and_then(Value::as_i64).unwrap_or(0);
        let id = r.get("id").and_then(Value::as_i64).unwrap_or(0);
        let better = match best {
            None => true,
            Some((_, br, bl, bi)) => {
                (rank, std::cmp::Reverse(length), std::cmp::Reverse(id))
                    < (br, std::cmp::Reverse(bl), std::cmp::Reverse(bi))
            }
        };
        if better {
            best = Some((r, rank, length, id));
        }
    }

    let (best_row, best_rank, _, _) = best?;
    let meta_rank = mix_rank(
        meta.get("mix_name")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    if best_rank < meta_rank {
        Some(best_row.clone())
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// py _tagging (bpe 914–952)
// ---------------------------------------------------------------------------

/// py tag values derived from a Beatport track meta dict.
#[derive(Debug, Clone, PartialEq)]
pub struct Tags {
    pub title: String,
    /// `", ".join` of the artist names (py `artist_names`)
    pub artist: String,
    /// `", ".join` of remixer names; empty when absent
    pub remixer: String,
    pub album: String,
    pub label: String,
    pub genre: String,
    /// py key + camelot folded into one string: `"{key} {camelot}"` when both
    /// present (camelot from `key.camelot` or the `"{camelot_number}{camelot_letter}"`
    /// fallback); `""` when no key name. The mp4 comment part loses py's parens
    /// (deviation); flac KEY / mp3 TKEY are byte-exact.
    pub key: String,
    pub bpm: Option<u32>,
    pub number: Option<u32>,
    /// `publish_date` first 4 chars, parsed (py slices the raw string)
    pub year: Option<u32>,
    pub isrc: String,
    pub catalog: String,
}

/// Truthy like py (`None`/`False`/`0`/`""` are falsy; JSON has no False/0-bool).
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None => false,
        Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map_or(false, |f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        _ => true,
    }
}



/// py `bpm = int(round(float(bpm)))` with TypeError/ValueError → None.
fn py_bpm(v: Option<&Value>) -> Option<u32> {
    if !truthy(v) {
        return None;
    }
    let f = match v {
        Some(Value::Number(n)) => n.as_f64()?,
        Some(Value::String(s)) => s.parse::<f64>().ok()?,
        _ => return None, // py: float(obj) → TypeError → None
    };
    let rounded = f.round_ties_even(); // py round() is banker's rounding
    if rounded < 0.0 {
        return None; // py keeps negatives; u32 does not (deviation)
    }
    Some(rounded as u32)
}

/// py `number = int(number)` with ValueError → None. py `int("3.7")` raises,
/// `int(3.7)` truncates; `int(" 3 ")` strips whitespace.
fn py_number(v: Option<&Value>) -> Option<u32> {
    if !truthy(v) {
        return None;
    }
    let n = match v {
        Some(Value::Number(n)) => {
            let f = n.as_f64()?;
            if f < 0.0 {
                return None;
            }
            f as i64
        }
        Some(Value::String(s)) => s.trim().parse::<i64>().ok()?,
        _ => return None,
    };
    u32::try_from(n).ok()
}

/// py `year = (publish_date or "")[:4] or None` — the raw string slice; here
/// parsed to u32 (malformed → None; the mp4 `©day` deviation is noted above).
fn py_year(v: Option<&Value>) -> Option<u32> {
    let s = match v {
        Some(Value::String(s)) => s.chars().take(4).collect::<String>(),
        Some(Value::Number(n)) => n.to_string().chars().take(4).collect::<String>(),
        _ => return None,
    };
    if s.len() < 4 || !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

/// py `_tagging(client, meta) -> dict`.
pub fn tagging(meta: &Value) -> Tags {
    let artists = artist_names(meta).join(", ");

    let mut remixers = Vec::new();
    if let Some(arr) = meta.get("remixers").and_then(Value::as_array) {
        for r in arr {
            let name = r.get("name").and_then(Value::as_str).unwrap_or("");
            if !name.is_empty() {
                remixers.push(name.to_string());
            }
        }
    }
    let remixer = remixers.join(", ");

    let release = meta.get("release").and_then(Value::as_object);
    let album = release
        .and_then(|r| r.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let label = release
        .and_then(|r| r.get("label"))
        .and_then(Value::as_object)
        .and_then(|l| l.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let key_obj = meta.get("key").and_then(Value::as_object);
    let genre = key_obj
        .and_then(|k| k.get("genre"))
        .and_then(Value::as_object)
        .and_then(|g| g.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    // py: camelot = _kd.camelot or ""; fallback "{camelot_number}{camelot_letter}"
    // when the number is not None and the letter is truthy.
    let mut camelot = key_obj
        .and_then(|k| k.get("camelot"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if camelot.is_empty() {
        let num = key_obj.and_then(|k| k.get("camelot_number"));
        let letter = key_obj.and_then(|k| k.get("camelot_letter"));
        if !num.map_or(true, Value::is_null) && truthy(letter) {
            if let (Some(n), Some(l)) = (num.and_then(Value::as_i64), letter.and_then(Value::as_str))
            {
                camelot = format!("{n}{l}");
            }
        }
    }
    let key_name = key_obj
        .and_then(|k| k.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // py skips key+camelot entirely when the key name is empty (every writer
    // gates on `if t["key"]`), so the folded string is "" in that case.
    let key = if key_name.is_empty() {
        String::new()
    } else if camelot.is_empty() {
        key_name
    } else {
        format!("{key_name} {camelot}")
    };

    let bpm = py_bpm(meta.get("bpm"));
    let number = py_number(meta.get("number"));
    let year = py_year(meta.get("publish_date"));
    let isrc = meta
        .get("isrc")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let catalog = meta
        .get("catalog_number")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    Tags {
        title: track_title(meta),
        artist: artists,
        remixer,
        album,
        label,
        genre,
        key,
        bpm,
        number,
        year,
        isrc,
        catalog,
    }
}

// ---------------------------------------------------------------------------
// py tag_file (bpe 955–1093)
// ---------------------------------------------------------------------------

/// Extension from the full path string, py `path.rsplit(".", 1)[-1].lower()`
/// semantics: no dot (or only a leading dot) → the whole path lowercased.
fn ext_of(path: &Path) -> String {
    let full = path.to_string_lossy().to_lowercase();
    match full.rsplit_once('.') {
        Some((_, ext)) => ext.to_string(),
        None => full,
    }
}

fn set_vorbis(tag: &mut VorbisComments, key: &str, value: &str) {
    tag.insert(key.to_string(), value.to_string());
}

/// py flac branch (bpe 966–1002): Vorbis comments + metadata_block_picture.
fn tag_flac(path: &Path, t: &Tags, art: Option<&[u8]>) -> Result<(), String> {
    let mut file = read_audio::<FlacFile>(path)?;
    let mut fallback = VorbisComments::new();
    let tag = file.vorbis_comments_mut().unwrap_or(&mut fallback);
    if !t.title.is_empty() {
        set_vorbis(tag, "TITLE", &t.title);
    }
    if !t.artist.is_empty() {
        set_vorbis(tag, "ARTIST", &t.artist);
        set_vorbis(tag, "ALBUMARTIST", &t.artist);
    }
    if !t.album.is_empty() {
        set_vorbis(tag, "ALBUM", &t.album);
    }
    if let Some(year) = t.year {
        set_vorbis(tag, "DATE", &year.to_string());
    }
    if !t.genre.is_empty() {
        set_vorbis(tag, "GENRE", &t.genre);
    }
    if let Some(number) = t.number {
        set_vorbis(tag, "TRACKNUMBER", &number.to_string());
    }
    if !t.label.is_empty() {
        set_vorbis(tag, "LABEL", &t.label);
    }
    if let Some(bpm) = t.bpm {
        set_vorbis(tag, "BPM", &bpm.to_string());
    }
    if !t.key.is_empty() {
        set_vorbis(tag, "KEY", &t.key);
    }
    if !t.catalog.is_empty() {
        set_vorbis(tag, "CATALOGNUMBER", &t.catalog);
    }
    if !t.isrc.is_empty() {
        set_vorbis(tag, "ISRC", &t.isrc);
    }
    if let Some(art) = art {
        // py replaces the whole picture list; lofty chains parsed pictures back
        // on save, so drop them first.
        file.remove_pictures();
        let pic = Picture::new_unchecked(
            PictureType::CoverFront,
            Some(MimeType::Jpeg),
            None,
            art.to_vec(),
        );
        // None → lofty infers real JPEG dimensions (mutagen wrote none;
        // an improvement, not a parity break).
        file.insert_picture(pic, None)
            .map_err(|e| format!("picture: {e}"))?;
    }
    file.save_to_path(path, WriteOptions::new())
        .map_err(|e| format!("save: {e}"))
}

fn set_mp4_text(ilst: &mut Ilst, ident: &[u8; 4], value: &str) {
    ilst.replace_atom(Atom::new(
        AtomIdent::Fourcc(*ident),
        AtomData::UTF8(value.to_string()),
    ));
}

/// py m4a/mp4/aac branch (bpe 1003–1042): ilst atoms + covr.
fn tag_mp4(path: &Path, t: &Tags, art: Option<&[u8]>) -> Result<(), String> {
    let mut file = read_audio::<Mp4File>(path)?;
    let mut fallback = Ilst::new();
    let ilst = file.ilst_mut().unwrap_or(&mut fallback);
    if !t.title.is_empty() {
        set_mp4_text(ilst, b"\xa9nam", &t.title);
    }
    if !t.artist.is_empty() {
        set_mp4_text(ilst, b"\xa9ART", &t.artist);
        set_mp4_text(ilst, b"aART", &t.artist);
    }
    if !t.album.is_empty() {
        set_mp4_text(ilst, b"\xa9alb", &t.album);
    }
    if let Some(year) = t.year {
        set_mp4_text(ilst, b"\xa9day", &year.to_string());
    }
    if !t.genre.is_empty() {
        set_mp4_text(ilst, b"genr", &t.genre);
    }
    if let Some(number) = t.number {
        // iTunes trkn: [track, total] as two 16-bit BE values. set_track
        // preserves an existing total (py zeroes it — deviation).
        ilst.set_track(number);
    }
    // One ©cmt: parts joined with " · " (U+00B7), py order.
    let mut parts: Vec<String> = Vec::new();
    if !t.remixer.is_empty() {
        parts.push(format!("Remixer: {}", t.remixer));
    }
    if !t.label.is_empty() {
        parts.push(t.label.clone());
    }
    if !t.catalog.is_empty() {
        parts.push(t.catalog.clone());
    }
    if !t.isrc.is_empty() {
        parts.push(format!("ISRC {}", t.isrc));
    }
    if !t.key.is_empty() {
        parts.push(t.key.clone()); // py: "{key} ({camelot})" — no parens here (deviation)
    }
    if let Some(bpm) = t.bpm {
        parts.push(format!("{bpm} BPM"));
    }
    if !parts.is_empty() {
        set_mp4_text(ilst, b"\xa9cmt", &parts.join(" \u{b7} "));
    }
    if let Some(art) = art {
        ilst.remove_pictures();
        let pic = Picture::new_unchecked(
            PictureType::CoverFront,
            Some(MimeType::Jpeg),
            None,
            art.to_vec(),
        );
        // Inherent 1-arg method (shadows the trait): forces pic_type=Other and
        // appends to the existing covr atom — py's MP4Cover carries no type.
        ilst.insert_picture(pic);
    }
    file.save_to_path(path, WriteOptions::new())
        .map_err(|e| format!("save: {e}"))
}

fn set_id3_text(tag: &mut Id3v2Tag, id: &'static str, value: &str) {
    if let Ok(fid) = FrameId::new(id) {
        let _ = tag.remove(&fid); // replace-by-id (lofty insert only replaces equal frames)
        tag.insert(Frame::Text(
            TextInformationFrame::new(fid, lofty::TextEncoding::UTF8, value.to_string()),
        ));
    }
}

/// py mp3 branch (bpe 1043–1080): ID3v2.3 text frames + APIC.
fn tag_mp3(path: &Path, t: &Tags, art: Option<&[u8]>) -> Result<(), String> {
    let mut file = read_audio::<MpegFile>(path)?;
    let mut fallback = Id3v2Tag::new();
    let tag = file.id3v2_mut().unwrap_or(&mut fallback);
    if !t.title.is_empty() {
        set_id3_text(tag, "TIT2", &t.title);
    }
    if !t.artist.is_empty() {
        set_id3_text(tag, "TPE1", &t.artist);
        set_id3_text(tag, "TPE2", &t.artist);
    }
    if !t.album.is_empty() {
        set_id3_text(tag, "TALB", &t.album);
    }
    if let Some(year) = t.year {
        set_id3_text(tag, "TYER", &year.to_string());
    }
    if !t.genre.is_empty() {
        set_id3_text(tag, "TCON", &t.genre);
    }
    if let Some(number) = t.number {
        set_id3_text(tag, "TRCK", &number.to_string());
    }
    if let Some(bpm) = t.bpm {
        set_id3_text(tag, "TBPM", &bpm.to_string());
    }
    if !t.isrc.is_empty() {
        set_id3_text(tag, "TSRC", &t.isrc);
    }
    if !t.label.is_empty() {
        set_id3_text(tag, "TPUB", &t.label);
    }
    if !t.key.is_empty() {
        set_id3_text(tag, "TKEY", &t.key);
    }
    if let Some(art) = art {
        tag.remove_picture_type(PictureType::CoverFront);
        let pic = Picture::new_unchecked(
            PictureType::CoverFront,
            Some(MimeType::Jpeg),
            Some("cover(front)".to_string()),
            art.to_vec(),
        );
        // Option<Frame> = the frame it removed (Icon types only); CoverFront
        // frames are always pushed, hence the remove_picture_type above.
        tag.insert_picture(pic);
    }
    let mut write_options = WriteOptions::new();
    write_options.use_id3v23(true);
    file.save_to_path(path, write_options)
        .map_err(|e| format!("save: {e}"))
}

fn read_audio<T: AudioFile>(path: &Path) -> Result<T, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("open: {e}"))?;
    T::read_from(&mut f, ParseOptions::new()).map_err(|e| format!("read: {e}"))
}

/// py `tag_file(path, t, art_bytes)` (bpe 955–1093): write the tag values —
/// plus optional JPEG cover art — into the file at `path`, dispatching on the
/// (lowercased) extension: `flac` → Vorbis comments + metadata_block_picture,
/// `m4a`/`mp4`/`aac` → MP4 ilst, `mp3` → ID3v2.3.
///
/// Does not log. The caller logs, mirroring py:
/// - success: `tagged {basename}` and, when `art` was written,
///   `tagged {basename} + artwork`
/// - failure (`Err`): `tagging failed: {err}` (py also prints the exception
///   class name)
/// - no tagger for the extension: `tagging: no tagger for .{ext} — skipped`
pub fn tag_file(path: &Path, t: &Tags, art: Option<&[u8]>) -> Result<(), String> {
    match ext_of(path).as_str() {
        "flac" => tag_flac(path, t, art),
        "m4a" | "mp4" | "aac" => tag_mp4(path, t, art),
        "mp3" => tag_mp3(path, t, art),
        ext => Err(format!("no tagger for .{ext} — skipped")),
    }
}

// ---------------------------------------------------------------------------
// py _has_attached_picture (bpe 1241–1257)
// ---------------------------------------------------------------------------

/// py `_has_attached_picture(path)`: flac/ogg/opus → any attached picture;
/// m4a/mp4 → a covr atom; anything else (or a read failure) → false.
pub fn has_attached_picture(path: &Path) -> bool {
    let ext = {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        match name.rfind('.') {
            Some(i) if i > 0 => name[i + 1..].to_string(),
            _ => String::new(), // py splitext: no extension
        }
    };
    let parsed = match ext.as_str() {
        "flac" => std::fs::File::open(path).ok().map(|mut f| {
            FlacFile::read_from(&mut f, ParseOptions::new()).map(|fl| !fl.pictures().is_empty())
        }),
        "ogg" => std::fs::File::open(path).ok().map(|mut f| {
            VorbisFile::read_from(&mut f, ParseOptions::new())
                .map(|og| !og.vorbis_comments().pictures().is_empty())
        }),
        "opus" => std::fs::File::open(path).ok().map(|mut f| {
            OpusFile::read_from(&mut f, ParseOptions::new())
                .map(|og| !og.vorbis_comments().pictures().is_empty())
        }),
        "m4a" | "mp4" => std::fs::File::open(path).ok().map(|mut f| {
            Mp4File::read_from(&mut f, ParseOptions::new()).map(|mp4| {
                mp4.ilst().map_or(false, |ilst| {
                    ilst.pictures().map_or(false, |mut it| it.next().is_some())
                })
            })
        }),
        _ => None, // py: else → False
    };
    parsed.map_or(false, |r| r.unwrap_or(false))
}

// ---------------------------------------------------------------------------
// Tests (pure functions — no audio files needed)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta_fixture() -> Value {
        json!({
            "id": 111,
            "name": "Deeper Love (Original Mix)",
            "mix_name": "Original Mix",
            "slug": "deeper-love",
            "artists": [{"id": 10, "name": "Artist One"}, {"id": 20, "name": "Artist Two"}],
            "remixers": [{"id": 30, "name": "Remixer X"}],
            "release": {
                "name": "Deeper Love EP",
                "label": {"name": "Deep Label"}
            },
            "key": {
                "name": "A min",
                "genre": {"name": "House"},
                "camelot": "8A",
                "camelot_number": 8,
                "camelot_letter": "A"
            },
            "bpm": 124.0,
            "number": 3,
            "publish_date": "2026-05-01",
            "isrc": "UK1234567890",
            "catalog_number": "DL-001"
        })
    }

    // -- safe_name (py 729–741) ------------------------------------------

    #[test]
    fn safe_name_replaces_bad_chars() {
        assert_eq!(safe_name(r#"a/b:c*d?e"f<g>h|i"#), "a b c d e f g h i");
        assert_eq!(safe_name("a\r\nb\tc"), "a b c"); // run collapses (py `+`)
        assert_eq!(safe_name("a//b"), "a b");
        assert_eq!(safe_name("a / / b"), "a b");
    }

    #[test]
    fn safe_name_collapses_whitespace_and_strips() {
        assert_eq!(safe_name("  a   b  "), "a b");
        assert_eq!(safe_name("...a.b..."), "a.b");
        assert_eq!(safe_name(" . . "), "untitled"); // all dots/spaces → empty
        assert_eq!(safe_name("a  b"), "a b");
    }

    #[test]
    fn safe_name_caps_at_180() {
        let long = "x".repeat(300);
        let out = safe_name(&long);
        assert_eq!(out.len(), 180);
    }

    #[test]
    fn safe_name_empty_falls_back() {
        assert_eq!(safe_name(""), "untitled");
        assert_eq!(safe_name("   "), "untitled");
    }

    // -- artist_names (py 743–750) ----------------------------------------

    #[test]
    fn artist_names_joins_truthy() {
        let m = json!({"artists": [{"name": "A"}, {"name": ""}, {"name": "B"}, {}]});
        assert_eq!(artist_names(&m), vec!["A", "B"]);
    }

    #[test]
    fn artist_names_fallback() {
        assert_eq!(artist_names(&json!({})), vec!["Unknown Artist"]);
        assert_eq!(
            artist_names(&json!({"artists": [{"name": ""}, {}]})),
            vec!["Unknown Artist"]
        );
    }

    // -- track_title (py 751–756) -----------------------------------------

    #[test]
    fn track_title_mix_suffix() {
        let m = json!({"name": "Song", "mix_name": "Club Mix"});
        assert_eq!(track_title(&m), "Song (Club Mix)");
        // case-insensitive containment → no suffix
        let m2 = json!({"name": "Song (club mix)", "mix_name": "Club Mix"});
        assert_eq!(track_title(&m2), "Song (club mix)");
        // no mix name → plain
        let m3 = json!({"name": "Song"});
        assert_eq!(track_title(&m3), "Song");
        // missing name → "untitled" (py appends the mix suffix to it too)
        let m4 = json!({"mix_name": "Club Mix"});
        assert_eq!(track_title(&m4), "untitled (Club Mix)");
    }

    // -- build_filename (py 756) -------------------------------------------

    #[test]
    fn build_filename_format() {
        let m = meta_fixture();
        let f = build_filename(&m, "flac");
        assert_eq!(f, "Artist One, Artist Two - Deeper Love (Original Mix).flac");
    }

    #[test]
    fn build_filename_sanitizes() {
        let m = json!({"name": "A/B:C", "artists": [{"name": "D/E"}]});
        assert_eq!(build_filename(&m, "mp3"), "D E - A B C.mp3");
    }

    // -- mix_rank + find_extended_version (py 759–824) ---------------------

    #[test]
    fn mix_rank_values() {
        assert_eq!(mix_rank("Extended Mix"), 0);
        assert_eq!(mix_rank("  extended mix  "), 0);
        assert_eq!(mix_rank("Extended"), 1);
        assert_eq!(mix_rank("Original Mix"), 2);
        assert_eq!(mix_rank(""), 2);
    }

    fn ext_meta() -> Value {
        json!({
            "id": 1,
            "name": "Song",
            "mix_name": "Original Mix",
            "slug": "song",
            "length_ms": 200000,
            "artists": [{"id": 7}],
        })
    }

    #[test]
    fn find_extended_picks_extended_over_original() {
        let meta = ext_meta();
        let rows = json!([
            {"id": 2, "name": "Song", "mix_name": "Original Mix", "slug": "song",
             "length_ms": 210000, "artists": [{"id": 7}]},
            {"id": 3, "name": "Song", "mix_name": "Extended Mix", "slug": "song",
             "length_ms": 300000, "artists": [{"id": 7}]}
        ]);
        let best = find_extended_version(rows.as_array().unwrap(), &meta).expect("extended found");
        assert_eq!(best["id"], 3);
    }

    #[test]
    fn find_extended_none_when_meta_is_best() {
        let meta = json!({
            "id": 3, "name": "Song", "mix_name": "Extended Mix", "slug": "song",
            "length_ms": 300000, "artists": [{"id": 7}],
        });
        let rows = json!([
            {"id": 2, "name": "Song", "mix_name": "Original Mix", "slug": "song",
             "length_ms": 200000, "artists": [{"id": 7}]}
        ]);
        assert!(find_extended_version(rows.as_array().unwrap(), &meta).is_none());
    }

    #[test]
    fn find_extended_tie_breaks_length_then_id() {
        let meta = ext_meta();
        // two extended candidates: longer length wins; equal length → higher id
        let rows = json!([
            {"id": 5, "name": "Song", "mix_name": "Extended Mix", "slug": "song",
             "length_ms": 400000, "artists": [{"id": 7}]},
            {"id": 9, "name": "Song", "mix_name": "Extended Mix", "slug": "song",
             "length_ms": 400000, "artists": [{"id": 7}]},
            {"id": 4, "name": "Song", "mix_name": "Extended Mix", "slug": "song",
             "length_ms": 390000, "artists": [{"id": 7}]}
        ]);
        let best = find_extended_version(rows.as_array().unwrap(), &meta).expect("found");
        assert_eq!(best["id"], 9);
    }

    #[test]
    fn find_extended_filters_slug_and_artists() {
        let meta = ext_meta();
        let rows = json!([
            // same title, different slug
            {"id": 2, "name": "Song", "mix_name": "Extended Mix", "slug": "other",
             "length_ms": 999000, "artists": [{"id": 7}]},
            // same slug, different artist id
            {"id": 3, "name": "Song", "mix_name": "Extended Mix", "slug": "song",
             "length_ms": 999000, "artists": [{"id": 8}]},
            // same id as meta → skipped
            {"id": 1, "name": "Song", "mix_name": "Extended Mix", "slug": "song",
             "length_ms": 999000, "artists": [{"id": 7}]}
        ]);
        assert!(find_extended_version(rows.as_array().unwrap(), &meta).is_none());
    }

    #[test]
    fn find_extended_ignores_non_objects_and_empty_name() {
        let meta = ext_meta();
        let rows = json!(["junk", 42, null,
            {"id": 2, "name": "", "mix_name": "Extended Mix", "slug": "song",
             "length_ms": 999000, "artists": [{"id": 7}]}]);
        assert!(find_extended_version(rows.as_array().unwrap(), &meta).is_none());
    }

    // -- tagging (py 914–952) ----------------------------------------------

    #[test]
    fn tagging_full_fixture() {
        let t = tagging(&meta_fixture());
        assert_eq!(t.title, "Deeper Love (Original Mix)");
        assert_eq!(t.artist, "Artist One, Artist Two");
        assert_eq!(t.remixer, "Remixer X");
        assert_eq!(t.album, "Deeper Love EP");
        assert_eq!(t.label, "Deep Label");
        assert_eq!(t.genre, "House");
        assert_eq!(t.key, "A min 8A");
        assert_eq!(t.bpm, Some(124));
        assert_eq!(t.number, Some(3));
        assert_eq!(t.year, Some(2026));
        assert_eq!(t.isrc, "UK1234567890");
        assert_eq!(t.catalog, "DL-001");
    }

    #[test]
    fn tagging_camelot_fallback() {
        let m = json!({
            "name": "Song",
            "artists": [{"name": "A"}],
            "key": {"name": "A min", "camelot_number": 8, "camelot_letter": "A"}
        });
        assert_eq!(tagging(&m).key, "A min 8A");
    }

    #[test]
    fn tagging_empty_meta() {
        let t = tagging(&json!({}));
        assert_eq!(t.title, "untitled");
        assert_eq!(t.artist, "Unknown Artist");
        assert_eq!(t.remixer, "");
        assert_eq!(t.album, "");
        assert_eq!(t.label, "");
        assert_eq!(t.genre, "");
        assert_eq!(t.key, "");
        assert_eq!(t.bpm, None);
        assert_eq!(t.number, None);
        assert_eq!(t.year, None);
        assert_eq!(t.isrc, "");
        assert_eq!(t.catalog, "");
    }

    #[test]
    fn tagging_bpm_rounds_bankers() {
        // py round() is banker's rounding
        let m = json!({"bpm": 124.5});
        assert_eq!(tagging(&m).bpm, Some(124));
        let m2 = json!({"bpm": 125.5});
        assert_eq!(tagging(&m2).bpm, Some(126));
        let m3 = json!({"bpm": "128.9"});
        assert_eq!(tagging(&m3).bpm, Some(129));
        let m4 = json!({"bpm": "abc"});
        assert_eq!(tagging(&m4).bpm, None);
        let m5 = json!({"bpm": 0});
        assert_eq!(tagging(&m5).bpm, None); // falsy
    }

    #[test]
    fn tagging_number_and_year() {
        // py int("3.7") raises → None; int(3.7) truncates
        let m = json!({"number": "3.7"});
        assert_eq!(tagging(&m).number, None);
        let m2 = json!({"number": 3.7});
        assert_eq!(tagging(&m2).number, Some(3));
        // year: publish_date[:4]
        let m3 = json!({"publish_date": "1999-12-31"});
        assert_eq!(tagging(&m3).year, Some(1999));
        let m4 = json!({"publish_date": "99"});
        assert_eq!(tagging(&m4).year, None); // too short → py writes "99", port drops
        let m5 = json!({"publish_date": "abcd"});
        assert_eq!(tagging(&m5).year, None);
    }

    #[test]
    fn tagging_key_only_without_camelot() {
        let m = json!({"key": {"name": "Am", "camelot": ""}});
        assert_eq!(tagging(&m).key, "Am");
        // no key name → camelot skipped entirely (py gates on t["key"])
        let m2 = json!({"key": {"camelot": "8A"}});
        assert_eq!(tagging(&m2).key, "");
    }
}