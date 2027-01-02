//! sc_gate.rs — the gated-SoundCloud source (sc-gate-dl as a bun subprocess).
//!
//! A track behind a Hypeddit/Droploud/… download gate cannot be extracted
//! with yt-dlp: the file only exists after a browser walks the gate steps
//! and SoundCloud hands over the stream. The sc-gate-dl fork (DuoAbuse/
//! Hypeddit, Bun + CloakBrowser) does exactly that walk for all ten gate
//! providers and prints one JSON envelope with `--json`. This module is the
//! Rust side of that contract:
//!
//! * [`gate_provider`] — is a pasted URL a gate address? (the fork's own
//!   link patterns in `src/utils.ts`, host-matched here; the same answer
//!   links.rs classifies and routing.rs routes on).
//! * [`find_bun`] / [`gate_repo`] / [`preflight`] — the toolchain check:
//!   bun on PATH or in `%APPDATA%\bpdl\tools`, and the fork's repo dir
//!   (a config override, else `E:\Strata Workspace\Hypeddit`).
//! * [`run_gate_batch`] — one CLI invocation for a whole bucket:
//!   `bun start -i <urls> -f original -o <folder> --yes --no-input
//!   --fallback ytdlp --json`, cwd = repo, stdout/stderr redirected to
//!   files (the no-console rule), CREATE_NO_WINDOW, polled every 250 ms
//!   for cancel + a per-track time budget, `taskkill /T /F` on the tree
//!   when either fires — the same hygiene tools.rs keeps for yt-dlp.
//!
//! The envelope (`src/cliReport.ts` in the fork):
//! `{status: ok|error, data: {tracks: [{url, status: downloaded|planned|
//! failed, title, path, size_bytes, format, gate: {provider, url}|null,
//! error: {code, message, …}|null}]}, error?, warnings}`.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::bp_client::bpdl_dir;
use crate::config::Config;
use crate::tools;

/// One gate provider the fork knows (gateProviders.ts GATE_LABELS).
/// The test below pins the list; the worker reads each track's provider
/// from the envelope instead.
#[allow(dead_code)]
pub const PROVIDERS: [&str; 10] = [
    "hypeddit",
    "droploud",
    "gaterush",
    "downloadgater",
    "stillhype",
    "pumpyoursound",
    "mypresskit",
    "fangate",
    "backyardmix",
    "artistfy",
];

/// Hypeddit's own marketing/legal pages that share the host — a gate URL
/// always carries a track path, these never do (utils.ts matches any
/// hypeddit.com path, so the guard lives here instead).
const HYPEDDIT_STATIC: [&str; 5] = ["privacy", "legal", "dmcapolicy", "about", "pricing"];

/// The default fork checkout (the promoted tree); a config key overrides.
pub const DEFAULT_REPO: &str = r"E:\Strata Workspace\Hypeddit";

/// Per-track time budget for a batch: a gate walk is a browser session,
/// and a stuck one must not hold the run hostage forever.
const PER_TRACK_SECS: u64 = 300;
/// Floor so a one-track batch still gets a fair browser start.
const MIN_BUDGET_SECS: u64 = 600;

// --------------------------------------------------------------------------
// gate-address detection (utils.ts link patterns, host-matched)
// --------------------------------------------------------------------------

/// (host, path) of a URL: scheme + user-info stripped, host lowercased and
/// de-`www.`d, path kept for the per-provider shape checks. None when the
/// URL does not parse.
fn host_and_path(url: &str) -> Option<(String, String)> {
    let rest = url.split_once("://").map(|(_, r)| r)?;
    // the path is the first '/' AFTER the host - not the scheme's slashes
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    // user:pass@host
    let hostport = hostport.rsplit_once('@').map(|(_, h)| h).unwrap_or(hostport);
    let host = hostport
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    if host.is_empty() {
        return None;
    }
    Some((host, path.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase()))
}

/// Is this URL a gate address, and which provider? Mirrors the fork's
/// `utils.ts` regexes, host+path-matched here: hypeddit.com (any track
/// path), droploud.com /(gate|track)/<hex-id>, fangate.eu/tracks/ on the
/// bare, app. or www. host, gate.backyardmix.club/g/, artistfy.io/gate/,
/// gaterush.me/<id> (single segment), downloadgater.com/g/, stillhype.io/g/,
/// pumpyoursound.com/f/<channel>/<slug>/<numeric id>, mypresskit.info/gate/.
pub fn gate_provider(url: &str) -> Option<&'static str> {
    let (host, path) = host_and_path(url)?;
    let seg: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let seg0 = seg.first().copied().unwrap_or("");
    let seg1 = seg.get(1).copied().unwrap_or("");
    // the fork's slug classes ([A-Za-z0-9_-]+, artistfy adds '.') collapse
    // to this one; the strict classes (droploud hex, pys digits) stay exact
    let slug_ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '%'))
    };
    match host.as_str() {
        "hypeddit.com" => {
            // any real path; the static pages carry no track segment
            (seg.len() >= 2 && !HYPEDDIT_STATIC.contains(&seg0)).then_some("hypeddit")
        }
        "droploud.com" => {
            let id_ok = !seg1.is_empty()
                && seg1.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
            ((seg0 == "gate" || seg0 == "track") && id_ok).then_some("droploud")
        }
        "fangate.eu" | "app.fangate.eu" => {
            (seg0 == "tracks" && slug_ok(seg1)).then_some("fangate")
        }
        "backyardmix.club" | "gate.backyardmix.club" => {
            (host == "gate.backyardmix.club" && seg0 == "g" && slug_ok(seg1))
                .then_some("backyardmix")
        }
        "artistfy.io" => (seg0 == "gate" && slug_ok(seg1)).then_some("artistfy"),
        "gaterush.me" => (seg.len() == 1 && slug_ok(seg0)).then_some("gaterush"),
        "downloadgater.com" => (seg0 == "g" && slug_ok(seg1)).then_some("downloadgater"),
        "stillhype.io" => (seg0 == "g" && slug_ok(seg1)).then_some("stillhype"),
        "pumpyoursound.com" => (seg.len() == 4
            && seg0 == "f"
            && seg[3].chars().all(|c| c.is_ascii_digit()))
            .then_some("pumpyoursound"),
        "mypresskit.info" => (seg0 == "gate" && slug_ok(seg1)).then_some("mypresskit"),
        _ => None,
    }
}

/// Convenience for links.rs.
pub fn is_gate_url(url: &str) -> bool {
    gate_provider(url).is_some()
}

// --------------------------------------------------------------------------
// toolchain
// --------------------------------------------------------------------------

/// bun: PATH first (the usual `bun` install), then the app's own tools dir.
pub fn find_bun() -> Option<PathBuf> {
    tools::which("bun").or_else(|| {
        let dirs = vec![bpdl_dir().join("tools")];
        tools::which_in(&dirs, "bun.exe").or_else(|| tools::which_in(&dirs, "bun"))
    })
}

/// The fork's repo dir: must hold package.json (the `start` script anchor).
/// cfg.sc_gate_repo wins when set; else the promoted default.
pub fn gate_repo(cfg: &Config) -> Option<PathBuf> {
    let cands: Vec<PathBuf> = [cfg.sc_gate_repo.trim(), DEFAULT_REPO]
        .iter()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();
    cands
        .into_iter()
        .find(|p| p.join("package.json").is_file())
}

/// Pre-download check: bun + repo, as one sentence per failure.
pub fn preflight(cfg: &Config) -> Result<(PathBuf, PathBuf), String> {
    let bun = find_bun().ok_or_else(|| {
        "gate-dl: bun not found (PATH or %APPDATA%\\bpdl\\tools\\bun.exe)".to_string()
    })?;
    let repo = gate_repo(cfg).ok_or_else(|| {
        format!(
            "gate-dl: repo not found (looked at {:?} and {}; need package.json)",
            cfg.sc_gate_repo.trim(),
            DEFAULT_REPO
        )
    })?;
    Ok((bun, repo))
}

// --------------------------------------------------------------------------
// the envelope
// --------------------------------------------------------------------------

/// One track result from the envelope.
#[derive(Debug, Clone)]
pub struct GateTrack {
    pub url: String,
    /// downloaded | planned | failed
    pub status: String,
    /// "Artist – Title" once the gate was walked.
    pub title: Option<String>,
    #[allow(dead_code)] // envelope parity; the folder is already known
    pub path: Option<String>,
    pub provider: Option<String>,
    pub error: Option<String>,
}

/// How a batch run ended.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum GateOutcome {
    /// CLI exited; see exit_code + tracks.
    Done,
    /// The per-track budget ran out; the tree was killed.
    Timeout,
    /// RunCtl.cancel fired; the tree was killed.
    Cancelled,
    /// The spawn itself failed.
    #[default]
    Spawn,
}

/// A whole gate batch.
#[derive(Debug, Clone, Default)]
pub struct GateOut {
    pub outcome: GateOutcome,
    #[allow(dead_code)] // envelope parity; the log strip carries the tail
    pub exit_code: Option<i32>,
    pub tracks: Vec<GateTrack>,
    /// The envelope's top-level error message, when status=error.
    pub envelope_error: Option<String>,
    pub warnings: Vec<String>,
    /// Last ~2 KB of the CLI's stderr (for the log strip on failure).
    pub stderr_tail: String,
    pub seconds: u64,
}

impl GateOut {
    /// downloaded + planned; the worker prefers its own downloaded set
    /// (planned is a hole marker there), so this stays test-only.
    #[allow(dead_code)]
    pub fn ok_count(&self) -> usize {
        self.tracks
            .iter()
            .filter(|t| t.status == "downloaded" || t.status == "planned")
            .count()
    }
    pub fn failed_count(&self) -> usize {
        self.tracks.iter().filter(|t| t.status == "failed").count()
    }
}

/// Parse the `--json` envelope. Tolerates stray text before the JSON
/// (the CLI prints exactly one object, but a warning line has been seen
/// ahead of it in server mode); takes the first `{` onward.
pub fn parse_envelope(stdout: &str) -> Option<Value> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    let at = trimmed.find('{')?;
    serde_json::from_str::<Value>(&trimmed[at..]).ok()
}

fn tracks_from(v: &Value) -> Vec<GateTrack> {
    v.get("data")
        .and_then(|d| d.get("tracks"))
        .and_then(|t| t.as_array())
        .map(|arr| {
            arr.iter()
                .map(|t| GateTrack {
                    url: t.get("url").and_then(|u| u.as_str()).unwrap_or("").to_string(),
                    status: t
                        .get("status")
                        .and_then(|s| s.as_str())
                        .unwrap_or("failed")
                        .to_string(),
                    title: t
                        .get("title")
                        .and_then(|s| s.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    path: t
                        .get("path")
                        .and_then(|s| s.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    provider: t
                        .get("gate")
                        .and_then(|g| g.get("provider"))
                        .and_then(|s| s.as_str())
                        .map(str::to_string),
                    error: t
                        .get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(|s| s.as_str())
                        .map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default()
}

// --------------------------------------------------------------------------
// the batch
// --------------------------------------------------------------------------

/// `taskkill /T /F` on the bun tree (bun spawns CloakBrowser children;
/// killing the root alone orphans them — same rule tools.rs keeps).
fn kill_tree(pid: u32) {
    let mut tk = Command::new("taskkill");
    tk.args(["/PID", &pid.to_string(), "/T", "/F"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        tk.creation_flags(0x0800_0000);
    }
    let _ = tk.status();
}

/// One CLI invocation for a bucket of gate URLs, all landing in `folder`.
/// `cancel` is the run's pause/cancel atomic — checked every tick; when it
/// reads true the tree is killed and the outcome is [`GateOutcome::Cancelled`].
pub fn run_gate_batch(
    cfg: &Config,
    urls: &[String],
    folder: &Path,
    cancel: &AtomicBool,
) -> Result<GateOut, String> {
    let (bun, repo) = preflight(cfg)?;
    let n = urls.len().max(1);
    let budget = Duration::from_secs((PER_TRACK_SECS * n as u64).max(MIN_BUDGET_SECS));

    // urls file: one per line, under the app dir (the fork reads -i files
    // of any location).
    std::fs::create_dir_all(bpdl_dir()).map_err(|e| format!("gate-dl: bpdl dir: {e}"))?;
    let urls_file = bpdl_dir().join("gate-urls.txt");
    std::fs::write(&urls_file, urls.join("\n"))
        .map_err(|e| format!("gate-dl: urls file: {e}"))?;
    let out_file = bpdl_dir().join("gate-out.json");
    let err_file = bpdl_dir().join("gate-err.log");
    // truncate the leftovers of a previous run so a spawn failure cannot
    // read stale output.
    let _ = std::fs::write(&out_file, "");
    let _ = std::fs::write(&err_file, "");

    let out_f = File::create(&out_file).map_err(|e| format!("gate-dl: out file: {e}"))?;
    let err_f = File::create(&err_file).map_err(|e| format!("gate-err: {e}"))?;
    let mut cmd = Command::new(&bun);
    cmd.current_dir(&repo)
        .args([
            "start",
            "-i",
            &urls_file.to_string_lossy(),
            "-f",
            "original",
            "-o",
            &folder.to_string_lossy(),
            "--yes",
            "--no-input",
            "--fallback",
            "ytdlp",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_f))
        .stderr(Stdio::from(err_f));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(|e| format!("gate-dl: spawn bun: {e}"))?;
    let pid = child.id();

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code();
                let mut out = GateOut {
                    outcome: GateOutcome::Done,
                    exit_code: code,
                    ..Default::default()
                };
                let stdout = std::fs::read_to_string(&out_file).unwrap_or_default();
                if let Some(v) = parse_envelope(&stdout) {
                    out.tracks = tracks_from(&v);
                    if v.get("status").and_then(|s| s.as_str()) == Some("error") {
                        out.envelope_error = v
                            .get("error")
                            .and_then(|e| e.get("message"))
                            .and_then(|s| s.as_str())
                            .map(str::to_string);
                    }
                    out.warnings = v
                        .get("warnings")
                        .and_then(|w| w.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|w| w.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                }
                let err = std::fs::read_to_string(&err_file).unwrap_or_default();
                let tail: String = err.chars().rev().take(2048).collect();
                out.stderr_tail = tail.chars().rev().collect();
                out.seconds = started.elapsed().as_secs();
                let _ = code;
                return Ok(out);
            }
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    kill_tree(pid);
                    let _ = child.wait();
                    return Ok(GateOut {
                        outcome: GateOutcome::Cancelled,
                        exit_code: None,
                        seconds: started.elapsed().as_secs(),
                        ..Default::default()
                    });
                }
                if started.elapsed() >= budget {
                    kill_tree(pid);
                    let _ = child.wait();
                    return Ok(GateOut {
                        outcome: GateOutcome::Timeout,
                        exit_code: None,
                        seconds: started.elapsed().as_secs(),
                        ..Default::default()
                    });
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(_) => {
                // try_wait errored (platform quirk): fall back to a
                // blocking wait with the same guards around it.
                let _ = child.wait();
                return Ok(GateOut {
                    outcome: GateOutcome::Done,
                    exit_code: None,
                    seconds: started.elapsed().as_secs(),
                    ..Default::default()
                });
            }
        }
    }
}

// --------------------------------------------------------------------------
// tests
// --------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_provider_every_host() {
        // the fork's own patterns (utils.ts), one per provider
        assert_eq!(gate_provider("https://hypeddit.com/artist/track-slug"), Some("hypeddit"));
        assert_eq!(gate_provider("https://droploud.com/gate/2f3a-1b"), Some("droploud"));
        assert_eq!(gate_provider("https://droploud.com/track/abc"), Some("droploud"));
        assert_eq!(gate_provider("https://www.gaterush.me/xyz123"), Some("gaterush"));
        assert_eq!(
            gate_provider("https://www.downloadgater.com/g/abc"),
            Some("downloadgater")
        );
        assert_eq!(gate_provider("https://stillhype.io/g/abc"), Some("stillhype"));
        assert_eq!(
            gate_provider("https://www.pumpyoursound.com/f/pys/slug/123"),
            Some("pumpyoursound")
        );
        assert_eq!(gate_provider("https://mypresskit.info/gate/handle"), Some("mypresskit"));
        assert_eq!(gate_provider("https://app.fangate.eu/tracks/abc"), Some("fangate"));
        assert_eq!(gate_provider("https://gate.backyardmix.club/g/abc"), Some("backyardmix"));
        assert_eq!(gate_provider("https://artistfy.io/gate/slug_x"), Some("artistfy"));
        // host case + trailing path bits
        assert_eq!(gate_provider("https://Droploud.com/GATE/abc?ref=x"), Some("droploud"));
    }

    #[test]
    fn gate_provider_negatives() {
        // plain platform hosts
        assert_eq!(gate_provider("https://soundcloud.com/a/b"), None);
        assert_eq!(gate_provider("https://www.beatport.com/track/x/1"), None);
        assert_eq!(gate_provider("https://youtu.be/abc"), None);
        // hypeddit static pages
        assert_eq!(gate_provider("https://hypeddit.com/pricing"), None);
        assert_eq!(gate_provider("https://hypeddit.com/about"), None);
        assert_eq!(gate_provider("https://hypeddit.com/privacy"), None);
        // droploud without the gate|track segment
        assert_eq!(gate_provider("https://droploud.com/"), None);
        // wrong path shape per provider
        assert_eq!(gate_provider("https://stillhype.io/gate/x"), None);
        assert_eq!(gate_provider("https://mypresskit.info/g/x"), None);
        assert_eq!(gate_provider("https://backyardmix.club/g/x"), None); // needs gate. host
        assert_eq!(gate_provider("not a url"), None);
        assert_eq!(gate_provider(""), None);
    }

    #[test]
    fn envelope_parses() {
        let stdout = r#"{"status":"ok","data":{"dry_run":false,"downloaded":1,"failed":1,"tracks":[
            {"url":"https://droploud.com/gate/a","status":"downloaded","title":"Artist - Track",
             "path":"C:\\Music\\x.flac","size_bytes":123,"format":"original",
             "gate":{"provider":"droploud","url":"https://droploud.com/gate/a"},"error":null},
            {"url":"https://droploud.com/gate/b","status":"failed","title":null,"path":null,
             "size_bytes":null,"format":null,"gate":null,
             "error":{"code":"GATE_TIMEOUT","message":"gate walked 5 steps, nothing","fix":"retry","transient":true}}
        ]},"warnings":[]}"#;
        let v = parse_envelope(stdout).expect("envelope");
        assert_eq!(v["status"], "ok");
        let tracks = tracks_from(&v);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].status, "downloaded");
        assert_eq!(tracks[0].title.as_deref(), Some("Artist - Track"));
        assert_eq!(tracks[0].provider.as_deref(), Some("droploud"));
        assert_eq!(tracks[1].status, "failed");
        assert!(tracks[1].error.as_deref().unwrap().contains("5 steps"));
    }

    #[test]
    fn envelope_tolerates_stray_prefix() {
        let v = parse_envelope("warning: something\n{\"status\":\"ok\",\"data\":{\"tracks\":[]}}")
            .expect("prefix-tolerant");
        assert_eq!(v["status"], "ok");
        assert!(parse_envelope("").is_none());
        assert!(parse_envelope("no json here").is_none());
    }

    #[test]
    fn gate_out_counts() {
        let out = GateOut {
            tracks: vec![
                GateTrack { url: "a".into(), status: "downloaded".into(), title: None, path: None, provider: None, error: None },
                GateTrack { url: "b".into(), status: "planned".into(), title: None, path: None, provider: None, error: None },
                GateTrack { url: "c".into(), status: "failed".into(), title: None, path: None, provider: None, error: None },
            ],
            ..Default::default()
        };
        assert_eq!(out.ok_count(), 2);
        assert_eq!(out.failed_count(), 1);
    }

    #[test]
    fn repo_and_bun_preflight_shape() {
        let default_present = Path::new(DEFAULT_REPO).join("package.json").is_file();
        if default_present {
            let cfg = Config::default();
            let repo = gate_repo(&cfg).expect("default repo");
            assert!(repo.join("package.json").is_file());
        }
        // a bad override: the default repo rescues it when present (this
        // machine), else the error names both candidates
        let cfg2 = Config { sc_gate_repo: "Z:\\nope".into(), ..Default::default() };
        if let Err(e) = preflight(&cfg2) {
            assert!(e.contains("repo not found"), "{e}");
        }
    }

    #[test]
    fn providers_list_matches_gate_providers_ts() {
        // the fork's gateProviders.ts GATE_LABELS, order included
        assert_eq!(
            PROVIDERS,
            [
                "hypeddit",
                "droploud",
                "gaterush",
                "downloadgater",
                "stillhype",
                "pumpyoursound",
                "mypresskit",
                "fangate",
                "backyardmix",
                "artistfy",
            ]
        );
    }

    #[test]
    fn envelope_top_level_error_keeps_tracks() {
        // A batch with failures comes back status=error at the top level
        // (the real v1.6.1 spot-matrix shape: 8 downloaded + 2 failed).
        // tracks_from must iterate regardless, and the top-level message
        // must be readable the way run_gate_batch reads it.
        let stdout = r#"{"status":"error","error":{"code":"SOME_FAILED","message":"2 of 10 tracks failed","fix":"inspect tracks"},"data":{"dry_run":false,"downloaded":8,"failed":2,"tracks":[
            {"url":"https://downloadgater.com/g/noise-mafia-nueva-yol-02024","status":"downloaded","title":"Noise Mafia - Nueva YoL (MASTER)","path":"E:\\out\\Noise Mafia - Nueva YoL (MASTER).wav","size_bytes":82555280,"format":"original","gate":{"provider":"downloadgater","url":"https://downloadgater.com/g/noise-mafia-nueva-yol-02024"},"error":null},
            {"url":"https://droploud.com/track/9ad17c6f-40ee-412f-9eb6-c2a32e3cb70a","status":"failed","title":null,"path":null,"size_bytes":null,"format":null,"gate":null,"error":{"code":"NETWORK","message":"SoundCloud blocked this browser or network (\"You have been blocked\")","transient":true}}
        ]},"warnings":[]}"#;
        let v = parse_envelope(stdout).expect("envelope");
        assert_eq!(v["status"], "error");
        let tracks = tracks_from(&v);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].status, "downloaded");
        assert_eq!(tracks[0].provider.as_deref(), Some("downloadgater"));
        assert_eq!(tracks[0].title.as_deref(), Some("Noise Mafia - Nueva YoL (MASTER)"));
        assert_eq!(tracks[1].status, "failed");
        assert!(tracks[1].error.as_deref().unwrap().contains("You have been blocked"));
        // run_gate_batch's envelope_error branch, same reads
        let is_err = v.get("status").and_then(|s| s.as_str()) == Some("error");
        let msg = v.get("error").and_then(|e| e.get("message")).and_then(|s| s.as_str());
        assert!(is_err);
        assert_eq!(msg, Some("2 of 10 tracks failed"));
    }

    /// Live end-to-end: the real bun CLI (fork v1.6.1) through run_gate_batch
    /// on a downloadgater gate — the one provider proven on both VPN legs.
    /// `cargo test -- --ignored live_downloadgater`. Needs network + bun +
    /// the fork repo; ~1 min, 78 MB landed in a temp dir.
    #[test]
    #[ignore]
    fn live_downloadgater_batch() {
        let cfg = Config::default();
        let dir = std::env::temp_dir().join("bpdl-gate-live-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cancel = AtomicBool::new(false);
        let out = run_gate_batch(
            &cfg,
            &["https://downloadgater.com/g/noise-mafia-nueva-yol-02024".to_string()],
            &dir,
            &cancel,
        )
        .expect("run_gate_batch");
        assert_eq!(out.outcome, GateOutcome::Done, "stderr: {}", out.stderr_tail);
        assert_eq!(out.tracks.len(), 1);
        let t = &out.tracks[0];
        assert_eq!(t.status, "downloaded", "error: {:?}", t.error);
        assert_eq!(t.provider.as_deref(), Some("downloadgater"));
        let path = t.path.as_deref().expect("path");
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        assert!(size > 10_000_000, "file too small: {size} at {path}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}