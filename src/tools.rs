//! tools.rs — yt-dlp / ffmpeg / ffprobe resolution + startup update checks.
//!
//! Port of the pyw's tool layer (pyw L4406-4598 + beatport_engine.py
//! L827-911) with the grill q5/q13 decision applied: **PATH resolves first**;
//! the app-managed copies — `%APPDATA%\bpdl\tools\yt-dlp.exe` and
//! `%APPDATA%\bpdl\ffmpeg\bin\{ffmpeg,ffprobe}.exe` — are the fallback and
//! get *installed when missing* (py was APP_DIR-first and pip-managed).
//!
//! Update checks keep the pyw semantics:
//! * yt-dlp: `yt-dlp --version` vs PyPI `info.version`; upgrade runs
//!   `yt-dlp -U` (the binary-idiomatic equivalent of py's
//!   `pip install --upgrade yt-dlp`; works for both a PATH install and the
//!   bundled copy — a PATH pip copy upgrades its own package).
//! * ffmpeg: current `-version` first line; dev/git builds are user-managed;
//!   BtbN `/releases/latest` is a rolling "Auto-Build" release, so the
//!   newest *stable* win64-gpl asset is picked by (line, build) from the
//!   asset names; the zip is checksum-verified against the published
//!   `checksums.sha256` before only `bin/ffmpeg.exe` + `bin/ffprobe.exe`
//!   are extracted flat into the bundle folder.
//! * Node.js presence warning (yt-dlp signature solving; pyw L13829).
//!
//! Documented deviations from the python:
//! * `yt-dlp` is a binary, not the `yt_dlp` python module (no importable
//!   version -> `yt-dlp --version`).
//! * The BtbN zip download rides `net::Http::get_bytes` with a 60 s read
//!   timeout (py's `_fetch_to`, urlopen timeout=60).
//! * ffprobe runs with CREATE_NO_WINDOW (py's no-console rule; Rust's
//!   Command needs the flag explicitly under `cargo run`).
//! * Missing-tool install (yt-dlp from the GitHub release asset) has no py
//!   twin — py rode pip; the ffmpeg missing-install reuses the update
//!   fetch/verify/extract path.

use std::fs;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::bp_client::bpdl_dir;
use crate::net::Http;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PYPI_YTDLP: &str = "https://pypi.org/pypi/yt-dlp/json";
const BTBN_LATEST: &str = "https://api.github.com/repos/BtbN/FFmpeg-Builds/releases/latest";
const YTDLP_LATEST: &str = "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest";
const MOZILLA_UA: &str = "Mozilla/5.0";

// --------------------------------------------------------------------------
// paths
// --------------------------------------------------------------------------

pub fn tools_dir() -> PathBuf {
    bpdl_dir().join("tools")
}

pub fn bundled_ytdlp() -> PathBuf {
    tools_dir().join("yt-dlp.exe")
}

pub fn local_ffmpeg_dir() -> PathBuf {
    bpdl_dir().join("ffmpeg").join("bin")
}

fn local_ffprobe() -> PathBuf {
    local_ffmpeg_dir().join("ffprobe.exe")
}

// --------------------------------------------------------------------------
// PATH resolution
// --------------------------------------------------------------------------

/// shutil.which over the process PATH. Bare name first, then each PATHEXT
/// entry (the default list when PATHEXT is unset).
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    which_in(&dirs, name)
}

pub fn which_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    let mut exts: Vec<String> = vec![String::new()];
    match std::env::var("PATHEXT") {
        Ok(s) => {
            for e in s.split(';') {
                let e = e.trim();
                if !e.is_empty() {
                    exts.push(e.to_string());
                }
            }
        }
        Err(_) => exts.extend([".EXE", ".COM", ".BAT", ".CMD"].map(String::from)),
    }
    for dir in dirs {
        for ext in &exts {
            let cand = dir.join(format!("{name}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

// --------------------------------------------------------------------------
// finders (grill q5/q13: PATH first, bundle fallback)
// --------------------------------------------------------------------------

/// beatport_engine.find_ffmpeg, order flipped per the grill decision:
/// PATH -> bundled ffmpeg\bin\ffmpeg.exe -> FFMPEG_LOCATION env.
pub fn find_ffmpeg() -> Option<PathBuf> {
    if let Some(p) = which("ffmpeg") {
        return Some(p);
    }
    let local = local_ffmpeg_dir().join("ffmpeg.exe");
    if local.is_file() {
        return Some(local);
    }
    let env = std::env::var_os("FFMPEG_LOCATION").map(PathBuf::from);
    if let Some(e) = env.filter(|e| e.is_file()) {
        return Some(e);
    }
    None
}

/// beatport_engine.find_ffprobe: PATH -> bundled -> FFPROBE_LOCATION ->
/// sibling ffprobe.exe of a found ffmpeg.
pub fn find_ffprobe() -> Option<PathBuf> {
    if let Some(p) = which("ffprobe") {
        return Some(p);
    }
    let local = local_ffprobe();
    if local.is_file() {
        return Some(local);
    }
    if let Some(e) = std::env::var_os("FFPROBE_LOCATION").map(PathBuf::from).filter(|e| e.is_file()) {
        return Some(e);
    }
    let ff = find_ffmpeg()?;
    let cand = ff.parent()?.join("ffprobe.exe");
    if cand.is_file() {
        return Some(cand);
    }
    None
}

/// yt-dlp binary: PATH -> bundled tools\yt-dlp.exe.
pub fn find_ytdlp() -> Option<PathBuf> {
    if let Some(p) = which("yt-dlp") {
        return Some(p);
    }
    let local = bundled_ytdlp();
    if local.is_file() {
        return Some(local);
    }
    None
}

// --------------------------------------------------------------------------
// captured child runs (CREATE_NO_WINDOW everywhere)
// --------------------------------------------------------------------------

struct ProcOut {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

/// Unique temp file under the app dir for a file-redirected child run.
/// Concurrency-safe across overlapping runs (pid + monotonic counter).
pub fn tool_tmp(kind: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = bpdl_dir();
    let _ = fs::create_dir_all(&dir);
    dir.join(format!(
        "{kind}_{}_{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

/// py's subprocess.run(capture_output, CREATE_NO_WINDOW, timeout=N). Std
/// Command has no timeout, so the wait is polled.
///
/// Output goes to temp FILES, not pipes: a `cmd /C` wrapper's grandchild can
/// inherit the pipe handles, and once the direct child exits, a bare
/// wait_with_output blocks on pipes a live grandchild still holds - past any
/// deadline, because the deadline check never runs again (seen 2027-02-01:
/// an ffprobe under `cargo run` wedged the download worker for 13+ minutes
/// with zero open connections). A file has no EOF protocol: it is readable
/// the moment the bytes are written, so neither the wait nor the read can
/// wedge on a stray handle holder.
fn run_captured(exe: &Path, args: &[&str], timeout: Duration) -> std::io::Result<ProcOut> {
    let out_f = tool_tmp("tool_out");
    let err_f = tool_tmp("tool_err");
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(fs::File::create(&out_f)?)
        .stderr(fs::File::create(&err_f)?)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let deadline = Instant::now() + timeout;
    let mut code = None;
    let timed_out = loop {
        if let Some(status) = child.try_wait()? {
            code = status.code();
            break false;
        }
        if Instant::now() >= deadline {
            // tree-kill: `cmd /C`'s grandchild can outlive the direct child;
            // /T takes the whole tree down so the file locks release too.
            let pid = child.id();
            let mut tk = Command::new("taskkill");
            tk.args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                tk.creation_flags(CREATE_NO_WINDOW);
            }
            let _ = tk.status();
            let _ = child.kill();
            let _ = child.wait();
            break true;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let stdout = fs::read_to_string(&out_f).unwrap_or_default();
    let stderr = fs::read_to_string(&err_f).unwrap_or_default();
    let _ = fs::remove_file(&out_f);
    let _ = fs::remove_file(&err_f);
    Ok(ProcOut {
        code,
        stdout,
        stderr,
        timed_out,
    })
}

/// py's `(out.stderr or "")[-300:]` on chars.
fn tail(s: &str, n: usize) -> String {
    let v: Vec<char> = s.chars().collect();
    if v.len() <= n {
        return s.to_string();
    }
    v[v.len() - n..].iter().collect()
}

fn head(s: &str, n: usize) -> String {
    let v: Vec<char> = s.chars().collect();
    if v.len() <= n {
        return s.to_string();
    }
    v[..n].iter().collect()
}

// --------------------------------------------------------------------------
// ffprobe
// --------------------------------------------------------------------------

/// beatport_engine.ffprobe_report: actual-delivered-format truth (codec,
/// sample rate, bit depth, duration) as ffprobe's JSON, or {"error": ...}.
pub fn ffprobe_report(path: &str, ffprobe: Option<&Path>) -> Option<Value> {
    let ff = ffprobe.map(Path::to_path_buf).or_else(find_ffprobe)?;
    let out = run_captured(
        &ff,
        &[
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_name,sample_rate,bits_per_raw_sample,bits_per_sample,channel_layout:format=format_name,duration,bit_rate",
            "-of",
            "json",
            path,
        ],
        Duration::from_secs(60),
    )
    .ok()?;
    if out.timed_out {
        return Some(json!({"error": "ffprobe timed out (60s)"}));
    }
    if out.code != Some(0) {
        return Some(json!({"error": tail(out.stderr.trim(), 300)}));
    }
    let stdout = out.stdout.trim();
    if stdout.is_empty() {
        return Some(json!({})); // py: json.loads(out.stdout or "{}")
    }
    match serde_json::from_str::<Value>(stdout) {
        Ok(v) => Some(v),
        Err(e) => Some(json!({"error": head(&e.to_string(), 300)})),
    }
}

/// beatport_engine.probe_line: the log line for a report. The download
/// pipeline (phase 3) logs ffprobe reports through this.
#[allow(dead_code)]
pub fn probe_line(rep: Option<&Value>) -> String {
    let rep = match rep {
        None => return "ffprobe: not run".to_string(),
        Some(r) => r,
    };
    if let Some(e) = rep.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        return format!("ffprobe: {e}");
    }
    let null = Value::Null;
    let st = rep
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .unwrap_or(&null);
    let fmt = rep.get("format").filter(|v| v.is_object()).unwrap_or(&null);
    let vstr = |v: Option<&Value>| -> String {
        match v {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
        }
    };
    let mut parts: Vec<String> = Vec::new();
    let codec = vstr(st.get("codec_name"));
    if !codec.is_empty() {
        parts.push(codec.clone());
    }
    let sr = vstr(st.get("sample_rate"));
    if !sr.is_empty() {
        parts.push(format!("{sr} Hz"));
    }
    let depth = st
        .get("bits_per_raw_sample")
        .filter(|v| !v.is_null())
        .or_else(|| st.get("bits_per_sample"))
        .map(|v| vstr(Some(v)))
        .unwrap_or_default();
    if !depth.is_empty() {
        parts.push(format!("{depth}-bit"));
    }
    let fn_ = vstr(fmt.get("format_name"));
    if !fn_.is_empty() && fn_ != codec {
        parts.push(fn_);
    }
    if let Some(d) = fmt.get("duration") {
        let num: Option<f64> = d
            .as_str()
            .and_then(|s| s.parse().ok())
            .or_else(|| d.as_f64());
        if let Some(d) = num.filter(|x| x.is_finite()) {
            parts.push(format!("{:.1}s", d));
        }
    }
    let joined = parts.join(" · ");
    format!("ffprobe: {}", if parts.is_empty() { "unknown" } else { &joined })
}

// --------------------------------------------------------------------------
// version helpers (pyw L4412-4438)
// --------------------------------------------------------------------------

/// _ver_key: numeric sort key for '2025.06.30' / 'n8.0' — tuple of ints;
/// Rust's Vec ordering is lexicographic with shorter-prefix-smaller, the
/// same tuple semantics.
pub fn ver_key(v: &str) -> Vec<u64> {
    let re = Regex::new(r"\d+").unwrap();
    re.find_iter(v).filter_map(|m| m.as_str().parse().ok()).collect()
}

/// _is_dev_ffmpeg: git/nightly/date/master builds are user-managed. BtbN
/// release numbering ('n9.1-…') wins even with dev-ish tails; the -g<hash>
/// suffix is provenance, not a dev marker.
pub fn is_dev_ffmpeg(v: &str) -> bool {
    if Regex::new(r"(?i)^n\d").unwrap().is_match(v) {
        return false;
    }
    Regex::new(r"(-git|nightly|master|N-\d+|\d{4}-\d{2}-\d{2})")
        .unwrap()
        .is_match(v)
}

/// _ffmpeg_version_of: first-line `version <tok>` of an ffmpeg binary.
pub fn ffmpeg_version_of(exe: &Path) -> String {
    let out = run_captured(exe, &["-version"], Duration::from_secs(15)).unwrap_or(ProcOut {
        code: None,
        stdout: String::new(),
        stderr: String::new(),
        timed_out: false,
    });
    let first = out.stdout.lines().next().unwrap_or("");
    let re = Regex::new(r"version (\S+)").unwrap();
    re.captures(first)
        .map(|c| c[1].to_string())
        .unwrap_or_default()
}

/// The installed build's (line, build) key: 'n9.1-54-gc04ebf51dc-20261217'
/// is line 9.1, build 54; plain '8.0.1' is build 0; unmatched -> ver_key(cur).
pub fn cur_ffmpeg_key(cur: &str) -> (Vec<u64>, u64) {
    let re = Regex::new(r"(?i)n?(\d+(?:\.\d+)*)(?:-(\d+)-g[0-9a-f]+)?").unwrap();
    if let Some(c) = re.captures(cur) {
        let build = c
            .get(2)
            .map(|m| m.as_str().parse().unwrap_or(0))
            .unwrap_or(0);
        return (ver_key(&c[1]), build);
    }
    (ver_key(cur), 0)
}

// --------------------------------------------------------------------------
// BtbN asset picking (pyw L4501-4535)
// --------------------------------------------------------------------------

/// (asset name, download url, (line, build) key, display version)
type BtbNAsset = (String, String, (Vec<u64>, u64), String);

/// BtbN's /releases/latest is a rolling "Auto-Build <date>" release bundling
/// every current build: pick the newest *stable* win64-gpl asset by
/// (line, build) from the names. Two namings occur:
///   ffmpeg-n9.1-69-g8cae55430e-win64-gpl-9.1.zip   (current)
///   ffmpeg-n9.1-latest-win64-gpl-9.1.zip           (older)
/// Master zips (no line version after the n) never match. The older
/// versioned-release layout falls back to `...win64-gpl.zip` under an
/// n<digit> tag.
pub fn pick_btbn_asset(rel: &Value) -> Option<BtbNAsset> {
    let assets = rel.get("assets").and_then(Value::as_array)?;
    let url_of = |a: &Value| -> String {
        a.get("browser_download_url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let name_of = |a: &Value| -> String {
        a.get("name").and_then(Value::as_str).unwrap_or_default().to_string()
    };
    let re = Regex::new(
        r"ffmpeg-n(\d+(?:\.\d+)*)(?:-(\d+)-g[0-9a-f]+|-latest)?-win64-gpl-(\d+(?:\.\d+)*)\.zip$",
    )
    .unwrap();
    let mut cands: Vec<BtbNAsset> = Vec::new();
    for a in assets {
        let name = name_of(a);
        if let Some(c) = re.captures(&name) {
            let line = c[1].to_string();
            let build: u64 = c
                .get(2)
                .map(|m| m.as_str().parse().unwrap_or(0))
                .unwrap_or(0);
            let ver = format!(
                "{line}{}",
                c.get(2)
                    .map(|m| format!("-{}", m.as_str()))
                    .unwrap_or_default()
            );
            cands.push((name.clone(), url_of(a), (ver_key(&line), build), ver));
        }
    }
    if cands.is_empty() {
        let tag = rel.get("tag_name").and_then(Value::as_str).unwrap_or("");
        if Regex::new(r"n?\d").unwrap().is_match(tag)
            && let Some(a) = assets.iter().find(|a| name_of(a).ends_with("win64-gpl.zip")) {
                return Some((
                    name_of(a),
                    url_of(a),
                    (ver_key(tag), 0),
                    tag.trim_start_matches('n').to_string(),
                ));
            }
    }
    if cands.is_empty() {
        return None;
    }
    cands.sort_by(|a, b| a.2.cmp(&b.2));
    cands.pop()
}

// --------------------------------------------------------------------------
// fetch / checksum / extract
// --------------------------------------------------------------------------

/// py _fetch_to: urlopen timeout=60, UA Mozilla. 4xx/5xx is an error here
/// (a tool zip either downloads or the update fails).
fn fetch_to(url: &str, dest: &Path) -> Result<(), String> {
    let http = Http::with_timeouts(15, 60);
    let (status, body) = http
        .get_bytes(url, &[("User-Agent", MOZILLA_UA)])
        .map_err(|e| format!("download failed: {e}"))?;
    if status >= 400 {
        return Err(format!("download HTTP {status}"));
    }
    if let Some(p) = dest.parent() {
        let _ = fs::create_dir_all(p);
    }
    let mut f = fs::File::create(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
    f.write_all(&body).map_err(|e| e.to_string())?;
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// py L4556-4569: the published checksums.sha256's line for this asset.
fn expected_checksum(cs_text: &str, asset_name: &str) -> String {
    for line in cs_text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 && parts[1].trim_start_matches('*') == asset_name {
            return parts[0].to_lowercase();
        }
    }
    String::new()
}

/// py L4581-4588: extract ONLY bin/ffmpeg.exe + bin/ffprobe.exe, flat, into
/// the bundle folder (basename out — no top-level dir survives).
fn extract_ffmpeg_bins(zip_path: &Path, dest: &Path) -> Result<(), String> {
    let file = fs::File::open(zip_path).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(file).map_err(|e| format!("zip open: {e}"))?;
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    for i in 0..z.len() {
        let mut entry = z.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name().to_string();
        for exe in ["bin/ffmpeg.exe", "bin/ffprobe.exe"] {
            if name.ends_with(exe) {
                let base = Path::new(exe).file_name().unwrap().to_string_lossy().into_owned();
                let out = dest.join(base);
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
                fs::write(&out, buf).map_err(|e| format!("write {}: {e}", out.display()))?;
            }
        }
    }
    Ok(())
}

// --------------------------------------------------------------------------
// ffmpeg update / install (pyw check_update_ffmpeg + grill install-if-missing)
// --------------------------------------------------------------------------

/// Fetch the newest stable BtbN win64-gpl zip, checksum-verify, extract the
/// two exes into the bundle folder, verify they run. Returns the display
/// version. Shared by the update check and the missing-install path.
fn install_ffmpeg_bundle(log: &mut dyn FnMut(&str)) -> Result<String, String> {
    let http = Http::with_timeouts(15, 20);
    let rel = http
        .get_json(BTBN_LATEST, &[("User-Agent", MOZILLA_UA)])
        .map_err(|e| format!("GitHub unreachable (offline?): {e}"))?;
    let asset = pick_btbn_asset(&rel).ok_or_else(|| "no usable BtbN release asset found".to_string())?;
    let (name, url, _key, ver) = asset;
    let tmp = std::env::temp_dir().join(format!("ffupd_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let result = (|| {
        let zip_path = tmp.join("ffmpeg.zip");
        fetch_to(&url, &zip_path)?;
        // Verify against the published checksums before unpacking: catches
        // truncated downloads and the unverified-binary supply-chain gap.
        let mut expected = String::new();
        if let Some(sum) = rel
            .get("assets")
            .and_then(Value::as_array)
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            .find(|a| {
                a.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case("checksums.sha256"))
            })
        {
            let sum_url = sum
                .get("browser_download_url")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !sum_url.is_empty() {
                let cs_path = tmp.join("checksums.sha256");
                if fetch_to(sum_url, &cs_path).is_ok()
                    && let Ok(text) = fs::read_to_string(&cs_path) {
                        expected = expected_checksum(&text, &name);
                    }
            }
        }
        if !expected.is_empty() {
            let h = sha256_file(&zip_path)?;
            if h != expected {
                return Err(format!(
                    "checksum verification FAILED — download is corrupt or was \
                     tampered with; keeping the old binary (expected {expected}, got {h})"
                ));
            }
        } else {
            log("Note: no published checksum for this asset — installing unverified.");
        }
        extract_ffmpeg_bins(&zip_path, &local_ffmpeg_dir())?;
        let ok = ["ffmpeg.exe", "ffprobe.exe"]
            .iter()
            .all(|e| !ffmpeg_version_of(&local_ffmpeg_dir().join(e)).is_empty());
        if ok {
            Ok(ver)
        } else {
            Err("update failed verification — keeping the old binary".to_string())
        }
    })();
    let _ = fs::remove_dir_all(&tmp);
    result
}

/// pyw check_update_ffmpeg: keep the app-managed ffmpeg folder current.
pub fn check_update_ffmpeg(log: &mut dyn FnMut(&str)) {
    let cur = find_ffmpeg().map(|p| ffmpeg_version_of(&p)).unwrap_or_default();
    if cur.is_empty() {
        log("ffmpeg update check skipped — no ffmpeg binary found.");
        return;
    }
    if is_dev_ffmpeg(&cur) {
        log(&format!("ffmpeg {cur} — dev/git build, managed by you: left as is."));
        return;
    }
    let http = Http::with_timeouts(15, 20);
    let rel = match http.get_json(BTBN_LATEST, &[("User-Agent", MOZILLA_UA)]) {
        Ok(v) => v,
        Err(_) => {
            log("ffmpeg update check failed — GitHub unreachable (offline?).");
            return;
        }
    };
    let Some((name, _url, key, ver)) = pick_btbn_asset(&rel) else {
        log("ffmpeg update check failed — no usable BtbN release asset found.");
        return;
    };
    let _ = name;
    let (cur_key, cur_build) = cur_ffmpeg_key(&cur);
    if (key.0.clone(), key.1) <= (cur_key, cur_build) {
        log(&format!("ffmpeg {cur} — up to date."));
        return;
    }
    log(&format!("Updating ffmpeg {cur} → {ver}…"));
    match install_ffmpeg_bundle(log) {
        Ok(v) => log(&format!(
            "ffmpeg updated to {v} — applies on next launch (folder: ffmpeg\\)."
        )),
        Err(e) => {
            if e.starts_with("checksum") || e.starts_with("update failed") {
                log(&format!("ffmpeg update FAILED {e}"));
            } else {
                log(&format!("ffmpeg update failed: {e}"));
            }
        }
    }
}

// --------------------------------------------------------------------------
// yt-dlp update / install
// --------------------------------------------------------------------------

/// pyw check_update_ytdlp: PyPI compare; upgrade with `yt-dlp -U` (the
/// binary-idiomatic twin of py's `pip install --upgrade yt-dlp` — the
/// running process keeps its loaded copy either way).
pub fn check_update_ytdlp(log: &mut dyn FnMut(&str)) {
    let exe = match find_ytdlp() {
        Some(p) => p,
        None => {
            log("yt-dlp update check failed — yt-dlp not found (PATH or bundle).");
            return;
        }
    };
    let out = run_captured(&exe, &["--version"], Duration::from_secs(15));
    let cur = match out {
        Ok(o) if o.code == Some(0) => o.stdout.trim().to_string(),
        _ => {
            log("yt-dlp update check failed — yt-dlp is not runnable.");
            return;
        }
    };
    if cur.is_empty() {
        log("yt-dlp update check failed — yt-dlp is not runnable.");
        return;
    }
    let http = Http::with_timeouts(15, 20);
    let latest = match http.get_json(PYPI_YTDLP, &[("User-Agent", MOZILLA_UA)]) {
        Ok(v) => v
            .get("info")
            .and_then(|i| i.get("version"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        Err(_) => {
            log("yt-dlp update check failed — PyPI unreachable (offline?).");
            return;
        }
    };
    if latest.is_empty() {
        log("yt-dlp update check failed — PyPI returned no version info.");
        return;
    }
    if ver_key(&latest) <= ver_key(&cur) {
        log(&format!("yt-dlp {cur} — up to date."));
        return;
    }
    log(&format!("Updating yt-dlp {cur} → {latest}…"));
    let up = run_captured(&exe, &["-U"], Duration::from_secs(300));
    match up {
        Ok(o) if o.code == Some(0) => log(&format!(
            "yt-dlp updated to {latest} — applies on next launch (this session \
             keeps the loaded copy)."
        )),
        Ok(o) => log(&format!(
            "yt-dlp update failed (exit {}).",
            o.code.map(|c| c.to_string()).unwrap_or_else(|| "?".into())
        )),
        Err(e) => log(&format!("yt-dlp update failed: {e}")),
    }
}

/// Grill q5/q13 install-if-missing: no py twin (py rode pip). Latest
/// yt-dlp GitHub release's `yt-dlp.exe` asset -> tools\yt-dlp.exe.
pub fn ensure_ytdlp(log: &mut dyn FnMut(&str)) -> Result<(), String> {
    if find_ytdlp().is_some() {
        return Ok(());
    }
    log("yt-dlp not found — installing the bundled copy.");
    let http = Http::with_timeouts(15, 20);
    let rel = http
        .get_json(YTDLP_LATEST, &[("User-Agent", MOZILLA_UA)])
        .map_err(|e| format!("GitHub unreachable (offline?): {e}"))?;
    let asset = rel
        .get("assets")
        .and_then(Value::as_array)
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .find(|a| a.get("name").and_then(Value::as_str) == Some("yt-dlp.exe"))
        .ok_or_else(|| "latest yt-dlp release has no yt-dlp.exe asset".to_string())?;
    let url = asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .ok_or_else(|| "asset without browser_download_url".to_string())?;
    let dest = bundled_ytdlp();
    fetch_to(url, &dest)?;
    let ok = run_captured(&dest, &["--version"], Duration::from_secs(30))
        .map(|o| o.code == Some(0) && !o.stdout.trim().is_empty())
        .unwrap_or(false);
    if ok {
        log(&format!("yt-dlp installed to {}.", dest.display()));
        Ok(())
    } else {
        let _ = fs::remove_file(&dest);
        Err("installed yt-dlp.exe does not run — removed".to_string())
    }
}

/// ffmpeg missing-install: same fetch/verify/extract as the update path.
pub fn ensure_ffmpeg(log: &mut dyn FnMut(&str)) -> Result<(), String> {
    if find_ffmpeg().is_some() {
        return Ok(());
    }
    log("ffmpeg not found — installing the bundled copy.");
    install_ffmpeg_bundle(log).map(|v| {
        log(&format!("ffmpeg {v} installed to {}.", local_ffmpeg_dir().display()));
    })
}

// --------------------------------------------------------------------------
// startup
// --------------------------------------------------------------------------

/// pyw _startup_updates (L13818) + the grill install-if-missing pass:
/// ensure both tools exist, then version-check both, then the Node warning.
/// All best-effort; everything logs its outcome, nothing raises.
pub fn startup_tool_check(log: &mut dyn FnMut(&str)) {
    if let Err(e) = ensure_ytdlp(log) {
        log(&format!("yt-dlp install failed: {e}"));
    }
    if let Err(e) = ensure_ffmpeg(log) {
        log(&format!("ffmpeg install failed: {e}"));
    }
    check_update_ytdlp(log);
    check_update_ffmpeg(log);
    if which("node").is_none() {
        log("Warning: Node.js was not found on PATH — some YouTube videos \
             may fail to resolve. Installing Node.js (nodejs.org) fixes this.");
    }
}

// --------------------------------------------------------------------------
// tests
// --------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bpdl_tools_test_{name}_{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn ver_key_orders_like_py_tuples() {
        assert_eq!(ver_key("2025.06.30"), vec![2025, 6, 30]);
        assert_eq!(ver_key("n8.0"), vec![8, 0]);
        assert_eq!(ver_key(""), Vec::<u64>::new());
        // tuple semantics: (8,0) < (2025,...); prefix shorter is smaller
        assert!(ver_key("8.0") < ver_key("8.0.1"));
        assert!(ver_key("n9.1") < ver_key("2025.06.30"));
        assert!(ver_key("2025.6.30") > ver_key("2025.6.9"));
        // embedded digits only
        assert_eq!(ver_key("ffmpeg-n9.1-69"), vec![9, 1, 69]);
    }

    #[test]
    fn is_dev_ffmpeg_cases() {
        // BtbN release numbering wins even with dev-ish tails
        assert!(!is_dev_ffmpeg("n9.1-54-g8cae55430e-20261217"));
        assert!(!is_dev_ffmpeg("n8.0.1"));
        assert!(!is_dev_ffmpeg("6.0-104"));
        // dev markers
        assert!(is_dev_ffmpeg("N-131092-g8cae55430e"));
        assert!(is_dev_ffmpeg("8.0.1-nightly20260101"));
        assert!(is_dev_ffmpeg("7.1-git-abcdef"));
        assert!(is_dev_ffmpeg("7.1-master"));
        assert!(is_dev_ffmpeg("2026-12-17"));
        assert!(!is_dev_ffmpeg(""));
    }

    #[test]
    fn cur_ffmpeg_key_cases() {
        assert_eq!(
            cur_ffmpeg_key("n9.1-54-gc04ebf51dc-20261217"),
            (vec![9, 1], 54)
        );
        assert_eq!(cur_ffmpeg_key("8.0.1"), (vec![8, 0, 1], 0));
        // the build rides with the -g<hash> suffix (pyw 4530); a bare
        // "-69" without a hash is not a build number
        assert_eq!(cur_ffmpeg_key("9.1-69"), (vec![9, 1], 0));
        assert_eq!(cur_ffmpeg_key("garbage"), (Vec::<u64>::new(), 0));
    }

    #[test]
    fn pick_btbn_asset_picks_newest_line_build() {
        let rel = json!({
            "tag_name": "Auto-Build 2026-12-31",
            "assets": [
                {"name": "ffmpeg-n9.0-31-gaaa-win64-gpl-9.0.zip",
                 "browser_download_url": "https://x/9.0.zip"},
                {"name": "ffmpeg-n9.1-69-g8cae55430e-win64-gpl-9.1.zip",
                 "browser_download_url": "https://x/9.1.zip"},
                {"name": "ffmpeg-n9.1-54-gbbb-win64-gpl-9.1.zip",
                 "browser_download_url": "https://x/9.1-54.zip"},
                {"name": "ffmpeg-N-131092-g8cae55430e-win64-gpl.zip",
                 "browser_download_url": "https://x/master.zip"},
                {"name": "checksums.sha256", "browser_download_url": "https://x/cs"}
            ]
        });
        let (name, url, key, ver) = pick_btbn_asset(&rel).unwrap();
        assert_eq!(name, "ffmpeg-n9.1-69-g8cae55430e-win64-gpl-9.1.zip");
        assert_eq!(url, "https://x/9.1.zip");
        assert_eq!(key, (vec![9, 1], 69));
        assert_eq!(ver, "9.1-69");
        // -latest- naming: build 0
        let rel2 = json!({"tag_name": "t", "assets": [
            {"name": "ffmpeg-n9.1-latest-win64-gpl-9.1.zip", "browser_download_url": "u"}
        ]});
        let (_, _, key2, ver2) = pick_btbn_asset(&rel2).unwrap();
        assert_eq!(key2, (vec![9, 1], 0));
        assert_eq!(ver2, "9.1");
        // older layout fallback under an n<digit> tag
        let rel3 = json!({"tag_name": "n9.1", "assets": [
            {"name": "ffmpeg-win64-gpl.zip", "browser_download_url": "u3"}
        ]});
        let (n3, _, key3, ver3) = pick_btbn_asset(&rel3).unwrap();
        assert_eq!(n3, "ffmpeg-win64-gpl.zip");
        assert_eq!(key3, (vec![9, 1], 0));
        assert_eq!(ver3, "9.1");
        // nothing usable
        assert!(pick_btbn_asset(&json!({"tag_name": "Auto-Build", "assets": []})).is_none());
        assert!(pick_btbn_asset(&json!({})).is_none());
    }

    #[test]
    fn which_in_finds_files() {
        let d = tmp_dir("which");
        fs::write(d.join("tool_bare"), b"x").unwrap();
        fs::write(d.join("tool_ext.exe"), b"x").unwrap();
        let dirs = [d.clone()];
        assert_eq!(which_in(&dirs, "tool_bare"), Some(d.join("tool_bare")));
        assert_eq!(which_in(&dirs, "tool_ext.exe"), Some(d.join("tool_ext.exe")));
        assert_eq!(which_in(&dirs, "tool_missing"), None);
        assert_eq!(which("definitely_not_a_tool_xyz_9x"), None);
        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn probe_line_cases() {
        assert_eq!(probe_line(None), "ffprobe: not run");
        assert_eq!(probe_line(Some(&json!({"error": "boom"}))), "ffprobe: boom");
        assert_eq!(probe_line(Some(&json!({}))), "ffprobe: unknown");
        let rep = json!({
            "streams": [{"codec_name": "aac", "sample_rate": "44100",
                         "bits_per_sample": "16"}],
            "format": {"format_name": "mp4", "duration": "249.01234"}
        });
        assert_eq!(probe_line(Some(&rep)), "ffprobe: aac · 44100 Hz · 16-bit · mp4 · 249.0s");
        // format_name == codec_name is not repeated
        let rep2 = json!({
            "streams": [{"codec_name": "flac"}],
            "format": {"format_name": "flac", "duration": "249"}
        });
        assert_eq!(probe_line(Some(&rep2)), "ffprobe: flac · 249.0s");
        // bits_per_raw_sample wins over bits_per_sample
        let rep3 = json!({
            "streams": [{"codec_name": "pcm_s24le", "bits_per_raw_sample": "24",
                         "bits_per_sample": "32"}],
            "format": {}
        });
        assert_eq!(probe_line(Some(&rep3)), "ffprobe: pcm_s24le · 24-bit");
    }

    #[test]
    fn tail_head_helpers() {
        assert_eq!(tail("abcdef", 3), "def");
        assert_eq!(tail("ab", 5), "ab");
        assert_eq!(head("abcdef", 3), "abc");
        assert_eq!(head("ab", 5), "ab");
    }

    #[test]
    fn expected_checksum_lookup() {
        let cs = "abc123  ffmpeg-n9.1-69-g8cae55430e-win64-gpl-9.1.zip\n\
                  *deadbeef  other.zip\n";
        assert_eq!(
            expected_checksum(cs, "ffmpeg-n9.1-69-g8cae55430e-win64-gpl-9.1.zip"),
            "abc123"
        );
        // star-prefixed form
        // pyw 4565 lstrips the star off the NAME side (binary-mode
        // sha256sum output "hash *name"); the hash side rides raw
        assert_eq!(expected_checksum("ff  *x.zip", "x.zip"), "ff");
        assert_eq!(expected_checksum(cs, "missing.zip"), "");
    }

    #[test]
    fn hex_formatting() {
        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(
            h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[cfg(windows)]
    #[test]
    fn run_captured_exit_and_timeout() {
        // exit code
        let out = run_captured(
            Path::new("cmd"),
            &["/C", "exit 3"],
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(out.code, Some(3));
        assert!(!out.timed_out);
        // timeout kills
        let t0 = Instant::now();
        let out = run_captured(
            Path::new("cmd"),
            &["/C", "ping -n 6 127.0.0.1 >nul"],
            Duration::from_millis(500),
        )
        .unwrap();
        assert!(out.timed_out);
        assert!(t0.elapsed() < Duration::from_secs(4));
    }

    #[cfg(windows)]
    #[test]
    fn run_captured_captures_stdout() {
        let out = run_captured(
            Path::new("cmd"),
            &["/C", "echo hello"],
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(out.code, Some(0));
        assert!(out.stdout.contains("hello"), "got {:?}", out.stdout);
    }
}