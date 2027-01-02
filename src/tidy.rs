//! Post-download tag hygiene, artist-credit correction and renaming.
//!
//! Port of the pyw tidy region (`Beatport Downloader\beatport-downloader.pyw`,
//! read-only reference):
//!
//! - 2137–2190 — `snapshot_files` / `fresh_files` / `redownloaded_files`
//! - 2193–2266 — `DROP_PREFIXES`/`DROP_KEYS` + `tidy_tags`
//! - 2269–2313 — label words/names, catalog regex, `ARTIST_FIX_PLAN`
//! - 2316–2437 — `_is_label_name`, `_filename_artists`, `_read_artist`,
//!   `_read_title`, `_norm_title_side`, `_sibling_artist_orders`
//! - 2473–2583 — `fix_artist_tags` (artist-credit self-correction)
//! - 2586–2611 — `IMG_EXTS` + `remove_stray_images`
//! - 3944–3957 — `_file_title`
//! - 4016–4060 — `_scan_uncensor_file`
//! - 4063–4120 — `apply_uncensor_plan`
//! - 4123–4228 — `clean_freedl_names` + `retag_rename`
//! - 3377 — `AUDIO_EXTS`
//! - 1394–1507 — the `Downloader.run` tidy tail (`tidy_run` /
//!   `tidy_interrupted` drivers)
//!
//! Scope contract (py 1404–1443): the caller scopes every pass to the files
//! the run itself created — `tidy_tags`/`fix_artist_tags` on the fresh+redl
//! scope, `clean_freedl_names` on the fresh (minus per-song no-clean
//! opt-outs), `remove_stray_images` on fresh with pre-rename stems.
//!
//! ## Container layer
//!
//! py dispatches on the mutagen type name (MP3/MP4/other-vorbis); this port
//! dispatches on the lofty file type behind the [`Boxed`] enum. Deviations:
//!
//! - `.wav`/`.webm`/`.mkv` are in `AUDIO_EXTS` but have no lofty tag path
//!   here — they are skipped (py's mutagen returns `None` for most of these
//!   anyway; the PRO-lane WAV is the only realistic loss — phase-4 candidate:
//!   lofty `WavFile` ID3).
//! - `casefold()` → `to_lowercase()` — the documented workspace convention
//!   (differs from Python only on ß and a handful of other chars).
//! - Multi-value text parity: mutagen splits one ID3 text frame on NUL
//!   terminators (`TextFrame` MultiSpec sep `'\0'`, every encoding) and
//!   keeps repeated MP4 atoms / Vorbis fields as lists; the pyw readers
//!   join them with `", "` (`_read_artist` everywhere, `_read_title`
//!   MP4/Vorbis) while MP3 `_read_title` and the easy-mode reads take
//!   `.text[0]` only. lofty hands back the raw string / first atom / first
//!   field, so `read_artist`/`read_title` re-expand via `join_text_values`
//!   / `ilst_join` and `read_title_opt` keeps the first value.
//! - `Id3v2Tag`/`Ilst` expose no public frame iterator — enumeration is an
//!   all-true `retain` that collects keys (same traversal, borrow-safe).
//! - `Atom::data()` is an iterator (atoms may carry several payloads); the
//!   first UTF8 payload wins (py atoms are single-valued in practice).
//! - Sibling order comes from `read_dir` (py `listdir` order).
//! - Self-exclusion compares lexical abspaths (py `os.path.abspath`, no
//!   normcase here).
//! - `fs::rename` replaces an existing target on Windows where py's
//!   `os.rename` raises; the pre-rename `exists()` check keeps the two in
//!   agreement outside races.
//! - `clean_freedl_names` contract fix: pyw 4184–4185 renames but never
//!   appends the new path to `live`, so a renamed track drops out of the
//!   uncensor scan — while the docstring (4128–4131) and the caller comment
//!   (1433–1435) both promise the swap. This port appends the target.
//! - pyw 1449–1479 wraps the whole uncensor block in try/except ("Uncensor
//!   pass failed: {exc}"); the port counts per-entry failures instead
//!   (scan failure → None, apply failure → `errors`), so nothing escapes.

#![allow(dead_code)] // ask/retag parity fields kept for the GUI chooser
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use std::time::SystemTime;

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::AudioFile;
use lofty::flac::FlacFile;
use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::{OpusFile, VorbisComments, VorbisFile};
use lofty::tag::{ItemKey, Tag, TagType};
use regex::Regex;

use crate::clean::{clean_freedl_title, uncensor_title};
use crate::config::Config;

/// py 3377.
const AUDIO_EXTS: [&str; 9] = ["mp3", "m4a", "mp4", "flac", "ogg", "opus", "wav", "webm", "mkv"];

fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn is_audio_ext(path: &Path) -> bool {
    AUDIO_EXTS.contains(&ext_of(path).as_str())
}

// ---------------------------------------------------------------------------
// tidy_tags — drop library-irrelevant tags (py 2193–2266)
// ---------------------------------------------------------------------------

/// py 2193. Lowercased key prefixes (mutagen spelling): TXXX descriptions
/// carry the source provenance, COMM the ID3 comment frame.
const DROP_PREFIXES: [&str; 4] = ["txxx:comment", "txxx:purl", "txxx:album", "comm"];

/// py 2194–2219. Exact (case-insensitive) keys: playlist creator, source
/// URLs, playlist-title album, the 2.2.76 Beatport-baked provenance set,
/// the 2.2.78 redundant date/key fields and the 2.2.79 tracknumber.
const DROP_KEYS: [&str; 21] = [
    "comment",
    "purl",
    "albumartist",
    "tpe2",
    "aart",
    "©cmt",
    "album",
    "talb",
    "©alb",
    "fileowner",
    "track_url",
    "label_url",
    "organization",
    "encoder",
    "encoded_by",
    "filetype",
    "recording_date",
    "release_time",
    "year",
    "initial_key",
    "tracknumber",
];

fn drop_key(k: &str) -> bool {
    let kl = k.to_lowercase();
    DROP_KEYS.contains(&kl.as_str()) || DROP_PREFIXES.iter().any(|p| kl.starts_with(p))
}

/// py `tidy_tags(paths)` (2220–2266): remove library-irrelevant tags from
/// the files the caller scoped to this run's output. A save can silently
/// no-op while the downloader's post-processor still holds the file, so a
/// failed open/save retries once after 0.7 s; the frames are then confirmed
/// really gone on reopen before the file counts as cleaned (a verify failure
/// breaks without retrying — py 2257–2260). Returns files touched.
pub fn tidy_tags(paths: &[PathBuf]) -> usize {
    let mut n = 0;
    for path in paths {
        if !is_audio_ext(path) {
            continue;
        }
        for attempt in 0..2 {
            match tidy_once(path) {
                Ok(true) => {
                    n += 1;
                    break;
                }
                Ok(false) => break,
                Err(_) => {
                    if attempt == 0 {
                        std::thread::sleep(Duration::from_millis(700));
                    }
                    // attempt 1: the loop ends (py breaks).
                }
            }
        }
    }
    n
}

/// One open→strip→save→verify cycle. `Ok(true)` = frames confirmed gone,
/// `Ok(false)` = nothing to do / verify failed, `Err` = retryable I/O or
/// parse failure.
fn tidy_once(path: &Path) -> Result<bool, String> {
    let Some(mut b) = open_box(path)? else {
        return Ok(false); // extension without a lofty tag path
    };
    if !b.has_tags() {
        return Ok(false);
    }
    let hits: Vec<String> = b.keys().into_iter().filter(|k| drop_key(k)).collect();
    if hits.is_empty() {
        return Ok(false);
    }
    b.drop_keys();
    save_box(&mut b, path)?;
    // py 2257–2258: chk None (gone/unparseable) or no hit remains → cleaned.
    let remaining: Vec<String> = open_box(path)?.map(|mut c| c.keys()).unwrap_or_default();
    Ok(!hits.iter().any(|h| remaining.contains(h)))
}

// ---------------------------------------------------------------------------
// Boxed — the lofty container layer (deviation map in the module header)
// ---------------------------------------------------------------------------

enum Boxed {
    Mp3(MpegFile),
    Mp4(Mp4File),
    Flac(FlacFile),
    Ogg(VorbisFile),
    Opus(OpusFile),
}

fn rd_boxed<T>(r: Result<T, lofty::error::LoftyError>) -> Result<T, String> {
    r.map_err(|e| format!("read: {e}"))
}

fn open_box(path: &Path) -> Result<Option<Boxed>, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("open: {e}"))?;
    Ok(Some(match ext_of(path).as_str() {
        "mp3" => Boxed::Mp3(rd_boxed(MpegFile::read_from(&mut f, ParseOptions::new()))?),
        "m4a" | "mp4" => Boxed::Mp4(rd_boxed(Mp4File::read_from(&mut f, ParseOptions::new()))?),
        "flac" => Boxed::Flac(rd_boxed(FlacFile::read_from(&mut f, ParseOptions::new()))?),
        "ogg" => Boxed::Ogg(rd_boxed(VorbisFile::read_from(&mut f, ParseOptions::new()))?),
        "opus" => Boxed::Opus(rd_boxed(OpusFile::read_from(&mut f, ParseOptions::new()))?),
        // wav/webm/mkv — no lofty tag path (see module header).
        _ => return Ok(None),
    }))
}

fn save_box(b: &mut Boxed, path: &Path) -> Result<(), String> {
    // preferred_padding(0) → None, matching mutagen: the comment block is
    // rewritten in place and no PADDING block is ever inserted. lofty
    // 0.22.4's padding-insertion path (flac/write.rs:127) indexes by block
    // length instead of the block's start offset and panics on files that
    // carry no PADDING block.
    let wo = WriteOptions::new().preferred_padding(0);
    let r = match b {
        Boxed::Mp3(f) => f.save_to_path(path, wo),
        Boxed::Mp4(f) => f.save_to_path(path, wo),
        Boxed::Flac(f) => f.save_to_path(path, wo),
        Boxed::Ogg(f) => f.save_to_path(path, wo),
        Boxed::Opus(f) => f.save_to_path(path, wo),
    };
    r.map_err(|e| format!("save: {e}"))
}

impl Boxed {
    /// py `f.tags is None` — the container carries no tag struct at all.
    fn has_tags(&self) -> bool {
        match self {
            Boxed::Mp3(f) => f.id3v2().is_some(),
            Boxed::Mp4(f) => f.ilst().is_some(),
            Boxed::Flac(f) => f.vorbis_comments().is_some(),
            // VorbisFile/OpusFile always carry a (possibly empty) comment
            // header; py's mutagen agrees on every real file.
            Boxed::Ogg(_) | Boxed::Opus(_) => true,
        }
    }

    /// Raw tag keys in mutagen spelling: ID3 frame ids (`TXXX:<desc>` for
    /// user-text frames, `COMM` for comment frames), MP4 fourcc strings
    /// (freeform atoms as `----:{mean}:{name}`), vorbis comment keys.
    /// Takes `&mut` because ID3/MP4 enumeration is an all-true retain
    /// (no public frame iterator).
    fn keys(&mut self) -> Vec<String> {
        match self {
            Boxed::Mp3(f) => f.id3v2_mut().map(id3_keys).unwrap_or_default(),
            Boxed::Mp4(f) => f.ilst_mut().map(ilst_keys).unwrap_or_default(),
            Boxed::Flac(f) => f.vorbis_comments().map(vorbis_keys).unwrap_or_default(),
            Boxed::Ogg(f) => vorbis_keys(f.vorbis_comments()),
            Boxed::Opus(f) => vorbis_keys(f.vorbis_comments()),
        }
    }

    /// py 2254–2255 `del f[k]` for every hit — one retain pass per
    /// container (vorbis has no retain; remove-per-key, case-insensitive).
    fn drop_keys(&mut self) {
        match self {
            Boxed::Mp3(f) => {
                if let Some(tag) = f.id3v2_mut() {
                    tag.retain(|fr| !drop_key(&frame_key(fr)));
                }
            }
            Boxed::Mp4(f) => {
                if let Some(ilst) = f.ilst_mut() {
                    ilst.retain(|a| !drop_key(&ilst_key(a)));
                }
            }
            Boxed::Flac(f) => {
                if let Some(c) = f.vorbis_comments_mut() {
                    vorbis_drop(c);
                }
            }
            Boxed::Ogg(f) => vorbis_drop(f.vorbis_comments_mut()),
            Boxed::Opus(f) => vorbis_drop(f.vorbis_comments_mut()),
        }
    }

    /// py `_read_artist` (2360–2380): the joined artist credit, or None.
    /// py's kind tag ("id3"/"mp4"/"vorbis") is never read by any caller, so
    /// the port drops it (deviation, no behaviour change).
    ///
    /// Join parity: mutagen hands pyw a list for every container — the
    /// NUL-split `.text` of one TPE1 frame, repeated ©art atoms, all
    /// matching Vorbis fields — and pyw joins with `", "`. lofty returns
    /// the raw single string / first atom / first field, so each is
    /// re-expanded here.
    fn read_artist(&self) -> Option<String> {
        match self {
            Boxed::Mp3(f) => {
                let tag = f.id3v2()?;
                let fid = FrameId::new("TPE1").ok()?;
                match tag.get(&fid)? {
                    Frame::Text(t) => join_text_values(t.value.split('\0')),
                    _ => None,
                }
            }
            Boxed::Mp4(f) => ilst_join(f.ilst()?, "\u{a9}ART"),
            Boxed::Flac(f) => join_text_values(f.vorbis_comments()?.get_all("artist")),
            Boxed::Ogg(f) => join_text_values(f.vorbis_comments().get_all("artist")),
            Boxed::Opus(f) => join_text_values(f.vorbis_comments().get_all("artist")),
        }
    }

    /// py `_read_title` (2383–2402): TIT2 / ©nam / Vorbis title, empty when
    /// absent. Container quirk kept: MP3 takes `.text[0]` (first value
    /// only), MP4/Vorbis join all values with `", "`.
    fn read_title(&self) -> String {
        match self {
            Boxed::Mp3(f) => {
                let Some(tag) = f.id3v2() else {
                    return String::new();
                };
                let Ok(fid) = FrameId::new("TIT2") else {
                    return String::new();
                };
                match tag.get(&fid) {
                    Some(Frame::Text(t)) => t
                        .value
                        .split('\0')
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                    _ => String::new(),
                }
            }
            Boxed::Mp4(f) => f
                .ilst()
                .and_then(|i| ilst_join(i, "\u{a9}nam"))
                .unwrap_or_default(),
            Boxed::Flac(f) => f
                .vorbis_comments()
                .and_then(|c| join_text_values(c.get_all("title")))
                .unwrap_or_default(),
            Boxed::Ogg(f) => join_text_values(f.vorbis_comments().get_all("title"))
                .unwrap_or_default(),
            Boxed::Opus(f) => join_text_values(f.vorbis_comments().get_all("title"))
                .unwrap_or_default(),
        }
    }

    /// pyw easy-mode `(e.get("title") or [None])[0]` — the FIRST title
    /// value in every container, None when absent. Used by `_file_title`
    /// (3944–3955), `clean_freedl_names` (4146) and `_scan_uncensor_file`
    /// (4035).
    fn read_title_opt(&self) -> Option<String> {
        match self {
            Boxed::Mp3(f) => {
                let tag = f.id3v2()?;
                let fid = FrameId::new("TIT2").ok()?;
                match tag.get(&fid)? {
                    Frame::Text(t) => t.value.split('\0').next().map(str::to_string),
                    _ => None,
                }
            }
            Boxed::Mp4(f) => {
                let ilst = f.ilst()?;
                first_utf8(ilst.get(&AtomIdent::Fourcc(*b"\xa9nam"))?)
            }
            Boxed::Flac(f) => f.vorbis_comments()?.get("title").map(str::to_string),
            Boxed::Ogg(f) => f.vorbis_comments().get("title").map(str::to_string),
            Boxed::Opus(f) => f.vorbis_comments().get("title").map(str::to_string),
        }
    }

    /// py 2557–2569: write the corrected credit. MP3 keeps the existing
    /// TPE1 frame's encoding (mutagen `enc`, lofty `TextEncoding` — same
    /// numbering; UTF-8 = 3 = py's default when the frame is absent).
    fn write_artist(&mut self, joined: &str) {
        match self {
            Boxed::Mp3(f) => {
                if let Some(tag) = f.id3v2_mut() {
                    set_id3_text_enc(tag, "TPE1", joined);
                }
            }
            Boxed::Mp4(f) => {
                if let Some(ilst) = f.ilst_mut() {
                    ilst.replace_atom(Atom::new(
                        AtomIdent::Fourcc(*b"\xa9ART"),
                        AtomData::UTF8(joined.to_string()),
                    ));
                }
            }
            Boxed::Flac(f) => {
                if let Some(c) = f.vorbis_comments_mut() {
                    c.insert("artist".to_string(), joined.to_string());
                }
            }
            Boxed::Ogg(f) => f.vorbis_comments_mut().insert("artist".to_string(), joined.to_string()),
            Boxed::Opus(f) => f.vorbis_comments_mut().insert("artist".to_string(), joined.to_string()),
        }
    }

    /// py 4157–4164 / 4199–4206: set the title. MP3 always writes
    /// `encoding=3` (UTF-8) in both rename passes.
    fn write_title(&mut self, title: &str) {
        match self {
            Boxed::Mp3(f) => {
                if let Some(tag) = f.id3v2_mut() {
                    set_id3_text(tag, "TIT2", title);
                }
            }
            Boxed::Mp4(f) => {
                if let Some(ilst) = f.ilst_mut() {
                    ilst.replace_atom(Atom::new(
                        AtomIdent::Fourcc(*b"\xa9nam"),
                        AtomData::UTF8(title.to_string()),
                    ));
                }
            }
            Boxed::Flac(f) => {
                if let Some(c) = f.vorbis_comments_mut() {
                    c.insert("title".to_string(), title.to_string());
                }
            }
            Boxed::Ogg(f) => f.vorbis_comments_mut().insert("title".to_string(), title.to_string()),
            Boxed::Opus(f) => f.vorbis_comments_mut().insert("title".to_string(), title.to_string()),
        }
    }

    /// The SC upload date (YYYYMMDD): ID3 v2.4 TDRC, the iTunes mp4 `YR`
    /// freeform (lofty's Ilst has no Year key) and the Vorbis `date`
    /// comment.
    fn write_date(&mut self, date: &str) {
        match self {
            Boxed::Mp3(f) => {
                if let Some(tag) = f.id3v2_mut() {
                    set_id3_text(tag, "TDRC", date);
                }
            }
            Boxed::Mp4(f) => {
                if let Some(ilst) = f.ilst_mut() {
                    ilst.replace_atom(Atom::new(
                        AtomIdent::Freeform {
                            mean: "com.apple.iTunes".into(),
                            name: "YR".into(),
                        },
                        AtomData::UTF8(date.to_string()),
                    ));
                }
            }
            Boxed::Flac(f) => {
                if let Some(c) = f.vorbis_comments_mut() {
                    c.insert("date".to_string(), date.to_string());
                }
            }
            Boxed::Ogg(f) => f.vorbis_comments_mut().insert("date".to_string(), date.to_string()),
            Boxed::Opus(f) => f.vorbis_comments_mut().insert("date".to_string(), date.to_string()),
        }
    }

    /// The SC cover art: ID3 v2.4 APIC (front cover, replacing whatever
    /// the video carried), the mp4 `covr` atom and the Vorbis
    /// `metadata_block_picture` comment.
    fn write_cover(&mut self, data: &[u8]) {
        use lofty::picture::{MimeType, Picture, PictureType};
        let picture = || {
            Picture::new_unchecked(
                PictureType::CoverFront,
                Some(MimeType::Jpeg),
                None,
                data.to_vec(),
            )
        };
        match self {
            Boxed::Mp3(f) => {
                if let Some(tag) = f.id3v2_mut() {
                    tag.remove_picture_type(PictureType::CoverFront);
                    tag.insert_picture(picture());
                }
            }
            Boxed::Mp4(f) => {
                if let Some(ilst) = f.ilst_mut() {
                    ilst.remove_pictures();
                    ilst.insert_picture(picture());
                }
            }
            Boxed::Flac(f) => {
                if let Some(c) = f.vorbis_comments_mut() {
                    vorbis_insert_picture(c, picture());
                }
            }
            Boxed::Ogg(f) => vorbis_insert_picture(f.vorbis_comments_mut(), picture()),
            Boxed::Opus(f) => vorbis_insert_picture(f.vorbis_comments_mut(), picture()),
        }
    }
}

fn id3_keys(tag: &mut Id3v2Tag) -> Vec<String> {
    let mut keys = Vec::new();
    tag.retain(|f| {
        keys.push(frame_key(f));
        true
    });
    keys
}

/// Mutagen key spelling: user-text frames carry their description in the
/// key (`TXXX:comment`); everything else is the frame id.
fn frame_key(f: &Frame) -> String {
    match f {
        Frame::UserText(t) => format!("TXXX:{}", t.description),
        other => other.id_str().to_string(),
    }
}

fn ilst_keys(ilst: &mut Ilst) -> Vec<String> {
    let mut keys = Vec::new();
    ilst.retain(|a| {
        keys.push(ilst_key(a));
        true
    });
    keys
}

fn ilst_key(a: &Atom) -> String {
    match a.ident() {
        // Latin-1 per byte, not UTF-8: pyw/mutagen decode the fourcc bytes
        // one-per-char, so 0xA9 is U+00A9 ("\u{a9}nam", "\u{a9}cmt"). A
        // from_utf8_lossy decode would turn 0xA9 into U+FFFD and the
        // "\u{a9}cmt"/"\u{a9}alb" drop-key comparisons would never hit.
        AtomIdent::Fourcc(b) => b.iter().map(|&c| char::from(c)).collect(),
        AtomIdent::Freeform { mean, name } => format!("----:{mean}:{name}"),
    }
}

fn vorbis_keys(tag: &VorbisComments) -> Vec<String> {
    tag.items().map(|(k, _)| k.to_string()).collect()
}

fn vorbis_drop(tag: &mut VorbisComments) {
    let hits: Vec<String> = tag
        .items()
        .map(|(k, _)| k.to_string())
        .filter(|k| drop_key(k))
        .collect();
    for k in &hits {
        let _ = tag.remove(k); // returns the removed keys iterator
    }
}

fn first_utf8(atom: &Atom) -> Option<String> {
    atom.data().find_map(|d| match d {
        AtomData::UTF8(s) => Some(s.clone()),
        _ => None,
    })
}

/// pyw `", ".join(...)` over the multi-value text lofty keeps raw: mutagen
/// splits one ID3 text frame on NUL terminators (TextFrame MultiSpec
/// sep `'\0'`, every encoding) and repeated MP4 atoms / Vorbis fields are
/// lists. Empty iterator → None (nothing stored); a lone empty value joins
/// to "" exactly like py's `", ".join([""])`.
fn join_text_values<'a, I: Iterator<Item = &'a str>>(values: I) -> Option<String> {
    let vals: Vec<&str> = values.collect();
    if vals.is_empty() {
        None
    } else {
        Some(vals.join(", "))
    }
}

/// All values of one ©ilst key, in atom order, joined the pyw way.
/// lofty's `Ilst::get` returns only the first atom and the atom list is
/// pub(crate); `Tag::from(Ilst)` splits one TagItem per atom (mp4/ilst
/// `split_tag`, key = fourcc bytes as chars), so this sees every ©art/©nam.
fn ilst_join(ilst: &Ilst, key: &str) -> Option<String> {
    let tag = Tag::from(ilst.clone());
    let item_key = ItemKey::from_key(TagType::Mp4Ilst, key);
    join_text_values(tag.get_strings(&item_key))
}

/// Replace-by-id text frame (py `f["TIT2"] = i3.TIT2(encoding=3, ...)`).
fn set_id3_text(tag: &mut Id3v2Tag, id: &'static str, value: &str) {
    if let Ok(fid) = FrameId::new(id) {
        let _ = tag.remove(&fid); // replace-by-id (insert only replaces equal frames)
        tag.insert(Frame::Text(TextInformationFrame::new(
            fid,
            lofty::TextEncoding::UTF8,
            value.to_string(),
        )));
    }
}

/// Same, preserving the existing frame's encoding (py 2558–2565).
fn set_id3_text_enc(tag: &mut Id3v2Tag, id: &'static str, value: &str) {
    if let Ok(fid) = FrameId::new(id) {
        let enc = match tag.get(&fid) {
            Some(Frame::Text(t)) => t.encoding,
            _ => lofty::TextEncoding::UTF8,
        };
        let _ = tag.remove(&fid);
        tag.insert(Frame::Text(TextInformationFrame::new(fid, enc, value.to_string())));
    }
}

// ---------------------------------------------------------------------------
// Label / filename-artist helpers (py 2306–2437)
// ---------------------------------------------------------------------------

/// py 2306–2307.
const LABEL_WORDS: [&str; 8] = [
    "records",
    "recordings",
    "digital",
    "industries",
    "music",
    "audio",
    "sound",
    "productions",
];

/// py 2308–2310.
const LABEL_NAMES: [&str; 8] = [
    "gearbox digital",
    "unit-13 industries",
    "dirty workz",
    "acid reign",
    "techno autopsy",
    "altruism records",
    "pulse records",
    "technogasm",
];

/// py 2316–2321.
fn is_label_name(seg: &str) -> bool {
    let s = seg.trim();
    if LABEL_NAMES.contains(&s.to_lowercase().as_str()) {
        return true;
    }
    let padded = format!(" {} ", s.to_lowercase());
    LABEL_WORDS.iter().any(|w| padded.contains(w))
}

/// py 2311 — catalogue prefixes ("PRFDL039") never become "artists".
fn catalog_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z]{2,8}\d{2,5}$").unwrap())
}

fn collapse_ws(s: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let re = R.get_or_init(|| Regex::new(r"\s+").unwrap());
    re.replace_all(s, " ").trim().to_string()
}

/// py 2324–2357: artist list from an "Artist - Title" stem — the artist
/// side split on " - ", spaced "&", " and ", spaced x/X, feat./ft. and
/// commas, catalogue prefixes dropped. Without a " - " the left side could
/// be the title, so the stem falls back to the 2.2.81 title anchor (the
/// stem ends with the title text → the prefix before it is the artist
/// side). `anchor` gates the fallback — `fix_artist_tags` only enables it
/// when the file carries an existing credit to correct.
pub fn filename_artists(stem: &str, title: &str, anchor: bool) -> Option<Vec<String>> {
    let side = match stem.rfind(" - ") {
        Some(i) if i > 0 && !stem[i + 3..].trim().is_empty() => Some(stem[..i].to_string()),
        _ => None,
    };
    let side = if let Some(s) = side {
        s
    } else {
        if !anchor || title.is_empty() {
            return None;
        }
        let t_norm = collapse_ws(title);
        let s_norm = collapse_ws(stem);
        if t_norm.is_empty()
            || s_norm.len() <= t_norm.len()
            || !s_norm.to_lowercase().ends_with(t_norm.to_lowercase().as_str())
        {
            return None;
        }
        // py slices by code-point length; byte slicing floors to a char
        // boundary so a multi-byte tail can never panic.
        let cut = floor_boundary(&s_norm, s_norm.len() - t_norm.len());
        s_norm[..cut].trim_matches(|c| c == ' ' || c == '-').to_string()
    };
    if side.is_empty() {
        return None;
    }
    static SPLIT_RE: OnceLock<Regex> = OnceLock::new();
    let split = SPLIT_RE.get_or_init(|| {
        Regex::new(r"(?i),|\s+&\s+|\s+and\s+|\s+[xX]\s+|,?\s*(?:feat\.?|ft\.?)\s+").unwrap()
    });
    let mut out: Vec<String> = Vec::new();
    for part in side.split(" - ") {
        for tok in split.split(part) {
            let tok = collapse_ws(tok);
            if tok.is_empty() || catalog_re().is_match(&tok) {
                continue;
            }
            if !out.contains(&tok) {
                out.push(tok);
            }
        }
    }
    out.truncate(8);
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// py 2405–2412: match key for the 2.2.82 sibling vote — casefold, drop
/// trailing bracketed suffixes (parenthetical AND bracketed, any order —
/// the PRO lane appends "[Beatport PRO]" after the mix name), collapse ws.
fn norm_title_side(text: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let re = R.get_or_init(|| Regex::new(r"(?:\s*[\(\[][^\)\]]*[\)\]])+\s*$").unwrap());
    let t = re.replace_all(text, "");
    collapse_ws(&t).to_lowercase()
}

/// py 2415–2437: [(title key, artist list, path)] for every dash-carrying
/// stem in `folder` — the sibling vote's second opinion. No extension
/// filter, same as py (any file whose stem is "Artists - Title").
struct Sibling {
    key: String,
    artists: Vec<String>,
    path: PathBuf,
}

fn sibling_artist_orders(folder: &Path) -> Vec<Sibling> {
    let mut out = Vec::new();
    let rd = match std::fs::read_dir(folder) {
        Ok(r) => r,
        Err(_) => return out,
    };
    for ent in rd.flatten() {
        let name = ent.file_name();
        let stem = Path::new(&name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(i) = stem.rfind(" - ") else { continue };
        if i == 0 {
            continue; // py: i <= 0
        }
        let side = &stem[..i];
        let title = stem[i + 3..].trim();
        let artists: Vec<String> = side
            .split(',')
            .map(|a| a.trim())
            .filter(|a| !a.is_empty())
            .map(str::to_string)
            .collect();
        let key = norm_title_side(title);
        if artists.is_empty() || title.is_empty() || key.is_empty() {
            continue;
        }
        out.push(Sibling {
            key,
            artists,
            path: folder.join(&name),
        });
    }
    out
}

/// py `os.path.abspath` (lexical — no normcase in the vote, 2511–2515).
fn abs_lexical(p: &Path) -> PathBuf {
    if p.is_absolute() {
        return p.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(cd) => cd.join(p),
        Err(_) => p.to_path_buf(),
    }
}

/// py `set(a) == set(b)` over casefolded lists.
fn sets_eq(a: &[String], b: &[String]) -> bool {
    let sa: BTreeSet<&String> = a.iter().collect();
    let sb: BTreeSet<&String> = b.iter().collect();
    sa == sb
}

/// py 2541–2543 `{s.casefold()} < {a.casefold()}` — proper subset over
/// casefolded lists (py `casefold()`; `to_lowercase` is the port-wide
/// convention here, matching the sibling vote's fold).
fn proper_subset(sub: &[String], sup: &[String]) -> bool {
    let ss: BTreeSet<String> = sub.iter().map(|s| s.to_lowercase()).collect();
    let sp: BTreeSet<String> = sup.iter().map(|s| s.to_lowercase()).collect();
    ss.is_subset(&sp) && ss != sp
}

// ---------------------------------------------------------------------------
// fix_artist_tags — artist-credit self-correction (py 2473–2583)
// ---------------------------------------------------------------------------

/// One proposal (py `ARTIST_FIX_PLAN` entry, 2312–2313): (basename, old
/// credit, new credit) — the port keeps the full path.
#[derive(Debug)]
pub struct ArtistFix {
    #[allow(dead_code)] // consumed by the download orchestrator (phase 3c)
    pub file: PathBuf,
    pub old: String,
    pub new: String,
}

/// py `fix_artist_tags(paths, dry)` (2473–2583): correct the artist credit
/// from the filename's artist list — the 2.2.80/2.2.82 rules. Same scope
/// contract as `tidy_tags`. Returns (files changed, dry-run proposals):
/// under `dry` every proposal counts and none is written; live, a file
/// counts only when the reopen verify reads the joined credit back (no
/// strip, py 2573).
pub fn fix_artist_tags(paths: &[PathBuf], dry: bool) -> (usize, Vec<ArtistFix>) {
    let mut n = 0;
    let mut plan: Vec<ArtistFix> = Vec::new();
    let mut folder_orders: BTreeMap<PathBuf, Vec<Sibling>> = BTreeMap::new();
    for path in paths {
        if !is_audio_ext(path) {
            continue;
        }
        // py 2581–2582: any per-file failure is swallowed (pass).
        if let Ok(Some((fix, verified))) = fix_one(path, dry, &mut folder_orders) {
            if dry {
                plan.push(fix);
                n += 1;
            } else if verified {
                n += 1;
            }
        }
    }
    (n, plan)
}

fn fix_one(
    path: &Path,
    dry: bool,
    folder_orders: &mut BTreeMap<PathBuf, Vec<Sibling>>,
) -> Result<Option<(ArtistFix, bool)>, String> {
    let Some(mut b) = open_box(path)? else {
        return Ok(None);
    };
    if !b.has_tags() {
        return Ok(None); // py 2491–2492
    }
    let got = b.read_artist();
    // 2.2.81: the title anchor only applies when there is an existing
    // credit to correct.
    let title = b.read_title();
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let fn_artists = filename_artists(&stem, &title, got.is_some());
    let segs: Vec<String> = got
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let fn_rem: Vec<String> = fn_artists
        .as_ref()
        .map(|v| v.iter().filter(|a| !is_label_name(a)).cloned().collect())
        .unwrap_or_default();
    let t1_lab: Vec<String> = segs.iter().filter(|s| is_label_name(s)).cloned().collect();
    let t1_rem: Vec<String> = segs.iter().filter(|s| !is_label_name(s)).cloned().collect();
    let mut new: Option<Vec<String>> = None;
    // 2.2.82: unanimous same-crew siblings with a matching title carry the
    // store order -> adopt it when it differs.
    if !t1_rem.is_empty() {
        let key = norm_title_side(&title);
        if !key.is_empty() {
            let folder = abs_lexical(path.parent().unwrap_or(Path::new(".")));
            let orders = folder_orders
                .entry(folder.clone())
                .or_insert_with(|| sibling_artist_orders(path.parent().unwrap_or(Path::new("."))));
            let mine = abs_lexical(path);
            let mut cand: Vec<(Vec<String>, Vec<String>)> = Vec::new();
            for s in orders {
                let (sk, sv, sp) = (&s.key, &s.artists, &s.path);
                if abs_lexical(sp) == mine {
                    continue;
                }
                if key != sk.as_str()
                    && !key.starts_with(&format!("{sk} "))
                    && !sk.starts_with(&format!("{key} "))
                {
                    continue;
                }
                let o_rem: Vec<String> = sv.iter().filter(|a| !is_label_name(a)).cloned().collect();
                if !o_rem.is_empty() {
                    let o_cf: Vec<String> = o_rem.iter().map(|a| a.to_lowercase()).collect();
                    cand.push((o_rem, o_cf));
                }
            }
            let uniq: BTreeSet<Vec<String>> = cand.iter().map(|(_, cf)| cf.clone()).collect();
            if uniq.len() == 1 {
                let (o_rem, o_cf) = &cand[0];
                let t_cf: Vec<String> = t1_rem.iter().map(|s| s.to_lowercase()).collect();
                if sets_eq(&t_cf, o_cf) && t_cf != *o_cf {
                    new = Some(o_rem.clone());
                }
            }
        }
    }
    if new.is_none() && fn_artists.is_none() {
        return Ok(None); // py 2533–2534
    }
    if new.is_none() {
        if !fn_rem.is_empty() && (!t1_lab.is_empty() || t1_rem.is_empty()) {
            // A label credited as the artist (or nothing but labels), and
            // the filename names a real crew -> the filename wins.
            new = Some(fn_rem.clone());
        } else if !fn_rem.is_empty() && !t1_rem.is_empty() && proper_subset(&t1_rem, &fn_rem) {
            // The tag carries a strict subset of the filename's artists ->
            // fill in the missing collaborators.
            new = Some(fn_rem.clone());
        }
    }
    let Some(new) = new else {
        return Ok(None); // py 2547–2548
    };
    let joined = new.join(", ");
    if let Some(g) = &got
        && g.trim() == joined {
            return Ok(None); // py 2550–2551 — a second pass is a no-op
        }
    let fix = ArtistFix {
        file: path.to_path_buf(),
        old: got.unwrap_or_default(),
        new: joined.clone(),
    };
    if dry {
        return Ok(Some((fix, true))); // py 2552–2556
    }
    b.write_artist(&joined);
    let mut verified = false;
    for attempt in 0..2 {
        match save_box(&mut b, path).and_then(|_| verify_artist(path, &joined)) {
            Ok(v) => {
                verified = v;
                break;
            }
            Err(_) => {
                if attempt == 0 {
                    std::thread::sleep(Duration::from_millis(700));
                }
            }
        }
    }
    Ok(Some((fix, verified)))
}

/// py 2571–2574: reopen and confirm the credit reads back exactly.
fn verify_artist(path: &Path, joined: &str) -> Result<bool, String> {
    match open_box(path)? {
        Some(chk) => Ok(chk.read_artist().is_some_and(|g| g == joined)),
        None => Ok(false),
    }
}

// ---------------------------------------------------------------------------
// remove_stray_images (py 2586–2611)
// ---------------------------------------------------------------------------

const IMG_EXTS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];

/// py `remove_stray_images(paths, audio_stems)`: delete cover-image files
/// yt-dlp left next to the audio in this run. Only images in `paths` (files
/// this very run created) whose stem matches one of `audio_stems` (the
/// audio files from the same run, casefolded, captured pre-rename) are
/// removed. Returns files removed.
pub fn remove_stray_images(paths: &[PathBuf], audio_stems: &BTreeSet<String>) -> usize {
    let mut removed = 0;
    for path in paths {
        let name_ext = ext_of(path);
        if !IMG_EXTS.contains(&name_ext.as_str()) {
            continue;
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if stem.is_empty() || !audio_stems.contains(&stem) {
            continue;
        }
        if std::fs::remove_file(path).is_ok() {
            removed += 1;
        }
    }
    removed
}

// ---------------------------------------------------------------------------
// The SC identity stamp (Go+ / DRM YouTube fallback)
// ---------------------------------------------------------------------------

/// METADATA_BLOCK_PICTURE as a base64 Vorbis comment - lofty's own encoder
/// (`as_flac_bytes(_, true)`); py/mutagen writes the same block.
fn vorbis_insert_picture(c: &mut VorbisComments, picture: lofty::picture::Picture) {
    use lofty::picture::PictureInformation;
    let bytes = picture.as_flac_bytes(PictureInformation::default(), true);
    c.insert(
        "metadata_block_picture".to_string(),
        String::from_utf8_lossy(&bytes).to_string(),
    );
}

/// The SC-accurate identity written onto the copy the YouTube retry
/// delivered: title, artist, the SC upload date and the SC cover art (date
/// and cover only when non-empty - Neckdivers-class tracks carry no
/// published date on the resolve). A SoundCloud download carries exactly
/// this; the YouTube fallback would otherwise carry the video's own tags.
/// The rename to the SC stem follows with retag_rename's collision rules
/// (identical twin dropped, different bytes kept). Returns the final path.
pub fn stamp_sc(
    path: &Path,
    title: &str,
    artist: &str,
    date: &str,
    cover: Option<&[u8]>,
) -> Result<PathBuf, String> {
    let Some(mut b) = open_box(path)? else {
        // wav/webm/mkv have no lofty tag path (module header): rename only.
        let safe = safe_stem(title);
        let target = path
            .parent()
            .unwrap_or(Path::new(""))
            .join(format!("{safe}{}", ext_with_dot(path)));
        return Ok(if safe.is_empty() || target == path || target.exists() {
            path.to_path_buf()
        } else {
            std::fs::rename(path, &target).map_err(|e| format!("rename: {e}"))?;
            target
        });
    };
    b.write_title(title);
    b.write_artist(artist);
    if !date.is_empty() {
        b.write_date(date);
    }
    if let Some(data) = cover {
        b.write_cover(data);
    }
    save_box(&mut b, path)?;
    let safe = safe_stem(title);
    let target = path
        .parent()
        .unwrap_or(Path::new(""))
        .join(format!("{safe}{}", ext_with_dot(path)));
    if safe.is_empty() || target == path {
        return Ok(path.to_path_buf());
    }
    if target.exists() {
        // Identical file already on disk: drop the duplicate; different
        // bytes: keep both (ours stays tagged under the raw stem).
        if sizes_eq(&target, path) {
            let _ = std::fs::remove_file(path);
        }
        return Ok(target);
    }
    std::fs::rename(path, &target).map_err(|e| format!("rename: {e}"))?;
    Ok(target)
}

// ---------------------------------------------------------------------------
// clean_freedl_names + retag_rename (py 4123–4228)
// ---------------------------------------------------------------------------

/// py 4166/4212: `[<>:"/\\|?*\x00-\x1f]` dropped, whitespace-trimmed,
/// trailing dots stripped. (Not `tags::safe_name` — that one is the bpe
/// variant with a 180-char cap and an "untitled" fallback.)
fn safe_stem(title: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let re = R.get_or_init(|| Regex::new(r#"[<>:"/\\|?*\x00-\x1f]"#).unwrap());
    re.replace_all(title, "").trim().trim_end_matches('.').to_string()
}

/// Extension with its dot, original case (py `os.path.splitext(path)[1]`).
fn ext_with_dot(path: &Path) -> String {
    path.extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default()
}

fn sizes_eq(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => ma.len() == mb.len(),
        _ => false,
    }
}

/// py `retag_rename(path, new_title)` (4191–4228): set one audio file's
/// title tag and rename the file to match. Returns True when the rename
/// happened (tag-only on collision, duplicate dropped when byte-identical).
pub fn retag_rename(path: &Path, new_title: &str) -> bool {
    let Ok(Some(mut b)) = open_box(path) else {
        return false;
    };
    if !b.has_tags() {
        return false;
    }
    b.write_title(new_title);
    if save_box(&mut b, path).is_err() {
        return false;
    }
    let safe = safe_stem(new_title);
    let target = path
        .parent()
        .unwrap_or(Path::new(""))
        .join(format!("{safe}{}", ext_with_dot(path)));
    if target.exists() && target != path {
        // Identical file already on disk: drop the duplicate instead of
        // leaving a junk-named twin; different bytes → keep as-is (tagged).
        if sizes_eq(&target, path) {
            let _ = std::fs::remove_file(path);
        }
        return false;
    }
    if safe.is_empty() {
        return false;
    }
    std::fs::rename(path, &target).is_ok()
}

/// py `clean_freedl_names(paths)` (4123–4188): rename files a download run
/// just created whose title tag carries free-dl markers — retag the cleaned
/// title and rename the file to match (filename skipped on collision). Only
/// the files in `paths` are modified; a pre-existing file is compared
/// against at most, never touched. Returns (renamed_count, live_paths):
/// the input minus the files this pass deleted, with renamed files swapped
/// for their new names, so later passes in the same run keep operating on
/// real files. Deduped, first occurrence wins (py `dict.fromkeys`).
pub fn clean_freedl_names(paths: &[PathBuf]) -> (usize, Vec<PathBuf>) {
    let mut n = 0;
    let mut live: Vec<PathBuf> = Vec::new();
    for path in paths {
        if !is_audio_ext(path) {
            live.push(path.clone());
            continue;
        }
        let Ok(Some(mut b)) = open_box(path) else {
            live.push(path.clone());
            continue;
        };
        if !b.has_tags() {
            live.push(path.clone());
            continue;
        }
        // py 4146 reads the easy tag's first title only (`[0]`), not the
        // joined value — a whitespace-only title still passes (`not cur`).
        let cur = b.read_title_opt().unwrap_or_default();
        if cur.is_empty() {
            live.push(path.clone());
            continue;
        }
        // py single-arg clean_freedl_title = core cleaner when available,
        // legacy otherwise; library.rs:201 maps that to force=true.
        let new = clean_freedl_title(&cur, true);
        if new == cur {
            live.push(path.clone());
            continue;
        }
        b.write_title(&new);
        if save_box(&mut b, path).is_err() {
            live.push(path.clone()); // the file is on disk under its old name
            continue;
        }
        // py 4167: the target ext is the LOWERED extension (retag_rename
        // keeps the original case — ported separately, faithfully).
        let safe = safe_stem(&new);
        let target = path
            .parent()
            .unwrap_or(Path::new(""))
            .join(format!("{safe}.{}", ext_of(path)));
        if target.exists() && target.as_path() != path {
            // Clean title already on disk: this fresh download is a
            // duplicate of the kept file — drop it when byte-identical,
            // otherwise keep it (tag fixed, name kept) untouched. Only the
            // fresh file is ever deleted; the kept one stays.
            if sizes_eq(&target, path) {
                let _ = std::fs::remove_file(path);
                continue; // dropped — no longer a live file
            }
            live.push(path.clone());
            continue;
        }
        if safe.is_empty() {
            live.push(path.clone());
            continue; // tag fixed, name kept
        }
        match std::fs::rename(path, &target) {
            Ok(()) => {
                n += 1;
                // Contract fix (module header): pyw 4184–4185 renames but
                // never appends the target, dropping renamed tracks from
                // every later pass.
                live.push(target);
            }
            Err(_) => live.push(path.clone()), // locked or renamed away
        }
    }
    let mut seen = BTreeSet::new();
    live.retain(|p| seen.insert(p.clone()));
    (n, live)
}

// ---------------------------------------------------------------------------
// Pre-run snapshot + fresh diff (py 2137–2190)
// ---------------------------------------------------------------------------

/// py `os.path.normcase(os.path.abspath(p))` — the snapshot key. `abspath`
/// is lexical (no symlink resolution, same as py); the Windows normcase is
/// the lowercase.
pub fn norm_key(p: &Path) -> String {
    abs_lexical(p).to_string_lossy().to_lowercase()
}

/// py `snapshot_files(folder)` (2137–2149): the normcased absolute paths of
/// the files already sitting in `folder` when a download run starts. A
/// missing folder gives an empty set — the run's files all count as fresh.
pub fn snapshot_files(folder: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(rd) = std::fs::read_dir(folder) else {
        return out;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_file() {
            out.insert(norm_key(&p));
        }
    }
    out
}

/// py `fresh_files(before, folder)` (2152–2171): files in `folder` that were
/// NOT in the pre-run `before` snapshot — i.e. files this very run created
/// (downloads plus leftover thumbnails). Pre-existing files can never end up
/// in this list.
pub fn fresh_files(before: &BTreeSet<String>, folder: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(folder) else {
        return out;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        if !before.contains(&norm_key(&p)) {
            out.push(p);
        }
    }
    out
}

/// py `redownloaded_files(before, folder, run_start)` (2174–2190): snapshot
/// paths whose file on disk is NEWER than `run_start`. A track deleted
/// mid-run and re-downloaded keeps its pre-run snapshot key, so the plain
/// fresh-diff never sees it and its tags stay untidied. py takes the folder
/// but only walks the keys (normcased absolutes `isfile`/`getmtime` accept
/// directly); the port keeps the key walk.
pub fn redownloaded_files(before: &BTreeSet<String>, run_start: SystemTime) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for key in before {
        let p = Path::new(key);
        let Ok(m) = std::fs::metadata(p) else {
            continue; // py isfile/getmtime OSError → pass
        };
        if m.is_file() && m.modified().is_ok_and(|mt| mt > run_start) {
            out.push(p.to_path_buf());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Uncensor pass (py 3944–4120)
// ---------------------------------------------------------------------------

/// py's per-ask dict after the scan stamps `title`/`path` (4053–4055) onto a
/// `clean::Ask` (token/candidates/context). The pyw pushes those entries onto
/// the GUI's `unc_asks` queue; the Rust caller collects them instead.
#[derive(Debug, Clone)]
pub struct UncensorAsk {
    pub token: String,
    pub candidates: Vec<String>,
    pub context: String,
    /// The old title the fragment came from (pyw stamps `a["title"]`).
    pub title: String,
    /// The file the fragment came from (pyw stamps `a["path"]`).
    pub path: PathBuf,
}

/// One ask resolved against its plan entry for the GUI chooser: pyw's
/// popup confirm bases the replacement on `base` (the already-applied
/// title when the entry also carried confident fixes, else the old title)
/// and writes to `target` (the entry's final path - a confident rename
/// may have moved the file). pyw 12315-12321.
#[derive(Debug, Clone)]
pub struct AskItem {
    pub ask: UncensorAsk,
    pub base: String,
    pub target: PathBuf,
}

/// py's entry `action` (4038–4052): a confident rename, a byte-identical
/// duplicate drop, a tag-only fix (clean name taken / restored title unusable
/// as a filename) or an ask-only entry settled in the chooser popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UncensorAction {
    Rename,
    Delete,
    Tagfix,
    Ask,
}

/// One `_scan_uncensor_file` entry (4016–4060) plus the `final_path` stamp
/// `apply_uncensor_plan` adds (None while the entry is deleted, py 4072).
#[derive(Debug, Clone)]
pub struct UncensorPlan {
    pub path: PathBuf,
    pub folder: PathBuf,
    pub old: String,
    pub new: Option<String>,
    pub action: UncensorAction,
    pub asks: Vec<UncensorAsk>,
    pub final_path: Option<PathBuf>,
}

/// py's `c` counts dict (4069).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct UncensorCounts {
    pub renamed: usize,
    pub tagged: usize,
    pub deleted: usize,
    pub errors: usize,
}

/// pyw 3944–3957 `_file_title`: the title tag of an audio file, falling back
/// to its filename stem. Used for the no-clean opt-out matching (the same
/// string the preview review listed).
fn file_title(path: &Path) -> String {
    if let Ok(Some(b)) = open_box(path)
        && let Some(t) = b.read_title_opt()
            && !t.trim().is_empty() {
                return t;
            }
    path.file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// py `_scan_uncensor_file(path, folder)` (4016–4060): dry-run one audio
/// file — the plan entry, or None when its title tag is clean, missing or
/// unreadable. Mirrors collect_freedl_plan's entry shape; nothing is
/// modified. Shared by the folder-wide scan and the worker's end-of-run pass.
pub fn scan_uncensor_file(path: &Path, folder: &Path) -> Option<UncensorPlan> {
    // py 4024–4032: mutagen raw+easy open, tags present, non-empty title.
    let Ok(Some(b)) = open_box(path) else {
        return None;
    };
    if !b.has_tags() {
        return None; // f.tags is None
    }
    let old = b.read_title_opt()?; // e.tags/title missing → None
    if old.is_empty() {
        return None; // `if not old`
    }
    let (new, asks) = uncensor_title(&old);
    let title_changed = new != old;
    if !title_changed && asks.is_empty() {
        return None;
    }
    // py 4037–4052: the action ladder.
    let ext = ext_with_dot(path);
    let action = if title_changed {
        let safe = safe_stem(&new);
        let target = if safe.is_empty() {
            None
        } else {
            Some(
                path.parent()
                    .unwrap_or(Path::new(""))
                    .join(format!("{safe}{ext}")),
            )
        };
        match target {
            Some(t) if t.exists() && t != path => {
                if sizes_eq(&t, path) {
                    UncensorAction::Delete
                } else {
                    UncensorAction::Tagfix
                }
            }
            Some(_) => UncensorAction::Rename,
            None => UncensorAction::Tagfix, // restored title unusable as filename
        }
    } else {
        UncensorAction::Ask
    };
    let asks = asks
        .into_iter()
        .map(|a| UncensorAsk {
            token: a.token,
            candidates: a.candidates,
            context: a.context,
            title: old.clone(),
            path: path.to_path_buf(),
        })
        .collect();
    Some(UncensorPlan {
        path: path.to_path_buf(),
        folder: folder.to_path_buf(),
        old,
        new: title_changed.then_some(new),
        action,
        asks,
        final_path: None,
    })
}

/// py `apply_uncensor_plan(entries)` (4063–4120): execute a censor plan —
/// retag/rename files and drop byte-identical duplicates (same rule as the
/// free-dl cleaner). "ask" entries change nothing here — the ambiguity
/// chooser handles them. Every entry gets a `final_path` stamp (None when
/// deleted), and the asks of entries that kept their file are returned for
/// the caller (pyw pushes those entries onto the GUI's `unc_asks` queue).
pub fn apply_uncensor_plan(plans: &mut [UncensorPlan]) -> (UncensorCounts, Vec<UncensorAsk>) {
    let mut c = UncensorCounts::default();
    for ent in plans.iter_mut() {
        ent.final_path = None;
        let path = ent.path.clone();
        if ent.action == UncensorAction::Delete {
            // py 4074–4077: os.remove; the outer try catches a missing file.
            if std::fs::remove_file(&path).is_ok() {
                c.deleted += 1;
            } else {
                c.errors += 1;
            }
            continue;
        }
        if ent.action == UncensorAction::Ask {
            ent.final_path = Some(path);
            continue;
        }
        // Rename / Tagfix: retag first, then maybe rename (py 4081–4117).
        let Ok(Some(mut b)) = open_box(&path) else {
            c.errors += 1;
            continue;
        };
        if !b.has_tags() {
            c.errors += 1;
            continue;
        }
        if let Some(new) = &ent.new {
            b.write_title(new);
            if save_box(&mut b, &path).is_err() {
                c.errors += 1;
                continue;
            }
        }
        if ent.action == UncensorAction::Rename
            && let Some(new) = &ent.new {
                let safe = safe_stem(new);
                let target = path
                    .parent()
                    .unwrap_or(Path::new(""))
                    .join(format!("{safe}{}", ext_with_dot(&path)));
                if !safe.is_empty() && target != path && !target.exists() {
                    match std::fs::rename(&path, &target) {
                        Ok(()) => {
                            ent.final_path = Some(target);
                            c.renamed += 1;
                            continue;
                        }
                        Err(_) => {
                            c.errors += 1; // py's os.rename raise → except
                            continue;
                        }
                    }
                }
                if target.exists() && target != path {
                    // Appeared between scan and apply — same rule as the
                    // free-dl cleaner: drop byte-identical duplicates.
                    if sizes_eq(&target, &path) {
                        let _ = std::fs::remove_file(&path);
                        c.deleted += 1;
                        continue;
                    }
                }
            }
        ent.final_path = Some(path);
        c.tagged += 1;
    }
    // pyw 1461–1462: entries with asks whose file survived the pass.
    let asks = plans
        .iter()
        .filter(|e| !e.asks.is_empty() && e.final_path.is_some())
        .flat_map(|e| e.asks.iter().cloned())
        .collect();
    (c, asks)
}

// ---------------------------------------------------------------------------
// tidy_run — the run() tidy tail driver (py 1394–1507)
// ---------------------------------------------------------------------------

/// Everything one `tidy_run` did. `renamed` is the free-dl rename count
/// (pyw's "Renamed {m} file(s)" line); the uncensor detail lives in
/// `uncensored` (pyw's "Uncensored titles: ..." line). `artist_fixes` and
/// `excluded` are additions over the pyw counts — the fix list feeds the UI,
/// `excluded` is the no-clean opt-out count.
#[derive(Debug)]
pub struct TidySummary {
    pub tags: usize,
    pub artists: usize,
    pub artist_fixes: Vec<ArtistFix>,
    pub excluded: usize,
    pub renamed: usize,
    pub strays: usize,
    pub uncensored: UncensorCounts,
    pub asks: Vec<AskItem>,
}

/// The pyw `Downloader.run` tidy tail (1394–1479), in order: fresh diff →
/// audio stems → tidy scope (fresh + redownloaded) → `tidy_tags` →
/// `fix_artist_tags` → no-clean opt-outs → `clean_freedl_names` (cfg gate) →
/// `remove_stray_images` (fresh, pre-rename stems) → uncensor scan+apply
/// (cfg gate). The log lines mirror pyw verbatim.
///
/// `excl` is pyw's `no_clean_titles` (the preview-review unticks, matched by
/// `_file_title`); pass an empty set when the run had none.
///
/// Rekordbox: pyw's sync runs after `run` returns on the GUI thread and is
/// held while uncensor asks are pending (`_asks_emitted`, 1474–1477) — the
/// parent wires it around this call; the asks to hold for are `summary.asks`.
pub fn tidy_run(
    before: &BTreeSet<String>,
    run_start: SystemTime,
    folder: &Path,
    cfg: &Config,
    excl: &BTreeSet<String>,
    log: &mut dyn FnMut(&str),
) -> TidySummary {
    // py 1400–1403: fresh scope + pre-rename audio stems.
    let fresh = fresh_files(before, folder);
    let audio_stems: BTreeSet<String> = fresh
        .iter()
        .filter(|p| is_audio_ext(p))
        .filter_map(|p| p.file_stem())
        .map(|s| s.to_string_lossy().to_lowercase())
        .collect();
    // py 1404–1409: tidy scope = fresh PLUS snapshot paths this run replaced
    // mid-flight (a deleted-and-re-downloaded track keeps its pre-run key).
    let fresh_set: BTreeSet<String> = fresh.iter().map(|p| norm_key(p)).collect();
    let mut tidy_scope = fresh.clone();
    for p in redownloaded_files(before, run_start) {
        if !fresh_set.contains(&norm_key(&p)) {
            tidy_scope.push(p);
        }
    }
    // py 1410–1420: tag hygiene + artist credit on the full scope.
    let tags = tidy_tags(&tidy_scope);
    if tags > 0 {
        log(&format!("Cleaned {tags} file(s): removed playlist-creator, source-URL and playlist-title album tags."));
    }
    let (artists, artist_fixes) = fix_artist_tags(&tidy_scope, false);
    if artists > 0 {
        log(&format!("Corrected the artist credit on {artists} file(s) from the filename's artist list."));
    }
    // py 1421–1432: per-song no-clean opt-out (preview-review unticks),
    // matched by title tag.
    let clean_scope: Vec<PathBuf> = if excl.is_empty() {
        fresh.clone()
    } else {
        let kept: Vec<PathBuf> = fresh
            .iter()
            .filter(|p| !excl.contains(&file_title(p)))
            .cloned()
            .collect();
        let n_excl = fresh.len() - kept.len();
        if n_excl > 0 {
            log(&format!("Left {n_excl} song(s) untouched — opted out in the preview review."));
        }
        kept
    };
    // py 1433–1443: free-dl rename (cfg-gated), then stray covers on the
    // fresh scope with the pre-rename stems.
    let excluded = fresh.len() - clean_scope.len();
    let mut clean_live = clean_scope;
    let mut renamed = 0usize;
    if cfg.clean_freedl {
        let (m, live) = clean_freedl_names(&clean_live);
        if m > 0 {
            log(&format!("Renamed {m} file(s): removed free-dl markers from title and filename."));
        }
        renamed = m;
        clean_live = live;
    }
    let strays = remove_stray_images(&fresh, &audio_stems);
    if strays > 0 {
        log(&format!("Removed {strays} stray cover-image file(s) left over from embedding."));
    }
    // py 1444–1479: uncensor pass (cfg-gated, default on).
    let mut uncensored = UncensorCounts::default();
    let mut asks = Vec::new();
    if cfg.clean_censor {
        let mut plan: Vec<UncensorPlan> = clean_live
            .iter()
            .filter_map(|p| scan_uncensor_file(p, folder))
            .collect();
        if !plan.is_empty() {
            let (counts, out_asks) = apply_uncensor_plan(&mut plan);
            uncensored = counts;
            // Resolve each ask against its entry (pyw 12315-12321): the
            // chooser's base title is the already-applied one when the
            // entry also carried confident fixes, and the write target is
            // the entry's final path (a confident rename moved the file).
            asks = out_asks
                .into_iter()
                .map(|a| {
                    let ent = plan.iter().find(|e| e.path == a.path);
                    AskItem {
                        base: ent
                            .map(|e| e.new.clone().unwrap_or_else(|| e.old.clone()))
                            .unwrap_or_else(|| a.title.clone()),
                        target: ent
                            .and_then(|e| e.final_path.clone())
                            .unwrap_or_else(|| a.path.clone()),
                        ask: a,
                    }
                })
                .collect();
            let mut parts: Vec<String> = Vec::new();
            if uncensored.renamed > 0 {
                parts.push(format!("{} renamed", uncensored.renamed));
            }
            if uncensored.tagged > 0 {
                parts.push(format!("{} retagged", uncensored.tagged));
            }
            if uncensored.deleted > 0 {
                parts.push(format!("{} duplicate(s) dropped", uncensored.deleted));
            }
            if !parts.is_empty() {
                log(&format!("Uncensored titles: {}.", parts.join(", ")));
            }
        }
    }
    TidySummary {
        tags,
        artists,
        artist_fixes,
        excluded,
        renamed,
        strays,
        uncensored,
        asks,
    }
}

/// py 1490–1507 (run's `finally`): a cancelled or errored run skips the tidy
/// block above, but the YouTube fallback worker may already have landed files
/// with URL junk in them. Tidy those too, so a fallback download is never
/// left untidied no matter how the run ended. Returns (tags, artists).
pub fn tidy_interrupted(
    before: &BTreeSet<String>,
    folder: &Path,
    log: &mut dyn FnMut(&str),
) -> (usize, usize) {
    let scope = fresh_files(before, folder);
    let n = tidy_tags(&scope);
    if n > 0 {
        log(&format!("Cleaned {n} file(s) after interrupted run: removed playlist-creator, source-URL and playlist-title album tags."));
    }
    let (n_af, _) = fix_artist_tags(&scope, false);
    if n_af > 0 {
        log(&format!("Corrected the artist credit on {n_af} file(s) after interrupted run."));
    }
    (n, n_af)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ilst_key_decodes_fourcc_latin1() {
        // pyw/mutagen decode the fourcc bytes one-per-char (latin-1), so
        // 0xA9 is U+00A9. A lossy UTF-8 decode would yield U+FFFD and the
        // "©cmt"/"©alb" drop keys would never match (caught live 2027-01-01:
        // ©cmt/©alb survived tidy_tags on a seeded m4a).
        let atom = Atom::new(AtomIdent::Fourcc(*b"\xa9cmt"), AtomData::UTF8("x".into()));
        assert_eq!(ilst_key(&atom), "\u{a9}cmt");
        let atom = Atom::new(AtomIdent::Fourcc(*b"\xa9alb"), AtomData::UTF8("x".into()));
        assert!(drop_key(&ilst_key(&atom)));
        let atom = Atom::new(AtomIdent::Fourcc(*b"aart"), AtomData::UTF8("x".into()));
        assert_eq!(ilst_key(&atom), "aart");
        assert!(drop_key(&ilst_key(&atom)));
    }

    #[test]
    fn drop_key_matches() {
        // prefixes
        assert!(drop_key("TXXX:comment"));
        assert!(drop_key("txxx:purl"));
        assert!(drop_key("TXXX:Album"));
        assert!(drop_key("COMM:eng:uploader")); // "comm" prefix
        // exact keys, case-insensitive
        assert!(drop_key("©cmt"));
        assert!(drop_key("©ALB"));
        assert!(drop_key("Year"));
        assert!(drop_key("tracknumber"));
        assert!(drop_key("AlbumArtist"));
        assert!(drop_key("TPE2"));
        assert!(drop_key("AART"));
        // negatives
        assert!(!drop_key("TIT2"));
        assert!(!drop_key("TPE1"));
        assert!(!drop_key("TCON"));
        assert!(!drop_key("TRCK")); // id3 frame key; only "tracknumber" drops
        assert!(!drop_key("TXXX:genre"));
        assert!(!drop_key("TITLE"));
        assert!(!drop_key("TPUB"));
    }

    #[test]
    fn label_name_detection() {
        assert!(is_label_name("Advanced Records"));
        assert!(is_label_name("UNIT-13 INDUSTRIES")); // known name
        assert!(is_label_name("gearbox digital"));
        assert!(is_label_name("Dirty Workz"));
        assert!(is_label_name("xrecordsy")); // padded substring, py parity
        assert!(!is_label_name("Modeselektor"));
        assert!(!is_label_name("VIEZE ASBAK"));
        assert!(!is_label_name("EMU"));
    }

    #[test]
    fn norm_title_side_strips_trailing_brackets() {
        assert_eq!(norm_title_side("Act Of Fools (Original Mix)"), "act of fools");
        assert_eq!(norm_title_side("Track [Beatport PRO]"), "track");
        assert_eq!(norm_title_side("A (B) [C]"), "a");
        assert_eq!(norm_title_side("  Spaced   Out  "), "spaced out");
        assert_eq!(norm_title_side("Plain Title"), "plain title");
        // leading brackets are not trailing — kept
        assert_eq!(norm_title_side("(Intro) Track"), "(intro) track");
    }

    #[test]
    fn filename_artists_parses_sides() {
        assert_eq!(
            filename_artists("Blame - Sound Of Law", "Sound Of Law", false),
            Some(vec!["Blame".to_string()])
        );
        // catalogue prefix dropped, second dash splits further
        assert_eq!(
            filename_artists("PRFDL039 - EMAC - Track", "", false),
            Some(vec!["EMAC".to_string()])
        );
        // & and feat. split
        assert_eq!(
            filename_artists("A & B feat. C - T", "", false),
            Some(vec!["A".to_string(), "B".to_string(), "C".to_string()])
        );
        // 2.2.81 anchor path
        assert_eq!(
            filename_artists("Fraw GOT YOU A BASS", "GOT YOU A BASS", true),
            Some(vec!["Fraw".to_string()])
        );
        // anchor gated off
        assert_eq!(
            filename_artists("Fraw GOT YOU A BASS", "GOT YOU A BASS", false),
            None
        );
        // empty right side falls through to the anchor (none) -> None
        assert_eq!(filename_artists("Artist - ", "", false), None);
        // nothing but catalogue tokens -> None
        assert_eq!(filename_artists("PRFDL039 - Title", "", false), None);
    }

    #[test]
    fn safe_stem_cleans_illegal_chars() {
        assert_eq!(safe_stem(r#"A<B>:|?"\*"#), "AB");
        assert_eq!(safe_stem("Trailing..."), "Trailing");
        assert_eq!(safe_stem("  padded  "), "padded");
        assert_eq!(safe_stem("a\u{7}b"), "ab"); // \x07 within \x00-\x1f
        assert_eq!(safe_stem("..."), "");
    }

    #[test]
    fn collapse_and_floor() {
        assert_eq!(collapse_ws("  a\tb\nc "), "a b c");
        // "a" 1 byte, "ü" 2 bytes: boundaries 0,1,3 — 2 floors to 1
        assert_eq!(floor_boundary("aüb", 2), 1);
        assert_eq!(floor_boundary("abc", 2), 2);
    }

    #[test]
    fn set_helpers() {
        assert!(sets_eq(&["a".to_string(), "b".into()], &["b".to_string(), "a".into()]));
        assert!(!sets_eq(&["a".to_string()], &["a".to_string(), "b".into()]));
        assert!(proper_subset(
            &["a".to_string()],
            &["a".to_string(), "b".into()]
        ));
        assert!(!proper_subset(
            &["a".to_string(), "b".into()],
            &["a".to_string(), "b".into()]
        ));
        assert!(!proper_subset(
            &["a".to_string(), "c".into()],
            &["a".to_string(), "b".into()]
        ));
    }

    #[test]
    fn stray_images_removed_by_stem() {
        let dir = std::env::temp_dir().join(format!("bpdl_tidy_stray_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stems: BTreeSet<String> = ["x".to_string()].into_iter().collect();
        std::fs::write(dir.join("x.jpg"), b"x").unwrap();
        std::fs::write(dir.join("Y.PNG"), b"y").unwrap(); // stem "y" not in set
        std::fs::write(dir.join("x.mp3"), b"m").unwrap(); // not an image
        let paths = vec![
            dir.join("x.jpg"),
            dir.join("Y.PNG"),
            dir.join("x.mp3"),
        ];
        assert_eq!(remove_stray_images(&paths, &stems), 1);
        assert!(!dir.join("x.jpg").exists());
        assert!(dir.join("Y.PNG").exists());
        assert!(dir.join("x.mp3").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sibling_orders_from_dash_stems() {
        let dir = std::env::temp_dir().join(format!("bpdl_tidy_sib_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Art One - Title.mp3"), b"").unwrap();
        std::fs::write(dir.join("Art Two, Art Three - Title (Original Mix).flac"), b"").unwrap();
        std::fs::write(dir.join("nodash.mp3"), b"").unwrap();
        let orders = sibling_artist_orders(&dir);
        assert_eq!(orders.len(), 2);
        for o in &orders {
            assert_eq!(o.key, "title");
        }
        let flat: Vec<Vec<String>> = orders.iter().map(|o| o.artists.clone()).collect();
        assert!(flat.contains(&vec!["Art One".to_string()]));
        assert!(flat.contains(&vec!["Art Two".to_string(), "Art Three".to_string()]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- fixtures: hand-crafted taggable containers ------------------------

    // -- multi-value text join parity (py 2360–2402) -------------------------

    #[test]
    fn multi_value_reads() {
        // FLAC: repeated Vorbis fields — pyw joins every field.
        let dir = tmp_dir("mv");
        let p = dir.join("Track.flac");
        synth_flac(
            &p,
            &[
                ("artist", "Dennis Ferrer"),
                ("artist", "Blame"),
                ("title", "Struggle"),
                ("title", "Original Mix"),
            ],
        );
        let b = open_box(&p).unwrap().unwrap();
        assert_eq!(b.read_artist().as_deref(), Some("Dennis Ferrer, Blame"));
        assert_eq!(b.read_title(), "Struggle, Original Mix");
        assert_eq!(b.read_title_opt().as_deref(), Some("Struggle"));

        // MP3: one TPE1 frame with NUL-separated values (mutagen's
        // MultiSpec splits on '\0', every encoding); `_read_title` MP3
        // takes `.text[0]` only (py 2391).
        let q = dir.join("Track.mp3");
        synth_mp3(
            &q,
            &[
                id3_frame("TPE1", None, "Dennis Ferrer\0Blame"),
                id3_frame("TIT2", None, "Struggle\0Original Mix"),
            ],
        );
        let b = open_box(&q).unwrap().unwrap();
        assert_eq!(b.read_artist().as_deref(), Some("Dennis Ferrer, Blame"));
        assert_eq!(b.read_title(), "Struggle");
        assert_eq!(b.read_title_opt().as_deref(), Some("Struggle"));

        // MP4: repeated ©art/©nam atoms — the Tag route sees all of them.
        let m = dir.join("Track.m4a");
        synth_mp4(
            &m,
            &[
                (b"\xa9ART", "Dennis Ferrer"),
                (b"\xa9ART", "Blame"),
                (b"\xa9nam", "Struggle"),
                (b"\xa9nam", "Original Mix"),
            ],
        );
        let b = open_box(&m).unwrap().unwrap();
        assert_eq!(b.read_artist().as_deref(), Some("Dennis Ferrer, Blame"));
        assert_eq!(b.read_title(), "Struggle, Original Mix");
        assert_eq!(b.read_title_opt().as_deref(), Some("Struggle"));

        // End-to-end: the joined credit already matches the filename
        // artists, so the fix pass has nothing to repair (pre-join-parity
        // lofty saw only the first field and "repaired" it to the same
        // string it already held).
        let v = dir.join("Blame, Dennis Ferrer - Sound Of Law.flac");
        synth_flac(
            &v,
            &[
                ("title", "Sound Of Law"),
                ("artist", "Blame"),
                ("artist", "Dennis Ferrer"),
            ],
        );
        let (n, plan) = fix_artist_tags(std::slice::from_ref(&v), true);
        assert_eq!(n, 0);
        assert!(plan.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bpdl_tidy_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Minimal tag-only FLAC: `fLaC` magic + a 34-byte STREAMINFO block
    /// (lofty only checks ≥18 bytes) + VORBIS_COMMENT + a trailing PADDING
    /// block (the last block — lofty's writer needs one to carry the
    /// last-block flag; see `save_box`). The reader never touches audio
    /// frames, so none are needed.
    fn synth_flac(path: &Path, comments: &[(&str, &str)]) {
        let mut si = Vec::new();
        si.extend_from_slice(&4096u16.to_be_bytes()); // min block size
        si.extend_from_slice(&4096u16.to_be_bytes()); // max block size
        si.extend_from_slice(&[0u8; 6]); // min/max frame size (24+24 bits)
        // sample rate/ch/bits (28 bits) + total samples (36 bits) = 8 bytes
        si.extend_from_slice(&[0xAC, 0x44, 0x2F, 0x00, 0x00, 0x00, 0x00, 0x00]);
        si.extend_from_slice(&[0u8; 16]); // MD5
        assert_eq!(si.len(), 34);
        let mut vc = Vec::new();
        vc.extend_from_slice(&4u32.to_le_bytes()); // vendor length
        vc.extend_from_slice(b"bpdl");
        vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
        for (k, v) in comments {
            let s = format!("{k}={v}");
            vc.extend_from_slice(&(s.len() as u32).to_le_bytes());
            vc.extend_from_slice(s.as_bytes());
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"fLaC");
        out.push(0x00); // STREAMINFO (type 0), not last
        out.extend_from_slice(&[0, 0, 34]); // 3-byte BE block length
        out.extend_from_slice(&si);
        out.push(0x04); // VORBIS_COMMENT (type 4), not last
        let vl = vc.len();
        out.extend_from_slice(&[(vl >> 16) as u8, (vl >> 8) as u8, vl as u8]);
        out.extend_from_slice(&vc);
        // PADDING (type 1) as the last block, like real encoders emit. lofty
        // 0.22.4's writer hands the last-block flag to a PADDING block: its
        // insertion path indexes by block length (== buffer end for the last
        // block) instead of the block start and panics without one — hence
        // save_box's preferred_padding(0) — and a file whose final block
        // carries no last flag fails to re-read ("failed to fill whole
        // buffer").
        out.push(0x81); // PADDING, last
        out.extend_from_slice(&[0, 0, 16]);
        out.extend_from_slice(&[0u8; 16]);
        std::fs::write(path, out).unwrap();
    }

    /// One ID3v2.3 text frame: encoding byte 0x03 (UTF-8), optional
    /// NUL-terminated description for TXXX.
    fn id3_frame(fid: &str, desc: Option<&str>, text: &str) -> Vec<u8> {
        let mut body = vec![0x03u8];
        if let Some(d) = desc {
            body.extend_from_slice(d.as_bytes());
            body.push(0);
        }
        body.extend_from_slice(text.as_bytes());
        let mut out = Vec::new();
        out.extend_from_slice(fid.as_bytes());
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(&[0u8, 0]); // flags
        out.extend_from_slice(&body);
        out
    }

    /// Tag-only MP3: an ID3v2.3 header + frames, then two identical MPEG-1
    /// Layer III frames (44.1 kHz, 128 kbps, 417 bytes each). The frames are
    /// required: lofty's `ParseOptions::new()` has `read_properties` on and
    /// bails with "File contains an invalid frame" when the frame-sync
    /// search finds nothing (`cmp_header` needs the second matching frame).
    fn synth_mp3(path: &Path, frames: &[Vec<u8>]) {
        let mut body = Vec::new();
        for f in frames {
            body.extend_from_slice(f);
        }
        let n = body.len() as u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"ID3");
        out.extend_from_slice(&[3, 0, 0]); // v2.3.0, no flags
        out.extend_from_slice(&[
            ((n >> 21) & 0x7f) as u8,
            ((n >> 14) & 0x7f) as u8,
            ((n >> 7) & 0x7f) as u8,
            (n & 0x7f) as u8,
        ]);
        out.extend_from_slice(&body);
        let frame = [0xFF, 0xFB, 0x90, 0x00];
        for _ in 0..2 {
            out.extend_from_slice(&frame);
            out.extend_from_slice(&[0u8; 413]);
        }
        std::fs::write(path, out).unwrap();
    }

    /// Tag-only MP4: `ftyp` + `moov` holding a minimal audio `trak`
    /// (`trak/mdia/mdhd` + `hdlr` 'soun' — lofty's property scan rejects a
    /// file with no audio track) and `udta/meta/ilst` with the given items
    /// (lofty only parses ilst from udta, moov.rs:102). Each item is
    /// `<size><fourcc><type 0 = UTF-8><text>`; two items sharing a fourcc
    /// are the repeated-atom case mutagen/pyw see as a list (lofty
    /// `Ilst::get` returns only the first).
    fn synth_mp4(path: &Path, items: &[(&[u8; 4], &str)]) {
        fn box_of(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            out
        }
        let mut ilst_body = Vec::new();
        for (fourcc, text) in items {
            // Each item wraps its payload in a `data` sub-atom (lofty's
            // parse_data_inner skips items without one): type indicator
            // (type set 0 + type 1 = UTF-8) + 4-byte locale + text;
            // content starts at atom.len - 16.
            let mut payload = vec![0u8; 8];
            payload[3] = 1;
            payload.extend_from_slice(text.as_bytes());
            ilst_body.extend_from_slice(&box_of(fourcc, &box_of(b"data", &payload)));
        }
        let hdlr_body = |handler: &[u8; 4]| {
            let mut b = vec![0u8; 4]; // version/flags
            b.extend_from_slice(&[0u8; 4]); // pre_defined
            b.extend_from_slice(handler);
            b.extend_from_slice(&[0u8; 12]); // reserved
            b.push(0); // name = ""
            b
        };
        // mdhd (version 0): ver/flags + ctime + mtime + timescale + duration
        // + language + predefined.
        let mut mdhd_body = vec![0u8; 12];
        mdhd_body.extend_from_slice(&44100u32.to_be_bytes());
        mdhd_body.extend_from_slice(&0u32.to_be_bytes());
        mdhd_body.extend_from_slice(&[0u8; 4]);
        let mdia_body = {
            let mut mb = box_of(b"mdhd", &mdhd_body);
            mb.extend_from_slice(&box_of(b"hdlr", &hdlr_body(b"soun")));
            mb
        };
        let mut trak_body = box_of(b"hdlr", &hdlr_body(b"soun"));
        trak_body.extend_from_slice(&box_of(b"mdia", &mdia_body));
        // udta -> meta (full: ver/flags 0 + hdlr 'mdir') -> ilst.
        let meta_body = {
            let mut mb = vec![0u8; 4]; // version/flags
            mb.extend_from_slice(&box_of(b"hdlr", &hdlr_body(b"mdir")));
            mb.extend_from_slice(&box_of(b"ilst", &ilst_body));
            mb
        };
        let udta_body = box_of(b"meta", &meta_body);
        let mut moov_body = box_of(b"trak", &trak_body);
        moov_body.extend_from_slice(&box_of(b"udta", &udta_body));
        let mut out = box_of(b"ftyp", b"M4A \0\0\0\0M4A ");
        out.extend_from_slice(&box_of(b"moov", &moov_body));
        std::fs::write(path, out).unwrap();
    }

    /// mtime backdate/bump (a read-only handle lacks write-attributes on
    /// Windows — SetFileTime needs a write-opened file).
    fn set_mtime(path: &Path, t: SystemTime) {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    fn flac_keys(path: &Path) -> Vec<String> {
        let mut b = open_box(path).unwrap().expect("flac box");
        b.keys().into_iter().map(|k| k.to_lowercase()).collect()
    }

    // -- snapshot / fresh / redownloaded (py 2137–2190) ---------------------

    #[test]
    fn snapshot_fresh_redownloaded() {
        let dir = tmp_dir("snap");
        let old = dir.join("old.mp3");
        std::fs::write(&old, b"old").unwrap();
        let before = snapshot_files(&dir);
        assert_eq!(before.len(), 1);
        let key = norm_key(&old);
        assert!(key.ends_with("old.mp3"), "key was {key}"); // lowercased abs path
        assert!(before.contains(&key));
        // Subdirectories don't count as files.
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        assert_eq!(snapshot_files(&dir).len(), 1);

        let run_start = SystemTime::now() - Duration::from_secs(60);
        // Pre-existing file: backdate its mtime so it is NOT redownloaded.
        set_mtime(&old, SystemTime::now() - Duration::from_secs(120));
        std::fs::write(dir.join("new.mp3"), b"new").unwrap();
        let fresh = fresh_files(&before, &dir);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].file_name().unwrap(), "new.mp3");
        assert!(redownloaded_files(&before, run_start).is_empty());
        // Delete-and-redownload mid-run: the snapshot key's mtime jumps past
        // run_start — the fresh diff alone would never see it.
        set_mtime(&old, SystemTime::now() + Duration::from_secs(60));
        let redl = redownloaded_files(&before, run_start);
        assert_eq!(redl.len(), 1);
        assert_eq!(redl[0].file_name().unwrap(), "old.mp3");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- tidy_tags round-trips (py 2193–2266) -------------------------------

    #[test]
    fn tidy_tags_flac_roundtrip() {
        let dir = tmp_dir("tidyflac");
        let p = dir.join("Blame - Sound Of Law.flac");
        synth_flac(
            &p,
            &[
                ("title", "Sound Of Law"),
                ("artist", "Blame"),
                ("albumartist", "Beatport"),
                ("year", "2026"),
                ("tracknumber", "1"),
            ],
        );
        assert_eq!(tidy_tags(std::slice::from_ref(&p)), 1);
        let keys = flac_keys(&p);
        assert!(keys.contains(&"title".to_string()));
        assert!(keys.contains(&"artist".to_string()));
        assert!(!keys.contains(&"albumartist".to_string()));
        assert!(!keys.contains(&"year".to_string()));
        assert!(!keys.contains(&"tracknumber".to_string()));
        // Nothing left to drop → second pass counts 0.
        assert_eq!(tidy_tags(&[p]), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tidy_tags_mp3_roundtrip() {
        let dir = tmp_dir("tidyp3");
        let p = dir.join("Blame - Sound Of Law.mp3");
        synth_mp3(
            &p,
            &[
                id3_frame("TIT2", None, "Sound Of Law"),
                id3_frame("TPE1", None, "Blame"),
                id3_frame("TXXX", Some("comment"), "uploaded by the bot"),
                id3_frame("TALB", None, "Beatport"),
            ],
        );
        assert_eq!(tidy_tags(std::slice::from_ref(&p)), 1);
        let keys: Vec<String> = {
            let mut b = open_box(&p).unwrap().expect("mp3 box");
            b.keys()
        };
        let kl: Vec<String> = keys.iter().map(|k| k.to_lowercase()).collect();
        assert!(kl.iter().any(|k| k == "tit2"), "keys: {kl:?}");
        assert!(kl.iter().any(|k| k == "tpe1"));
        assert!(!kl.iter().any(|k| k.starts_with("txxx:comment")));
        assert!(!kl.iter().any(|k| k == "talb"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- fix_artist_tags (py 2473–2583) -------------------------------------

    #[test]
    fn fix_artist_tags_roundtrip() {
        let dir = tmp_dir("fixart");
        // The tag credits only the first of the two filename artists — a
        // strict subset (py 2541–2546) — so the filename wins and fills in
        // the missing collaborator.
        let p = dir.join("Blame, Dennis Ferrer - Sound Of Law.flac");
        synth_flac(&p, &[("title", "Sound Of Law"), ("artist", "Blame")]);
        // Dry run first: the proposal is recorded and the file stays put
        // (py 2552–2556 — only the dry branch appends to the plan).
        let (nd, plan) = fix_artist_tags(std::slice::from_ref(&p), true);
        assert_eq!(nd, 1);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].old, "Blame");
        assert_eq!(plan[0].new, "Blame, Dennis Ferrer");
        let b = open_box(&p).unwrap().unwrap();
        assert_eq!(b.read_artist().as_deref(), Some("Blame")); // untouched
        // Live run: repaired and verified on reopen.
        let (n, _) = fix_artist_tags(std::slice::from_ref(&p), false);
        assert_eq!(n, 1);
        let b = open_box(&p).unwrap().unwrap();
        assert_eq!(b.read_artist().as_deref(), Some("Blame, Dennis Ferrer"));
        // Already correct → dry run reports nothing new.
        let (n2, _) = fix_artist_tags(&[p], true);
        assert_eq!(n2, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- uncensor pass (py 3944–4120) ---------------------------------------

    #[test]
    fn uncensor_scan_apply_rename() {
        let dir = tmp_dir("uncen");
        // ASCII `*` is kernel-reserved in Windows filenames (error 123), so
        // the censored stem carries the fullwidth variant — the other half of
        // clean.rs's CENSOR_CHARS ("*＊#!").
        let p = dir.join("Blame - F＊ck The Dance.flac");
        synth_flac(&p, &[("title", "F＊ck The Dance"), ("artist", "Blame")]);
        // Clean title → no plan.
        let q = dir.join("Blame - Clean Title.flac");
        synth_flac(&q, &[("title", "Clean Title"), ("artist", "Blame")]);
        assert!(scan_uncensor_file(&q, &dir).is_none());
        // Curated "f*ck" always resolves → confident rename, no asks.
        let plan = scan_uncensor_file(&p, &dir).expect("plan");
        assert_eq!(plan.action, UncensorAction::Rename);
        let new = plan.new.clone().expect("new title");
        assert_ne!(new, plan.old);
        assert!(plan.asks.is_empty());
        assert!(plan.final_path.is_none());
        let (c, asks) = apply_uncensor_plan(&mut [plan]);
        assert_eq!(c.renamed, 1);
        assert_eq!(c.tagged, 0);
        assert_eq!(c.deleted, 0);
        assert_eq!(c.errors, 0);
        assert!(asks.is_empty());
        assert!(!p.exists());
        let target = dir.join(format!("{new}.flac"));
        assert!(target.exists(), "target {target:?} missing");
        let b = open_box(&target).unwrap().unwrap();
        assert_eq!(b.read_title().as_str(), new.as_str());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uncensor_apply_ask_and_delete() {
        let dir = tmp_dir("uncen2");
        let a = dir.join("a.flac");
        synth_flac(&a, &[("title", "S*t Dance"), ("artist", "x")]);
        // Ask entry: nothing is touched, final_path stamped, ask returned.
        let ask = UncensorAsk {
            token: "s*t".to_string(),
            candidates: vec!["sat".to_string(), "set".to_string()],
            context: "S*t Dance".to_string(),
            title: "S*t Dance".to_string(),
            path: a.clone(),
        };
        let mut plans = vec![UncensorPlan {
            path: a.clone(),
            folder: dir.clone(),
            old: "S*t Dance".to_string(),
            new: None,
            action: UncensorAction::Ask,
            asks: vec![ask],
            final_path: None,
        }];
        let (c, asks) = apply_uncensor_plan(&mut plans);
        assert_eq!((c.renamed, c.tagged, c.deleted, c.errors), (0, 0, 0, 0));
        assert_eq!(plans[0].final_path.as_deref(), Some(a.as_path()));
        assert!(a.exists());
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].token, "s*t");
        // Title untouched by the ask entry.
        let b = open_box(&a).unwrap().unwrap();
        assert_eq!(b.read_title().as_str(), "S*t Dance");
        // Delete entry: the duplicate is removed, final_path stays None.
        let d = dir.join("d.flac");
        std::fs::copy(&a, &d).unwrap();
        let mut plans2 = vec![UncensorPlan {
            path: d.clone(),
            folder: dir.clone(),
            old: "S*t Dance".to_string(),
            new: None,
            action: UncensorAction::Delete,
            asks: Vec::new(),
            final_path: None,
        }];
        let (c2, asks2) = apply_uncensor_plan(&mut plans2);
        assert_eq!(c2.deleted, 1);
        assert!(!d.exists());
        assert!(plans2[0].final_path.is_none());
        assert!(asks2.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- drivers (py 1394–1507) ----------------------------------------------

    #[test]
    fn tidy_run_driver() {
        let dir = tmp_dir("run");
        let old = dir.join("old.mp3");
        std::fs::write(&old, b"old").unwrap();
        set_mtime(&old, SystemTime::now() - Duration::from_secs(120));
        let before = snapshot_files(&dir);
        let run_start = SystemTime::now() - Duration::from_secs(60);
        let p = dir.join("Blame, Dennis Ferrer - Sound Of Law.flac");
        synth_flac(
            &p,
            &[
                ("title", "Sound Of Law"),
                ("artist", "Blame"), // strict subset of the filename's crew
                ("albumartist", "Beatport"),
            ],
        );
        // yt-dlp-style stray thumbnail: same stem as the track → removed.
        std::fs::write(dir.join("Blame, Dennis Ferrer - Sound Of Law.jpg"), b"img").unwrap();
        // A fresh image that pairs with no track this run → never touched
        // (py 2594–2605: only stems matching an audio stem go).
        std::fs::write(dir.join("cover.jpg"), b"img").unwrap();
        let cfg = Config::default();
        let mut logs: Vec<String> = Vec::new();
        let sum = tidy_run(
            &before,
            run_start,
            &dir,
            &cfg,
            &BTreeSet::new(),
            &mut |s| logs.push(s.to_string()),
        );
        assert_eq!(sum.tags, 1);
        assert_eq!(sum.artists, 1);
        // Live driver: the plan list is dry-run-only (py 2552–2556), so the
        // live tidy_run carries the count but no proposals.
        assert!(sum.artist_fixes.is_empty());
        assert_eq!(sum.excluded, 0);
        assert_eq!(sum.renamed, 0);
        assert_eq!(sum.strays, 1);
        assert_eq!(sum.uncensored, UncensorCounts::default());
        assert!(sum.asks.is_empty());
        assert!(!dir.join("Blame, Dennis Ferrer - Sound Of Law.jpg").exists());
        assert!(dir.join("cover.jpg").exists()); // unmatched stem → untouched
        assert!(dir.join("old.mp3").exists()); // pre-existing file untouched
        assert!(logs.iter().any(|l| l.contains("removed playlist-creator")));
        assert!(logs.iter().any(|l| l.contains("Corrected the artist credit on 1 file(s)")));
        assert!(logs.iter().any(|l| l.contains("stray cover-image")));
        let b = open_box(&p).unwrap().unwrap();
        assert_eq!(b.read_artist().as_deref(), Some("Blame, Dennis Ferrer"));
        assert_eq!(b.read_title().as_str(), "Sound Of Law");

        // Opt-out path: the no-clean title excludes the file from the
        // freedl/uncensor scope, but tag hygiene still runs (tidy scope is
        // ungated).
        let dir2 = tmp_dir("run2");
        let before2 = snapshot_files(&dir2); // empty — everything after is fresh
        let q = dir2.join("Blame, Dennis Ferrer - Sound Of Law.flac");
        synth_flac(
            &q,
            &[
                ("title", "Sound Of Law"),
                ("artist", "Blame"),
                ("albumartist", "X"),
            ],
        );
        let mut excl = BTreeSet::new();
        excl.insert("Sound Of Law".to_string()); // matched via file_title
        let mut logs2: Vec<String> = Vec::new();
        let sum2 = tidy_run(
            &before2,
            SystemTime::now() - Duration::from_secs(60),
            &dir2,
            &Config::default(),
            &excl,
            &mut |s| logs2.push(s.to_string()),
        );
        assert_eq!(sum2.tags, 1); // tidy scope ungated by the opt-out
        assert_eq!(sum2.artists, 1);
        assert_eq!(sum2.excluded, 1);
        assert!(logs2
            .iter()
            .any(|l| l.contains("Left 1 song(s) untouched — opted out in the preview review.")));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn tidy_interrupted_driver() {
        let dir = tmp_dir("intr");
        std::fs::write(dir.join("old.flac"), b"").unwrap();
        let before = snapshot_files(&dir);
        let p = dir.join("Blame - Sound Of Law.flac");
        synth_flac(
            &p,
            &[
                ("title", "Sound Of Law"),
                ("artist", "Blame"), // already correct
                ("albumartist", "X"),
            ],
        );
        let mut logs: Vec<String> = Vec::new();
        let (n, n_af) = tidy_interrupted(&before, &dir, &mut |s| logs.push(s.to_string()));
        assert_eq!(n, 1);
        assert_eq!(n_af, 0);
        assert!(logs.iter().any(|l| l.contains("after interrupted run")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}