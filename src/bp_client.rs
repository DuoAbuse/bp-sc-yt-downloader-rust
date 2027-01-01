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
//! * Pro cookie-jar rotation is not persisted — `net.rs` does not surface
//!   response headers, so a Set-Cookie rotation is invisible; the harvested
//!   cookie is sent as-is.
//! * No global rate bucket (`bucket` was the 2.2.8 fan-out knob; the Rust
//!   path is serial — per-client throttle only).
//! * `X-Client-Tab-Id` is derived from nanos^pid (32 hex) instead of uuid4.
//! * A non-LINK stream bundle sends the lane-2 User-Agent instead of
//!   requests' default python UA.
//! * `Row.title`/`label`/... are plain `String`s: the python's `None`
//!   placeholders become `""` (Option fields keep `None`).
//! * `track_from_result` parses `duration` immediately (py defers it to
//!   `pro_row`); `pro_row` stays as the lane/channel/source stamper.
//! * ensure_token's login branch (expired + credentials given) is phase-3
//!   (`--login` flow); for now an expired token without a usable refresh
//!   degrades the lane with a note.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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
pub const PRO_BASE: &str = "https://beatport-downloader.com";

/// 2026-12-27 window-drift fix: the account lane's /catalog/search/ caps
/// its relevance window at per_page; 100 is live-proven, the gate filters
/// the extra rows offline. Pro keeps the caller's width (25).
pub const STREAM_PER_PAGE: u32 = 100;
pub const PRO_PER_PAGE: u32 = 25;
pub const PRO_THROTTLE_S: f64 = 0.4;
pub const SESSION_COOKIE: &str = "beatport_account_session";

const STREAM_UA: &str =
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

/// pyw persists the scraped client id beside the tokens; the BP auth flow
/// (phase 3) writes it.
#[allow(dead_code)]
pub fn client_id_file() -> PathBuf {
    bpdl_dir().join("beatport-client-id.json")
}

pub fn session_file() -> PathBuf {
    bpdl_dir().join("beatport-pro-session.json")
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
        if let (Some(cap), Some(ei)) = (self.captured_at.as_deref(), self.expires_in) {
            if let Some(epoch) = parse_iso_utc(cap) {
                return epoch + ei - 60.0;
            }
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

impl StreamClient {
    /// py ensure_token (no-credentials branch): load, derive expiry from
    /// the raw capture when needed, refresh when expired.
    pub fn ensure(path: &Path, throttle_s: f64) -> Result<Self, String> {
        let mut bundle = TokenBundle::load(path).ok_or_else(|| {
            format!(
                "no token cache at {} — run beatport_engine.py --login USER PASS to enable lane 2",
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
        let (status, body) = self.http.get_raw(&url, &refs).map_err(|e| e.to_string())?;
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

    /// py ProClient.search -> GET /api/search, then _search_results.
    /// Headers: the json Content-Type/Accept + X-Client-Tab-Id + UA, plus
    /// the session triple-send (Authorization + X-Session-Token) and the
    /// harvested cookie when a session file exists.
    pub fn search(&self, q: &str, per_page: u32) -> Result<Vec<Value>, String> {
        self.throttle.wait();
        let url = format!(
            "{PRO_BASE}/api/search?q={}&type=tracks&page=1&per_page={}",
            net::pct_encode(q),
            per_page
        );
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

/// py _detail_from_body-ish: a JSON detail/message/error field when the
/// body is JSON, else the body truncated to 200 chars.
fn detail_from_body(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        for k in ["detail", "error_description", "message", "error"] {
            if let Some(s) = v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                return s.to_string();
            }
        }
    }
    let t = body.trim();
    if t.chars().count() > 200 {
        let s: String = t.chars().take(200).collect();
        format!("{s}…")
    } else {
        t.to_string()
    }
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
    let tp = token_file();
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
                "no token cache at {} — run beatport_engine.py --login USER PASS to enable lane 2",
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
// row builders
// --------------------------------------------------------------------------

/// py truthiness on a JSON value: None/Null/""/0/[]/{} are falsy.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map_or(true, |x| x != 0.0),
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
    if album.is_empty() {
        if let Some(Value::String(s)) = rel_raw {
            album = s.clone();
        }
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
        ..Default::default()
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
        ..Default::default()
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
        if let Some(id) = rid {
            if !seen.insert(id.to_string()) {
                continue;
            }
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
    if let Some(sd) = sc_dur {
        if !rows.is_empty() {
            let near = rows.iter().any(|r| {
                r.duration
                    .map_or(false, |d| (d - sd).abs() <= DUR_OK)
            });
            // pyw 515 returns the bare bool; the reason rides only with a
            // retry (a near answer cites nothing).
            return if near { (false, None) } else { (true, Some(DUR_NEAR)) };
        }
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
    mut log: Option<&mut dyn FnMut(&str)>,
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
    if used.is_none() {
        if let Some((pname, prows)) = pool {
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
    }
    cache.map.insert(key, (used.clone(), rows.clone()));
    (used, rows)
}

/// py match_bp: search + gate in one call; stamps lane/query/candidate
/// count onto the gate result.
pub fn match_entry(
    cfg: &Config,
    entry: &ScEntry,
    cache: &mut BpCache,
    log: Option<&mut dyn FnMut(&str)>,
) -> GateResult {
    let q = gate::build_query(entry);
    let (used, rows) = search_candidates(cfg, entry, cache, log);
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
        let (used, rows) = search_candidates(&cfg, &ScEntry::default(), &mut cache, None);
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
        let (used, rows) = search_candidates(&cfg, &e, &mut cache, None);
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
}