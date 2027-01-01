"""source_router.py — F3: source policy + plan generation (headless).

The cascade's decision layer (§2/§4/§5.1 of FUSED_APP_ROADMAP.md):

    entries JSON  →  per-entry BP search (bp_match)  →  tier gate
                  →  policy (mode / lane / weak / overflow / bp_only)
                  →  plan rows {entry, source, format, tier, reason,
                     quota_cost}  +  quota-aware daily spread  →  plan JSON

Nothing here downloads — F4 wires the GUI, F5 runs the bulk. Everything is
testable without Tk or network: `plan(entries, policy)` accepts injected
`clients` (lane clients) and `cache` (the session-lifetime search cache,
idea #12 — nested per lane pref internally, since bp_match cache keys carry
no lane), so the whole policy matrix runs on fixture rows.

Policy knobs (§5.2; defaults only the starting state — R4-2):

    source_mode   auto | bp_first | sc_only | bp_only   (default auto;
                  bp_first is a legacy alias — its routing is identical to
                  auto; the GUI's two top radios map Beatport → auto
                  (bp_only when "Skip no-match" is on) and SoundCloud →
                  sc_only)
    bp_lane       auto | stream | pro                   (default auto)
    auto_weak     bool — confirm WEAK matches without preview (default False)
    duration_tol  seconds for the ±gate (default 10.0 = bp_match.DUR_OK)
    bp_throttle   seconds slept between entries (default 0.5; the engines
                  throttle ~0.4-0.5 s internally between requests)
    bp_only       bool — NONE / unconfirmed-WEAK entries SKIP instead of
                  falling back to SC (§4.2 R2-3; same policy as the
                  source-mode radio's "Beatport only" option, two surfaces)
    bp_overflow   list of opt-in steps — "aac" and/or "sc" (default []:
                  nothing checked, the default state — the 10 FLACs
                  download and the rest skips, returning next run).
                  rev-4.1 replaced the four rev-3 presets (flac/aac/sc/
                  wait); legacy strings migrate — flac/wait → [],
                  aac → ["aac"], sc → ["sc"] — and lists pass through
                  with unknown members dropped. Resolution after the
                  FLAC quota: "aac" first (its own 50/day allowance),
                  then "sc", then SKIP; no-match rows skip unless "sc"
                  is in the list (the GUI greys its toggle out then).
                  Empty list = strict: rows carry strict=True so the
                  engine never downgrades a refused FLAC either.
    subfolder     playlist | flat — per-playlist subfolder is the decided
                  default (Q8/R2-2); flat stays available
    quota_flac_limit / quota_aac_limit   lane-1 meter (10 FLAC/24h, 50
                  AAC/day); lane 2 is unmetered (§4.1)
    quota_used    {"flac": n, "aac": n} — local counting fallback while
                  unsigned; the real meter (PRO signup) feeds the same keys
    weak_edit_sc  bool (default True) — the edit-mismatch rule: a WEAK row
                  whose best BP candidate names a DIFFERENT edit than the
                  SC title ("[Jathew Edit]" vs "Alex Dreamz Remix") is a
                  different recording, not a close variant — route it to
                  SC instead of proposing BP (SKIP under bp_only / no SC
                  opt-in, like a no-match). Off: WEAK behaves as before
                  (preview-confirm / auto_weak). Fires on the --auto path
                  too: an edit mismatch is structural, not a confidence
                  question.

Lane/quota model (§4.1-4.2): a row whose chosen variant came from lane
"stream" is unmetered (lane 2, no documented cap); a row served by lane
"pro" consumes the lane-1 quota and obeys the overflow policy. Auto prefers
lane 2 whenever a valid token exists (bp_match.resolve_lanes).

WEAK handling (§3.4, §5.2): without `auto`/`auto_weak`, WEAK rows are
plan-preview rows — `pending_confirm: true` with the proposed source and a
NON-consuming quota proposal; the F4 preview confirms (or drops to SC) and
re-routes. With `--auto` (headless) they confirm immediately and consume
quota like any BP row ("WEAK matches count against the same quota when
confirmed", §4.2). Precedence: the edit-mismatch rule (`weak_edit_sc`)
fires FIRST — a WEAK row with a named-edit conflict becomes the SC path
(skip under bp_only / no SC opt-in) before auto/preview ever sees it.

CLI (§5.1):

    python source_router.py --plan entries.json --out plan.json \
        [--policy policy.json] [--auto] [--lane auto|stream|pro] \
        [--source-mode ...] [--bp-only] [--auto-weak] \
        [--no-weak-edit-sc] [--overflow flac|aac|sc|wait] \
        [--throttle 0.5] [--dur-tol 10] [--quota-flac-used N] \
        [--quota-aac-used N] [--limit N] [--quiet]

entries.json: a bare list of entries, or {"playlist": {...}, "entries": [...]}.
Entry keys: url (required), title, duration (seconds or "M:SS"), author,
artist, isrc, bpm, drm (bool|None — download-time truth, plan-time hint).

R5: F3 creates new files only — this module + test_source_router.py next to
the copy; scratch plan JSONs live in _probe\\. The .pyw is not touched until
F4. Engine edits stay out (bp_match is imported, never modified; duration_tol
is applied by setting bp_match.DUR_OK at plan time, which the gate reads at
call time).
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
import threading
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor

import bp_match as bm

ENGINE_VERSION = "0.1.0"

SOURCE_MODES = ("auto", "bp_first", "sc_only", "bp_only")
OVERFLOWS = ("flac", "aac", "sc", "wait")     # rev-3 presets: CLI + migration
OVERFLOW_STEPS = ("aac", "sc")                # rev-4.1 opt-in steps
# rev-4.1 migration (preview §6): legacy preset strings → step lists.
LEGACY_OVERFLOW = {"flac": [], "aac": ["aac"], "sc": ["sc"], "wait": []}
SUBFOLDERS = ("playlist", "flat")

DEFAULTS = {
    "source_mode": "auto",
    "bp_lane": "auto",
    "auto_weak": False,
    "weak_edit_sc": True,                      # rev-4.2: edit-mismatch → SC
    "duration_tol": 10.0,
    "bp_throttle": 0.5,
    "bp_only": False,
    "bp_overflow": [],                        # rev-4.1: nothing checked
    "subfolder": "playlist",
    "quota_flac_limit": 10,
    "quota_aac_limit": 50,
    "quota_used": {"flac": 0, "aac": 0},
}

_UNSAFE = re.compile(r'[<>:"/\\|?*\x00-\x1f]')

try:                                     # the engine's own, field-tested one
    import beatport_engine as _be

    def safe_name(s, limit=180):
        return _be.safe_name(s, limit)
except ImportError:                      # standalone fallback, same semantics
    def safe_name(s, limit=180):
        s = _UNSAFE.sub(" ", str(s or ""))
        s = re.sub(r"\s+", " ", s).strip(" .")
        return s[:limit] or "untitled"


def default_policy():
    return json.loads(json.dumps(DEFAULTS))          # deep copy


def normalize_steps(raw):
    """rev-4.1 opt-in step list (preview §6 migration): the four rev-3
    preset strings map to lists (flac/wait → [], aac → ["aac"],
    sc → ["sc"]); lists pass through with unknown members (incl. a stray
    "wait") dropped — order is irrelevant, resolution is fixed
    aac → sc; anything else → [] (nothing checked = the default state)."""
    if isinstance(raw, str):
        return list(LEGACY_OVERFLOW.get(raw, []))
    if isinstance(raw, list):
        return [s for s in OVERFLOW_STEPS if s in raw]
    return []


def normalize_policy(policy=None):
    """Defaults ← policy-file/CLI overrides; validate the enums. Unknown
    keys are kept (future knobs must not crash older routers)."""
    pol = default_policy()
    for k, v in (policy or {}).items():
        pol[k] = v
    if pol["source_mode"] not in SOURCE_MODES:
        raise ValueError("source_mode %r not in %s"
                         % (pol["source_mode"], SOURCE_MODES))
    if pol["bp_lane"] not in bm.LANE_PREFS:
        raise ValueError("bp_lane %r not in %s" % (pol["bp_lane"], bm.LANE_PREFS))
    pol["bp_overflow"] = normalize_steps(pol["bp_overflow"])
    if pol["subfolder"] not in SUBFOLDERS:
        raise ValueError("subfolder %r not in %s"
                         % (pol["subfolder"], SUBFOLDERS))
    pol["duration_tol"] = float(pol["duration_tol"])
    pol["bp_throttle"] = float(pol["bp_throttle"])
    pol["auto_weak"] = bool(pol["auto_weak"])
    pol["weak_edit_sc"] = bool(pol["weak_edit_sc"])
    pol["bp_only"] = bool(pol["bp_only"]) or pol["source_mode"] == "bp_only"
    qu = dict(DEFAULTS["quota_used"])
    qu.update(pol.get("quota_used") or {})
    pol["quota_used"] = {"flac": int(qu["flac"]), "aac": int(qu["aac"])}
    pol["quota_flac_limit"] = int(pol["quota_flac_limit"])
    pol["quota_aac_limit"] = int(pol["quota_aac_limit"])
    # Derived strictness (preview §4): nothing but FLAC/skip can land when
    # both opt-in steps are absent — a strict row pins the engine chain to
    # [FLAC], so a refused FLAC fails retryable instead of downgrading.
    pol["strict"] = not pol["bp_overflow"]
    return pol


def _split_entries(payload):
    """(entries, playlist|None) from a list, or {"playlist":..,"entries":..}."""
    if isinstance(payload, dict):
        ents = payload.get("entries")
        if not isinstance(ents, list):
            raise ValueError("entries payload dict needs an 'entries' list")
        return ents, payload.get("playlist")
    if isinstance(payload, list):
        return payload, None
    raise ValueError("entries payload: list or object with 'entries'")


def _sc_row(idx, entry, reason, pol, day=1, drm_yt=None):
    """A SoundCloud-path row (source SC, format best-available §4.2)."""
    if drm_yt is None:
        drm_yt = bool(entry.get("drm"))
    return {"idx": idx, "entry": entry, "source": "SC", "format": "best",
            "tier": "", "reason": reason, "quota_cost": {"flac": 0, "aac": 0},
            "lane": None, "query": None, "n_candidates": 0,
            "chosen_variant": None, "gates": None, "day": day,
            "pending_confirm": False, "sc_yt_expected": drm_yt}


def _route_bp(idx, entry, res, pol, quota, state, consume):
    """Decide a confirmed BP row's source/format/quota/day.

    `res` is the match_bp result (tier EXACT/STRONG or confirmed WEAK).
    `state` holds the wait-day overflow counters (dormant since rev-4.1 —
    nothing emits WAIT; kept for the meta report); `consume` False (pending-WEAK
    proposals) computes the quota impact WITHOUT consuming it — the F4
    confirm path re-routes with consume=True.
    Returns the row dict (source/format/day/quota_cost/reason filled)."""
    lane = res.get("lane")
    cv = res.get("chosen_variant") or {}
    row = {"idx": idx, "entry": entry, "source": None, "format": None,
           "tier": res.get("tier"), "reason": res.get("reason", ""),
           "quota_cost": {"flac": 0, "aac": 0}, "lane": lane,
           "query": res.get("query"), "n_candidates": res.get("n_candidates"),
           "chosen_variant": cv, "gates": res.get("gates"), "day": 1,
           "pending_confirm": False, "sc_yt_expected": False,
           "strict": pol["strict"]}
    if lane != "pro":
        # Lane 2 (stream) — unmetered, FLAC (§4.1-4.2). lane None with rows
        # is impossible (search returns rows only via a lane), but degrade
        # to FLAC-unmetered rather than crash.
        row["source"], row["format"] = "BP-FLAC", "flac"
        return row
    # Lane 1 (PRO demo) — metered.
    flac_left = pol["quota_flac_limit"] - quota["flac"]
    if flac_left > 0:
        row["source"], row["format"] = "BP-FLAC", "flac"
        if consume:
            quota["flac"] += 1
        row["quota_cost"] = {"flac": 1, "aac": 0}
        return row
    # FLAC quota full → overflow resolution (rev-4.1, preview §4): the
    # opt-in list resolves "aac" first (its own 50/day allowance), then
    # "sc", then SKIP. Nothing emits WAIT anymore — skipped rows return on
    # the next run (plans rebuild every run, so a skipped row re-routes
    # with fresh quota then).
    steps = pol["bp_overflow"]
    if "aac" in steps:
        aac_left = pol["quota_aac_limit"] - quota["aac"]
        if aac_left > 0:
            row["source"], row["format"] = "BP-AAC", "aac"
            row["quota_cost"] = {"flac": 0, "aac": 1}
            if consume:
                quota["aac"] += 1
            row["reason"] += "; FLAC quota full → Beatport AAC 256"
            return row
        row["reason"] += "; FLAC+AAC quotas full"
    if "sc" in steps:
        row["source"], row["format"] = "SC", "best"
        row["reason"] += " → SoundCloud"
        return row
    row["source"], row["format"] = "SKIP", "flac"
    row["reason"] += " → skipped (returns next window)"
    return row


# --------------------------------------------------------------------------
# 2.2.8 — the parallel search pre-fill (fan-out)
# --------------------------------------------------------------------------

class _RateBucket:
    """Globally spaced request starts.

    The serial path sleeps bp_throttle between ENTRIES; the bucket spaces
    REQUESTS — which is the resource Beatport actually rate-limits — so a
    small pool of workers can overlap latency without stacking calls. One
    lock hands out the next start slot; callers sleep outside the lock so
    the wait overlaps real work. The engines' own module-global throttle
    stays as a harmless second guard underneath."""

    def __init__(self, spacing):
        self.spacing = max(0.0, float(spacing or 0.0))
        self._lock = threading.Lock()
        self._next = 0.0

    def wait(self):
        with self._lock:
            now = time.monotonic()
            start = max(now, self._next)
            self._next = start + self.spacing
        delay = start - now
        if delay > 0:
            time.sleep(delay)


def _prefill_searches(entries, pol, lanes, sub_cache, log, workers):
    """Phase A: run search_candidates for every not-yet-cached, searchable
    entry across a small thread pool under one rate bucket, so the serial
    loop in plan_rows finds every key in the cache — zero API calls, zero
    sleeps — and the gate/quota/order stay byte-identical to serial.

    Entries dedupe by cache key first (a playlist with the same track twice
    searches once — the serial path's first-wins behaviour). A key whose
    search raises unexpectedly stays UNCACHED on purpose: the serial loop
    below then searches it the old way, so a pre-fill failure degrades to
    the serial answer, never to a missing one."""
    spacing = float(pol.get("bp_throttle") or 0.0)
    bucket = _RateBucket(spacing)
    want, seen = [], set()
    for entry in entries:
        if not (entry.get("title") or "").strip():
            continue
        if pol["source_mode"] == "sc_only":
            continue
        try:
            key = bm.cache_key(entry)
        except Exception:                                        # noqa: BLE001
            continue
        if key in sub_cache or key in seen:
            continue
        seen.add(key)
        want.append((key, entry))
    skipped = len(entries) - len(want)
    if log:
        log("router prefill: %d searches on %d workers (spacing %.2fs, "
            "%d cached/skipped)" % (len(want), workers, spacing, skipped))
    if not want:
        return

    # 2.3.10: live progress - the pool used to run silent for the whole
    # pre-fill (~30s on a cold playlist) and the log only spoke again when
    # the serial loop's cache-hit burst landed after it, so "where are we
    # in the planning" had no answer while the searches actually ran.
    # log() is a queue put - thread-safe from the pool workers.
    total = len(want)
    every = max(1, total // 12)
    done = [0]
    lock = threading.Lock()
    t0 = time.time()

    def _one(pair):
        _key, entry = pair
        try:
            bm.search_candidates(entry, lane=pol["bp_lane"], clients=lanes,
                                 cache=sub_cache, log=log, bucket=bucket)
        except Exception:                                        # noqa: BLE001
            # search_candidates catches lane errors internally; this only
            # fires on an unexpected failure — leave the key uncached and
            # the serial loop searches it the old way.
            pass
        with lock:
            done[0] += 1
            n = done[0]
        if log and (n % every == 0 or n == total):
            log("prefill: %d/%d searches done (%d%%, %.0fs elapsed)"
                % (n, total, n * 100 // total, time.time() - t0))

    with ThreadPoolExecutor(max_workers=max(2, int(workers))) as pool:
        list(pool.map(_one, want))
    if log:
        log("prefill: %d searches done in %.1fs" % (total, time.time() - t0))


def plan_rows(entries, policy=None, clients=None, cache=None, log=None,
              auto=False, workers=1):
    """§5.1 surface: plan rows for one entry list.

    `cache` is the caller-owned session cache (idea #12). bp_match keys it
    on (credit, title) WITHOUT the lane, and a cached (used, rows) pair is
    lane-specific — so the router nests the caller's dict per lane pref
    ({"lane:auto": {...}, "lane:pro": {...}}): re-plans and variant rows
    cost zero API calls, while switching lane pref re-searches instead of
    serving another lane's rows under this lane's metering label.

    `workers` (2.2.8): >1 runs the search pre-fill across a thread pool
    before the serial decision loop — same rows, same quota order, just
    the Beatport waiting overlapped. Default 1 = the original serial path.

    Returns (rows, meta) — meta carries the lane availability, quota state,
    day counters and search tally the plan document reports."""
    pol = normalize_policy(policy)
    bm.DUR_OK = pol["duration_tol"]          # gate reads it at call time
    lanes = clients if clients is not None else bm.resolve_lanes(
        pol["bp_lane"], log=log)
    if cache is None:
        cache = {}
    sub_cache = cache.setdefault("lane:" + pol["bp_lane"], {})

    # --- Phase A (2.2.8): parallel search pre-fill -------------------------
    # workers > 1: every searchable entry's search runs across a small pool
    # under one rate bucket BEFORE the serial loop, so the loop below hits
    # the cache for every key — zero API calls, zero sleeps — and the
    # gate/quota/order stay identical to the serial path. workers <= 1: the
    # original serial search+route loop, unchanged.
    if workers and int(workers) > 1:
        _prefill_searches(entries, pol, lanes, sub_cache, log, int(workers))

    quota = dict(pol["quota_used"])
    state = {"flac_over": 0, "aac_over": 0}
    searched = 0
    rows = []
    n = len(entries)
    for i, entry in enumerate(entries):
        if not isinstance(entry, dict):
            entry = {"title": str(entry)}
        idx = entry.get("idx") or ("%03d" % (i + 1))
        title = (entry.get("title") or "").strip()
        # --- throttle between searched entries (engines also self-throttle;
        # cache-hit entries cost no API call, so they don't sleep)
        will_search = bool(title) and pol["source_mode"] != "sc_only"
        if (i and will_search and pol["bp_throttle"] > 0
                and bm.cache_key(entry) not in sub_cache):
            time.sleep(pol["bp_throttle"])
        # --- sc_only / titleless entries never search
        if not will_search:
            reason = ("source_mode=sc_only" if pol["source_mode"] == "sc_only"
                      else "no title to search (DRM/unresolved at extraction)")
            rows.append(_sc_row(idx, entry, reason, pol))
            continue
        searched += 1
        res = bm.match_bp(entry, lane=pol["bp_lane"], clients=lanes,
                          cache=sub_cache, log=log)
        tier = res.get("tier", "NONE")
        if log:
            log("router [%d/%d] %s → %s (%s)" % (
                i + 1, n, title[:48], tier, (res.get("lane") or "-")))
        if tier in ("EXACT", "STRONG"):
            rows.append(_route_bp(idx, entry, res, pol, quota, state,
                                  consume=True))
            continue
        if tier == "WEAK":
            # Edit-mismatch rule (weak_edit_sc): the SC title names an edit,
            # the best BP row names a different one — a different recording,
            # not a close variant. The SC file IS the right edit: route it
            # to SC (SKIP under bp_only / no SC opt-in, the same derivation
            # as a no-match) instead of proposing BP.
            if pol["weak_edit_sc"] and res.get("edit_mismatch"):
                g = res.get("gates") or {}
                why = "edit mismatch (SC '%s' vs BP '%s')" % (
                    g.get("edit_sc") or "?", g.get("edit_bp") or "?")
                if pol["bp_only"] or "sc" not in pol["bp_overflow"]:
                    row = _sc_row(idx, entry,
                                  "%s → skipped (%s)" % (
                                      why, "bp_only" if pol["bp_only"]
                                      else "no SoundCloud opt-in"), pol)
                    row["source"] = "SKIP"
                    row["sc_yt_expected"] = False
                else:
                    row = _sc_row(idx, entry,
                                  "%s → SoundCloud" % why, pol)
                row["tier"] = "WEAK"
                rows.append(row)
                continue
            if auto or pol["auto_weak"]:
                rows.append(_route_bp(idx, entry, res, pol, quota, state,
                                      consume=True))
                continue
            # pending preview-confirm: propose, don't consume (§3.4, §5.2)
            row = _route_bp(idx, entry, res, pol, quota, state, consume=False)
            row["pending_confirm"] = True
            row["reason"] += "; WEAK → plan-preview confirm"
            rows.append(row)
            continue
        # NONE — searched, nothing convincing (§3.4). rev-4.1: the no-match
        # skip keys to the SoundCloud opt-in — without it nothing else
        # could take a miss, so misses skip regardless of the toggle (the
        # GUI greys the toggle out checked then, preview §2).
        skip_none = pol["bp_only"] or "sc" not in pol["bp_overflow"]
        if skip_none:
            row = _sc_row(idx, entry, "no BP match → skipped (%s)"
                          % ("bp_only" if pol["bp_only"]
                             else "no SoundCloud opt-in"), pol)
            row["source"] = "SKIP"
            row["sc_yt_expected"] = False
        else:
            row = _sc_row(idx, entry, "no BP match → SoundCloud", pol)
        row["tier"] = "NONE"
        rows.append(row)
    meta = {"lanes": {"stream": lanes.get("stream") is not None,
                      "pro": lanes.get("pro") is not None},
            "quota_used": quota, "searched": searched,
            "flac_over": state["flac_over"], "aac_over": state["aac_over"]}
    return rows, meta


def _summarize(rows):
    """§4.2 planner report: N BP-FLAC, M SC, K SC→YT, J no-match + spread."""
    c = Counter()
    days = {}
    for r in rows:
        src = r["source"]
        if src == "SC":
            c["sc"] += 1
            if r.get("sc_yt_expected"):
                c["sc_yt_expected"] += 1
        elif src == "SKIP":
            c["skipped"] += 1
        elif src == "WAIT":
            c["wait"] += 1
        elif src == "BP-FLAC":
            c["bp_flac"] += 1
        elif src == "BP-AAC":
            c["bp_aac"] += 1
        if r.get("tier") == "WEAK" and r.get("pending_confirm"):
            c["weak_pending"] += 1
            if src == "BP-FLAC":
                c["bp_flac_pending"] += 1
            elif src == "BP-AAC":
                c["bp_aac_pending"] += 1
        if r.get("tier") == "NONE":
            c["no_match"] += 1
        d = days.setdefault(r.get("day", 1), Counter())
        d[src] += 1
    return c, days


def _spread_lines(days):
    lines = []
    for day in sorted(days):
        d = days[day]
        bits = ["%d %s" % (d[s], s) for s in
                ("BP-FLAC", "BP-AAC", "SC", "SKIP", "WAIT") if d[s]]
        lines.append("day %d: %s" % (day, ", ".join(bits) or "-"))
    return lines


def plan(entries, policy=None, clients=None, cache=None, log=None,
         auto=False):
    """Full plan document (§5.1). Accepts a bare entry list or a
    {"playlist":..,"entries":..} payload."""
    if isinstance(entries, dict):
        entries, playlist = _split_entries(entries)
    else:
        playlist = None
    rows, meta = plan_rows(entries, policy=policy, clients=clients,
                           cache=cache, log=log, auto=auto)
    counts, days = _summarize(rows)
    pol = normalize_policy(policy)
    doc = {
        "generated": time.strftime("%Y-%m-%dT%H:%M:%S"),
        "engine_version": ENGINE_VERSION,
        "playlist": playlist,
        "policy": {k: pol[k] for k in
                   ("source_mode", "bp_lane", "auto_weak", "weak_edit_sc",
                    "duration_tol", "bp_throttle", "bp_only", "bp_overflow",
                    "strict", "subfolder", "quota_flac_limit",
                    "quota_aac_limit", "quota_used")},
        "lanes": meta["lanes"],
        "output": {"subfolder": pol["subfolder"],
                   "playlist_name": safe_name((playlist or {}).get("title")),
                   "hint": ("<save-to>\\%s" % safe_name(
                       (playlist or {}).get("title"))) if playlist
                   else "<save-to> (non-playlist: direct, R2-8)"},
        "summary": {"total": len(rows), "searched": meta["searched"],
                    "bp_flac": counts["bp_flac"], "bp_aac": counts["bp_aac"],
                    "bp_flac_pending": counts["bp_flac_pending"],
                    "bp_aac_pending": counts["bp_aac_pending"],
                    "sc": counts["sc"], "sc_yt_expected": counts["sc_yt_expected"],
                    "no_match": counts["no_match"],
                    "skipped": counts["skipped"],
                    "weak_pending": counts["weak_pending"],
                    "wait": counts["wait"],
                    "quota_used_after": meta["quota_used"]},
        "spread": _spread_lines(days),
        "rows": rows,
    }
    return doc


def _print_summary(doc, quiet):
    s = doc["summary"]
    if quiet:
        return
    print("-" * 66)
    print("plan: %d entries (%d searched)  lanes: stream=%s pro=%s" % (
        s["total"], s["searched"], doc["lanes"]["stream"], doc["lanes"]["pro"]))
    print("  BP-FLAC %d   BP-AAC %d   SC %d (SC→YT expected %d)" % (
        s["bp_flac"], s["bp_aac"], s["sc"], s["sc_yt_expected"]))
    if s["weak_pending"]:
        print("    of which pending WEAK confirm: FLAC %d  AAC %d" % (
            s["bp_flac_pending"], s["bp_aac_pending"]))
    print("  no-match %d   skipped %d   weak-pending %d   wait %d" % (
        s["no_match"], s["skipped"], s["weak_pending"], s["wait"]))
    if s["skipped"]:
        # Derived note (preview §4): the old day-spread's useful half —
        # how many windows the skipped rows need at the FLAC allowance.
        lim = max(1, int(doc["policy"].get("quota_flac_limit") or 10))
        wins = -(-s["skipped"] // lim)
        print("    %d skipped ≈ %d more window%s at %d FLAC/day — "
              "skipped rows return on the next run" % (
                  s["skipped"], wins, "" if wins == 1 else "s", lim))
    print("  quota after: FLAC %d/%d  AAC %d/%d" % (
        s["quota_used_after"]["flac"], doc["policy"]["quota_flac_limit"],
        s["quota_used_after"]["aac"], doc["policy"]["quota_aac_limit"]))
    for line in doc["spread"]:
        print("  " + line)


def main(argv=None):
    ap = argparse.ArgumentParser(
        description="Source router — entries JSON → plan JSON (F3)")
    ap.add_argument("--plan", required=True, help="entries JSON path")
    ap.add_argument("--out", required=True, help="plan JSON output path")
    ap.add_argument("--policy", help="policy JSON overrides file")
    ap.add_argument("--auto", action="store_true",
                    help="headless: confirm WEAK matches (no preview)")
    ap.add_argument("--lane", choices=bm.LANE_PREFS, help="bp_lane override")
    ap.add_argument("--source-mode", choices=SOURCE_MODES)
    ap.add_argument("--bp-only", action="store_true")
    ap.add_argument("--auto-weak", action="store_true")
    ap.add_argument("--no-weak-edit-sc", action="store_true",
                    help="keep edit-mismatch WEAK rows as BP proposals")
    ap.add_argument("--overflow", choices=OVERFLOWS)
    ap.add_argument("--throttle", type=float)
    ap.add_argument("--dur-tol", type=float)
    ap.add_argument("--quota-flac-used", type=int)
    ap.add_argument("--quota-aac-used", type=int)
    ap.add_argument("--limit", type=int, help="plan only the first N entries")
    ap.add_argument("--quiet", action="store_true")
    args = ap.parse_args(argv)

    payload = json.loads(open(args.plan, encoding="utf-8").read())
    pol_file = {}
    if args.policy:
        pol_file = json.loads(open(args.policy, encoding="utf-8").read())
    # CLI overrides the policy file
    for key, val in (("source_mode", args.source_mode), ("bp_lane", args.lane),
                     ("bp_overflow", args.overflow),
                     ("bp_throttle", args.throttle),
                     ("duration_tol", args.dur_tol)):
        if val is not None:
            pol_file[key] = val
    if args.bp_only:
        pol_file["bp_only"] = True
    if args.auto_weak:
        pol_file["auto_weak"] = True
    if args.no_weak_edit_sc:
        pol_file["weak_edit_sc"] = False
    qu = dict(pol_file.get("quota_used") or {})
    if args.quota_flac_used is not None:
        qu["flac"] = args.quota_flac_used
    if args.quota_aac_used is not None:
        qu["aac"] = args.quota_aac_used
    if qu:
        pol_file["quota_used"] = qu

    ents, playlist = _split_entries(payload)
    if args.limit:
        ents = ents[:args.limit]
        payload = ents if playlist is None else \
            {"playlist": playlist, "entries": ents}

    log = None if args.quiet else (lambda m: print(m))
    t0 = time.time()
    doc = plan(payload, policy=pol_file, log=log, auto=args.auto)
    doc["elapsed_s"] = round(time.time() - t0, 1)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(doc, f, indent=2, ensure_ascii=False)
    _print_summary(doc, args.quiet)
    print("wrote %s (%.1fs)" % (args.out, doc["elapsed_s"]))
    return 0


if __name__ == "__main__":
    sys.exit(main())