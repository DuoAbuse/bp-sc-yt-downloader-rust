//! The yt-dlp download archive — `archive.txt` inside each playlist's music
//! folder (pyw 4603-4677: one per subfolder, or one flat one in the save-to
//! folder). Lines are `<extractor> <id>`; yt-dlp's own `--download-archive`
//! writes them, and the app reads/edits them for the skip checks and the
//! deleted-file re-queue.
//!
//! The BP and SC/YT phases run on separate threads and share one file when
//! subfolders are off, so every read-modify-write goes through a process-wide
//! lock (pyw's `_ARCHIVE_LOCK`).

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

fn lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// pyw `load_archive_ids` 4615-4626: every non-blank line, stripped. A
/// missing/unreadable file is an empty set (first run, or no archive yet).
pub fn load_ids(path: &Path) -> BTreeSet<String> {
    let _g = lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut ids = BTreeSet::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return ids;
    };
    for line in text.lines() {
        let line = line.trim();
        if !line.is_empty() {
            ids.insert(line.to_string());
        }
    }
    ids
}

/// pyw `archive_id_for` 4629-4639: the line yt-dlp would write for this
/// entry. The extractor comes from the URL (the entries carry no
/// extractor_key): soundcloud.com -> `soundcloud`, youtube.com / youtu.be ->
/// `youtube`; anything else (or an empty id) -> None.
pub fn archive_id_for(url: &str, vid: &str) -> Option<String> {
    let ext = if url.contains("soundcloud.com") {
        "soundcloud"
    } else if url.contains("youtube.com") || url.contains("youtu.be") {
        "youtube"
    } else {
        return None;
    };
    if vid.is_empty() {
        return None;
    }
    Some(format!("{ext} {vid}"))
}

/// pyw `drop_archive_line` 4642-4669: remove one line so a track whose file
/// was deleted can download again. Write-to-temp + swap: a kill mid-write
/// leaves the old archive intact instead of an empty/half-written one.
/// True when a line actually went.
pub fn drop_line(path: &Path, line: &str) -> bool {
    let _g = lock().lock().unwrap_or_else(|e| e.into_inner());
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let lines: Vec<&str> = text.lines().collect();
    let wanted = line.trim();
    let kept: Vec<&&str> = lines.iter().filter(|ln| ln.trim() != wanted).collect();
    if kept.len() == lines.len() {
        return false;
    }
    let tmp = path.with_extension("txt.tmp");
    let mut out = String::new();
    for ln in &kept {
        out.push_str(ln.trim_end());
        out.push('\n');
    }
    match std::fs::write(&tmp, &out) {
        Ok(()) => std::fs::rename(&tmp, path).is_ok(),
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            false
        }
    }
}

/// pyw `append_archive` 4672-4677: record a finished download. Best effort —
/// an OSError (or here, an io error) just means the line is missing next
/// run and the track re-downloads once more.
pub fn append_line(path: &Path, line: &str) {
    use std::io::Write as _;
    let _g = lock().lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(mut fh) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(fh, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("bpdl-archive-test");
        let _ = std::fs::create_dir_all(&dir);
        dir.join(name)
    }

    #[test]
    fn archive_id_for_extracts_from_url() {
        assert_eq!(
            archive_id_for("https://soundcloud.com/x/y", "123").as_deref(),
            Some("soundcloud 123")
        );
        assert_eq!(
            archive_id_for("https://www.youtube.com/watch?v=abc", "abc").as_deref(),
            Some("youtube abc")
        );
        assert_eq!(
            archive_id_for("https://youtu.be/abc", "abc").as_deref(),
            Some("youtube abc")
        );
        assert_eq!(archive_id_for("https://beatport.com/x", "9"), None);
        assert_eq!(archive_id_for("https://soundcloud.com/x/y", ""), None);
    }

    #[test]
    fn load_drop_append_roundtrip() {
        let p = tmp("archive.txt");
        let _ = std::fs::remove_file(&p);
        append_line(&p, "soundcloud 1");
        append_line(&p, "youtube abc");
        append_line(&p, "soundcloud 2");
        let ids = load_ids(&p);
        assert_eq!(ids.len(), 3);
        assert!(ids.contains("soundcloud 1"));
        assert!(ids.contains("youtube abc"));
        // Drop a line that exists (whitespace-tolerant).
        assert!(drop_line(&p, "  soundcloud 1 "));
        let ids = load_ids(&p);
        assert!(!ids.contains("soundcloud 1"));
        assert!(ids.contains("soundcloud 2"));
        // Drop a line that doesn't exist.
        assert!(!drop_line(&p, "youtube zzz"));
        // Missing file reads empty, drops false, appends create.
        let missing = tmp("nope.txt");
        let _ = std::fs::remove_file(&missing);
        assert!(load_ids(&missing).is_empty());
        assert!(!drop_line(&missing, "soundcloud 9"));
        append_line(&missing, "soundcloud 9");
        assert!(load_ids(&missing).contains("soundcloud 9"));
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(&missing);
    }
}