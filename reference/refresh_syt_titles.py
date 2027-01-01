"""refresh_syt_titles.py — repair corpus titles from SoundCloud HTML og:title.

SoundCloud's track API path (what yt-dlp -s --print uses) returns U+FFFD
replacement characters for some diacritics/combining marks (F1 finding,
2026-12-26: HYPNØTIK, Shlømo, BØĘRY, KISTENBRÜGGER, KØTZ, Härtere,
ZERØ all came back mangled through the API), while the track page's
<meta property="og:title"> carries the clean UTF-8 title. This tool
re-reads the target rows' og:title and patches the corpus in place
(utf-8, no BOM). Only the title column is ever touched.

Corpus format: idx \t title \t dur_s \t uploader \t url, plus '# DRM\t<id>'
comment rows (skipped).

Usage:
  python refresh_syt_titles.py                    # rows with U+FFFD in title
  python refresh_syt_titles.py --idx 002,009      # specific rows
  python refresh_syt_titles.py --all              # every resolved row
  python refresh_syt_titles.py --dry-run          # report, don't write
  python refresh_syt_titles.py --sleep 1.5        # polite fetch delay
"""
import argparse
import html
import re
import sys
import time
import urllib.request
from pathlib import Path

UA = ("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 "
      "(KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36")


def og_title(url, timeout=30):
    """First og:title content value from the track page (either attr order)."""
    req = urllib.request.Request(url, headers={"User-Agent": UA,
                                               "Accept-Language": "en"})
    page = urllib.request.urlopen(req, timeout=timeout).read().decode(
        "utf-8", "replace")
    m = (re.search(r'<meta[^>]+property="og:title"[^>]+content="([^"]*)"', page)
         or re.search(r'<meta[^>]+content="([^"]*)"[^>]+property="og:title"',
                      page))
    return html.unescape(m.group(1)) if m else None


def main():
    ap = argparse.ArgumentParser(
        description="Refresh corpus titles from SC HTML og:title.")
    ap.add_argument("corpus", nargs="?", default=str(
        Path(__file__).resolve().parent.parent / "_research"
        / "lvga_hard_techno_v2.txt"))
    ap.add_argument("--idx", help="comma-separated row indices to refresh")
    ap.add_argument("--all", action="store_true",
                    help="refresh every resolved row")
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--sleep", type=float, default=1.2)
    a = ap.parse_args()
    path = Path(a.corpus)
    targets = set(a.idx.split(",")) if a.idx else None
    lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
    out, patched, unchanged, errs = [], [], [], []
    for ln in lines:
        if ln.startswith("#") or not ln.strip():
            out.append(ln)
            continue
        parts = ln.split("\t")
        if len(parts) < 5:
            out.append(ln)
            continue
        idx, url = parts[0], parts[-1].strip()
        old_t = "\t".join(parts[1:-3])
        if targets is not None:
            want = idx in targets
        elif a.all:
            want = True
        else:
            want = "\ufffd" in old_t
        if not want:
            out.append(ln)
            continue
        try:
            new_t = og_title(url)
        except Exception as e:
            new_t = None
            errs.append((idx, f"{type(e).__name__}: {e}"[:90]))
        if new_t is None:
            errs.append((idx, "og:title not found"))
            out.append(ln)
        elif new_t != old_t:
            patched.append((idx, old_t, new_t))
            out.append(idx + "\t" + new_t + "\t" + parts[-3] + "\t"
                       + parts[-2] + "\t" + parts[-1])
        else:
            unchanged.append(idx)
            out.append(ln)
        time.sleep(a.sleep)
    if patched and not a.dry_run:
        path.write_text("".join(out), encoding="utf-8", newline="")
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    for idx, old, new in patched:
        print(f"{idx}  {old!r}\n  -> {new!r}")
    for idx, e in errs:
        print(f"ERR {idx}: {e}")
    tail = "  [dry-run]" if a.dry_run else ""
    print(f"patched {len(patched)}, unchanged {len(unchanged)}, "
          f"errors {len(errs)}{tail}")
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main())