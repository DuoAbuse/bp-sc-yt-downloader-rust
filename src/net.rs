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
    /// Deviation from the py `http_send`: no 429/5xx retry loop here; the
    /// login dance wraps this with its own retry when it needs one.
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
}