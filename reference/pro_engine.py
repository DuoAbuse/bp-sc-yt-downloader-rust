#!/usr/bin/env python3
# -*- coding: utf-8 -*-
r"""pro_engine.py — Beatport Downloader GUI · lane-1 engine (PRO demo tier)

Headless Python engine for https://beatport-downloader.com (the free PRO
demo tier: 50 downloads/day rolling-24h + 10 free FLAC/WAV per 24h), built
from the reverse-engineered spec in _research/PRO_API_SPEC.md.

Companion module to beatport_engine.py (lane 2, own Beatport Streaming
account via the v4 API). Shares its HTTP layer, naming, tagging and
ffprobe helpers; the GUI imports whichever source the user picked.

Python IS the download engine (browser-mode equivalent, spec §5 STEP 6):
sign-download -> fetch stream_url -> save -> tag -> bookkeeping. The
WebSocket /ws/client is progress telemetry only and is skipped.

Session model: one-time signup (Turnstile-sensitive — spec §2.4), then
reuse. Token+cookie persist in beatport-pro-session.json;
--import-session TOKEN --cookie VALUE ingests a browser-harvested pair.

CLI examples
    python pro_engine.py --probe
    python pro_engine.py --import-session TOK --cookie VAL
    python pro_engine.py --demo-signup me@example.com [--cf-token T]
    python pro_engine.py --me
    python pro_engine.py --search "body high" --limit 10
    python pro_engine.py --chart                    # manifest list
    python pro_engine.py --chart techno --top 5 --folder D:\Music\Beatport
    python pro_engine.py --download 18920114 31369427 --format FLAC
    python pro_engine.py --url https://beatport.com/... --format FLAC
    python pro_engine.py --turnstile-check          # OQ-3, opt-in

Stdlib urllib + lazy mutagen/ffmpeg, mirroring beatport_engine.py.
"""

import argparse
import http.client
import http.cookiejar
import json
import os
import random
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

import beatport_engine as bpe
from beatport_engine import (
    BPError, _detail_from_body, http_send, throttle,
    safe_name, artist_names, track_title, build_filename,
    tag_file, ffprobe_report, probe_line, find_ffprobe,
    TIMEOUT, APP_DIR,
)

# --------------------------------------------------------------------------
# constants
# --------------------------------------------------------------------------

ENGINE_VERSION = "0.1.0"

PRO_BASE = "https://beatport-downloader.com"
PRO_TOKEN_FILE = os.path.join(APP_DIR, "beatport-pro-session.json")
SESSION_COOKIE = "beatport_account_session"
TAB_ID = str(uuid.uuid4())          # X-Client-Tab-Id, per process (spec §1)
PRO_UA = "BeatportDownloaderGUI/%s (lane1 PRO engine; Windows)" % ENGINE_VERSION

FORMAT_EXT = {
    "FLAC": "flac", "WAV": "wav", "AIFF": "aiff", "AIF": "aiff",
    "MP3": "mp3", "MP3_320": "mp3", "MP3_192": "mp3",
    "AAC_128": "m4a", "AAC_256": "m4a", "AAC_320": "m4a", "ALAC": "m4a",
}
FLAC_FORMATS = {"FLAC", "WAV", "AIFF", "AIF"}
ULTRA_PLANS = {"ultra", "enterprise", "studio", "vip", "vip_lifetime", "pro_lifetime"}
HQ_PLANS = {"high", "hq", "pro"}

# spec §4.3 error-text matchers
FLAC_LIMIT_RE = re.compile(r"flac|lossless|10 of your free|25 of your daily", re.I)
DAILY_CAP_RE = re.compile(r"daily download quota|daily demo download quota|quota exceeded", re.I)
TURNSTILE_RE = re.compile(r"turnstile|captcha", re.I)

STREAM_CHUNK = 262144
STREAM_MAX_ATTEMPTS = 4


# --------------------------------------------------------------------------
# errors
# --------------------------------------------------------------------------

class ProError(BPError):
    """Base for lane-1 engine errors."""


class ProApiError(ProError):
    def __init__(self, status, detail, url="", obj=None):
        super(ProApiError, self).__init__("HTTP %s: %s" % (status, detail or "(no detail)"))
        self.status = status
        self.detail = detail or ""
        self.url = url
        self.obj = obj


class ProAuthError(ProError):
    pass


class ProTurnstileError(ProError):
    pass


class ProQuotaError(ProError):
    """Daily cap reached — halt the whole batch (no downgrade)."""


# --------------------------------------------------------------------------
# session store
# --------------------------------------------------------------------------

def _load_session(path=PRO_TOKEN_FILE):
    try:
        with open(path, "r", encoding="utf-8") as f:
            obj = json.load(f)
        return obj if isinstance(obj, dict) else {}
    except (OSError, ValueError):
        return {}


def _save_session(sess, path=PRO_TOKEN_FILE):
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(sess, f, indent=2)
    os.replace(tmp, path)


def _make_jar(cookie_value=None):
    """CookieJar pre-seeded with the harvested beatport_account_session."""
    jar = http.cookiejar.CookieJar()
    if cookie_value:
        c = http.cookiejar.Cookie(
            0, SESSION_COOKIE, cookie_value,
            None, False, "beatport-downloader.com", True, True,
            "/", True, True, None, True, None, None, {}, False,
        )
        # A fresh jar's _cookies is empty — setdefault, or the first
        # cookie-seeded client KeyErrors (2.2.2: the in-app sign-up path
        # is the first to build one with a harvested cookie; every
        # earlier client let the jar learn it from Set-Cookie headers).
        jar._cookies.setdefault("beatport-downloader.com", {}) \
            .setdefault("/", {})[SESSION_COOKIE] = c
    return jar


# --------------------------------------------------------------------------
# client
# --------------------------------------------------------------------------

class ProClient:
    """beatport-downloader.com REST client (spec §1/§3).

    Every call carries Content-Type json, X-Client-Tab-Id, the session
    cookie, and (when a token exists) Authorization: Bearer +
    X-Session-Token — the triple-send the web client uses.
    """

    def __init__(self, token=None, cookie=None, log=None, throttle_min=0.4,
                 tab_id=TAB_ID, session_path=PRO_TOKEN_FILE):
        self.token = token or None
        self.cookie = cookie or None
        self.jar = _make_jar(self.cookie)
        self.tab_id = tab_id
        self.log = log or (lambda m: None)
        self.throttle_min = throttle_min
        self.session_path = session_path

    # -- plumbing -----------------------------------------------------------

    def _headers(self):
        h = {"Content-Type": "application/json", "Accept": "application/json",
             "X-Client-Tab-Id": self.tab_id, "User-Agent": PRO_UA}
        if self.token:
            h["Authorization"] = "Bearer " + self.token
            h["X-Session-Token"] = self.token
        return h

    def _persist_cookie(self):
        """If the server rotated the session cookie, remember the new value."""
        for c in self.jar:
            if c.name == SESSION_COOKIE and c.value and c.value != self.cookie:
                self.cookie = c.value
                return True
        return False

    def save_session(self, **extra):
        sess = {"token": self.token, "cookie": self.cookie,
                "tab_id": self.tab_id, "saved_at": time.time()}
        sess.update(extra)
        _save_session(sess, self.session_path)

    def _request(self, method, path, body=None, params=None):
        url = PRO_BASE + path
        if params:
            url += ("&" if "?" in url else "?") + urllib.parse.urlencode(params)
        data = json.dumps(body).encode("utf-8") if body is not None else None
        status, headers, raw = http_send(method, url, headers=self._headers(),
                                         data=data, jar=self.jar,
                                         min_interval=self.throttle_min)
        obj = None
        if raw:
            try:
                obj = json.loads(raw.decode("utf-8", "replace"))
            except ValueError:
                obj = raw.decode("utf-8", "replace")
        self._persist_cookie()
        if status >= 400:
            raise ProApiError(status, _detail_from_body(raw), url, obj)
        return status, headers, obj

    def get(self, path, params=None):
        return self._request("GET", path, params=params)[2]

    def post(self, path, body=None):
        return self._request("POST", path, body=body if body is not None else {})[2]

    # -- account / config -----------------------------------------------------

    def me(self):
        return self.get("/api/account/me")

    def public_config(self):
        return self.get("/api/public-config")

    def plans(self):
        return self.get("/api/billing/plans")

    def account_downloads(self):
        return self.get("/api/account/downloads")

    # -- catalog ----------------------------------------------------------------

    def search(self, q, type_="tracks", page=1, per_page=25):
        return self.get("/api/search", {"q": q, "type": type_,
                                        "page": page, "per_page": per_page})

    def resolve_url(self, url):
        return self.post("/api/beatport/resolve-url", {"url": url})

    def top100_manifest(self):
        return self.get("/data/top100/manifest.json")

    def top100_chart(self, slug):
        return self.get("/data/top100/%s.json" % urllib.parse.quote(slug))

    # -- tracks / file delivery (critical path, spec §3.5) -----------------------

    def sign_download(self, track_id, fmt="FLAC", auto_fallback=True):
        return self.post("/api/tracks/%s/sign-download" % urllib.parse.quote(str(track_id)),
                         {"format": fmt, "auto_fallback": auto_fallback})

    def preview_location(self, track_id):
        """302 target of /api/tracks/{id}/preview (no-follow)."""
        url = PRO_BASE + "/api/tracks/%s/preview" % urllib.parse.quote(str(track_id))
        status, hdrs, raw = http_send("GET", url, headers=self._headers(),
                                      jar=self.jar, no_redirect=True,
                                      min_interval=self.throttle_min)
        if status in (301, 302, 303, 307, 308):
            return status, hdrs.get("Location") or ""
        return status, ""

    def artwork_bytes(self, url, artist="", title=""):
        params = {"url": url}
        if artist:
            params["artist"] = artist
        if title:
            params["title"] = title
        u = PRO_BASE + "/api/artwork/proxy?" + urllib.parse.urlencode(params)
        status, _h, raw = http_send("GET", u, headers=self._headers(), jar=self.jar,
                                    min_interval=self.throttle_min)
        if status >= 400:
            raise ProApiError(status, _detail_from_body(raw), u)
        return raw

    # -- queue bookkeeping (best effort, spec §3.3 STEP 5) -------------------------

    def queue_add(self, track, fmt, quality="24-bit"):
        return self.post("/api/queue/add", {
            "track_id": str(track.get("id") or track.get("track_id") or ""),
            "title": track.get("title"), "artist": track.get("artist"),
            "label": track.get("label"), "format": fmt, "quality": quality,
            "clear_completed": False,
        })

    def queue_control(self, action, job_id=None, **extra):
        body = {"action": action}
        if job_id:
            body["job_id"] = job_id
        body.update(extra)
        return self.post("/api/queue/control", body)

    # -- auth / signup ---------------------------------------------------------------

    def login(self, email, password, cf=None):
        return _auth_request(self, "/api/account/login",
                             {"email": email, "password": password}, cf, "login")

    def register(self, email, password, cf=None, marketing=False):
        body = {"email": email, "password": password}
        if marketing:
            body["marketing_opt_in"] = True
        return _auth_request(self, "/api/account/register", body, cf, "register")

    def demo_signup(self, email, cf=None):
        return _auth_request(self, "/api/checkout/demo", {"email": email}, cf,
                             "demo checkout")

    def demo_verify(self, license_key, email=None):
        params = {"license_key": license_key, "plan": "demo"}
        if email:
            params["email"] = email
        return self.get("/api/checkout/verify-plan", params)


def _auth_request(client, path, body, cf, what):
    """POST an auth/signup endpoint, translating Turnstile rejections."""
    if cf:
        body["cf_turnstile_response"] = cf
    try:
        obj = client.post(path, body)
    except ProApiError as e:
        if e.status in (400, 401, 403) and TURNSTILE_RE.search(e.detail):
            raise ProTurnstileError(
                "%s: server wants a Turnstile token (%s). Options: (a) sign up "
                "once in a real browser, harvest token+cookie, then "
                "--import-session; (b) pass --cf-token from a live widget."
                % (what, e.detail[:120]))
        raise
    if not isinstance(obj, dict):
        raise ProAuthError("%s: unexpected response %r" % (what, str(obj)[:160]))
    return obj


def _store_auth_token(client, obj, what, **extra):
    token = obj.get("token") or obj.get("session_token")
    if not token:
        raise ProAuthError("%s ok but no token in response: %s"
                           % (what, json.dumps(obj)[:160]))
    client.token = token
    client.save_session(**extra)
    return token


# --------------------------------------------------------------------------
# plan / quota
# --------------------------------------------------------------------------

def _plan_from_me(me_obj):
    acct = (me_obj or {}).get("account") or {}
    sub = acct.get("subscription") or {}
    for v in (acct.get("plan_tier"), acct.get("plan"), sub.get("tier")):
        if isinstance(v, str) and v:
            return v.lower()
    return "demo"


def _pick(acct, sub, *keys):
    for k in keys:
        if isinstance(acct, dict) and acct.get(k) is not None:
            return acct[k]
        if isinstance(sub, dict) and sub.get(k) is not None:
            return sub[k]
    return None


def quota_view(me_obj):
    """Flatten the account object's quota fields (spec §2.2/§4.1)."""
    me = me_obj if isinstance(me_obj, dict) else {}
    acct = me.get("account") or {}
    sub = acct.get("subscription") or {}
    return {
        "authenticated": me.get("authenticated"),
        "plan": _plan_from_me(me),
        "email": acct.get("email"),
        "used_today": _pick(acct, sub, "downloads_today", "used_today"),
        "remaining_today": _pick(acct, sub, "remaining_today"),
        "daily_limit": _pick(acct, sub, "daily_limit"),
        "flac_used_today": _pick(acct, sub, "flac_downloads_today", "free_flac_used_today"),
        "flac_remaining_today": _pick(acct, sub, "free_flac_remaining_today"),
        "flac_daily_limit": _pick(acct, sub, "free_flac_daily_limit"),
        "bonus_daily": _pick(acct, sub, "bonus_daily_downloads"),
        "bonus_hq": _pick(acct, sub, "bonus_hq_downloads"),
        "bonus_ultra": _pick(acct, sub, "bonus_ultra_downloads"),
        "last_download_at": _pick(acct, sub, "last_download_at"),
        "max_quality": _pick(acct, sub, "max_quality"),
    }


def _downgrade_chain(plan):
    """Fallbacks after a refused FLAC (spec §4.3): plan-aware MP3 tier, then AAC."""
    plan = (plan or "demo").lower()
    if plan in ULTRA_PLANS or plan in HQ_PLANS:
        return ["MP3_320", "AAC_128"]
    return ["MP3_192", "AAC_128"]


# --------------------------------------------------------------------------
# track dict <-> search/chart/resolve normalization
# --------------------------------------------------------------------------

def track_from_result(r):
    """Normalize a /api/search or resolve-url result row (alias soup, spec §3.2)."""
    r = r if isinstance(r, dict) else {}
    tid = r.get("id") or r.get("track_id") or r.get("canonical_id")
    artists = r.get("artists")
    if isinstance(artists, list):
        names = []
        for a in artists:
            if isinstance(a, dict):
                if a.get("name"):
                    names.append(a["name"])
            elif a:
                names.append(str(a))
        aname = ", ".join(names)
    else:
        aname = r.get("artist") or r.get("primary_artist") or ""
    return {
        "id": str(tid) if tid is not None else None,
        "title": r.get("title") or r.get("name") or r.get("track_name") or r.get("full_title"),
        "mix_name": r.get("mix_name"),
        "artist": aname,
        "label": r.get("label"),
        "album": r.get("release") or r.get("release_name") or r.get("album"),
        "genre": r.get("genre"),
        "bpm": r.get("bpm"),
        "key": r.get("key") or r.get("key_camelot") or r.get("track_key"),
        "isrc": r.get("isrc"),
        "year": str(r.get("release_date") or r.get("publish_date") or "")[:4],
        "duration": r.get("duration") or r.get("duration_str"),
        "artwork_url": r.get("artwork_url") or r.get("image_url") or r.get("art_url"),
        "preview_url": r.get("preview_url") or r.get("sample_url"),
        "stream_url": r.get("stream_url"),
        "source": r.get("source") or r.get("audio_source"),
    }


def track_from_chart_entry(t):
    """Normalize a /data/top100/{slug}.json track entry."""
    t = t if isinstance(t, dict) else {}
    return {
        "id": str(t.get("track_id") or t.get("id") or ""),
        "title": t.get("title"),
        "mix_name": t.get("mix_name"),
        "artist": t.get("artist"),
        "label": t.get("label"),
        "bpm": t.get("bpm"),
        "key": t.get("key_camelot") or t.get("key"),
        "album": t.get("release"),
        "genre": t.get("genre"),
        "isrc": t.get("isrc"),
        "year": str(t.get("release_date") or "")[:4],
        "duration": t.get("duration"),
        "artwork_url": t.get("artwork_url"),
        "beatport_url": t.get("beatport_url") or t.get("url"),
        "source": "beatport",
    }


def meta_from_track_dict(t):
    """Track dict -> beatport_engine meta shape (for naming + tag_file)."""
    t = t if isinstance(t, dict) else {}
    artist = (t.get("artist") or "").strip() or "Unknown Artist"
    return {
        "name": t.get("title") or "untitled",
        "mix_name": t.get("mix_name") or "",
        "artists": [{"name": artist}],
        "release": {"name": t.get("album") or "",
                    "label": {"name": t.get("label") or ""}},
        "genre": {"name": t.get("genre") or ""},
        "key": {"name": t.get("key") or ""},
        "bpm": t.get("bpm"),
        "publish_date": t.get("year") or "",
        "isrc": t.get("isrc"),
    }


def _meta_from_headers(hl, fallback_meta):
    """x-track-* response headers (spec §3.5.4) win over the search fallback."""
    meta = json.loads(json.dumps(fallback_meta or {}))   # deep copy

    def g(name):
        # x-track-* header values arrive percent-encoded (spec §3.5.4)
        v = hl.get("x-track-" + name)
        if isinstance(v, str):
            v = urllib.parse.unquote(v).strip()
        else:
            v = None
        return v or None

    title, artist = g("title"), g("artist")
    if title:
        meta["name"] = title
        mn = meta.get("mix_name")
        if isinstance(mn, str) and mn and mn.lower() in title.lower():
            meta["mix_name"] = ""   # header title already carries the mix
    if artist:
        meta["artists"] = [{"name": artist}]
    release = meta.get("release") if isinstance(meta.get("release"), dict) else {}
    label_box = release.get("label") if isinstance(release.get("label"), dict) else {}
    if g("album"):
        release["name"] = g("album")
    if g("label"):
        label_box["name"] = g("label")
    release["label"] = label_box
    meta["release"] = release
    if g("genre"):
        meta["genre"] = {"name": g("genre")}
    if g("key"):
        meta["key"] = {"name": g("key")}
    if g("bpm"):
        meta["bpm"] = g("bpm")
    if g("year"):
        meta["publish_date"] = g("year")
    if g("isrc"):
        meta["isrc"] = g("isrc")
    return meta


# --------------------------------------------------------------------------
# stream fetch (critical path)
# --------------------------------------------------------------------------

def _pro_fetch_stream(url, client, dest, hooks=None, ctx=None, job_id=None):
    """GET a signed stream URL to dest via .part; slot-429 retry <= 4.

    Distinguishes spec §5 STEP 7: 429 with Retry-After (or no quota text)
    = slot contention (retry); quota text in the body = hard halt.
    Returns (headers_items_dict, nbytes, final_url).
    """
    full = url
    if job_id:
        full += ("&" if "?" in url else "?") + "job_id=" + urllib.parse.quote(job_id)
    hdrs = client._headers()
    hdrs["Accept"] = "*/*"
    total = None
    done = 0
    for attempt in range(1, STREAM_MAX_ATTEMPTS + 1):
        throttle(client.throttle_min)
        req = urllib.request.Request(full, headers=hdrs)
        opener = urllib.request.build_opener(
            urllib.request.HTTPCookieProcessor(client.jar))
        try:
            with opener.open(req, timeout=max(TIMEOUT, 300)) as resp:
                cl = resp.headers.get("Content-Length")
                if cl:
                    try:
                        total = int(cl)
                    except ValueError:
                        total = None
                done = 0
                with open(dest, "wb") as f:
                    while True:
                        chunk = resp.read(STREAM_CHUNK)
                        if not chunk:
                            break
                        f.write(chunk)
                        done += len(chunk)
                        if hooks and hooks.get("progress"):
                            hooks["progress"](done, total, ctx)
                if done <= 64:
                    try:
                        os.remove(dest)
                    except OSError:
                        pass
                    raise ProError("stream sanity: only %d bytes (spec: >64)" % done)
                return dict(resp.headers.items()), done, full
        except urllib.error.HTTPError as e:
            body = b""
            try:
                body = e.read()
            except Exception:
                pass
            detail = _detail_from_body(body)
            if DAILY_CAP_RE.search(detail):
                raise ProQuotaError("daily cap (HTTP %s): %s" % (e.code, detail))
            if e.code == 429 and attempt < STREAM_MAX_ATTEMPTS:
                ra = e.headers.get("Retry-After")
                wait = None
                if ra:
                    try:
                        wait = float(ra)
                    except ValueError:
                        wait = None
                if wait is None:
                    wait = attempt * 2.0
                wait = min(max(wait, 1.0), 120.0) + random.uniform(0, 0.5)
                client.log("  429 slot contention — waiting %.0fs (%d/%d)"
                           % (wait, attempt, STREAM_MAX_ATTEMPTS))
                time.sleep(wait)
                continue
            raise ProApiError(e.code, detail, full)
        except (OSError, http.client.IncompleteRead) as e:
            # socket stall / truncated chunked body — retry from zero
            try:
                os.remove(dest)
            except OSError:
                pass
            if attempt < STREAM_MAX_ATTEMPTS:
                client.log("  stream read error (%s) — retrying from scratch (%d/%d)"
                           % (e.__class__.__name__, attempt, STREAM_MAX_ATTEMPTS))
                time.sleep(attempt * 2.0)
                continue
            raise ProError("stream read failed after %d attempts: %s: %s"
                           % (attempt, e.__class__.__name__, e))
    raise ProError("stream attempts exhausted for %s" % full)


def _filename_from(hl, meta, ext, folder):
    """content-disposition > x-track-filename > Artist - Title (spec §3.5.6)."""
    name = ""
    cd = hl.get("content-disposition") or ""
    m = re.search(r"filename\*=utf-8''([^;]+)", cd, re.I)
    if not m:
        m = re.search(r'filename="?([^";]+)"?', cd)
    if m:
        try:
            name = urllib.parse.unquote(m.group(1).strip())
        except Exception:
            name = m.group(1).strip()
    if not name:
        name = hl.get("x-track-filename") or ""
        if name:
            name = urllib.parse.unquote(name)
    if name:
        stem, dot, got_ext = name.rpartition(".")
        if not dot or len(got_ext) > 5:
            stem, got_ext = name, ""
        final_ext = got_ext.lower() if got_ext else ext
        return os.path.join(folder, safe_name(stem) + "." + final_ext)
    return os.path.join(folder, build_filename(meta, ext))


# --------------------------------------------------------------------------
# download orchestration
# --------------------------------------------------------------------------

def pro_download_track(client, track, folder, fmt="FLAC", hooks=None, art=True,
                       force=False, queue=True, ffprobe=None, plan=None,
                       strict=False):
    """Download one track (sign -> fetch -> name -> tag -> bookkeeping).

    `strict=True` (the router's "FLAC only" preset) pins the chain to the
    requested FLAC: a FLAC-limit refusal raises instead of downgrading to
    AAC/MP3 — the track errors visibly rather than silently changing format.
    Returns a result dict; raises ProQuotaError on daily-cap halt.
    """
    hooks = hooks or {}
    log = hooks.get("log") or (lambda m: None)
    tid = str(track.get("id") or track.get("track_id") or "")
    if not tid:
        raise ProError("track dict without id: %r" % json.dumps(track)[:120])
    job_id = uuid.uuid4().hex
    ctx = {"tid": tid, "job_id": job_id}
    os.makedirs(folder, exist_ok=True)

    fb_meta = meta_from_track_dict(track)
    if plan is None:
        try:
            plan = _plan_from_me(client.me())
        except ProError:
            plan = "demo"
    ctx["plan"] = plan

    fmt = (fmt or "FLAC").upper()
    if fmt not in FORMAT_EXT:
        raise ProError("unknown format %r (known: %s)"
                       % (fmt, ", ".join(sorted(FORMAT_EXT))))
    if strict and fmt in FLAC_FORMATS:
        chain = [fmt]        # strict "FLAC only": a refusal raises, no downgrade
    else:
        chain = [fmt] + (_downgrade_chain(plan) if fmt in FLAC_FORMATS
                         else ["AAC_128"])
    log("%s — %s  [plan=%s, chain %s]"
        % (tid, track_title(fb_meta), plan, " -> ".join(chain)))

    # skip heuristic (2.2.71, stream-lane parity): any file in the folder
    # whose name contains both stems AND is already in the REQUESTED
    # format's extension blocks the download. The old scan had no
    # extension filter, so a SoundCloud mp3 sitting in the playlist
    # folder made this answer "already on disk" and the planned FLAC
    # never landed — the stream lane skips only on its exact target
    # name, so there an mp3 never blocked a FLAC. force=True (redo)
    # bypasses the scan entirely, as before.
    a_stem = safe_name(", ".join(artist_names(fb_meta)))[:30].lower()
    t_stem = safe_name(track_title(fb_meta))[:30].lower()
    if not force:
        block_ext = "." + FORMAT_EXT[fmt].lower()
        try:
            names = sorted(os.listdir(folder))
        except OSError:
            names = []
        for f in names:
            fp = os.path.join(folder, f)
            fl = f.lower()
            if (a_stem and a_stem in fl and t_stem and t_stem in fl
                    and fl.endswith(block_ext)
                    and os.path.isfile(fp) and os.path.getsize(fp) > 64):
                log("skip (already on disk): %s" % f)
                return {"tid": tid, "path": fp, "skipped": True,
                        "format_requested": fmt, "format_served": None,
                        "bytes": os.path.getsize(fp), "probe": None}

    if queue:
        try:
            client.queue_add(track, fmt)
        except ProError as e:
            log("  queue/add: %s" % str(e)[:90])

    for i, cand in enumerate(chain):
        # -- sign
        try:
            sign = client.sign_download(tid, cand)
        except ProApiError as e:
            if (i < len(chain) - 1 and FLAC_LIMIT_RE.search(e.detail)
                    and not DAILY_CAP_RE.search(e.detail)):
                log("  sign %s refused: %s -> %s"
                    % (cand, e.detail[:90], chain[i + 1]))
                continue
            raise
        if not isinstance(sign, dict):
            raise ProError("sign-download (%s) returned %r" % (cand, str(sign)[:120]))
        stream_url = sign.get("stream_url")
        if not stream_url:
            raise ProError("sign-download (%s) returned no stream_url: %s"
                           % (cand, json.dumps(sign)[:200]))
        if stream_url.startswith("/"):
            stream_url = PRO_BASE + stream_url
        job = str(sign.get("job_id") or job_id)
        ctx["job_id"] = job

        # -- fetch (slot 429s retried inside; quota text -> ProQuotaError)
        tmp = os.path.join(folder, ".pro-stream-%s.part" % tid)
        try:
            hdrs_items, nbytes, _final_url = _pro_fetch_stream(
                stream_url, client, tmp, hooks, ctx, job)
        except ProApiError as e:
            if (e.status in (400, 402, 403) and i < len(chain) - 1
                    and FLAC_LIMIT_RE.search(e.detail)
                    and not DAILY_CAP_RE.search(e.detail)):
                log("  stream %s refused: %s -> %s"
                    % (cand, e.detail[:90], chain[i + 1]))
                try:
                    os.remove(tmp)
                except OSError:
                    pass
                continue
            raise
        hl = {str(k).lower(): v for k, v in hdrs_items.items()}

        # -- name, meta, save
        meta = _meta_from_headers(hl, fb_meta)
        served = (sign.get("format") or hl.get("x-target-format") or cand).upper()
        target_fmt = (hl.get("x-target-format") or "").upper()
        ext = FORMAT_EXT.get(target_fmt or served, FORMAT_EXT.get(served, "m4a"))
        final = _filename_from(hl, meta, ext, folder)
        os.replace(tmp, final)
        if cand != fmt:
            notice = sign.get("migration_notice")
            log("  downgraded %s -> %s (served %s)%s"
                % (fmt, cand, served, (" — %s" % notice) if notice else ""))

        # -- artwork + tags + probe
        art_bytes = None
        if art:
            art_url = hl.get("x-track-artwork-url")
            if art_url:
                try:
                    art_bytes = client.artwork_bytes(art_url)
                except ProError as e:
                    log("  artwork: %s" % str(e)[:90])
        tag_file(final, meta, art_bytes, log=log)

        rep = ffprobe_report(final, ffprobe)
        ctx["probe"] = rep
        log("  %s  (%.2f MiB)" % (probe_line(rep), nbytes / 1048576.0))

        # -- bookkeeping
        if queue:
            try:
                client.queue_control("complete", job_id=job)
            except ProError as e:
                log("  queue/complete: %s" % str(e)[:90])

        result = {
            "tid": tid,
            "path": final,
            "skipped": False,
            "format_requested": fmt,
            "format_served": served,
            "downgraded": cand if cand != fmt else None,
            "bytes": nbytes,
            "probe": rep,
            "title": track_title(meta),
            "artist": ", ".join(artist_names(meta)),
            "job_id": job,
            "src": {
                "sign": {k: sign[k] for k in
                         ("format", "quality_downgraded", "migration_notice")
                         if sign.get(k) is not None},
                "headers": {k: hl[k] for k in
                            ("x-target-format", "x-target-bitrate",
                             "x-client-encode", "x-track-duration-sec")
                            if hl.get(k)},
            },
        }
        if hooks.get("result"):
            hooks["result"](result, ctx)
        return result

    raise ProError("downgrade chain exhausted for %s" % tid)


def pro_download_many(client, tracks, folder, fmt="FLAC", hooks=None,
                      art=True, force=False, queue=True, ffprobe=None):
    results, failures = [], []
    n = len(tracks)
    plan = None
    for i, tr in enumerate(tracks):
        if hooks.get("log"):
            hooks["log"]("(%d/%d) %s" % (i + 1, n,
                                          tr.get("title") or tr.get("id") or "?"))
        try:
            if plan is None:
                try:
                    plan = _plan_from_me(client.me())
                except ProError:
                    plan = "demo"
            results.append(pro_download_track(client, tr, folder, fmt,
                                              hooks=hooks, art=art, force=force,
                                              queue=queue, ffprobe=ffprobe,
                                              plan=plan))
        except ProQuotaError as e:
            failures.append({"tid": tr.get("id"), "error": str(e),
                             "kind": "QUOTA_EXCEEDED"})
            if hooks.get("log"):
                hooks["log"]("  DAILY QUOTA EXCEEDED — halting batch: %s" % e)
            if hooks.get("fail"):
                hooks["fail"](e, {"tid": tr.get("id")})
            break
        except (ProError, OSError) as e:
            failures.append({"tid": tr.get("id"), "error": str(e)})
            if hooks.get("log"):
                hooks["log"]("  FAILED %s: %s" % (tr.get("id"), e))
            if hooks.get("fail"):
                hooks["fail"](e, {"tid": tr.get("id")})
            try:
                os.remove(os.path.join(folder, ".pro-stream-%s.part" % tr.get("id")))
            except OSError:
                pass
    if hooks.get("log"):
        hooks["log"]("batch done: %d ok, %d failed (of %d)"
                     % (len(results), len(failures), n))
    return {"results": results, "failures": failures}


# --------------------------------------------------------------------------
# CLI helpers
# --------------------------------------------------------------------------

def _cli_log(msg):
    print(msg, flush=True)


def _folder_default():
    return bpe._folder_default()   # Music\Beatport, else Downloads\Beatport


def _print_track(i, t):
    print("%3d. %s%s" % (i, t.get("title") or "?",
                         (" (%s)" % t["mix_name"]) if t.get("mix_name") else ""))
    bits = []
    if t.get("artist"):
        bits.append(t["artist"])
    if t.get("id"):
        bits.append("id=%s" % t["id"])
    if t.get("source"):
        bits.append("src=%s" % t["source"])
    if t.get("duration"):
        bits.append(t["duration"])
    if t.get("bpm"):
        bits.append("%s BPM" % t["bpm"])
    if t.get("key"):
        bits.append(str(t["key"]))
    if t.get("label"):
        bits.append(str(t["label"]))
    print("     %s" % " · ".join(bits))


def _slim_results(results):
    return [{"tid": r["tid"], "path": r["path"], "skipped": r["skipped"],
             "format_served": r.get("format_served"), "bytes": r["bytes"],
             "downgraded": r.get("downgraded")} for r in results]


def _search_results(obj):
    if isinstance(obj, list):
        return obj
    if isinstance(obj, dict):
        for k in ("results", "tracks", "items"):
            v = obj.get(k)
            if isinstance(v, list):
                return v
    return []


def cmd_probe(args):
    print("== lane-1 PRO chain probe (unauthenticated unless a session exists) ==")
    ok = True
    sess = _load_session(args.token_file)
    client = ProClient(token=sess.get("token"), cookie=sess.get("cookie"),
                       session_path=args.token_file)

    def step(line, fn):
        nonlocal ok
        try:
            note = fn()
            print("[%-2s] %s OK   %s" % (step.n, line, note or ""))
            step.n += 1
            return True
        except ProError as e:
            print("[%-2s] %s FAIL %s" % (step.n, line, str(e)[:130]))
            step.n += 1
            ok = False
            return False

    step.n = 1

    # 1 public-config (turnstile state, spec §2.4)
    def s1():
        cfg = client.public_config()
        ts = (cfg or {}).get("turnstile") if isinstance(cfg, dict) else None
        ts = ts if isinstance(ts, dict) else {}
        return "turnstile required=%s site_key=%s" % (
            ts.get("required"), (ts.get("site_key") or "")[:14] + "...")
    step("public-config .........", s1)

    # 2 account/me
    me_holder = {}

    def s2():
        me = client.me()
        me_holder["me"] = me
        authed = (me or {}).get("authenticated") if isinstance(me, dict) else None
        return "authenticated=%s%s" % (authed, "  (session!)" if authed else "")
    step("account/me ............", s2)

    # 3 billing/plans
    def s3():
        pl = client.plans()
        plans = (pl or {}).get("plans") if isinstance(pl, dict) else None
        ids = [p.get("id") for p in (plans or []) if isinstance(p, dict)]
        return "%d plans: %s" % (len(ids), ", ".join(str(x) for x in ids))
    step("billing/plans .........", s3)

    # 4 search
    def s4():
        res = _search_results(client.search("techno", per_page=25))
        sources = {}
        for r in res[:25]:
            if isinstance(r, dict):
                sources[r.get("source") or "?"] = sources.get(r.get("source") or "?", 0) + 1
        return "%d results, sources: %s" % (
            len(res), ", ".join("%s×%d" % (k, v) for k, v in sorted(sources.items())))
    step("search .................", s4)

    # 5 top-100 manifest + first chart
    chart_holder = {}

    def s5():
        man = client.top100_manifest()
        slugs = (man or {}).get("updated_slugs") or []
        slug = slugs[0] if slugs else None
        note = "month=%s slugs=%d" % ((man or {}).get("snapshot_month"), len(slugs))
        if slug:
            chart = client.top100_chart(slug)
            tracks = (chart or {}).get("tracks") or []
            chart_holder["slug"] = slug
            chart_holder["tracks"] = tracks
            note += "; %s -> %d tracks" % (slug, len(tracks))
        return note
    step("top100 ................", s5)

    # 6 resolve-url on a real chart track URL
    def s6():
        tracks = chart_holder.get("tracks") or []
        url = None
        for t in tracks:
            if isinstance(t, dict) and (t.get("beatport_url") or t.get("url")):
                url = t.get("beatport_url") or t.get("url")
                break
        if not url:
            raise ProError("no beatport_url in first chart")
        res = client.resolve_url(url)
        rows = _search_results(res)
        name = res.get("name") if isinstance(res, dict) else None
        ok_flag = res.get("ok") if isinstance(res, dict) else None
        return "url=%s... -> ok=%s name=%r rows=%d" % (
            url[:48], ok_flag, name, len(rows))
    step("resolve-url ...........", s6)

    # 7 platform/stats
    def s7():
        st = client.get("/api/platform/stats")
        return "djs=%s tracks=%s" % ((st or {}).get("djs_display"),
                                     (st or {}).get("tracks_display"))
    step("platform/stats .........", s7)

    # 8 reviews/summary
    def s8():
        rv = client.get("/api/reviews/summary")
        summ = (rv or {}).get("summary") if isinstance(rv, dict) else None
        summ = summ if isinstance(summ, dict) else {}
        return "avg=%s total=%s" % (summ.get("average_rating"), summ.get("total_reviews"))
    step("reviews/summary ........", s8)

    # 9 queue (unauth)
    def s9():
        q = client.get("/api/queue")
        return "ok=%s items=%d" % ((q or {}).get("ok"),
                                   len((q or {}).get("items") or []))
    step("queue .................", s9)

    # 10 account/downloads stats shape
    def s10():
        dl = client.account_downloads()
        stats = (dl or {}).get("stats") if isinstance(dl, dict) else None
        stats = stats if isinstance(stats, dict) else {}
        return "plan=%s limit=%s flac=%s/%s" % (
            stats.get("plan_tier"), stats.get("daily_limit"),
            stats.get("free_flac_used_today"), stats.get("free_flac_daily_limit"))
    step("account/downloads ......", s10)

    # 11 preview 302
    def s11():
        status, loc = client.preview_location(18920114)
        if status not in (301, 302, 303, 307, 308):
            raise ProError("HTTP %s (expected 302)" % status)
        return "302 -> %s" % loc[:70]
    step("preview 302 ............", s11)

    # 12 home feed
    def s12():
        h = client.get("/api/home")
        return "feed_version=%s slides=%d" % (
            (h or {}).get("feed_version"), len((h or {}).get("hero_slides") or []))
    step("home ...................", s12)

    # 13 session quota (only when a session exists)
    if sess.get("cookie") or sess.get("token"):
        def s13():
            me = me_holder.get("me") or client.me()
            q = quota_view(me)
            if not q.get("authenticated"):
                raise ProError("session file present but me() says unauthenticated")
            return "plan=%s used=%s/%s flac=%s/%s" % (
                q.get("plan"), q.get("used_today"), q.get("daily_limit"),
                q.get("flac_used_today"), q.get("flac_daily_limit"))
        step("session quota ........", s13)

    print("== probe %s ==" % ("PASSED" if ok else "FAILED"))
    return 0 if ok else 1


def cmd_turnstile_check(client, log):
    """OQ-3: does the SERVER enforce cf_turnstile_response on /api/checkout/demo?

    Opt-in (a junk demo account may be created). Probes with a bogus email
    and no token, then reports enforced vs not.
    """
    log("public-config turnstile block:")
    try:
        cfg = client.public_config()
        ts = (cfg or {}).get("turnstile") if isinstance(cfg, dict) else None
        log("  %s" % json.dumps(ts) if ts is not None else "  (absent)")
    except ProError as e:
        log("  public-config failed: %s" % str(e)[:100])
    email = "probe-%d@example.invalid" % int(time.time())
    log("POST /api/checkout/demo {email: %s} with NO cf token "
        "(may create a junk demo account)..." % email)
    try:
        obj = client.post("/api/checkout/demo", {"email": email})
        log("  ACCEPTED without Turnstile -> ok=%s license_key=%s"
            % (obj.get("ok") if isinstance(obj, dict) else "?",
               obj.get("license_key") if isinstance(obj, dict) else "?"))
        log("  => OQ-3: NOT enforced server-side; headless signup works")
    except ProApiError as e:
        if TURNSTILE_RE.search(e.detail):
            log("  HTTP %s turnstile-ish -> OQ-3: ENFORCED; browser harvest needed: %s"
                % (e.status, e.detail[:120]))
        else:
            log("  HTTP %s (inconclusive): %s" % (e.status, e.detail[:140]))
    except ProError as e:
        log("  probe error: %s" % str(e)[:120])


# --------------------------------------------------------------------------
# main
# --------------------------------------------------------------------------

def main(argv=None):
    ap = argparse.ArgumentParser(
        description="Beatport Downloader GUI — lane-1 PRO engine (headless)",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__.split("CLI examples", 1)[-1])

    ap.add_argument("--probe", action="store_true",
                    help="run the unauthenticated chain probe")
    ap.add_argument("--turnstile-check", action="store_true",
                    help="OQ-3 probe: does the server enforce Turnstile on "
                         "/api/checkout/demo? (opt-in; may create a junk account)")

    ap.add_argument("--import-session", metavar="TOKEN",
                    help="persist a harvested session token")
    ap.add_argument("--cookie", metavar="VALUE",
                    help="harvested beatport_account_session cookie value")
    ap.add_argument("--email", metavar="EMAIL", help="email (signup/verify)")
    ap.add_argument("--license-key", metavar="KEY", help="demo license key")

    ap.add_argument("--login", nargs=2, metavar=("EMAIL", "PASSWORD"))
    ap.add_argument("--register", nargs=2, metavar=("EMAIL", "PASSWORD"))
    ap.add_argument("--cf-token", default=None,
                    help="cf_turnstile_response for the auth/signup call")
    ap.add_argument("--demo-signup", metavar="EMAIL",
                    help="POST /api/checkout/demo (free demo tier)")
    ap.add_argument("--demo-verify", metavar="LICENSE_KEY")

    ap.add_argument("--me", action="store_true", help="account + quota view")
    ap.add_argument("--quota", action="store_true", help="quota view only")

    ap.add_argument("--search", metavar="QUERY")
    ap.add_argument("--type", default="tracks",
                    help="search type: tracks|charts|featured|releases")
    ap.add_argument("--limit", type=int, default=25)
    ap.add_argument("--page", type=int, default=1)
    ap.add_argument("--resolve", metavar="URL")

    ap.add_argument("--chart", nargs="?", const="", default=None,
                    metavar="SLUG", help="top-100: no arg = manifest list, "
                                         "slug = chart tracks")
    ap.add_argument("--top", type=int, default=0,
                    help="with --chart SLUG: download the top N tracks")

    ap.add_argument("--download", nargs="*", metavar="TRACK_ID",
                    help="download track ids (combine with --url/--chart/--search-q)")
    ap.add_argument("--url", metavar="URL", help="beatport URL to resolve+download")
    ap.add_argument("--search-q", metavar="QUERY",
                    help="search query source for --download")
    ap.add_argument("--format", default="FLAC",
                    help="FLAC|WAV|AIFF|MP3_320|MP3_192|AAC_128 (default FLAC)")
    ap.add_argument("--folder", default=None, help="destination folder")
    ap.add_argument("--force", action="store_true", help="re-download despite skip")
    ap.add_argument("--no-art", action="store_true", help="skip embedded artwork")
    ap.add_argument("--no-queue", action="store_true",
                    help="skip server queue bookkeeping")
    ap.add_argument("--json", action="store_true", help="machine-readable output")

    ap.add_argument("--token-file", default=PRO_TOKEN_FILE)
    ap.add_argument("--ffmpeg", default=None, help="ffprobe/ffmpeg override")
    args = ap.parse_args(argv)

    log = _cli_log
    ffprobe = find_ffprobe(args.ffmpeg)

    # -- probe ----------------------------------------------------------------
    if args.probe:
        return cmd_probe(args)

    # -- client ----------------------------------------------------------------
    sess = _load_session(args.token_file)
    token = sess.get("token")
    cookie = sess.get("cookie")
    client = ProClient(token=token, cookie=cookie, log=log,
                       session_path=args.token_file)

    # -- session import -----------------------------------------------------------
    if args.import_session:
        sess = {"token": args.import_session, "cookie": args.cookie or "",
                "email": args.email or sess.get("email"),
                "license_key": args.license_key or sess.get("license_key"),
                "saved_at": time.time()}
        _save_session(sess, args.token_file)
        client.token = sess["token"] or None
        client.cookie = sess["cookie"] or None
        client.jar = _make_jar(client.cookie)
        log("session saved to %s (token=%s..., cookie=%s)"
            % (args.token_file, (sess["token"] or "")[:12],
               "yes" if sess["cookie"] else "no"))
        if args.cookie:
            log("verifying session ...")
            try:
                me = client.me()
                q = quota_view(me)
                if q.get("authenticated"):
                    log("session OK: plan=%s email=%s used=%s/%s flac=%s/%s"
                        % (q.get("plan"), q.get("email"), q.get("used_today"),
                           q.get("daily_limit"), q.get("flac_used_today"),
                           q.get("flac_daily_limit")))
                else:
                    log("WARNING: me() says unauthenticated — cookie/token may be stale")
            except ProError as e:
                log("WARNING: verify failed: %s" % str(e)[:120])
        if not (args.search or args.download is not None or args.me or args.quota):
            return 0

    # -- signup / auth ---------------------------------------------------------------
    if args.login:
        obj = client.login(args.login[0], args.login[1], cf=args.cf_token)
        tok = _store_auth_token(client, obj, "login", email=args.login[0])
        log("login ok: token %s... saved; cookie=%s"
            % (tok[:12], "rotated" if client.cookie else "as imported"))
        return 0
    if args.register:
        obj = client.register(args.register[0], args.register[1], cf=args.cf_token)
        tok = _store_auth_token(client, obj, "register", email=args.register[0])
        log("register ok: token %s... saved" % tok[:12])
        return 0
    if args.demo_signup:
        obj = client.demo_signup(args.demo_signup, cf=args.cf_token)
        key = obj.get("license_key") if isinstance(obj, dict) else None
        client.save_session(email=args.demo_signup, license_key=key)
        log("demo signup ok: license_key=%s cookie=%s"
            % (key, "yes" if client.cookie else "no"))
        if key:
            try:
                ver = client.demo_verify(key, email=args.demo_signup)
                log("verify-plan: ok=%s plan=%s" % (ver.get("ok"), ver.get("plan")))
            except ProError as e:
                log("verify-plan: %s" % str(e)[:100])
        return 0
    if args.demo_verify:
        ver = client.demo_verify(args.demo_verify, email=args.email)
        log(json.dumps(ver, indent=2) if args.json else
            "verify-plan: ok=%s plan=%s email=%s" % (ver.get("ok"), ver.get("plan"),
                                                     ver.get("email")))
        return 0

    # -- turnstile check ----------------------------------------------------------------
    if args.turnstile_check:
        cmd_turnstile_check(client, log)
        return 0

    # -- me / quota -------------------------------------------------------------------------
    if args.me or args.quota:
        me = client.me()
        q = quota_view(me)
        if args.json:
            print(json.dumps(q, indent=2))
        else:
            if not q.get("authenticated"):
                print("NOT AUTHENTICATED — run --import-session / --demo-signup / --login")
            else:
                print("plan=%s  email=%s" % (q.get("plan"), q.get("email")))
                print("daily:  used=%s limit=%s remaining=%s%s"
                      % (q.get("used_today"), q.get("daily_limit"),
                         q.get("remaining_today"),
                         ("  bonus=%s" % q.get("bonus_daily")) if q.get("bonus_daily") else ""))
                print("flac:   used=%s limit=%s remaining=%s"
                      % (q.get("flac_used_today"), q.get("flac_daily_limit"),
                         q.get("flac_remaining_today")))
                if q.get("last_download_at"):
                    print("last_download_at=%s" % q.get("last_download_at"))
                if q.get("max_quality"):
                    print("max_quality=%s" % q.get("max_quality"))
        return 0

    # -- search ------------------------------------------------------------------------------
    if args.search:
        obj = client.search(args.search, type_=args.type, page=args.page,
                            per_page=args.limit)
        rows = [track_from_result(r) for r in _search_results(obj)]
        if args.json:
            print(json.dumps(rows[:args.limit], indent=2))
        else:
            total = obj.get("total") if isinstance(obj, dict) else None
            print("%d result(s)%s for %r:" % (
                len(rows), (" of %s" % total) if total else "", args.search))
            for i, t in enumerate(rows[:args.limit], 1):
                _print_track(i, t)
        return 0

    # -- resolve ------------------------------------------------------------------------------
    if args.resolve:
        obj = client.resolve_url(args.resolve)
        rows = [track_from_result(r) for r in _search_results(obj)]
        if args.json:
            print(json.dumps({"name": (obj or {}).get("name") if isinstance(obj, dict) else None,
                              "tracks": rows}, indent=2))
        else:
            print("resolved %r -> name=%r, %d track(s)"
                  % (args.resolve[:60], (obj or {}).get("name") if isinstance(obj, dict) else None,
                     len(rows)))
            for i, t in enumerate(rows, 1):
                _print_track(i, t)
        return 0

    # -- chart -----------------------------------------------------------------------------------
    if args.chart is not None:
        slug = (args.chart or "").strip()
        if not slug:
            man = client.top100_manifest()
            if args.json:
                print(json.dumps(man, indent=2))
            else:
                print("top-100 %s (updated %s):" % (man.get("month_label"),
                                                     man.get("updated_date")))
                for g in (man.get("genres") or []):
                    print("  %-28s %-30s %s tracks" % (
                        g.get("slug"), g.get("name"), g.get("track_count")))
            return 0
        chart = client.top100_chart(slug)
        rows = [track_from_chart_entry(t) for t in (chart.get("tracks") or [])]
        if args.top:
            rows = rows[:args.top]
        if args.json:
            print(json.dumps(rows, indent=2))
        else:
            print("chart %r — %s:" % (slug, chart.get("genre_name") or slug))
            for i, t in enumerate(rows, 1):
                _print_track(i, t)
        if args.top:
            log("downloading top %d ..." % len(rows))
            out = pro_download_many(client, rows, args.folder or _folder_default(),
                                    args.format, hooks={"log": log},
                                    art=not args.no_art, force=args.force,
                                    queue=not args.no_queue, ffprobe=ffprobe)
            if args.json:
                print(json.dumps({"results": _slim_results(out["results"]),
                                  "failures": out["failures"]}, indent=2))
            return 1 if out["failures"] and not out["results"] else 0
        return 0

    # -- download ----------------------------------------------------------------------------------
    if args.download is not None or args.url or args.search_q:
        tracks = []
        if args.download:
            for tid in args.download:
                tracks.append({"id": str(tid), "title": None, "artist": None})
        if args.url:
            obj = client.resolve_url(args.url)
            rows = [track_from_result(r) for r in _search_results(obj)]
            tracks.extend(rows or [{"id": None, "title": args.url}])
        if args.search_q:
            obj = client.search(args.search_q, type_="tracks", per_page=args.limit)
            tracks.extend([track_from_result(r) for r in _search_results(obj)][:args.limit])
        tracks = [t for t in tracks if t.get("id")]
        if not tracks:
            log("nothing to download (no resolvable track ids)")
            return 1
        folder = args.folder or _folder_default()
        out = pro_download_many(client, tracks, folder, args.format,
                                hooks={"log": log}, art=not args.no_art,
                                force=args.force, queue=not args.no_queue,
                                ffprobe=ffprobe)
        if args.json:
            print(json.dumps({"results": _slim_results(out["results"]),
                              "failures": out["failures"]}, indent=2))
        return 1 if out["failures"] and not out["results"] else 0

    ap.print_help()
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ProError as e:
        print("error: %s" % e, file=sys.stderr)
        sys.exit(1)