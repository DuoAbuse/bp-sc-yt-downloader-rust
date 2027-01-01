# -*- coding: utf-8 -*-
"""bp_match.py — Beatport candidate search + match gate (F2).

The Beatport side of the fused downloader's router: given a SoundCloud
playlist entry, find the same recording on Beatport and decide how sure we
are (FUSED_APP_ROADMAP.md §3.3/§3.4/§5.1):

  * lane 2 (own Beatport Streaming account, beatport_engine.BeatportClient)
    is preferred; lane 1 (beatport-downloader.com PRO demo,
    pro_engine.ProClient — unauthenticated search works) is the fallback.
  * search_candidates(entry, ...) -> (lane_used, rows) — normalised rows,
    per_page 100 stream / 25 pro, ~0.4-0.5 s engine throttle, cache so
    re-plans cost zero API calls.
  * gate(entry, candidates) -> {tier, reason, chosen_variant, gates} —
    EXACT / STRONG / WEAK / NONE per §3.4.

Matching reuses the app's battle-tested SC/YT core (scyt_match.py, F1)
instead of inventing a second matcher:

  * _same_song carries the named-remix-group gate — the LAZARUS trap
    ("Anthem 2006 (LAZARUS Remix)" must not be stood in for by the bare
    Original) and the leet/accent/diacritic folds come for free.
  * _named_remix_groups splits edit groups on the BP side too (mix_name is
    a separate field on BP rows, so both sides are checked).
  * _credit_in / _artist_aliases do the artist check (split acts on
    ,;&/ft/x + stopwords, token overlap with run-together tolerance).
  * yt_match_candidate ranks the rows (title coverage + precision + credit
    signals); its score only ORDERS candidates — the tier comes from the
    explicit gate booleans below, never from the float.

Gate order (§3.3), evaluated per candidate:
  1. credit   — _credit_in against the BP artist field first, then the
                title/mix hay ("title" state = act named only in the title,
                e.g. inside "(X Remix)" on somebody else's release — the
                artist field is counter-evidence, capped at WEAK). "token"
                state: some act token sits in the artist field (e.g.
                "Hypnotik" for credit "HYPNØTIK X GO$PEL"); treated as full
                for tier purposes because _same_song guards the recording.
  2. identity — _same_song(SC title, "BP title (mix_name)", credit).
  3. remix    — SC named-edit groups vs BP groups: aligned / conflict /
                bare (SC asked, BP carries none) / not_asked.
  4. duration — |SC − BP| ≤ 10 s = "ok" (the right edit), ≤ 45 s = "near",
                beyond = "off" (teaser/liveset/wrong edit); unknown when
                either side lacks a duration. Duration arbitrates between
                mix variants; it never arbitrates the edit NAME.
  5. year     — §3.6.1: BP search is fuzzy; a 4-digit year in the SC title
                must appear in the candidate (year field or title), else
                "mismatch" caps the tier at WEAK. The 2006 anthem must not
                tier as the 2019 one.
  6. isrc     — boost only, never a veto: the same recording carries
                different ISRCs across labels/re-presses.
  7. bpm      — informational cross-check (gates["bpm_diff"]).

Tiers (§3.4):
  EXACT  credit full/token · identity · no remix conflict · duration ok ·
         year ok/unknown.
  STRONG credit full/token · identity · no remix conflict · year ok/unknown
         · duration near/unknown.
  WEAK   identity with any credit present AND the title-exact gate below,
         or a LABELLED mismatch without identity (year mismatch, or both
         sides naming different edits) — title-only credit needs the
         identity itself.
  NONE   no candidates, or the artist credit is absent from every row, or
         nothing above holds (DJ mixes, wrong-year anthems, bare originals
         standing in for named edits, title coincidences land here).

WEAK evidence gates (2.2.42, from the 2026-12-28 144-row audit: 11 of 20
WEAK rows were wrong-song coincidences; none of the 9 correct ones moved):
  * title-exact — SC title core and BP title+mix name the same song:
    identity-token sets equal after stripping edit/family/version
    vocabulary, or the BP side is the SC side plus bracketed-group tokens
    only ("Prophecies" vs "Prophecies (Anderex Remix)"). Bare containment
    ("WANT ME" inside "Don't Tell Me You Want Me") is NOT exact.
  * author — the duration-near bucket additionally needs the SC author to
    appear on the row side (artist, title or mix): the act vouches for the
    row. ok/off/unknown buckets need only title-exactness.
  * rule B' (no identity + credit) fires only on labelled mismatches:
    year mismatch or a both-named edit conflict. Duration-near alone no
    longer vouches for an unrelated title.

Extended-sibling preference (§3.4.1): when the chosen row is an
Original/Radio/Club-type mix, the SC title does not itself ask for one
(a version qualifier other than "extended"), and the rows carry an
Extended sibling (same title, same artist, credit full/token, no remix
conflict, no year mismatch, duration known), the sibling wins and the row
tiers at most STRONG. SC rips of hard-techno tracks are the Extended
version even when the SC duration sits on the Original (2026-12-28 user
report: Jurassic, Don't Rip My Kick B*tch, Funky Fat Beat all shipped the
Original; the Extended runs 20-30 s longer and the user's rips are the
Extended). Closest duration wins when several siblings exist. 2.2.58
tightens both WEAK rules: the sibling must not be much SHORTER than the
chosen mix (an Extended adds a 20-30 s tail, it never subtracts a third
of the track), and WEAK rule A' treats a known SC author the row side
never mentions as counter-evidence when the credit is unknown.

Entry shape (what F3's router passes; everything but title optional):
  {"title": str, "artist": str, "author": str, "duration": seconds|str,
   "isrc": str, "bpm": number, "url": str}

Canonical candidate row (both lanes normalise to this; superset of
pro_engine.track_from_result):
  {"id", "title", "mix_name", "artist", "label", "album", "genre", "bpm",
   "key", "isrc", "year", "duration" (float seconds|None), "duration_raw",
   "preview_url", "stream_url", "artwork_url", "source", "lane", "channel"}

Headless: no tkinter. Lane-2 bootstrap (trial credentials):
  python beatport_engine.py --login USER PASS   -> beatport-tokens.json
  (resolve_lanes picks the stream lane up automatically once the cache
  exists; lane 1 search needs nothing.)

CLI:
  python bp_match.py --entry "HYPNØTIK X GO$PEL - HATRED" --dur 233
  python bp_match.py --search "reinier zonneveld" --lane auto --limit 10
  python bp_match.py --entry "..." --json

R5: new file next to the engines; nothing here writes to the projects.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
import unicodedata

_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

import beatport_engine as bpe
import pro_engine as pe
import scyt_match as sm
from scyt_match import (AUTHOR_STOPWORDS, EDIT_WORDS, FAMILY,
                        VERSION_QUALIFIERS, _artist_aliases, _credit_in,
                        _drop_edit_only_groups, _named_remix_groups,
                        _norm_title, _same_song, _tokens_in,
                        clean_freedl_title, yt_match_candidate)

ENGINE_VERSION = "0.1.0"

LANE_PREFS = ("auto", "stream", "pro")
_LANE_ORDER = {"auto": ("stream", "pro"),
               "stream": ("stream",),
               "pro": ("pro",)}
_LANE_PLAIN = {"stream": "My Streaming", "pro": "PRO demo"}

DUR_OK = 10.0          # §3.3: |SC − BP| ≤ 10 s = the right edit
DUR_NEAR = 45.0        # beyond this: teaser / liveset / wrong edit
_YEAR_RE = re.compile(r"\b(?:19|20)\d{2}\b")
_DASH_RE = re.compile(r"\s[-–—]\s")
_OPEN = "([{"
_CLOSE = ")]}"


# --------------------------------------------------------------------------
# durations
# --------------------------------------------------------------------------

def parse_duration(v):
    """Seconds as float from int/float, "M:SS", "H:MM:SS", bare "SS" or None.

    Lane 1 serves "5:34" strings; lane 2 (v4) serves integer seconds; F3
    entries carry yt-dlp seconds. Anything unparseable is None (unknown),
    never a crash — duration gates degrade to "unknown" then.
    """
    if v is None or v == "":
        return None
    if isinstance(v, (int, float)):
        return float(v)
    s = str(v).strip()
    if not s:
        return None
    try:
        return float(s)                      # bare "334"
    except ValueError:
        pass
    parts = s.split(":")
    if not 1 <= len(parts) <= 3:
        return None
    total = 0.0
    for p in parts:
        p = p.strip()
        if not p.isdigit():
            return None
        total = total * 60 + int(p)
    return total


# --------------------------------------------------------------------------
# entry helpers — cleaning, credit split, query building
# --------------------------------------------------------------------------

def clean_entry_title(entry):
    """NFKC-fold (bold 𝐅𝐑𝐄𝐄 → FREE), strip free-download promos, drop a
    trailing "by <name>" credit that repeats the entry's own author field,
    and a leftover leading separator ("| TITLE"); collapse whitespace.

    The promo strip is query-side, not name-side (2.2.31): every caller of
    this helper builds a search query or a gate comparison, never a
    filename — and the config toggles govern filenames (2.2.13). With every
    rule off and clean_core importable, the core path returned the title
    untouched and "FREE DL | …" poisoned recall (suite T3/T13 caught it).
    force_freedl keeps the strip unconditional.

    2.2.73: SC card titles arrive as "Song by Uploader" with the same
    uploader in the author field, and build_query's 2.2.58 author fallback
    then appended the credit a third time ("Bounce & Bass TAKE AWAY THE
    PAIN by Bounce & Bass"). The PRO service's fuzzy search anchored on the
    repetition and answered with tracks *titled* Bounce & Bass (Tony
    Romera) and "Bounce The Bass" — 21 rows, none of them the recording,
    while the clean query returned it at rank 1 three times out of three
    (probed live 2026-12-29). The suffix only goes when it names the
    entry's own author (alphanumeric-folded compare, so "&"/case/spacing
    variants match) and carries no closing bracket, so "(Remixed by Bob)"
    or "Cover by Bob" under a different author field stay."""
    t = unicodedata.normalize("NFKC", entry.get("title") or "")
    t = clean_freedl_title(t, force_freedl=True)
    t = re.sub(r"^[\s|·•~*/#]+", "", t).strip()
    t = re.sub(r"\s+", " ", t)
    author = (entry.get("author") or "").strip()
    if author:
        i = t.lower().rfind(" by ")
        if i > 0:
            head, tail = t[:i].strip(), t[i + 4:].strip()
            fold = lambda s: re.sub(r"[^a-z0-9]", "", s.lower())
            if (head and fold(tail) == fold(author)
                    and not any(c in tail for c in ")]}")):
                t = head
    return t


def split_credit(title):
    """("Artist", "Song") when the title leads with a credit before a dash
    that sits outside brackets; else ("", title). "D-Block & S-te-Fan" never
    splits (no spaced dash); "[Hard Edit]" never splits (bracket depth)."""
    t = title or ""
    depth = 0
    first = None
    for i, ch in enumerate(t):
        if ch in _OPEN:
            depth += 1
        elif ch in _CLOSE:
            depth = max(0, depth - 1)
        elif depth == 0 and first is None:
            m = _DASH_RE.match(t, i)
            if m:
                first = m
    if first is None:
        return "", t
    credit = t[:first.start()].strip(" |·•~/")
    rest = t[first.end():].strip()
    if not credit or len(credit) > 80 or not re.search(r"[A-Za-z0-9]", credit):
        return "", t
    return credit, rest


def resolve_credit(entry):
    """The artist credit line: explicit field first, else the title's
    "Artist - Song" left side (the corpus almost always carries it).
    2.2.58: the SC author field feeds build_query/cache_key but NOT this
    line — an author-fallback credit would gate the whole pool by an
    uploader alias ("Summertime Sadness"/Josh C, T17's Hands Up shape);
    the credit stays unknown and the WEAK evidence gate decides."""
    credit = (entry.get("artist") or "").strip()
    if credit:
        return credit
    return split_credit(clean_entry_title(entry))[0]


def build_query(entry):
    """BP search query: credit + title core. Edit groups are KEPT (they are
    identity — "(Extended Mix)" narrows nothing harmful) and the year stays
    (§3.6.1: the token gate verifies it, fuzzy search alone never does).
    When the artist field is given separately and the title repeats it as a
    leading "Artist - " credit, the credit is stripped from the title so the
    query is "Credit Title", not "Credit Artist Title"."""
    t = clean_entry_title(entry)
    credit = (entry.get("artist") or "").strip()
    if credit:
        c2, t2 = split_credit(t)
        if c2 and _norm_title(c2) == _norm_title(credit):
            t = t2
    else:
        credit, t = split_credit(t)
        if not credit:
            # 2.2.58: the SC author field vouches for the query too — a
            # title-only search on a generic one-word title returns the
            # whole pool; the act name narrows it to the real recording.
            credit = (entry.get("author") or "").strip()
    q = " ".join(x for x in (credit, t.strip()) if x)
    return re.sub(r"\s+", " ", q).strip()


def cache_key(entry):
    """(credit, title-without-edit-only-groups) — Extended/Radio variants of
    one song share a cache slot because one search returns all variants.
    Whitespace is collapsed: _drop_edit_only_groups leaves the group's
    surroundings double-spaced and _norm_title does not merge runs."""
    t = clean_entry_title(entry)
    credit = (entry.get("artist") or "").strip()
    if not credit:
        credit, t = split_credit(t)
        if not credit:
            # 2.2.58: the slot follows build_query — an author-fallback
            # query must not share a cache slot with the title-only one.
            credit = (entry.get("author") or "").strip()
    return (_norm_title(credit),
            " ".join(_norm_title(_drop_edit_only_groups(t)).split()))


# --------------------------------------------------------------------------
# row normalisation — both lanes -> canonical row
# --------------------------------------------------------------------------

def _dict_name(v, default=""):
    """v4 nested shape {"name": "..."} or a bare string, defensively."""
    if isinstance(v, dict):
        return str(v.get("name") or "")
    if v is None:
        return default
    return str(v)


def lane2_row(r):
    """v4 /catalog/search/ row -> canonical row. Shapes proven live by the
    2026-12-27 lane-2 bootstrap: name+mix_name, artists[{name}], genre{name},
    release{name, label{name}}, length "4:09" / length_ms 249000 (no
    "duration" key!), key as a camelot dict {camelot_number, camelot_letter},
    isrc, sample_url preview (the "url" key is the API endpoint, not a
    preview), image{uri} artwork, publish_date."""
    r = r if isinstance(r, dict) else {}
    rel_raw = r.get("release")
    rel = rel_raw if isinstance(rel_raw, dict) else {}
    album = str(rel.get("name") or "")
    if not album and isinstance(rel_raw, str):
        album = rel_raw
    artists = r.get("artists")
    if isinstance(artists, list):
        names = []
        for a in artists:
            if isinstance(a, dict):
                if a.get("name"):
                    names.append(str(a["name"]))
            elif a:
                names.append(str(a))
    elif isinstance(artists, str):
        names = [artists]
    else:
        names = []
    artist = str(r.get("artist") or "").strip() or ", ".join(names)
    date = (rel.get("date") or r.get("publish_date")
            or r.get("release_date") or "")
    # duration: "length" string first, then a "duration" key (legacy shape),
    # then length_ms (milliseconds) as a last resort
    dur_raw = r.get("length") or r.get("duration")
    dur = parse_duration(dur_raw)
    if dur is None and r.get("length_ms"):
        try:
            dur = round(int(r["length_ms"]) / 1000.0, 1)
        except (TypeError, ValueError):
            dur = None
    if dur_raw is None:
        dur_raw = r.get("length_ms")
    # key: camelot dict {"camelot_number": 11, "camelot_letter": "A"} -> "11A"
    key_raw = r.get("key")
    if isinstance(key_raw, dict):
        num, let = key_raw.get("camelot_number"), key_raw.get("camelot_letter")
        key = "%s%s" % (num, let) if (num is not None and let) \
            else _dict_name(key_raw)
    else:
        key = _dict_name(key_raw)
    art = r.get("image") or r.get("artwork")
    art_url = ""
    if isinstance(art, dict):
        art_url = str(art.get("uri") or art.get("dynamic_uri")
                      or art.get("480x480") or art.get("url") or "")
    elif isinstance(art, str):
        art_url = art
    return {
        "id": str(r.get("id") or r.get("track_id") or ""),
        "title": str(r.get("name") or r.get("title") or ""),
        "mix_name": str(r.get("mix_name") or ""),
        "artist": artist,
        "label": _dict_name(rel.get("label")),
        "album": album,
        "genre": _dict_name(r.get("genre")),
        "bpm": r.get("bpm"),
        "key": key,
        "isrc": r.get("isrc"),
        "year": str(date)[:4],
        "duration": dur,
        "duration_raw": dur_raw,
        "preview_url": (r.get("sample_url") or r.get("preview_url")
                        or (str(r.get("url") or "") or None)),
        "stream_url": r.get("stream_url"),
        "artwork_url": art_url or None,
        "source": r.get("source") or "beatport",
        "lane": "stream",
        "channel": artist,     # yt_match_candidate reads channel/uploader
    }


def pro_row(r):
    """Lane-1 /api/search row -> canonical row via the engine's own
    normaliser, then duration parsed and lane/channel stamped."""
    row = pe.track_from_result(r)
    row["duration_raw"] = row.get("duration")
    row["duration"] = parse_duration(row.get("duration"))
    row["lane"] = "pro"
    row["channel"] = row.get("artist") or ""
    if not row.get("source"):
        row["source"] = "beatport"
    return row


def _dedupe(rows):
    """First-wins by id; id-less rows survive (they still gate)."""
    out, seen = [], set()
    for row in rows:
        rid = row.get("id")
        if rid and rid in seen:
            continue
        if rid:
            seen.add(rid)
        out.append(row)
    return out


# --------------------------------------------------------------------------
# lanes
# --------------------------------------------------------------------------

def resolve_lanes(lane_pref="auto", log=None, token_path=None,
                  session_path=None):
    """{"stream": client|None, "pro": client|None} + availability notes.

    Lane 1 always resolves (unauthenticated search is public; a session
    file only adds quota metering). Lane 2 resolves when the token cache
    exists — beatport_engine.py --login USER PASS creates it; without the
    cache (or with a dead refresh) the stream lane is None and auto falls
    back to lane 1, per §5.1."""
    lanes = {"stream": None, "pro": None}
    notes = {}
    sp = session_path or pe.PRO_TOKEN_FILE
    try:
        sess = pe._load_session(sp) if os.path.exists(sp) else {}
        lanes["pro"] = pe.ProClient(token=(sess or {}).get("token"),
                                    cookie=(sess or {}).get("cookie"),
                                    log=log, session_path=sp)
    except Exception as e:                                        # noqa: BLE001
        notes["pro"] = "lane 1 client: %s" % e
    tp = token_path or bpe.TOKEN_FILE
    if os.path.exists(tp):
        try:
            lanes["stream"] = bpe.BeatportClient(log=log, token_path=tp)
        except bpe.BPError as e:
            notes["stream"] = "lane 2 token: %s" % e
    else:
        notes["stream"] = ("no token cache at %s — run beatport_engine.py "
                           "--login USER PASS to enable lane 2" % tp)
    return lanes


# 2026-12-27 — window-drift fix. The account lane's /catalog/search/ caps
# its relevance window at per_page; 16 generic-title tracks of a live
# 144-track plan ("Glow", "SCANDAL", "RFBS") had the right variant past
# position 25 and fell through to the pro lane (demo quota) even though
# the account can download them. The endpoint accepts 100 (live-probed
# same day), so the stream window widens; the gate filters the extra rows
# offline. Pro keeps the caller's width — its ranking already caught them.
_STREAM_PER_PAGE = 100


def _lane_rows(name, client, q, per_page):
    if name == "stream":
        obj = client.search(q, per_page=_STREAM_PER_PAGE)
        # live-proven 2026-12-27: /catalog/search/ nests rows under "tracks"
        # (type=tracks) or per-type keys; "results" kept as a shape fallback.
        raw = ((obj.get("tracks") or obj.get("results") or [])
               if isinstance(obj, dict) else [])
        return [lane2_row(r) for r in raw if isinstance(r, dict)]
    obj = client.search(q, type_="tracks", per_page=per_page)
    return [pro_row(r) for r in pe._search_results(obj)]


def _title_recall(entry, rows):
    """True when at least one row's title shares a token with the entry's
    title core. Zero recall = the backend answered on artist/other tokens
    only - the degraded-index case seen live 2026-12-27 (chart entry
    "Flexion (Original Mix)" by Rampa, AN21, Samm (BE): six Samm (BE) rows,
    none titled Flexion, while the title itself returns the right track)."""
    _cr, title = split_credit(clean_entry_title(entry))
    want = set(sm._norm_title(title).split())
    if not want:
        return True
    for r in rows:
        hay = set(sm._norm_title("%s %s" % (r.get("title") or "",
                                            r.get("mix_name") or "")).split())
        if want & hay:
            return True
    return False


def _title_only_query(entry):
    """The entry's title core without the credit AND without edit-only
    groups ("Flexion (Original Mix)" -> "Flexion") - the retry query when
    the full "credit + title" query misses on title recall. Edit groups are
    precision noise here: bare-title queries recall best on the flapping
    lane-1 backend (probed live 2026-12-27)."""
    _cr, title = split_credit(clean_entry_title(entry))
    return " ".join(_drop_edit_only_groups(title).split())


def _needs_retry(entry, rows, sc_dur):
    """Title-recall miss, or (when the entry carries a duration) no answer
    within DUR_OK of it. The second half catches the degraded response that
    DOES contain a same-titled wrong variant (chart Peach: a 212 s Peach by
    Vintage Culture while the charted one is 360 s) - a bare-title query
    recalls the right recording better."""
    if not _title_recall(entry, rows):
        return True
    if sc_dur is not None and rows:
        return not any(r["duration"] is not None
                       and abs(r["duration"] - sc_dur) <= DUR_OK
                       for r in rows)
    return False


def search_candidates(entry, lane="auto", clients=None, cache=None,
                      log=None, per_page=25, bucket=None):
    """(lane_used|None, rows) for one entry.

    Lane 2 preferred, lane 1 fallback (§5.1); a lane that raises (dead
    token, 429, CF) is logged and the next lane tried. `cache` (a dict the
    caller owns — F3 passes a session-lifetime one) is keyed on
    (credit, title-without-edit-groups) so re-plans and variant rows cost
    zero API calls. stream window 100 / pro per_page (25 default); the
    engines throttle ~0.4-0.5 s
    between requests internally. A lane whose answers share no title token
    with the entry - or none within DUR_OK of its duration - gets one
    bare-title retry; the retry's rows merge behind the first answers,
    deduped by id. A lane that STILL misses after its retry no longer wins
    on a non-empty answer alone (the degraded chart-Peach case: a 212 s
    wrong variant would otherwise starve the 360 s row the other lane
    holds): its rows are kept as a fallback pool and the next lane gets
    its chance; the pool is returned only if every lane misses or empties.
    `bucket` (2.2.8 fan-out) is an optional rate-bucket object with a
    `wait()` method: every request start — main query or bare-title retry —
    waits on it, so a parallel pre-fill spaces ALL requests globally instead
    of per entry. Absent (the serial path), nothing changes."""
    q = build_query(entry)
    if not q:
        return (None, [])
    key = cache_key(entry)
    if cache is not None and key in cache:
        return cache[key]
    lanes = clients if clients is not None else resolve_lanes(lane, log=log)
    sc_dur = parse_duration(entry.get("duration"))
    used, rows = None, []
    pool, pool_rows = None, []
    for name in _LANE_ORDER.get(lane, _LANE_ORDER["auto"]):
        client = lanes.get(name)
        if client is None:
            continue
        try:
            if bucket is not None:
                bucket.wait()
            rows = _dedupe(_lane_rows(name, client, q, per_page))
            q2 = _title_only_query(entry)
            if q2 and q2 != q and _needs_retry(entry, rows, sc_dur):
                if log:
                    log("bp_match: lane %s recall miss on %r - retrying %r"
                        % (name, q, q2))
                if bucket is not None:
                    bucket.wait()
                rows2 = _dedupe(_lane_rows(name, client, q2, per_page))
                ids = {r["id"] for r in rows}
                rows += [r for r in rows2 if r["id"] not in ids]
        except (bpe.BPError, OSError, ValueError) as e:
            if log:
                log("bp_match: lane %s search failed (%s)" % (name, e))
            rows = []
        if not rows:
            continue
        if not _needs_retry(entry, rows, sc_dur):
            used = name
            break
        # degraded but non-empty: remember the first such lane's rows and
        # let the next lane try to answer properly
        if not pool_rows:
            pool, pool_rows = name, rows
    if used is None and pool_rows:
        if log:
            log("bp_match: no search recalled the title — keeping %d "
                "best-effort results (%s) for the gate to judge"
                % (len(pool_rows), _LANE_PLAIN.get(pool, pool)))
        used, rows = pool, pool_rows
    if cache is not None:
        cache[key] = (used, rows)
    return (used, rows)


# --------------------------------------------------------------------------
# the gate
# --------------------------------------------------------------------------

def _credit_state(atoks, aliases, row):
    """full / partial / token / title / title_partial / unknown / "".

    Artist field first (the release credit is authoritative); the title+mix
    hay second — an act named only inside "(X Remix)" proves less, hence the
    "title" states. "token": some single act token sits in the artist field
    (credit "HYPNØTIK X GO$PEL" vs artist "Hypnotik")."""
    if not atoks:
        return "unknown"
    artist_hay = set(_norm_title(row.get("artist") or "").split())
    state = _credit_in(atoks, aliases, artist_hay)
    if state:
        return state
    present = sum(1 for a in aliases for t in a if _tokens_in({t}, artist_hay))
    if present:
        return "token"
    # An "Artist - Title" credit embedded in the row's title field IS the
    # primary artist when an act alias matches it — the title states below
    # are for acts named only inside remix/edit groups ("(X Remix)").
    c2, _t2 = split_credit(str(row.get("title") or ""))
    if c2:
        state = _credit_in(atoks, aliases, set(_norm_title(c2).split()))
        if state:
            return state
    full_hay = set(_norm_title("%s %s" % (row.get("title") or "",
                                          row.get("mix_name") or "")).split())
    state = _credit_in(atoks, aliases, full_hay)
    if state == "full":
        return "title"
    if state == "partial":
        return "title_partial"
    return ""


def _tokens_in(tokens, where):
    """Re-exported from scyt_match's private surface (run-together
    tolerance: "juju" credits "jujuvierundvierzig")."""
    return sm._tokens_in(tokens, where)


def _row_years(row):
    """Year tokens from the release field and the RAW title/mix. Raw on
    purpose: _norm_title folds digits into lookalike letters (0→o, 1→i,
    4→a …) for act-name identity, which would eat "2006" whole."""
    years = set()
    y = str(row.get("year") or "")
    m = _YEAR_RE.search(y)
    if m:
        years.add(m.group(0))
    years |= set(_YEAR_RE.findall("%s %s" % (row.get("title") or "",
                                             row.get("mix_name") or "")))
    return years


def _mix_groups(mix):
    """Groups from an UNBRACKETED mix_name ("LAZARUS Remix", "Continuous
    Mix"): a FAMILY word plus a distinguishing name -> one pseudo-group,
    mirroring _named_remix_groups for the bracketless BP field. Edit-only
    mixes ("Original Mix", "Radio Edit") contribute nothing."""
    toks = set(_norm_title(mix or "").split())
    if not toks or not (toks & FAMILY):
        return []
    dist = toks - EDIT_WORDS - (toks & FAMILY)
    return [dist] if dist else []


def _edit_names(groups):
    """Readable names for remix/edit groups: token sets → display strings
    ("Jathew", "Alex Clean Dreamz"), several groups joined " + ",
    de-duplicated. "" when nothing is named."""
    out = []
    for g in groups or []:
        name = " ".join(sorted(g)).title()
        if name and name not in out:
            out.append(name)
    return " + ".join(out)


# --- 2.2.42: WEAK evidence gates + Extended-sibling preference ------------

_STRIP_VOCAB = (frozenset(EDIT_WORDS) | frozenset(FAMILY)
                | frozenset(VERSION_QUALIFIERS))
_MIX_GROUP_RE = re.compile(r"[\[(]([^\])]*)[\])]")


def _mix_kind(mix):
    """Variant class of a BP mix_name: ext / orig / radio (club, vocal,
    instrumental fold in) / plain ("" , "Continuous Mix", names...)."""
    toks = set(_norm_title(mix or "").split())
    if "extended" in toks:
        return "ext"
    if "original" in toks:
        return "orig"
    if toks & {"radio", "club", "vocal", "instrumental"}:
        return "radio"
    return "plain"


def _sc_asks_edit(sc_title):
    """True when the SC title itself names a version qualifier other than
    extended — then an Extended sibling must NOT displace the chosen mix
    (the SC rip is that named version: "Anthem (Radio Edit)" keeps its
    Radio Edit even when an Extended sibling sits beside it)."""
    toks = set(_norm_title(sc_title or "").split())
    return bool(toks & (VERSION_QUALIFIERS - {"extended"}))


def _title_exact(sc_core, cand_full):
    """Title-exactness for the WEAK gate (§3.4): the SC title core and the
    BP title+mix must name the same song. Identity-token sets equal after
    stripping edit/family/version vocabulary, or the BP side is the SC side
    plus bracketed-group tokens only ("Prophecies" vs "Prophecies (Anderex
    Remix)"). Bare containment ("WANT ME" inside "Don't Tell Me You Want
    Me") is NOT exact — the group requirement is what separates the T12-w2
    shape from the 2026-12-28 audit's idx 56.

    2.2.73: 4-digit year tokens are stripped from both raw strings BEFORE
    tokenizing — years are the year gate's jurisdiction (§3.6.1 keeps them
    in the query and the gate demotes EXACT->WEAK on a mismatch), not
    exactness's. _identity_tokens folds digits ("1998"->"i99b"), so an
    entry titled "Song (1998)" made sc_core a strict superset of the
    candidate and title_exact False then blocked WEAK rule A' — the router
    T3 shape tiered NONE with identity/credit/duration all green and only
    the year labelled (the demotion path was self-defeating). Stripping
    must happen pre-fold: the folded form no longer matches _YEAR_RE.
    """
    def _idt(t):
        t = _YEAR_RE.sub(" ", t or "")
        return {w for w in sm._identity_tokens(t)
                if w not in _STRIP_VOCAB}
    a, b = _idt(sc_core), _idt(cand_full)
    if not a or not b:
        return False
    if a == b:
        return True
    if a < b:
        grp = set()
        for m in _MIX_GROUP_RE.finditer(cand_full):
            grp |= {w for w in _norm_title(m.group(1)).split()
                    if w not in _STRIP_VOCAB}
        return (b - a) <= grp
    return False


def _eval_candidate(sc_core, credit, atoks, aliases, sc_groups, want_years,
                    entry_isrc, entry_bpm, sc_dur, row, score):
    """Per-candidate gate booleans (§3.3 order). `sc_core` is the SC title
    WITHOUT the embedded credit — the credit gate covers the artist
    dimension, so identity compares title cores on both sides."""
    cand_title = str(row.get("title") or "")
    mix = str(row.get("mix_name") or "").strip()
    cand_full = ("%s (%s)" % (cand_title, mix)
                 if mix and mix.lower() not in cand_title.lower()
                 else cand_title)
    credit_state = _credit_state(atoks, aliases, row)
    # BP rows often carry "Artist - Title" in the title field. The credit
    # gate already accounts for the embedded credit (see _credit_state's
    # split-credit path), so identity compares TITLE CORES on both sides:
    # the stripped form when there is one, else the full title. Comparing
    # the full form would let an artist token masquerade as remix-group
    # representation ("LAZARUS - Defqon.1 Anthem 2006" would satisfy the
    # "(LAZARUS Remix)" guard while being the bare original).
    _c2, t2 = split_credit(cand_full)
    stripped = t2.strip() if (_c2 and t2.strip()) else ""
    identity = bool(_same_song(sc_core, stripped or cand_full,
                               artist_context=credit))

    sc_edit = cand_edit = ""
    if sc_groups:
        cand_groups = (_named_remix_groups(mix)
                       + _named_remix_groups(cand_title)
                       + _mix_groups(mix))
        if any(g & cg for g in sc_groups for cg in cand_groups):
            remix = "aligned"
        elif cand_groups:
            remix = "conflict"
        else:
            remix = "bare"
        if remix == "conflict":
            # Edit mismatch: the SC title names an edit and the BP row names
            # a DIFFERENT one — a different recording, not a close variant
            # ("4 Raws [Jathew Edit]" vs "Alex Dreamz Remix"). The names
            # ride along so the router can label the fallback.
            sc_edit = _edit_names(sc_groups)
            cand_edit = _edit_names(cand_groups)
    else:
        remix = "not_asked"

    cd = row.get("duration")
    if sc_dur is None or cd is None:
        dur, dur_diff = "unknown", None
    else:
        dur_diff = abs(cd - sc_dur)
        dur = ("ok" if dur_diff <= DUR_OK
               else "near" if dur_diff <= DUR_NEAR else "off")

    if not want_years:
        year = "unknown"
    else:
        cand_years = _row_years(row)
        if cand_years & want_years:
            year = "ok"
        elif cand_years:
            year = "mismatch"
        else:
            year = "unknown"

    isrc = "unknown"
    e_isrc = (entry_isrc or "").strip().upper()
    c_isrc = (row.get("isrc") or "").strip().upper()
    if e_isrc and c_isrc:
        isrc = "match" if e_isrc == c_isrc else "diff"

    bpm_diff = None
    try:
        if entry_bpm is not None and row.get("bpm") is not None:
            bpm_diff = abs(float(entry_bpm) - float(row["bpm"]))
    except (TypeError, ValueError):
        pass

    return {"row": row, "credit": credit_state, "identity": identity,
            "remix": remix, "duration": dur, "dur_diff": dur_diff,
            "year": year, "isrc": isrc, "bpm_diff": bpm_diff,
            "score": score, "cand_full": cand_full,
            "sc_edit": sc_edit, "cand_edit": cand_edit}


def _tier_of(e):
    """Tier table (§3.4) from the gate booleans — never from the raw score.

    Caps: an unknown credit (no artist field, no splittable title) caps at
    WEAK — title + duration alone do NOT prove the act. They used to ride at
    STRONG ("the title and duration prove the recording"), and a 2026-12-27
    plan run broke that theory: "Glow" (SC entry without artist, 100 BP
    candidates, a random Δ10 s) and "SUPERSONIC" (Ush, no artist field; BP
    answered Netrek/Lixed) both tiered STRONG on title-only evidence and
    would have downloaded the wrong song. 74/144 entries of that run had no
    credit at all — on generic one-word titles the identity gate is trivially
    true for every row. Nobody vouches for the act → a human preview-confirms
    (same rationale as the "title" credit cap below). A "title" credit (act
    named only inside the title, e.g. "(Anderex Remix)" on somebody else's
    release) caps at WEAK too: the artist field is counter-evidence — the act
    is not the releasing artist. A "title" credit ALSO needs the identity
    itself to tier WEAK: a row that merely mentions the act inside its
    title while the titles do not match at all is context, not evidence —
    the 2026-12-27 e2e probe: entry "SUPERSONIC"/USH (artist filled from
    SC's publisher_metadata) answered the stream row "Ush $tack$"
    (Δ23 s, titles unrelated) and tiered WEAK on duration-near alone.

    2.2.42 (144-row audit: 11 of 20 WEAK rows were wrong songs): the WEAK
    rules now demand evidence. Rule A' (identity + credit) additionally
    requires title-exactness (see _title_exact), and the duration-near
    bucket also requires the SC author to appear on the row side. Rule B
    (no identity + credit + near/mismatch) narrows to LABELLED mismatches:
    year mismatch, or a both-named edit conflict (T16's shape). The six
    unlabelled rule-B coincidences of the audit (Cool For The Summer,
    Lady Haaradak, BASS AND SOUND, Sweater Weather, JIIHAAAAA, POISON IN
    MY BODY) plus the five exact-title-but-wrong-act rows fall to NONE;
    the nine correct WEAK rows (Get High, Hands Up, HMF, Oceans, SCANDAL,
    LOCO LOCO, THIS IS NOT HOUSE, BUBBLE GUM BITCH, TAKING OVER) all keep
    their tier."""
    cr, idn = e["credit"], e["identity"]
    rm, du, yr = e["remix"], e["duration"], e["year"]
    strong_cr = cr in ("full", "token")
    if idn and cr in ("full", "token") and rm != "conflict" \
            and du == "ok" and yr in ("ok", "unknown"):
        return "EXACT"
    if strong_cr and idn and rm != "conflict" \
            and du in ("ok", "near", "unknown") and yr in ("ok", "unknown"):
        return "STRONG"
    # WEAK rule A': identity + credit present, gated by title-exactness;
    # the near bucket additionally needs the author vouching for the row.
    if idn and cr in ("full", "token", "title", "title_partial", "partial",
                      "unknown"):
        if e.get("title_exact") and (du != "near" or e.get("author_ok")):
            # 2.2.58: one-word title + unknown credit + a known SC author
            # the row side never mentions = the trivial-identity
            # coincidence stack (2.2.42's own words: on generic one-word
            # titles the identity gate is true for every row). "Moment"/
            # Oblivios (Δ1.8 s, rank 0.85) took WEAK against Vierre
            # Cloud's unrelated one-word-title track; author_ok was False
            # there and only the near bucket consulted it. Two-word+
            # titles keep the 2.2.42 contract (Hands Up idx 44: off
            # bucket, author absent, WEAK correct — the author field is
            # often the uploader, not the act).
            if cr != "unknown" or e.get("author_ok") \
                    or not e.get("author_known") \
                    or e.get("sc_words", 99) > 1:
                return "WEAK"
    # WEAK rule B': no identity + credit, but a LABELLED mismatch — a year
    # that disagrees, or two sides naming different edits of one song.
    if not idn and cr in ("full", "token", "partial", "unknown") \
            and (yr == "mismatch"
                 or (rm == "conflict" and e.get("sc_edit")
                     and e.get("cand_edit"))):
        return "WEAK"
    return "NONE"


def gate(entry, candidates, sc_dur=None):
    """{tier, reason, chosen_variant, gates} — §5.1's gate surface.

    `candidates` are canonical rows (search_candidates output or synthetic
    dicts with title/artist/duration/mix_name/isrc/year/bpm). `sc_dur`
    overrides the entry's duration (seconds). Selection order: identity >
    remix aligned > duration ok > year ok > isrc match > full credit >
    ranker score > closest duration. The chosen variant is the row dict
    itself (F3 downloads chosen_variant["id"])."""
    sc_title = clean_entry_title(entry)
    credit = resolve_credit(entry)
    if sc_dur is None:
        sc_dur = parse_duration(entry.get("duration"))
    entry_isrc = entry.get("isrc")
    entry_bpm = entry.get("bpm")
    rows = [c for c in (candidates or []) if isinstance(c, dict)]

    base_gates = {"n_candidates": len(rows), "credit": "", "identity": False,
                  "remix": "not_asked", "duration": "unknown", "year": "unknown",
                  "isrc": "unknown", "bpm_diff": None, "score": 0.0,
                  "edit_mismatch": False, "edit_sc": "", "edit_bp": "",
                  "title_exact": False, "author_ok": False, "swap": None,
                  "lane": None, "rows": []}
    if not rows:
        base_gates["reason_note"] = "no candidates"
        return {"tier": "NONE", "reason": "no candidates",
                "chosen_variant": None, "gates": base_gates}

    atoks = [t for t in _norm_title(credit).split()
             if t not in AUTHOR_STOPWORDS]
    aliases = _artist_aliases(credit)
    sc_groups = _named_remix_groups(sc_title)
    # RAW title for years (§3.6.1): _norm_title's digit→letter fold would
    # turn "2006" into "2oo6" and the year gate would see nothing.
    want_years = set(_YEAR_RE.findall(sc_title))
    # Title CORE for the identity gate: the SC credit is already covered by
    # the credit gate, so identity compares title cores on both sides
    # ("HYPNØTIK X GO$PEL - HATRED" -> "HATRED" against BP's "HATRED").
    sc_core = split_credit(sc_title)[1].strip() or sc_title

    # Rank with the app's own scorer for ORDERING only. Rows get a
    # duration-normalised copy + channel=artist so the credit signals fire.
    order_rows = []
    for row in rows:
        r = dict(row)
        r["duration"] = parse_duration(r.get("duration"))
        r.setdefault("channel", r.get("artist") or "")
        order_rows.append(r)
    score_by_id = {}
    try:
        _best, _bs, ranked = yt_match_candidate(
            sc_title, (entry.get("author") or "").strip(), credit,
            order_rows, sc_dur=sc_dur)
        for s, c, _t, _ch in ranked:
            score_by_id[id(c)] = s
    except Exception:                                             # noqa: BLE001
        pass   # ranking is an ordering nicety; the gate stands without it

    evaluated = []
    for row in order_rows:
        evaluated.append(_eval_candidate(
            sc_core, credit, atoks, aliases, sc_groups, want_years,
            entry_isrc, entry_bpm, sc_dur, row,
            score_by_id.get(id(row), 0.0)))

    # 2.2.42 WEAK evidence, per row: title-exactness (§3.4) and the author
    # vouch (SC author tokens must appear on the row side — artist, title
    # or mix; no author field means no counter-evidence).
    author_toks = [t for t in _norm_title(
        (entry.get("author") or "").strip()).split()
        if t not in AUTHOR_STOPWORDS]
    for e in evaluated:
        e["title_exact"] = _title_exact(sc_core, e["cand_full"])
        e["author_known"] = bool(author_toks)
        e["sc_words"] = len(sc_core.split())
        r = e["row"]
        hay = _norm_title(" ".join(str(r.get(k) or "") for k in
                                   ("artist", "title", "mix_name")))
        e["author_ok"] = (not author_toks) or _tokens_in(
            set(author_toks), set(hay.split()))

    # Artist gate: with a known credit, rows carrying none of it are out.
    if atoks:
        pool = [e for e in evaluated if e["credit"]]
    else:
        pool = list(evaluated)

    def sel_key(e):
        return (
            1 if e["identity"] else 0,
            1 if e["remix"] == "aligned" else 0,
            1 if e["duration"] == "ok" else 0,
            1 if e["year"] == "ok" else 0,
            1 if e["isrc"] == "match" else 0,
            1 if e["credit"] == "full" else 0,
            e["score"],
            -(e["dur_diff"] if e["dur_diff"] is not None else 1e9),
        )

    pool.sort(key=sel_key, reverse=True)
    best = pool[0] if pool else None

    # Extended-sibling preference (§3.4.1): SC rips of hard-techno tracks
    # are the Extended version even when the SC duration sits on the
    # Original (2026-12-28 user report: Jurassic, Don't Rip My Kick B*tch,
    # Funky Fat Beat all shipped the Original). The swap fires only when
    # the chosen row is orig/radio-type, the SC title does not itself ask
    # for a named version, and the sibling is same-title, same-artist,
    # credited (full/token), remix-conflict-free, year-clean and
    # duration-known; closest duration wins when several exist.
    swap_note = None
    if best is not None and sc_dur is not None \
            and not _sc_asks_edit(sc_title) \
            and _mix_kind(best["row"].get("mix_name")) in ("orig", "radio"):
        br = best["row"]
        bt = _norm_title(str(br.get("title") or "")).strip()
        ba = _norm_title(str(br.get("artist") or "")).strip()
        try:
            br_dur = float(br.get("duration"))
        except (TypeError, ValueError):
            br_dur = None
        sibs = [e for e in evaluated
                if e is not best
                and _mix_kind(e["row"].get("mix_name")) == "ext"
                and e["credit"] in ("full", "token")
                and e["remix"] != "conflict" and e["year"] != "mismatch"
                and e["row"].get("duration") is not None
                # 2.2.58: an Extended sibling EXTENDS the chosen mix (the
                # +20-30 s tail of the 2026-12-28 report); one much
                # shorter is a different edit wearing the same title —
                # row 41 of the 2026-12-29 plan swapped the Original Mix
                # (8:25, dur near the 8:37 SC rip, rank 0.86) for a 5:50
                # branded "Extended Mix" 155 s shorter.
                and (br_dur is None
                     or e["row"]["duration"] >= br_dur - 15.0)
                and _norm_title(str(e["row"].get("title") or "")).strip() == bt
                and _norm_title(str(e["row"].get("artist") or "")).strip() == ba]
        if sibs:
            pick = min(sibs, key=lambda e: abs(e["row"]["duration"] - sc_dur))
            if str(pick["row"].get("id")) != str(br.get("id")):
                swap_note = "Extended sibling '%s' preferred over '%s'" % (
                    pick["row"].get("mix_name") or "Extended Mix",
                    br.get("mix_name") or "chosen mix")
                best = pick

    # Edit mismatch: the SC title names an edit, the best BP row names a
    # different one, and nothing overlaps — a different recording wearing
    # the same song. The tier stays WEAK (the label carries it); the
    # router's weak_edit_sc policy turns it into the SC path.
    edit_mm = bool(best is not None and best["remix"] == "conflict"
                   and best.get("sc_edit") and best.get("cand_edit"))

    if best is None:
        reason = "artist credit absent from every candidate (%d rows)" % len(rows)
        tier = "NONE"
    else:
        tier = _tier_of(best)
        rm_txt = best["remix"]
        if edit_mm:
            rm_txt = "edit mismatch (SC '%s' vs BP '%s')" % (
                best["sc_edit"], best["cand_edit"])
        reason = ("credit %s; %s; remix %s; duration %s; year %s; isrc %s; "
                  "rank %.2f" % (
                      best["credit"],
                      "same recording" if best["identity"]
                      else "title not identical",
                      rm_txt, best["duration"], best["year"],
                      best["isrc"], best["score"]))
        if best["dur_diff"] is not None:
            reason += "; |Δdur| %.1fs" % best["dur_diff"]
        if swap_note:
            reason += "; " + swap_note

    chosen = None
    if best is not None:
        r = best["row"]
        chosen = {"id": r.get("id"), "title": r.get("title"),
                  "mix_name": r.get("mix_name"), "artist": r.get("artist"),
                  "label": r.get("label"), "album": r.get("album"),
                  "isrc": r.get("isrc"), "year": r.get("year"),
                  "bpm": r.get("bpm"), "duration": r.get("duration"),
                  "lane": r.get("lane"), "source": r.get("source"),
                  # 2.2.83: the cover URL + genre/key ride through to the
                  # plan row - the stream lane's download tags and art
                  # read them off the chosen variant
                  "genre": r.get("genre"), "key": r.get("key"),
                  "artwork_url": r.get("artwork_url")}

    gates = dict(base_gates)
    gates.update({
        "pool": len(pool),
        "credit": best["credit"] if best else "",
        "identity": best["identity"] if best else False,
        "remix": best["remix"] if best else "not_asked",
        "duration": best["duration"] if best else "unknown",
        "dur_diff": best["dur_diff"] if best else None,
        "year": best["year"] if best else "unknown",
        "isrc": best["isrc"] if best else "unknown",
        "bpm_diff": best["bpm_diff"] if best else None,
        "score": best["score"] if best else 0.0,
        "edit_mismatch": edit_mm,
        "edit_sc": best["sc_edit"] if best else "",
        "edit_bp": best["cand_edit"] if best else "",
        "title_exact": best["title_exact"] if best else False,
        "author_ok": best["author_ok"] if best else False,
        "author_known": bool(author_toks),
        "swap": swap_note,
        "rows": [{"id": e["row"].get("id"),
                  "title": e["row"].get("title"),
                  "mix_name": e["row"].get("mix_name"),
                  "artist": e["row"].get("artist"),
                  "duration": e["row"].get("duration"),
                  "year": e["row"].get("year"),
                  "credit": e["credit"], "identity": e["identity"],
                  "remix": e["remix"], "duration_state": e["duration"],
                  "year_state": e["year"], "isrc": e["isrc"],
                  "title_exact": e["title_exact"],
                  "author_ok": e["author_ok"],
                  "score": round(e["score"], 3)} for e in evaluated],
    })
    return {"tier": tier, "reason": reason, "chosen_variant": chosen,
            "edit_mismatch": edit_mm, "gates": gates}


def match_bp(entry, lane="auto", clients=None, cache=None, log=None,
             sc_dur=None, per_page=25):
    """Convenience: search + gate in one call. Adds lane/query/candidate
    count to the gate result."""
    q = build_query(entry)
    used, rows = search_candidates(entry, lane=lane, clients=clients,
                                   cache=cache, log=log, per_page=per_page)
    res = gate(entry, rows, sc_dur=sc_dur)
    res["lane"] = used
    res["query"] = q
    res["n_candidates"] = len(rows)
    return res


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------

def _print_row(i, r):
    print("  %2d. %-10s %-42s %-24s %-22s %6s  %s  %s" % (
        i, r.get("lane") or "?", (r.get("title") or "?")[:42],
        (r.get("mix_name") or "")[:24], (r.get("artist") or "?")[:22],
        r.get("duration") if r.get("duration") is not None else "?",
        r.get("year") or "----", (r.get("id") or "?")))


def main(argv=None):
    ap = argparse.ArgumentParser(
        description="Beatport candidate search + match gate (F2)")
    ap.add_argument("--entry", help='SC entry title, e.g. "A - B (C Remix)"')
    ap.add_argument("--search", help="raw query override")
    ap.add_argument("--credit", help="artist credit override")
    ap.add_argument("--dur", help="SC duration (seconds or M:SS)")
    ap.add_argument("--lane", default="auto", choices=LANE_PREFS)
    ap.add_argument("--limit", type=int, default=10)
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args(argv)

    title = args.search or args.entry
    if not title:
        ap.error("need --entry or --search")
    entry = {"title": title}
    if args.credit:
        entry["artist"] = args.credit
    if args.dur:
        entry["duration"] = args.dur

    log = None if args.json else print
    used, rows = search_candidates(entry, lane=args.lane, log=log)
    if args.json:
        print(json.dumps({"lane": used, "query": build_query(entry),
                          "rows": rows}, indent=2, ensure_ascii=False))
        return 0
    print("query: %r   lane: %s   rows: %d" % (build_query(entry), used,
                                               len(rows)))
    for i, r in enumerate(rows[:args.limit], 1):
        _print_row(i, r)
    res = gate(entry, rows)
    res["lane"] = used
    print("\ntier: %s\nreason: %s" % (res["tier"], res["reason"]))
    cv = res["chosen_variant"]
    if cv:
        print("chosen: %s - %s%s  [%s lane, id %s]" % (
            cv["artist"], cv["title"],
            " (%s)" % cv["mix_name"] if cv["mix_name"] else "",
            cv["lane"], cv["id"]))
    g = res["gates"]
    print("gates: credit=%s identity=%s remix=%s dur=%s year=%s isrc=%s "
          "score=%.2f pool=%d/%d" % (
              g["credit"], g["identity"], g["remix"], g["duration"],
              g["year"], g["isrc"], g["score"], g["pool"],
              g["n_candidates"]))
    return 0


if __name__ == "__main__":
    sys.exit(main())