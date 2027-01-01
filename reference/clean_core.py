# -*- coding: utf-8 -*-
"""clean_core.py — the single source of truth for title/filename cleaning.

Both the SoundCloud/YouTube downloader and the Rekordbox Library Fixer used to
carry their own copy of the cleaning rules, and the two copies drifted: the
fixer learned junk formats the downloader never saw, and the downloader learned
censor repairs the fixer never saw. This module merges both rule sets into one
place so a pattern fixed in one tool automatically reaches the other.

Design rules
------------
* Pure string functions only. No file, database, network or UI access. Every
  function takes a string and returns (new_string, changed_bool).
* Each rule lives in a *category* (see CATEGORIES). A tool applies exactly the
  categories it wants, at the aggressiveness it can afford. The downloader runs
  with no undo, so it defaults to the conservative subset; the fixer runs under
  backup + undo, so it can afford the broader set.
* Every pattern here is ported verbatim from a rule that is already proven on
  the real library (the fixer's vocabulary was battle-tested on ~5,400 tracks;
  the downloader's pair-scanner preserves meaningful bracket leftovers). Where
  the two disagreed, the merge keeps the *more careful* behaviour and the corpus
  diff test shows exactly what changed.
* Guards are first-class: "freedom"/"freestyle" are never decoration, German
  äöüß/ẞ are never folded, slurs are never auto-restored, a bare "(Buy)" or
  "Reuploaded by Fan" mid-title is never touched.

Confidence tiers
----------------
HIGH   — safe to auto-apply; the pattern only matches unambiguous junk.
MEDIUM — applies cleanly but can rename something the user likes; exposed as a
         per-tool toggle and (for censoring) routed through the chooser when a
         fragment is ambiguous.
"""

import re
import unicodedata

# --------------------------------------------------------------------------- #
#  Categories. `defaults` = today's per-tool behaviour, so wiring a tool to the
#  core changes nothing on the day of the switch unless the user opts in.
# --------------------------------------------------------------------------- #
CATEGORIES = {
    "freedl": {
        "label": "Free-download promos",
        "tier": "HIGH",
        "desc": "[FREE DL] / {FREE DOWNLOAD} / FFREE typo / [DOWNLOAD] / [DL] / "
                "trailing ext/digits/!!! / bare '# FREE DOWNLOAD' / 'I FREE DL' / "
                "limited & free wav dl / click-buy / trailing REUPLOAD.",
        "defaults": {"downloader": True, "fixer": True},
    },
    "buymark": {
        "label": "Buy / thanks spam",
        "tier": "HIGH",
        "desc": "*Downloadbar*, ' IN BUY', '( = BUY)', '[BUY = ]', '{BUY TO DL}', "
                "'!!! THANKS FOR 500K PLAYS !!!'. A bare '(Buy)' is never touched.",
        "defaults": {"downloader": False, "fixer": True},
    },
    "official": {
        "label": "Official-media junk",
        "tier": "HIGH",
        "desc": "(Official Video), | Official Visualizer, - Official Audio, [HQ], "
                "Music Video, Lyric Video, Remastered — bar, bracket and dash forms.",
        "defaults": {"downloader": False, "fixer": True},
    },
    "promoout": {
        "label": "Release / link promo",
        "tier": "HIGH",
        "desc": "(OUT NOW), [OUT ON SPOTIFY ETC!], '... OUT NOW EVERYWHERE', "
                "AVAILABLE / STREAM tails, discord.gg links.",
        "defaults": {"downloader": False, "fixer": True},
    },
    "premiere": {
        "label": "PREMIERE label tag",
        "tier": "HIGH",
        "desc": "Leading 'PREMIERE - ', 'Premiere: ', '[PREMIERE] ', '†PREMIERE†', "
                "'PREMIERE III '. A title merely starting with 'Premiere' survives.",
        "defaults": {"downloader": True, "fixer": True},
    },
    "credit": {
        "label": "Source credit",
        "tier": "HIGH",
        "desc": "Leading 'fullclip - ' upload-source credit.",
        "defaults": {"downloader": True, "fixer": False},
    },
    "censor": {
        "label": "Censor repair",
        "tier": "MEDIUM",
        "desc": "b*tch→Bitch, f-k→Fuck, s*ck→Suck, F*tze→Fotze, D**gen→Drogen, "
                "$uicideboy$→Suicideboys, X4MB3→XAMBE, L4ZARUS→LAZARUS, FE!N→FEIN, "
                "$ONO$→SONOS. Slurs are never restored.",
        "defaults": {"downloader": True, "fixer": True},
    },
    "fold": {
        "label": "Unicode folding",
        "tier": "MEDIUM",
        "desc": "Diacritics folded (German äöüß/ẞ kept), fullwidth→ASCII, "
                "zero-width removed, smart quotes, Ø/Å/Ł→O/A/L, en/em-dash→'-'.",
        "defaults": {"downloader": False, "fixer": False},
    },
    "mangled": {
        "label": "Mangled glyphs",
        "tier": "HIGH",
        "desc": "Ҳ+combining-overlay pairs, lone ᒼ, fullwidth commas → plain text. "
                "Stylization (hearts, stars, CJK, Cyrillic) is never touched.",
        "defaults": {"downloader": False, "fixer": True},
    },
}


# --------------------------------------------------------------------------- #
#  Shared guards
# --------------------------------------------------------------------------- #
# Legit words that merely CONTAIN "free" — never decoration (fixer approved list).
LEGIT_RE = re.compile(
    r"(?i)freedom|freestyler|freestyle|freestyla|free tibet|free murder|"
    r"set you free|free your mind|freed from|freeky|cfree\d|synthxfree|"
    r"crbfree|break free"
)

# Fullwidth separators that are LEGAL in Windows names — keep, never fold.
FW_BAR, DIV_SL, FW_STAR, FW_QUOTE, FW_GT, FW_LT = (
    "\uff5c", "\u29f8", "\uff0a", "\uff02", "\uff1e", "\uff1c")
EDGE = r"\s\|\-\/\:\uff1a" + FW_BAR + DIV_SL + FW_GT + FW_LT
ILLEGAL = frozenset('<>:"/\\|?*')

# Words that mark a segment as pure upload decoration (all-words-in-set rule).
DECO_SEG_WORDS = frozenset({
    "official", "video", "videoclip", "visualizer", "visualiser", "lyric",
    "upload", "re", "audio", "hd", "hq", "mv", "preview", "teaser",
    "snippet", "demo", "outtake", "music", "offizielles",
})


# --------------------------------------------------------------------------- #
#  Category: freedl / buymark  (free-download + buy/thanks promo family)
# --------------------------------------------------------------------------- #
# Downloader pair-scanner vocabulary: a bracket pair whose content holds one of
# these phrases is rewritten (leftover kept: "[FREE DL 06]" -> "[06]") or dropped
# when nothing is left ("{FREE DOWNLOAD}").  Every alternative carries the same
# word-boundary guards as DECO_RE below — a leading lookbehind (plus optional F?
# for the FFREE typo) and a trailing lookahead — so a fragment of a longer word
# is never eaten: "[XFREE DLX]", "[Download Guide]", "[Redownload Me]" and
# "Xfreedl" all stay intact.  The bare "download" alternative only fires when it
# is the pair's entire content (optionally followed by ext/size/bang words,
# mirroring BRACKET_DL_RE), so "[Download Guide]" survives while "{DOWNLOAD}"
# still strips.  (v1.16.17: alternatives 2-4 previously had no leading guard —
# that is what produced "[X X]" and "[Guide]" — and bare "download" had no
# content anchor.  FREEDL_BARE gains the same leading lookbehind, placed after
# the separator prefix so "|FREE DL" and "- FREE DL" still match.)
FREEDL_PROMO = re.compile(
    r"(?<![a-z0-9])"
    r"limited[\s._\-]+(?:edition[\s._\-]+)?F?free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)(?![a-z0-9])"
    r"|(?<![a-z0-9])F?free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)(?![a-z0-9])"
    r"|(?<![a-z0-9])click[\s._\-]*buy(?:[\s._\-]*for)?(?![a-z0-9])"
    r"|(?<![a-z0-9])download(?![a-z0-9])"
    r"(?:[\s._\-]*(?:ext(?:ended)?|download|\d{1,4}|!!+|below))*\s*$", re.I)
FREEDL_BARE = re.compile(
    r"\s*(?:[|/~#>:\-–—⧸]\s*)?"
    r"(?<![a-z0-9])"
    r"(?:limited[\s._\-]+(?:edition[\s._\-]+)?F?free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)(?![a-z0-9])"
    r"|F?free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)(?![a-z0-9])"
    r"|click[\s._\-]*buy(?:[\s._\-]*for)?(?![a-z0-9]))"
    r"(?![a-z0-9])\s*(?:[|/~#>:\-–—⧸]\s*)?", re.I)
FREEDL_LONE_FREE = re.compile(r"([\]\)\}])\s+free\s*$", re.I)
FREEDL_DANGLING_I = re.compile(r"([\]\)\}])\s+I\s*$")
FREEDL_LEFTOVER = re.compile(r"\bfree\b|\bfreedl\b|\bdl\b|\bd/l\b|\bdownload\b", re.I)
FREEDL_EDGE_TRIM = re.compile(r"^[\s|/~#>:,\-–—⧸]+|[\s|/~#>:,\-–—⧸]+$")
FREEDL_SPACES = re.compile(r"\s{2,}")
FREEDL_PAIRS = {"[": "]", "(": ")", "{": "}", "*": "*", '"': '"',
                "'": "'", "<": ">",
                "\uff3b": "\uff3d", "\uff08": "\uff09", "\uff5b": "\uff5d",
                "\uff0a": "\uff0a", "\uff02": "\uff02", "\uff07": "\uff07",
                "\uff1c": "\uff1e"}

# Fixer decoration vocabulary (proven on the library).
DECO_RE = re.compile(
    r"(?i)(?<![a-z0-9])F?free[\s_\-]*d[\s_]*l{1,2}"
    r"(?:[\s_\-]*(?:ext(?:ended)?|download|\d{1,4}|!!+))*(?![a-z0-9])"
    r"|(?<![a-z0-9])F?free[\s_\-]*download"
    r"(?:[\s_\-]*(?:ext(?:ended)?|\d{1,4}|!!+))*(?![a-z0-9])"
)
REUPLOAD_RE = re.compile(
    r"(?i)[\s]*(?:[/\uff5c\u29f8|\-]\s*|\s+)"
    r"re[\s\-]?upload(?:ed)?"
    r"(?![a-z0-9])\s*$"
)
REUPLOAD_BRK_RE = re.compile(r"(?i)[\[\(\uff02]\s*re[\s\-]?upload(?:ed)?\s*[\]\)\uff02]")
LEFT_SEP_RE = re.compile(r"^[\s\u00a0]*[:\uff1a]")
BRACKET_DL_RE = re.compile(
    r"(?i)[\s\u00a0]*[\[\(]\s*"
    r"(?:free[\s_\-]*)?d(?:l{1,2}|ownload)"
    r"(?:[\s_\-]*(?:ext(?:ended)?|download|\d{1,4}|!!+|below))*"
    r"[\]\)]\s*[:\uff1a]?\s*"
)
THANKS_RE = re.compile(
    r"(?i)[\s\-\|]*!*\s*thanks\s+for\s+[\d.,]+\s*[kmb]?\s*"
    r"(?:plays|streams|views|downloads)\s*!*\s*"
)
DOWNLOADBAR_RE = re.compile(
    r"(?i)(?:\s*\*)*(?<![a-z0-9])downloadbar(?:\.[a-z]{2,4})?"
    r"(?![a-z0-9])[\s\-\|\*]*"
)
BUY_RE = re.compile(
    r"(?i)(?:\s*\*+\s*|\s+)?"
    r"(?:click\s+buy\s+for(?:\s+download)?"
    r"|(?<![a-z0-9])in\s+buy(?![a-z0-9])"
    r"|[\(\[\{]\s*=\s*buy\s*[\]\)\}]"
    r"|[\(\[\{]\s*buy\s*(?:=|\s+(?:to|for|in)\s*(?:dl|download)?"
    r"|\s*(?:dl|download)\b)\s*[\]\)\}]"
    r")"
    r"(?:\s*\*+\s*|\s+)?"
)
WEIRD_RE = re.compile(
    r"\[\s*\]|\(\s*\)|^[\s\|\-/]|[\s\|\-/]$|[\[\(\"]\s*[\|\-/]|"
    r"[\|\-/]\s*[\]\)\"]|-\s+-|[\|\-]\s+[\|\-]|\"\""
)


# Post-removal tidy for the free-dl / buy-mark families. Deliberately minimal:
# it only collapses whitespace runs and trims separators at the two edges, and
# callers run it ONLY when junk was actually removed (the `t == s` guards). A
# clean decorative title ("c i t y   o f   n o t h i n g", "＊＊＊＊", "A ｜ B")
# is therefore never re-spaced by this pass — matching the downloader's proven
# FREEDL_SPACES + edge-trim behaviour, which likewise only tidies after a hit.


def _free_tidy(t):
    t = FREEDL_EDGE_TRIM.sub("", t)
    t = FREEDL_SPACES.sub(" ", t)
    return t.strip()


def strip_freedl(s):
    """Category 'freedl'. Remove the free-download promo family: bracketed
    ([FREE DL], {FREE DOWNLOAD}), bare ('# FREE DOWNLOAD', 'I FREE DL'), the
    FFREE typo and [DL]/[DOWNLOAD] brackets. Bracket pairs keep a meaningful
    leftover ("[FREE DL 06]" -> "[06]", "(Limited Free Download)" ->
    "(Limited)"); an empty pair is dropped. 'Freedom'/'Freestyle' survive."""
    t = s

    # 1) Downloader pair-scanner: rewrite pairs whose content is promo.
    out = ""
    i = 0
    while i < len(t):
        ch = t[i]
        close = FREEDL_PAIRS.get(ch)
        if close is not None:
            j = t.find(close, i + 1)
            if j != -1:
                content = t[i + 1:j]
                if (FREEDL_PROMO.search(content)
                        and not LEGIT_RE.search(content)
                        and not any(k in content for k in FREEDL_PAIRS)):
                    inner = FREEDL_PROMO.sub(" ", content)
                    inner = FREEDL_EDGE_TRIM.sub("", inner)
                    if FREEDL_LEFTOVER.search(inner):
                        inner = ""          # still promo-ish -> drop whole pair
                    if inner:
                        out += ch + inner + close
                    i = j + 1
                    continue
        out += ch
        i += 1
    t = out

    # 2) Bare pass: promo outside wrappers, plus dangling lone "FREE"/"I".
    t = FREEDL_BARE.sub(" ", t)
    t = FREEDL_LONE_FREE.sub(r"\1", t)
    t = FREEDL_DANGLING_I.sub(r"\1", t)

    # 3) Fixer free-download patterns the pair-scanner does not cover.
    t = BRACKET_DL_RE.sub("", t)
    t = DECO_RE.sub("", t)

    # GATE: nothing matched -> return the title byte-for-byte. This is what
    # keeps the tidy below from re-spacing a clean decorative name.
    if t == s:
        return (s, False)
    t = _free_tidy(t)
    # Honest return (2026-12-21): if the tidy stripped everything, report ""
    # - the old "(t or s, t != s)" restored the original while still
    # claiming "changed", inflating the changes list with a phantom edit.
    return (t, t != s)


def strip_buymark(s):
    """Category 'buymark'. Remove the buy/thanks/download-site spam family:
    '!!! THANKS FOR 500K PLAYS !!!', *Downloadbar*, ' CLICK BUY FOR', ' IN BUY',
    '( = BUY)', '[BUY = ]', '{BUY TO DL}', trailing 'REUPLOAD'. A bare '(Buy)'
    or 'Reuploaded by Fan' mid-title is never touched."""
    t = s
    t = THANKS_RE.sub("", t)
    t = DOWNLOADBAR_RE.sub("", t)
    t = BUY_RE.sub("", t)
    t = REUPLOAD_BRK_RE.sub("", t)
    t = REUPLOAD_RE.sub("", t)
    if t == s:                                   # no junk -> leave untouched
        return (s, False)
    t = _free_tidy(t)
    # Honest return (2026-12-21): see strip_freedl - no "restore s while
    # claiming changed" fallback.
    return (t, t != s)


# --------------------------------------------------------------------------- #
#  Category: official  (official-media junk tails)
# --------------------------------------------------------------------------- #
# The fixer's normalize pass removes official-media junk ONLY via the
# bar/bracket/dash decoration helpers keyed off DECO_SEG_WORDS (which does NOT
# contain "remastered"/"4k"), so a legitimate "[remastered]" or "[4k]" tag
# survives.  No separate trailing-regex is applied here on purpose.
_BAR_SPLIT_RE = re.compile(r"[｜|⧸/\\]\s*([^｜|⧸/\\]*)")
_BRK_RE = re.compile(r"\s*[\[\(\uff08\u3010]\s*([^\]\)\uff09\u3011]*?)\s*[\]\)\uff09\u3011]")
_TRAIL_DASH_RE = re.compile(r"\s+[-\u2013\u2014]\s*([^-\u2013\u2014]+)\s*$")
_BRK_ANY_RE = re.compile(r"[\[\]\(\)\uff08\uff09\u3010\u3011]")


def _deco_words_only(s):
    words = re.sub(r"[^a-z0-9]+", " ", s.lower()).split()
    return bool(words) and all(w in DECO_SEG_WORDS for w in words)


def _drop_deco_segs(s):
    def keep(m):
        words = re.sub(r"[^a-z0-9]+", " ", m.group(1).lower()).split()
        if words and all(w in DECO_SEG_WORDS for w in words):
            return " "
        return m.group(0)
    return _BAR_SPLIT_RE.sub(keep, s)


def _drop_deco_brackets(s):
    def keep(m):
        return "" if _deco_words_only(m.group(1)) else m.group(0)
    return _BRK_RE.sub(keep, s)


def _drop_deco_dash_tail(s):
    changed = True
    while changed:
        changed = False
        m = _TRAIL_DASH_RE.search(s)
        if (m is not None and _deco_words_only(m.group(1))
                and not _BRK_ANY_RE.search(m.group(1))):
            s = s[:m.start()].rstrip()
            changed = True
    return s


def strip_official(s):
    """Category 'official'. Remove official-media decoration: bar-separated
    segments, bracket/paren groups and dash tails whose EVERY word is in
    DECO_SEG_WORDS (so "(Official Video)" / "| Official Visualizer" /
    " - Official Video" drop, but "(Extended Mix)", "Rock / Roll" and a real
    "[remastered]" tag survive).  Mirrors the fixer's polish() decoration step.

    GATE: nothing matched -> return the title byte-for-byte, so the space tidy
    below never re-spaces a clean decorative name (same guard as strip_freedl).
    """
    orig = s
    t = _drop_deco_segs(s)
    t = _drop_deco_brackets(t)
    t = _drop_deco_dash_tail(t)
    if t == s:                       # no official-media decoration -> untouched
        return (s, False)
    t = re.sub(r" {2,}", " ", t).strip()
    # Honest return (2026-12-21): see strip_freedl - no "restore s while
    # claiming changed" fallback.
    return (t, t != orig)


# --------------------------------------------------------------------------- #
#  Category: promoout  (release / link promo)
# --------------------------------------------------------------------------- #
PROMO_HEAD_RE = re.compile(
    r"(?i)^(OUT\s+(NOW|TODAY|EVERYWHERE|ON\b)|AVAILABLE\b|STREAM(?:ING)?\b|PREVIEW\b)")
PROMO_TAIL_RE = re.compile(
    r"(?i)[\s\-]*(?:out\s+(?:now|today|everywhere)\b"
    r"(?:\s+(?:now|today|everywhere))*"
    r"(?:\s+on\s+[\w&' ]+?(?:\s+etc)?)?"
    r"|out\s+on\s+[\w&' ]+?(?:\s+etc)?\s*[!.]?"
    r"|available\s+(?:now|today)\b"
    r"|stream(?:ing)?\s+(?:now|everywhere)\b)\s*[!.]?\s*$")
DISCORD_RE = re.compile(
    r"(?i)[\s\-\(\[\]]*discord\.gg\s*[/\\\uff0f\u29f8]?\s*[\w\-]*[\s\)\]]*")


def strip_promo_out(s):
    """Category 'promoout'. Remove bracketed/bare 'OUT NOW'/'OUT ON SPOTIFY'/
    'AVAILABLE'/'STREAM' tails and discord.gg link spam."""
    orig = s

    def brk(m):
        core = re.sub(r"[!.\s]+$", "", m.group(2).strip().upper())
        return "" if PROMO_HEAD_RE.match(core) else m.group(0)

    t = re.sub(r"([\(\[\uff08\u3010])([^)\]\uff09\u3011]*)([\)\]\uff09\u3011])", brk, s)
    t = DISCORD_RE.sub(" ", t)
    t = PROMO_TAIL_RE.sub("", t)
    # GATE: no promo found -> return the title byte-for-byte, so the space/edge
    # tidy below never re-spaces a clean decorative name (same guard as the
    # freedl/official paths).  The fixer only reaches this tidy via a name it is
    # already renaming, so it never re-spaces a name that has no promo.
    if t == s:
        return (s, False)
    t = re.sub(r" {2,}", " ", t)
    t = re.sub(r"(?:\s*[" + EDGE + r"]\s*)+$", "", t)
    t = re.sub(r"^(?:\s*[" + EDGE + r"]\s*)+", "", t)
    t = t.strip()
    return (t, t != orig)


# --------------------------------------------------------------------------- #
#  Category: premiere  (PREMIERE label tag)
# --------------------------------------------------------------------------- #
PREMIERE_PATTERNS = [
    r"\[\s*PREMIERE\s*\]\s*",
    r"\s*\[\s*PREMIERE\s*\](?=\s*$)",
    r"\s*\(\s*PREMIERE\s*\)",
    r"\s*[\|\-/]\s*PREMIERE\s*(?=[\|\]/\]])",
    r"^[\u2020]+\s*PREMIERE\s*[\u2020]+\s*",
    r"^(?:[A-Za-z0-9&.\s]*\s+)?PREMIERE(?:S)?"
    r"(?:\s+SERIES)?\s*\d*\s*[:\|/\-\u2013\u2014\uff1a]+\s*",
    r"\s*\[\s*Premiere[^\]]*\]",
    r"\s*\[\s*\w*PREMIERE\s*\]",
    r"^PREMIERE\s+(?:[IVXLCDM]+|\d+)\s+",
    r"^qpremiere\s*[/]*\s*",
]
FREEDL_PREMIERE = re.compile(
    r"^\s*(?:\[\s*PREMIERE\s*\]\s*|PREMIERE\s*(?:[-–—|｜:：]\s*|I\s+))", re.I)
FREEDL_PREMIERE_BARE = re.compile(r"^\s*PREMIERE\s+", re.I)


def strip_premiere(s):
    """Category 'premiere'. Remove a leading PREMIERE label prefix. The bare
    'Premiere ' form is only stripped when the rest still reads 'Artist -
    Title', so titles merely starting with that word are untouched."""
    orig = s
    t = s
    for pat in PREMIERE_PATTERNS:
        t = re.sub(pat, "", t, flags=re.I)
    # Downloader's anchored bare form, only when an artist/title dash remains.
    if t == s:
        t2 = FREEDL_PREMIERE.sub("", s)
        if t2 == s:
            t3 = FREEDL_PREMIERE_BARE.sub("", s)
            if t3 != s and " - " in t3:
                t = t3
        else:
            t = t2
    if t != orig:
        t = re.sub(r" +", " ", t).strip()
    return (t, t != orig)


# --------------------------------------------------------------------------- #
#  Category: credit  (source credit)
# --------------------------------------------------------------------------- #
FREEDL_SOURCE_CREDIT = re.compile(r"^\s*fullclip\s*[-–—:]\s*", re.I)


def strip_credit(s):
    """Category 'credit'. Remove a leading 'fullclip - ' upload-source credit."""
    t = FREEDL_SOURCE_CREDIT.sub("", s)
    return (t.strip(), t != s)


# --------------------------------------------------------------------------- #
#  Category: censor  (censor repair)
# --------------------------------------------------------------------------- #
CENSOR_CHARS = "*＊#!"
_CENS = re.escape(CENSOR_CHARS)

# Curated censored forms -> the word they hide (downloader map). Profanity only,
# no slurs. Keys lowercase; matching case-insensitive, casing restored.
CURATED = {
    "b*tch": "bitch", "b-tch": "bitch", "b!tch": "bitch",
    "f*ck": "fuck", "f-k": "fuck", "f**k": "fuck", "f!ck": "fuck",
    "f*cking": "fucking",
    "sh*t": "shit", "sh-t": "shit", "sh!t": "shit",
    "a**": "ass", "a*s": "ass",
    "d*mn": "damn", "d-mn": "damn",
    "h*ll": "hell", "h-ll": "hell",
    "cr*p": "crap", "cr-p": "crap",
    "d*ck": "dick", "d-ck": "dick", "d!ck": "dick",
    "c*ck": "cock", "c--k": "cock", "c-k": "cock", "c!ck": "cock",
    "s*ck": "suck", "s!ck": "suck",
    "pr*ck": "prick", "pr-ck": "prick", "pr!ck": "prick",
    "p*ssy": "pussy", "p-ssy": "pussy",
    "p*ss": "piss", "p!ss": "piss",
    "sl*t": "slut", "sl-t": "slut", "sl!t": "slut",
    "wh*re": "whore", "wh-re": "whore", "wh!re": "whore",
    "bullsh*t": "bullshit", "bullsh-t": "bullshit", "bullsh!t": "bullshit",
    "motherf*cker": "motherfucker", "m*therf*cker": "motherfucker",
}

# Fixer literal censor/leet repairs (German + leetspeak + fullwidth-star forms).
# Applied as plain string replacement before the regex map. Order matters: the
# fullwidth-star pairs must precede the generic fullwidth-star deletion.
FF = "\uff0a"
CENSOR_LITERAL = [
    ("egosh" + FF + "t", "egoshit"),
    ("egosh*t", "egoshit"),
    ("F" + FF + "CK", "FUCK"),
    ("BULLSH" + FF + "T", "BULLSHIT"),
    ("B" + FF + "tch", "Bitch"),
    ("F" + FF + FF + "tze", "Fotze"),
    ("F" + FF + "tze", "Fotze"),
    ("F*tze", "Fotze"),
    ("F**tze", "Fotze"),
    ("D" + FF + FF + "gen", "Drogen"),
    ("D" + FF + "gen", "Drogen"),
    ("D**gen", "Drogen"),
    ("D*gen", "Drogen"),
    ("F" + FF + FF + "K", "FUCK"),
    ("F" + FF + FF, "F***"),
    ("F#ck", "Fuck"),
    ("FE!N", "FEIN"),
    ("$uicideboy$", "Suicideboys"),
    ("$ONO$", "SONOS"),
    ("GO$PEL", "GOSPEL"),
    ("X4MB3", "XAMBE"),
    ("Tw1nFaze", "TwinFaze"),
    ("L4ZARUS", "LAZARUS"),
    ("\u00b4", "'"),
]

# Tokens that must never be auto-resolved even when the dictionary offers a
# unique word: the hidden word is a slur or too close to one.
NEVER_TOKENS = frozenset({
    "c*nt", "c!nt", "c-t", "n*gger", "n!gger", "n-gger", "n**ger",
    "f*gget", "f!gget", "f-gget", "f**get", "k*ke", "k!ke", "k-k",
    "sp*ck", "sp!ck", "ch*nk", "ch!nk", "d*ke", "d!ke", "d-k",
})


def _build_curated():
    out = []
    for key, word in CURATED.items():
        parts = []
        for ch in key:
            if ch in CENSOR_CHARS:
                parts.append(f"[{_CENS}]")
            elif ch == "-":
                parts.append("-")
            else:
                parts.append(re.escape(ch))
        pat = ("(?<![A-Za-z])" + "".join(parts)
               + "(?P<suf>es|s|ed|ing)?(?![A-Za-z])")
        out.append((re.compile(pat, re.IGNORECASE), word))
    return out


_CURATED_RX = _build_curated()
_CENS_GATE = re.compile(f"[{_CENS}]")
_DASH_RX = re.compile("|".join(re.escape(k) for k in CURATED if "-" in k),
                      re.IGNORECASE)


def _match_case(src, word):
    letters = [c for c in src if c.isalpha()]
    if not letters:
        return word
    if all(c.isupper() for c in letters):
        return word.upper()
    if letters[0].isupper():
        return word[0].upper() + word[1:]
    return word


def uncensor(s, fallback=None):
    """Category 'censor'. Restore confident censored words.

    1. Fixer literal repairs (German/leet/fullwidth forms) run first.
    2. The curated regex map resolves b*tch/f-k/s*ck… with casing restored.
    3. `fallback` (optional) is a callable token -> [candidate words] used to
       resolve remaining censored fragments; the downloader wires its embedded
       frequency list here in a later phase. Ambiguous fragments are returned
       in `asks` for the caller's chooser rather than guessed.

    Returns (new_string, changed, asks). Slurs in NEVER_TOKENS are never touched.
    """
    orig = s
    t = s
    for a, b in CENSOR_LITERAL:
        t = t.replace(a, b)

    asks = []
    if _CENS_GATE.search(t) or _DASH_RX.search(t):
        for rx, word in _CURATED_RX:
            def _sub(m, word=word):
                frag = m.group(0)
                if frag.lower() in NEVER_TOKENS:
                    return frag
                return _match_case(frag, word) + (m.group("suf") or "")
            t = rx.sub(_sub, t)
    return (t, t != orig, asks)


# --------------------------------------------------------------------------- #
#  Category: fold  (unicode folding)
# --------------------------------------------------------------------------- #
GERMAN_KEEP = frozenset("äöüÄÖÜßẞ")
PRE = [
    ("egosh" + FF + "t", "egoshit"),
    ("egosh*t", "egoshit"),
    ("F" + FF + "CK", "FUCK"),
    ("BULLSH" + FF + "T", "BULLSHIT"),
    ("B" + FF + "tch", "Bitch"),
    ("F" + FF + FF + "tze", "Fotze"),
    ("F" + FF + "tze", "Fotze"),
    ("F*tze", "Fotze"),
    ("F**tze", "Fotze"),
    ("D" + FF + FF + "gen", "Drogen"),
    ("D" + FF + "gen", "Drogen"),
    ("D**gen", "Drogen"),
    ("D*gen", "Drogen"),
    ("F" + FF + FF + "K", "FUCK"),
    ("F" + FF + FF, "F***"),
    (FF, ""),
    ("F#ck", "Fuck"),
    ("FE!N", "FEIN"),
    ("$uicideboy$", "Suicideboys"),
    ("$ONO$", "SONOS"),
    ("GO$PEL", "GOSPEL"),
    ("X4MB3", "XAMBE"),
    ("Tw1nFaze", "TwinFaze"),
    ("L4ZARUS", "LAZARUS"),
    ("\u00b4", "'"),
]
POST = [
    (chr(0xD8), "O"), (chr(0xF8), "o"), (chr(0xC5), "A"), (chr(0xE5), "a"),
    (chr(0x141), "L"), (chr(0x142), "l"), (chr(0x39B), "A"), (chr(0x2C6F), "A"),
    (chr(0x29F8), "/"), (chr(0x2013), "-"), (chr(0x2014), "-"),
    (chr(0x2018), "'"), (chr(0x2019), "'"),
    (chr(0x201C), '"'), (chr(0x201D), '"'), (chr(0x201E), '"'),
    (chr(0xFF0C), ","), (chr(0xFF1A), ":"), (chr(0xFF5C), "|"),
    (chr(0xFF1F), "?"), (chr(0xFF1C), "<"), (chr(0xFF1E), ">"),
    (chr(0xFF02), '"'),
]
ZW = frozenset([0x200B, 0x200E, 0x200F, 0x200D, 0xFEFF, 0xFE0F])
SKIP_RANGES = [
    (0x0400, 0x06FF), (0x0590, 0x05FF), (0x0E00, 0x0E7F), (0x0F00, 0x0FFF),
    (0x1100, 0x11FF), (0x3040, 0x30FF), (0x3130, 0x318F), (0x3400, 0x4DBF),
    (0x4E00, 0x9FFF), (0xA960, 0xA97F), (0xAC00, 0xD7AF),
]
FF1A_PH = "\ue83a"
KEEP_SLASH = "／＼｜⧸⁄＜＞"
KEEP_PH = {c: chr(0xE100 + i) for i, c in enumerate(KEEP_SLASH)}
KEEP_BACK = {v: k for k, v in KEEP_PH.items()}
_LOC_TRANSLIT = str.maketrans({"æ": "ae", "Æ": "ae", "ø": "o", "Ø": "o",
                               "đ": "d", "Đ": "d", "ß": "ss", "ẞ": "ss",
                               "ł": "l", "Ł": "l", "ı": "i", "İ": "i"})


def _has_skip(s):
    for c in s:
        o = ord(c)
        for lo, hi in SKIP_RANGES:
            if lo <= o <= hi:
                return True
    return False


def _fold_fullwidth(s):
    return "".join(chr(ord(c) - 0xFEE0) if 0xFF01 <= ord(c) <= 0xFF5E else c
                   for c in s)


def _strip_marks(s, keep_combining=False):
    out = []
    for ch in s:
        if ch in GERMAN_KEEP:
            out.append(ch); continue
        if ch == "\u00e6":
            out.append("ae"); continue
        if ch == "\u00c6":
            out.append("AE"); continue
        if ch == "\u0153":
            out.append("oe"); continue
        if ch == "\u0152":
            out.append("OE"); continue
        if unicodedata.combining(ch):
            if keep_combining:
                out.append(ch)
            continue
        d = unicodedata.normalize("NFD", ch)
        if len(d) == 1:
            out.append(ch)
        elif unicodedata.name(d[0], "").startswith("LATIN"):
            out.append(d[0])
        else:
            out.append(ch)
    return "".join(out)


def _protect_slashes(s):
    return "".join(KEEP_PH.get(c, c) for c in s)


def _unprotect_slashes(s):
    return "".join(KEEP_BACK.get(c, c) for c in s)


def fold_unicode(s):
    """Category 'fold'. Fold decorative/compatibility unicode to plain ASCII.
    German äöüß/ẞ are kept verbatim; slash-family characters legal in Windows
    names (／＼｜⧸⁄＜＞) survive untouched. CJK/Cyrillic/Thai strings are left
    alone (folding them would mangle real titles)."""
    orig = s
    if _has_skip(s):
        # Non-Latin script: only run the literal PRE repairs, keep everything else.
        t = s
        for a, b in PRE:
            t = t.replace(a, b)
        return (t, t != orig)
    s = _protect_slashes(s)
    s = s.replace("\u3000", " ")
    for a, b in PRE:
        s = s.replace(a, b)
    s = _strip_marks(s, keep_combining=True)
    s = _fold_fullwidth(s)
    for a, b in POST:
        s = s.replace(a, b)
    s = "".join(c for c in s if ord(c) not in ZW)
    s = s.replace(FF1A_PH, "\uff1a")
    s = _unprotect_slashes(s)
    s = re.sub(r" +", " ", s).strip()
    return (s, s != orig)


# --------------------------------------------------------------------------- #
#  Category: mangled  (mangled glyphs)
# --------------------------------------------------------------------------- #
def fix_mangled(s):
    """Category 'mangled'. Remove UNAMBIGUOUS mangled-glyph junk only: the
    Ҳ (U+04B2) + combining-overlay (U+0338) pair some downloaders wrap names
    in, the lone junk codepoint ᒼ (U+1CBC), and fullwidth commas (U+FF0C).

    Deliberately does NOT collapse whitespace runs or fix " ," spacing: those
    would re-space decorative/stylized file names (ideographic spaces, spaced
    punctuation) that neither tool touches on file names today.  The fixer's
    clean_mangled_tag tidies ID3 tag VALUES, which is a different surface.
    Stylization is never touched; only leading/trailing space is trimmed."""
    if not s:
        return (s, False)
    orig = s
    for j in ("\u04b2", "\u0338", "\u1cbc"):
        s = s.replace(j, "")
    s = s.replace("\uff0c", ", ")
    s = s.strip()
    return (s, s != orig)


# --------------------------------------------------------------------------- #
#  Identity fold — the ONE definition of "same title" both tools share.
# --------------------------------------------------------------------------- #
def fold_for_identity(s):
    """Comparison form used to decide whether two names are the same track
    (archive/skip matching, playlist matching, orphan relocation). Censoring
    repairs, NFKC, diacritics folded, bracketed/bar decorations dropped,
    lowercased, non-alphanumerics collapsed. NEVER used to build a path."""
    t = s
    for a, b in PRE:
        t = t.replace(a, b)
    t = unicodedata.normalize("NFKC", t)
    t = t.translate(_LOC_TRANSLIT)
    t = unicodedata.normalize("NFKD", t)
    t = "".join(ch for ch in t if not unicodedata.combining(ch))
    t = re.sub(r"\[[^\]]*\]", " ", t)
    t = re.sub(r"\([^)]*\)", " ", t)
    t = _drop_deco_segs(t)
    t = t.lower()
    t = re.sub(r"[^a-z0-9]+", " ", t)
    return t.strip()


# --------------------------------------------------------------------------- #
#  Composite entry point
# --------------------------------------------------------------------------- #
_ORDER = ["credit", "premiere", "freedl", "buymark", "official", "promoout",
          "mangled", "censor", "fold"]
_FUNCS = {
    "credit": strip_credit,
    "premiere": strip_premiere,
    "freedl": strip_freedl,
    "buymark": strip_buymark,
    "official": strip_official,
    "promoout": strip_promo_out,
    "mangled": fix_mangled,
    "censor": None,           # uncensor has a different signature
    "fold": fold_unicode,
}


def clean(title, categories, censor_fallback=None):
    """Apply the named categories in a safe order. Returns (new_title, changes)
    where `changes` is the list of category ids that actually altered the
    string. Each category is independent — requesting 'freedl' does NOT run
    'buymark', so a tool applies exactly the rules the user switched on. Order
    is safe: structure first (credit/premiere/promo), then words (censor), then
    folding last."""
    cats = set(categories)
    t = title or ""
    changes = []
    for cat in _ORDER:
        if cat == "censor":
            if "censor" not in cats:
                continue
            new, changed, _asks = uncensor(t, censor_fallback)
        else:
            if cat not in cats:
                continue
            fn = _FUNCS.get(cat)
            if fn is None:
                continue
            new, changed = fn(t)
        if changed:
            t = new
            changes.append(cat)
    return (t, changes)