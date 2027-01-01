# -*- coding: utf-8 -*-
"""beatport_engine.py — Lane 2 of the Beatport Downloader GUI.

Beatport v4 catalog-API client + downloader. Stdlib only (mutagen/ffmpeg are
lazy extras). Drives Beatport's OWN api.beatport.com/v4 with a Beatport
Streaming account (e.g. the 30-day Professional trial) — the lane that can
pull the whole catalog as FLAC 44.1/16.

Auth chain (all proven live 2026-12-25/26, see deep-dive §4/§5 + the kemo
gist saved at ..\\_research\\beatport-api-gist.md):

  1. scrape client id:  GET https://api.beatport.com/v4/docs/
                        -> /static/btprt/<hash>.js  ->  API_CLIENT_ID:'...'
                        (hardcoded IDs go stale on deploy — scrape at runtime)
  2. login:             POST /v4/auth/login/  {username,password}  (JSON)
                        -> sessionid cookie (403 = wrong creds)
  3. authorize:         GET  /v4/auth/o/authorize/?client_id=..&response_type=code
                        &redirect_uri=https://api.beatport.com/v4/auth/o/post-message/
                        WITH the session cookies, do NOT follow the redirect,
                        take ?code= from the 302 Location header.
  4. token:             POST /v4/auth/o/token/  (form)
                        grant_type=authorization_code&code=..&client_id=..
                        &redirect_uri=<same as step 3>   -> access+refresh
                        (access expires in 600 s; refresh before it lapses)

Quality ladder (server-gated by subscription plan):
  lossless (FLAC 44.1/16, Professional) > high (256 AAC) > medium (128 AAC)
  > medium-hls (128 AAC HLS).  403 on /download/ = plan gate -> step down.

Headless CLI (no tkinter needed — the GUI imports this module in P3):

  python beatport_engine.py --scrape-client-id
  python beatport_engine.py --probe                 # no account needed
  python beatport_engine.py --login USER PASS
  python beatport_engine.py --whoami
  python beatport_engine.py --refresh-token           # force LINK token refresh (rotates)
  python beatport_engine.py --search "deadmau5" [--type tracks] [--limit 25] [--json]
  python beatport_engine.py --track 2247282 [--quality lossless] [--folder DIR]
  python beatport_engine.py --url https://www.beatport.com/track/x/2247282
  python beatport_engine.py --locker                  # bulk: Beatport locker listing
  python beatport_engine.py --list ids.txt            # bulk: track URLs/IDs, one per line
  python beatport_engine.py --release 5707323 | --chart ID | --playlist ID
  python beatport_engine.py --artist ID | --genre 5 --top 50

Design notes:
  * Companion module on purpose: testable headless without tkinter (house
    rule: verify headless until it works or is impossible).
  * Message contract for the GUI (P3): hooks dict with optional callables
    log(msg), progress(done, total, ctx), result(dict), fail(exc, ctx).
  * Politeness: ~500 ms between API requests, 429/5xx retry with backoff +
    jitter, Retry-After honored, 1 worker at a time (P5 adds the pool).
  * Extended-Mix preference (2026-12-26): Beatport stores the mixes of one
    song as separate track records, usually on DIFFERENT releases (Original
    Mix on a compilation, Extended Mix on the single). Downloads resolve the
    song's versions via catalog search (same slug + artist-id set + normalized
    title) and prefer "Extended Mix" (--no-extended-pref disables).
    Beatport lane only.
  * LINK token mode: a token bundle carrying link_device_id (rekordbox LINK
    OAuth) switches on X-LINK-DEVICE-ID + libbeatport UA on every API call and
    on refresh. Refresh ROTATES the refresh token — the previous one dies
    immediately (400 invalid_grant), so whoever refreshes last owns the pair.

License note: original code (this file), NOT a beatportdl port — the Go
source informed the flow, everything here is written against the gist +
live probes.
"""

from __future__ import annotations

import argparse
import calendar
import http.cookiejar
import json
import os
import random
import re
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from urllib.parse import urljoin, urlencode

ENGINE_VERSION = "0.2.0"

API_BASE = "https://api.beatport.com/v4"
DOCS_URL = API_BASE + "/docs/"
STATIC_JS_RE = re.compile(r'/static/btprt/[^"\']+\.js')
CLIENT_ID_RE = re.compile(r"API_CLIENT_ID['\"]?\s*[:=]\s*['\"]([^'\"]+)['\"]")
LOGIN_URL = API_BASE + "/auth/login/"
AUTHORIZE_URL = API_BASE + "/auth/o/authorize/"
TOKEN_URL = API_BASE + "/auth/o/token/"
INTROSPECT_URL = API_BASE + "/auth/o/introspect/"
REDIRECT_URI = API_BASE + "/auth/o/post-message/"   # registered redirect URI
USER_AGENT = "BeatportDownloaderGUI/%s (lane2 engine; Windows)" % ENGINE_VERSION

QUALITY_LADDER = ["lossless", "high", "medium", "medium-hls"]
QUALITY_EXT = {"lossless": "flac", "high": "m4a", "medium": "m4a", "medium-hls": "m4a"}
QUALITY_LABEL = {
    "lossless": "FLAC 44.1/16 lossless",
    "high": "AAC 256 kbps",
    "medium": "AAC 128 kbps",
    "medium-hls": "AAC 128 kbps (HLS)",
}

APP_DIR = os.path.dirname(os.path.abspath(__file__))
WS_ROOT = os.path.dirname(APP_DIR)
TOKEN_FILE = os.path.join(APP_DIR, "beatport-tokens.json")
LINK_TOKEN_FILE = os.path.join(APP_DIR, "beatport-tokens-link.json")
CLIENT_ID_CACHE = os.path.join(APP_DIR, "beatport-client-id.json")

THROTTLE_MIN = 0.5          # seconds between API requests (gist guidance)
RETRY_ATTEMPTS = 4          # 429/5xx attempts
RETRY_BASE_WAIT = 2.0
TIMEOUT = 30
HLS_TIMEOUT = 900

_TRACK_URL_RE = re.compile(r"/track/[^/]+/(\d+)")
_RELEASE_URL_RE = re.compile(r"/release/[^/]+/(\d+)")


# --------------------------------------------------------------------------
# errors
# --------------------------------------------------------------------------

class BPError(Exception):
    """Base error."""


class AuthError(BPError):
    """Login/authorize/token exchange failed."""


class APIError(BPError):
    def __init__(self, status, url, body, detail=None):
        self.status = status
        self.url = url
        self.body = body
        self.detail = detail or _detail_from_body(body)
        super().__init__("HTTP %s on %s: %s" % (status, url, self.detail or ""))


class TrackNotFoundError(BPError):
    pass


class QualityGateError(BPError):
    """Whole ladder exhausted without a downloadable location."""

    def __init__(self, tid, tried):
        self.tid = tid
        self.tried = tried
        super().__init__("no download location for track %s (tried %s)"
                         % (tid, ", ".join(tried)))


def _detail_from_body(body):
    if not body:
        return ""
    try:
        obj = json.loads(body.decode("utf-8", "replace"))
    except Exception:
        return body[:200].decode("utf-8", "replace") if isinstance(body, bytes) else str(body)[:200]
    if isinstance(obj, dict):
        for k in ("detail", "error", "message", "non_field_errors"):
            v = obj.get(k)
            if isinstance(v, str) and v:
                return v
            if isinstance(v, list) and v:
                return str(v[0])
        return json.dumps(obj)[:200]
    return str(obj)[:200]


# --------------------------------------------------------------------------
# HTTP layer (stdlib urllib, cookie jar, no-follow redirects, retries)
# --------------------------------------------------------------------------

class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None          # 3xx surfaces as HTTPError; caller reads Location


_LAST_TS = [0.0]


def throttle(min_interval=THROTTLE_MIN):
    wait = _LAST_TS[0] + min_interval - time.monotonic()
    if wait > 0:
        time.sleep(wait)
    _LAST_TS[0] = time.monotonic()


def http_send(method, url, headers=None, data=None, jar=None,
              no_redirect=False, timeout=TIMEOUT, throttle_it=True,
              min_interval=THROTTLE_MIN):
    """One HTTP transaction with 429/5xx retries.

    Returns (status, headers, body_bytes). Never raises for HTTP statuses;
    transport failures after all attempts raise BPError.
    """
    hdrs = {"User-Agent": USER_AGENT, "Accept": "*/*"}
    if headers:
        hdrs.update(headers)

    attempt = 0
    last_exc = None
    while attempt < RETRY_ATTEMPTS:
        attempt += 1
        if throttle_it:
            throttle(min_interval)
        req = urllib.request.Request(url, data=data, headers=hdrs, method=method)
        handlers = []
        if jar is not None:
            handlers.append(urllib.request.HTTPCookieProcessor(jar))
        if no_redirect:
            handlers.append(_NoRedirect())
        else:
            handlers.append(urllib.request.HTTPRedirectHandler())
        opener = urllib.request.build_opener(*handlers)
        try:
            with opener.open(req, timeout=timeout) as resp:
                body = resp.read()
                return resp.status, resp.headers, body
        except urllib.error.HTTPError as e:
            body = b""
            try:
                body = e.read()
            except Exception:
                pass
            if e.code in (429, 500, 502, 503, 504) and attempt < RETRY_ATTEMPTS:
                wait = RETRY_BASE_WAIT * (2 ** (attempt - 1))
                ra = None
                try:
                    ra = e.headers.get("Retry-After")
                except Exception:
                    pass
                if ra:
                    try:
                        wait = max(wait, float(ra))
                    except ValueError:
                        pass
                wait += random.uniform(0, 0.8)      # jitter
                time.sleep(min(wait, 60.0))
                continue
            return e.code, e.headers, body
        except (urllib.error.URLError, OSError, TimeoutError) as e:
            last_exc = e
            if attempt < RETRY_ATTEMPTS:
                time.sleep(RETRY_BASE_WAIT * (2 ** (attempt - 1)) + random.uniform(0, 0.8))
                continue
    raise BPError("transport failure for %s %s: %s" % (method, url, last_exc))


# --------------------------------------------------------------------------
# client-id scrape
# --------------------------------------------------------------------------

def _docs_static_paths(html):
    paths = []
    for m in STATIC_JS_RE.finditer(html):
        p = m.group(0)
        if p not in paths:
            paths.append(p)
    return paths


def scrape_client_id(timeout=TIMEOUT, file_retries=3):
    """Scrape the live OAuth client id from the docs bundle.

    The docs shell references several /static/btprt/<hash>.js files; the id
    lives in the small webpack bootstrap. The docs HTML can be edge-cached
    and reference STALE hashes during a deploy window (observed live
    2026-12-26: all 6 refs 404'd in full probes while the same URLs 200'd
    minutes apart and inside bisect scripts) — so we cache-bust the docs
    page, retry 404ing files a few times with jitter, and cache the last
    known-good id for fallback.
    """
    statuses = []
    paths = []
    for round_ in (1, 2):
        bust = int(time.time() * 1000)
        status, _hdrs, body = http_send("GET", DOCS_URL + "?_=%d" % bust, timeout=timeout)
        if status != 200:
            raise BPError("docs page HTTP %s: %s" % (status, _detail_from_body(body)))
        html = body.decode("utf-8", "replace")
        m = CLIENT_ID_RE.search(html)          # in case it is ever inlined
        if m:
            _save_cached_client_id(m.group(1))
            return m.group(1)
        paths = _docs_static_paths(html)
        if not paths:
            raise BPError("no /static/btprt/*.js references found on the docs page")
        paths.sort(key=len)                    # small bootstrap first
        statuses = []
        saw404 = False
        for p in paths:
            # root-absolute path ("/static/...") must join against the HOST,
            # not against API_BASE+"/v4/" — a .lstrip("/") here once turned
            # every ref relative and 404'd the whole scrape.
            url = urljoin(API_BASE, p)
            for attempt in range(file_retries):
                st, _h, b = http_send("GET", url, timeout=timeout)
                statuses.append("%s->%s" % (p.rsplit("/", 1)[-1][:12], st))
                if st == 200:
                    m = CLIENT_ID_RE.search(b.decode("utf-8", "replace"))
                    if m:
                        _save_cached_client_id(m.group(1))
                        return m.group(1)
                    break                      # fetched fine, just not this file
                saw404 = saw404 or st == 404
                if st != 404 or attempt == file_retries - 1:
                    break                      # other status, or out of retries
                time.sleep(1.5 + random.uniform(0, 1.5))   # ride out deploy windows
        if not (saw404 and round_ == 1):
            break                              # nothing 404'd -> genuinely gone
    raise BPError("client id not found in %d static js file(s) [%s]"
                  % (len(paths), ", ".join(statuses)))


def _client_id_with_fallback(log=None, timeout=TIMEOUT):
    """Scrape with last-known-good-cache fallback (deploy-window 404s)."""
    try:
        return scrape_client_id(timeout=timeout)
    except BPError as e:
        cached = _load_cached_client_id()
        if cached:
            if log:
                log("live scrape failed (%s); using cached client id %s" % (e, cached))
            return cached
        raise


# --------------------------------------------------------------------------
# token cache
# --------------------------------------------------------------------------

def _load_token_file(path=TOKEN_FILE):
    try:
        with open(path, "r", encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def _save_token_file(bundle, path=TOKEN_FILE):
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(bundle, f, indent=2)
    os.replace(tmp, path)


def _load_cached_client_id(path=CLIENT_ID_CACHE):
    try:
        with open(path, "r", encoding="utf-8") as f:
            obj = json.load(f)
        cid = obj.get("client_id")
        return cid if isinstance(cid, str) and cid else None
    except (OSError, ValueError):
        return None


def _save_cached_client_id(cid, path=CLIENT_ID_CACHE):
    try:
        tmp = path + ".tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump({"client_id": cid, "saved_at": time.time()}, f)
        os.replace(tmp, path)
    except OSError:
        pass


def _authorize_and_exchange(jar, client_id, log=None):
    """authorize (302, no-follow) -> code -> token exchange. Returns token dict."""
    qs = urlencode({"client_id": client_id, "response_type": "code",
                    "redirect_uri": REDIRECT_URI})
    if log:
        log("requesting authorize code ...")
    status, hdrs, body = http_send("GET", AUTHORIZE_URL + "?" + qs, jar=jar, no_redirect=True)
    code = None
    if status in (301, 302, 303, 307, 308):
        loc = hdrs.get("Location") or ""
        m = re.search(r"[?&]code=([^&]+)", loc)
        if m:
            code = urllib.parse.unquote(m.group(1))
    if not code:
        raise AuthError("no code in authorize redirect (HTTP %s, Location=%r, body=%s)"
                        % (status, (hdrs.get("Location") if hdrs else None),
                           _detail_from_body(body)))
    if log:
        log("authorize code acquired")
    form = urlencode({"grant_type": "authorization_code", "code": code,
                      "client_id": client_id, "redirect_uri": REDIRECT_URI}).encode("utf-8")
    status, _h, body = http_send("POST", TOKEN_URL,
                                 headers={"Content-Type": "application/x-www-form-urlencoded"},
                                 data=form)
    if status >= 400:
        raise AuthError("token exchange HTTP %s: %s" % (status, _detail_from_body(body)))
    tok = json.loads(body.decode("utf-8", "replace"))
    if "access_token" not in tok:
        raise AuthError("token response without access_token: %s" % _detail_from_body(body))
    return tok


def login(username, password, client_id=None, path=TOKEN_FILE, log=None):
    """Full auth dance: login -> authorize -> token exchange -> cache."""
    def _log(msg):
        if log:
            log(msg)

    if not client_id:
        cached = _load_token_file(path)
        if cached and cached.get("client_id"):
            client_id = cached["client_id"]
            _log("reusing cached client id %s" % client_id)
        if not client_id:
            _log("resolving client id ...")
            client_id = _client_id_with_fallback(log=_log)
            _save_cached_client_id(client_id)
            _log("client id: %s" % client_id)

    jar = http.cookiejar.CookieJar()
    _log("logging in as %s ..." % username)
    status, _h, body = http_send(
        "POST", LOGIN_URL,
        headers={"Content-Type": "application/json"},
        data=json.dumps({"username": username, "password": password}).encode("utf-8"),
        jar=jar,
    )
    if status in (401, 403):
        raise AuthError("login rejected (HTTP %s): %s" % (status, _detail_from_body(body)))
    if status >= 400:
        raise AuthError("login HTTP %s: %s" % (status, _detail_from_body(body)))
    _log("login ok (session cookie acquired)")

    try:
        tok = _authorize_and_exchange(jar, client_id, _log)
    except AuthError as e:
        if "invalid_client" not in str(e):
            raise
        _log("token endpoint rejected the client id (stale?) — re-scraping and retrying")
        client_id = _client_id_with_fallback(log=_log)
        _save_cached_client_id(client_id)
        tok = _authorize_and_exchange(jar, client_id, _log)

    bundle = {
        "client_id": client_id,
        "username": username,
        "access_token": tok["access_token"],
        "refresh_token": tok.get("refresh_token"),
        "expires_at": time.time() + int(tok.get("expires_in", 600)) - 30,
        "scope": tok.get("scope", ""),
        "token_type": tok.get("token_type", "Bearer"),
        "saved_at": time.time(),
    }
    _save_token_file(bundle, path)
    _log("tokens cached -> %s (scope: %s)" % (path, bundle["scope"]))
    return bundle


def refresh_token(bundle, path=TOKEN_FILE, log=None):
    rt = bundle.get("refresh_token")
    if not rt:
        raise AuthError("no refresh token in cache")
    form = urlencode({
        "grant_type": "refresh_token",
        "refresh_token": rt,
        "client_id": bundle["client_id"],
    }).encode("utf-8")
    hdrs = {"Content-Type": "application/x-www-form-urlencoded"}
    dev = bundle.get("link_device_id")
    if dev:   # LINK refreshes carry the device header + libbeatport UA
        hdrs["X-LINK-DEVICE-ID"] = dev
        hdrs["User-Agent"] = bundle.get("user_agent", "libbeatport/v2.8.3")
    status, _h, body = http_send(
        "POST", TOKEN_URL,
        headers=hdrs,
        data=form,
    )
    if status >= 400:
        raise AuthError("refresh HTTP %s: %s" % (status, _detail_from_body(body)))
    tok = json.loads(body.decode("utf-8", "replace"))
    if "access_token" not in tok:
        raise AuthError("refresh response without access_token")
    bundle = dict(bundle)
    bundle["access_token"] = tok["access_token"]
    if tok.get("refresh_token"):
        bundle["refresh_token"] = tok["refresh_token"]
    bundle["expires_at"] = time.time() + int(tok.get("expires_in", 600)) - 30
    bundle["saved_at"] = time.time()
    _save_token_file(bundle, path)
    if log:
        log("token refreshed (expires in %ss)" % tok.get("expires_in", 600))
    return bundle


def ensure_token(username=None, password=None, path=TOKEN_FILE, force=False, log=None):
    """Cached access token, refreshed (or re-logged-in) when near expiry."""
    bundle = _load_token_file(path)
    if not bundle:
        if not (username and password):
            raise AuthError("no token cache at %s and no credentials given — "
                            "run --login USER PASS first" % path)
        return login(username, password, path=path, log=log)
    if "expires_at" not in bundle and bundle.get("captured_at") and bundle.get("expires_in"):
        # raw LINK capture: derive expiry from captured_at + expires_in
        try:
            cap = calendar.timegm(time.strptime(bundle["captured_at"], "%Y-%m-%dT%H:%M:%SZ"))
            bundle["expires_at"] = cap + int(bundle["expires_in"]) - 60
        except ValueError:
            pass
    if force or bundle.get("expires_at", 0) <= time.time():
        try:
            bundle = refresh_token(bundle, path=path, log=log)
        except AuthError as e:
            if log:
                log("refresh failed (%s)" % e)
            if not (username and password):
                raise AuthError("token expired and refresh failed; need password "
                                "to re-login: %s" % e)
            bundle = login(username, password,
                           client_id=bundle.get("client_id"), path=path, log=log)
    return bundle


# --------------------------------------------------------------------------
# API client
# --------------------------------------------------------------------------

class BeatportClient:
    """Authenticated v4 catalog client. Thread: one client per worker."""

    def __init__(self, bundle=None, username=None, password=None,
                 token_path=TOKEN_FILE, log=None, throttle_min=THROTTLE_MIN):
        self.token_path = token_path
        self._log_fn = log
        self.throttle_min = throttle_min
        if bundle is None:
            bundle = ensure_token(username, password, path=token_path, log=log)
        self.bundle = bundle
        if self.bundle.get("link_device_id"):
            self._log("token: LINK mode (device %s…, scope %s, user %s)" % (
                self.bundle["link_device_id"][:8], self.bundle.get("scope"),
                self.bundle.get("username")))

    # -- plumbing ----------------------------------------------------------

    def _log(self, msg):
        if self._log_fn:
            self._log_fn(msg)

    def _bearer(self):
        return "%s %s" % (self.bundle.get("token_type", "Bearer"),
                          self.bundle["access_token"])

    def _api_headers(self):
        """Auth headers for api.beatport.com. LINK bundles (link_device_id)
        also carry X-LINK-DEVICE-ID + the libbeatport UA (proven 2026-12-26)."""
        h = {"Authorization": self._bearer(), "Accept": "application/json"}
        dev = self.bundle.get("link_device_id")
        if dev:
            h["X-LINK-DEVICE-ID"] = dev
            h["User-Agent"] = self.bundle.get("user_agent", "libbeatport/v2.8.3")
        return h

    def api_get(self, path, params=None, _retried_auth=False):
        url = API_BASE + path
        if params:
            url += ("&" if "?" in url else "?") + urlencode(params)
        status, _h, body = http_send("GET", url, headers=self._api_headers(),
                                     min_interval=self.throttle_min)
        if status == 401 and self.bundle.get("refresh_token") and not _retried_auth:
            self._log("401 — refreshing token and retrying")
            try:
                self.bundle = refresh_token(self.bundle, path=self.token_path, log=self._log_fn)
            except AuthError as e:
                raise APIError(401, url, body, "token expired and refresh failed: %s" % e)
            return self.api_get(path, params, _retried_auth=True)
        if status >= 400:
            raise APIError(status, url, body)
        if not body:
            return {}
        return json.loads(body.decode("utf-8", "replace"))

    # -- catalog -------------------------------------------------------------

    def search(self, q, type="tracks", page=1, per_page=25, **filters):
        params = {"q": q, "page": page, "per_page": per_page}
        if type:
            params["type"] = type
        params.update({k: v for k, v in filters.items() if v is not None})
        return self.api_get("/catalog/search/", params)

    def track(self, tid):
        return self.api_get("/catalog/tracks/%s/" % tid)

    def download_info(self, tid, quality):
        return self.api_get("/catalog/tracks/%s/download/" % tid, {"quality": quality})

    def stream_info(self, tid):
        return self.api_get("/catalog/tracks/%s/stream/" % tid)

    def audio_files(self, tid):
        return self.api_get("/catalog/tracks/%s/audio-files/" % tid)

    def track_images(self, tid):
        return self.api_get("/catalog/tracks/%s/images/" % tid)

    def release_tracks(self, rid, per_page=100):
        out, page = [], 1
        while True:
            data = self.api_get("/catalog/releases/%s/tracks/" % rid,
                                {"page": page, "per_page": per_page})
            out.extend(data.get("results") or [])
            if not data.get("next"):
                return out
            page += 1

    def chart_tracks(self, cid, per_page=100):
        out, page = [], 1
        while True:
            data = self.api_get("/catalog/charts/%s/tracks/" % cid,
                                {"page": page, "per_page": per_page})
            out.extend(data.get("results") or [])
            if not data.get("next"):
                return out
            page += 1

    def playlist_tracks(self, pid, per_page=100):
        out, page = [], 1
        while True:
            data = self.api_get("/catalog/playlists/%s/tracks/" % pid,
                                {"page": page, "per_page": per_page})
            out.extend(data.get("results") or [])
            if not data.get("next"):
                return out
            page += 1

    def artist_tracks(self, aid, per_page=100):
        out, page = [], 1
        while True:
            data = self.api_get("/catalog/artists/%s/tracks/" % aid,
                                {"page": page, "per_page": per_page})
            out.extend(data.get("results") or [])
            if not data.get("next"):
                return out
            page += 1

    def genre_top(self, gid, num=50):
        num = max(1, min(int(num), 100))
        return self.api_get("/catalog/genres/%s/top/%d/" % (gid, num))

    def track_top(self, num=50):
        num = max(1, min(int(num), 100))
        return self.api_get("/catalog/tracks/top/%d/" % num)

    # -- account ---------------------------------------------------------------

    def my_account(self):
        return self.api_get("/my/account/")

    def streaming_quality(self):
        data = self.api_get("/my/streaming-quality/")
        # Live shape is a list of {"quality": tier, "available": …} objects;
        # callers read tier keys, so normalize (2.2.10: the raw list crashed
        # the GUI's post-plan entitlement check on 'list'.get).
        if isinstance(data, list):
            data = {q.get("quality"): q for q in data
                    if isinstance(q, dict) and q.get("quality")}
        return data

    def downloads(self, per_page=25):
        return self.api_get("/my/downloads/", {"per_page": per_page})

    def locker_tracks(self, per_page=50):
        """Tracks in the Beatport locker listing (/my/beatport/tracks/).

        Same params the rekordbox Beatport pane uses. NB (2026-12-26): the
        listing stays empty until tracks are actually downloaded through
        rekordbox — purchases alone do not populate it.
        """
        out, page = [], 1
        while True:
            data = self.api_get("/my/beatport/tracks/", {
                "page": page, "per_page": per_page,
                "order_by": "-release_date,release_id",
                "include_facets": "false", "preorder": "false"})
            res = data.get("results") or []
            out.extend(t for t in res if isinstance(t, dict) and t.get("id"))
            if not data.get("next") or not res:
                return out
            page += 1
            if page > 100:
                return out

    def introspect(self):
        status, _h, body = http_send("GET", INTROSPECT_URL,
                                     headers=self._api_headers())
        if status >= 400:
            raise APIError(status, INTROSPECT_URL, body)
        return json.loads(body.decode("utf-8", "replace")) if body else {}

    # -- artwork ---------------------------------------------------------------

    def image_bytes(self, image, size="1400x1400"):
        """image: full URL or geo-media uuid. Returns bytes or None."""
        if not image:
            return None
        if isinstance(image, dict):
            # API track detail sends {"uri": …, "dynamic_uri": …, "id": …}
            image = image.get("uri") or image.get("url") or image.get("uuid")
        if not isinstance(image, str) or not image:
            return None
        url = image if image.startswith("http") else \
            "https://geo-media.beatport.com/image_size/%s/%s.jpg" % (size, image)
        for hdrs in ({"Authorization": self._bearer()}, {}):
            status, _h, body = http_send("GET", url, headers=hdrs or None)
            if status == 200 and body:
                return body
        return None


# --------------------------------------------------------------------------
# naming / tags / ffprobe
# --------------------------------------------------------------------------

_BAD_FN_CHARS = re.compile(r'[\\/:*?"<>|\r\n\t]+')
_WS = re.compile(r"\s+")


def safe_name(s, limit=180):
    s = _BAD_FN_CHARS.sub(" ", str(s or ""))
    s = _WS.sub(" ", s).strip(" .")
    return s[:limit] or "untitled"


def artist_names(meta):
    names = [a.get("name", "") for a in (meta.get("artists") or []) if a.get("name")]
    return names or ["Unknown Artist"]


def track_title(meta):
    name = (meta.get("name") or "untitled").strip()
    mix = (meta.get("mix_name") or "").strip()
    if mix and mix.lower() not in name.lower():
        name = "%s (%s)" % (name, mix)
    return name


def build_filename(meta, ext):
    return "%s - %s.%s" % (safe_name(", ".join(artist_names(meta))),
                           safe_name(track_title(meta)), ext)


# ------------------------------------------------------- extended-mix preference

def _norm_title(s):
    """Normalize a track title for version matching (case/whitespace only)."""
    return _WS.sub(" ", str(s or "")).strip().lower()


def _mix_rank(meta):
    """0 = Extended Mix, 1 = something *extended*, 2 = anything else."""
    mx = (meta.get("mix_name") or "").strip().lower()
    if mx == "extended mix":
        return 0
    if "extended" in mx:
        return 1
    return 2


def find_extended_version(client, meta, log=None):
    """Prefer the Extended Mix of a track — Beatport-only rule (2026-12-26).

    Beatport stores the mixes of one song as SEPARATE track records, usually on
    DIFFERENT releases (e.g. Original Mix on a festival compilation, Extended
    Mix on the Gearbox single). Same song == same slug + same artist-id set +
    same normalized title. Searches the catalog for the title, filters to those
    version siblings, prefers "Extended Mix". Returns the requested meta
    unchanged when no extended sibling exists — or on any failure (never
    raises; the download just proceeds with the requested track).
    """
    log = log or (lambda m: None)
    base = _norm_title(meta.get("name"))
    slug = (meta.get("slug") or "").lower()
    aids = {a.get("id") for a in (meta.get("artists") or []) if a.get("id")}
    if not base or not slug:
        return meta
    try:
        data = client.search(meta.get("name") or "", type="tracks", per_page=50)
    except (APIError, BPError) as e:
        log("extended-pref: search failed (%s) — keeping requested track" % e)
        return meta
    cands = []
    for r in (data or {}).get("tracks") or (data or {}).get("results") or []:
        if not isinstance(r, dict) or r.get("id") == meta.get("id"):
            continue
        if _norm_title(r.get("name")) != base:
            continue
        if (r.get("slug") or "").lower() != slug:
            continue
        rids = {a.get("id") for a in (r.get("artists") or []) if a.get("id")}
        if rids != aids:
            continue
        cands.append(r)
    pool = list(cands)
    if not any(c.get("id") == meta.get("id") for c in pool):
        pool.append(meta)
    best = min(pool, key=lambda t: (_mix_rank(t), -(t.get("length_ms") or 0),
                                    -(t.get("id") or 0)))
    if _mix_rank(best) >= _mix_rank(meta):
        return meta                      # requested is already best (or tied)
    log("extended-pref: #%s %r (%s) -> #%s %r (%s)" % (
        meta.get("id"), (meta.get("name") or "").strip(), meta.get("mix_name"),
        best.get("id"), (best.get("name") or "").strip(), best.get("mix_name")))
    try:
        full = client.track(best["id"])  # full meta (image, release, ...)
        if full:
            return full
    except (APIError, BPError):
        pass
    return best


def find_ffmpeg(override=None):
    if override and os.path.exists(override):
        return override
    local = os.path.join(APP_DIR, "ffmpeg", "bin", "ffmpeg.exe")
    if os.path.exists(local):
        return local
    env = os.environ.get("FFMPEG_LOCATION")
    if env and os.path.exists(env):
        return env
    return shutil.which("ffmpeg")


def find_ffprobe(override=None):
    if override and os.path.exists(override):
        return override
    local = os.path.join(APP_DIR, "ffmpeg", "bin", "ffprobe.exe")
    if os.path.exists(local):
        return local
    env = os.environ.get("FFPROBE_LOCATION")
    if env and os.path.exists(env):
        return env
    p = shutil.which("ffprobe")
    if p:
        return p
    ff = find_ffmpeg()
    if ff:
        cand = os.path.join(os.path.dirname(ff), "ffprobe.exe")
        if os.path.exists(cand):
            return cand
    return None


def ffprobe_report(path, ffprobe=None):
    """Actual-delivered-format truth: codec, sample rate, bit depth, duration.

    CREATE_NO_WINDOW on every console child here (ffprobe, HLS ffmpeg): the
    GUI parent is pythonw and owns no console, so Windows hands a console
    child a brand-new console window of its own - a cmd flashing in the
    user's face for a split second on every download (2.2.40; the pyw call
    sites got the flag in the 2.2.2x no-cmd pass, the engine module did
    not). Safe from the CLI too: the child just shares no console."""
    ffprobe = ffprobe or find_ffprobe()
    if not ffprobe:
        return None
    try:
        out = subprocess.run(
            [ffprobe, "-v", "error",
             "-select_streams", "a:0",
             "-show_entries",
             "stream=codec_name,sample_rate,bits_per_raw_sample,bits_per_sample,channel_layout:format=format_name,duration,bit_rate",
             "-of", "json", path],
            capture_output=True, text=True, timeout=60,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        if out.returncode != 0:
            return {"error": (out.stderr or "")[-300:]}
        return json.loads(out.stdout or "{}")
    except (OSError, subprocess.TimeoutExpired, ValueError) as e:
        return {"error": str(e)[:300]}


def probe_line(rep):
    if not rep:
        return "ffprobe: not run"
    if rep.get("error"):
        return "ffprobe: %s" % rep["error"]
    st = (rep.get("streams") or [{}])[0]
    fmt = rep.get("format") or {}
    parts = []
    if st.get("codec_name"):
        parts.append(st["codec_name"])
    if st.get("sample_rate"):
        parts.append("%s Hz" % st["sample_rate"])
    depth = st.get("bits_per_raw_sample") or st.get("bits_per_sample")
    if depth:
        parts.append("%s-bit" % depth)
    fn = fmt.get("format_name")
    if fn and fn != st.get("codec_name"):
        parts.append(fn)
    if fmt.get("duration"):
        try:
            parts.append("%.1fs" % float(fmt["duration"]))
        except ValueError:
            pass
    return "ffprobe: " + (" · ".join(parts) or "unknown")


def _tagging(meta):
    """Build the tag dict from track metadata."""
    artists = ", ".join(artist_names(meta))
    remixer = ", ".join(r.get("name", "") for r in (meta.get("remixers") or []) if r.get("name"))
    release = (meta.get("release") or {}).get("name") or ""
    label = ((meta.get("release") or {}).get("label") or {}).get("name") or ""
    genre = (meta.get("genre") or {}).get("name") or ""
    key = (meta.get("key") or {}).get("name") or ""
    _kd = meta.get("key") or {}
    camelot = _kd.get("camelot") or ""
    if not camelot and _kd.get("camelot_number") is not None and _kd.get("camelot_letter"):
        # API sends camelot as {camelot_number, camelot_letter}, not a string
        camelot = "%s%s" % (_kd["camelot_number"], _kd["camelot_letter"])
    bpm = meta.get("bpm")
    try:
        bpm = int(round(float(bpm))) if bpm else None
    except (TypeError, ValueError):
        bpm = None
    number = meta.get("number")
    try:
        number = int(number) if number else None
    except (TypeError, ValueError):
        number = None
    pub = (meta.get("publish_date") or "")[:4] or None
    return {
        "title": track_title(meta),
        "artist": artists,
        "remixer": remixer or None,
        "album": release or None,
        "label": label or None,
        "genre": genre or None,
        "key": key or None,
        "camelot": camelot or None,
        "bpm": bpm,
        "tracknumber": number,
        "year": pub,
        "isrc": meta.get("isrc") or None,
        "catalog": meta.get("catalog_number") or None,
    }


def tag_file(path, meta, art_bytes=None, log=None):
    """Best-effort tagging (mutagen lazy). Never fatal."""
    try:
        import mutagen
    except ImportError:
        if log:
            log("tagging: mutagen not installed — skipped")
        return False
    t = _tagging(meta)
    ext = path.rsplit(".", 1)[-1].lower()
    try:
        if ext == "flac":
            from mutagen.flac import FLAC, Picture
            f = FLAC(path)
            if t["title"]:
                f["TITLE"] = t["title"]
            if t["artist"]:
                f["ARTIST"] = t["artist"]
                f["ALBUMARTIST"] = t["artist"]
            if t["album"]:
                f["ALBUM"] = t["album"]
            if t["year"]:
                f["DATE"] = t["year"]
            if t["genre"]:
                f["GENRE"] = t["genre"]
            if t["tracknumber"]:
                f["TRACKNUMBER"] = str(t["tracknumber"])
            if t["label"]:
                f["LABEL"] = t["label"]
            if t["bpm"]:
                f["BPM"] = str(t["bpm"])
            if t["key"]:
                f["KEY"] = t["key"] + ((" " + t["camelot"]) if t["camelot"] else "")
            if t["catalog"]:
                f["CATALOGNUMBER"] = t["catalog"]
            if t["isrc"]:
                f["ISRC"] = t["isrc"]
            if art_bytes:
                import base64
                pic = Picture()
                pic.type = 3
                pic.mime = "image/jpeg"
                pic.data = art_bytes
                # mutagen 1.48 FLAC: pictures live in the Vorbis comment as a
                # base64 metadata_block_picture (no .pics / .add_picture attr).
                f["metadata_block_picture"] = [
                    base64.b64encode(pic.write()).decode("ascii")]
            f.save()
        elif ext in ("m4a", "mp4", "aac"):
            from mutagen.mp4 import MP4, MP4Tags, MP4Cover
            tags = {}
            if t["title"]:
                tags["\xa9nam"] = t["title"]
            if t["artist"]:
                tags["\xa9ART"] = t["artist"]
                tags["aART"] = t["artist"]
            if t["album"]:
                tags["\xa9alb"] = t["album"]
            if t["year"]:
                tags["day"] = t["year"]
            if t["genre"]:
                tags["genre"] = t["genre"]
            if t["tracknumber"]:
                tags["trkn"] = [(t["tracknumber"], 0)]
            comment = []
            if t["remixer"]:
                comment.append("Remixer: %s" % t["remixer"])
            if t["label"]:
                comment.append(t["label"])
            if t["catalog"]:
                comment.append(t["catalog"])
            if t["isrc"]:
                comment.append("ISRC %s" % t["isrc"])
            if t["key"]:
                comment.append("%s%s" % (t["key"], (" (%s)" % t["camelot"]) if t["camelot"] else ""))
            if t["bpm"]:
                comment.append("%d BPM" % t["bpm"])
            if comment:
                tags["\xa9cmt"] = " · ".join(comment)
            if art_bytes:
                tags["covr"] = [MP4Cover(art_bytes, imageformat=MP4Cover.FORMAT_JPEG)]
            m = MP4(path)
            # mutagen 1.48: MP4Tags is a DictProxy — MP4Tags(dict) treats the
            # dict as a file object (→ load() TypeError). Build empty + update (B9).
            mt = MP4Tags()
            mt.update(tags)
            m.tags = mt
            m.save()
        elif ext == "mp3":
            from mutagen.id3 import (ID3, ID3NoHeaderError, TIT2, TPE1, TPE2, TALB,
                                     TCON, TYER, TRCK, TBPM, TSRC, TPUB, APIC)
            try:
                tags = ID3(path)
            except ID3NoHeaderError:
                tags = ID3()
            if t["title"]:
                tags["TIT2"] = TIT2(encoding=3, text=t["title"])
            if t["artist"]:
                tags["TPE1"] = TPE1(encoding=3, text=t["artist"])
                tags["TPE2"] = TPE2(encoding=3, text=t["artist"])
            if t["album"]:
                tags["TALB"] = TALB(encoding=3, text=t["album"])
            if t["year"]:
                tags["TYER"] = TYER(encoding=3, text=str(t["year"]))
            if t["genre"]:
                tags["TCON"] = TCON(encoding=3, text=t["genre"])
            if t["tracknumber"]:
                tags["TRCK"] = TRCK(encoding=3, text=str(t["tracknumber"]))
            if t["bpm"]:
                tags["TBPM"] = TBPM(encoding=3, text=str(t["bpm"]))
            if t["isrc"]:
                tags["TSRC"] = TSRC(encoding=3, text=t["isrc"])
            if t["label"]:
                tags["TPUB"] = TPUB(encoding=3, text=t["label"])
            if t["key"]:
                key_txt = t["key"] + ((" " + t["camelot"]) if t["camelot"] else "")
                try:
                    from mutagen.id3 import TKEY
                    tags["TKEY"] = TKEY(encoding=3, text=key_txt)
                except Exception:
                    pass
            if art_bytes:
                tags["APIC:cover(front)"] = APIC(encoding=3, mime="image/jpeg",
                                                 type=3, desc="cover(front)",
                                                 data=art_bytes)
            tags.save(path, v2_version=3)
        else:
            if log:
                log("tagging: no tagger for .%s — skipped" % ext)
            return False
        if log:
            log("tagged %s%s" % (os.path.basename(path),
                                 " + artwork" if art_bytes else ""))
        return True
    except Exception as e:
        if log:
            log("tagging failed (%s): %s" % (type(e).__name__, e))
        return False


# --------------------------------------------------------------------------
# download: direct file + HLS fallback
# --------------------------------------------------------------------------

def _fetch_to_file(url, bearer, dest, hooks=None, ctx=None):
    """Stream a URL to dest (via .part). Returns bytes.

    Presigned CDN locations self-authenticate; the Bearer header is only a
    fallback. 2026-12-26: assets.beatportprod.com answered a Bearer'd request
    with a transient 401 while plain/libbeatport/engine-UA fetches of the same
    URL all 200'd — so plain goes first, Bearer is retried on 401/403, and
    transport failures are wrapped in BPError (download_many only catches
    BPError/APIError — a raw HTTPError used to escape the whole batch).
    """
    total = None
    done = 0
    part = dest + ".part"
    variants = [{}, {"Authorization": bearer, "User-Agent": USER_AGENT}]
    for i, hdrs in enumerate(variants):
        req = urllib.request.Request(url, headers=hdrs)
        try:
            with urllib.request.urlopen(req, timeout=max(TIMEOUT, 120)) as resp:
                cl = resp.headers.get("Content-Length")
                if cl:
                    try:
                        total = int(cl)
                    except ValueError:
                        total = None
                with open(part, "wb") as f:
                    while True:
                        chunk = resp.read(262144)
                        if not chunk:
                            break
                        f.write(chunk)
                        done += len(chunk)
                        if hooks and hooks.get("progress"):
                            hooks["progress"](done, total, ctx)
            os.replace(part, dest)
            return done
        except urllib.error.HTTPError as e:
            if e.code in (401, 403) and i + 1 < len(variants):
                try:
                    e.read()
                except Exception:
                    pass
                continue                    # retry with the next header variant
            raise BPError("download HTTP %s from %s"
                          % (e.code, urllib.parse.urlparse(url).netloc)) from e
        except (urllib.error.URLError, OSError, TimeoutError) as e:
            raise BPError("download transport failure for %s: %s"
                          % (urllib.parse.urlparse(url).netloc, e)) from e


def resolve_download(client, tid, quality):
    """Quality ladder on /download/. Returns (served_quality, location, info)
    or None when the whole ladder is exhausted."""
    if quality not in QUALITY_LADDER:
        quality = "lossless"
    ladder = QUALITY_LADDER[QUALITY_LADDER.index(quality):]
    tried = []
    for q in ladder:
        tried.append(q)
        try:
            info = client.download_info(tid, q)
        except APIError as e:
            client._log("  download ?quality=%s -> HTTP %s (%s)" % (q, e.status, e.detail))
            if e.status in (403, 404, 402, 409):
                continue            # plan gate / no file at this tier -> step down
            raise
        loc = info.get("location")
        if loc:
            served = (info.get("stream_quality") or q).lstrip(".")
            return served, loc, info
        client._log("  download ?quality=%s -> 200 but no location field" % q)
    return None


def _hls_pick_best(master_text, base_url):
    """Highest-BANDWIDTH variant URI + its CODECS string from a master m3u8."""
    best_uri, best_bw, best_codecs = None, -1, ""
    lines = master_text.splitlines()
    for i, ln in enumerate(lines):
        if ln.startswith("#EXT-X-STREAM-INF"):
            m = re.search(r"BANDWIDTH=(\d+)", ln)
            bw = int(m.group(1)) if m else 0
            codecs_m = re.search(r"CODECS=\"([^\"]+)\"", ln)
            for j in range(i + 1, len(lines)):
                u = lines[j].strip()
                if u and not u.startswith("#"):
                    if bw > best_bw:
                        best_bw, best_uri = bw, urljoin(base_url, u)
                        best_codecs = codecs_m.group(1) if codecs_m else ""
                    break
    return best_uri, best_bw, best_codecs


def hls_download(client, tid, stream_info, dest_base, hooks=None, ctx=None):
    """HLS fallback: master playlist -> best rendition -> ffmpeg copy -> file."""
    ffmpeg = find_ffmpeg()
    if not ffmpeg:
        raise BPError("HLS fallback needs ffmpeg (none found)")
    master = stream_info.get("stream_url")
    if not master:
        raise BPError("stream info without stream_url")
    client._log("  HLS: fetching master playlist ...")
    status, _h, body = http_send("GET", master, headers={"Authorization": client._bearer()})
    if status != 200:
        status, _h, body = http_send("GET", master)      # maybe signed, no auth needed
        if status != 200:
            raise BPError("master playlist HTTP %s" % status)
    text = body.decode("utf-8", "replace")
    best_uri, bw, codecs = _hls_pick_best(text, master)
    ext = "flac" if "flac" in codecs.lower() else "m4a"
    dest = dest_base + "." + ext
    targets = [u for u in (master, best_uri) if u]
    last_err = ""
    for url in targets:
        for with_auth in (True, False):
            hdrs = []
            if with_auth:
                hdrs = ["-headers", "Authorization: Bearer %s\r\n" % client.bundle["access_token"]]
            cmd = [ffmpeg, "-y", "-loglevel", "error"] + hdrs + [
                "-i", url, "-map", "0:a:0", "-c", "copy", dest + ".part." + ext]
            client._log("  HLS: ffmpeg %s %s ..." %
                        ("(auth)" if with_auth else "(plain)",
                         "master" if url == master else "best rendition %d bps" % bw))
            try:
                proc = subprocess.run(cmd, capture_output=True, text=True,
                                      timeout=HLS_TIMEOUT,
                                      creationflags=getattr(
                                          subprocess, "CREATE_NO_WINDOW", 0))
            except subprocess.TimeoutExpired:
                last_err = "ffmpeg timeout"
                continue
            if proc.returncode == 0 and os.path.exists(dest + ".part." + ext):
                os.replace(dest + ".part." + ext, dest)
                size = os.path.getsize(dest)
                if hooks and hooks.get("progress"):
                    hooks["progress"](size, size, ctx)
                return dest, size, {"hls": True, "bandwidth": bw, "codecs": codecs}
            last_err = (proc.stderr or "")[-300:]
            tail = last_err.strip().splitlines()
            client._log("  HLS attempt failed: %s" % (tail[-1] if tail else "no stderr"))
    raise BPError("HLS download failed after attempts: %s" % last_err)


def _has_attached_picture(path):
    """True when the audio file already embeds cover art. Beatport bakes a
    picture into the FLAC/MP4 it serves (2026-12-26), so the engine must not
    add a second one."""
    try:
        ext = os.path.splitext(path)[1].lower()
        if ext in (".flac", ".ogg", ".opus"):
            import mutagen
            f = mutagen.File(path)
            return bool(f is not None and getattr(f, "pictures", None))
        if ext in (".m4a", ".mp4"):
            from mutagen.mp4 import MP4
            m = MP4(path)
            return bool(m.tags and m.tags.get("covr"))
    except Exception:
        pass
    return False


def download_track(client, tid, folder, quality="lossless", hooks=None,
                   art=True, force=False, meta=None, ffprobe=None,
                   prefer_extended=True):
    """Download one track. Returns a result dict; raises on hard failure."""
    hooks = hooks or {}
    ctx = {"tid": tid}

    def log(msg):
        ctx_msg = msg
        if hooks.get("log"):
            hooks["log"](ctx_msg)

    if meta is None:
        meta = client.track(tid)          # 404 -> APIError (caller maps to not-found)
    requested_tid = str(tid)
    if prefer_extended:
        win = find_extended_version(client, meta, log=log)
        if win is not meta and str(win.get("id")) != str(tid):
            tid = str(win["id"])
            meta = win
            ctx["tid"] = tid
    ctx["meta"] = meta

    os.makedirs(folder, exist_ok=True)
    served, location, info = (None, None, None), None, None

    # 1) resolve a direct location via the quality ladder
    resolved = resolve_download(client, tid, quality)
    if resolved:
        served, location, info = resolved
    ext = QUALITY_EXT.get(served if served in QUALITY_EXT else quality, "m4a")
    if location:
        m = re.search(r"\.([A-Za-z0-9]{3,5})(?:\?|$)", urllib.parse.urlparse(location).path)
        if m:
            ext = m.group(1).lower()
    dest = os.path.join(folder, build_filename(meta, ext))

    if os.path.exists(dest) and os.path.getsize(dest) > 0 and not force:
        log("skip (already on disk): %s" % os.path.basename(dest))
        return {"tid": tid, "requested_tid": requested_tid, "path": dest,
                "skipped": True, "quality_served": served,
                "bytes": os.path.getsize(dest)}

    # 2) fetch: direct location, else HLS fallback
    if location:
        log("%s -> %s (%s)" % (tid, os.path.basename(dest),
                               QUALITY_LABEL.get(served, served)))
        nbytes = _fetch_to_file(location, client._bearer(), dest, hooks, ctx)
        src = {"direct": True, "stream_quality": info.get("stream_quality") if info else None}
    else:
        log("%s -> no direct location in ladder; HLS fallback" % tid)
        si = client.stream_info(tid)
        dest, nbytes, src = hls_download(client, tid, si,
                                         os.path.join(folder, _stem(dest)), hooks, ctx)
    ctx["bytes"] = nbytes

    # 3) verification + tags + artwork
    rep = ffprobe_report(dest, ffprobe)
    ctx["probe"] = rep
    log("  %s  (%.2f MiB)" % (probe_line(rep), nbytes / 1048576.0))

    art_bytes = None
    if art:
        try:
            art_bytes = client.image_bytes(meta.get("image"))
        except BPError:
            art_bytes = None
        if art_bytes and _has_attached_picture(dest):
            # Beatport bakes cover art into the FLAC/MP4 it serves — adding a
            # second APIC just bloats the file (2026-12-26)
            log("  cover art: file already carries one — keeping baked-in")
            art_bytes = None
    tag_file(dest, meta, art_bytes, log=log)

    result = {
        "tid": tid,
        "requested_tid": requested_tid,
        "path": dest,
        "skipped": False,
        "quality_requested": quality,
        "quality_served": served or "hls",
        "bytes": nbytes,
        "probe": rep,
        "title": track_title(meta),
        "artist": ", ".join(artist_names(meta)),
        "src": src,
    }
    if hooks.get("result"):
        hooks["result"](result, ctx)
    return result


def _stem(path):
    base = os.path.basename(path)
    return os.path.join(os.path.dirname(path), base.rsplit(".", 1)[0])


def download_many(client, tids, folder, quality="lossless", hooks=None,
                  art=True, force=False, prefer_extended=True):
    results, failures = [], []
    n = len(tids)
    for i, tid in enumerate(tids):
        if hooks.get("log"):
            hooks["log"]("(%d/%d) track %s" % (i + 1, n, tid))
        try:
            results.append(download_track(client, tid, folder, quality,
                                          hooks=hooks, art=art, force=force,
                                          prefer_extended=prefer_extended))
        except (BPError, APIError) as e:
            failures.append({"tid": tid, "error": str(e)})
            if hooks.get("log"):
                hooks["log"]("  FAILED %s: %s" % (tid, e))
            if hooks.get("fail"):
                hooks["fail"](e, {"tid": tid})
    if hooks.get("log"):
        hooks["log"]("batch done: %d ok, %d failed (of %d)"
                     % (len(results), len(failures), n))
    return {"results": results, "failures": failures}


# --------------------------------------------------------------------------
# URL helpers
# --------------------------------------------------------------------------

def track_id_from_url(url):
    m = _TRACK_URL_RE.search(url or "")
    return m.group(1) if m else None


def release_id_from_url(url):
    m = _RELEASE_URL_RE.search(url or "")
    return m.group(1) if m else None


# --------------------------------------------------------------------------
# CLI / headless verification
# --------------------------------------------------------------------------

def _cli_log(msg):
    print(msg, flush=True)


def cmd_probe(_args):
    """No-account liveness probe of the whole auth chain (house-rule check)."""
    ok = True
    print("== lane-2 chain probe (no account needed) ==")

    # 1. client-id scrape (cached fallback counts as alive)
    try:
        cid = scrape_client_id()
        print("[1] client-id scrape ....... OK   %s" % cid)
    except BPError as e:
        cached = _load_cached_client_id()
        if cached:
            cid = cached
            print("[1] client-id scrape ....... CACHED %s (live scrape: %s)" % (cached, e))
        else:
            cid = None
            ok = False
            print("[1] client-id scrape ....... FAIL %s" % e)

    # 2. dummy-cred login -> expect 403 "Incorrect username or password."
    jar = http.cookiejar.CookieJar()
    status, _h, body = http_send(
        "POST", LOGIN_URL,
        headers={"Content-Type": "application/json"},
        data=json.dumps({"username": "probe-nonexistent-user-42",
                         "password": "probe-wrong-password-42"}).encode(),
        jar=jar,
    )
    detail = _detail_from_body(body)
    good = status == 403 and "ncorrect" in detail
    ok = ok and good
    print("[2] dummy login .............. %s  HTTP %s  %r"
          % ("OK" if good else "??", status, detail))

    # 3. authorize without session -> expect redirect to login/post-message
    if cid:
        qs = urlencode({"client_id": cid, "response_type": "code",
                        "redirect_uri": REDIRECT_URI})
        status, hdrs, _b = http_send("GET", AUTHORIZE_URL + "?" + qs, no_redirect=True)
        loc = (hdrs.get("Location") or "") if hdrs else ""
        good = status in (301, 302, 303, 307, 308) and loc
        ok = ok and good
        print("[3] authorize (no session) .. %s  HTTP %s -> %s"
              % ("OK" if good else "??", status, loc[:100]))

    # 4. token endpoint, password grant with dummy creds (record behaviour)
    form = urlencode({"grant_type": "password",
                      "username": "probe-nonexistent-user-42",
                      "password": "probe-wrong-password-42",
                      "client_id": cid or ""}).encode()
    status, _h, body = http_send("POST", TOKEN_URL,
                                 headers={"Content-Type": "application/x-www-form-urlencoded"},
                                 data=form)
    print("[4] password grant (dummy) ... HTTP %s  %r" % (status, _detail_from_body(body)))

    # 5. endpoint matrix without token: 401 = exists, 404 = missing
    for label, path in [
        ("track detail", "/catalog/tracks/2247282/"),
        ("search", "/catalog/search/?q=test&type=tracks"),
        ("download", "/catalog/tracks/2247282/download/?quality=lossless"),
        ("stream", "/catalog/tracks/2247282/stream/"),
        ("audio-files", "/catalog/tracks/2247282/audio-files/"),
        ("my/downloads", "/my/downloads/"),
        ("my/streaming-quality", "/my/streaming-quality/"),
        ("bogus control", "/catalog/tracks/999999999/definitely-not/"),
    ]:
        status, _h, body = http_send("GET", API_BASE + path)
        mark = "401=exists" if status == 401 else ("404=missing" if status == 404 else "?")
        print("[5] %-22s HTTP %-3s %-12s %s" % (label, status, mark,
                                                 _detail_from_body(body)[:60]))

    # 6. health check
    status, _h, body = http_send("GET", API_BASE + "/health-check/")
    print("[6] health-check ............ HTTP %s  %s" % (status, _detail_from_body(body)[:60]))

    print("== probe %s ==" % ("PASSED" if ok else "CHECK MARKED LINES"))
    return 0 if ok else 1


def _folder_default():
    # House rule (2026-12-26): tool output folders live at drive roots, never
    # under C:\Users\<profile> — whatever the source. C:\Music is the canonical
    # landing spot for audio downloads; the download path creates it on demand.
    return r"C:\Music"


def _link_token_path(explicit=None):
    """Resolve the LINK token bundle: explicit arg, then APP_DIR, then ..\\_probe.

    The LINK bundle (rekordbox LINK OAuth) wins over the 600 s web token when
    present: 10 h expiry, app:locker+user:dj scope, device header for LINK
    endpoints. Whoever refreshes last owns the pair (rotation kills the old RT).
    """
    if explicit:
        return explicit
    for p in (LINK_TOKEN_FILE, os.path.join(WS_ROOT, "_probe", "beatport-tokens-link.json")):
        if os.path.exists(p):
            return p
    return None


def main(argv=None):
    ap = argparse.ArgumentParser(
        description="Beatport lane-2 engine (v4 API). Headless test + CLI download.")
    ap.add_argument("--scrape-client-id", action="store_true")
    ap.add_argument("--probe", action="store_true",
                    help="no-account liveness probe of the auth chain")
    ap.add_argument("--login", nargs=2, metavar=("USER", "PASS"))
    ap.add_argument("--client-id", default=None,
                    help="override the scraped OAuth client id for --login")
    ap.add_argument("--whoami", action="store_true")
    ap.add_argument("--search", metavar="QUERY")
    ap.add_argument("--type", default="tracks",
                    choices=["tracks", "artists", "labels", "charts", "releases",
                             "stems", "stem-packs"])
    ap.add_argument("--limit", type=int, default=25)
    ap.add_argument("--json", action="store_true", help="machine-readable output")
    ap.add_argument("--track", metavar="ID")
    ap.add_argument("--url", metavar="URL", help="beatport.com track or release URL")
    ap.add_argument("--release", metavar="ID")
    ap.add_argument("--chart", metavar="ID")
    ap.add_argument("--playlist", metavar="ID")
    ap.add_argument("--artist", metavar="ID")
    ap.add_argument("--genre", metavar="ID")
    ap.add_argument("--top", type=int, default=50)
    ap.add_argument("--quality", default="lossless", choices=QUALITY_LADDER)
    ap.add_argument("--folder", default=None)
    ap.add_argument("--no-art", action="store_true")
    ap.add_argument("--force", action="store_true")
    ap.add_argument("--ffmpeg", default=None)
    ap.add_argument("--token-file", default=TOKEN_FILE)
    ap.add_argument("--link-token-file", metavar="PATH",
                    help="LINK token bundle (auto: APP_DIR or workspace _probe)")
    ap.add_argument("--locker", action="store_true",
                    help="bulk: every track in the Beatport locker listing")
    ap.add_argument("--list", dest="list_file", metavar="FILE",
                    help="bulk: track URLs/IDs, one per line (# comments ok)")
    ap.add_argument("--no-extended-pref", action="store_true",
                    help="disable the Extended-Mix preference resolver")
    ap.add_argument("--refresh-token", action="store_true",
                    help="force a token refresh now (rotates; rewrites bundle)")
    ap.add_argument("--username", default=None, help="for re-login after expiry")
    ap.add_argument("--password", default=None)
    args = ap.parse_args(argv)

    if args.scrape_client_id:
        try:
            print(scrape_client_id())
        except BPError as e:
            cached = _load_cached_client_id()
            if not cached:
                raise
            print("live scrape failed (%s); using cached id" % e, file=sys.stderr)
            print(cached)
        return 0

    if args.probe:
        return cmd_probe(args)

    if args.login:
        bundle = login(args.login[0], args.login[1], client_id=args.client_id,
                       path=args.token_file, log=_cli_log)
        print("logged in as %s (scope: %s)" % (bundle.get("username"), bundle.get("scope")))
        return 0

    # everything else needs a client (LINK bundle wins when present: 10 h
    # expiry + locker scope + device header, vs the 600 s web token)
    def make_client():
        return BeatportClient(
            username=args.username, password=args.password,
            token_path=_link_token_path(args.link_token_file) or args.token_file,
            log=_cli_log,
        )

    if args.whoami:
        c = make_client()
        acct = c.my_account()
        print(json.dumps(acct, indent=2)[:2000])
        try:
            q = c.streaming_quality()
            print("streaming quality:", json.dumps(q)[:500])
        except APIError as e:
            print("streaming quality: HTTP %s %s" % (e.status, e.detail))
        return 0

    if args.search:
        c = make_client()
        data = c.search(args.search, type=args.type, per_page=min(args.limit, 100))
        results = data.get("tracks") or data.get("results") or []
        if args.json:
            print(json.dumps(data, indent=2))
            return 0
        print("%s results (count=%s):" % (args.type, data.get("count")))
        for r in results[:args.limit]:
            if args.type == "tracks":
                print("  %-9s %-45s %-30s %s BPM %s" % (
                    r.get("id"),
                    track_title(r)[:45],
                    ", ".join(artist_names(r))[:30],
                    ((r.get("genre") or {}).get("name") or "")[:22],
                    r.get("bpm")))
            else:
                print("  %-9s %s" % (r.get("id"), r.get("name")))
        return 0

    if args.refresh_token:
        rpath = _link_token_path(args.link_token_file) or args.token_file
        bundle = _load_token_file(rpath)
        if not bundle:
            print("no token bundle at %s" % rpath)
            return 2
        b = refresh_token(bundle, path=rpath, log=_cli_log)
        print("refreshed OK: access=%s… expires_in=%ss scope=%s" % (
            (b.get("access_token") or "")[:12], b.get("expires_in"), b.get("scope")))
        print("bundle rewritten -> %s" % rpath)
        return 0

    # --- batch/download commands ------------------------------------------
    folder = args.folder or _folder_default()
    c = None
    tids = []
    if args.track:
        tids = [args.track]
    elif args.url:
        m_tid = track_id_from_url(args.url)
        m_rel = release_id_from_url(args.url)
        if m_tid:
            tids = [m_tid]
        elif m_rel:
            c = make_client()
            tids = [str(t.get("id")) for t in c.release_tracks(m_rel)]
            _cli_log("release %s -> %d tracks" % (m_rel, len(tids)))
        else:
            print("no track/release id found in URL")
            return 2
    elif args.locker:
        c = make_client()
        tids = [str(t.get("id")) for t in c.locker_tracks() if t.get("id")]
        _cli_log("locker listing -> %d tracks" % len(tids))
        if not tids:
            print("locker listing is empty — expected until tracks are actually "
                  "downloaded through rekordbox; use --list FILE or --url instead")
            return 2
    elif args.list_file:
        seen = set()
        with open(args.list_file, encoding="utf-8") as f:
            for line in f:
                line = line.split("#", 1)[0].strip()
                if not line:
                    continue
                m = track_id_from_url(line) or (line if line.isdigit() else None)
                if m and m not in seen:
                    seen.add(m)
                    tids.append(m)
        _cli_log("--list %s -> %d unique track ids" % (args.list_file, len(tids)))
    elif args.release:
        c = make_client()
        tids = [str(t.get("id")) for t in c.release_tracks(args.release)]
    elif args.chart:
        c = make_client()
        tids = [str(t.get("id")) for t in c.chart_tracks(args.chart)]
    elif args.playlist:
        c = make_client()
        tids = [str(t.get("id")) for t in c.playlist_tracks(args.playlist)]
    elif args.artist:
        c = make_client()
        tids = [str(t.get("id")) for t in c.artist_tracks(args.artist)]
    elif args.genre:
        c = make_client()
        data = c.genre_top(args.genre, args.top)
        if isinstance(data, list):
            tids = [str(t.get("id")) for t in data]
        elif isinstance(data, dict):
            tids = [str(t.get("id")) for t in (data.get("results") or [])]
    else:
        ap.print_help()
        return 2

    if not tids:
        print("nothing to download (0 track ids)")
        return 2

    if c is None:
        c = make_client()
    hooks = {"log": _cli_log}
    out = download_many(c, tids, folder, quality=args.quality, hooks=hooks,
                        art=not args.no_art, force=args.force,
                        prefer_extended=not args.no_extended_pref)
    if args.json:
        print(json.dumps(out, indent=2, default=str))
    return 0 if not out["failures"] else 1


if __name__ == "__main__":
    sys.exit(main())