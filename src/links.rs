//! Pasted-text link parsing: the rail url box takes whatever the user pasted
//! (one link, a column of links, comma/space separated) and yields the
//! recognised beatport / soundcloud / youtube URLs in order, de-duplicated.
//! The pyw fed yt-dlp flat playlists; the spine recognises the three hosts
//! directly and lets the resolver do the rest.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LinkKind {
    Beatport,
    SoundCloud,
    YouTube,
}

impl LinkKind {
    /// Kind chip for the log/planbar (phase 3); the matcher's events
    /// spell the hosts out for now.
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            LinkKind::Beatport => "bp",
            LinkKind::SoundCloud => "sc",
            LinkKind::YouTube => "yt",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ParsedLink {
    pub kind: LinkKind,
    pub url: String,
}

/// Host of a URL, tolerating a missing scheme ("www.beatport.com/track/x").
fn host_of(s: &str) -> Option<String> {
    let rest = match s.find("://") {
        Some(i) => &s[i + 3..],
        None => s,
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let host = host.rsplit('@').next().unwrap_or(""); // user:pass@host
    let host = host.split(':').next().unwrap_or(""); // strip :port
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

fn classify(url: &str) -> Option<LinkKind> {
    let host = host_of(url)?;
    let host = host.trim_start_matches("www.");
    if host == "beatport.com" || host.ends_with(".beatport.com") {
        Some(LinkKind::Beatport)
    } else if host == "soundcloud.com" || host.ends_with(".soundcloud.com") {
        Some(LinkKind::SoundCloud)
    } else if host == "youtu.be"
        || host == "youtube.com"
        || host == "music.youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtube-nocookie.com"
    {
        Some(LinkKind::YouTube)
    } else {
        None
    }
}

/// Split pasted text into candidate tokens: whitespace, commas and
/// semicolons all separate. Bare "www.x/…" gets https:// prepended.
pub fn parse_urls(text: &str) -> Vec<ParsedLink> {
    let mut out: Vec<ParsedLink> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for tok in text.split([' ', '\t', '\n', '\r', ',', ';']) {
        let tok = tok.trim();
        if tok.is_empty() {
            continue;
        }
        let url = if tok.contains("://") {
            tok.to_string()
        } else if tok.starts_with("www.") {
            format!("https://{tok}")
        } else if tok.starts_with("youtu.be/") {
            format!("https://{tok}") // bare YT short link, scheme-less
        } else {
            continue; // not a URL we can place
        };
        let Some(kind) = classify(&url) else { continue };
        if seen.iter().any(|s| s == &url) {
            continue;
        }
        seen.push(url.clone());
        out.push(ParsedLink { kind, url });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_paste_keeps_order_and_drops_dups() {
        let text = "https://soundcloud.com/artist/track\n\
                    https://www.beatport.com/track/x/12345\n\
                    https://soundcloud.com/artist/track\n\
                    youtu.be/dQw4w9WgXcQ\n\
                    some garbage line";
        let got = parse_urls(text);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].kind, LinkKind::SoundCloud);
        assert_eq!(got[1].kind, LinkKind::Beatport);
        assert_eq!(got[2].kind, LinkKind::YouTube);
    }

    #[test]
    fn bare_www_and_scheme_less() {
        let got = parse_urls("www.soundcloud.com/a/b https://m.youtube.com/watch?v=x");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].url, "https://www.soundcloud.com/a/b");
        assert_eq!(got[1].kind, LinkKind::YouTube);
    }

    #[test]
    fn ports_and_userinfo() {
        assert_eq!(host_of("https://beatport.com:443/track/x"), Some("beatport.com".into()));
        assert_eq!(host_of("https://u:p@soundcloud.com/x"), Some("soundcloud.com".into()));
    }
}