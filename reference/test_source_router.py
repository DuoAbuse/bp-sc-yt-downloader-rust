"""test_source_router.py — F3 acceptance, part 1: the offline policy matrix.

No network, no Tk: `plan()` gets injected fake lane clients (raw v4 / pro
shapes — exactly what _lane_rows feeds lane2_row/pro_row) and fixture
entries. The whole §5.2 knob surface is exercised:

  T1  source_mode=sc_only        → everything SC, zero searches
  T2  bp_only: NONE → SKIP       → EXACT→BP-FLAC + no-match→SKIP
  T3  auto_weak off / on / --auto→ WEAK pending-confirm vs confirmed
  T4  bp_overflow aac/sc/wait    → 15 EXACT on lane 1: 10 FLAC + 5 of each
  T5  lane 2 unmetered           → 15 EXACT on stream lane, quota untouched
  T6  quota_used preset          → FLAC 8/10 used → 2 FLAC + 13 AAC
  T7  daily spread               → wait-overflow rows land on day 2+
  T8  duration_tol knob          → 25 s-off candidate: STRONG@10 → EXACT@30
  T9  search cache               → second plan run: zero new client calls
  T10 plan JSON round-trip       → summary survives json dumps/loads
  T11 DRM/titleless entries      → SC row, sc_yt_expected, no search
  T12 plan doc fields            → playlist/safe_name/output hint/policy echo
  T13 dead lane-2 token          → auto falls back to metered lane 1
  T14 policy validation          → bad enums raise; quota_used merge

Run: python test_source_router.py
"""
import json
import re
import sys

import source_router as sr


# ---------------------------------------------------------------- fixtures

def v4(tid, name, artist, length, mix="", isrc=None, bpm=None, year="2024"):
    """Raw lane-2 /catalog/search/ row (lane2_row input shape)."""
    return {"id": tid, "name": name, "mix_name": mix,
            "artists": [{"name": artist}],
            "release": {"name": "ALB", "label": {"name": "LAB"},
                        "date": year + "-01-01"},
            "length": length, "isrc": isrc, "bpm": bpm,
            "key": {"camelot_number": 1, "camelot_letter": "A"}}


def prow(tid, title, artist, dur, mix="", isrc=None, bpm=None, year="2024"):
    """Raw lane-1 /api/search row (track_from_result input shape)."""
    return {"id": tid, "title": title, "mix_name": mix, "artist": artist,
            "duration": dur, "isrc": isrc, "bpm": bpm,
            "release_date": year + "-01-01"}


def ent(title, dur=240, url="https://soundcloud.com/x/y", drm=None,
        artist=None, idx=None):
    e = {"url": url, "title": title, "duration": dur, "drm": drm}
    if artist is not None:
        e["artist"] = artist
    if idx is not None:
        e["idx"] = idx
    return e


class FakeClient:
    """Lane client stand-in. `rows` = raw rows; a row answers a query when
    every word of its title/mix appears among the query words. Counts calls
    so cache tests can prove zero re-searches."""
    lane = "pro"

    def __init__(self, rows, lane="pro"):
        self.rows = rows
        self.lane = lane
        self.calls = []

    def search(self, q, type_=None, per_page=25):
        self.calls.append(q)
        norm = lambda w: re.sub(r"[^a-z0-9]+", "", w.lower())
        words = {norm(w) for w in q.split()} - {""}
        hits = []
        for r in self.rows:
            hay = [norm(w) for w in
                   str(r.get("title") or r.get("name") or "").split()]
            hay = [w for w in hay if w]
            if hay and all(w in words for w in hay):
                hits.append(r)
        if self.lane == "stream":
            return {"tracks": hits}
        return {"results": hits}

    def n_calls(self):
        return len(self.calls)


def lane_clients(pro_rows, stream_rows=None):
    return {"stream": FakeClient(stream_rows, lane="stream")
            if stream_rows is not None else None,
            "pro": FakeClient(pro_rows)}


def base_pol(**kw):
    pol = sr.default_policy()
    pol["bp_throttle"] = 0.0
    pol.update(kw)
    return pol


def rows_of(doc):
    return doc["rows"]


# ---------------------------------------------------------------- checks

FAILS = []


def check(name, cond, detail=""):
    status = "PASS" if cond else "FAIL"
    print("  [%s] %s%s" % (status, name, ("  — " + detail) if detail and not cond else ""))
    if not cond:
        FAILS.append(name)


def t01_sc_only():
    print("T1 source_mode=sc_only")
    rows = [prow("1", "Track One", "Artist One", "4:00"),
            prow("2", "Track Two", "Artist Two", "4:00")]
    fake = FakeClient(rows)
    clients = {"stream": None, "pro": fake}
    entries = [ent("Artist One - Track One"), ent("Artist Two - Track Two"),
               ent("No Match - Nothing")]
    doc = sr.plan(entries, policy=base_pol(source_mode="sc_only"),
                  clients=clients, cache={})
    r = rows_of(doc)
    check("all SC", all(x["source"] == "SC" for x in r))
    check("zero searches", fake.n_calls() == 0, str(fake.calls))
    check("searched tally 0", doc["summary"]["searched"] == 0)
    check("sc count 3", doc["summary"]["sc"] == 3)


def t02_bp_only_skip():
    print("T2 bp_only: EXACT→BP-FLAC, NONE→SKIP")
    rows = [prow("10", "Bar", "Foo", "4:00")]
    fake = FakeClient(rows)
    clients = {"stream": None, "pro": fake}
    entries = [ent("Foo - Bar"), ent("Nope - Missing")]
    doc = sr.plan(entries, policy=base_pol(source_mode="bp_only"),
                  clients=clients, cache={})
    r = rows_of(doc)
    check("e1 BP-FLAC", r[0]["source"] == "BP-FLAC" and r[0]["tier"] == "EXACT",
          "%s/%s" % (r[0]["source"], r[0]["tier"]))
    check("e2 SKIP", r[1]["source"] == "SKIP" and r[1]["tier"] == "NONE")
    s = doc["summary"]
    check("counts", s["bp_flac"] == 1 and s["skipped"] == 1
          and s["no_match"] == 1, json.dumps(s))
    check("quota flac 1", s["quota_used_after"]["flac"] == 1)


def t03_auto_weak():
    print("T3 auto_weak off / on / --auto")
    # year mismatch (entry 1998, row 2024) with everything else EXACT-grade
    # (credit full, identity, dur ok) → WEAK per the §3.4 tier table
    rows = [prow("29160429", "Don't Rip My Kick Bitch", "Anderex & SLVL",
                 "3:52", mix="Extended Mix")]
    e = ent("Anderex & SLVL - Don't Rip My Kick Bitch (1998)", dur=232.0)

    def run(**kw):
        fake = FakeClient(rows)
        clients = {"stream": None, "pro": fake}
        return sr.plan([e], policy=base_pol(**kw), clients=clients,
                       cache={}, **kw.pop("_plan_kw", {}))

    doc = run()                                   # WEAK pending
    r = rows_of(doc)[0]
    check("pending: tier WEAK", r["tier"] == "WEAK", r["tier"])
    check("pending: proposed BP-FLAC", r["source"] == "BP-FLAC")
    check("pending: flagged", r["pending_confirm"] is True)
    check("pending: quota NOT consumed",
          doc["summary"]["quota_used_after"]["flac"] == 0)
    check("pending: weak_pending 1", doc["summary"]["weak_pending"] == 1)
    check("pending: split keys",
          doc["summary"]["bp_flac_pending"] == 1
          and doc["summary"]["bp_aac_pending"] == 0,
          json.dumps(doc["summary"]))

    doc = run(auto_weak=True)                     # knob on
    r = rows_of(doc)[0]
    check("knob: confirmed", r["pending_confirm"] is False
          and r["source"] == "BP-FLAC")
    check("knob: quota consumed",
          doc["summary"]["quota_used_after"]["flac"] == 1)

    fake = FakeClient(rows)
    clients = {"stream": None, "pro": fake}
    doc = sr.plan([e], policy=base_pol(), clients=clients, cache={},
                  auto=True)                       # headless --auto
    r = rows_of(doc)[0]
    check("--auto: confirmed", r["pending_confirm"] is False
          and doc["summary"]["quota_used_after"]["flac"] == 1)


def _exact_batch(n=15):
    entries, rows = [], []
    for i in range(1, n + 1):
        entries.append(ent("T%02d - Track %d" % (i, i), dur=240))
        rows.append(prow(str(100 + i), "Track %d" % i, "T%02d" % i, "4:00"))
    return entries, rows


def t04_overflow():
    print("T4 bp_overflow aac / sc / wait (15 EXACT, lane 1, 10 FLAC)")
    entries, rows = _exact_batch(15)

    def run(ov):
        fake = FakeClient(rows)
        clients = {"stream": None, "pro": fake}
        return sr.plan(entries, policy=base_pol(bp_lane="pro",
                                                bp_overflow=ov),
                       clients=clients, cache={})

    doc = run("aac")
    r = rows_of(doc)
    flac = [x for x in r if x["source"] == "BP-FLAC"]
    aac = [x for x in r if x["source"] == "BP-AAC"]
    check("aac: 10+5", len(flac) == 10 and len(aac) == 5,
          "%d/%d" % (len(flac), len(aac)))
    check("aac: quota", doc["summary"]["quota_used_after"]
          == {"flac": 10, "aac": 5})

    doc = run("sc")
    r = rows_of(doc)
    flac = [x for x in r if x["source"] == "BP-FLAC"]
    sc = [x for x in r if x["source"] == "SC"]
    check("sc: 10+5", len(flac) == 10 and len(sc) == 5,
          "%d/%d" % (len(flac), len(sc)))
    check("sc: quota flac 10", doc["summary"]["quota_used_after"]["flac"] == 10)

    # rev-4.1: the "wait" preset maps to [] — strict. FLAC full, nothing
    # opted in → SKIP (returns next window; plans rebuild every run).
    doc = run("wait")
    r = rows_of(doc)
    flac = [x for x in r if x["source"] == "BP-FLAC"]
    skip = [x for x in r if x["source"] == "SKIP"]
    check("strict: 10+5 skip", len(flac) == 10 and len(skip) == 5,
          "%d/%d" % (len(flac), len(skip)))
    check("strict: all day 1", all(x["day"] == 1 for x in skip))
    check("strict: next-window reason",
          all("returns next window" in x["reason"] for x in skip))

    # aac overflow past BOTH quotas → the tail skips (rev-4.1: no WAIT)
    entries, rows = _exact_batch(15)
    fake = FakeClient(rows)
    clients = {"stream": None, "pro": fake}
    doc = sr.plan(entries, policy=base_pol(bp_lane="pro", bp_overflow="aac",
                                           quota_aac_limit=3),
                  clients=clients, cache={})
    r = rows_of(doc)
    aac = [x for x in r if x["source"] == "BP-AAC"]
    skip = [x for x in r if x["source"] == "SKIP"]
    check("aac+full: 3 aac + 2 skip",
          len(aac) == 3 and len(skip) == 2, "%d/%d" % (len(aac), len(skip)))
    check("aac+full: quotas-full reason",
          all("FLAC+AAC quotas full" in x["reason"] for x in skip))


def t05_lane2_unmetered():
    print("T5 lane 2 unmetered (15 EXACT on stream)")
    entries, _ = _exact_batch(15)
    stream_rows = [v4(str(200 + i), "Track %d" % i, "T%02d" % i, "4:00")
                   for i in range(1, 16)]
    clients = lane_clients([], stream_rows)
    doc = sr.plan(entries, policy=base_pol(bp_lane="auto"),
                  clients=clients, cache={})
    r = rows_of(doc)
    check("all BP-FLAC", all(x["source"] == "BP-FLAC" for x in r))
    check("lane stream", all(x["lane"] == "stream" for x in r))
    check("variant lane", all(x["chosen_variant"]["lane"] == "stream"
                              for x in r))
    check("quota untouched",
          doc["summary"]["quota_used_after"] == {"flac": 0, "aac": 0},
          json.dumps(doc["summary"]["quota_used_after"]))
    check("lanes meta", doc["lanes"] == {"stream": True, "pro": True})


def t06_quota_preset():
    print("T6 quota_used preset flac 8/10 (strict / aac opt-in)")
    entries, rows = _exact_batch(15)

    def run(**kw):
        fake = FakeClient(rows)
        clients = {"stream": None, "pro": fake}
        return sr.plan(entries,
                       policy=base_pol(bp_lane="pro", quota_used={"flac": 8},
                                       **kw),
                       clients=clients, cache={})

    doc = run()                       # strict: 2 FLAC, the tail skips
    r = rows_of(doc)
    flac = [x for x in r if x["source"] == "BP-FLAC"]
    skip = [x for x in r if x["source"] == "SKIP"]
    check("strict: 2 FLAC + 13 skip", len(flac) == 2 and len(skip) == 13,
          "%d/%d" % (len(flac), len(skip)))
    check("strict: quota after", doc["summary"]["quota_used_after"]
          == {"flac": 10, "aac": 0})

    doc = run(bp_overflow=["aac"])    # opt-in: the tail lands on AAC
    r = rows_of(doc)
    flac = [x for x in r if x["source"] == "BP-FLAC"]
    aac = [x for x in r if x["source"] == "BP-AAC"]
    check("aac opt-in: 2 FLAC + 13 AAC",
          len(flac) == 2 and len(aac) == 13, "%d/%d" % (len(flac), len(aac)))
    check("aac opt-in: quota after", doc["summary"]["quota_used_after"]
          == {"flac": 10, "aac": 13})


def t07_spread():
    print("T7 daily spread lines (rev-4.1: WAIT dormant → single day)")
    entries, rows = _exact_batch(25)
    fake = FakeClient(rows)
    clients = {"stream": None, "pro": fake}
    doc = sr.plan(entries, policy=base_pol(bp_lane="pro", bp_overflow="wait"),
                  clients=clients, cache={})
    spread = "\n".join(doc["spread"])
    check("day 1 present", "day 1:" in spread, spread)
    check("no day 2 (nothing waits)", "day 2:" not in spread, spread)
    check("no day 3 (nothing waits)", "day 3:" not in spread, spread)
    days = {}
    for r in rows_of(doc):
        days.setdefault(r["day"], []).append(r["source"])
    check("10 FLAC day1", days.get(1, []).count("BP-FLAC") == 10)
    check("15 skip day1", days.get(1, []).count("SKIP") == 15)
    check("nothing later", set(days) == {1}, str(sorted(days)))


def t08_duration_tol():
    print("T8 duration_tol knob (25 s off: STRONG@10 → EXACT@30)")
    rows = [prow("7", "Test", "Tol", "5:25")]       # 325 s vs entry 300 s
    e = ent("Tol - Test", dur=300)

    def tier_for(tol):
        fake = FakeClient(rows)
        clients = {"stream": None, "pro": fake}
        doc = sr.plan([e], policy=base_pol(duration_tol=tol),
                      clients=clients, cache={})
        return rows_of(doc)[0]

    r = tier_for(10)
    check("tol10: STRONG (near)", r["tier"] == "STRONG", r["tier"])
    check("tol10: dur near", r["gates"]["duration"] == "near",
          r["gates"]["duration"])
    r = tier_for(30)
    check("tol30: EXACT (ok)", r["tier"] == "EXACT", r["tier"])
    check("tol30: dur ok", r["gates"]["duration"] == "ok")


def t09_cache():
    print("T9 search cache — second run costs zero calls (and no sleeps)")
    entries, rows = _exact_batch(6)
    fake = FakeClient(rows)
    clients = {"stream": None, "pro": fake}
    cache = {}
    slept = []
    real_sleep = sr.time.sleep
    sr.time.sleep = lambda s: slept.append(s)
    try:
        pol = base_pol(bp_lane="pro", bp_throttle=0.5)
        sr.plan(entries, policy=pol, clients=clients, cache=cache)
        n1 = fake.n_calls()
        check("cold run sleeps between entries",
              slept == [0.5] * 5, str(slept))
        slept.clear()
        doc2 = sr.plan(entries, policy=pol, clients=clients, cache=cache)
        check("calls frozen", fake.n_calls() == n1,
              "%d → %d" % (n1, fake.n_calls()))
        check("cache-hit run: no sleeps", slept == [], str(slept))
        check("rows still planned",
              sum(1 for x in rows_of(doc2) if x["source"] == "BP-FLAC") == 6)
        # lane switch: bp_match keys carry no lane, so the router nests per
        # lane pref — a different pref must re-search, not reuse other rows
        doc3 = sr.plan(entries, policy=base_pol(bp_lane="auto",
                                                bp_throttle=0.5),
                       clients=clients, cache=cache)
        check("lane switch re-searches", fake.n_calls() > n1,
              "%d → %d" % (n1, fake.n_calls()))
        check("nested cache keys", set(cache.keys()) == {"lane:pro", "lane:auto"},
              str(sorted(cache.keys())))
    finally:
        sr.time.sleep = real_sleep


def t10_json_roundtrip():
    print("T10 plan JSON round-trip")
    entries, rows = _exact_batch(4)
    fake = FakeClient(rows)
    clients = {"stream": None, "pro": fake}
    doc = sr.plan({"playlist": {"title": "RT - Test Set", "url": "u"},
                   "entries": entries},
                  policy=base_pol(bp_lane="pro"), clients=clients, cache={})
    txt = json.dumps(doc, ensure_ascii=False)
    back = json.loads(txt)
    check("summary equal", back["summary"] == doc["summary"])
    check("rows equal", len(back["rows"]) == len(doc["rows"]))
    check("chosen_variant serialises",
          back["rows"][0]["chosen_variant"]["id"]
          == doc["rows"][0]["chosen_variant"]["id"])


def t11_drm_titleless():
    print("T11 DRM/titleless entries → SC, sc_yt_expected")
    rows = [prow("9", "Something", "Somebody", "4:00")]
    fake = FakeClient(rows)
    clients = {"stream": None, "pro": fake}
    entries = [ent("Nobody - Nothing"),
               {"url": "https://api-v2.soundcloud.com/tracks/123", "id": "123",
                "title": None, "duration": None, "drm": True},
               {"url": "https://api-v2.soundcloud.com/tracks/124", "id": "124",
                "title": None, "duration": None, "drm": True}]
    # rev-4.1: a NONE row needs the SC opt-in to land on SC (else SKIP) —
    # the control entry proves the derivation; DRM rows skip the search.
    doc = sr.plan(entries, policy=base_pol(bp_lane="pro",
                                           bp_overflow=["sc"]),
                  clients=clients, cache={})
    r = rows_of(doc)
    check("e1 SC (no bp match)", r[0]["source"] == "SC"
          and r[0]["tier"] == "NONE")
    check("drm rows SC", r[1]["source"] == "SC" and r[2]["source"] == "SC")
    check("yt expected 2", sum(1 for x in r if x["sc_yt_expected"]) == 2)
    check("summary sc_yt", doc["summary"]["sc_yt_expected"] == 2,
          json.dumps(doc["summary"]))
    check("searched 1", doc["summary"]["searched"] == 1)


def t11b_stream_misses():
    print("T11b stream lane: misses still take the SC opt-in")
    rows = [prow("9", "Something", "Somebody", "4:00")]
    fake = FakeClient(rows)
    clients = {"stream": fake, "pro": None}
    entries = [ent("Somebody - Something"), ent("Nobody - Nothing")]
    # 2.2.27 hint truth: an EXACT row on the stream lane returns early as
    # unmetered BP-FLAC (the overflow steps never run for it), but a NONE
    # row's fate keys to the SC opt-in on ANY lane — a track Beatport
    # doesn't have cannot be streamed, so the SoundCloud box still decides.
    doc = sr.plan(entries, policy=base_pol(bp_lane="stream",
                                           bp_overflow=["sc"]),
                  clients=clients, cache={})
    r = rows_of(doc)
    check("e1 BP-FLAC (stream)", r[0]["source"] == "BP-FLAC"
          and r[0]["tier"] == "EXACT",
          "%s/%s" % (r[0]["source"], r[0]["tier"]))
    check("e2 SC (no bp match)", r[1]["source"] == "SC"
          and r[1]["tier"] == "NONE")
    doc = sr.plan(entries, policy=base_pol(bp_lane="stream",
                                           bp_overflow=[]),
                  clients=clients, cache={})
    check("e2 SKIP without opt-in", rows_of(doc)[1]["source"] == "SKIP")


def t12_doc_fields():
    print("T12 plan doc fields (playlist/safe_name/policy echo)")
    entries, rows = _exact_batch(2)
    fake = FakeClient(rows)
    clients = {"stream": None, "pro": fake}
    doc = sr.plan({"playlist": {"title": 'LVGA: HARD/TECHNO? "V2"',
                                "url": "https://x"},
                   "entries": entries},
                  policy=base_pol(bp_lane="pro", subfolder="flat"),
                  clients=clients, cache={})
    check("playlist name safe",
          doc["output"]["playlist_name"] == "LVGA HARD TECHNO V2",
          doc["output"]["playlist_name"])
    check("hint", doc["output"]["hint"] == "<save-to>\\LVGA HARD TECHNO V2",
          doc["output"]["hint"])
    check("subfolder flat", doc["policy"]["subfolder"] == "flat")
    check("policy echo lane", doc["policy"]["bp_lane"] == "pro")
    check("generated", bool(doc["generated"]))


def t13_dead_lane2():
    print("T13 dead lane-2 token → auto falls back to metered lane 1")
    entries, rows = _exact_batch(3)
    fake = FakeClient(rows)
    clients = {"stream": None, "pro": fake}       # stream client None
    doc = sr.plan(entries, policy=base_pol(bp_lane="auto"),
                  clients=clients, cache={})
    r = rows_of(doc)
    check("lane pro", all(x["lane"] == "pro" for x in r))
    check("metered", doc["summary"]["quota_used_after"]["flac"] == 3)
    check("lanes meta", doc["lanes"] == {"stream": False, "pro": True})


def t14_policy_validation():
    print("T14 policy validation + quota merge")
    ok = True
    try:
        sr.normalize_policy({"source_mode": "nope"})
        ok = False
    except ValueError:
        pass
    check("bad source_mode raises", ok)
    # rev-4.1: overflow strings no longer raise — legacy presets map,
    # anything unknown normalizes to no steps (the strict default).
    check("legacy wait → strict",
          sr.normalize_policy({"bp_overflow": "wait"})["bp_overflow"] == [])
    check("unknown string → no steps",
          sr.normalize_policy({"bp_overflow": "magic"})["bp_overflow"] == [])
    check("list keeps steps (fixed order)",
          sr.normalize_policy({"bp_overflow": ["sc", "aac"]})["bp_overflow"]
          == ["aac", "sc"])
    pol = sr.normalize_policy({"quota_used": {"aac": 7}})
    check("quota merge keeps flac default",
          pol["quota_used"] == {"flac": 0, "aac": 7})
    pol = sr.normalize_policy({"source_mode": "bp_only"})
    check("radio bp_only ⇒ flag", pol["bp_only"] is True)
    check("safe_name empty", sr.safe_name("") == "untitled")
    check("safe_name dots", sr.safe_name("A.B.C") == "A.B.C")


def t15_edit_mismatch():
    print("T15 edit-mismatch WEAK → SC (weak_edit_sc on/off)")
    # EsDeeKid shape: SC names "[Jathew Edit]", BP's best row names
    # "Alex Dreamz Remix (Clean)" — disjoint named edits, duration near
    # (Δ27s) → WEAK + edit_mismatch. The SC opt-in mirrors the NONE branch.
    rows = [prow("42", "Prophecies", "Anderex", "3:25",
                 mix="Alex Dreamz Remix (Clean)")]
    e = ent("Anderex - Prophecies [Jathew Edit]", dur=232.0)

    def run(**kw):
        fake = FakeClient(rows)
        clients = {"stream": None, "pro": fake}
        return sr.plan([e], policy=base_pol(**kw), clients=clients,
                       cache={})

    doc = run(bp_overflow=["sc"])               # default: rule ON
    r = rows_of(doc)[0]
    check("on: source SC", r["source"] == "SC", r["source"])
    check("on: tier WEAK", r["tier"] == "WEAK")
    check("on: not pending", r["pending_confirm"] is False)
    check("on: reason labels both edits",
          "edit mismatch (SC 'Jathew' vs BP 'Alex Clean Dreamz')"
          in r["reason"], r["reason"])
    check("on: quota untouched",
          doc["summary"]["quota_used_after"]["flac"] == 0)
    check("on: sc count 1", doc["summary"]["sc"] == 1)

    doc = run(bp_overflow=["sc"], weak_edit_sc=False)   # rule OFF
    r = rows_of(doc)[0]
    check("off: pending BP-FLAC", r["source"] == "BP-FLAC"
          and r["pending_confirm"] is True,
          "%s/%s" % (r["source"], r["pending_confirm"]))
    check("off: weak_pending 1", doc["summary"]["weak_pending"] == 1)

    doc = run(bp_overflow=["sc"], source_mode="bp_only")   # rule ON, bp_only
    r = rows_of(doc)[0]
    check("bp_only on: SKIP", r["source"] == "SKIP"
          and "skipped (bp_only)" in r["reason"],
          "%s / %s" % (r["source"], r["reason"]))

    doc = run()                                 # rule ON, no SC opt-in
    r = rows_of(doc)[0]
    check("no sc opt-in: SKIP", r["source"] == "SKIP"
          and "no SoundCloud opt-in" in r["reason"],
          "%s / %s" % (r["source"], r["reason"]))


# ---------------------------------------------------------------- runner

def main():
    t01_sc_only()
    t02_bp_only_skip()
    t03_auto_weak()
    t04_overflow()
    t05_lane2_unmetered()
    t06_quota_preset()
    t07_spread()
    t08_duration_tol()
    t09_cache()
    t10_json_roundtrip()
    t11_drm_titleless()
    t11b_stream_misses()
    t12_doc_fields()
    t13_dead_lane2()
    t14_policy_validation()
    t15_edit_mismatch()
    print("=" * 66)
    if FAILS:
        print("FAILURES (%d): %s" % (len(FAILS), ", ".join(FAILS)))
        return 1
    print("ALL OFFLINE CHECKS PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())