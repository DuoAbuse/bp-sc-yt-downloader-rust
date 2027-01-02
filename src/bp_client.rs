//! bp_client.rs — the lane/search side of `reference/bp_match.py`.
//!
//! Two Beatport lanes feed the gate with canonical `Row`s:
//!
//! * **Lane 2 "stream"** — the user's own Beatport Streaming account via
//!   `api.beatport.com/v4` (OAuth bearer). Token bundle at
//!   `%APPDATA%\bpdl\beatport-tokens.json` (seeded by the python project's
//!   `beatport_engine.py --login`, or copied across). Expiry is ensured at
//!   client build and on 401 (refresh + retry once). Search window 100 —
//!   the 2026-12-27 window-drift fix.
//! * **Lane 1 "pro"** — the beatport-downloader.com PRO demo; unauthenticated
//!   search is public, so the lane always resolves.
//!   `%APPDATA%\bpdl\beatport-pro-session.json` (`{"token": ..., "cookie": ...}`)
//!   only adds quota metering: the triple-send (Authorization + X-Session-
//!   Token + harvested `beatport_account_session` cookie).
//!
//! `search_candidates` is the §5.1 port: lane order per config, per-entry
//! cache keyed (credit, title-without-edit-groups), one bare-title retry on
//! title-recall miss (or duration miss), degraded-lane pool fallback, and
//! first-wins dedupe by id. `match_entry` adds the gate on top.
//!
//! Documented deviations from the python:
//! * Pro cookie-jar rotation is persisted only on the me() call —
//!   `ProClient::me` surfaces Set-Cookie (the search path still sends the
//!   harvested cookie as-is).
//! * No global rate bucket (`bucket` was the 2.2.8 fan-out knob; the Rust
//!   path is serial — per-client throttle only).
//! * `X-Client-Tab-Id` is derived from nanos^pid (32 hex) instead of uuid4.
//! * A non-LINK stream bundle sends the lane-2 User-Agent instead of
//!   requests' default python UA.
//! * `Row.title`/`label`/... are plain `String`s: the python's `None`
//!   placeholders become `""` (Option fields keep `None`).
//! * `track_from_result` parses `duration` immediately (py defers it to
//!   `pro_row`); `pro_row` stays as the lane/channel/source stamper.
//! * ensure_token's login branch (expired + credentials given) is the
//!   topbar sign-in flow (`bp_auth::login`); an expired token without a
//!   usable refresh degrades the lane with a note until sign-in.

#![allow(dead_code)] // reply-parity fields; the Rust side reads a subset
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::config::Config;
use crate::gate::{self, GateResult, DUR_NEAR, DUR_OK};
use crate::identity;
use crate::model::{Row, ScEntry};
use crate::net::{self, Http};

// --------------------------------------------------------------------------
// constants
// --------------------------------------------------------------------------

pub const API_BASE: &str = "https://api.beatport.com/v4";
pub const TOKEN_URL: &str = "https://api.beatport.com/v4/auth/o/token/";
pub const LOGIN_URL: &str = "https://api.beatport.com/v4/auth/login/";
pub const PRO_BASE: &str = "https://beatport-downloader.com";

/// 2026-12-27 window-drift fix: the account lane's /catalog/search/ caps
/// its relevance window at per_page; 100 is live-proven, the gate filters
/// the extra rows offline. Pro keeps the caller's width (25).
pub const STREAM_PER_PAGE: u32 = 100;
pub const PRO_PER_PAGE: u32 = 25;
pub const PRO_THROTTLE_S: f64 = 0.4;
pub const SESSION_COOKIE: &str = "beatport_account_session";

pub const STREAM_UA: &str =
    concat!("BeatportDownloaderGUI/", env!("CARGO_PKG_VERSION"), " (lane2 engine; Windows)");
const PRO_UA: &str =
    concat!("BeatportDownloaderGUI/", env!("CARGO_PKG_VERSION"), " (lane1 PRO engine; Windows)");
const LINK_UA_FALLBACK: &str = "libbeatport/v2.8.3";

// --------------------------------------------------------------------------
// paths — %APPDATA%\bpdl (the python keeps them next to the script)
// --------------------------------------------------------------------------

pub fn bpdl_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("bpdl")
}

pub fn token_file() -> PathBuf {
    bpdl_dir().join("beatport-tokens.json")
}

/// pyw persists the scraped client id beside the tokens; `bp_auth` writes
/// it after every successful scrape.
pub fn client_id_file() -> PathBuf {
    bpdl_dir().join("beatport-client-id.json")
}

pub fn session_file() -> PathBuf {
    bpdl_dir().join("beatport-pro-session.json")
}

pub fn link_token_file() -> PathBuf {
    bpdl_dir().join("beatport-tokens-link.json")
}

/// engine's LINK-first token read: beatport-tokens-link.json wins when
/// present, else beatport-tokens.json.
pub fn token_path() -> PathBuf {
    let link = link_token_file();
    if link.is_file() {
        link
    } else {
        token_file()
    }
}

/// pyw `_lane_stream_resolved`: either token file counts.
pub fn stream_token_present() -> bool {
    token_file().is_file() || link_token_file().is_file()
}

/// pe's session-file write (the pro-login harvest writes token + cookie;
/// the GUI's future pro sign-in rides the same shape).
#[allow(dead_code)] // test + future pro sign-in write path
pub fn save_session(token: &str, cookie: Option<&str>, path: &Path) -> Result<(), String> {
    let mut obj = Map::new();
    obj.insert("token".to_string(), Value::String(token.to_string()));
    obj.insert(
        "cookie".to_string(),
        Value::String(cookie.unwrap_or("").to_string()),
    );
    obj.insert("saved_at".to_string(), json!(unix_now()));
    save_json_file(path, &obj)
}

/// Merge a rotated cookie into the session file (token/tab_id/email kept);
/// `ProClient::me` surfaces the rotation the old header-less net surface
/// could not see.
pub fn save_session_cookie(cookie: &str, path: &Path) -> Result<(), String> {
    let mut obj: Map<String, Value> = fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    obj.insert("cookie".to_string(), json!(cookie));
    obj.insert("saved_at".to_string(), json!(unix_now()));
    save_json_file(path, &obj)
}

/// tmp + rename, same shape as TokenBundle::save.
fn save_json_file(path: &Path, obj: &Map<String, Value>) -> Result<(), String> {
    let tmp = format!("{}.tmp", path.display());
    let body = serde_json::to_string_pretty(obj).map_err(|e| e.to_string())?;
    fs::write(&tmp, body).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

// --------------------------------------------------------------------------
// time helpers
// --------------------------------------------------------------------------

pub fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Howard Hinnant's days_from_civil — days since 1970-01-01 (0.0 = epoch).
/// Only needed to parse the raw-LINK capture's ISO `captured_at`.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (m + 9) % 12; // [0, 11], March-based
    let doy = (153 * mp + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146097 + doe - 719468
}

/// py's `time.strptime(s, "%Y-%m-%dT%H:%M:%SZ")` + `calendar.timegm`:
/// strict-enough ISO-8601 UTC -> epoch seconds. Out-of-range fields are
/// the strptime ValueError the caller swallows (-> None).
fn parse_iso_utc(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.len() < 20 || &s[10..11] != "T" || &s[19..20] != "Z" {
        return None;
    }
    let num = |a: usize, n: usize| -> Option<i64> {
        std::str::from_utf8(&b[a..a + n]).ok()?.parse().ok()
    };
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, se) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(1..=12).contains(&mo)
        || !(1..=31).contains(&d)
        || h > 23
        || mi > 59
        || se > 59
    {
        return None;
    }
    Some(
        days_from_civil(y, mo, d) as f64 * 86400.0
            + h as f64 * 3600.0
            + mi as f64 * 60.0
            + se as f64,
    )
}

// --------------------------------------------------------------------------
// throttle — py's http_send(min_interval=...)
// --------------------------------------------------------------------------

pub struct Throttle {
    last: Mutex<Option<Instant>>,
    min: f64,
}

impl Throttle {
    pub fn new(min: f64) -> Self {
        Self {
            last: Mutex::new(None),
            min,
        }
    }

    /// Sleep the remainder of `min` since the previous wait, then stamp.
    pub fn wait(&self) {
        if self.min <= 0.0 {
            return;
        }
        let mut g = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = *g {
            let elapsed = t.elapsed().as_secs_f64();
            if elapsed < self.min {
                std::thread::sleep(Duration::from_secs_f64(self.min - elapsed));
            }
        }
        *g = Some(Instant::now());
    }
}

// --------------------------------------------------------------------------
// token bundle (lane 2)
// --------------------------------------------------------------------------

/// beatport_engine.py's token-cache bundle. `captured_at` is the raw LINK
/// capture's ISO-8601 UTC string (only the derivation path reads it).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TokenBundle {
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_at: Option<f64>,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub token_type: String,
    #[serde(default)]
    pub saved_at: f64,
    #[serde(default)]
    pub captured_at: Option<String>,
    #[serde(default)]
    pub expires_in: Option<f64>,
    #[serde(default)]
    pub link_device_id: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
}

impl TokenBundle {
    pub fn load(path: &Path) -> Option<Self> {
        let raw = fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// tmp + rename, like py's _save_token_file.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let tmp = format!("{}.tmp", path.display());
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&tmp, body).map_err(|e| e.to_string())?;
        fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn bearer(&self) -> String {
        let tt = if self.token_type.is_empty() {
            "Bearer"
        } else {
            self.token_type.as_str()
        };
        format!("{tt} {}", self.access_token)
    }

    /// py ensure_token: `expires_at` when present, else the raw-LINK
    /// derivation `captured_at + expires_in - 60`, else 0 (expired).
    pub fn effective_expiry(&self) -> f64 {
        if let Some(e) = self.expires_at {
            return e;
        }
        if let (Some(cap), Some(ei)) = (self.captured_at.as_deref(), self.expires_in)
            && let Some(epoch) = parse_iso_utc(cap)
        {
            return epoch + ei - 60.0;
        }
        0.0
    }
}

/// pe._load_session: the session file is a dict or {}; resolve_lanes reads
/// `token` + `cookie` out of it.
pub fn load_session(path: &Path) -> (Option<String>, Option<String>) {
    let pick = |k: &str| -> Option<String> {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| {
                v.get(k)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            })
    };
    (pick("token"), pick("cookie"))
}

// --------------------------------------------------------------------------
// refresh (lane 2)
// --------------------------------------------------------------------------

/// beatport_engine.refresh_token: POST the refresh grant, keep a rotated
/// refresh_token when the response carries one, re-stamp expires_at
/// (now + expires_in - 30) and save. LINK bundles add the device header +
/// the libbeatport UA.
pub fn refresh_bundle(http: &Http, bundle: &TokenBundle, path: &Path) -> Result<TokenBundle, String> {
    let rt = bundle
        .refresh_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "no refresh token in cache".to_string())?;
    let form: [(&str, &str); 3] = [
        ("grant_type", "refresh_token"),
        ("refresh_token", rt),
        ("client_id", bundle.client_id.as_str()),
    ];
    let mut hdrs: Vec<(&str, &str)> = Vec::new();
    if let Some(dev) = bundle.link_device_id.as_deref().filter(|s| !s.is_empty()) {
        hdrs.push(("X-LINK-DEVICE-ID", dev));
        hdrs.push((
            "User-Agent",
            bundle
                .user_agent
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(LINK_UA_FALLBACK),
        ));
    }
    let (status, body) = http
        .post_form(TOKEN_URL, &form, &hdrs)
        .map_err(|e| e.to_string())?;
    if status >= 400 {
        return Err(format!("refresh HTTP {status}: {}", detail_from_body(&body)));
    }
    let tok: Value = serde_json::from_str(&body)
        .map_err(|e| format!("refresh response without JSON: {e}"))?;
    let at = tok
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "refresh response without access_token".to_string())?;
    let ei = tok.get("expires_in").and_then(Value::as_f64).unwrap_or(600.0);
    let now = unix_now();
    let mut b = bundle.clone();
    b.access_token = at.to_string();
    if let Some(nrt) = tok.get("refresh_token").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        b.refresh_token = Some(nrt.to_string());
    }
    b.expires_at = Some(now + ei - 30.0);
    b.saved_at = now;
    b.save(path)?;
    Ok(b)
}

// --------------------------------------------------------------------------
// lane 2 client — api.beatport.com/v4
// --------------------------------------------------------------------------

pub struct StreamClient {
    bundle: TokenBundle,
    path: PathBuf,
    http: Http,
    throttle: Throttle,
}

// py beatport_engine @114/: http_send's retry stack (contract §4) - 429/5xx
// answers wait `RETRY_BASE_WAIT * 2^(attempt-1)` (2/4/8 s), raised by
// Retry-After when the server names one, de-synchronised by jitter, capped
// at RETRY_CAP_S. The lane's Throttle spaces requests; this stack rides
// out the bursts.
const RETRY_ATTEMPTS: u32 = 4;
const RETRY_BASE_WAIT: f64 = 2.0;
const RETRY_CAP_S: f64 = 60.0;

fn retryable_status(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504)
}

/// py `random.uniform(0, 0.8)` - one draw from [0, 0.8). Nanos-derived
/// (no rand crate); the jitter only needs to de-synchronize retries.
fn jitter08() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    ((nanos % 800_000_000) as f64) / 1_000_000_000.0
}

/// py http_send's wait for one retryable answer: base * 2^(attempt-1),
/// raised by Retry-After (max - it never lowers the ladder), + jitter,
/// capped at 60 s. An unparseable Retry-After (HTTP-date, garbage) is
/// ignored - py's float() raises inside the try and keeps the ladder.
fn backoff_wait(attempt: u32, hdrs: &[(String, String)]) -> f64 {
    let mut wait = RETRY_BASE_WAIT * 2f64.powi(attempt as i32 - 1);
    for (k, v) in hdrs {
        if k.eq_ignore_ascii_case("retry-after") {
            if let Ok(f) = v.trim().parse::<f64>() {
                wait = wait.max(f);
            }
            break;
        }
    }
    (wait + jitter08()).min(RETRY_CAP_S)
}

impl StreamClient {
    /// py ensure_token (no-credentials branch): load, derive expiry from
    /// the raw capture when needed, refresh when expired.
    pub fn ensure(path: &Path, throttle_s: f64) -> Result<Self, String> {
        let mut bundle = TokenBundle::load(path).ok_or_else(|| {
            format!(
                "no token cache at {} — sign in from the topbar (or beatport_engine.py --login USER PASS) to enable lane 2",
                path.display()
            )
        })?;
        if bundle.access_token.is_empty() {
            return Err(format!(
                "token cache at {} has no access_token",
                path.display()
            ));
        }
        if bundle.effective_expiry() <= unix_now() {
            bundle = refresh_bundle(&Http::new(), &bundle, path).map_err(|e| {
                format!("token expired and refresh failed; need password to re-login: {e}")
            })?;
        }
        Ok(Self {
            bundle,
            path: path.to_path_buf(),
            http: Http::new(),
            throttle: Throttle::new(throttle_s),
        })
    }

    /// py _api_headers: bearer + Accept; LINK bundles also carry the
    /// device header + libbeatport UA (proven 2026-12-26).
    fn api_headers(&self) -> Vec<(String, String)> {
        let mut h = vec![
            ("Authorization".to_string(), self.bundle.bearer()),
            ("Accept".to_string(), "application/json".to_string()),
        ];
        if let Some(dev) = self.bundle.link_device_id.as_deref().filter(|s| !s.is_empty()) {
            h.push(("X-LINK-DEVICE-ID".to_string(), dev.to_string()));
            h.push((
                "User-Agent".to_string(),
                self.bundle
                    .user_agent
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(LINK_UA_FALLBACK)
                    .to_string(),
            ));
        } else {
            h.push(("User-Agent".to_string(), STREAM_UA.to_string()));
        }
        h
    }

    /// py http_send @196: the GET with the 429/5xx retry stack. The last
    /// attempt's answer returns as-is - the caller's status handling takes
    /// over, exactly like py (a transport failure raises through).
    fn send_backed(&self, url: &str, refs: &[(&str, &str)]) -> Result<net::Resp, net::NetErr> {
        for attempt in 1..=RETRY_ATTEMPTS {
            let resp = self.http.request(&net::Req {
                method: "GET",
                url,
                body: None,
                content_type: None,
                headers: refs.to_vec(),
                cookie: None,
                no_follow: false,
            })?;
            if !retryable_status(resp.status) || attempt == RETRY_ATTEMPTS {
                return Ok(resp);
            }
            std::thread::sleep(std::time::Duration::from_secs_f64(backoff_wait(
                attempt,
                &resp.headers,
            )));
        }
        unreachable!("the loop returns on attempt {RETRY_ATTEMPTS}")
    }

    /// `send_backed` for the binary GET (image_bytes): same stack, same
    /// Retry-After read off the headers.
    fn get_bytes_backed(
        &self,
        url: &str,
        refs: &[(&str, &str)],
    ) -> Result<(u16, Vec<(String, String)>, Vec<u8>), net::NetErr> {
        for attempt in 1..=RETRY_ATTEMPTS {
            let (status, hdrs, body) = self.http.get_bytes_hdrs(url, refs)?;
            if !retryable_status(status) || attempt == RETRY_ATTEMPTS {
                return Ok((status, hdrs, body));
            }
            std::thread::sleep(std::time::Duration::from_secs_f64(backoff_wait(
                attempt, &hdrs,
            )));
        }
        unreachable!("the loop returns on attempt {RETRY_ATTEMPTS}")
    }

    /// py api_get: 401 + refresh_token -> refresh + retry once; >=400 ->
    /// error; empty body -> {}.
    fn api_get_retried(
        &mut self,
        path: &str,
        params: &[(&str, String)],
        retried_auth: bool,
    ) -> Result<Value, String> {
        self.throttle.wait();
        let qs: Vec<String> = params
            .iter()
            .map(|(k, v)| format!("{}={}", net::pct_encode(k), net::pct_encode(v)))
            .collect();
        let url = if qs.is_empty() {
            format!("{API_BASE}{path}")
        } else {
            format!("{API_BASE}{path}?{}", qs.join("&"))
        };
        let hdrs = self.api_headers();
        let refs: Vec<(&str, &str)> = hdrs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let resp = self.send_backed(&url, &refs).map_err(|e| e.to_string())?;
        let (status, body) = (resp.status, resp.body);
        if status == 401
            && !retried_auth
            && self
                .bundle
                .refresh_token
                .as_deref()
                .is_some_and(|s| !s.is_empty())
        {
            let nb = refresh_bundle(&self.http, &self.bundle, &self.path)
                .map_err(|e| format!("token expired and refresh failed: {e}"))?;
            self.bundle = nb;
            return self.api_get_retried(path, params, true);
        }
        if status >= 400 {
            return Err(format!("HTTP {status}: {}", detail_from_body(&body)));
        }
        if body.trim().is_empty() {
            return Ok(Value::Object(Map::new()));
        }
        serde_json::from_str(&body).map_err(|e| format!("bad JSON: {e}"))
    }

    /// py BeatportClient.search(q, type="tracks", page=1, per_page).
    pub fn search_rows(&mut self, q: &str, per_page: u32) -> Result<Vec<Value>, String> {
        let obj = self.api_get_retried(
            "/catalog/search/",
            &[
                ("q", q.to_string()),
                ("page", "1".to_string()),
                ("per_page", per_page.to_string()),
                ("type", "tracks".to_string()),
            ],
            false,
        )?;
        Ok(stream_extract(&obj))
    }

    // -- download-phase API (bpe BeatportClient 532-723) -------------------

    /// bpe `_bearer` 554-556: the Authorization value for LINK-mode calls.
    pub fn bearer(&self) -> String {
        self.bundle.bearer()
    }

    /// The UA the API calls carry (py _api_headers): the LINK bundle's own
    /// when it has one, else the stream default. bpe's `_fetch_to_file`
    /// retry headers ride the engine's UA the same way.
    pub fn ua(&self) -> String {
        if self
            .bundle
            .link_device_id
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        {
            self.bundle
                .user_agent
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(LINK_UA_FALLBACK)
                .to_string()
        } else {
            STREAM_UA.to_string()
        }
    }

    /// bpe `api_get` 568-585 with explicit params (the default empty-params
    /// call sites pass `&[]`).
    pub fn api_get(&mut self, path: &str, params: &[(&str, String)]) -> Result<Value, String> {
        self.api_get_retried(path, params, false)
    }

    /// bpe `track` 596-597.
    pub fn track(&mut self, tid: &str) -> Result<Value, String> {
        self.api_get(&format!("/catalog/tracks/{tid}/"), &[])
    }

    /// bpe `stream_info` 602-603.
    pub fn stream_info(&mut self, tid: &str) -> Result<Value, String> {
        self.api_get(&format!("/catalog/tracks/{tid}/stream/"), &[])
    }

    /// bpe `download_info` 599-600, with the status carried instead of
    /// collapsed: `resolve_download` 1148-1170 steps DOWN the quality ladder
    /// on 403/404/402/409. Same 401 -> refresh -> retry-once dance as
    /// api_get_retried; a transport failure rides as status 0 (py raises
    /// BPError there, which the ladder doesn't catch either).
    pub fn download_info(&mut self, tid: &str, quality: &str) -> Result<Value, ApiErr> {
        self.download_info_retried(tid, quality, false)
    }

    fn download_info_retried(
        &mut self,
        tid: &str,
        quality: &str,
        retried_auth: bool,
    ) -> Result<Value, ApiErr> {
        self.throttle.wait();
        let url = format!(
            "{API_BASE}/catalog/tracks/{tid}/download/?quality={}",
            net::pct_encode(quality)
        );
        let hdrs = self.api_headers();
        let refs: Vec<(&str, &str)> = hdrs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let resp = self
            .send_backed(&url, &refs)
            .map_err(|e| ApiErr {
                status: 0,
                detail: e.to_string(),
            })?;
        let (status, body) = (resp.status, resp.body);
        if status == 401
            && !retried_auth
            && self
                .bundle
                .refresh_token
                .as_deref()
                .is_some_and(|s| !s.is_empty())
        {
            let nb = refresh_bundle(&self.http, &self.bundle, &self.path).map_err(|e| ApiErr {
                status: 401,
                detail: format!("token expired and refresh failed: {e}"),
            })?;
            self.bundle = nb;
            return self.download_info_retried(tid, quality, true);
        }
        if status >= 400 {
            return Err(ApiErr {
                status,
                detail: detail_from_body(&body),
            });
        }
        if body.trim().is_empty() {
            return Ok(Value::Object(Map::new()));
        }
        serde_json::from_str(&body)
            .map_err(|e| ApiErr {
                status,
                detail: format!("bad JSON: {e}"),
            })
    }

    /// bpe `image_bytes` 707-722: url resolution via `image_url`, the Bearer
    /// attempt first and the bare attempt second (py's `hdrs or None`); only
    /// 200 + non-empty body counts, any other status falls through to None.
    /// py's http_send RAISES on transport failure -> Err here.
    pub fn image_bytes(&mut self, image: &Value, size: &str) -> Result<Option<Vec<u8>>, String> {
        let url = match image_url(image, size) {
            Some(u) => u,
            None => return Ok(None),
        };
        let bearer = self.bearer();
        for hdrs in [vec![("Authorization", bearer.as_str())], vec![]] {
            match self.get_bytes_backed(&url, &hdrs) {
                Ok((200, _, body)) if !body.is_empty() => return Ok(Some(body)),
                Ok(_) => {}
                Err(net::NetErr::Transport(e)) => return Err(e),
                Err(net::NetErr::Status(_, _)) => {}
            }
        }
        Ok(None)
    }
}

/// bpe `image_bytes` 707-722's url resolution: falsy -> None; dict -> the
/// uri/url/uuid or-chain; the resolved value must be a non-empty string
/// (py's isinstance check — a number is None, not str()'d); http* rides
/// as-is, a bare id formats into the geo-media template (py percent-encodes
/// nothing here).
fn image_url(image: &Value, size: &str) -> Option<String> {
    if !truthy(Some(image)) {
        return None;
    }
    let resolved: Option<&Value> = match image {
        Value::Object(_) => pick(&[gv(image, "uri"), gv(image, "url"), gv(image, "uuid")]),
        other => Some(other),
    };
    let id = resolved.and_then(|v| v.as_str()).filter(|s| !s.is_empty())?;
    Some(if id.starts_with("http") {
        id.to_string()
    } else {
        format!("https://geo-media.beatport.com/image_size/{size}/{id}.jpg")
    })
}

/// bpe `APIError` 136-142 minus the url: the download ladder only needs the
/// status (403/404/402/409 step down) and the body detail.
#[derive(Debug)]
pub struct ApiErr {
    pub status: u16,
    pub detail: String,
}

impl std::fmt::Display for ApiErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "HTTP {}: {}",
            self.status,
            if self.detail.is_empty() { "(no detail)" } else { &self.detail }
        )
    }
}

/// Live-proven 2026-12-27: /catalog/search/ nests rows under "tracks"
/// (type=tracks) or per-type keys; "results" kept as a shape fallback.
/// py's `or` chain: an empty "tracks" list falls through to "results".
fn stream_extract(obj: &Value) -> Vec<Value> {
    let arr = obj
        .get("tracks")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .or_else(|| {
            obj.get("results")
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty())
        })
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    arr.iter().filter(|v| v.is_object()).cloned().collect()
}

// --------------------------------------------------------------------------
// lane 1 client — beatport-downloader.com PRO demo
// --------------------------------------------------------------------------

/// pe.TAB_ID: one uuid4 per process. Derivation: nanos ^ pid through a
/// splitmix round, 32 hex chars.
fn tab_id() -> &'static str {
    static TAB: OnceLock<String> = OnceLock::new();
    TAB.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let a = nanos ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let b = a.wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ (nanos >> 32);
        format!("{a:016x}{b:016x}")
    })
}

pub struct ProClient {
    token: Option<String>,
    cookie: Option<String>,
    tab_id: String,
    http: Http,
    throttle: Throttle,
}

impl ProClient {
    pub fn new(token: Option<String>, cookie: Option<String>) -> Self {
        Self {
            token: token.filter(|s| !s.is_empty()),
            cookie: cookie.filter(|s| !s.is_empty()),
            tab_id: tab_id().to_string(),
            http: Http::new(),
            throttle: Throttle::new(PRO_THROTTLE_S),
        }
    }

    /// The session headers: json Content-Type/Accept + X-Client-Tab-Id +
    /// UA, plus the triple-send (Authorization + X-Session-Token) and the
    /// harvested cookie when a session file exists.
    pub fn headers(&self) -> Vec<(String, String)> {
        let mut hdrs: Vec<(String, String)> = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Accept".to_string(), "application/json".to_string()),
            ("X-Client-Tab-Id".to_string(), self.tab_id.clone()),
            ("User-Agent".to_string(), PRO_UA.to_string()),
        ];
        if let Some(tok) = self.token.as_deref() {
            hdrs.push(("Authorization".to_string(), format!("Bearer {tok}")));
            hdrs.push(("X-Session-Token".to_string(), tok.to_string()));
        }
        if let Some(c) = self.cookie.as_deref() {
            hdrs.push(("Cookie".to_string(), format!("{SESSION_COOKIE}={c}")));
        }
        hdrs
    }

    /// pe 551's per-attempt `throttle(client.throttle_min)` gate for the
    /// stream fetch: bp_download.rs calls this before every signed-stream
    /// GET attempt so they share the client's politeness window (the
    /// `throttle` field is private, hence the accessor).
    pub fn wait_throttle(&self) {
        self.throttle.wait();
    }

    /// pe me(): GET /api/account/me — the quota/plan source. Rides
    /// `Http::request` so a rotated Set-Cookie is visible; returns the
    /// parsed JSON plus the rotated cookie when the response set one.
    pub fn me(&self) -> Result<(Value, Option<String>), String> {
        self.throttle.wait();
        let url = format!("{PRO_BASE}/api/account/me");
        let hdrs = self.headers();
        let refs: Vec<(&str, &str)> = hdrs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let resp = self
            .http
            .request(&net::Req {
                method: "GET",
                url: &url,
                body: None,
                content_type: None,
                headers: refs,
                cookie: None,
                no_follow: false,
            })
            .map_err(|e| e.to_string())?;
        if resp.status >= 400 {
            return Err(format!("HTTP {}: {}", resp.status, detail_from_body(&resp.body)));
        }
        let obj: Value = if resp.body.trim().is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str(&resp.body).map_err(|e| format!("bad JSON: {e}"))?
        };
        Ok((obj, resp.cookie_value(SESSION_COOKIE)))
    }

    /// py ProClient.search -> GET /api/search, then _search_results.
    pub fn search(&self, q: &str, per_page: u32) -> Result<Vec<Value>, String> {
        self.throttle.wait();
        let url = format!(
            "{PRO_BASE}/api/search?q={}&type=tracks&page=1&per_page={}",
            net::pct_encode(q),
            per_page
        );
        let hdrs = self.headers();
        let refs: Vec<(&str, &str)> = hdrs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let (status, body) = self.http.get_raw(&url, &refs).map_err(|e| e.to_string())?;
        if status >= 400 {
            return Err(format!("HTTP {status}: {}", detail_from_body(&body)));
        }
        let obj: Value = if body.trim().is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str(&body).map_err(|e| format!("bad JSON: {e}"))?
        };
        Ok(pro_extract(&obj))
    }

    // -- download-phase PRO calls (pe ProClient 163-325) ---------------------

    /// pe `sign_download` 261-263 + its consumer's field extraction
    /// (`pro_download_track` 735-741): stream_url is required, format/job_id
    /// ride along when present. Non-2xx -> ProErr::Api with the body detail.
    pub fn sign_download(&self, tid: &str, fmt: &str, auto_fallback: bool) -> Result<Sign, ProErr> {
        self.throttle.wait();
        let url = format!("{PRO_BASE}/api/tracks/{tid}/sign-download");
        let body = py_dumps(&json!({"format": fmt, "auto_fallback": auto_fallback}));
        let hdrs = self.headers();
        let refs: Vec<(&str, &str)> = hdrs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let (status, text) = self
            .http
            .post_json(&url, &body, &refs)
            .map_err(|e| ProErr::Transport(e.to_string()))?;
        if status >= 400 {
            return Err(ProErr::Api {
                status,
                detail: detail_from_body(&text),
                url,
            });
        }
        let v: Value = serde_json::from_str(&text).map_err(|_| ProErr::Api {
            status: 200,
            detail: format!("sign-download reply is not JSON: {}", trunc200(&text)),
            url: url.clone(),
        })?;
        sign_from_json(&v, 200, &url)
    }

    /// pe `artwork_bytes` 275-286: the proxy GET; artist/title ride only when
    /// truthy (py omits the params otherwise). Any status >=400 ->
    /// ProErr::Api with the body detail; the bytes ride back otherwise.
    pub fn artwork_bytes(&self, url: &str, artist: &str, title: &str) -> Result<Vec<u8>, ProErr> {
        self.throttle.wait();
        let mut qs = format!("url={}", net::pct_encode(url));
        if !artist.is_empty() {
            qs.push_str(&format!("&artist={}", net::pct_encode(artist)));
        }
        if !title.is_empty() {
            qs.push_str(&format!("&title={}", net::pct_encode(title)));
        }
        let full = format!("{PRO_BASE}/api/artwork/proxy?{qs}");
        let hdrs = self.headers();
        let refs: Vec<(&str, &str)> = hdrs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let (status, body) = self
            .http
            .get_bytes(&full, &refs)
            .map_err(|e| ProErr::Transport(e.to_string()))?;
        if status >= 400 {
            return Err(ProErr::Api {
                status,
                detail: detail_from_body(&String::from_utf8_lossy(&body)),
                url: full,
            });
        }
        Ok(body)
    }

    /// pe `queue_add` 290-296: track_id is str(id or track_id or "") (a
    /// number stringifies), every key always in the body (py's json.dumps
    /// keeps the nulls).
    pub fn queue_add(&self, track: &Value, fmt: &str, quality: &str) -> Result<(), ProErr> {
        self.throttle.wait();
        let url = format!("{PRO_BASE}/api/queue/add");
        let raw = |k: &str| track.get(k).cloned().unwrap_or(Value::Null);
        let body = json!({
            "track_id": vstr(pick(&[gv(track, "id"), gv(track, "track_id")])),
            "title": raw("title"),
            "artist": raw("artist"),
            "label": raw("label"),
            "format": fmt,
            "quality": quality,
            "clear_completed": false,
        });
        self.post_empty(&url, &body)
    }

    /// pe `queue_control` 298-303: {"action": action} + job_id when truthy +
    /// the extra key/values.
    pub fn queue_control(
        &self,
        action: &str,
        job_id: &str,
        extra: &[(&str, &str)],
    ) -> Result<(), ProErr> {
        self.throttle.wait();
        let url = format!("{PRO_BASE}/api/queue/control");
        let mut map = Map::new();
        map.insert("action".to_string(), json!(action));
        if !job_id.is_empty() {
            map.insert("job_id".to_string(), json!(job_id));
        }
        for (k, v) in extra {
            map.insert((*k).to_string(), json!(*v));
        }
        self.post_empty(&url, &Value::Object(map))
    }

    /// The queue POSTs' shared tail: 2xx -> Ok(()), >=400 -> ProErr::Api with
    /// the body detail, transport -> ProErr::Transport.
    fn post_empty(&self, url: &str, body: &Value) -> Result<(), ProErr> {
        let hdrs = self.headers();
        let refs: Vec<(&str, &str)> = hdrs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let (status, text) = self
            .http
            .post_json(url, &py_dumps(body), &refs)
            .map_err(|e| ProErr::Transport(e.to_string()))?;
        if status >= 400 {
            return Err(ProErr::Api {
                status,
                detail: detail_from_body(&text),
                url: url.to_string(),
            });
        }
        Ok(())
    }
}

/// pe._search_results: the list itself, or the first list-valued
/// results/tracks/items key (an empty list still wins — py returns it).
fn pro_extract(obj: &Value) -> Vec<Value> {
    match obj {
        Value::Array(a) => a.clone(),
        Value::Object(m) => ["results", "tracks", "items"]
            .iter()
            .filter_map(|k| m.get(*k).and_then(Value::as_array))
            .next()
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// py _detail_from_body: a JSON detail/error/message/non_field_errors
/// field when the body is JSON (a list field yields `str(v[0])` — untruncated;
/// a dict with no known field falls back to `json.dumps(obj)[:200]`), else
/// the body `[:200]` (untrimmed). Key order is the engine's with
/// `error_description` kept as a superset (the OAuth exchange reports it).
/// The JSON dumps ride `py_dumps` for py's exact separators/escaping; a
/// str element inside a list renders py's `str()` (no quotes) while a
/// non-str element renders its JSON (py would use its repr — same text for
/// numbers, quotes differ for nested dicts, cosmetic).
pub fn detail_from_body(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(obj) = v.as_object() {
            for k in ["detail", "error", "error_description", "message", "non_field_errors"] {
                if let Some(val) = obj.get(k) {
                    match val {
                        Value::String(s) if !s.is_empty() => return s.clone(),
                        Value::Array(a) if !a.is_empty() => {
                            return match &a[0] {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                        }
                        _ => {}
                    }
                }
            }
            return trunc200(&py_dumps(&v));
        }
        return trunc200(&py_dumps(&v));
    }
    trunc200(body)
}

/// py's `json.dumps` default: `", "`/`": "` separators, ensure_ascii
/// (`\uXXXX` escapes incl. surrogate pairs for non-BMP).
fn py_dumps(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => py_json_string(s),
        Value::Array(a) => {
            let inner: Vec<String> = a.iter().map(py_dumps).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(m) => {
            let inner: Vec<String> = m
                .iter()
                .map(|(k, v)| format!("{}: {}", py_json_string(k), py_dumps(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

fn py_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        let n = c as u32;
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            _ if n < 0x20 => out.push_str(&format!("\\u{n:04x}")),
            c if n < 0x7f => out.push(c),
            _ if n <= 0xFFFF => out.push_str(&format!("\\u{n:04x}")),
            _ => {
                let p = n - 0x10000;
                out.push_str(&format!(
                    "\\u{:04x}\\u{:04x}",
                    0xD800 + (p >> 10),
                    0xDC00 + (p & 0x3FF)
                ));
            }
        }
    }
    out.push('"');
    out
}

fn trunc200(s: &str) -> String {
    if s.chars().count() > 200 {
        s.chars().take(200).collect()
    } else {
        s.to_string()
    }
}

// --------------------------------------------------------------------------
// download-phase errors + sign parsing (pe ProApiError 100-106)
// --------------------------------------------------------------------------

/// pe `ProApiError` 100-106 minus the obj: status + detail + the request
/// url. Transport failures (http_send raising) ride the other variant.
#[derive(Debug)]
pub enum ProErr {
    /// API answered with an error: status + detail + the request url.
    Api {
        status: u16,
        detail: String,
        url: String,
    },
    /// Socket/read failure (pe's http_send raise).
    Transport(String),
}

impl ProErr {
    pub fn status(&self) -> Option<u16> {
        match self {
            ProErr::Api { status, .. } => Some(*status),
            ProErr::Transport(_) => None,
        }
    }

    /// py ProApiError.detail (a transport error's message is its detail).
    pub fn detail(&self) -> &str {
        match self {
            ProErr::Api { detail, .. } => detail,
            ProErr::Transport(e) => e,
        }
    }
}

impl std::fmt::Display for ProErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProErr::Api { status, detail, .. } => write!(
                f,
                "HTTP {status}: {}",
                if detail.is_empty() { "(no detail)" } else { detail }
            ),
            ProErr::Transport(e) => write!(f, "{e}"),
        }
    }
}

/// pe `sign_download`'s reply, pre-extracted: pe 261-263 returns the raw obj
/// and `pro_download_track` 735-741 reads exactly these three fields. The
/// two notice fields ride for the downgrade-log tail (pe 770-773) and the
/// result dict's src.sign (pe 809-812); the pro lane (bp_download.rs)
/// consumes them.
#[derive(Debug)]
pub struct Sign {
    pub stream_url: String,
    pub format: Option<String>,
    pub job_id: Option<String>,
    /// pe result `src.sign.quality_downgraded` (the pro lane's outcome feed).
    pub quality_downgraded: Option<String>,
    /// pe result `src.sign.migration_notice` - the "  downgraded ... - %s"
    /// log tail at pe 770-773.
    pub migration_notice: Option<String>,
}

/// pe 735-741's extraction, seam-separated for tests: stream_url must be a
/// truthy string (the consumer errors with the body dump otherwise),
/// format/job_id come off as optional non-empty strings.
fn sign_from_json(v: &Value, status: u16, url: &str) -> Result<Sign, ProErr> {
    let fail = |detail: String| ProErr::Api {
        status,
        detail,
        url: url.to_string(),
    };
    let obj = match v.as_object() {
        Some(o) => o,
        None => {
            return Err(fail(format!(
                "sign-download returned a non-object: {}",
                py_dumps(v)
            )))
        }
    };
    let stream_url = vstr(obj.get("stream_url"));
    if stream_url.is_empty() {
        // pe 738-741: "sign-download (%s) returned no stream_url: %s" (dump [:200])
        return Err(fail(format!(
            "sign-download returned no stream_url: {}",
            trunc200(&py_dumps(v))
        )));
    }
    let opt = |k: &str| {
        obj.get(k)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    Ok(Sign {
        stream_url,
        format: opt("format"),
        job_id: opt("job_id"),
        quality_downgraded: opt("quality_downgraded"),
        migration_notice: opt("migration_notice"),
    })
}

// --------------------------------------------------------------------------
// lane resolution + order
// --------------------------------------------------------------------------

pub struct LaneClients {
    pub stream: Option<StreamClient>,
    pub pro: ProClient,
    /// Availability notes ("stream": "no token cache at ...").
    pub notes: Vec<(&'static str, String)>,
}

/// py resolve_lanes: lane 1 always resolves (public search; a session file
/// only adds quota metering). Lane 2 resolves when the token cache exists —
/// without it (or with a dead refresh) the stream lane is None and auto
/// falls back to lane 1, per §5.1.
pub fn resolve_lanes(cfg: &Config) -> LaneClients {
    let mut notes = Vec::new();
    let (tok, cookie) = load_session(&session_file());
    let pro = ProClient::new(tok, cookie);
    let tp = token_path();
    let stream = if tp.exists() {
        match StreamClient::ensure(&tp, cfg.bp_throttle_s) {
            Ok(c) => Some(c),
            Err(e) => {
                notes.push(("stream", e));
                None
            }
        }
    } else {
        notes.push((
            "stream",
            format!(
                "no token cache at {} — sign in from the topbar (or beatport_engine.py --login USER PASS) to enable lane 2",
                tp.display()
            ),
        ));
        None
    };
    LaneClients { stream, pro, notes }
}

/// py _LANE_ORDER (config spellings my_streaming/pro_demo mapped too).
pub fn lane_order(pref: &str) -> Vec<&'static str> {
    match pref {
        "stream" | "my_streaming" => vec!["stream"],
        "pro" | "pro_demo" => vec!["pro"],
        _ => vec!["stream", "pro"],
    }
}

/// py _LANE_PLAIN.get(pool, pool).
pub fn lane_plain(lane: &str) -> &str {
    match lane {
        "stream" => "My Streaming",
        "pro" => "PRO demo",
        other => other,
    }
}

// --------------------------------------------------------------------------
// lane pinning + status (pyw's topbar ghost line)
// --------------------------------------------------------------------------

/// pyw `_lane_effective`: the pin wins; auto resolves to stream when a
/// token bundle exists (either file), else pro.
pub fn lane_effective(lane: &str) -> &'static str {
    match lane {
        "my_streaming" => "stream",
        "pro_demo" => "pro",
        _ => {
            if stream_token_present() {
                "stream"
            } else {
                "pro"
            }
        }
    }
}

/// pyw `_lane_status`: the ghost line left of the sign-in pill. The PRO
/// text is the static demo-limit copy pyw shipped (the quota pill meters
/// the live numbers).
pub fn lane_status(lane: &str) -> String {
    match lane_effective(lane) {
        "stream" => "lane: My Streaming".to_string(),
        _ => "lane: PRO demo (10 FLACs + 50 AAC per 24 h)".to_string(),
    }
}

// --------------------------------------------------------------------------
// pro quota (pe.quota_view)
// --------------------------------------------------------------------------

/// pe.quota_view flattened: the /api/account/me fields the quota pill and
/// lane metering read. `Option` mirrors py's None (key absent or null);
/// `authenticated`/`used_today`/`flac_used_today` collapse None to the
/// pyw rendering defaults (false/0).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProQuota {
    pub authenticated: bool,
    pub plan: String,
    pub email: String,
    pub used_today: i64,
    pub remaining_today: Option<i64>,
    pub daily_limit: Option<i64>,
    pub flac_used_today: i64,
    pub flac_remaining_today: Option<i64>,
    pub flac_daily_limit: Option<i64>,
    pub bonus_daily: Option<i64>,
    pub bonus_hq: Option<i64>,
    pub bonus_ultra: Option<i64>,
    pub last_download_at: Option<String>,
    pub max_quality: Option<String>,
}

/// pe._plan_from_me: account plan_tier / plan / subscription.tier,
/// lower-cased; "demo" when none is a non-empty string.
pub fn plan_from_me(me: &Value) -> String {
    let acct = me.get("account").and_then(Value::as_object);
    let sub = acct
        .and_then(|a| a.get("subscription"))
        .and_then(Value::as_object);
    for v in [
        acct.and_then(|a| a.get("plan_tier")),
        acct.and_then(|a| a.get("plan")),
        sub.and_then(|s| s.get("tier")),
    ] {
        if let Some(s) = v.and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return s.to_lowercase();
        }
    }
    "demo".to_string()
}

/// pe._pick: for each key in order, the first non-null across (account,
/// subscription).
fn pick2<'a>(
    acct: Option<&'a Map<String, Value>>,
    sub: Option<&'a Map<String, Value>>,
    keys: &[&str],
) -> Option<&'a Value> {
    for k in keys {
        for m in [acct, sub] {
            if let Some(v) = m.and_then(|m| m.get(*k)).filter(|v| !v.is_null()) {
                return Some(v);
            }
        }
    }
    None
}

fn pick_i64(
    acct: Option<&Map<String, Value>>,
    sub: Option<&Map<String, Value>>,
    keys: &[&str],
) -> Option<i64> {
    pick2(acct, sub, keys).and_then(Value::as_i64)
}

fn pick_str(
    acct: Option<&Map<String, Value>>,
    sub: Option<&Map<String, Value>>,
    keys: &[&str],
) -> Option<String> {
    pick2(acct, sub, keys)
        .and_then(Value::as_str)
        .map(String::from)
}

/// pe.quota_view: the flatten the topbar quota pill renders.
pub fn quota_view(me: &Value) -> ProQuota {
    let acct = me.get("account").and_then(Value::as_object);
    let sub = acct
        .and_then(|a| a.get("subscription"))
        .and_then(Value::as_object);
    ProQuota {
        authenticated: me
            .get("authenticated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        plan: plan_from_me(me),
        email: acct
            .and_then(|a| a.get("email"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        used_today: pick_i64(acct, sub, &["downloads_today", "used_today"]).unwrap_or(0),
        remaining_today: pick_i64(acct, sub, &["remaining_today"]),
        daily_limit: pick_i64(acct, sub, &["daily_limit"]),
        flac_used_today: pick_i64(acct, sub, &["flac_downloads_today", "free_flac_used_today"])
            .unwrap_or(0),
        flac_remaining_today: pick_i64(acct, sub, &["free_flac_remaining_today"]),
        flac_daily_limit: pick_i64(acct, sub, &["free_flac_daily_limit"]),
        bonus_daily: pick_i64(acct, sub, &["bonus_daily_downloads"]),
        bonus_hq: pick_i64(acct, sub, &["bonus_hq_downloads"]),
        bonus_ultra: pick_i64(acct, sub, &["bonus_ultra_downloads"]),
        last_download_at: pick_str(acct, sub, &["last_download_at"]),
        max_quality: pick_str(acct, sub, &["max_quality"]),
    }
}

// --------------------------------------------------------------------------
// row builders
// --------------------------------------------------------------------------

/// py truthiness on a JSON value: None/Null/""/0/[]/{} are falsy.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_none_or(|x| x != 0.0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// py str(x) for the `or`-chain stringifiers; None/Null -> "".
fn vstr(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// The python `a or b or c or ...` chain: first truthy value, else None.
fn pick<'a>(vals: &[Option<&'a Value>]) -> Option<&'a Value> {
    vals.iter().filter_map(|v| *v).find(|v| truthy(Some(*v)))
}

/// py _dict_name: {"name": "..."} -> the name; None -> default ""; else str(v).
fn dict_name(v: Option<&Value>) -> String {
    match v {
        Some(Value::Object(o)) => vstr(o.get("name")),
        None => String::new(),
        Some(other) => vstr(Some(other)),
    }
}

/// Null-filtered get (json null reads as py None).
fn gv<'a>(r: &'a Value, k: &str) -> Option<&'a Value> {
    r.get(k).filter(|v| !v.is_null())
}

/// artists [{name}] / ["str"] / "str" -> the joined credit line.
fn artist_names(r: &Value) -> Vec<String> {
    match gv(r, "artists") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|e| match e {
                Value::Object(o) if truthy(o.get("name")) => vstr(o.get("name")),
                other if truthy(Some(other)) => vstr(Some(other)),
                _ => String::new(),
            })
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

/// bp_match.lane2_row: v4 /catalog/search/ row -> canonical row. Shapes
/// proven live by the 2026-12-27 lane-2 bootstrap: name+mix_name,
/// artists[{name}], genre{name}, release{name, label{name}}, length "4:09"
/// / length_ms 249000 (no "duration" key!), key as a camelot dict
/// {camelot_number, camelot_letter}, isrc, sample_url preview (the "url"
/// key is the API endpoint, not a preview), image{uri} artwork,
/// publish_date.
pub fn lane2_row(r: &Value) -> Row {
    let r = if r.is_object() { r } else { &Value::Null };
    let rel_raw = gv(r, "release");
    let rel = rel_raw.filter(|v| v.is_object()).cloned().unwrap_or(Value::Null);
    let mut album = vstr(gv(&rel, "name"));
    if album.is_empty() && let Some(Value::String(s)) = rel_raw {
        album = s.clone();
    }
    let names = artist_names(r);
    let artist = {
        let a = vstr(gv(r, "artist"));
        let a = a.trim().to_string();
        if a.is_empty() {
            names.join(", ")
        } else {
            a
        }
    };
    let date = vstr(pick(&[
        gv(&rel, "date"),
        gv(r, "publish_date"),
        gv(r, "release_date"),
    ]));
    // duration: "length" string first, then a "duration" key (legacy
    // shape), then length_ms (milliseconds) as a last resort.
    let dur_raw_v = pick(&[gv(r, "length"), gv(r, "duration")]);
    let mut dur = gate::parse_duration(dur_raw_v);
    if dur.is_none() && truthy(gv(r, "length_ms")) {
        let ms = gv(r, "length_ms").and_then(|v| {
            v.as_i64()
                .map(|n| n as f64)
                .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
        });
        dur = ms.map(|ms| (ms / 1000.0 * 10.0).round() / 10.0);
    }
    // py L363: dur_raw stays the raw value; only the length_ms fallback
    // stringifies into duration_raw.
    let duration_raw = dur_raw_v
        .map(|v| vstr(Some(v)))
        .or_else(|| {
            let ms = vstr(gv(r, "length_ms"));
            if ms.is_empty() {
                None
            } else {
                Some(ms)
            }
        });
    // key: camelot dict {"camelot_number": 11, "camelot_letter": "A"} -> "11A"
    let key = match gv(r, "key") {
        Some(v) if v.is_object() => {
            let num = gv(v, "camelot_number");
            let let_ = gv(v, "camelot_letter");
            if num.is_some() && truthy(let_) {
                format!("{}{}", vstr(num), vstr(let_))
            } else {
                dict_name(Some(v))
            }
        }
        other => dict_name(other),
    };
    let art = pick(&[gv(r, "image"), gv(r, "artwork")]);
    let art_url = match art {
        Some(Value::Object(o)) => vstr(pick(&[
            o.get("uri"),
            o.get("dynamic_uri"),
            o.get("480x480"),
            o.get("url"),
        ])),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    // preview: sample_url or preview_url or (str(url or "") or None)
    let preview_url = pick(&[gv(r, "sample_url"), gv(r, "preview_url")])
        .map(|v| vstr(Some(v)))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let u = vstr(gv(r, "url"));
            if u.is_empty() {
                None
            } else {
                Some(u)
            }
        });
    Row {
        id: Some(vstr(pick(&[gv(r, "id"), gv(r, "track_id")]))),
        title: vstr(pick(&[gv(r, "name"), gv(r, "title")])),
        mix_name: vstr(gv(r, "mix_name")),
        artist: artist.clone(),
        label: dict_name(gv(&rel, "label")),
        album,
        genre: dict_name(gv(r, "genre")),
        bpm: gv(r, "bpm").and_then(Value::as_f64),
        key,
        isrc: gv(r, "isrc")
            .map(|v| vstr(Some(v)))
            .filter(|s| !s.is_empty()),
        year: date.chars().take(4).collect(),
        duration: dur,
        duration_raw,
        preview_url,
        stream_url: gv(r, "stream_url")
            .map(|v| vstr(Some(v)))
            .filter(|s| !s.is_empty()),
        artwork_url: if art_url.is_empty() {
            None
        } else {
            Some(art_url)
        },
        source: {
            let s = vstr(gv(r, "source"));
            if s.is_empty() {
                "beatport".to_string()
            } else {
                s
            }
        },
        lane: "stream".to_string(),
        channel: artist, // yt_match_candidate reads channel/uploader
    }
}

/// pro_engine.track_from_result: normalize a /api/search row (alias soup,
/// spec §3.2). The python's raw `or` chains can yield None — the Rust Row
/// keeps String fields (None -> "") and Option fields where py could carry
/// a non-string.
pub fn track_from_result(r: &Value) -> Row {
    let r = if r.is_object() { r } else { &Value::Null };
    let tid = pick(&[gv(r, "id"), gv(r, "track_id"), gv(r, "canonical_id")]);
    let aname = match gv(r, "artists") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|e| match e {
                Value::Object(o) if truthy(o.get("name")) => vstr(o.get("name")),
                other if truthy(Some(other)) => vstr(Some(other)),
                _ => String::new(),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        _ => vstr(pick(&[gv(r, "artist"), gv(r, "primary_artist")])),
    };
    let dur_raw = pick(&[gv(r, "duration"), gv(r, "duration_str")]).map(|v| vstr(Some(v)));
    Row {
        id: tid.map(|v| vstr(Some(v))),
        title: vstr(pick(&[
            gv(r, "title"),
            gv(r, "name"),
            gv(r, "track_name"),
            gv(r, "full_title"),
        ])),
        mix_name: vstr(gv(r, "mix_name")),
        artist: aname.clone(),
        label: vstr(gv(r, "label")),
        album: vstr(pick(&[gv(r, "release"), gv(r, "release_name"), gv(r, "album")])),
        genre: vstr(gv(r, "genre")),
        bpm: gv(r, "bpm").and_then(Value::as_f64),
        key: vstr(pick(&[gv(r, "key"), gv(r, "key_camelot"), gv(r, "track_key")])),
        isrc: vstr(gv(r, "isrc")).parse_opt(),
        year: vstr(pick(&[gv(r, "release_date"), gv(r, "publish_date")]))
            .chars()
            .take(4)
            .collect(),
        duration: dur_raw.as_deref().and_then(gate::parse_duration_s),
        duration_raw: dur_raw.filter(|s| !s.is_empty()),
        preview_url: vstr(pick(&[gv(r, "preview_url"), gv(r, "sample_url")]))
            .parse_opt(),
        stream_url: vstr(gv(r, "stream_url")).parse_opt(),
        artwork_url: vstr(pick(&[
            gv(r, "artwork_url"),
            gv(r, "image_url"),
            gv(r, "art_url"),
        ]))
        .parse_opt(),
        source: vstr(pick(&[gv(r, "source"), gv(r, "audio_source")])),
        lane: "pro".to_string(),
        channel: aname,
    }
}

/// bp_match.pro_row: the engine row with duration parsed and lane/channel
/// stamped. (track_from_result already parses; the stamp is the point.)
pub fn pro_row(r: &Value) -> Row {
    let mut row = track_from_result(r);
    row.lane = "pro".to_string();
    row.channel = row.artist.clone();
    if row.source.is_empty() {
        row.source = "beatport".to_string();
    }
    row
}

trait ParseOpt {
    fn parse_opt(self) -> Option<String>;
}

impl ParseOpt for String {
    fn parse_opt(self) -> Option<String> {
        if self.is_empty() {
            None
        } else {
            Some(self)
        }
    }
}

// --------------------------------------------------------------------------
// dedupe / recall / retry
// --------------------------------------------------------------------------

/// py _dedupe: first-wins by truthy id; id-less rows survive (they still
/// gate).
pub fn dedupe(rows: &[Row]) -> Vec<Row> {
    let mut out = Vec::with_capacity(rows.len());
    let mut seen: HashSet<String> = HashSet::new();
    for r in rows {
        let rid = r.id.as_deref().filter(|s| !s.is_empty());
        if let Some(id) = rid && !seen.insert(id.to_string()) {
            continue;
        }
        out.push(r.clone());
    }
    out
}

/// py _title_recall: True when at least one row's title (or mix) shares a
/// token with the entry's title core. Zero recall = the backend answered on
/// artist/other tokens only — the degraded-index case of 2026-12-27.
/// NB: plain intersection (any token), NOT identity::tokens_in (all-of).
fn title_recall(entry: &ScEntry, rows: &[Row]) -> bool {
    let (_cr, title) = gate::split_credit(&gate::clean_entry_title(entry));
    let want: BTreeSet<String> = identity::norm_title(&title)
        .split_whitespace()
        .map(|s| s.to_string())
        .collect();
    if want.is_empty() {
        return true;
    }
    for r in rows {
        let hay_src = format!("{} {}", r.title, r.mix_name);
        let hay: BTreeSet<String> = identity::norm_title(&hay_src)
            .split_whitespace()
            .map(|s| s.to_string())
            .collect();
        if want.iter().any(|t| hay.contains(t)) {
            return true;
        }
    }
    false
}

/// py _title_only_query: the entry's title core without the credit AND
/// without edit-only groups — the retry query when the full "credit +
/// title" query misses on title recall.
pub fn title_only_query(entry: &ScEntry) -> String {
    let (_cr, title) = gate::split_credit(&gate::clean_entry_title(entry));
    identity::drop_edit_only_groups(&title)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// py _needs_retry: title-recall miss, or (when the entry carries a
/// duration) no answer within DUR_OK of it. The second half catches the
/// degraded response that DOES contain a same-titled wrong variant.
/// Returns (needs_retry, the DUR_NEAR reason the pool log would cite).
pub fn needs_retry(entry: &ScEntry, rows: &[Row], sc_dur: Option<f64>) -> (bool, Option<f64>) {
    if !title_recall(entry, rows) {
        return (true, None);
    }
    if let Some(sd) = sc_dur && !rows.is_empty() {
        let near = rows.iter().any(|r| {
            r.duration.is_some_and(|d| (d - sd).abs() <= DUR_OK)
        });
        // pyw 515 returns the bare bool; the reason rides only with a
        // retry (a near answer cites nothing).
        return if near { (false, None) } else { (true, Some(DUR_NEAR)) };
    }
    (false, None)
}

// --------------------------------------------------------------------------
// search_candidates + match_entry
// --------------------------------------------------------------------------

/// Caller-owned, session-lifetime cache (F3 passes one across the whole
/// plan): (credit, title-without-edit-groups) -> (lane_used, rows).
#[derive(Default)]
pub struct BpCache {
    map: HashMap<(String, String), (Option<String>, Vec<Row>)>,
}

impl BpCache {
    pub fn new() -> Self {
        Self::default()
    }
    /// Cache introspection for the planbar's "N searches cached" chip.
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

fn fetch_lane(name: &str, lanes: &mut LaneClients, q: &str) -> Result<Vec<Row>, String> {
    match name {
        "stream" => match lanes.stream.as_mut() {
            None => Ok(Vec::new()),
            Some(sc) => Ok(sc
                .search_rows(q, STREAM_PER_PAGE)?
                .iter()
                .filter(|v| v.is_object())
                .map(lane2_row)
                .collect()),
        },
        _ => Ok(lanes.pro.search(q, PRO_PER_PAGE)?.iter().map(pro_row).collect()),
    }
}

/// py search_candidates: (lane_used|None, rows) for one entry.
///
/// Lane 2 preferred, lane 1 fallback (§5.1); a lane that raises (dead
/// token, 429, CF) is logged and the next lane tried. A lane whose answers
/// share no title token with the entry — or none within DUR_OK of its
/// duration — gets one bare-title retry; the retry's rows merge behind the
/// first answers, deduped by id. A lane that STILL misses after its retry
/// no longer wins on a non-empty answer alone: its rows are kept as a
/// fallback pool and the next lane gets its chance; the pool is returned
/// only if every lane misses or empties.
pub fn search_candidates(
    cfg: &Config,
    entry: &ScEntry,
    cache: &mut BpCache,
    log: &mut Option<&mut dyn FnMut(&str)>,
) -> (Option<String>, Vec<Row>) {
    let q = gate::build_query(entry);
    if q.is_empty() {
        return (None, Vec::new());
    }
    let key = gate::cache_key(entry);
    if let Some(hit) = cache.map.get(&key) {
        return (hit.0.clone(), hit.1.clone());
    }
    let mut lanes = resolve_lanes(cfg);
    if let Some(l) = log.as_mut() {
        for (lane, note) in &lanes.notes {
            l(&format!("bp_match: lane {lane}: {note}"));
        }
    }
    let sc_dur = entry.duration;
    let mut used: Option<String> = None;
    let mut rows: Vec<Row> = Vec::new();
    let mut pool: Option<(&'static str, Vec<Row>)> = None;
    for name in lane_order(&cfg.lane) {
        let have = match name {
            "stream" => lanes.stream.is_some(),
            _ => true,
        };
        if !have {
            continue;
        }
        let mut lane_rows = match fetch_lane(name, &mut lanes, &q) {
            Ok(v) => dedupe(&v),
            Err(e) => {
                if let Some(l) = log.as_mut() {
                    l(&format!("bp_match: lane {name} search failed ({e})"));
                }
                Vec::new()
            }
        };
        if lane_rows.is_empty() {
            continue;
        }
        let q2 = title_only_query(entry);
        if !q2.is_empty() && q2 != q && needs_retry(entry, &lane_rows, sc_dur).0 {
            if let Some(l) = log.as_mut() {
                l(&format!("bp_match: lane {name} recall miss on \"{q}\" - retrying \"{q2}\""));
            }
            // py wraps main + retry in ONE try: a retry failure discards
            // the main rows too.
            match fetch_lane(name, &mut lanes, &q2) {
                Ok(v) => {
                    let v2 = dedupe(&v);
                    let ids: HashSet<Option<String>> =
                        lane_rows.iter().map(|r| r.id.clone()).collect();
                    lane_rows.extend(
                        v2.into_iter()
                            .filter(|r| !ids.contains(&r.id)),
                    );
                }
                Err(e) => {
                    if let Some(l) = log.as_mut() {
                        l(&format!("bp_match: lane {name} search failed ({e})"));
                    }
                    lane_rows = Vec::new();
                }
            }
        }
        if lane_rows.is_empty() {
            continue;
        }
        if !needs_retry(entry, &lane_rows, sc_dur).0 {
            used = Some(name.to_string());
            rows = lane_rows;
            break;
        }
        // degraded but non-empty: remember the first such lane's rows and
        // let the next lane try to answer properly
        if pool.is_none() {
            pool = Some((name, lane_rows.clone()));
        }
    }
    if used.is_none() && let Some((pname, prows)) = pool {
        if let Some(l) = log.as_mut() {
            l(&format!(
                "bp_match: no search recalled the title — keeping {} best-effort results ({}) for the gate to judge",
                prows.len(),
                lane_plain(pname)
            ));
        }
        used = Some(pname.to_string());
        rows = prows;
    }
    cache.map.insert(key, (used.clone(), rows.clone()));
    (used, rows)
}

const EMPTY_SEARCH_RETRY_MS: u64 = 2000;

/// The 2027-01-02 flap class: the engine answered 0 rows for every one of
/// 14 consecutive searches while it flapped under the plan's burst of 22,
/// then the identical queries returned rows minutes later — an empty answer
/// was a sick engine, never a verdict. One retry with backoff when the
/// search came back empty, evicting the cached empty first (the retry
/// would otherwise read it straight back); the empty-query short-circuit
/// never retries.
fn search_with_one_retry(
    entry: &ScEntry,
    cache: &mut BpCache,
    backoff: Duration,
    // log travels as &mut Option (not a deref'd reborrow): an HRTB
    // application unifies the object bound rigidly and drags the whole
    // parameter lifetime into the borrow; passed this way each attempt
    // call reborrows only for itself and forwards it straight into
    // search_candidates.
    mut attempt: impl FnMut(
        &mut BpCache,
        &mut Option<&mut dyn FnMut(&str)>,
    ) -> (Option<String>, Vec<Row>),
    log: &mut Option<&mut dyn FnMut(&str)>,
) -> (Option<String>, Vec<Row>) {
    let (used, rows) = attempt(cache, log);
    if !rows.is_empty() || gate::build_query(entry).is_empty() {
        return (used, rows);
    }
    cache.map.remove(&gate::cache_key(entry));
    if let Some(l) = log.as_mut() {
        l(&format!(
            "bp_match: empty search - one retry after {} ms backoff",
            backoff.as_millis()
        ));
    }
    std::thread::sleep(backoff);
    attempt(cache, log)
}

/// py match_bp: search + gate in one call; stamps lane/query/candidate
/// count onto the gate result.
pub fn match_entry(
    cfg: &Config,
    entry: &ScEntry,
    cache: &mut BpCache,
    mut log: Option<&mut dyn FnMut(&str)>,
) -> GateResult {
    let q = gate::build_query(entry);
    let (used, rows) = search_with_one_retry(
        entry,
        cache,
        Duration::from_millis(EMPTY_SEARCH_RETRY_MS),
        |c, l| search_candidates(cfg, entry, c, l),
        &mut log,
    );
    let mut res = gate::gate(entry, &rows, entry.duration);
    res.lane = used;
    res.query = q;
    res.n_candidates = rows.len();
    res
}

// --------------------------------------------------------------------------
// tests
// --------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn http_send_backoff_math() {
        let none: Vec<(String, String)> = Vec::new();
        // base ladder: 2/4/8 s (+ up to 0.8 jitter)
        for (attempt, base) in [(1u32, 2.0f64), (2, 4.0), (3, 8.0)] {
            let w = backoff_wait(attempt, &none);
            assert!(w >= base && w < base + 0.8 + 1e-9, "attempt {attempt}: {w}");
        }
        // Retry-After raises (max), never lowers
        let ra30 = vec![("Retry-After".to_string(), "30".to_string())];
        assert!(backoff_wait(1, &ra30) >= 30.0);
        let ra1 = vec![("retry-after".to_string(), "1".to_string())];
        let w = backoff_wait(3, &ra1);
        assert!(w >= 8.0 && w < 8.8 + 1e-9);
        // unparseable (HTTP-date / garbage) ignored - the ladder stands
        let bad = vec![("Retry-After".to_string(), "Wed, 21 Oct 2026 07:28:00 GMT".to_string())];
        let w = backoff_wait(2, &bad);
        assert!(w >= 4.0 && w < 4.8 + 1e-9);
        // cap: a huge Retry-After still sleeps <= 60 s
        let ra999 = vec![("Retry-After".to_string(), "999".to_string())];
        assert!(backoff_wait(3, &ra999) <= RETRY_CAP_S);
    }

    #[test]
    fn retryable_statuses() {
        for s in [429u16, 500, 502, 503, 504] {
            assert!(retryable_status(s), "{s} must retry");
        }
        for s in [200u16, 301, 400, 401, 403, 404, 418, 501] {
            assert!(!retryable_status(s), "{s} must not retry");
        }
    }

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bpdl_rs_test_{name}_{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn entry(title: &str, artist: &str, author: &str, dur: Option<f64>) -> ScEntry {
        ScEntry {
            title: title.to_string(),
            artist: artist.to_string(),
            author: author.to_string(),
            duration: dur,
            ..Default::default()
        }
    }

    // -- value helpers --------------------------------------------------

    #[test]
    fn truthy_and_vstr() {
        assert!(!truthy(None));
        assert!(!truthy(Some(&Value::Null)));
        assert!(!truthy(Some(&json!(""))));
        assert!(!truthy(Some(&json!(0))));
        assert!(!truthy(Some(&json!([]))));
        assert!(!truthy(Some(&json!({}))));
        assert!(truthy(Some(&json!("x"))));
        assert!(truthy(Some(&json!(0.5))));
        assert!(truthy(Some(&json!([1]))));
        assert_eq!(vstr(None), "");
        assert_eq!(vstr(Some(&Value::Null)), "");
        assert_eq!(vstr(Some(&json!("4:09"))), "4:09");
        assert_eq!(vstr(Some(&json!(249000))), "249000");
        assert_eq!(vstr(Some(&json!(11))), "11");
        assert_eq!(
            pick(&[gv(&json!({"a": ""}), "a"), gv(&json!({"b": 2}), "b")]),
            Some(&json!(2))
        );
    }

    #[test]
    fn dict_name_cases() {
        assert_eq!(dict_name(Some(&json!({"name": "Spinnin' Records"}))), "Spinnin' Records");
        assert_eq!(dict_name(Some(&json!({"name": ""}))), "");
        assert_eq!(dict_name(None), "");
        assert_eq!(dict_name(Some(&json!("bare"))), "bare");
    }

    #[test]
    fn iso_and_civil_days() {
        // 1970-01-01 and 2000-01-01 anchors
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 1, 1), 10957);
        assert_eq!(parse_iso_utc("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(
            parse_iso_utc("2000-01-01T00:00:00Z"),
            Some(946684800.0) // days_from_civil(2000,1,1) * 86400
        );
        // leap day
        assert_eq!(days_from_civil(2024, 2, 29) + 1, days_from_civil(2024, 3, 1));
        assert_eq!(
            parse_iso_utc("2024-01-01T00:00:00Z"),
            Some(days_from_civil(2024, 1, 1) as f64 * 86400.0)
        );
        // bad shapes -> None (the strptime ValueError the py caller swallows)
        assert_eq!(parse_iso_utc("nope"), None);
        assert_eq!(parse_iso_utc("2024-13-01T00:00:00Z"), None);
        assert_eq!(parse_iso_utc("2024-01-01 00:00:00Z"), None);
    }

    // -- lane2_row -------------------------------------------------------

    #[test]
    fn lane2_row_full_v4_shape() {
        let r = json!({
            "id": 12345,
            "name": "Set It Off",
            "mix_name": "",
            "artists": [{"name": "Freddy"}, {"name": "Marty"}],
            "genre": {"name": "Techno (Peak Time / Driving)"},
            "release": {
                "name": "Set It Off EP",
                "label": {"name": "Spinnin' Records"},
                "date": "2024-05-10T00:00:00.000Z"
            },
            "length": "4:09",
            "key": {"camelot_number": 11, "camelot_letter": "A"},
            "isrc": "NLZ682400123",
            "bpm": 140.0,
            "artwork": {"uri": "https://a.example/art.jpg"},
            "sample_url": "https://p.example/clip.mp3",
            "publish_date": "2024-05-01T00:00:00.000Z",
            "url": "https://beatport.com/track/set-it-off/12345",
            "stream_url": "https://s.example/x.m4a"
        });
        let row = lane2_row(&r);
        assert_eq!(row.id.as_deref(), Some("12345"));
        assert_eq!(row.title, "Set It Off");
        assert_eq!(row.artist, "Freddy, Marty");
        assert_eq!(row.channel, "Freddy, Marty");
        assert_eq!(row.label, "Spinnin' Records");
        assert_eq!(row.album, "Set It Off EP");
        assert_eq!(row.genre, "Techno (Peak Time / Driving)");
        assert_eq!(row.key, "11A");
        assert_eq!(row.isrc.as_deref(), Some("NLZ682400123"));
        assert_eq!(row.bpm, Some(140.0));
        assert_eq!(row.year, "2024");
        assert_eq!(row.duration, Some(249.0));
        assert_eq!(row.duration_raw.as_deref(), Some("4:09"));
        assert_eq!(row.preview_url.as_deref(), Some("https://p.example/clip.mp3"));
        assert_eq!(row.stream_url.as_deref(), Some("https://s.example/x.m4a"));
        assert_eq!(row.artwork_url.as_deref(), Some("https://a.example/art.jpg"));
        assert_eq!(row.source, "beatport");
        assert_eq!(row.lane, "stream");
    }

    #[test]
    fn lane2_row_fallbacks() {
        let r = json!({
            "track_id": 777,
            "title": "Fallback",
            "artists": "Solo",
            "release": "Rel Str",
            "length_ms": 249500,
            "key": {"camelot_number": 8},
            "image": "https://img/direct.jpg",
            "preview_url": "https://prev/x.mp3"
        });
        let row = lane2_row(&r);
        assert_eq!(row.id.as_deref(), Some("777"));
        assert_eq!(row.title, "Fallback");
        assert_eq!(row.artist, "Solo");
        assert_eq!(row.album, "Rel Str");
        assert_eq!(row.duration, Some(249.5));
        assert_eq!(row.duration_raw.as_deref(), Some("249500"));
        assert_eq!(row.key, ""); // camelot dict without a letter -> _dict_name
        assert_eq!(row.artwork_url.as_deref(), Some("https://img/direct.jpg"));
        assert_eq!(row.preview_url.as_deref(), Some("https://prev/x.mp3"));
        assert_eq!(row.year, "");
    }

    #[test]
    fn lane2_row_url_preview_fallback_and_key_letter() {
        // "url" is the API endpoint, not a preview - but py still uses it
        // as the last preview fallback.
        let r = json!({"id": 1, "name": "T", "url": "https://bp/api/x", "key": {"camelot_number": 3, "camelot_letter": "B"}});
        let row = lane2_row(&r);
        assert_eq!(row.preview_url.as_deref(), Some("https://bp/api/x"));
        assert_eq!(row.key, "3B");
    }

    // -- track_from_result / pro_row -------------------------------------

    #[test]
    fn pro_row_alias_soup() {
        let r = json!({
            "track_id": "abc1",
            "name": "Alias Soup",
            "primary_artist": "Solo Artist",
            "release_name": "AL EP",
            "track_key": "8A",
            "duration_str": "3:33",
            "publish_date": "2023-02-01",
            "image_url": "https://i/x.jpg",
            "sample_url": "https://s/x.mp3",
            "audio_source": "beatport_stream"
        });
        let row = pro_row(&r);
        assert_eq!(row.id.as_deref(), Some("abc1"));
        assert_eq!(row.title, "Alias Soup");
        assert_eq!(row.artist, "Solo Artist");
        assert_eq!(row.album, "AL EP");
        assert_eq!(row.key, "8A");
        assert_eq!(row.duration_raw.as_deref(), Some("3:33"));
        assert_eq!(row.duration, Some(213.0));
        assert_eq!(row.year, "2023");
        assert_eq!(row.artwork_url.as_deref(), Some("https://i/x.jpg"));
        assert_eq!(row.preview_url.as_deref(), Some("https://s/x.mp3"));
        assert_eq!(row.source, "beatport_stream");
        assert_eq!(row.lane, "pro");
        assert_eq!(row.channel, "Solo Artist");
    }

    #[test]
    fn pro_row_empty_defaults() {
        let row = pro_row(&json!({}));
        assert_eq!(row.id, None);
        assert_eq!(row.title, "");
        assert_eq!(row.artist, "");
        assert_eq!(row.channel, "");
        assert_eq!(row.lane, "pro");
        assert_eq!(row.source, "beatport");
        assert_eq!(row.duration, None);
        assert_eq!(row.duration_raw, None);
        // non-dict input is defensive-empty, not a panic
        let row2 = pro_row(&json!("nonsense"));
        assert_eq!(row2.title, "");
        assert_eq!(row2.source, "beatport");
    }

    // -- dedupe -----------------------------------------------------------

    #[test]
    fn dedupe_first_wins() {
        let rows = vec![
            Row { id: Some("a".into()), ..Default::default() },
            Row { id: Some("b".into()), ..Default::default() },
            Row { id: Some("a".into()), ..Default::default() },
            Row { id: None, ..Default::default() },
            Row { id: None, ..Default::default() },
            Row { id: Some("".into()), ..Default::default() },
        ];
        let out = dedupe(&rows);
        // pyw 421 skips only on a REPEATED id; id-less rows (None or empty
        // string) never enter the seen set and always survive -> 5
        assert_eq!(out.len(), 5);
        assert_eq!(out[0].id.as_deref(), Some("a"));
        assert_eq!(out[1].id.as_deref(), Some("b"));
    }

    // -- recall / retry ----------------------------------------------------

    #[test]
    fn needs_retry_cases() {
        let e = entry("Set It Off", "Freddy", "", Some(249.0));
        // title hit, duration near -> no retry
        let rows = vec![Row { title: "Set It Off".into(), duration: Some(250.0), ..Default::default() }];
        assert_eq!(needs_retry(&e, &rows, Some(249.0)), (false, None));
        // title hit, duration far -> retry with DUR_NEAR reason
        let rows = vec![Row { title: "Set It Off".into(), duration: Some(100.0), ..Default::default() }];
        assert_eq!(needs_retry(&e, &rows, Some(249.0)), (true, Some(DUR_NEAR)));
        // title miss -> retry, no duration reason (pyw 500's recall is ANY
        // shared token, so the miss row must share none with "set it off")
        let rows = vec![Row { title: "Neon Cathedral".into(), ..Default::default() }];
        let (nr, reason) = needs_retry(&e, &rows, Some(249.0));
        assert!(nr && reason.is_none());
        // empty rows + sc_dur -> early recall miss
        assert_eq!(needs_retry(&e, &[], Some(1.0)), (true, None));
        // no sc_dur -> duration half inert
        let rows = vec![Row { title: "Set It Off".into(), duration: Some(100.0), ..Default::default() }];
        assert_eq!(needs_retry(&e, &rows, None), (false, None));
    }

    #[test]
    fn title_only_query_cases() {
        let e = entry("Freddy - Set It Off (Extended Mix)", "", "", None);
        assert_eq!(title_only_query(&e), "Set It Off");
        // no credit split (bracketed) -> edit groups still drop
        let e2 = entry("[Hard Edit] Set It Off (Radio Edit)", "", "", None);
        let q = title_only_query(&e2);
        assert!(q.contains("Set It Off"), "got {q:?}");
        assert!(!q.to_lowercase().contains("radio"), "got {q:?}");
    }

    // -- lane order ----------------------------------------------------------

    #[test]
    fn lane_order_and_plain() {
        assert_eq!(lane_order("auto"), vec!["stream", "pro"]);
        assert_eq!(lane_order("my_streaming"), vec!["stream"]);
        assert_eq!(lane_order("pro_demo"), vec!["pro"]);
        assert_eq!(lane_order("weird"), vec!["stream", "pro"]); // py default
        assert_eq!(lane_plain("stream"), "My Streaming");
        assert_eq!(lane_plain("pro"), "PRO demo");
        assert_eq!(lane_plain("x"), "x");
    }

    // -- token bundle ----------------------------------------------------------

    #[test]
    fn token_bundle_roundtrip_and_expiry() {
        let d = tmp_dir("bundle");
        let p = d.join("beatport-tokens.json");
        let b = TokenBundle {
            client_id: "cid".into(),
            access_token: "at".into(),
            refresh_token: Some("rt".into()),
            token_type: "Bearer".into(),
            captured_at: Some("2024-01-01T00:00:00Z".into()),
            expires_in: Some(3600.0),
            ..Default::default()
        };
        b.save(&p).unwrap();
        let b2 = TokenBundle::load(&p).unwrap();
        assert_eq!(b2.access_token, "at");
        assert_eq!(b2.refresh_token.as_deref(), Some("rt"));
        assert_eq!(b2.bearer(), "Bearer at");
        // captured_at derivation: epoch + expires_in - 60
        let expect = days_from_civil(2024, 1, 1) as f64 * 86400.0 + 3600.0 - 60.0;
        assert!((b2.effective_expiry() - expect).abs() < 1e-6);
        // expires_at wins over the derivation
        let b3 = TokenBundle { expires_at: Some(123.0), ..b2.clone() };
        assert_eq!(b3.effective_expiry(), 123.0);
        // bearer without token_type
        let b4 = TokenBundle { token_type: String::new(), ..Default::default() };
        assert_eq!(b4.bearer(), "Bearer ");
        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn stream_ensure_missing_file() {
        let d = tmp_dir("ensure");
        let err = match StreamClient::ensure(&d.join("nope.json"), 0.5) {
            Ok(_) => panic!("expected the missing-token-cache error"),
            Err(e) => e,
        };
        assert!(err.contains("no token cache"), "got {err}");
        fs::remove_dir_all(&d).ok();
    }

    // -- extractors -------------------------------------------------------------

    #[test]
    fn stream_extract_cases() {
        let v = json!({"tracks": [{"a": 1}], "results": [{"b": 2}]});
        assert_eq!(stream_extract(&v), vec![json!({"a": 1})]);
        // empty tracks is falsy -> results
        let v2 = json!({"tracks": [], "results": [1, 2]});
        // pyw 482 filters non-dicts AFTER the or-chain: the numbers ride
        // the empty-tracks fallthrough out and die in the filter
        assert_eq!(stream_extract(&v2), Vec::<Value>::new());
        // non-dict entries filtered
        let v3 = json!({"tracks": [{"a": 1}, "junk", null]});
        assert_eq!(stream_extract(&v3), vec![json!({"a": 1})]);
        assert_eq!(stream_extract(&json!({})), Vec::<Value>::new());
        assert_eq!(stream_extract(&json!("str")), Vec::<Value>::new());
    }

    #[test]
    fn pro_extract_cases() {
        assert_eq!(pro_extract(&json!([1, 2])), vec![json!(1), json!(2)]);
        assert_eq!(pro_extract(&json!({"items": [3]})), vec![json!(3)]);
        // first list-valued key wins even when empty (py returns it)
        assert_eq!(pro_extract(&json!({"results": [], "tracks": [9]})), Vec::<Value>::new());
        assert_eq!(pro_extract(&json!({"tracks": [9]})), vec![json!(9)]);
        assert_eq!(pro_extract(&json!({"foo": 1})), Vec::<Value>::new());
        assert_eq!(pro_extract(&json!("x")), Vec::<Value>::new());
    }

    #[test]
    fn tab_id_shape() {
        let t = tab_id();
        assert_eq!(t.len(), 32);
        assert!(t.chars().all(|c| c.is_ascii_hexdigit()), "got {t:?}");
    }

    #[test]
    fn throttle_first_wait_is_free() {
        let th = Throttle::new(30.0);
        let t0 = Instant::now();
        th.wait();
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    // -- search_candidates offline paths ------------------------------------------

    #[test]
    fn search_candidates_empty_entry_short_circuits() {
        let cfg = Config::default();
        let mut cache = BpCache::new();
        let (used, rows) = search_candidates(&cfg, &ScEntry::default(), &mut cache, &mut None);
        assert_eq!(used, None);
        assert!(rows.is_empty());
        assert!(cache.is_empty());
    }

    #[test]
    fn cache_hit_short_circuits_before_lanes() {
        let cfg = Config::default();
        let e = entry("Set It Off", "Freddy", "", None);
        let key = gate::cache_key(&e);
        assert_eq!(key.0, "freddy");
        let row = Row { id: Some("x1".into()), title: "Set It Off".into(), ..Default::default() };
        let mut cache = BpCache::new();
        cache.map.insert(key, (Some("pro".into()), vec![row.clone()]));
        // pro lane would hit the network; the cache must answer first
        let (used, rows) = search_candidates(&cfg, &e, &mut cache, &mut None);
        assert_eq!(used.as_deref(), Some("pro"));
        assert_eq!(rows, vec![row]);
    }

    #[test]
    fn match_entry_empty_entry_no_network() {
        let cfg = Config::default();
        let mut cache = BpCache::new();
        let res = match_entry(&cfg, &ScEntry::default(), &mut cache, None);
        assert_eq!(res.tier, crate::model::MatchTier::None);
        assert_eq!(res.query, "");
        assert_eq!(res.lane, None);
        assert_eq!(res.n_candidates, 0);
    }

    // -- empty-search retry (the 2027-01-02 flap class) ----------------------

    #[test]
    fn empty_search_retries_once_after_evicting_the_cache() {
        let e = entry("Hurt You", "Kobosil", "Kobosil", Some(300.0));
        let mut cache = BpCache::new();
        // The flap shape: the cached answer is the empty one.
        cache.map.insert(gate::cache_key(&e), (None, Vec::new()));
        let mut calls = 0;
        let mut logs: Vec<String> = Vec::new();
        let mut sink = |s: &str| logs.push(s.to_string());
        let mut log: Option<&mut dyn FnMut(&str)> = Some(&mut sink);
        let (used, rows) = search_with_one_retry(
            &e,
            &mut cache,
            Duration::ZERO,
            |c, _l| {
                calls += 1;
                let key = gate::cache_key(&e);
                if calls == 1 {
                    assert!(
                        c.map.contains_key(&key),
                        "first attempt must see the cached empty"
                    );
                    (None, Vec::new())
                } else {
                    assert!(
                        !c.map.contains_key(&key),
                        "the retry must evict the cached empty first"
                    );
                    (
                        Some("pro".to_string()),
                        vec![Row {
                            id: Some("ti_1".into()),
                            title: "Hurt You".into(),
                            ..Default::default()
                        }],
                    )
                }
            },
            &mut log,
        );
        assert_eq!(calls, 2);
        assert_eq!(used.as_deref(), Some("pro"));
        assert_eq!(rows.len(), 1);
        assert!(
            logs.iter().any(|l| l.contains("one retry after 0 ms")),
            "logs: {logs:?}"
        );
    }

    #[test]
    fn empty_search_retry_skipped_when_query_is_empty() {
        let e = ScEntry::default();
        let mut cache = BpCache::new();
        let mut calls = 0;
        let mut logs: Vec<String> = Vec::new();
        let mut sink = |s: &str| logs.push(s.to_string());
        let mut log: Option<&mut dyn FnMut(&str)> = Some(&mut sink);
        let (used, rows) = search_with_one_retry(
            &e,
            &mut cache,
            Duration::ZERO,
            |_, _| {
                calls += 1;
                (None, Vec::new())
            },
            &mut log,
        );
        assert_eq!(calls, 1, "no query, no retry");
        assert_eq!(used, None);
        assert!(rows.is_empty());
        assert!(logs.is_empty());
    }

    #[test]
    fn nonempty_search_never_retries() {
        let e = entry("Hurt You", "Kobosil", "Kobosil", Some(300.0));
        let mut cache = BpCache::new();
        let mut calls = 0;
        let mut log: Option<&mut dyn FnMut(&str)> = None;
        let (used, rows) = search_with_one_retry(
            &e,
            &mut cache,
            Duration::ZERO,
            |_, _| {
                calls += 1;
                (
                    Some("pro".to_string()),
                    vec![Row {
                        id: Some("ti_1".into()),
                        ..Default::default()
                    }],
                )
            },
            &mut log,
        );
        assert_eq!(calls, 1);
        assert_eq!(used.as_deref(), Some("pro"));
        assert_eq!(rows.len(), 1);
    }

    // -- detail_from_body (engine parity) -------------------------------------

    #[test]
    fn detail_from_body_known_keys() {
        assert_eq!(detail_from_body(r#"{"detail": "bad creds"}"#), "bad creds");
        assert_eq!(
            detail_from_body(r#"{"error": "invalid_client", "error_description": "no"}"#),
            "invalid_client"
        );
        assert_eq!(
            detail_from_body(r#"{"error_description": "oauth desc"}"#),
            "oauth desc"
        );
        // empty string field is skipped (py's truthiness)
        assert_eq!(
            detail_from_body(r#"{"detail": "", "message": "msg wins"}"#),
            "msg wins"
        );
    }

    #[test]
    fn detail_from_body_list_and_fallbacks() {
        assert_eq!(
            detail_from_body(r#"{"non_field_errors": ["first", "second"]}"#),
            "first"
        );
        // non-string element -> its JSON (str(1) == "1")
        assert_eq!(detail_from_body(r#"{"detail": [1, 2]}"#), "1");
        // dict with no known field -> py json.dumps[:200] (spaced separators)
        assert_eq!(
            detail_from_body(r#"{"foo": {"bar": 1}}"#),
            r#"{"foo": {"bar": 1}}"#
        );
        // ensure_ascii: non-ASCII escapes like py's json.dumps
        assert_eq!(
            detail_from_body(r#"{"foo": "ü"}"#),
            r#"{"foo": "\u00fc"}"#
        );
        // non-BMP -> surrogate pair
        assert_eq!(
            detail_from_body(r#"{"foo": "\ud83d\ude00"}"#),
            r#"{"foo": "\ud83d\ude00"}"#
        );
        // non-dict JSON -> str(obj)[:200]
        assert_eq!(detail_from_body("[1, 2]"), "[1, 2]");
        // non-JSON -> body[:200], untrimmed
        assert_eq!(detail_from_body("  plain text  "), "  plain text  ");
        let long = "x".repeat(250);
        let d = detail_from_body(&long);
        assert_eq!(d.chars().count(), 200); // bare [:200], no ellipsis
    }

    // -- lanes + quota ---------------------------------------------------------

    #[test]
    fn lane_pins_and_status() {
        assert_eq!(lane_effective("my_streaming"), "stream");
        assert_eq!(lane_effective("pro_demo"), "pro");
        assert_eq!(lane_status("my_streaming"), "lane: My Streaming");
        // auto follows the token files on this machine
        let expect = if stream_token_present() {
            "lane: My Streaming"
        } else {
            "lane: PRO demo (10 FLACs + 50 AAC per 24 h)"
        };
        assert_eq!(lane_status("auto"), expect);
        assert_eq!(
            lane_effective("bogus"),
            if stream_token_present() { "stream" } else { "pro" }
        );
    }

    #[test]
    fn plan_from_me_chain() {
        assert_eq!(
            plan_from_me(&json!({"account": {"plan_tier": "Studio"}})),
            "studio"
        );
        assert_eq!(plan_from_me(&json!({"account": {"plan": "Pro"}})), "pro");
        assert_eq!(
            plan_from_me(&json!({"account": {"subscription": {"tier": "Label"}}})),
            "label"
        );
        assert_eq!(plan_from_me(&json!({"account": {}})), "demo");
        assert_eq!(plan_from_me(&json!({})), "demo");
    }

    #[test]
    fn quota_view_flattens() {
        let me = json!({
            "authenticated": true,
            "account": {
                "email": "a@b.c",
                "plan_tier": "Demo",
                "downloads_today": 3,
                "daily_limit": 10,
                "free_flac_used_today": 1,
                "free_flac_remaining_today": 9,
                "free_flac_daily_limit": 10,
                "last_download_at": "2027-01-01T00:00:00",
                "max_quality": "flac",
            },
            "subscription": {"tier": "Demo"}
        });
        let q = quota_view(&me);
        assert!(q.authenticated);
        assert_eq!(q.plan, "demo");
        assert_eq!(q.email, "a@b.c");
        assert_eq!(q.used_today, 3);
        assert_eq!(q.daily_limit, Some(10));
        assert_eq!(q.flac_used_today, 1);
        assert_eq!(q.flac_remaining_today, Some(9));
        assert_eq!(q.flac_daily_limit, Some(10));
        assert_eq!(q.last_download_at.as_deref(), Some("2027-01-01T00:00:00"));
        assert_eq!(q.max_quality.as_deref(), Some("flac"));
        // missing counters collapse to the pyw rendering defaults
        let q2 = quota_view(&json!({"authenticated": false}));
        assert_eq!(q2.used_today, 0);
        assert_eq!(q2.flac_used_today, 0);
        assert_eq!(q2.email, "");
        assert_eq!(q2.plan, "demo");
    }

    #[test]
    fn pick_account_wins_over_subscription() {
        let acct = json!({"downloads_today": 3}).as_object().unwrap().clone();
        let sub = json!({"downloads_today": 99}).as_object().unwrap().clone();
        assert_eq!(
            pick_i64(Some(&acct), Some(&sub), &["downloads_today", "used_today"]),
            Some(3)
        );
        // account key absent -> subscription answers
        let acct2 = json!({"other": 1}).as_object().unwrap().clone();
        assert_eq!(
            pick_i64(Some(&acct2), Some(&sub), &["downloads_today"]),
            Some(99)
        );
        // null in account -> skipped
        let acct3 = json!({"downloads_today": null}).as_object().unwrap().clone();
        assert_eq!(
            pick_i64(Some(&acct3), Some(&sub), &["downloads_today"]),
            Some(99)
        );
    }

    // -- session file writes ---------------------------------------------------

    #[test]
    fn save_session_and_cookie_roundtrip() {
        let dir = tmp_dir("session");
        let path = dir.join("beatport-pro-session.json");
        save_session("tok123", Some("ck=1"), &path).unwrap();
        let raw: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["token"], json!("tok123"));
        assert_eq!(raw["cookie"], json!("ck=1"));
        // merge keeps token/tab_id, replaces cookie
        fs::write(
            &path,
            r#"{"token": "tok123", "tab_id": "ab", "cookie": "old"}"#,
        )
        .unwrap();
        save_session_cookie("new", &path).unwrap();
        let raw: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["token"], json!("tok123"));
        assert_eq!(raw["tab_id"], json!("ab"));
        assert_eq!(raw["cookie"], json!("new"));
        std::fs::remove_dir_all(&dir).ok();
    }

    // -- download-phase plumbing ---------------------------------------------

    #[test]
    fn api_err_display() {
        let e = ApiErr {
            status: 403,
            detail: "forbidden".to_string(),
        };
        assert_eq!(e.to_string(), "HTTP 403: forbidden");
        let e2 = ApiErr {
            status: 404,
            detail: String::new(),
        };
        assert_eq!(e2.to_string(), "HTTP 404: (no detail)");
    }

    #[test]
    fn pro_err_accessors() {
        let a = ProErr::Api {
            status: 429,
            detail: "daily cap".to_string(),
            url: "https://u".to_string(),
        };
        assert_eq!(a.status(), Some(429));
        assert_eq!(a.detail(), "daily cap");
        assert_eq!(a.to_string(), "HTTP 429: daily cap");
        let t = ProErr::Transport("io error".to_string());
        assert_eq!(t.status(), None);
        assert_eq!(t.detail(), "io error");
        assert_eq!(t.to_string(), "io error");
    }

    #[test]
    fn sign_from_json_extraction() {
        let v = json!({"stream_url": "/dl/x.flac", "format": "FLAC", "job_id": "job1", "extra": 1});
        let s = sign_from_json(&v, 200, "https://u").unwrap();
        assert_eq!(s.stream_url, "/dl/x.flac");
        assert_eq!(s.format.as_deref(), Some("FLAC"));
        assert_eq!(s.job_id.as_deref(), Some("job1"));
        // format/job_id absent or empty -> None
        let s2 =
            sign_from_json(&json!({"stream_url": "https://u/f", "format": ""}), 200, "https://u")
                .unwrap();
        assert_eq!(s2.format, None);
        assert_eq!(s2.job_id, None);
        // missing/empty/null stream_url -> the pe 738-741 error
        for bad in [json!({}), json!({"stream_url": ""}), json!({"stream_url": null})] {
            let e = sign_from_json(&bad, 200, "https://u").unwrap_err();
            assert_eq!(e.status(), Some(200));
            assert!(e.detail().contains("no stream_url"), "{}", e.detail());
        }
        // non-object body -> the non-object error
        let e = sign_from_json(&json!("x"), 200, "https://u").unwrap_err();
        assert!(e.detail().contains("non-object"), "{}", e.detail());
    }

    #[test]
    fn image_url_resolution() {
        let g = |v: Value| image_url(&v, "92");
        // dict: uri wins, then url, then uuid (py's or-chain)
        assert_eq!(
            g(json!({"uri": "a", "url": "b", "uuid": "c"})).as_deref(),
            Some("https://geo-media.beatport.com/image_size/92/a.jpg")
        );
        assert_eq!(
            g(json!({"url": "b", "uuid": "c"})).as_deref(),
            Some("https://geo-media.beatport.com/image_size/92/b.jpg")
        );
        assert_eq!(
            g(json!({"uuid": "c"})).as_deref(),
            Some("https://geo-media.beatport.com/image_size/92/c.jpg")
        );
        // http* rides as-is
        assert_eq!(
            g(json!({"uri": "https://x/y.jpg"})).as_deref(),
            Some("https://x/y.jpg")
        );
        // bare string value
        assert_eq!(
            g(json!("abc")).as_deref(),
            Some("https://geo-media.beatport.com/image_size/92/abc.jpg")
        );
        // falsy / empty / non-str (py's isinstance check) -> None
        assert_eq!(g(json!({})), None);
        assert_eq!(g(json!({"uri": ""})), None);
        assert_eq!(g(json!(null)), None);
        assert_eq!(g(json!(123)), None);
        assert_eq!(g(json!([])), None);
    }
}
