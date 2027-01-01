# Beatport Downloader — Roadmap

**Version:** 2.2.8 · **Updated:** 2026-12-28

## Goal

One GUI, three sources: check a playlist → the router decides track by
track where each one is best fetched (Beatport FLAC / Beatport AAC /
SoundCloud / skip) → a reviewable plan → Download → tidy files + archive,
with the PRO demo quota (10 FLAC / 50 AAC per window) respected.

## Architecture map

- **beatport-downloader.pyw** — the tkinter GUI: rows, plan table, download
  worker, archive, cookies, sign-up button, quota meter.
- **source_router.py** — `plan_rows()`: the per-track lane decision
  honoring the quota policy. Never reads the archive (it re-plans
  everything each run); SKIP only fires on quota overflow or no-match.
- **beatport_engine.py** — the Beatport lane: search → track → formats →
  download (`safe_name` "Artist - Title.ext", exact-dest skip,
  force-overridable).
- **pro_engine.py** — the PRO demo client: auth (token/cookie), `me()`,
  `demo_signup`, `pro_download_track` (its own stem skip heuristic,
  L677-693 — the thing the worker's mirror now matches).
- **signup_window.py / signup_host.py** — the in-app WebView2 sign-up
  window (its own process; the page-side harvest posts login → register,
  captures token / session cookie / license).
- **archive.txt** — per-playlist SoundCloud/YouTube id archive (append on
  download, drop when the file is gone).
- **bp-search-cache.json** — persistent Beatport search cache (7-day TTL,
  2000-key cap, atomic writes); beside the GUI, loaded at plan start,
  saved after every plan.

## The two-step Beatport flow (what Plan / Download plan are for)

1. **Plan** — routes every checked playlist track by track through the
   lanes (BP-FLAC / BP-AAC / SC / SKIP) honoring the demo quota, and
   renders a reviewable table. Double-click a WEAK row to accept/reject
   it. Writes `bp-plan-last.json`.
2. **Download plan** — executes the table: BP* rows → the Beatport worker
   (quota-checked), SC rows → the SoundCloud downloader, SKIP rows
   dropped. This is the core of the Beatport lane — you need both steps.

## Shipped (2.1.0 → 2.2.8)

- **2.1.0** — the sign-in / Test-cookies / signup arc, the no-clip audit,
  the variant-B lane row.
- **2.1.1–2.1.4** — Turnstile deepdive, option-B second window, the
  in-app WebView2 signup window, Preview.
- **2.2.0** — option C built: the in-app signup window, the harvest reads
  the register response itself, the lane row reads Auto / My Streaming /
  PRO demo.
- **2.2.1** — the signup window lives in its own process (signup_host.py
  + the result-file poll); pywebview's start() must own a main thread.
- **2.2.2** — cookie pick: only the session cookie enters the saved jar
  (a csrf value seeded as the session made the server ignore a good
  Bearer).
- **2.2.3–2.2.5** — pid-unique result file, the auto-granted license
  captured from the auth response, full folder path visible, cookie-less
  save retry.
- **2.2.6:**
  - **Redo-as-FLAC is redo-aware at every skip layer.** `run()` and
    `preview()` bypass the archive + on-disk skips when redo is on (and
    flip yt-dlp's `overwrites` True so a re-download replaces the file),
    the YouTube retry bypasses its archive checks, and the BP worker's
    scan gains `_redo_engine_hit` — an exact mirror of pro_engine's stem
    skip — as a second stage, so the engines can no longer silently beat
    the redo.
  - **Cookie row:** combo width 16→20 ("No browser cookies" is 18 chars
    and no longer clips), the file entry gains the row-1 `width=38`.
    Nothing moves.
  - **Sign-up window verdict is no longer invisible:** an in-window
    status banner narrates every step (captured → posted → login
    rejected → switching → creating → session captured), a failed
    register (429 and friends) shows the server's own error with a
    **Retry** button instead of ending the harvest silently, and the host
    tees its prints (and any crash traceback) to
    `bp-signup-host-<pid>.log`.
- **2.2.7 — this round:**
  - **One download button.** The day-one Download button now does both
    jobs: a plan pending → it fetches the plan (the router card's
    separate "Download plan" button is gone — one button, one label);
    no plan → the classic direct download, unchanged. The scorecard
    label ends "press Download to fetch" after a plan and resets to
    "No plan yet" once a fetch completes; a cancel or error keeps the
    plan so Download resumes the fetch (the skips make the resume
    cheap). Download pressed mid-plan says "a plan is being routed"
    instead of racing the planning thread.
  - **Card header rename:** "Beatport router" → "Playlist source:" —
    the redundant "Source:" prefix label went with it; the radios keep
    their tooltips.
- **2.2.8 — this round:**
  - **Persistent search cache.** Beatport searches now persist in
    `bp-search-cache.json` beside the GUI — 7-day TTL, 2000-key cap,
    atomic write, corrupt/half-written file ignored, in-memory entries
    win over disk on merge. Restart the app or re-plan the same
    playlist and the searches are free: no API calls, no throttle
    sleeps. The cache is compartmented per lane, so switching lanes
    re-searches instead of serving the wrong lane's rows.
  - **Search fan-out.** Plan-time searches pre-fill on 3 workers
    behind one rate bucket spaced by the existing `bp_throttle`
    (0.5 s) — same rate limit as serial, the workers just stop
    sleeping while a search is in flight. The serial decision loop
    (quota, tiers, WEAK-pending, overflow) is untouched; it finds the
    searches already done. A failed pre-fill stays uncached, so the
    serial loop re-runs it the old way. Retry plans share the same
    cache and the same fan-out.

## Open items

- [ ] **GUI-level sign-up re-test** with the user's own account. The
      register 429 is a server-side rate limit ("try again later") — wait
      it out, then press **Retry** in the window (no restart needed). The
      host log shows every step if it stalls again.
- [ ] **Redo verification** on a copied playlist folder: expect
      "Redo as FLAC: archive + on-disk skips bypassed" + every track
      re-downloaded, with the FLAC matches upgraded via the BP worker.
- [ ] **Quota meter verification** — 10 FLAC / 50 AAC per window, daily
      reset, the counter label.
- [ ] **Plan-preview WEAK confirm** — double-click accept/reject on a
      weak row.
- [ ] **Credential policy (decided — document and keep):**
  - **Saved:** the session (Bearer token + session cookie, license
    `public_id`, email) in the PRO session file. That is what
    authenticates every API call after login.
  - **Not saved:** username/password — deliberate. Nothing needs them
    after login (the token *is* the credential), Turnstile gates the
    login form anyway, and a plaintext password on disk is a liability
    with zero functional gain. Re-authenticating = press Sign up again;
    the harvest tries login first, so an existing account signs in
    instead of re-registering.

## Known sharp edges

- **Register 429:** server-side rate limit from repeated attempts; wait
  it out, then Retry in the window.
- **Fresh-token wait:** after a login-401 the harvest waits for the guard
  to re-arm the slot with a fresh register token; if the guard never
  re-renders it can spin up to ttl−60 (the main loop posts register
  anyway once the slot shows a register token).
- **Mirror-miss residual:** if `_redo_engine_hit` misses but the engine
  still skips, the engine logs "already on disk, skipped" — visible, not
  silent.
- **Preview under redo:** preview reports "would download" for everything
  (it mirrors the real run's bypassed skips); it does not download.

---

# Archive — the engine era (2026-12-26)

> Kept verbatim: the Beatport API discoveries (the `/download/` endpoint,
> LINK OAuth, the token rotation rules) still govern `beatport_engine.py`
> and `pro_engine.py`. The GUI-era roadmap above supersedes the "next
> phase" list.

# Beatport Lossless Roadmap

Goal: full-quality files (FLAC/WAV) from Beatport account `yep67` via API — not the 128k stream.
Test track: 29160429 (Anderex/SLVL, ISRC GBKQU2650099, 226,312 ms).
Trial `bp_link_pro_plus_2` active in_trial until 2027-01-24.

> **STATUS 2026-12-26 21:45 — ENGINE v0.2.0 INTEGRATED · EXTENDED-MIX PREFERENCE LIVE · E2E VERIFIED.**
> `beatport_engine.py`: LINK-token mode (`X-LINK-DEVICE-ID` + libbeatport UA on every call), auto-refresh with rotation, extended-mix preference resolver (search-based, slug + artist-set matched, fail-safe), `--locker` / `--list FILE` / `--refresh-token` / `--no-extended-pref` CLI, plain-first CDN fetch with Bearer fallback + `BPError` wrap, dict-uri artwork unwrap + baked-in art skip. E2E: `--track 29160429` → swap → #29048199 → `C:\Music\Anderex, SLVL - Don't Rip My Kick B tch (Extended Mix).flac` (36,728,420 B, **249.0 s** = 249,000 ms Extended, ISRC GBKQU2650456, 1× baked mjpeg, ffprobe-verified). Token rotated 21:29 → expires ~07:29 Berlin 27.12; **rekordbox holds the dead pre-rotation RT → one UI re-link needed.**

> **STATUS 2026-12-26 21:12 — CAPTURE SUCCESS · FIRST LOSSLESS FLAC DELIVERED · CLEANUP DONE.**
> Chain: mitmproxy capture → native LINK OAuth (system browser + loopback :55001) → locker token + `X-LINK-DEVICE-ID` → `GET /v4/catalog/tracks/{id}/download/` → presigned whole-file FLAC URL → `C:\Music\Anderex_SLVL_29160429_lossless.flac` (31,831,742 B, FLAC 44.1/16, 226.312517 s, ISRC GBKQU2650099, ffprobe-verified, 2.5 s download).

## Done (verified)

### Lossless delivery (2026-12-26)

- **`/download/` endpoint cracked** — `GET /v4/catalog/tracks/{id}/download/` + `Authorization: Bearer <locker>` + `X-LINK-DEVICE-ID: e0e45d57-…` + UA `libbeatport/v2.8.3` → 200 `{"location":"https://assets.beatportprod.com/flac-44100hz/…flac?Expires=…&KeyName=beatport-signing-key&Signature=…","stream_quality":".flac"}`. **Presigned whole-file URL, ~1 h validity (Expires param), no auth headers or decryption needed to fetch.**
- **E2E FLAC** — `C:\Music\Anderex_SLVL_29160429_lossless.flac`: 31,831,742 B; ffprobe: FLAC 44100 Hz/16-bit stereo, 226.312517 s, 1125 kb/s, mjpeg cover art; tags: isrc=GBKQU2650099, title "Don't Rip My Kick B*tch (Original Mix)", artist Anderex/SLVL, label Intents Records, bpm 160, encoder=Beatport, comment=Purchased at Beatport.com.
- **Native LINK OAuth captured** (20:04–20:08): rekordbox opens `api.beatport.com/v4/auth/o/authorize/?client_id=XPWwxtMdC1rwqX3RXTgstwUCnNg9DT4j7fj2NvOW&response_type=code&redirect_uri=http://localhost:55001/redirect.html` in the system browser (Firefox); user signs in at account.beatport.com; code returns to the loopback listener; `POST /v4/auth/o/token/` (grant_type=authorization_code, UA libbeatport/v2.8.3, X-LINK-DEVICE-ID) → 200: access `sGOdO795xa7mUnPWJP24P12HBgkidu` (expires_in 36000 → **~07:07 Berlin 27.12**), refresh `wbBn4Wqve5mFt2JEcdjtjcPGdjClO4`, scope `app:locker user:dj`, application_id 12, subscription `bp_link_pro_plus_2`, person_id 11349503. Saved `_probe\beatport-tokens-link.json`.
- **Introspect** `/v4/auth/o/introspect/` 200: features incl. `needledrop`, `cdnfulfillment-link`, `fulltrackplayback`, `redownload`, `ondemandencoding`, `estracks`, `esreleases`.
- **`/my/license/` 200** — the gate was the **locker token + device header, NOT the key value** (the ~40 static guesses failed on auth, not on key). Real `client_public_key`: 2048-bit, modulus `wshm8zrT61JUv/r6UYlq…` (**differs** from RE-extracted `rb_license_pub.pem` `0qWeU4ls…`). Response: 1953 B `license` blob (base64url) + 256 B `signature` (base64). Full bodies: `_probe\p91_bodies.txt`.
- **`/my/streaming-quality/`** GET 200: medium/high/lossless all `available:true` (current was high); `PATCH {"quality":"lossless"}` → **204** (lossless now current).
- **Stream/CDN rendition map** — stream endpoint always returns the 128k m3u8 regardless of quality setting (preview rendition); m3u8 = media playlist, AES-128 (`EXT-X-KEY` per-rendition key file + IV), 5.0155 s segments; `.256k.aac.m3u8` exists on CDN (200); `.flac`/`.lossless` CDN paths → 404 — **FLAC only via `/download/` whole-file**.
- **`/my/downloads/`** GET 200, count 0 (empty until tracks are actually downloaded in rekordbox).

### Engine integration — beatport_engine.py v0.2.0 (2026-12-26 ~21:15–21:45)

- **LINK-token mode** — `beatport-tokens-link.json` (APP_DIR = canonical; `_probe` copy = historical capture) loaded alongside the engine bundle; `X-LINK-DEVICE-ID` + UA `libbeatport/v2.8.3` on the refresh POST and on every API call (`_api_headers()` used by `api_get`/`introspect`); LINK-mode log line on client init; `expires_at` fallback derived from `captured_at`+`expires_in` when the bundle lacks it.
- **Auto-refresh with rotation** — module-level `refresh_token(bundle, path, log)`: `POST /v4/auth/o/token/` grant_type=refresh_token → 200, **new access + rotated refresh** (probe94/95: old RT → 400 invalid_grant instantly — rotation is single-use, **last refresher owns the pair**). `--refresh-token` CLI.
- **Extended-mix preference** (`prefer_extended=True` default; `--no-extended-pref` disables) — `find_extended_version()`: search the requested title (per_page=50) → filter same slug + **identical artist-id set** + normalized-title match → rank 0 exact "extended mix" / 1 contains / 2 other → swap only if the best outranks the requested; re-fetch full meta of the winner; **fail-safe** (any search/API failure → keep requested). Rationale: slug alone groups remixes; the artist-set filter excludes them; only extended mixes can ever win. Beatport-only lane — SC/YT untouched. `requested_tid` recorded in results for swap bookkeeping.
- **Bulk loop** — `--list FILE` (strips `#` comments, URL-or-id lines, dedup preserving order), `--locker` (paginated `/my/beatport/tracks/` with rekordbox-pane params; **empty until tracks are actually downloaded through rekordbox** — friendly message + exit 2 when empty), `download_many(prefer_extended=…)` pass-through.
- **CDN fetch hardened** — `_fetch_to_file`: plain-first, Bearer retried on 401/403 (probe97: all 6 header combos 200 on the same presigned URL — a Bearer'd fetch 401'd once transiently in-engine); transport errors wrapped in `BPError` (a raw `HTTPError` used to escape `download_many`'s catch → full traceback). Presigned URL ~1 h validity → re-resolve `/download/` per fetch.
- **Artwork** — track-detail `image` is a **dict** `{"uri":…, "dynamic_uri":…, "id":…}` (not a string; `image_bytes` looked for `url`/`uuid` → None); unwrap `uri`. Beatport **bakes cover art + native tags into the served FLAC** (`encoder=Beatport`, comment "Purchased at Beatport.com", fileowner, track_url, label_url…) → `_has_attached_picture()` guard skips engine art when the file already carries one (no duplicate APIC).
- **Misc** — `cmd_search` results key `tracks` (was `results`); `track_title` strips trailing space (API name ends with one → double space in TITLE); `resolve_download` normalizes `stream_quality` ".flac" → "flac".
- **Verified 2026-12-26 21:31–21:40** — py_compile clean; `--whoami` (LINK-mode line + account JSON, user yep67); `--refresh-token` (200, rotated, bundle rewritten, expires_in 36000); E2E `--track 29160429 --quality lossless` (swap → #29048199, 36,728,420 B, 249.0 s, ffprobe + tags); `--force` re-run (art-skip line, single mjpeg, single-space TITLE); `--track 29048199` (dedup skip, no swap); `--list` (comment/URL/dedup → 2 ok); `--locker` (0 + message, exit 2); `--search` (tracks-key fix, 5 results).

### Capture infrastructure (2026-12-26)

- **mitmproxy capture** — system proxy 127.0.0.1:8888 + mitmdump (addon `p90_addon.py` → `p90_flow.txt`, 998,678 B) + rekordbox launched with proxy env. Full bodies decrypted; complete record kept.
- **mitmproxy root cert** imported (silent .NET + user Yes; thumbprint `6AABC5CA0F1F625F67233D77E75BECC41AAB0384`); Firefox HSTS block on api.beatport.com = Firefox loads the Windows root store at *startup* — resolved by cert import + Firefox restart.
- **Agent auth TLS fixed** — rekordbox launched with `NODE_EXTRA_CA_CERTS` + `NODE_TLS_REJECT_UNAUTHORIZED=0` → the Gigya `auth/token` loop (failing ~1 s with "unable to verify the first certificate") stopped; `rbtkn`/`rb_rtkn` rewritten 20:59:45. Agent asar sets no strictSSL itself (all 7 hits are request-lib internals).
- **256k assembly pipeline** — probe81-89: `[16B static IV][AES-128-CBC]` segments; `C:\Music\Anderex_SLVL_256k_test.aac` (7,313,696 B, 258 kb/s AAC-LC). Rendition key files all 200 under stream signature; flac.key=`50ef0281f8d58fdab7bc1f3b5874aa6f` (moot for lossless now — whole-file download).
- **djapp OAuth token** `_probe\beatport-tokens-djapp.json` (scope app:djapp user:dj, expires ~03:45 26.12).
- **master.db** opened via recovered SQLCipher key (p85_db.txt): 48 tables, Beatport = cloud-sync only, no license table.
- **rekordboxAgent asar** (104 MB): analytics/cloud only, zero Beatport refs; LINK = native libbeatport in rekordbox.exe. Agent API port 30001.

## Cleanup obligation — DONE (2026-12-26 ~21:12, all verified)

1. **Delete mitmproxy root cert** ✓ — `certutil -user -delstore Root 6AABC5CA0F1F625F67233D77E75BECC41AAB0384` (user clicked Yes on the Root Store dialog); verified empty in CurrentUser\Root **and** LocalMachine\Root. (Memory: mem_04ac71a2d943)
2. **Kill mitmdump** ✓ (was PID 40596) — process gone.
3. **Revert system proxy** ✓ — ProxyEnable=0, ProxyServer="" (matches `_probe\p90_proxy_old.txt`).
4. **Smoke test** ✓ — direct curl api.beatport.com → 302, no proxy.
   - Kept deliberately: cert *files* in `C:\Users\Luka\.mitmproxy\` (harmless, reusable), `p90_flow.txt` (998 KB capture record), `p91_bodies.txt`.
   - Optional tidy still open: remux `C:\Music\Anderex_SLVL_256k_test.aac` (strip 5A filler), delete `_probe\seg256\` dumps.

## Next phase (open)

- **rekordbox re-link (one click)** — the 21:29 rotation killed the RT rekordbox holds (`wbBn4…` → 400 invalid_grant); next time its Beatport pane refreshes (~07:07 or on demand) it re-runs the LINK flow. Engine bundle (`Beatport Downloader\beatport-tokens-link.json`) is canonical until then.
- **Token watch** — LINK token expires ~07:29 Berlin 27.12 (rotated 21:29); engine auto-refreshes on 401, or `--refresh-token`; whichever refreshes last owns the pair. djapp token ~03:45 (separate lane).
- **Duplicate in C:\Music** — `…Btch (Extended Mix).flac` (04:23, 34,749,482 B, camelot KEY 11A, 2× mjpeg — earlier GUI bp-v0.2.2 output) vs engine `…B tch (Extended Mix).flac` (36,728,420 B, 1× baked mjpeg, Beatport native tags). Same ISRC GBKQU2650456, same 249.000023 s. User picks a keeper.
- Optional: capture rekordbox's own `/download/` flow (right-click → download in rekordbox) for the client-side usage pattern.
- Optional tidy: remux `C:\Music\Anderex_SLVL_256k_test.aac` (strip 5A filler), delete `_probe\seg256\` dumps.

## Watch items

- LINK token `VJmKmc…` (rotated 21:29 26.12) expires ~07:29 Berlin 2026-12-27 → engine auto-refreshes on 401 (rotation: old RT dies instantly); or `--refresh-token`; or re-link via rekordbox UI. Canonical bundle: `Beatport Downloader\beatport-tokens-link.json`. **No proxy needed anymore**: direct browser sign-in works; the HSTS/cert trouble only happened *because* of the proxy.
- Presigned FLAC URLs expire ~1 h (Expires param) — re-request `/download/` per fetch.
- Engine import: `sys.path.insert(0, r"E:\Strata Workspace\Beatport Downloader")`; probes `_probe\bp_probeNN.py` → `pNN.txt`.
- Credentials: `yep67` / `ehvyc1pT0pbTs8` (hardcoded in `_probe\bp_probe4.py` etc.; memory mem_610b2be74453).