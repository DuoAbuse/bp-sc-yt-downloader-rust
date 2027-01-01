# -*- coding: utf-8 -*-
"""test_bp_match.py — F2 acceptance harness for bp_match.py.

Offline (no network):
  T1  parse_duration formats (lane-1 "5:34" strings, lane-2 int seconds)
  T2  lane2_row v4 normaliser (artists[{name}], genre/key{name}, release
      nesting, year from release date, duration seconds)
  T3  clean_entry_title / split_credit / build_query / cache_key
      (bold 𝐅𝐑𝐄𝐄 corpus row, D-Block no-split, bracket dash, variant cache)
  T4  resolve_lanes with absent token/session files (stream None + note)
  T5  search_candidates: stream rows, stream->pro fallback on BPError,
      per-(artist,title) cache (call counts), id dedupe, variant sharing
  T6  THE LAZARUS TRAP: bare Original does not stand in for the named
      remix (NONE/WEAK, never EXACT/STRONG); with both rows the remix row
      is chosen and tiers EXACT
  T7  L4ZARUS leet fold (EXACT through the fold; bare variant -> NONE)
  T8  duration arbitration between mix variants (Radio Edit wins)
  T9  DJ-mix / continuous-mix filter -> NONE
  T10 year gate: 2019 row vs 2006 entry -> WEAK, never EXACT
  T11 near-duplicates: duration first, ISRC tiebreak
  T12 tier matrix: EXACT / STRONG (near dur, partial credit, unknown
      credit, title-only credit) / WEAK / NONE all reachable
  T13 corpus offline: all 97 Hard Techno V2 rows build queries + credits
  T14 embedded-credit titles
  T15 title-recall retry
  T16 edit mismatch
  T17 weak-evidence gates (2.2.42: title-exactness + author vouch)
  T18 extended-sibling swap (2.2.42 §3.4.1)

Live (skip with --offline; NetSkip on network failure):
  L1  lane-1 Anderex search (unauthenticated PRO demo)
  L2  Top-100 chart pseudo-entries -> EXACT/STRONG
  L3  Defqon.1 Anthem 2006 (LAZARUS Remix) sanity vs live BP rows
  L4  corpus sample (--live-corpus N, default 8; --corpus-all = 97)

Usage:
  E:\\Strata\\control\\python\\python.exe test_bp_match.py [--offline]
      [--live-corpus N] [--corpus-all]
"""
import os
import sys
import traceback

_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8")

import beatport_engine as bpe
import bp_match as bm
import pro_engine as pe
from scyt_match import _norm_title

CORPUS = os.path.normpath(os.path.join(
    _HERE, "..", "_research", "lvga_hard_techno_v2.txt"))


class NetSkip(Exception):
    """Live check unavailable (network/CF/quota) — SKIP, not FAIL."""


# --------------------------------------------------------------------------
# helpers
# --------------------------------------------------------------------------

def row(rid, title, artist="Anderex", mix="", dur=334.0, year="",
        isrc=None, lane="stream", bpm=None):
    """Synthetic canonical row for gate tests."""
    return {"id": str(rid), "title": title, "mix_name": mix, "artist": artist,
            "label": "", "album": "", "genre": "", "bpm": bpm, "key": "",
            "isrc": isrc, "year": year, "duration": dur, "duration_raw": dur,
            "preview_url": None, "stream_url": None, "artwork_url": None,
            "source": "beatport", "lane": lane, "channel": artist}


def load_corpus():
    """Resolved rows of the Hard Techno V2 corpus: idx/title/dur/uploader."""
    out = []
    with open(CORPUS, encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\n")
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) < 5:
                continue
            idx, title, dur, uploader, url = parts[0], parts[1], parts[2], parts[3], parts[4]
            out.append({"idx": idx, "title": title, "duration": dur,
                        "uploader": uploader, "url": url})
    return out


class FakeStream:
    """Duck-typed BeatportClient: v4-shaped search results."""
    def __init__(self, results=None, error=None):
        self.results = results or []
        self.error = error
        self.calls = 0
        self.queries = []
        self.pages = []

    def search(self, q, type="tracks", page=1, per_page=25, **kw):
        self.calls += 1
        self.queries.append(q)
        self.pages.append(per_page)
        if self.error:
            raise self.error
        return {"results": self.results, "count": len(self.results)}


class FakePro:
    """Duck-typed ProClient: lane-1 /api/search shape."""
    def __init__(self, results=None):
        self.results = results or []
        self.calls = 0
        self.queries = []
        self.pages = []

    def search(self, q, type_="tracks", page=1, per_page=25):
        self.calls += 1
        self.queries.append(q)
        self.pages.append(per_page)
        return {"results": self.results}


def _chart_list(obj):
    if isinstance(obj, list):
        return obj
    if isinstance(obj, dict):
        for k in ("charts", "manifest", "items", "results", "charts_manifest"):
            v = obj.get(k)
            if isinstance(v, list):
                return v
        for v in obj.values():
            if isinstance(v, list):
                return v
    return []


def _net(fn, *a, **kw):
    """Run a live call; network/quota failures become NetSkip."""
    try:
        return fn(*a, **kw)
    except (bpe.BPError, OSError, ValueError) as e:
        raise NetSkip("%s: %s" % (type(e).__name__, str(e)[:90]))


# --------------------------------------------------------------------------
# harness
# --------------------------------------------------------------------------

passed = failed = skipped = 0


def run(label, fn):
    global passed, failed, skipped
    try:
        fn()
    except AssertionError as e:
        failed += 1
        print("FAIL  %s" % label)
        for ln in traceback.format_exc().splitlines()[-4:]:
            print("        %s" % ln)
        if str(e):
            print("        assert: %s" % str(e).splitlines()[0])
        return False
    except NetSkip as e:
        skipped += 1
        print("SKIP  %-46s (%s)" % (label, e))
        return True
    except Exception:
        failed += 1
        print("ERROR  %s" % label)
        for ln in traceback.format_exc().splitlines()[-6:]:
            print("        %s" % ln)
        return False
    passed += 1
    print("PASS  %s" % label)
    return True


def section(title):
    print("\n== %s ==" % title)


# --------------------------------------------------------------------------
# T1 parse_duration
# --------------------------------------------------------------------------

def t_parse_duration():
    d = bm.parse_duration
    assert d(213) == 213.0
    assert d(213.5) == 213.5
    assert d("5:34") == 334.0
    assert d("1:12:34") == 4354.0
    assert d("0:59") == 59.0
    assert d("334") == 334.0
    assert d(None) is None
    assert d("") is None
    assert d("abc") is None
    assert d("5:3x") is None
    assert d(":") is None


# --------------------------------------------------------------------------
# T2 lane2_row normaliser
# --------------------------------------------------------------------------

def t_lane2_row():
    v4 = {
        "id": 2247282,
        "name": "Prophecies",
        "mix_name": "Original Mix",
        "artists": [{"name": "Anderex"}, {"name": "Toxic Machinery"}],
        "duration": 213,
        "isrc": "NLRS12345678",
        "bpm": 160,
        "genre": {"name": "Hard Techno"},
        "key": {"name": "1#B"},
        "release": {"name": "Prophecies EP",
                    "label": {"name": "RENIQ"},
                    "date": "2026-05-01"},
        "artwork": {"url": "https://-images.beatport.com/x.jpg"},
        "url": "https://beatport.com/track/x/2247282",
    }
    r = bm.lane2_row(v4)
    assert r["id"] == "2247282", r["id"]
    assert r["title"] == "Prophecies"
    assert r["mix_name"] == "Original Mix"
    assert r["artist"] == "Anderex, Toxic Machinery", r["artist"]
    assert r["label"] == "RENIQ"
    assert r["album"] == "Prophecies EP"
    assert r["genre"] == "Hard Techno"
    assert r["key"] == "1#B"
    assert r["year"] == "2026", r["year"]
    assert r["duration"] == 213.0
    assert r["isrc"] == "NLRS12345678"
    assert r["lane"] == "stream"
    assert r["channel"] == "Anderex, Toxic Machinery"
    # degenerate shapes must not crash
    r2 = bm.lane2_row({})
    assert r2["id"] == "" and r2["title"] == "" and r2["duration"] is None
    r3 = bm.lane2_row({"id": 5, "name": "X", "artists": "Solo",
                       "duration": "4:04", "genre": "Hard Techno",
                       "release": "Rel"})
    assert r3["artist"] == "Solo" and r3["duration"] == 244.0
    assert r3["genre"] == "Hard Techno" and r3["album"] == "Rel"
    # live-proven v4 shape (2026-12-27 lane-2 bootstrap): length string +
    # length_ms fallback, camelot key dict, sample_url preview, image.uri
    # artwork, release.label dict, publish_date year
    v4b = {
        "id": 29048199, "name": "Don't Rip My Kick B*tch ",
        "mix_name": "Extended Mix",
        "artists": [{"name": "Anderex"}, {"name": "SLVL"}],
        "length": "4:09", "length_ms": 249000,
        "isrc": "GBKQU2650456", "bpm": 161,
        "key": {"camelot_number": 11, "camelot_letter": "A"},
        "genre": {"name": "Hard Dance / Hardcore / Neo Rave"},
        "release": {"name": "Don't Rip My Kick B*tch",
                    "label": {"name": "Gearbox Digital"}},
        "publish_date": "2026-05-28",
        "image": {"uri": "https://geo-media.beatport.com/x.png"},
        "sample_url": "https://geo-samples.beatport.com/x.mp3",
        "url": "https://api.beatport.com/v4/catalog/tracks/29048199/",
    }
    rb = bm.lane2_row(v4b)
    assert rb["duration"] == 249.0, rb["duration"]
    assert rb["key"] == "11A", rb["key"]
    assert rb["label"] == "Gearbox Digital"
    assert rb["album"] == "Don't Rip My Kick B*tch"
    assert rb["preview_url"] == "https://geo-samples.beatport.com/x.mp3"
    assert rb["artwork_url"] == "https://geo-media.beatport.com/x.png"
    assert rb["year"] == "2026", rb["year"]
    r4 = bm.lane2_row({"id": 6, "name": "Y", "length_ms": 183400})
    assert r4["duration"] == 183.4, r4["duration"]
    r5 = bm.lane2_row({"id": 7, "name": "Z", "length": "3:46"})
    assert r5["duration"] == 226.0 and r5["preview_url"] is None, r5


# --------------------------------------------------------------------------
# T3 title cleaning / credit split / query / cache key
# --------------------------------------------------------------------------

def t_titles():
    # bold-FREE corpus row 002 (NFKC folds 𝐅𝐑𝐄𝐄 -> FREE, promo stripped)
    e = {"title": "𝐅𝐑𝐄𝐄 𝐃𝐋 | HYPNØTIK X GO$PEL - HATRED"}
    cleaned = bm.clean_entry_title(e)
    assert cleaned.startswith("HYPNØTIK"), cleaned
    assert "FREE" not in cleaned.upper(), cleaned
    credit = bm.resolve_credit(e)
    assert credit.upper().startswith("HYPN"), credit
    q = bm.build_query(e)
    assert q.upper().startswith("HYPN"), q
    assert "HATRED" in q.upper(), q

    # explicit artist field wins over title split
    e2 = {"title": "Hypnotik X Go$pel - Hatred", "artist": "HYPNØTIK X GO$PEL"}
    assert bm.resolve_credit(e2) == "HYPNØTIK X GO$PEL"
    assert bm.build_query(e2) == "HYPNØTIK X GO$PEL Hatred"

    # 2.2.73: SC card "Song by Uploader" — the suffix naming the entry's
    # own author drops, so the author fallback builds a clean query (the
    # PRO service anchored on the repeated credit and missed the
    # recording entirely, live 2026-12-29)
    e3 = {"title": "TAKE AWAY THE PAIN by Bounce & Bass",
          "author": "Bounce & Bass"}
    assert bm.clean_entry_title(e3) == "TAKE AWAY THE PAIN"
    assert bm.build_query(e3) == "Bounce & Bass TAKE AWAY THE PAIN"
    assert bm._title_only_query(e3) == "TAKE AWAY THE PAIN"
    assert bm.cache_key(e3) == bm.cache_key(
        {"title": "TAKE AWAY THE PAIN", "author": "Bounce & Bass"})
    # case/spacing/& variants of the author fold to the same credit
    e3b = {"title": "Take Away The Pain BY bounce  bass",
           "author": "Bounce & Bass"}
    assert bm.clean_entry_title(e3b) == "Take Away The Pain"
    # a different author field keeps the suffix (not this upload's credit)
    e4 = {"title": "Plain White T's - Cover by Bob", "author": "Alice"}
    assert bm.clean_entry_title(e4) == "Plain White T's - Cover by Bob"
    # bracketed "by": the tail carries a closing bracket, never cut
    e5 = {"title": "Track (Remixed by Bob)", "author": "Bob"}
    assert bm.clean_entry_title(e5) == "Track (Remixed by Bob)"

    # D-Block & S-te-Fan: unspaced dashes never split
    c, rest = bm.split_credit("D-Block & S-te-Fan - Music Sound")
    assert c == "D-Block & S-te-Fan", (c, rest)
    assert rest == "Music Sound"
    # bracketed dash stays with the title
    c, rest = bm.split_credit("NIMERO – Härtere Drinks [Hard Edit]")
    assert c == "NIMERO", (c, rest)
    assert "Härtere Drinks" in rest and "[Hard Edit]" in rest
    # no dash at all
    c, rest = bm.split_credit("Hatred")
    assert c == "" and rest == "Hatred"
    # year survives into the query (§3.6.1 token gate needs it)
    q3 = bm.build_query({"title": "Defqon.1 Anthem 2006 (LAZARUS Remix)"})
    assert "2006" in q3 and "LAZARUS" in q3.upper(), q3

    # cache: Extended/Radio variants of one song share a slot
    k1 = bm.cache_key({"title": "Hatred (Extended Mix)", "artist": "Hypnotik"})
    k2 = bm.cache_key({"title": "Hatred (Radio Edit)", "artist": "Hypnotik"})
    assert k1 == k2, (k1, k2)
    k3 = bm.cache_key({"title": "Hatred", "artist": "Someone Else"})
    assert k3 != k1


# --------------------------------------------------------------------------
# T4 resolve_lanes without token/session files
# --------------------------------------------------------------------------

def t_resolve_lanes_absent():
    tmp = os.environ.get("TEMP", "/tmp")
    lanes = bm.resolve_lanes(
        token_path=os.path.join(tmp, "bp-match-nope-tokens.json"),
        session_path=os.path.join(tmp, "bp-match-nope-session.json"))
    assert lanes["stream"] is None
    assert isinstance(lanes["pro"], pe.ProClient)
    note = bm.resolve_lanes.__doc__  # sanity: docstring present
    assert note and "lane 2" in note.lower()


# --------------------------------------------------------------------------
# T5 search_candidates: lanes, fallback, cache, dedupe
# --------------------------------------------------------------------------

def t_search_candidates():
    stream_rows = [{
        "id": 7, "name": "Hatred", "mix_name": "Original Mix",
        "artists": [{"name": "Hypnotik"}], "duration": 233,
        "isrc": "NLBE0123", "release": {"label": {"name": "Heavy Artillery"},
                                        "date": "2024-03-01"},
    }]
    entry = {"title": "Hatred", "artist": "Hypnotik"}

    # happy path: stream preferred
    fs, fp = FakeStream(stream_rows), FakePro()
    used, rows = bm.search_candidates(entry, clients={"stream": fs, "pro": fp})
    assert used == "stream", used
    assert len(rows) == 1 and rows[0]["lane"] == "stream"
    assert rows[0]["id"] == "7" and rows[0]["duration"] == 233.0
    assert rows[0]["label"] == "Heavy Artillery" and rows[0]["year"] == "2024"
    assert fs.calls == 1 and fp.calls == 0
    assert fs.queries == ["Hypnotik Hatred"], fs.queries

    # stream dies -> pro fallback (lane-1 row shape, "3:53" duration string)
    fp2 = FakePro([{"id": 9, "name": "Hatred", "mix_name": "Original Mix",
                    "artists": [{"name": "Hypnotik"}], "duration": "3:53",
                    "year": "2024"}])
    fs2 = FakeStream(error=bpe.BPError("synthetic lane failure"))
    used, rows = bm.search_candidates(
        entry, clients={"stream": fs2, "pro": fp2})
    assert used == "pro", used
    assert rows[0]["lane"] == "pro" and rows[0]["duration"] == 233.0
    assert fp2.calls == 1

    # cache: same key -> zero extra calls; variant titles share the slot
    fs3 = FakeStream(stream_rows)
    cache = {}
    u1, r1 = bm.search_candidates(entry, clients={"stream": fs3}, cache=cache)
    u2, r2 = bm.search_candidates(entry, clients={"stream": fs3}, cache=cache)
    u3, r3 = bm.search_candidates(
        {"title": "Hatred (Extended Mix)", "artist": "Hypnotik"},
        clients={"stream": fs3}, cache=cache)
    assert fs3.calls == 1, fs3.calls
    assert u2 == u1 and r2 is r1 and r3 is r1

    # dedupe by id
    dup = FakeStream([stream_rows[0], dict(stream_rows[0], name="Hatred")])
    used, rows = bm.search_candidates(entry, clients={"stream": dup})
    assert len(rows) == 1, len(rows)

    # lane pref "pro" skips stream even when healthy; pro answers empty,
    # so the title-only retry fires too (2 calls) and the lane stays None
    fs4, fp4 = FakeStream(stream_rows), FakePro([])
    used, rows = bm.search_candidates(entry, lane="pro",
                                      clients={"stream": fs4, "pro": fp4})
    assert used is None and fs4.calls == 0 and fp4.calls == 2

    # empty entry -> (None, [])
    assert bm.search_candidates({"title": ""}) == (None, [])

    # 2026-12-27 window fix: the stream lane asks for 100 rows (the
    # catalog-search window drifted past the right variant at 25), pro
    # keeps the caller's 25
    fs5, fp5 = FakeStream([]), FakePro([])
    bm.search_candidates(entry, lane="auto",
                         clients={"stream": fs5, "pro": fp5})
    # every stream call asks 100 (incl. any bare-title retry), pro asks 25
    assert fs5.pages and set(fs5.pages) == {100}, fs5.pages
    assert fp5.pages and set(fp5.pages) == {25}, fp5.pages


# --------------------------------------------------------------------------
# T6 THE LAZARUS TRAP
# --------------------------------------------------------------------------

def t_lazarus_trap():
    entry = {"title": "Defqon.1 Anthem 2006 (LAZARUS Remix)",
             "artist": "Defqon.1 Allstars", "duration": "5:50"}
    bare = row("100", "Defqon.1 Anthem 2006", "Defqon.1 Allstars",
               mix="Original Mix", dur=353.0, year="2020")
    remix = row("201", "Defqon.1 Anthem 2006", "Defqon.1 Allstars, LAZARUS",
                mix="LAZARUS Remix", dur=350.0)

    # bare Original alone: the ~90% trap must NOT tier as a match
    res = bm.gate(entry, [bare], sc_dur=350)
    assert res["tier"] in ("NONE", "WEAK"), res["tier"]
    assert res["gates"]["identity"] is False
    assert res["gates"]["duration"] == "ok"       # duration alone can't save it
    assert res["gates"]["remix"] == "bare"
    assert res["chosen_variant"] is None or res["chosen_variant"]["id"] != "201"

    # bare row with unknown year + exact duration -> clean NONE
    res2 = bm.gate(entry, [dict(bare, year="", dur=350.0)], sc_dur=350)
    assert res2["tier"] == "NONE", res2["tier"]

    # both rows: the remix row is chosen and tiers EXACT
    res3 = bm.gate(entry, [bare, remix], sc_dur=350)
    assert res3["tier"] == "EXACT", (res3["tier"], res3["reason"])
    cv = res3["chosen_variant"]
    assert cv is not None and cv["id"] == "201", cv
    assert res3["gates"]["remix"] == "aligned"
    assert res3["gates"]["identity"] is True

    # remix row only, no duration anywhere -> STRONG cap (duration unproven)
    entry_nd = {"title": "Defqon.1 Anthem 2006 (LAZARUS Remix)",
                "artist": "Defqon.1 Allstars"}
    res4 = bm.gate(entry_nd, [remix])
    assert res4["tier"] == "STRONG", (res4["tier"], res4["reason"])
    assert res4["gates"]["duration"] == "unknown"


# --------------------------------------------------------------------------
# T7 L4ZARUS leet fold
# --------------------------------------------------------------------------

def t_leet():
    entry = {"title": "Anthem (L4ZARUS Remix)", "artist": "LAZARUS",
             "duration": 350}
    good = row("1", "Anthem", "LAZARUS", mix="LAZARUS Remix", dur=350.0)
    res = bm.gate(entry, [good], sc_dur=350)
    assert res["tier"] == "EXACT", (res["tier"], res["reason"])
    assert res["gates"]["identity"] is True
    assert res["chosen_variant"]["id"] == "1"

    # if 4 did NOT fold to a, identity breaks and the bare variant drops out
    bare = row("2", "Anthem", "LAZARUS", mix="", dur=350.0)
    res2 = bm.gate(entry, [bare], sc_dur=350)
    assert res2["tier"] == "NONE", res2["tier"]
    assert res2["gates"]["identity"] is False


# --------------------------------------------------------------------------
# T8 duration arbitration between mix variants
# --------------------------------------------------------------------------

def t_duration_arbitration():
    entry = {"title": "Anthem (Radio Edit)", "artist": "Anderex",
             "duration": 170}
    radio = row("r1", "Anthem", "Anderex", mix="Radio Edit", dur=170.0)
    original = row("r2", "Anthem", "Anderex", mix="Original Mix", dur=353.0)
    continuous = row("r3", "Anthem", "Anderex", mix="Continuous Mix",
                     dur=4680.0)
    res = bm.gate(entry, [original, continuous, radio], sc_dur=170)
    assert res["tier"] == "EXACT", (res["tier"], res["reason"])
    cv = res["chosen_variant"]
    assert cv["id"] == "r1", cv
    states = {r["id"]: r for r in res["gates"]["rows"]}
    assert states["r2"]["duration_state"] == "off"
    assert states["r3"]["identity"] is False
    assert states["r3"]["duration_state"] == "off"


# --------------------------------------------------------------------------
# T9 DJ-mix / continuous filter
# --------------------------------------------------------------------------

def t_djmix():
    entry = {"title": "Anthem", "artist": "Anderex", "duration": 334}
    dj = row("d1", "Anthem", "Anderex", mix="Continuous Mix", dur=4680.0)
    res = bm.gate(entry, [dj], sc_dur=334)
    assert res["tier"] == "NONE", (res["tier"], res["reason"])
    g = res["gates"]
    assert g["identity"] is False and g["duration"] == "off"
    assert g["remix"] == "not_asked"


# --------------------------------------------------------------------------
# T10 year gate
# --------------------------------------------------------------------------

def t_year_gate():
    entry = {"title": "Anthem 2006", "artist": "Defqon.1 Allstars",
             "duration": 338}
    y2019 = row("y1", "Anthem 2019", "Defqon.1 Allstars", dur=340.0,
                year="2019")
    res = bm.gate(entry, [y2019], sc_dur=338)
    assert res["tier"] == "WEAK", (res["tier"], res["reason"])
    assert res["gates"]["year"] == "mismatch"
    assert res["gates"]["identity"] is False
    # same row with a 2006 title token -> year ok
    y2006 = row("y2", "Anthem 2006", "Defqon.1 Allstars", dur=340.0,
                year="2020")
    res2 = bm.gate(entry, [y2006], sc_dur=338)
    assert res2["gates"]["year"] == "ok", res2["gates"]["year"]


# --------------------------------------------------------------------------
# T11 near-duplicates: duration first, ISRC tiebreak
# --------------------------------------------------------------------------

def t_near_dupes():
    entry = {"title": "Prophecies", "artist": "Anderex", "duration": 334,
             "isrc": "NLRS12345678"}
    a = row("a", "Prophecies", "Anderex", dur=334.0, isrc="NLRS12345678")
    b = row("b", "Prophecies", "Anderex", dur=336.0, isrc="NLRS99999999")
    res = bm.gate(entry, [b, a], sc_dur=334)
    assert res["chosen_variant"]["id"] == "a", res["chosen_variant"]
    assert res["gates"]["isrc"] == "match"
    # equal durations -> ISRC match still arbitrates
    b2 = row("b", "Prophecies", "Anderex", dur=334.0, isrc="NLRS99999999")
    res2 = bm.gate(entry, [b2, a], sc_dur=334)
    assert res2["chosen_variant"]["id"] == "a", res2["chosen_variant"]
    # no ISRC anywhere -> duration decides
    res3 = bm.gate({"title": "Prophecies", "artist": "Anderex",
                    "duration": 334},
                   [row("b", "Prophecies", "Anderex", dur=336.0),
                    row("a", "Prophecies", "Anderex", dur=334.0)], sc_dur=334)
    assert res3["chosen_variant"]["id"] == "a"


# --------------------------------------------------------------------------
# T12 tier matrix: STRONG / WEAK / NONE reachable, credit states
# --------------------------------------------------------------------------

def t_tier_matrix():
    # STRONG: identity + full credit but duration only "near" (16 s off)
    res = bm.gate({"title": "Prophecies", "artist": "Anderex",
                   "duration": 334},
                  [row("s1", "Prophecies", "Anderex", dur=350.0)], sc_dur=334)
    assert res["tier"] == "STRONG", (res["tier"], res["reason"])
    assert res["gates"]["duration"] == "near"

    # WEAK: unknown credit (no artist anywhere) caps at WEAK — exact
    # duration + identity are not enough on title-only evidence (the
    # 2026-12-27 Glow/SUPERSONIC false STRONGs); preview-confirm decides
    res = bm.gate({"title": "Hatred", "duration": 233},
                  [row("s2", "Hatred", "Hypnotik X Gospel", dur=233.0)],
                  sc_dur=233)
    assert res["tier"] == "WEAK", (res["tier"], res["reason"])
    assert res["gates"]["credit"] == "unknown"
    assert res["gates"]["identity"] is True

    # WEAK: partial credit — 2 of 4 tokens (from 2 acts) present, no whole
    # act alias matched ("Toxic Drop" for "Toxic Machinery & Drop Modulator")
    res = bm.gate({"title": "Hatred",
                   "artist": "Toxic Machinery & Drop Modulator",
                   "duration": 233},
                  [row("w1", "Hatred", "Toxic Drop", dur=233.0)], sc_dur=233)
    assert res["tier"] == "WEAK", (res["tier"], res["reason"])
    assert res["gates"]["credit"] == "partial", res["gates"]["credit"]

    # token state: one act token in the artist field ("Hypnotik" for the
    # credit "HYPNØTIK X GO$PEL" — GO$PEL folds to the single token gospel)
    # — identity + duration carry the EXACT, the credit only narrows
    res = bm.gate({"title": "Hatred", "artist": "HYPNØTIK X GO$PEL",
                   "duration": 233},
                  [row("w1b", "Hatred", "Hypnotik", dur=233.0)], sc_dur=233)
    assert res["gates"]["credit"] == "token", res["gates"]["credit"]
    assert res["tier"] == "EXACT", (res["tier"], res["reason"])

    # WEAK: act named only inside the title ("(Anderex Remix)") on somebody
    # else's release — _same_song's 1-token+credit-context rule passes the
    # identity, but the artist field is counter-evidence: credit "title"
    # caps at WEAK (not STRONG)
    res = bm.gate({"title": "Prophecies", "artist": "Anderex",
                   "duration": 350},
                  [row("w2", "Prophecies (Anderex Remix)", "Somebody Else",
                       dur=366.0)], sc_dur=350)
    assert res["gates"]["credit"] == "title", res["gates"]["credit"]
    assert res["gates"]["identity"] is True    # 1-token + credit context
    assert res["tier"] == "WEAK", (res["tier"], res["reason"])

    # NONE: title-only credit (the act named in the row's title, not its
    # artist field) with NO identity and a near duration — the row merely
    # mentions the act, the titles don't match. The 2026-12-27 e2e shape:
    # entry "SUPERSONIC"/USH answered "Ush $tack$" (Δ23 s) and used to
    # tier WEAK on duration-near alone
    res = bm.gate({"title": "SUPERSONIC", "artist": "USH",
                   "duration": 178},
                  [row("s3", "Ush $tack$", "Placeholder Text", dur=155.0)],
                  sc_dur=178)
    assert res["tier"] == "NONE", (res["tier"], res["reason"])
    assert res["gates"]["credit"] == "title", res["gates"]["credit"]
    assert res["gates"]["identity"] is False
    assert res["gates"]["duration"] == "near"

    # NONE: no candidates
    res = bm.gate({"title": "Prophecies", "artist": "Anderex"}, [])
    assert res["tier"] == "NONE" and res["reason"] == "no candidates"

    # NONE: credit known, absent from every row
    res = bm.gate({"title": "Hatred", "artist": "Hypnotik", "duration": 233},
                  [row("n1", "Hatred", "Somebody Else", dur=233.0)],
                  sc_dur=233)
    assert res["tier"] == "NONE", (res["tier"], res["reason"])
    assert res["gates"]["credit"] == ""


# --------------------------------------------------------------------------
# T16 edit mismatch: SC names an edit, the best BP row names a different one
# --------------------------------------------------------------------------

def t_edit_mismatch():
    # EsDeeKid shape: SC "…[Jathew Edit]" entry, BP's best row names
    # "Alex Dreamz Remix (Clean)" — credit full, duration near, but the
    # named edits are disjoint → WEAK + edit_mismatch, both names labelled.
    res = bm.gate({"title": "Anderex - Prophecies [Jathew Edit]",
                   "artist": "Anderex", "duration": 232},
                  [row("e1", "Prophecies", "Anderex",
                       mix="Alex Dreamz Remix (Clean)", dur=205.0)],
                  sc_dur=232)
    assert res["tier"] == "WEAK", (res["tier"], res["reason"])
    assert res["edit_mismatch"] is True
    assert res["gates"]["remix"] == "conflict"
    assert res["gates"]["edit_sc"] == "Jathew", res["gates"]["edit_sc"]
    assert res["gates"]["edit_bp"] == "Alex Clean Dreamz", \
        res["gates"]["edit_bp"]
    assert ("edit mismatch (SC 'Jathew' vs BP 'Alex Clean Dreamz')"
            in res["reason"]), res["reason"]

    # Aligned beats mismatch: the same edit name on both sides.
    res = bm.gate({"title": "Anderex - Prophecies [Jathew Edit]",
                   "artist": "Anderex", "duration": 232},
                  [row("e2", "Prophecies", "Anderex",
                       mix="Jathew Edit", dur=205.0)],
                  sc_dur=232)
    assert res["edit_mismatch"] is False, (res["tier"], res["reason"])
    assert res["gates"]["remix"] == "aligned", res["gates"]["remix"]

    # No edit asked on the SC side → nothing to mismatch.
    res = bm.gate({"title": "Anderex - Prophecies", "artist": "Anderex",
                   "duration": 232},
                  [row("e3", "Prophecies", "Anderex",
                       mix="Alex Dreamz Remix (Clean)", dur=205.0)],
                  sc_dur=232)
    assert res["edit_mismatch"] is False
    assert res["gates"]["remix"] == "not_asked", res["gates"]["remix"]


# --------------------------------------------------------------------------
# T13 corpus offline: queries + credits for all resolved rows
# --------------------------------------------------------------------------

def t_corpus_offline():
    rows = load_corpus()
    assert len(rows) == 97, "expected 97 resolved rows, got %d" % len(rows)
    no_q, no_c, bad_d = [], [], []
    for r in rows:
        entry = {"title": r["title"], "duration": r["duration"],
                 "author": r["uploader"]}
        q = bm.build_query(entry)
        c = bm.resolve_credit(entry)
        if not q:
            no_q.append(r["idx"])
        if not c:
            no_c.append(r["idx"])
        # row 012's duration is a literal "?" — an extraction artifact of
        # the 2026-12-26 codepage run; unknown durations are legal input
        if bm.parse_duration(r["duration"]) is None and r["duration"] != "?":
            bad_d.append(r["idx"])
    assert not no_q, "empty queries: %s" % no_q
    assert not bad_d, "unparsed durations: %s" % bad_d
    # ~28% of the corpus are single-title uploads with no "Artist - " credit
    # ("SEXY KICKS", "RFBS", ...); they search title-only and cap at WEAK
    assert len(no_c) <= 30, "no credit for %d rows: %s" % (len(no_c), no_c)
    by_idx = {r["idx"]: r for r in rows}
    assert not bm.resolve_credit({"title": by_idx["023"]["title"]})  # SEXY KICKS
    assert bm.resolve_credit({"title": by_idx["002"]["title"]})      # HATRED
    # row 002 (bold FREE DL, HYPNØTIK X GO$PEL - HATRED)
    by_idx = {r["idx"]: r for r in rows}
    r002 = by_idx.get("002") or by_idx.get("2")
    assert r002 is not None, sorted(by_idx)[:5]
    c2 = bm.resolve_credit({"title": r002["title"]})
    assert c2.upper().startswith("HYPN"), (r002["title"], c2)
    q2 = bm.build_query({"title": r002["title"]})
    assert "HATRED" in q2.upper(), q2
    print("      corpus: 97 rows, %d without splittable credit %s"
          % (len(no_c), no_c[:12]))


# --------------------------------------------------------------------------
# 2.2.42: WEAK evidence gates + Extended-sibling preference
# --------------------------------------------------------------------------

def t_weak_evidence_gates():
    """T17: the 2026-12-28 audit's WEAK discrimination shapes.

    a) LOCO LOCO (idx 91) — correct WEAK: identity, exact title, near dur,
       author on the row side -> WEAK survives rule A'.
    b) 90s Bitch (idx 49) — wrong WEAK: identity, exact title, near dur,
       author LASZR absent from the row -> NONE (author counter-evidence).
    c) Hands Up (idx 44) — correct WEAK: identity, exact, off dur (no
       author check), author absent -> WEAK still (off bucket ignores
       author).
    d) back the f up (idx 78) — wrong WEAK: identity (subset), NOT exact
       ("f" not in the BP row), off dur -> NONE.
    e) Prophecies (T12-w2 shape) — correct WEAK: identity, group-extension
       exact ("Prophecies" vs "Prophecies (Anderex Remix)"), near dur,
       author Anderex in the row title -> WEAK.
    f) Cool For The Summer (idx 62) — wrong WEAK: identity False (unrelated
       title), rule B' doesn't fire (year unknown, no edit conflict) ->
       NONE.
    """
    # a) LOCO LOCO: author LUWCK on the row -> WEAK (near bucket needs the
    # author; Δ10 s is within DUR_OK so the row tiers EXACT without any
    # author gate — the audit's idx 91 had Δ23 s, so set the row at 323 s)
    r = row("a", "LOCO LOCO (UNO DOS TRES)", "LUWCK", mix="", dur=323.0)
    res = bm.gate({"title": "LOCO LOCO (UNO DOS TRES)", "artist": "LUWCK",
                   "duration": 300.0}, [r], sc_dur=300.0)
    assert res["tier"] == "STRONG", (res["tier"], res["reason"])
    assert res["gates"]["title_exact"] is True
    assert res["gates"]["author_ok"] is True

    # b) 90s Bitch: author LASZR nowhere -> NONE
    r = row("b", "90s Bitch", "Maddix, The Rocketman", mix="Extended Mix",
            dur=291.0)
    res = bm.gate({"title": "90s Bitch (EDIT)", "author": "LASZR",
                   "duration": 276.0}, [r], sc_dur=276.0)
    assert res["tier"] == "NONE", (res["tier"], res["reason"])

    # c) Hands Up: off bucket, author absent -> WEAK (off ignores author)
    r = row("c", "Hands Up", "Somebody", mix="", dur=200.0)
    res = bm.gate({"title": "Hands Up", "author": "Unknown",
                   "duration": 300.0}, [r], sc_dur=300.0)
    assert res["tier"] == "WEAK", (res["tier"], res["reason"])
    assert res["gates"]["author_ok"] is False

    # d) back the f up: NOT exact (f not in BP row) -> NONE
    r = row("d", "Back Up, Back Up", "Universal Production Music",
            mix="Original Mix", dur=130.0)
    res = bm.gate({"title": "back the f up", "author": "Incult",
                   "duration": 130.6}, [r], sc_dur=130.6)
    assert res["tier"] == "NONE", (res["tier"], res["reason"])
    assert res["gates"]["title_exact"] is False

    # e) Prophecies: group-extension exact, author in title -> WEAK
    r = row("e", "Prophecies (Anderex Remix)", "Somebody Else",
            mix="", dur=366.0)
    res = bm.gate({"title": "Prophecies", "artist": "Anderex",
                   "duration": 350.0}, [r], sc_dur=350.0)
    assert res["tier"] == "WEAK", (res["tier"], res["reason"])
    assert res["gates"]["title_exact"] is True
    assert res["gates"]["author_ok"] is True

    # f) Cool For The Summer: identity False, rule B' no-fire -> NONE
    r = row("f", "Stories (Jaytee Remix)", "Urthboy, Jaytee", mix="",
            dur=194.0)
    res = bm.gate({"title": "Cool For The Summer (JAYTEE x FRAZZ Edit)",
                   "author": "Jaytee", "duration": 222.1}, [r],
                  sc_dur=222.1)
    assert res["tier"] == "NONE", (res["tier"], res["reason"])

    # g) 2.2.73 year token: entry "(1998)" vs the row's 2024 — exactness
    #    ignores year tokens (the year gate's jurisdiction), so rule A'
    #    fires and the mismatch demotes EXACT->WEAK instead of the year
    #    token's superset blocking both WEAK rules (the router T3 shape:
    #    identity/credit/duration all green, only the year labelled)
    r = row("g", "Don't Rip My Kick Bitch", "Anderex & SLVL",
            mix="Extended Mix", dur=232.0, year="2024")
    res = bm.gate({"title": "Anderex & SLVL - Don't Rip My Kick Bitch (1998)",
                   "duration": 232.0}, [r], sc_dur=232.0)
    assert res["tier"] == "WEAK", (res["tier"], res["reason"])
    assert res["gates"]["title_exact"] is True
    assert res["gates"]["year"] == "mismatch"


def t_ext_sibling_swap():
    """T18: the 2.2.42 §3.4.1 Extended-sibling preference.

    a) Jurassic (idx 27): SC dur 237 (Original 237, Extended 267) -> the
       Extended sibling wins, tier STRONG (Δ30 = near), swap note in
       gates + reason.
    b) Anthem (Radio Edit) (T8 shape): SC asks for a named version -> the
       swap is blocked, the chosen row stays the Radio Edit.
    c) No sibling -> best stays.
    d) Sibling artist mismatch -> no swap.
    e) Closest duration wins when several siblings exist.
    """
    # a) Jurassic: swap fires, STRONG
    r1 = row("j1", "Jurassic", "Exproz", mix="Original Mix", dur=237.0)
    r2 = row("j2", "Jurassic", "Exproz", mix="Extended Mix", dur=267.0)
    res = bm.gate({"title": "Jurassic", "artist": "Exproz",
                   "duration": 237.05}, [r1, r2], sc_dur=237.05)
    assert res["chosen_variant"]["id"] == "j2", res["reason"]
    assert res["tier"] == "STRONG", (res["tier"], res["reason"])
    assert res["gates"]["swap"] is not None
    assert "Extended sibling" in res["gates"]["swap"]
    assert "Extended sibling" in res["reason"]

    # b) Anthem (Radio Edit): SC asks for a version -> no swap
    r1 = row("a1", "Anthem", "Anderex", mix="Radio Edit", dur=170.0)
    r2 = row("a2", "Anthem", "Anderex", mix="Extended Mix", dur=353.0)
    r3 = row("a3", "Anthem", "Anderex", mix="Continuous Mix", dur=4680.0)
    res = bm.gate({"title": "Anthem (Radio Edit)", "artist": "Anderex",
                   "duration": 170.0}, [r1, r2, r3], sc_dur=170.0)
    assert res["chosen_variant"]["id"] == "a1", res["reason"]
    assert res["gates"]["swap"] is None

    # c) No sibling -> best stays
    r1 = row("c1", "HMF", "Sub Zero", mix="Original Mix", dur=300.0)
    res = bm.gate({"title": "HMF", "artist": "Sub Zero", "duration": 300.0},
                  [r1], sc_dur=300.0)
    assert res["chosen_variant"]["id"] == "c1"
    assert res["gates"]["swap"] is None

    # d) Sibling artist mismatch -> no swap
    r1 = row("d1", "Prophecies", "Anderex", mix="Original Mix", dur=232.0)
    r2 = row("d2", "Prophecies", "Somebody Else", mix="Extended Mix",
             dur=260.0)
    res = bm.gate({"title": "Prophecies", "artist": "Anderex",
                   "duration": 232.0}, [r1, r2], sc_dur=232.0)
    assert res["chosen_variant"]["id"] == "d1", res["reason"]
    assert res["gates"]["swap"] is None

    # e) Closest duration wins
    r1 = row("e1", "HMF", "Sub Zero", mix="Original Mix", dur=300.0)
    r2 = row("e2", "HMF", "Sub Zero", mix="Extended Mix", dur=335.0)
    r3 = row("e3", "HMF", "Sub Zero", mix="Extended Mix", dur=420.0)
    res = bm.gate({"title": "HMF", "artist": "Sub Zero", "duration": 300.0},
                  [r1, r2, r3], sc_dur=300.0)
    assert res["chosen_variant"]["id"] == "e2", (res["reason"],
                                                  res["chosen_variant"]["id"])
    assert res["tier"] == "STRONG", (res["tier"], res["reason"])


# --------------------------------------------------------------------------
# live checks
# --------------------------------------------------------------------------

def _assert_known_good(rows, entry, tag):
    """The §3.5 acceptance, shared by L1 (lane 2) and L2 (lane 1): the
    known-good row surfaces, the gate tiers it EXACT/STRONG with identity and
    a strong credit state, and duration arbitration picks a variant within
    DUR_OK of the SC entry whenever one is present.

    2.2.42 §3.4.1: the Extended sibling may displace the Original when the
    SC duration sat on the Original (the user's rips are Extended). When
    that fires the row tiers STRONG (Δdur 20-30 s = near, not ok), so the
    EXACT pin relaxes: assert STRONG-or-better, and verify the chosen id is
    either in the DUR_OK set (no swap) or the Extended sibling's id (swap).
    """
    def _core(r):
        return bm.sm._norm_title(r["title"])

    hits = [r for r in rows if "rip" in _core(r) and "kick" in _core(r)]
    assert hits, ("%s: known-good row missing: %s"
                  % (tag, [r["title"] for r in rows]))
    g = bm.gate(entry, hits, sc_dur=entry["duration"])
    cv = g["chosen_variant"]
    swap = g["gates"].get("swap")
    print("      %s: tier=%s credit=%s identity=%s dur=%s chosen=%s (%ss)%s"
          % (tag, g["tier"], g["gates"]["credit"], g["gates"]["identity"],
             g["gates"]["duration"], cv["id"] if cv else None,
             cv["duration"] if cv else None,
             " [swap: %s]" % swap if swap else ""))
    assert g["tier"] in ("EXACT", "STRONG"), (tag, g["tier"], g["reason"])
    assert g["gates"]["identity"] is True
    assert g["gates"]["credit"] in ("full", "token"), g["gates"]["credit"]
    assert cv is not None and cv["duration"] is not None
    assert abs(cv["duration"] - entry["duration"]) <= bm.DUR_NEAR, cv
    short = [r["id"] for r in hits if r["duration"] is not None
             and abs(r["duration"] - entry["duration"]) <= bm.DUR_OK]
    if short:
        # No swap -> EXACT, chosen must be in the DUR_OK set.
        # Swap -> STRONG cap expected (Δdur 20-30 s), chosen is the ext
        # sibling; verify swap fired and the chosen id is the ext row.
        ext_ids = {r["id"] for r in hits
                   if bm._mix_kind(r.get("mix_name")) == "ext"}
        if not swap:
            assert g["tier"] == "EXACT", (tag, g["tier"], g["reason"])
            assert cv["id"] in short, (tag, cv["id"], short)
        else:
            assert cv["id"] in ext_ids, (tag, cv["id"], ext_ids)
    else:
        print("      note: no DUR_OK variant in this snapshot (%s) - "
              "STRONG cap expected" % tag)


def t_live_lanes():
    """L1: lane resolution + the lane-2 live bootstrap. Token file present →
    auto prefers stream and the known-good track must surface and tier;
    absent → informational (bootstrap awaits beatport_engine.py --login)."""
    lanes = bm.resolve_lanes()
    print("      lane 1 (pro demo): %s" % ("client" if lanes["pro"] else "—"))
    print("      lane 2 (stream):   %s"
          % ("client" if lanes["stream"] else "—"))
    assert lanes["pro"] is not None
    if lanes["stream"] is None:
        print("      note: lane 2 awaits beatport_engine.py --login (trial creds)")
        return
    entry = {"title": "Anderex & SLVL - Don't Rip My Kick Bitch",
             "duration": 227.5}
    used, rows = bm.search_candidates(entry, lane="auto")
    print("      lane-2 auto search -> %s, %d rows" % (used, len(rows)))
    assert used == "stream", used
    assert rows, "lane-2 search returned no rows"
    for i, r in enumerate(rows[:5], 1):
        bm._print_row(i, r)
    parsed = sum(1 for r in rows if r["duration"] is not None)
    assert parsed >= max(1, int(len(rows) * 0.8)), "lane-2 durations unparsed"
    _assert_known_good(rows, entry, "lane-2")


def t_live_anderex():
    """L2: live lane-1 search + gate on the real known-good 2026-12-26 track.

    SC side: "Anderex & SLVL - Don't Rip My Kick Bitch" (227.5 s — the v2
    playlist mp3 on disk). BP side (downloaded FLAC, C:\\Music): "Don't Rip
    My Kick B*tch (Extended Mix)" — Anderex, SLVL — 249 s, ISRC
    GBKQU2650456 — plus a 3:46 Anderex-only variant (Δ1.5 s vs the SC entry).
    The §3.5 acceptance: the track must surface on the first "Credit Title"
    query and the gate must tier it EXACT, choosing the duration-arbitrated
    variant. (The earlier synthetic "Anderex Prophecies" entry was a catalog
    gap, not a search bug: BP carries no Anderex "Prophecies" — probe-verified
    across three query variants, the only Anderex row is "Another Dimension".)
    """
    entry = {"title": "Anderex & SLVL - Don't Rip My Kick Bitch",
             "duration": 227.5}
    used, rows = bm.search_candidates(entry, lane="pro")
    assert used == "pro", used
    assert rows, "no rows for the known-good Anderex track"
    parsed = sum(1 for r in rows if r["duration"] is not None)
    print("      %d rows, %d with parsed durations" % (len(rows), parsed))
    for i, r in enumerate(rows[:5], 1):
        bm._print_row(i, r)
    assert parsed >= max(1, int(len(rows) * 0.8)), "durations mostly unparsed"
    # every row keeps identity fields intact
    for r in rows:
        assert r["title"] and r["artist"] and r["lane"] == "pro"
    _assert_known_good(rows, entry, "lane-1")


def t_embedded_credit():
    """T14: BP rows carrying "Artist - Title" in the title field. Identity
    compares title cores on both sides (the credit gate covers the artist
    dimension), and _same_song's group guard still rejects a bare original
    whose embedded credit happens to name the SC remix group."""
    # positive: embedded credit matches the entry credit -> core identity,
    # and _credit_state's split-credit path reports the full state
    res = bm.gate({"title": "Hatred", "artist": "HYPNØTIK X GO$PEL",
                   "duration": 228},
                  [row("x1", "Hypnotik, GO$PEL - HATRED", "", dur=228.0,
                       year="2025")], sc_dur=228)
    assert res["gates"]["identity"] is True, res["reason"]
    assert res["gates"]["credit"] == "full", res["gates"]["credit"]
    assert res["tier"] == "EXACT", (res["tier"], res["reason"])

    # negative: embedded credit names the SC remix group but the core title
    # is the bare original -> the group guard rejects (the artist token
    # must not count as remix-group representation)
    res2 = bm.gate({"title": "Defqon.1 Anthem 2006 (LAZARUS Remix)"},
                   [row("x2", "LAZARUS - Defqon.1 Anthem 2006", "",
                        dur=350.0, mix="Original Mix")], sc_dur=350)
    assert res2["gates"]["identity"] is False, res2["reason"]


def t_live_chart():
    """L3: Top-100 chart rows as pseudo-entries must tier positive."""
    client = pe.ProClient()
    manifest = _net(_chart_list, _net(client.top100_manifest))
    assert manifest, "empty manifest"
    chart = manifest[0]
    slug = None
    if isinstance(chart, str):          # manifest is a list of slug strings
        slug = chart.strip()
    elif isinstance(chart, dict):
        slug = chart.get("slug") or chart.get("id") or chart.get("name")
    assert slug, "chart without slug: %r" % chart
    obj = _net(client.top100_chart, slug)
    tracks = None
    if isinstance(obj, dict):
        tracks = obj.get("tracks") or obj.get("results")
    if not isinstance(tracks, list):
        tracks = _chart_list(obj)
    assert tracks, "chart %s without tracks" % slug
    checked = 0
    for t in tracks[:3]:
        cr = pe.track_from_chart_entry(t)
        title = cr.get("title") or ""
        mix = cr.get("mix_name") or ""
        entry = {"title": ("%s (%s)" % (title, mix)) if mix else title,
                 "artist": cr.get("artist") or "",
                 "duration": bm.parse_duration(cr.get("duration"))}
        if not entry["title"]:
            continue
        used, rows = bm.search_candidates(entry, lane="pro")
        res = bm.gate(entry, rows)
        checked += 1
        g = res["gates"]
        print("      [%s] %s - %s -> %s (%d rows, lane %s)"
              % (entry["title"][:38], entry["artist"][:18],
                 mix[:16], res["tier"], len(rows), used))
        # Chart durations come from BP's daily chart snapshot and can
        # disagree with the live search catalog (another version of the
        # same track). Correct tiering = positive identification:
        # EXACT/STRONG, or WEAK earned by identity+full credit with the
        # duration off — the honest human-review case. NONE would mean
        # the gate failed to identify a track BP itself charts.
        if res["tier"] in ("EXACT", "STRONG"):
            continue
        assert res["tier"] == "WEAK" and g["identity"] and \
            g["credit"] == "full", \
            "%s -> %s (%s)" % (entry["title"], res["tier"], res["reason"])
    assert checked >= 1, "chart had no usable tracks"


def t_live_anthem():
    """L4: the 2006 anthem / LAZARUS Remix sanity against live BP rows."""
    entry = {"title": "Defqon.1 Anthem 2006 (LAZARUS Remix)"}
    used, rows = bm.search_candidates(entry, lane="pro")
    print("      lane %s, %d rows for %r" % (used, len(rows),
                                             bm.build_query(entry)))
    for i, r in enumerate(rows[:8], 1):
        bm._print_row(i, r)
    res = bm.gate(entry, rows, sc_dur=None)
    print("      tier %s — %s" % (res["tier"], res["reason"]))
    cv = res["chosen_variant"]
    if cv:
        print("      chosen: %s - %s (%s)" % (cv["artist"], cv["title"],
                                              cv["mix_name"]))
    # a EXACT/STRONG match must carry the LAZARUS identity (the trap)
    if res["tier"] in ("EXACT", "STRONG"):
        hay = _norm_title("%s %s" % (cv["title"], cv["mix_name"] or ""))
        assert "lazarus" in hay or "2006" in hay.split(), \
            "bare original tiered as a match: %r" % cv
    # rows empty is valid (§3.6: the 2006 anthem may be absent from BP)


def t_live_corpus(n=8, all_rows=False):
    """L4: corpus rows through the full search+gate path (lane 1)."""
    rows = load_corpus()
    sample = rows if all_rows else rows[:n]
    tiers = {}
    t0 = __import__("time").time()
    for r in sample:
        entry = {"title": r["title"], "duration": r["duration"],
                 "author": r["uploader"]}
        try:
            res = bm.match_bp(entry, lane="pro")
        except (bpe.BPError, OSError, ValueError) as e:
            raise NetSkip("corpus row %s: %s" % (r["idx"], str(e)[:70]))
        tier = res["tier"]
        tiers[tier] = tiers.get(tier, 0) + 1
        cv = res["chosen_variant"]
        print("      %s %-44s %-6s %s"
              % (r["idx"], r["title"][:44], tier,
                 ("%s - %s" % (cv["artist"], cv["title"]))[:40] if cv else "—"))
    dt = __import__("time").time() - t0
    print("      %d rows in %.1fs: %s" % (len(sample), dt, tiers))
    assert sum(tiers.values()) == len(sample)


# --------------------------------------------------------------------------
# T15 degraded-index title-recall retry
# --------------------------------------------------------------------------

def t_title_retry():
    """T15: a query answering on artist tokens only (zero title overlap with
    the entry) triggers exactly one title-only retry per lane; the retry's
    rows merge behind the first answers, deduped by id. A lane that STILL
    misses after its retry keeps its rows as a fallback pool and lets the
    next lane try; the pool wins only if every lane misses or empties."""
    entry = {"title": "Flexion (Original Mix)",
             "artist": "Rampa, AN21, Samm (BE)"}
    degraded = [{"id": 1, "name": "Imagine", "mix_name": "",
                 "artists": [{"name": "Samm (BE)"}], "duration": 377},
                {"id": 9, "name": "Samm (BE) Live", "mix_name": "",
                 "artists": [{"name": "Samm (BE)"}], "duration": 410}]
    fs = FakeStream(degraded)
    logs = []
    used, rows = bm.search_candidates(entry, clients={"stream": fs},
                                      log=logs.append)
    assert used == "stream" and len(rows) == 2
    assert fs.calls == 2, fs.calls
    assert fs.queries == ["Rampa, AN21, Samm (BE) Flexion (Original Mix)",
                          "Flexion"], fs.queries
    # 2.2.31: the degraded line speaks plain — one sentence, lane in plain
    # words, no "all lanes degraded - keeping lane stream rows (n)". Two-row
    # pool so the count reads naturally and the pin carries the count too.
    assert len(logs) == 2, logs
    assert logs[1] == ("bp_match: no search recalled the title — keeping 2 "
                       "best-effort results (My Streaming) for the gate "
                       "to judge"), logs[1]
    # empty answers retry too; still empty -> the lane falls through
    fs2, fp2 = FakeStream([]), FakePro([])
    used, rows = bm.search_candidates(
        entry, lane="auto", clients={"stream": fs2, "pro": fp2})
    assert fs2.calls == 2 and fp2.calls == 2, (fs2.calls, fp2.calls)
    assert used is None and rows == []
    # recall hit -> no retry at all (no duration on the entry, so the
    # duration half of the trigger stays dormant)
    fs3 = FakeStream([{"id": 2, "name": "Flexion", "mix_name": "Original Mix",
                       "artists": [{"name": "Rampa, AN21, Samm (BE)"}],
                       "duration": 396}])
    used, rows = bm.search_candidates(entry, clients={"stream": fs3})
    assert fs3.calls == 1, fs3.calls
    assert rows[0]["id"] == "2"
    # title recall hits but no answer within DUR_OK of the entry duration
    # (the degraded chart-Peach response) -> the duration half fires
    fs4 = FakeStream([{"id": 3, "name": "Flexion", "mix_name": "Original Mix",
                       "artists": [{"name": "Rampa, AN21, Samm (BE)"}],
                       "duration": 200}])
    used, rows = bm.search_candidates(
        {"title": "Flexion (Original Mix)",
         "artist": "Rampa, AN21, Samm (BE)", "duration": 396},
        clients={"stream": fs4})
    assert fs4.calls == 2, fs4.calls
    assert used == "stream" and len(rows) == 1   # retry re-answered the same
    # cross-lane rescue: a degraded lane can no longer win on a non-empty
    # answer alone - the other lane's right row takes over (the live
    # chart-Peach shape: a 212 s wrong variant on one lane while the other
    # holds the 360 s recording the SC entry points at)
    fs5 = FakeStream([{"id": 5, "name": "Peach", "mix_name": "Original Mix",
                       "artists": [{"name": "Vintage Culture"}],
                       "duration": 212}])
    fp5 = FakePro([{"id": 6, "name": "Peach", "mix_name": "Original Mix",
                    "artists": [{"name": "Vintage Culture"}],
                    "duration": "6:00"}])
    used, rows = bm.search_candidates(
        {"title": "Peach (Original Mix)", "artist": "Vintage Culture",
         "duration": 360},
        clients={"stream": fs5, "pro": fp5})
    assert used == "pro", used
    assert len(rows) == 1 and rows[0]["id"] == "6", rows
    assert fs5.calls == 2 and fp5.calls == 1, (fs5.calls, fp5.calls)


# --------------------------------------------------------------------------
# main
# --------------------------------------------------------------------------

def main(argv=None):
    import argparse
    ap = argparse.ArgumentParser(description="bp_match F2 acceptance harness")
    ap.add_argument("--offline", action="store_true",
                    help="skip live network checks")
    ap.add_argument("--live-corpus", type=int, default=8, metavar="N",
                    help="live corpus sample size (default 8)")
    ap.add_argument("--corpus-all", action="store_true",
                    help="run all 97 corpus rows live")
    args = ap.parse_args(argv)

    section("offline")
    run("T1  parse_duration", t_parse_duration)
    run("T2  lane2_row normaliser", t_lane2_row)
    run("T3  titles / credit split / query / cache key", t_titles)
    run("T4  resolve_lanes (absent files)", t_resolve_lanes_absent)
    run("T5  search_candidates lanes/cache/dedupe", t_search_candidates)
    run("T6  LAZARUS trap", t_lazarus_trap)
    run("T7  L4ZARUS leet fold", t_leet)
    run("T8  duration arbitration", t_duration_arbitration)
    run("T9  DJ-mix filter", t_djmix)
    run("T10 year gate", t_year_gate)
    run("T11 near-duplicates", t_near_dupes)
    run("T12 tier matrix", t_tier_matrix)
    run("T13 corpus offline (97 rows)", t_corpus_offline)
    run("T14 embedded-credit titles", t_embedded_credit)
    run("T15 title-recall retry", t_title_retry)
    run("T16 edit mismatch", t_edit_mismatch)
    run("T17 weak-evidence gates", t_weak_evidence_gates)
    run("T18 extended-sibling swap", t_ext_sibling_swap)

    if not args.offline:
        section("live")
        run("L1  lanes resolve on this machine", t_live_lanes)
        run("L2  lane-1 Anderex search", t_live_anderex)
        run("L3  Top-100 chart pseudo-entries", t_live_chart)
        run("L4  anthem LAZARUS sanity", t_live_anthem)
        run("L5  corpus live (%s)" % ("all 97" if args.corpus_all
                                      else "%d rows" % args.live_corpus),
            lambda: t_live_corpus(args.live_corpus, args.corpus_all))

    print("\n%d passed, %d failed, %d skipped" % (passed, failed, skipped))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())