# -*- coding: utf-8 -*-
"""bp_media_probe.py — decisive test of the file-delivery doors.

1. audio-files list for the test track (full rendition JSON).
2. Range-GET the first 64 KiB of EVERY rendition URL with bearer only —
   does the media endpoint hand over real bytes without X-LINK?
3. /download/ with bearer only vs bearer + X-LINK-DEVICE-ID (+ dummy sig)
   — compare the gates and their error details.
"""
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import beatport_engine as bp

TID = "29160429"
DEVICE_ID = "e0e45d57-78e7-4df0-b689-0f2fb1cdc91a"
RANGE = "bytes=0-65535"


def log(m):
    print("[probe] %s" % m, flush=True)


def show(tag, st, hdrs, body, keep=220):
    head = body[:keep]
    try:
        head = head.decode("utf-8", "replace")
    except Exception:
        head = repr(head)
    print("--- %s -> HTTP %s" % (tag, st), flush=True)
    for k in ("Content-Type", "Content-Length", "Content-Range",
              "Location", "X-Cache", "Server"):
        v = hdrs.get(k)
        if v:
            print("    %s: %s" % (k, v), flush=True)
    print("    body[:%d]: %s" % (keep, head), flush=True)
    return st


def req(bearer, method, url, extra=None, rng=None, tag=""):
    h = {"Authorization": bearer, "Accept": "*/*"}
    if extra:
        h.update(extra)
    if rng:
        h["Range"] = rng
    st, hdrs, body = bp.http_send(method, url, headers=h, throttle_it=False)
    show(tag or url, st, hdrs, body)
    return st, hdrs, body


def main():
    tpath = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
        os.path.dirname(os.path.abspath(bp.__file__)), "beatport-tokens.json")
    log("token file: %s" % tpath)
    bundle = bp.ensure_token(path=tpath, log=log)
    mins = (bundle.get("expires_at", 0) - time.time()) / 60.0
    log("token ok | scope=%s | expires in %.0f min" % (bundle.get("scope"), mins))
    bearer = "%s %s" % (bundle.get("token_type", "Bearer"), bundle["access_token"])

    # -- 1. audio-files list ------------------------------------------------
    st, _h, body = req(bearer, "GET",
                       bp.API_BASE + "/catalog/tracks/%s/audio-files/" % TID,
                       tag="audio-files list")
    renditions = []
    if st == 200:
        try:
            data = json.loads(body.decode("utf-8", "replace"))
        except ValueError:
            data = None
        if data is not None:
            print(json.dumps(data, indent=1)[:5000], flush=True)
            if isinstance(data, dict):
                for key in ("results", "audio_files", "files", "renditions"):
                    if isinstance(data.get(key), list):
                        renditions = data[key]
                        break
            elif isinstance(data, list):
                renditions = data

    # -- 2. byte-range fetch of every rendition URL -------------------------
    print("\n=== rendition byte tests (bearer only, Range %s) ===" % RANGE, flush=True)
    for i, r in enumerate(renditions):
        if not isinstance(r, dict):
            continue
        url = r.get("url") or r.get("file") or r.get("link")
        fmt = r.get("format") or r.get("quality") or r.get("type") or "?"
        if not url:
            print("--- [%d] %s : NO URL FIELD (keys: %s)"
                  % (i, fmt, ",".join(sorted(r.keys()))), flush=True)
            continue
        req(bearer, "GET", url, rng=RANGE, tag="rendition[%d] %s" % (i, fmt))

    # -- 3. the download door -------------------------------------------------
    print("\n=== /download/ gate comparison ===", flush=True)
    dl = bp.API_BASE + "/catalog/tracks/%s/download/" % TID
    req(bearer, "GET", dl + "?quality=flac", tag="download quality=flac (bearer)")
    req(bearer, "GET", dl + "?quality=wav", tag="download quality=wav (bearer)")
    req(bearer, "GET", dl + "?quality=flac",
        extra={"X-LINK-DEVICE-ID": DEVICE_ID},
        tag="download quality=flac (bearer + X-LINK-DEVICE-ID)")
    req(bearer, "GET", dl + "?quality=flac",
        extra={"X-LINK-DEVICE-ID": DEVICE_ID,
               "X-LINK-SIGNATURE": "deadbeef" * 8},
        tag="download quality=flac (bearer + device-id + dummy sig)")

    # -- 4. media endpoint direct ---------------------------------------------
    print("\n=== /v4/media/ guesses ===", flush=True)
    if renditions and isinstance(renditions[0], dict):
        fid = renditions[0].get("id")
        if fid:
            req(bearer, "GET", bp.API_BASE + "/media/audio-files/%s/" % fid,
                tag="media/audio-files/<id>/")
            req(bearer, "GET", bp.API_BASE + "/media/audio-files/%s/" % fid,
                rng=RANGE, tag="media/audio-files/<id>/ (range)")


if __name__ == "__main__":
    main()