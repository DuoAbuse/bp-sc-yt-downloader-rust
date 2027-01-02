//! Tiny HTTP surface over ureq: JSON/text GETs with explicit headers and a
//! status-carrying error. The pyw used urllib per call; one shared agent
//! keeps connections warm across the plan worker's burst.
#![allow(dead_code)] // session/quota calls wired up as lanes land

use std::time::Duration;

use serde_json::Value;

#[derive(Debug)]
pub enum NetErr {
    /// HTTP status + (possibly empty) body detail.
    Status(u16, String),
    /// Transport / decode failure.
    Transport(String),
}

impl NetErr {
    pub fn status(&self) -> Option<u16> {
        match self {
            NetErr::Status(c, _) => Some(*c),
            _ => None,
        }
    }
}

impl std::fmt::Display for NetErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetErr::Status(c, d) => write!(f, "HTTP {c}: {}", if d.is_empty() { "(no detail)" } else { d }),
            NetErr::Transport(e) => write!(f, "{e}"),
        }
    }
}

pub struct Http {
    agent: ureq::Agent,
    /// Redirect-free twin: the login dance's authorize hop reads the
    /// Location header off the 302 instead of following it (py's
    /// `_NoRedirect` handler). ureq's redirect policy lives on the agent,
    /// not the request, so a second agent carries it.
    no_follow: ureq::Agent,
}

impl Http {
    pub fn new() -> Self {
        Self::with_timeouts(15, 20)
    }

    /// py's urlopen call sites each carried their own timeout (8 s for the
    /// version checks, 60 s for the tool zips) — mirror that per call site.
    pub fn with_timeouts(connect_s: u64, read_s: u64) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(connect_s))
            .timeout_read(Duration::from_secs(read_s))
            .build();
        let no_follow = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(connect_s))
            .timeout_read(Duration::from_secs(read_s))
            .redirects(0)
            .build();
        Self { agent, no_follow }
    }

    fn send(&self, url: &str, headers: &[(&str, &str)]) -> Result<(u16, String), NetErr> {
        let mut req = self.agent.get(url);
        for (k, v) in headers {
            req = req.set(k, v);
        }
        match req.call() {
            Ok(resp) => {
                let status = resp.status();
                match resp.into_string() {
                    Ok(body) => Ok((status, body)),
                    Err(e) => Err(NetErr::Transport(e.to_string())),
                }
            }
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                Ok((code, body))
            }
            Err(e) => Err(NetErr::Transport(e.to_string())),
        }
    }

    /// GET -> (status, body). Status >= 400 is NOT an error here: the SC
    /// resolver keys its client-id rotation retry on 401/403.
    pub fn get_raw(&self, url: &str, headers: &[(&str, &str)]) -> Result<(u16, String), NetErr> {
        self.send(url, headers)
    }

    /// POST an urlencoded form -> (status, body). Same status-carrying
    /// contract as `get_raw`: the token refresh inspects 4xx itself. ureq
    /// hands non-2xx back as Status, so a 2xx answer reports 200.
    pub fn post_form(
        &self,
        url: &str,
        form: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<(u16, String), NetErr> {
        let body: String = form
            .iter()
            .map(|(k, v)| format!("{}={}", pct_encode(k), pct_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let mut req = self
            .agent
            .post(url)
            .set("Content-Type", "application/x-www-form-urlencoded");
        for (k, v) in headers {
            req = req.set(k, v);
        }
        match req.send_string(&body) {
            Ok(resp) => Ok((200, resp.into_string().unwrap_or_default())),
            Err(ureq::Error::Status(code, resp)) => {
                Ok((code, resp.into_string().unwrap_or_default()))
            }
            Err(e) => Err(NetErr::Transport(e.to_string())),
        }
    }

    /// POST a JSON body -> (status, body). The pro lane's resolve-url and
    /// queue calls ride this; same 2xx-reports-200 contract.
    pub fn post_json(
        &self,
        url: &str,
        body: &str,
        headers: &[(&str, &str)],
    ) -> Result<(u16, String), NetErr> {
        let mut req = self
            .agent
            .post(url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json");
        for (k, v) in headers {
            req = req.set(k, v);
        }
        match req.send_string(body) {
            Ok(resp) => Ok((200, resp.into_string().unwrap_or_default())),
            Err(ureq::Error::Status(code, resp)) => {
                Ok((code, resp.into_string().unwrap_or_default()))
            }
            Err(e) => Err(NetErr::Transport(e.to_string())),
        }
    }

    /// GET -> (status, raw bytes). `get_raw`'s String contract would mangle
    /// binary bodies (the tool zips), so binary downloads ride this instead.
    /// Same status-carrying contract: non-2xx is not an error here.
    pub fn get_bytes(&self, url: &str, headers: &[(&str, &str)]) -> Result<(u16, Vec<u8>), NetErr> {
        use std::io::Read as _;
        let mut req = self.agent.get(url);
        for (k, v) in headers {
            req = req.set(k, v);
        }
        match req.call() {
            Ok(resp) => {
                let status = resp.status();
                let mut body = Vec::new();
                match resp.into_reader().read_to_end(&mut body) {
                    Ok(_) => Ok((status, body)),
                    Err(e) => Err(NetErr::Transport(e.to_string())),
                }
            }
            Err(ureq::Error::Status(code, resp)) => {
                let mut body = Vec::new();
                let _ = resp.into_reader().read_to_end(&mut body);
                Ok((code, body))
            }
            Err(e) => Err(NetErr::Transport(e.to_string())),
        }
    }

    /// GET -> (status, headers, raw bytes). `get_bytes`'s contract plus the
    /// response headers kept: beatport_engine's http_send retry stack needs
    /// Retry-After off binary answers too (image_bytes).
    pub fn get_bytes_hdrs(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<(u16, Vec<(String, String)>, Vec<u8>), NetErr> {
        use std::io::Read as _;
        let mut req = self.agent.get(url);
        for (k, v) in headers {
            req = req.set(k, v);
        }
        match req.call() {
            Ok(resp) => {
                let status = resp.status();
                let hdrs = resp_headers(&resp);
                let mut body = Vec::new();
                match resp.into_reader().read_to_end(&mut body) {
                    Ok(_) => Ok((status, hdrs, body)),
                    Err(e) => Err(NetErr::Transport(e.to_string())),
                }
            }
            Err(ureq::Error::Status(code, resp)) => {
                let hdrs = resp_headers(&resp);
                let mut body = Vec::new();
                let _ = resp.into_reader().read_to_end(&mut body);
                Ok((code, hdrs, body))
            }
            Err(e) => Err(NetErr::Transport(e.to_string())),
        }
    }

    pub fn get_text(&self, url: &str, headers: &[(&str, &str)]) -> Result<String, NetErr> {
        let (status, body) = self.send(url, headers)?;
        if status >= 400 {
            return Err(NetErr::Status(status, body));
        }
        Ok(body)
    }

    pub fn get_json(&self, url: &str, headers: &[(&str, &str)]) -> Result<Value, NetErr> {
        let (status, body) = self.send(url, headers)?;
        if status >= 400 {
            return Err(NetErr::Status(status, body));
        }
        serde_json::from_str(&body).map_err(|e| NetErr::Transport(e.to_string()))
    }

    /// The header-carrying request surface: extra headers, a `Cookie`
    /// header, an optional body + Content-Type, and the redirect policy.
    /// Non-2xx is NOT an error (same contract as `get_raw`) — the caller
    /// reads `status`.
    ///
    /// Deviation from the py `http_send`: no 429/5xx retry loop here -
    /// `bp_client::StreamClient::send_backed` wraps this with the engine's
    /// retry stack (the login dance carries its own when it needs one).
    pub fn request(&self, req: &Req<'_>) -> Result<Resp, NetErr> {
        let agent = if req.no_follow { &self.no_follow } else { &self.agent };
        let built = agent.request(req.method, req.url);
        let res = match req.body {
            Some(body) => {
                let mut b = built;
                for (k, v) in &req.headers {
                    b = b.set(k, v);
                }
                if let Some(ct) = req.content_type {
                    b = b.set("Content-Type", ct);
                }
                if let Some(c) = req.cookie {
                    b = b.set("Cookie", c);
                }
                b.send_string(body)
            }
            None => {
                let mut b = built;
                for (k, v) in &req.headers {
                    b = b.set(k, v);
                }
                if let Some(c) = req.cookie {
                    b = b.set("Cookie", c);
                }
                b.call()
            }
        };
        let (status, r) = match res {
            Ok(r) => (r.status(), r),
            Err(ureq::Error::Status(code, r)) => (code, r),
            Err(e) => return Err(NetErr::Transport(e.to_string())),
        };
        // every value of every header, in wire order: cookie_value needs
        // all Set-Cookie lines, not just the first
        let mut headers: Vec<(String, String)> = Vec::new();
        for name in r.headers_names() {
            for v in r.all(&name) {
                headers.push((name.clone(), v.to_string()));
            }
        }
        let body = r.into_string().unwrap_or_default();
        Ok(Resp {
            status,
            headers,
            body,
        })
    }

    /// Streaming GET to a file (bpe `_fetch_to_file` 1099-1146 / pe
    /// `_pro_fetch_stream` 536-618): 2xx -> dest created/truncated and filled
    /// in 256 KiB reads with on_progress(done, content_length) after each
    /// chunk; non-2xx -> whole body read back as the error detail (capped
    /// ~2000 chars, callers re-extract via detail_from_body); mid-stream
    /// failure -> Transport with the partial file left on disk for the caller
    /// to rm (py's caller does the same). `dest`'s parent dir is the caller's
    /// job (py's .part dance lives caller-side).
    pub fn get_to(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        dest: &std::path::Path,
        on_progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<Streamed, StreamErr> {
        use std::io::{Read as _, Write as _};
        let mut req = self.agent.get(url);
        for (k, v) in headers {
            req = req.set(k, v);
        }
        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, resp)) => {
                // non-2xx: headers + raw body back as data (pe's DAILY_CAP_RE
                // reads the body off this, so nothing is thrown away)
                let hdrs = resp_headers(&resp);
                let mut body = String::new();
                let mut r = resp.into_reader();
                let _ = r.read_to_string(&mut body);
                if body.chars().count() > 2000 {
                    body = body.chars().take(2000).collect();
                }
                return Err(StreamErr::Status(code, hdrs, body));
            }
            Err(e) => return Err(StreamErr::Transport(e.to_string())),
        };
        let status = resp.status();
        let hdrs = resp_headers(&resp);
        let content_length = hdrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse::<u64>().ok());
        let mut reader = resp.into_reader();
        let mut file = std::fs::File::create(dest)
            .map_err(|e| StreamErr::Transport(format!("{}: {e}", dest.display())))?;
        let mut buf = [0u8; 262_144]; // py STREAM_CHUNK / bpe's 256 KiB reads
        let mut done: u64 = 0;
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| StreamErr::Transport(e.to_string()))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(|e| {
                StreamErr::Transport(format!("{}: {e}", dest.display()))
            })?;
            done += n as u64;
            on_progress(done, content_length);
        }
        Ok(Streamed {
            status,
            headers: hdrs,
            nbytes: done,
            content_length,
        })
    }
}

/// One HTTP response with its headers kept. The `get_raw` & friends
/// collapse to `(status, body)`; the login dance needs the Set-Cookie and
/// Location headers, so `Http::request` returns this instead.
pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Resp {
    /// Case-insensitive header lookup (first match wins).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The value of `name` in the last matching `Set-Cookie` header (jar
    /// semantics: a later Set-Cookie for the same name overwrites an
    /// earlier one). The value runs up to the first `;`, so the cookie
    /// attributes are dropped.
    pub fn cookie_value(&self, name: &str) -> Option<String> {
        let mut found = None;
        for (k, v) in &self.headers {
            if !k.eq_ignore_ascii_case("set-cookie") {
                continue;
            }
            let val = v.as_str();
            if let Some(eq) = val.find('=') {
                let (n, v2) = (&val[..eq], &val[eq + 1..]);
                if n.trim().eq_ignore_ascii_case(name) {
                    found = Some(v2.split(';').next().unwrap_or("").trim().to_string());
                }
            }
        }
        found.filter(|s| !s.is_empty())
    }
}

/// One request description for `Http::request`. `method` is `&'static str`
/// because ureq's RequestBuilder demands it.
pub struct Req<'a> {
    pub method: &'static str,
    pub url: &'a str,
    /// Present -> the request carries this body; `content_type` names it
    /// (else ureq's send default applies).
    pub body: Option<&'a str>,
    pub content_type: Option<&'a str>,
    pub headers: Vec<(&'a str, &'a str)>,
    /// Extra `Cookie` header value (the auth dance's manual jar).
    pub cookie: Option<&'a str>,
    /// Answer the 3xx as-is instead of following (the authorize hop).
    pub no_follow: bool,
}

// --------------------------------------------------------------------------
// streaming GET-to-file (bpe _fetch_to_file 1099-1146 / pe _pro_fetch_stream
// 536-618)
// --------------------------------------------------------------------------

/// A successful `Http::get_to`: status + every response header in wire
/// order, bytes written, and the parsed Content-Length (py reads
/// `int(resp.headers.get("Content-Length") or 0)` — absent means None here;
/// an unparseable value also lands here).
#[derive(Debug)]
pub struct Streamed {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub nbytes: u64,
    pub content_length: Option<u64>,
}

/// get_to failure. bpe's http_send never raises on HTTP status, so a non-2xx
/// reply — status + headers + raw body text capped ~2000 chars — and
/// transport failures both ride back as data.
#[derive(Debug)]
pub enum StreamErr {
    /// Non-2xx: status + response headers + body detail.
    Status(u16, Vec<(String, String)>, String),
    /// Socket/read failure (the partial file stays on disk; callers rm it).
    Transport(String),
}

impl StreamErr {
    pub fn status(&self) -> Option<u16> {
        match self {
            StreamErr::Status(c, _, _) => Some(*c),
            StreamErr::Transport(_) => None,
        }
    }

    /// Case-insensitive header lookup on the Status variant (pe's 429 path
    /// reads Retry-After off this).
    pub fn header(&self, name: &str) -> Option<&str> {
        match self {
            StreamErr::Transport(_) => None,
            StreamErr::Status(_, hdrs, _) => hdrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str()),
        }
    }
}

impl std::fmt::Display for StreamErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StreamErr::Status(c, hdrs, detail) => {
                write!(f, "HTTP {c}")?;
                // Retry-After rides the display (pe's 429 handling honours it)
                if let Some((_, v)) = hdrs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
                {
                    write!(f, ": {v}")?;
                }
                write!(f, ": {}", if detail.is_empty() { "(no detail)" } else { detail })
            }
            StreamErr::Transport(e) => write!(f, "{e}"),
        }
    }
}

/// Wire-order (name, value) pairs off a ureq response, every value of
/// repeated names kept — the same walk Http::request does.
fn resp_headers(resp: &ureq::Response) -> Vec<(String, String)> {
    let mut hdrs = Vec::new();
    for name in resp.headers_names() {
        for v in resp.all(&name) {
            hdrs.push((name.clone(), v.to_string()));
        }
    }
    hdrs
}

/// Percent-encode everything outside the unreserved set — Python's
/// `urllib.parse.quote(s, safe="")`, which is what the pyw used for every
/// query value it built (resolve urls, search terms).
pub fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_lookup_is_case_insensitive() {
        let r = Resp {
            status: 200,
            headers: vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                ("X-Client-Tab-Id".to_string(), "abc".to_string()),
            ],
            body: String::new(),
        };
        assert_eq!(r.header("content-type"), Some("application/json"));
        assert_eq!(r.header("X-CLIENT-TAB-ID"), Some("abc"));
        assert_eq!(r.header("Retry-After"), None);
    }

    #[test]
    fn cookie_value_last_match_wins_and_segments_drop() {
        let r = Resp {
            status: 200,
            headers: vec![
                ("Set-Cookie".to_string(), "beatport_account_session=first; Path=/".to_string()),
                ("Set-Cookie".to_string(), "other=x".to_string()),
                ("set-cookie".to_string(), "beatport_account_session=second; Path=/".to_string()),
            ],
            body: String::new(),
        };
        assert_eq!(
            r.cookie_value("beatport_account_session").as_deref(),
            Some("second")
        );
        // a later empty Set-Cookie wins the jar, then filters out
        let r2 = Resp {
            status: 200,
            headers: vec![
                ("Set-Cookie".to_string(), "beatport_account_session=second".to_string()),
                ("Set-Cookie".to_string(), "beatport_account_session=".to_string()),
            ],
            body: String::new(),
        };
        assert_eq!(r2.cookie_value("beatport_account_session"), None);
    }

    #[test]
    fn pct_encode_unreserved_only() {
        assert_eq!(pct_encode("aAbB0-9_.~"), "aAbB0-9_.~");
        assert_eq!(pct_encode("a b&c=d"), "a%20b%26c%3Dd");
    }

    #[test]
    fn stream_err_header_and_display() {
        let e = StreamErr::Status(
            429,
            vec![
                ("Content-Type".to_string(), "text/html".to_string()),
                ("Retry-After".to_string(), "30".to_string()),
            ],
            "daily cap reached".to_string(),
        );
        assert_eq!(e.status(), Some(429));
        assert_eq!(e.header("retry-after"), Some("30")); // case-insensitive like Resp::header
        assert_eq!(e.header("Content-Length"), None);
        // Retry-After rides the display (pe's 429 handling reads it off the error)
        assert_eq!(e.to_string(), "HTTP 429: 30: daily cap reached");
        let t = StreamErr::Transport("connection reset".to_string());
        assert_eq!(t.status(), None);
        assert_eq!(t.header("retry-after"), None);
        assert_eq!(t.to_string(), "connection reset");
        let e2 = StreamErr::Status(403, vec![], String::new());
        assert_eq!(e2.to_string(), "HTTP 403: (no detail)");
    }
}