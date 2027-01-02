//! SoundCloud public-API client — the pyw's `sc_track_meta` / `sc_oembed_title`
//! / `sc_api_client_id` trio (beatport-downloader.pyw 2614–2907), ported.
//!
//! Web URLs go through `/resolve`, not oEmbed: resolve answers the full track
//! object — id, duration, publisher_metadata — for DRM tracks too, none of
//! which oEmbed carries. oEmbed stays as the fallback when resolve misses
//! (title + author only, no duration). The api-v2 endpoints reject requests
//! without the public web client_id, which is scraped from SoundCloud's JS
//! assets the same way yt-dlp does; SoundCloud rotates it, so a 401/403 drops
//! the cached id and re-scrapes once.
//!
//! The pyw stashed `{id, artist, isrc, year}` per URL in a module-global
//! `_SC_PM` for the router; here the whole answer comes back in `ScMeta` and
//! the caller carries it on the entry.

use std::sync::Mutex;

use serde_json::Value;

use crate::net::{self, Http, NetErr};

const UA: &str = "Mozilla/5.0";
const ARTWORK_SIZE: u32 = 300;

/// Everything one resolve answered, in the shapes the router/gate read.
/// id keys the compare strip's cover slot and year/permalink/artwork_url
/// feed the table + cover embed in phase 3 - written now, read later.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct ScMeta {
    /// api-v2 track id (stringified; the compare strip's cover slot keys on it).
    pub id: Option<String>,
    pub title: String,
    /// The uploader's username (user.username) — not necessarily the act.
    pub author: String,
    /// Duration in seconds; None when the API didn't say (oEmbed never does).
    pub duration_s: Option<f64>,
    /// publisher_metadata.artist — the real credit line ("Anderex, Toxic
    /// Machinery"), often nothing like the uploader. "" when absent.
    pub artist: String,
    pub isrc: String,
    /// Upload year from published_at / release_date / created_at.
    pub year: String,
    /// Full upload date (YYYYMMDD) from the same field; "" when absent.
    /// The YT-fallback stamp writes it as the date tag.
    pub date: String,
    /// Go+/DRM catalog track: api-v2 serves only encrypted-hls
    /// transcodings (cbc-/ctr-encrypted-hls), so yt-dlp without a
    /// subscription sees nothing but the 30s preview and the row routes
    /// straight to the YouTube retry. pyw discovers this at download time
    /// ("Requested format is not available"); the resolve knows it up front.
    pub go_plus: bool,
    pub permalink: Option<String>,
    /// Square tWxH jpg variant of artwork_url, None when the track has none.
    pub artwork_url: Option<String>,
}

pub struct ScClient {
    http: Http,
    client_id: Mutex<Option<String>>,
}

fn json_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// The stamp's date tag wants YYYYMMDD. The track target's date fields
/// arrive in two shapes: ISO `2024-05-13T00:00:00Z` (published_at) and the
/// US `06/01/2026 00:00:00` (release_date on the scraped-id target -
/// Neckdivers reads 06/01/2026 for June 1). Normalize both; anything else
/// is "".
fn compact_date(s: &str) -> String {
    if s.len() < 10 {
        return String::new();
    }
    let head = &s[..10];
    let hb = head.as_bytes();
    let digits_or = |sep: u8| hb.iter().all(|b| b.is_ascii_digit() || *b == sep);
    if hb[4] == b'-' && hb[7] == b'-' && digits_or(b'-') {
        format!("{}{}{}", &head[..4], &head[5..7], &head[8..10])
    } else if hb[2] == b'/' && hb[5] == b'/' && digits_or(b'/') {
        format!("{}{}{}", &head[6..10], &head[..2], &head[3..5])
    } else {
        String::new()
    }
}

impl ScClient {
    pub fn new() -> Self {
        Self {
            http: Http::new(),
            client_id: Mutex::new(None),
        }
    }

    /// Drop the cached client_id so the next call re-scrapes a fresh one.
    /// SoundCloud rotates it; a stale id makes api-v2 answer 401/403 for the
    /// whole session (and every track silently falls back to slow oEmbed).
    fn invalidate_client_id(&self) {
        if let Ok(mut g) = self.client_id.lock() {
            *g = None;
        }
    }

    /// SoundCloud's public web client_id, scraped from its JS assets.
    fn api_client_id(&self) -> Result<String, String> {
        if let Ok(g) = self.client_id.lock()
            && let Some(cid) = g.clone() {
                return Ok(cid);
            }
        let hdrs = [("User-Agent", UA)];
        let webpage = self
            .http
            .get_text("https://soundcloud.com/", &hdrs)
            .map_err(|e| format!("scrape webpage: {e}"))?;
        let src_re = regex::Regex::new(r#"<script[^>]+src="([^"]+)""#)
            .map_err(|e| e.to_string())?;
        let cid_re =
            regex::Regex::new(r#"client_id\s*:\s*"([0-9a-zA-Z]{32})""#)
                .map_err(|e| e.to_string())?;
        let mut srcs: Vec<String> = src_re
            .captures_iter(&webpage)
            .map(|c| c[1].to_string())
            .collect();
        srcs.reverse(); // pyw: reversed(re.findall(...)) — newest assets first
        for src in srcs {
            let url = if src.starts_with("http") {
                src.clone()
            } else {
                format!("https://soundcloud.com{src}")
            };
            let script = match self.http.get_text(&url, &hdrs) {
                Ok(s) => s,
                Err(_) => continue,
            };
            if let Some(m) = cid_re.captures(&script) {
                let cid = m[1].to_string();
                if let Ok(mut g) = self.client_id.lock() {
                    *g = Some(cid.clone());
                }
                return Ok(cid);
            }
        }
        Err("could not find SoundCloud client id".into())
    }

    /// GET one api-v2 target with the client_id appended (the resolve target
    /// already carries ?url=... — a second "?" would swallow the client_id
    /// into the url value and resolve would miss). 401/403 → drop the cached
    /// id and retry once with a freshly scraped one.
    fn fetch_track(&self, target: &str) -> Result<Value, NetErr> {
        let mut first = true;
        loop {
            let cid = self.api_client_id().map_err(NetErr::Transport)?;
            let sep = if target.contains('?') { '&' } else { '?' };
            let url = format!("{target}{sep}client_id={cid}");
            let (status, body) = self
                .http
                .get_raw(&url, &[("User-Agent", UA)])
                .map_err(|e| NetErr::Transport(e.to_string()))?;
            if (status == 401 || status == 403) && first {
                first = false;
                self.invalidate_client_id();
                continue;
            }
            if status >= 400 {
                return Err(NetErr::Status(status, body));
            }
            return serde_json::from_str(&body).map_err(|e| NetErr::Transport(e.to_string()));
        }
    }

    /// (title, author) of a SoundCloud track via the public oEmbed endpoint —
    /// works for DRM-protected tracks, which full extraction refuses. Never
    /// fails: ("", "") on any transport error (a dead permalink 404s oEmbed
    /// as easily as resolve).
    pub fn oembed_title(&self, url: &str) -> (String, String) {
        let q = net::pct_encode(url);
        let req = format!("https://soundcloud.com/oembed?format=json&url={q}");
        let Ok(v) = self.http.get_json(&req, &[("User-Agent", UA)]) else {
            return (String::new(), String::new());
        };
        (
            json_str(v.get("title")).trim().to_string(),
            json_str(v.get("author_name")).trim().to_string(),
        )
    }

    /// The full resolve for one URL (web URL or api-v2 track URL), with the
    /// oEmbed fallback. Never errors: a dead/private/odd URL yields an empty
    /// title — the no-title signal every caller already handles.
    pub fn track_meta(&self, url: &str) -> ScMeta {
        // A tracks/ URL - web form (soundcloud.com/tracks/ID) or api-v2 -
        // carries the id, so hit the api-v2 track target directly; the
        // /resolve?url= endpoint 404s on the web tracks/ form (and oEmbed
        // with it), which used to drop every pasted web link to no-title.
        // Other permalinks still go through /resolve?url=...
        let target = match regex::Regex::new(r"soundcloud\.com/tracks/(\d+)") {
            Ok(re) => re
                .captures(url)
                .map(|c| format!("https://api-v2.soundcloud.com/tracks/{}", &c[1])),
            Err(_) => None,
        };
        let target = target.unwrap_or_else(|| {
            let q = net::pct_encode(url);
            format!("https://api-v2.soundcloud.com/resolve?url={q}")
        });

        let d = self.fetch_track(&target).unwrap_or(Value::Null);
        if !d.is_null() && !json_str(d.get("title")).trim().is_empty() {
            let pm = d.get("publisher_metadata").filter(|v| !v.is_null());
            let artist = json_str(pm.and_then(|p| p.get("artist"))).trim().to_string();
            // published_at is the track's own publish date; release_date /
            // created_at as fallbacks.
            let pub_ = json_str(
                d.get("published_at")
                    .or_else(|| d.get("release_date"))
                    .or_else(|| d.get("created_at")),
            );
            let date = compact_date(pub_.trim());
            let year = date.get(..4).unwrap_or_default().to_string();
            // Go+/DRM: the transcodings are encrypted-hls streams — no
            // subscription, yt-dlp gets only the 30s preview (pyw's runtime
            // "Requested format is not available" signal, known here at
            // plan time from the resolve). The target wraps them under
            // `media.transcodings` - an object property, not a media array
            // (Neckdivers and CHERRY BLOSSOM both answer six
            // cbc/ctr-encrypted-hls entries there); a bare media array is
            // accepted as the fallback shape.
            let go_plus = d
                .get("media")
                .and_then(|m| {
                    m.get("transcodings")
                        .and_then(|t| t.as_array())
                        .or_else(|| m.as_array())
                })
                .map(|ts| {
                    ts.iter().any(|tc| {
                        json_str(tc.get("format").and_then(|f| f.get("protocol")))
                            .contains("encrypted")
                    })
                })
                .unwrap_or(false);
            let dur = d.get("duration").and_then(|v| v.as_f64()).filter(|d| *d != 0.0);
            let author = json_str(d.get("user").and_then(|u| u.get("username")))
                .trim()
                .to_string();
            let artwork = json_str(d.get("artwork_url"))
                .trim()
                .to_string()
                .replace("-large.jpg", &format!("-t{ARTWORK_SIZE}x{ARTWORK_SIZE}.jpg"))
                .replace("-large.png", &format!("-t{ARTWORK_SIZE}x{ARTWORK_SIZE}.png"));
            let permalink = json_str(d.get("permalink_url")).trim().to_string();
            return ScMeta {
                id: match d.get("id") {
                    Some(v) if !v.is_null() => Some(json_str(Some(v))),
                    _ => None,
                },
                title: json_str(d.get("title")).trim().to_string(),
                author,
                duration_s: dur.map(|ms| ms / 1000.0),
                artist,
                isrc: json_str(pm.and_then(|p| p.get("isrc"))).trim().to_string(),
                year,
                date,
                go_plus,
                permalink: (!permalink.is_empty()).then_some(permalink),
                artwork_url: (!artwork.is_empty()).then_some(artwork),
            };
        }
        // resolve miss (dead/private/odd URL) -> the old oEmbed path
        let (title, author) = self.oembed_title(url);
        ScMeta {
            title,
            author,
            duration_s: None,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pct_encode_matches_python_quote_safe_empty() {
        assert_eq!(net::pct_encode("a b/c"), "a%20b%2Fc");
        assert_eq!(net::pct_encode("https://x.dev/a?b=c&d=e"), "https%3A%2F%2Fx.dev%2Fa%3Fb%3Dc%26d%3De");
        assert_eq!(net::pct_encode("ü"), "%C3%BC");
        assert_eq!(net::pct_encode("-_.~AZaz09"), "-_.~AZaz09");
    }

    #[test]
    fn compact_date_shapes() {
        assert_eq!(compact_date("2024-05-13T00:00:00Z"), "20240513");
        assert_eq!(compact_date("06/01/2026 00:00:00"), "20260601");
        assert_eq!(compact_date("09/11/2026 00:00:00"), "20260911");
        assert_eq!(compact_date("2026-06-01"), "20260601");
        assert_eq!(compact_date("20260601"), "");
        assert_eq!(compact_date(""), "");
        assert_eq!(compact_date("not a date at all"), "");
    }

    /// Live smoke: resolve one known track (real SC permalink from the
    /// regression corpus). Any path - api-v2 resolve or the oEmbed
    /// fallback - answers with a title, so the old `title || id.is_none()`
    /// assert passed even on a total miss; it now demands the title. Run
    /// with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn live_resolve_track() {
        let sc = ScClient::new();
        let meta = sc.track_meta(
            "https://soundcloud.com/samuel-moriero/samuel-moriero-watch-out-2",
        );
        assert!(!meta.title.is_empty(), "resolve or oembed must title it");
    }

    /// The web tracks/ form resolves through the api-v2 track target: the
    /// /resolve?url= endpoint (and oEmbed) 404 on it, so before the target
    /// regex knew the web form every pasted tracks/ link came back no-title.
    #[test]
    #[ignore]
    fn live_resolve_tracks_form() {
        let sc = ScClient::new();
        let meta = sc.track_meta("https://soundcloud.com/tracks/2303196062");
        assert!(!meta.title.is_empty(), "tracks/ form must resolve by id");
        assert_eq!(meta.title, "SEXY KICKS");
    }

    /// A Go+ catalog track flags at plan time: Neckdivers serves only
    /// cbc/ctr-encrypted-hls transcodings under media.transcodings, and
    /// its release_date reads 06/01/2026 (US shape) for June 1.
    #[test]
    #[ignore]
    fn live_go_plus_flags_encrypted_transcodings() {
        let sc = ScClient::new();
        let meta = sc.track_meta("https://soundcloud.com/tracks/2330927591");
        assert_eq!(meta.title, "Neckdivers");
        assert!(meta.go_plus, "Go+ track must flag");
        assert_eq!(meta.date, "20260601");
        assert_eq!(meta.year, "2026");
    }
}