//! bp_auth.rs — the streaming account's login dance (the engine's
//! `login()`): client-id resolution with the deploy-window fallback, the
//! login POST, the authorize no-follow hop, the token exchange, and the
//! bundle cache write.
//!
//! `reference/beatport_engine.py --login USER PASS` is the reference; the
//! GUI's topbar sign-in popover rides `login()` directly. Documented
//! deviations from the python:
//! * the 429/5xx retry loop lives in `send_retry` here (net.rs carries no
//!   retry; the engine kept it inside its transport);
//! * jitter comes from nanos^pid through splitmix (no rand dependency);
//! * the log sink is a callback (the engine's `log=` parameter);
//! * a missing `expires_in` defaults to 600 (py's `int(tok.get(..., 600))`).

use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{json, Value};

use crate::bp_client::{
    API_BASE, LOGIN_URL, SESSION_COOKIE, STREAM_UA, TOKEN_URL, TokenBundle, client_id_file,
    detail_from_body, unix_now,
};
use crate::net::{self, Http, Req, Resp};

pub const DOCS_URL: &str = "https://api.beatport.com/v4/docs/";
pub const AUTHORIZE_URL: &str = "https://api.beatport.com/v4/auth/o/authorize/";
/// The registered redirect URI (py's REDIRECT_URI).
pub const REDIRECT_URI: &str = "https://api.beatport.com/v4/auth/o/post-message/";

fn static_js_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new("/static/btprt/[^\"']+\\.js").expect("static js regex"))
}

fn client_id_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new("API_CLIENT_ID['\"]?\\s*[:=]\\s*['\"]([^'\"]+)['\"]")
            .expect("client id regex")
    })
}

fn code_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new("[?&]code=([^&]+)").expect("code regex"))
}

fn millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// random.uniform(0, max): nanos^pid through splitmix (no rand dep).
fn jitter(max: f64) -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let a = nanos ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let b = a.wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ (nanos >> 32);
    let h = (b ^ (b >> 31)).wrapping_mul(0x94D0_49BB_1331_11EB);
    let f = (h >> 11) as f64 / ((1u64 << 53) as f64 - 1.0);
    f * max
}

/// urljoin(API_BASE, path) for the root-absolute "/static/..." refs: the
/// scheme+host of API_BASE, then the path (py's urljoin; the .lstrip("/")
/// bug it avoids once turned every ref relative and 404'd the scrape).
fn host_join(path: &str) -> String {
    let end = API_BASE[8..]
        .find('/')
        .map(|i| 8 + i)
        .unwrap_or(API_BASE.len());
    format!("{}{}", &API_BASE[..end], path)
}

/// urllib.parse.unquote: %XX decoding only — a literal '+' stays '+'.
fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(byte) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// py _docs_static_paths: the /static/btprt/*.js refs in document order,
/// deduped.
fn docs_static_paths(html: &str) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for m in static_js_re().find_iter(html) {
        let p = m.as_str().to_string();
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    paths
}

/// pe._load_cached_client_id: the client_id field when a non-empty string.
pub fn client_id_cache_load(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let obj: Value = serde_json::from_str(&raw).ok()?;
    obj.get("client_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// pe._save_cached_client_id: tmp + rename, OSError swallowed.
pub fn client_id_cache_save(cid: &str, path: &Path) {
    let obj = json!({"client_id": cid, "saved_at": unix_now()});
    let tmp = format!("{}.tmp", path.display());
    if let Ok(body) = serde_json::to_string(&obj)
        && std::fs::write(&tmp, body).is_ok()
    {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// pe._client_id_with_fallback: scrape with last-known-good-cache
/// fallback (deploy-window 404s).
pub fn client_id_with_fallback(log: &mut dyn FnMut(String)) -> Result<String, String> {
    match scrape_client_id(log) {
        Ok(cid) => Ok(cid),
        Err(e) => match client_id_cache_load(&client_id_file()) {
            Some(cid) => {
                log(format!("live scrape failed ({e}); using cached client id {cid}"));
                Ok(cid)
            }
            None => Err(e),
        },
    }
}

// --------------------------------------------------------------------------
// retry + scrape
// --------------------------------------------------------------------------

/// py http_send's retry loop, scoped to one call (net.rs carries no
/// retry): 4 attempts, waiting 2 * 2^(attempt-1) (2s, 4s, 8s), Retry-After
/// honored, + jitter(0..0.8), capped at 60s; retries on 429/500/502/503/
/// 504 and transport errors.
fn send_retry(http: &Http, req: &Req, log: &mut dyn FnMut(String)) -> Result<Resp, String> {
    let mut last = String::from("request failed");
    for attempt in 0..4u32 {
        match http.request(req) {
            Ok(r) => {
                let retryable = r.status == 429 || (500..=504).contains(&r.status);
                if retryable && attempt < 3 {
                    let wait = r
                        .header("Retry-After")
                        .and_then(|s| s.trim().parse::<f64>().ok())
                        .unwrap_or_else(|| 2.0_f64.powi(attempt as i32 + 1))
                        .clamp(0.0, 60.0)
                        + jitter(0.8);
                    log(format!(
                        "  HTTP {} - retrying in {:.1}s (attempt {})",
                        r.status,
                        wait,
                        attempt + 1
                    ));
                    std::thread::sleep(Duration::from_secs_f64(wait));
                    last = format!("HTTP {}", r.status);
                    continue;
                }
                return Ok(r);
            }
            Err(e) if attempt < 3 => {
                let wait = 2.0_f64.powi(attempt as i32 + 1).clamp(0.0, 60.0) + jitter(0.8);
                log(format!("  {e} - retrying in {:.1}s (attempt {})", wait, attempt + 1));
                std::thread::sleep(Duration::from_secs_f64(wait));
                last = e.to_string();
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(last)
}

/// py scrape_client_id: cache-busted docs fetch, inline regex first, else
/// the /static/btprt/*.js refs sorted small-first with per-file 404
/// retries (deploy windows); every discovery is cached immediately. Round
/// 2 only happens when round 1 saw a 404 (stale refs during a deploy).
fn scrape_client_id(log: &mut dyn FnMut(String)) -> Result<String, String> {
    let http = Http::new();
    let mut statuses: Vec<String> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    for round in 1..=2 {
        let url = format!("{DOCS_URL}?_={}", millis());
        let resp = send_retry(
            &http,
            &Req {
                method: "GET",
                url: &url,
                body: None,
                content_type: None,
                headers: vec![("User-Agent", STREAM_UA)],
                cookie: None,
                no_follow: false,
            },
            log,
        )?;
        if resp.status != 200 {
            return Err(format!(
                "docs page HTTP {}: {}",
                resp.status,
                detail_from_body(&resp.body)
            ));
        }
        let html = resp.body;
        if let Some(m) = client_id_re().captures(&html) {
            let cid = m[1].to_string();
            client_id_cache_save(&cid, &client_id_file());
            return Ok(cid);
        }
        paths = docs_static_paths(&html);
        if paths.is_empty() {
            return Err(
                "no /static/btprt/*.js references found on the docs page".to_string()
            );
        }
        paths.sort_by_key(|p| p.len());
        statuses = Vec::new();
        let mut saw404 = false;
        for p in &paths {
            let file_url = host_join(p);
            for attempt in 0..3 {
                let resp = send_retry(
                    &http,
                    &Req {
                        method: "GET",
                        url: &file_url,
                        body: None,
                        content_type: None,
                        headers: vec![("User-Agent", STREAM_UA)],
                        cookie: None,
                        no_follow: false,
                    },
                    log,
                )?;
                let base: String = p.rsplit('/').next().unwrap_or("").chars().take(12).collect();
                statuses.push(format!("{base}->{}", resp.status));
                if resp.status == 200 {
                    if let Some(m) = client_id_re().captures(&resp.body) {
                        let cid = m[1].to_string();
                        client_id_cache_save(&cid, &client_id_file());
                        return Ok(cid);
                    }
                    break; // fetched fine, just not this file
                }
                saw404 = saw404 || resp.status == 404;
                if resp.status != 404 || attempt == 2 {
                    break; // other status, or out of retries
                }
                std::thread::sleep(Duration::from_secs_f64(1.5 + jitter(1.5)));
            }
        }
        if !(saw404 && round == 1) {
            break; // nothing 404'd -> genuinely gone
        }
    }
    Err(format!(
        "client id not found in {} static js file(s) [{}]",
        paths.len(),
        statuses.join(", ")
    ))
}

// --------------------------------------------------------------------------
// the login dance
// --------------------------------------------------------------------------

/// py _authorize_and_exchange: the 302 no-follow hop -> code -> token
/// exchange. Returns the token dict. The exchange rides the plain agent
/// (no jar) like the engine's jar-less http_send call.
fn authorize_and_exchange(
    http: &Http,
    client_id: &str,
    cookie_hdr: &str,
    log: &mut dyn FnMut(String),
) -> Result<Value, String> {
    let url = format!(
        "{AUTHORIZE_URL}?client_id={}&response_type=code&redirect_uri={}",
        net::pct_encode(client_id),
        net::pct_encode(REDIRECT_URI)
    );
    log("requesting authorize code ...".to_string());
    let resp = send_retry(
        http,
        &Req {
            method: "GET",
            url: &url,
            body: None,
            content_type: None,
            headers: vec![("User-Agent", STREAM_UA)],
            cookie: Some(cookie_hdr),
            no_follow: true,
        },
        log,
    )?;
    let mut code = None;
    if matches!(resp.status, 301 | 302 | 303 | 307 | 308)
        && let Some(loc) = resp.header("Location")
        && let Some(m) = code_re().captures(loc)
    {
        code = Some(pct_decode(&m[1]));
    }
    let code = code.ok_or_else(|| {
        format!(
            "no code in authorize redirect (HTTP {}, Location={:?}, body={})",
            resp.status,
            resp.header("Location"),
            detail_from_body(&resp.body)
        )
    })?;
    log("authorize code acquired".to_string());

    let body: String = [
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("client_id", client_id),
        ("redirect_uri", REDIRECT_URI),
    ]
    .iter()
    .map(|(k, v)| format!("{}={}", net::pct_encode(k), net::pct_encode(v)))
    .collect::<Vec<_>>()
    .join("&");
    let resp = send_retry(
        http,
        &Req {
            method: "POST",
            url: TOKEN_URL,
            body: Some(&body),
            content_type: Some("application/x-www-form-urlencoded"),
            headers: vec![("User-Agent", STREAM_UA)],
            cookie: None,
            no_follow: false,
        },
        log,
    )?;
    if resp.status >= 400 {
        return Err(format!(
            "token exchange HTTP {}: {}",
            resp.status,
            detail_from_body(&resp.body)
        ));
    }
    let tok: Value =
        serde_json::from_str(&resp.body).map_err(|e| format!("token exchange: bad JSON: {e}"))?;
    if tok.get("access_token").is_none() {
        return Err(format!(
            "token response without access_token: {}",
            detail_from_body(&resp.body)
        ));
    }
    Ok(tok)
}

/// py login(): the full auth dance — client id (bundle field, else scrape
/// with cache fallback), login POST, authorize no-follow hop, token
/// exchange, bundle cache write to `path`.
///
/// Deviations from the python: the session cookie is required up front
/// (the engine's jar would merely fail the authorize hop later with
/// "no code"), and the retry loop rides `send_retry` per call.
pub fn login(
    http: &Http,
    username: &str,
    password: &str,
    path: &Path,
    log: &mut dyn FnMut(String),
) -> Result<TokenBundle, String> {
    let mut client_id = TokenBundle::load(path)
        .and_then(|b| if b.client_id.is_empty() { None } else { Some(b.client_id) });
    if let Some(cid) = &client_id {
        log(format!("reusing cached client id {cid}"));
    }
    if client_id.is_none() {
        log("resolving client id ...".to_string());
        let cid = client_id_with_fallback(log)?;
        client_id_cache_save(&cid, &client_id_file());
        log(format!("client id: {cid}"));
        client_id = Some(cid);
    }
    let client_id = client_id.unwrap_or_default();

    log(format!("logging in as {username} ..."));
    let body = json!({"username": username, "password": password}).to_string();
    let resp = send_retry(
        http,
        &Req {
            method: "POST",
            url: LOGIN_URL,
            body: Some(&body),
            content_type: Some("application/json"),
            headers: vec![("User-Agent", STREAM_UA)],
            cookie: None,
            no_follow: false,
        },
        log,
    )
    .map_err(|e| format!("login request: {e}"))?;
    if resp.status == 401 || resp.status == 403 {
        return Err(format!(
            "login rejected (HTTP {}): {}",
            resp.status,
            detail_from_body(&resp.body)
        ));
    }
    if resp.status >= 400 {
        return Err(format!(
            "login HTTP {}: {}",
            resp.status,
            detail_from_body(&resp.body)
        ));
    }
    log("login ok (session cookie acquired)".to_string());
    let cookie = resp.cookie_value(SESSION_COOKIE).ok_or_else(|| {
        "login ok but no beatport_account_session cookie set".to_string()
    })?;

    // authorize + exchange, with the invalid_client re-scrape retry
    let cookie_hdr = format!("{SESSION_COOKIE}={cookie}");
    let (tok, client_id) = match authorize_and_exchange(http, &client_id, &cookie_hdr, log) {
        Ok(t) => (t, client_id),
        Err(e) => {
            if !e.contains("invalid_client") {
                return Err(e);
            }
            log("token endpoint rejected the client id (stale?) - re-scraping and retrying"
                .to_string());
            let cid2 = client_id_with_fallback(log)?;
            client_id_cache_save(&cid2, &client_id_file());
            (authorize_and_exchange(http, &cid2, &cookie_hdr, log)?, cid2)
        }
    };

    let access = tok
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| "token response without access_token".to_string())?;
    let now = unix_now();
    let expires_in = tok.get("expires_in").and_then(Value::as_i64).unwrap_or(600);
    let bundle = TokenBundle {
        client_id: client_id.clone(),
        username: username.to_string(),
        access_token: access.to_string(),
        refresh_token: tok.get("refresh_token").and_then(Value::as_str).map(String::from),
        expires_at: Some(now + expires_in as f64 - 30.0),
        scope: tok.get("scope").and_then(Value::as_str).unwrap_or("").to_string(),
        token_type: tok.get("token_type").and_then(Value::as_str).unwrap_or("Bearer").to_string(),
        saved_at: now,
        ..Default::default()
    };
    bundle.save(path).map_err(|e| format!("token cache write: {e}"))?;
    log(format!(
        "tokens cached -> {} (scope: {})",
        path.display(),
        bundle.scope
    ));
    Ok(bundle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("bpdl_auth_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pct_decode_percent_only() {
        assert_eq!(pct_decode("abc%26def"), "abc&def");
        assert_eq!(pct_decode("a+b"), "a+b"); // no plus-to-space
        assert_eq!(pct_decode("%2F%3Ax"), "/:x");
        assert_eq!(pct_decode("%ZZ"), "%ZZ"); // invalid pair stays literal
    }

    #[test]
    fn host_join_root_absolute() {
        assert_eq!(
            host_join("/static/btprt/app.js"),
            "https://api.beatport.com/static/btprt/app.js"
        );
    }

    #[test]
    fn docs_static_paths_dedupes_in_order() {
        let html = r#"<script src="/static/btprt/a.js"></script>
            <script src="/static/btprt/b.js"></script>
            <script src="/static/btprt/a.js"></script>
            <script src="/static/other.js"></script>"#;
        assert_eq!(
            docs_static_paths(html),
            vec!["/static/btprt/a.js", "/static/btprt/b.js"]
        );
    }

    #[test]
    fn code_extract_unquotes() {
        let loc = "https://api.beatport.com/v4/auth/o/post-message/?code=XYZ%2Babc&state=s";
        let m = code_re().captures(loc).unwrap();
        assert_eq!(pct_decode(&m[1]), "XYZ+abc");
    }

    #[test]
    fn client_id_cache_roundtrip() {
        let dir = tmp_dir("cache");
        let path = dir.join("beatport-client-id.json");
        assert_eq!(client_id_cache_load(&path), None);
        client_id_cache_save("abc123", &path);
        assert_eq!(client_id_cache_load(&path).as_deref(), Some("abc123"));
        std::fs::write(&path, r#"{"client_id": ""}"#).unwrap();
        assert_eq!(client_id_cache_load(&path), None); // empty filtered
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn jitter_in_range() {
        for _ in 0..64 {
            let j = jitter(0.8);
            assert!((0.0..0.8).contains(&j), "got {j}");
        }
    }
}