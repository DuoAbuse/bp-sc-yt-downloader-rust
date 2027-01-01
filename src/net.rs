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
        Self { agent }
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