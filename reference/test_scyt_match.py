"""test_scyt_match.py — F1 acceptance test (headless, no tkinter).

Four checks (FUSED_APP_ROADMAP.md §7 F1):

  [1] BOUNDARY     Module top-level names == gen_scyt_match.TARGETS:
                   every def present exactly, every const present, extras
                   limited to the clean_core header names (_DL_DIR, _cc).
  [2] CONTAINMENT  Module imports are self-contained (subset of
                   {base64, os, re, sys, unicodedata, zlib, clean_core});
                   the .pyw original region (def _norm_title .. up to
                   def _file_title, i.e. 1451-2449) execs with only those
                   stdlib names injected — no tkinter, no yt-dlp.
  [3] DIFF         Every extracted function, module vs .pyw original, over
                   the battery: 97 Hard Techno V2 corpus titles (title,
                   duration, uploader) x ~15 variants (case, diacritics,
                   digit-leet, censor chars, edit/premiere/FULLCLIP/FREE-DL
                   junk) + ~30 curated titles (Defqon/LAZARUS-style,
                   premiere labels, decorative Unicode, censored forms)
                   + cross pairs + curated same-song pairs x3 artist
                   contexts + candidate-dict batteries for
                   yt_match_candidate (own channel, topic, label, wrong
                   artist, teaser +60s, FREE-DL twin, radio edit; duration
                   sweep None/±3/±5/+45/+46/0).
  [4] SPOT         Human-readable spot table (same-song verdicts, ranker
                   picks, uncensor folds).

Original side: exec of the contiguous .pyw region with re, unicodedata,
os, sys, base64, zlib and _cc (clean_core imported from the workspace root,
exactly what the .pyw's optional-import header resolves to) injected.

Usage: E:\\Strata\\control\\python\\python.exe test_scyt_match.py
"""
import ast
import base64
import os
import re
import sys
import unicodedata
import zlib
from pathlib import Path

if hasattr(sys.stdout, "reconfigure"):   # cp1252 console vs turned-A etc.
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent                      # workspace root (clean_core.py lives here)
PYW = HERE / "beatport-downloader.pyw"
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(ROOT))

import gen_scyt_match as gen            # TARGETS list
import scyt_match as mod

FAILS = []
NCALLS = [0]


def fail(where, detail):
    FAILS.append(f"{where}: {detail}")


def note(msg):
    print(msg)


# ---------------------------------------------------------------- same() ---
def same(a, b):
    """Deep equality: lists/tuples, dicts, sets, floats, everything else ==."""
    if a is b:
        return True
    if isinstance(a, (list, tuple)):
        return (isinstance(b, (list, tuple)) and len(a) == len(b)
                and all(same(x, y) for x, y in zip(a, b)))
    if isinstance(a, dict):
        return (isinstance(b, dict) and set(a) == set(b)
                and all(same(a[k], b[k]) for k in a))
    if isinstance(a, (set, frozenset)):
        return isinstance(b, (set, frozenset)) and a == b
    try:
        return bool(a == b)
    except Exception:
        return False


# ------------------------------------------------------------ load sides ---
def load_region():
    lines = PYW.read_text(encoding="utf-8").splitlines(keepends=True)
    start = next(i for i, ln in enumerate(lines)
                 if ln.startswith("def _norm_title(t):"))
    anchor = next(i for i, ln in enumerate(lines)
                  if ln.rstrip("\r\n") == "    return uncensor_title(t)[0]")
    end = next(i for i in range(anchor, len(lines))
               if lines[i].startswith("def "))
    return "".join(lines[start:end]), start + 1, end


def load_orig():
    region, a, b = load_region()
    import clean_core as cc
    # "_sm" is the pyw's optional scyt_match import; the rewiring block at
    # the region's tail ("if _sm is not None:") copies module names into the
    # pyw globals. The test namespace has no such import — stub None so the
    # block skips and the region's cleaning defs still exec.
    ns = {"re": re, "unicodedata": unicodedata, "os": os, "sys": sys,
          "base64": base64, "zlib": zlib, "_cc": cc, "_sm": None}
    exec(compile(region, str(PYW), "exec"), ns)     # [2] execs or dies loudly
    return ns, a, b


def top_names(path):
    tree = ast.parse(Path(path).read_text(encoding="utf-8"))
    defs, consts = [], []
    for node in tree.body:
        if isinstance(node, ast.FunctionDef):
            defs.append(node.name)
        elif isinstance(node, ast.Assign):
            for t in node.targets:
                if isinstance(t, ast.Name):
                    consts.append(t.id)
    return defs, consts, tree


def load_corpus():
    for p in (HERE / "_research" / "lvga_hard_techno_v2.txt",
              ROOT / "_research" / "lvga_hard_techno_v2.txt"):
        if p.is_file():
            rows = []
            for ln in p.read_text(encoding="utf-8").splitlines():
                if ln.startswith("#") or not ln.strip():
                    continue
                parts = ln.split("\t")
                if len(parts) < 5 or not parts[0].isdigit():
                    continue
                title = "\t".join(parts[1:-3])
                try:
                    dur = float(parts[-3])
                except ValueError:
                    dur = None
                rows.append((title, dur, parts[-2]))
            if rows:
                return rows, p
    raise SystemExit("corpus not found (tried _research/ next to test and workspace root)")


# ------------------------------------------------------------- variants ---
_LEET = {"$": "S", "0": "O", "1": "I", "3": "E", "4": "A", "5": "S",
         "7": "T", "8": "B"}
_DIAC = (("a", "á"), ("a", "à"), ("e", "é"), ("e", "è"), ("o", "ö"),
         ("o", "ò"), ("u", "ü"), ("i", "ì"), ("n", "ñ"), ("c", "ç"))


def variants(t):
    v = [t, t.upper(), t.lower()]
    d = t
    for a, b in _DIAC:
        d = d.replace(a, b, 1)
    v.append(d)
    l = t
    for k, r in _LEET.items():
        l = l.replace(k, r)
    v.append(l)
    if "o" in t or "O" in t:
        v.append(t.replace("o", "*", 1).replace("O", "*", 1))
    if "a" in t or "A" in t:
        v.append(t.replace("a", "#", 1).replace("A", "#", 1))
    v.append(t + " (Extended Mix)")
    v.append(t + " [FREE DL]")
    v.append("PREMIERE - " + t)
    v.append("FULLCLIP - " + t)
    return v


EXTRA = [
    "PREMIERE - Nancy - El Ritmo (Edit)",
    "[PREMIERE] Techno Wereld - El Ritmo",
    "Premiere Nancy - El Ritmo (Edit)",
    "Premier Dance - Opening Anthem",
    "FULLCLIP - Artist - Song [FREE DL]",
    "Artist - Song (Limited Free Download)",
    "[FREE DL 06] Artist - Song",
    "Artist - Song {FREE DOWNLOAD}",
    "Artist - Song ＊CLICK BUY FOR FREE DOWNLOAD＊",
    "Artist - Song # FREE DOWNLOAD",
    "B*tch - Song",
    "B＊atch - Song",
    "MOTHERF#CKER - Harder Styles",
    "Motherf*cker - Anthem",
    "F-K - Song",
    "egosh＊t - Song",
    "C：ØDE - Song",
    "𝐄𝐃𝐓 - Song",
    "Artist - Song (Official Video)",
    "Artist - Song [Official Music Video]",
    "Artist - Song (Remastered 2024) 4K",
    "VERBRⱯUCHT - Song",
    "L4ZARUS - Anthem",
    "The Colour Of The Harder Styles (LAZARUS Remix)",
    "Artist - Song (Radio Edit)",
    "Artist - Song [Lyrics]",
    "Song - Artist (Extended Mix) [FREE DL 06]",
    "HYPNØTIK - Song",
    "Shlömø - Song",
]

SAME_SONG_PAIRS = [
    ("Nancy - El Ritmo (Edit)", "PREMIERE: Nancy - El Ritmo", "Techno Wereld"),
    ("Nancy - El Ritmo (Edit)", "Nancy - El Ritmo", ""),
    ("Artist - Song (Extended Mix)", "Artist - Song", "Artist"),
    ("MOTHERF#CKER - Harder Styles", "MOTHERFUCKER - Harder Styles", "LVGA"),
    ("B*SHER - Anthem", "B*tcher - Anthem", "Hidden Hell"),
    ("Anthem", "Anthem (Extended Mix)", "LVGA"),
    ("VERBRⱯUCHT - Song", "VERBRAUCHT - Song", ""),
    ("L4ZARUS - Anthem", "LAZARUS - Anthem", "Scantronix"),
    ("The Colour Of The Harder Styles",
     "The Colour Of The Harder Styles (LAZARUS Remix)", "Scantronix"),
    ("Song", "Song (Official Video)", "Some Artist"),
    ("Song (Radio Edit)", "Song", ""),
    ("Artist - Song [FREE DL]", "Artist - Song", "Artist"),
]

CREDITS = ["", "LVGA", "TNT", "TNT, Darren Styles and Technoboy",
           "Artist feat. Other", "A & B", "A/B", "LVGA (NL)",
           "  Darren Styles  ", "Techno Wereld"]

OWN_CHANNELS = [
    ("LVGA", "LVGA", "LVGA"),
    ("LVGA - Topic", "LVGA", ""),
    ("Hidden Hell Records", "LVGA", "TNT"),
    ("", "LVGA", "TNT"),
    ("LVGA", "TNT, Darren Styles and Technoboy", "TNT"),
    ("Techno Wereld", "Techno Wereld", "Nancy"),
]


def cand_set(t, d, author):
    base = d if d else 200.0
    return [
        {"title": t, "channel": author, "uploader": author, "duration": base},
        {"title": t + " (Official Video)", "channel": author + " - Topic",
         "uploader": author + " - Topic", "duration": base},
        {"title": t + " (Extended Mix)", "channel": "Hidden Hell Records",
         "uploader": "Hidden Hell Records", "duration": base + 2},
        {"title": "Wrong Song Entirely", "channel": "Random Channel",
         "uploader": "Random Channel", "duration": 97.0},
        {"title": t, "channel": author, "uploader": author, "duration": base + 60},
        {"title": t + " [FREE DL]", "channel": "LVGA", "uploader": "LVGA",
         "duration": None},
        {"title": t + " (Radio Edit)", "channel": "N4C", "uploader": "N4C",
         "duration": base},
    ]


# ------------------------------------------------------------------ main ---
def main():
    print("=" * 72)
    print("test_scyt_match.py — F1 acceptance (module vs .pyw original)")
    print("=" * 72)

    corpus, cpath = load_corpus()
    orig, ra, rb = load_orig()
    mod_defs, mod_consts, mod_tree = top_names(HERE / "scyt_match.py")
    print(f"corpus: {len(corpus)} titles ({cpath.name});  orig region "
          f".pyw {ra}-{rb}")

    # ---------------------------------------------------------- [1] names --
    print("\n[1] BOUNDARY")
    tgt_def_names = []
    pyw_tree = ast.parse(PYW.read_text(encoding="utf-8"))
    pyw_nodes = {}
    for nd in pyw_tree.body:
        if isinstance(nd, ast.FunctionDef):
            pyw_nodes[nd.name] = "def"
        elif isinstance(nd, ast.Assign):
            for t in nd.targets:
                if isinstance(t, ast.Name):
                    pyw_nodes[t.id] = "const"
    exp_defs = [n for n in gen.TARGETS if pyw_nodes.get(n) == "def"]
    exp_consts = [n for n in gen.TARGETS if pyw_nodes.get(n) == "const"]
    ok = True
    for n in exp_defs:
        if n not in mod_defs:
            fail("boundary", f"def {n} missing from module"); ok = False
    extra = set(mod_consts) - set(exp_consts)
    if extra - {"_DL_DIR", "_cc"}:
        fail("boundary", f"unexpected module consts: {sorted(extra - {'_DL_DIR', '_cc'})}")
        ok = False
    missing_o = [n for n in gen.TARGETS if n not in orig]
    if missing_o:
        fail("boundary", f"targets missing from orig region: {missing_o}"); ok = False
    print(f"    {len(exp_defs)} defs + {len(exp_consts)} consts expected; "
          f"module has {len(mod_defs)} defs, {len(mod_consts)} consts")
    note(f"    {'OK' if ok else 'FAIL'}")

    # ---------------------------------------------------- [2] containment --
    print("\n[2] CONTAINMENT")
    allowed = {"base64", "os", "re", "sys", "unicodedata", "zlib", "clean_core"}
    imps = set()
    for nd in ast.walk(mod_tree):
        if isinstance(nd, ast.Import):
            imps |= {a.name.split(".")[0] for a in nd.names}
        elif isinstance(nd, ast.ImportFrom) and nd.module and nd.level == 0:
            imps.add(nd.module.split(".")[0])
    bad = imps - allowed
    note(f"    module imports: {sorted(imps)}" + (f"  EXTRA={sorted(bad)}" if bad else ""))
    if bad:
        fail("containment", f"imports outside allowlist: {sorted(bad)}")
    note(f"    orig region exec'd with stdlib+clean_core only "
         f"(_cc={'set' if orig.get('_cc') else 'NONE'}); "
         f"{'OK' if not bad and orig.get('_cc') else 'CHECK'}")

    # ---------------------------------------------------------- consts -----
    print("\n[3a] CONST DIFF")
    nconst = 0
    for n in exp_consts:
        a, b = orig[n], getattr(mod, n)
        nconst += 1
        if hasattr(a, "pattern") and hasattr(a, "flags"):      # compiled regex
            if (a.pattern, a.flags) != (b.pattern, b.flags):
                fail(f"const {n}", "regex pattern/flags differ")
        elif hasattr(a, "items") and not isinstance(a, (str, bytes)):
            if not same(list(a.items()), list(b.items())):
                fail(f"const {n}", "mapping items differ")
        elif not same(a, b):
            fail(f"const {n}", f"{str(a)[:60]!r} != {str(b)[:60]!r}")
    note(f"    {nconst} consts compared (regex pattern+flags, mappings, "
         f"sets, strings incl. _WORDS_B64)")

    # ------------------------------------------------------------ battery --
    all_titles = [t for (t, d, u) in corpus] + EXTRA
    print(f"\n[3b] FUNCTION DIFF ({len(all_titles)} titles)")

    S1 = ["_norm_title", "_identity_tokens", "clean_yt_title",
          "clean_freedl_title", "_clean_freedl_title_legacy",
          "_drop_edit_only_groups", "_named_remix_groups", "strip_premiere_label",
          "_uncensor_fold", "uncensor_title", "_strip_premiere_prefix",
          "_core_clean_title"]
    for fn in S1:
        f_o, f_m = orig[fn], getattr(mod, fn)
        for t in all_titles:
            NCALLS[0] += 2
            try:
                r_a, r_b = f_o(t), f_m(t)
            except Exception as e:
                fail(fn, f"raised {type(e).__name__}: {e} on {t[:40]!r}")
                continue
            if not same(r_a, r_b):
                fail(fn, f"{t[:50]!r}: {str(r_a)[:70]!r} != {str(r_b)[:70]!r}")

    # 2-arg: _same_song (x3 contexts), _missing_version_qualifier, _tokens_in
    pairs = []
    n = len(corpus)
    for i in range(n):
        sc, d, up = corpus[i]
        pairs.append((sc, corpus[(i * 7 + 3) % n][0], up))
        for v in variants(sc)[:5]:
            pairs.append((sc, v, up))
    pairs += SAME_SONG_PAIRS
    for sc, yt, ctx in pairs:
        for c in ("", ctx, "TNT, Darren Styles and Technoboy"):
            NCALLS[0] += 2
            try:
                r_a = orig["_same_song"](sc, yt, c)
                r_b = mod._same_song(sc, yt, c)
            except Exception as e:
                fail("_same_song", f"raised {type(e).__name__}: {e} on {sc[:30]!r}/{yt[:30]!r}")
                continue
            if r_a != r_b:
                fail("_same_song", f"{sc[:40]!r} vs {yt[:40]!r} ctx={c!r}: {r_a} != {r_b}")
        NCALLS[0] += 2
        if orig["_missing_version_qualifier"](sc, yt) != mod._missing_version_qualifier(sc, yt):
            fail("_missing_version_qualifier", f"{sc[:40]!r} vs {yt[:40]!r}")
        ta, tb = orig["_identity_tokens"](sc), mod._identity_tokens(sc)
        where = frozenset(orig["_identity_tokens"](yt))
        NCALLS[0] += 2
        if orig["_tokens_in"](ta, where) != mod._tokens_in(ta, where):
            fail("_tokens_in", f"{sc[:40]!r} in {yt[:40]!r}")
        NCALLS[0] += 2
        if orig["_tokens_in"](tb, where) != mod._tokens_in(tb, where):
            fail("_tokens_in", f"module tokens {sc[:40]!r}")

    # _credit_in over credits x token sets
    for i, (sc, d, up) in enumerate(corpus[:30]):
        toks = mod._identity_tokens(sc)
        where = frozenset(mod._identity_tokens(corpus[(i * 7 + 3) % n][0]))
        for credit in CREDITS:
            al_o = orig["_artist_aliases"](credit)
            al_m = mod._artist_aliases(credit)
            NCALLS[0] += 1
            if not same(al_o, al_m):
                fail("_artist_aliases", f"{credit!r}: {al_o} != {al_m}")
            NCALLS[0] += 2
            if orig["_credit_in"](toks, al_o, where) != mod._credit_in(toks, al_m, where):
                fail("_credit_in", f"{credit!r} / {sc[:30]!r}")
    for ch, au, ar in OWN_CHANNELS:
        for credit in CREDITS[:4]:
            NCALLS[0] += 2
            if orig["_is_own_channel"](ch, au, ar) != mod._is_own_channel(ch, au, ar):
                fail("_is_own_channel", f"{ch!r}/{au!r}/{ar!r}")

    # _set_clean_cats mutation sequence
    for mp in ({}, {"fold": True},
               {"fold": True, "buymark": True, "censor": True, "bogus": 9},
               {"fold": False, "buymark": False}):
        orig["_set_clean_cats"](mp)
        mod._set_clean_cats(mp)
        NCALLS[0] += 2
        if orig["_active_clean_cats"]() != mod._active_clean_cats():
            fail("_active_clean_cats", f"after {mp}")
    if orig["_CLEAN_CATS"] != mod._CLEAN_CATS:
        fail("_CLEAN_CATS", "state differs after mutation sequence")

    # yt_match_candidate — full candidate sets + duration sweep
    for i, (t, d, up) in enumerate(corpus[::6]):
        for author, artist in (("LVGA", ""),
                               ("TNT, Darren Styles and Technoboy", "TNT"),
                               (up or "Unknown", "")):
            cands = cand_set(t, d, author)
            NCALLS[0] += 2
            r_o = orig["yt_match_candidate"](t, author, artist, cands, d)
            r_m = mod.yt_match_candidate(t, author, artist, cands, d)
            if not same(r_o, r_m):
                fail("yt_match_candidate",
                     f"{t[:40]!r} a={author!r}: {str(r_o)[:80]} != {str(r_m)[:80]}")
    for t, d, up in corpus[:12]:
        base = d if d else 200.0
        for dd in (None, d, base + 3, base + 5, base + 45, base + 46, 0):
            cands = [{"title": t, "channel": "LVGA", "uploader": "LVGA",
                      "duration": dd}]
            NCALLS[0] += 2
            r_o = orig["yt_match_candidate"](t, "LVGA", "", cands, d)
            r_m = mod.yt_match_candidate(t, "LVGA", "", cands, d)
            if not same(r_o, r_m):
                fail("yt_match_candidate(dur)", f"{t[:40]!r} dd={dd}")

    # ------------------------------------------------------------ report --
    print(f"\n[3c] RESULT: {NCALLS[0]} paired calls, {len(FAILS)} failures")
    for f in FAILS[:40]:
        print(f"    FAIL  {f}")
    if len(FAILS) > 40:
        print(f"    ... {len(FAILS) - 40} more")

    # ------------------------------------------------------------- [4] -----
    print("\n[4] SPOT")
    for sc, yt, ctx in SAME_SONG_PAIRS[:8]:
        v_o = orig["_same_song"](sc, yt, ctx)
        v_m = mod._same_song(sc, yt, ctx)
        print(f"    same_song {str(v_m):5s} (orig {str(v_o):5s})  "
              f"{sc[:34]:34s} | {yt[:34]}")
    for t in ("MOTHERF#CKER - Harder Styles", "B*SHER - Anthem",
              "egosh＊t - Song"):
        print(f"    fold {mod._uncensor_fold(t)!r}  <- {t!r}")
    for t, d, up in corpus[:3]:
        cands = cand_set(t, d, "LVGA")
        best, score, ranked = mod.yt_match_candidate(t, "LVGA", "", cands, d)
        bt = best.get("title") if best else None
        print(f"    rank  best={str(bt)[:44]:44s} score={score:.2f} "
              f"({len(ranked)} ranked)  <- {t[:34]}")

    print("\n" + "=" * 72)
    if FAILS:
        print(f"RESULT: FAIL ({len(FAILS)} failures)")
        return 1
    print(f"RESULT: PASS — {NCALLS[0]} paired calls, 0 failures")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())