# engines.md — engine-module facts for the Rust rewrite

Source of truth: `reference\` (read-only). Line numbers = `reference\<module>.py` unless stated.
pyw call sites = `reference\beatport-downloader.pyw` (14,347 ln; grepped, never read whole).

Two lanes: **lane 2** = own Beatport Streaming account via api.beatport.com/v4 (`beatport_engine`);
**lane 1** = beatport-downloader.com PRO demo tier (`pro_engine`). `bp_match` gates SC/Spotify
entries against both; `source_router` turns gate tiers into plan rows (source/format/quota).
`scyt_match` is the YouTube/SoundCloud scorer the gate orders by; `clean_core` is the shared
title-cleaning rule library (also used by Rekordbox Library Fixer).

---

## 1. beatport_engine.py (1,696 ln) — lane 2: Beatport v4 client + downloader

**Role.** Self-contained OAuth client + download pipeline for Beatport's own v4 API.
Scrapes the public API client id from the docs page, runs the full login/exchange chain,
keeps a rotating token bundle on disk, and downloads tracks (direct file w/ quality ladder,
HLS fallback via ffmpeg), tags them (mutagen), and probes them (ffprobe). Docstring framing:
"lane2 engine" behind `BeatportDownloaderGUI/0.2.0` UA.

**Public API.**
- `scrape_client_id(timeout=30)` L270 — docs page → `/static/btprt/<hash>.js` → `API_CLIENT_ID` regex L91.
- `_client_id_with_fallback(log)` L323 — cache file first, scrape on miss.
- `login(username, password, client_id=None, path=TOKEN_FILE, log)` L407 — POST `/auth/login/` (sessionid cookie) → GET `/auth/o/authorize/` no-follow 302 (REDIRECT_URI = `/auth/o/post-message/` L96) → `?code=` → POST `/auth/o/token/`.
- `refresh_token(bundle, path, log)` L463 — POST token w/ grant_type=refresh_token; **rotation**: new refresh token replaces old.
- `ensure_token(username, password, path, force, log)` L499 — load file, refresh if stale, else full login.
- `class BeatportClient` L532 — `api_get` (401 → refresh → retry once), `search`, `track(tid)`, `download_info(tid, quality)`, `stream_info(tid)`, `audio_files(tid)`, `images(tid)`, `release_tracks`, `chart_tracks`, `playlist_tracks`, `artist_tracks`, `genre_top`, `top_tracks`, `my_account`, `streaming_quality`, `locker_tracks`, `introspect`, `image_bytes(uuid, size, auth-then-plain)`.
- `safe_name(s, limit=180)` L733 — strip `_BAD_FN_CHARS` L729; `artist_names` L739, `track_title` L744, `build_filename(meta, ext)` L752 → `"Artist - Title.ext"`.
- `find_extended_version(client, meta, log)` L774 — same-slug siblings, `_mix_rank` L764 (0 Extended Mix / 1 contains "extended" / 2 other); never raises.
- `find_ffmpeg(override)` L827 / `find_ffprobe(override)` L839 — APP_DIR\ffmpeg\bin → `FFMPEG_LOCATION`/`FFPROBE_LOCATION` env → PATH (ffprobe also falls back to sibling of ffmpeg).
- `ffprobe_report(path, ffprobe)` L859 — codec/sample-rate/depth/duration JSON, CREATE_NO_WINDOW (2.2.40); `probe_line` L888 humanizes.
- `_tagging(meta)` L914 / `tag_file(path, meta, art_bytes, log)` L955 — best-effort, never fatal. FLAC: Vorbis comments + base64 `metadata_block_picture` (mutagen 1.48). MP4: `\xa9nam` etc., `MP4Tags()` built empty + `.update()` (DictProxy trap, B9 comment L1037). MP3: ID3v2.3 frames. Comment field carries remixer/label/isrc/key/bpm.
- `_fetch_to_file(url, bearer, dest, hooks, ctx)` L1099 — plain GET first, Bearer retry on 401/403 (assets.beatportprod.com transient-401 fix); `.part` + `os.replace`.
- `resolve_download(client, tid, quality)` L1148 — quality ladder step-down on 403/404/402/409 (`QUALITY_LADDER` L99: lossless>high>medium>medium-hls).
- `_hls_pick_best` L1172 / `hls_download(client, tid, stream_info, dest_base, ...)` L1191 — ffmpeg `-c copy`, master/best-rendition × auth/plain attempts, HLS_TIMEOUT 900.
- `_has_attached_picture(path)` L1241 — mutagen lazy; skips 2nd APIC write.
- `download_track(client, tid, folder, quality="lossless", hooks, meta, prefer_extended, force)` L1260 — skip-if-exists>0B → resolve → direct-or-HLS → ffprobe → art → tag; returns result dict.
- `download_many(client, tids, folder, quality, hooks, ...)` L1357 — catches BPError/APIError only.
- `track_id_from_url` L1384 / `release_id_from_url` L1389 — `/track/<slug>/<id>` regexes L120-121.
- Errors: `BPError` L128, `AuthError` L132, `APIError` L136, `TrackNotFoundError` L145, `QualityGateError` L149.

**External touchpoints.**
- HTTP: `https://api.beatport.com/v4` — `/catalog/search/`, `/catalog/tracks/<id>/` + `download/?quality=`, `stream/`, `audio-files/`, `images/`; `/catalog/releases|charts|playlists|artists/<id>/tracks/`; `/catalog/genres/<gid>/top/<n>/`, `/catalog/tracks/top/<n>/`; `/my/account/`, `/my/streaming-quality/`, `/my/downloads/`, `/my/beatport/tracks/`; `/auth/login/`, `/auth/o/authorize/`, `/auth/o/token/`, `/auth/o/introspect/`; docs page for client-id scrape; `geo-media.beatport.com/image_size/<size>/<uuid>.jpg` for art.
- Files: `beatport-tokens.json` L110, `beatport-tokens-link.json` L111 (LINK mode: link_device_id + `X-LINK-DEVICE-ID` header + libbeatport UA), `beatport-client-id.json` L112; `.part` temp files.
- Subprocess: ffprobe (JSON report), ffmpeg (HLS remux).
- Constants: THROTTLE_MIN 0.5 L114, RETRY_ATTEMPTS 4, RETRY_BASE_WAIT 2.0, TIMEOUT 30, HLS_TIMEOUT 900; `_LAST_TS = [0.0]` L186 module-global throttle, `throttle()` L189.

**pyw drives it.** Optional import `_bpe` L76 (try/except). Login worker `_bpe.login(...)` L7857 (background thread). Artwork: `BeatportClient.image_bytes` L10062-69. Lane dispatch: `_bpe.download_track(clients["stream"], str(tid), folder, quality="lossless"|"high", meta=meta, hooks, prefer_extended=False, force)` L11007. Plan path: `_sr.plan_rows` → `bm.resolve_lanes` → internal `BeatportClient` construction.

**Tests.** `test_bp_match.py` pins `lane2_row` (v4 shape → row), search windows (`_STREAM_PER_PAGE=100` vs pro 25), live-lane smoke (≥80% durations parsed). No dedicated engine test file.

**Rust port notes.**
- Stateful: token file is the single source of truth; **refresh rotation** means the last refresher owns the pair — serialize refreshes or CAS the file.
- `_LAST_TS` throttle is a module global, not thread-safe; pyw relies on router's `_RateBucket` above it.
- `api_get` 401-refresh-retry: one retry only; a second 401 is a hard AuthError.
- urljoin trap: API returns root-absolute paths; `urljoin(API_BASE, path)` only.
- Cache-bust `?_=ms` on some GETs.
- Skip heuristic: exact target filename exists and >0 B → skip (no stem scan, unlike pro lane).
- hooks contract: `log/progress/result/fail` + ctx dict; `.part`+rename atomicity worth keeping.

---

## 2. pro_engine.py (1,381 ln) — lane 1: beatport-downloader.com PRO client

**Role.** Client for the third-party beatport-downloader.com PRO demo tier: session-cookie +
Bearer auth (with Turnstile-protected login/register), search, top-100 charts, quota metering,
and the sign-download → stream pipeline with FLAC downgrade chains. "lane1 PRO engine" UA.

**Public API.**
- Session: `_load_session` L125 / `_save_session` L134 (tmp + os.replace) → `beatport-pro-session.json` (cookie + token + tab_id). `_make_jar(cookie_value)` L141 pre-seeds `beatport_account_session` cookie (setdefault fix 2.2.2).
- `class ProClient` L163 — headers triple-send Content-Type + `X-Client-Tab-Id` (uuid per process L71) + PRO_UA; Bearer + `X-Session-Token` when token present; `throttle_min=0.4`; `_persist_cookie` captures Set-Cookie rotation. Endpoints: `/api/account/me`, `/api/public-config`, `/api/billing/plans`, `/api/account/downloads`, `/api/search`, `/api/beatport/resolve-url`, `/data/top100/manifest.json` + `/data/top100/<slug>.json`, `POST /api/tracks/<id>/sign-download {format, auto_fallback}`, `GET /api/tracks/<id>/preview` (no-follow 302), `/api/artwork/proxy?url=`, `queue/add`, `queue/control`, auth: `login`/`register`/`demo_signup` via `_auth_request` L328 (Turnstile translate → `ProTurnstileError`), `demo_verify`.
- `quota_view(me_obj)` L379 — field map → `{flac_used, aac_used, plan, ...}`.
- `_downgrade_chain(plan)` L402 — ULTRA/HQ plans → `[MP3_320, AAC_128]`, else `[MP3_192, AAC_128]`.
- Normalizers: `track_from_result` L414, `track_from_chart_entry` L450, `meta_from_track_dict` L472, `_meta_from_headers(hl, fallback)` L490 (`x-track-*` percent-encoded headers win).
- `_pro_fetch_stream(url, client, dest, hooks, ctx, job_id)` L536 — ≤4 attempts (STREAM_MAX_ATTEMPTS L89), chunk 256 KiB; 429 Retry-After clamp 1–120 s + jitter; `DAILY_CAP_RE` L85 → `ProQuotaError` hard halt; >64-byte sanity; IncompleteRead retries from zero.
- `_filename_from(hl, meta, ext, folder)` L621 — content-disposition `utf-8''` > `x-track-filename` > `build_filename`.
- `pro_download_track(client, track, folder, fmt="FLAC", hooks, art=True, strict, force)` L650 — plan via `me()`; chain = `[FLAC]`+downgrade or strict pin; skip heuristic 2.2.71 (both stems + requested ext present, >64 B); queue/add best-effort; sign→fetch loop with `FLAC_LIMIT_RE`-not-DAILY_CAP downgrade on sign and stream 400/402/403; tmp `.pro-stream-<tid>.part`; art via `x-track-artwork-url` → `/api/artwork/proxy`; tag_file (shares beatport_engine's); ffprobe; queue/control complete; result dict.
- `pro_download_many(client, tracks, folder, fmt, hooks, ...)` L826 — `ProQuotaError` halts the batch, `kind=QUOTA_EXCEEDED`.
- Errors: `ProError( BPError )` L96 (inherits beatport_engine!), `ProApiError` L100, `ProAuthError` L109, `ProTurnstileError` L113, `ProQuotaError` L117. Regexes: `FLAC_LIMIT_RE` L84, `DAILY_CAP_RE` L85, `TURNSTILE_RE` L86. Plan sets: `FLAC_FORMATS` L79, `ULTRA_PLANS` L80, `HQ_PLANS` L81.

**External touchpoints.**
- HTTP: `https://beatport-downloader.com` (all endpoints above); Turnstile cf token on auth.
- Files: `beatport-pro-session.json` L69; `.pro-stream-<tid>.part`.
- Subprocess: signup helper (see pyw) + ffprobe/tagging reused from beatport_engine.
- Cookie: `beatport_account_session` L70; TAB_ID uuid per process.

**pyw drives it.** Optional import `_pe` L80. Lane dispatch: `_pe.pro_download_track(clients["pro"], {...}, folder, fmt="FLAC"|"AAC_256", hooks, strict, force)` L10996; `ProQuotaError` check L11014. Signup subprocess L11158-69: `sys.executable` + signup_host, `--url PRO_BASE + "/"`, `--result bp-signup-result-<pid>.json`, `--ttl 600`, CREATE_NO_WINDOW; then ProClient rebuild + save_session L11207-33.

**Tests.** test_bp_match live-chart test uses `pe.ProClient()` top100 (t_live_chart L1009). test_source_router FakeClient mirrors `search(q, type_=...)` shape.

**Rust port notes.**
- Stateful session file, same rotation concerns as lane 2 (cookie rotation via `_persist_cookie`).
- Quota is *server-enforced*, read from `/api/account/me`; local counters are advisory. Two error classes matter: FLAC-limit (downgrade) vs daily-cap (halt batch).
- Sign→fetch is a loop with format downgrade *inside* it; 429 slot-retry ≤4 with jittered Retry-After.
- Skip heuristic differs from lane 2 (stem-scan, not exact-name) — two rules to port.
- `ProError` subclasses `BPError` from beatport_engine — error hierarchy crosses modules; Rust should model one error enum.

---

## 3. bp_match.py (1,207 ln) — the match gate

**Role.** Decides "does this SC/Spotify entry correspond to a Beatport track?" Runs
entry-title cleanup, credit splitting, per-lane search with caching and recall retry, then a
tier gate (EXACT/STRONG/WEAK/NONE) over candidate rows using identity, remix, duration, year,
ISRC and BPM evidence. Uses `scyt_match` only for candidate *ordering*.

**Public API.**
- Constants: `LANE_PREFS` L142 (auto/stream/pro), `_LANE_ORDER` L143, `DUR_OK = 10.0` L148, `DUR_NEAR = 45.0` L149, `_YEAR_RE` L150.
- `parse_duration(v)` L160 — "4:09"/ms/float tolerant.
- `clean_entry_title(entry)` L194 — NFKC + forced freedl strip + leading-sep drop + " by <own author>" suffix drop.
- `split_credit(title)` L233 — bracket-depth dash split, credit ≤80 chars w/ alnum; `resolve_credit(entry)` L258.
- `build_query(entry)` L271 — credit dedupe, 2.2.58 author fallback.
- `cache_key(entry)` L295 — (credit, title), edit-groups dropped.
- Row normalizers: `lane2_row(r)` L325 (v4 shapes: length "4:09"/length_ms, camelot dict→"11A", image{uri}, channel=artist), `pro_row(r)` L404, `_dedupe` L417.
- `resolve_lanes(lane_pref, log, token_path, ...)` L434 — pro always tried; stream iff token file exists.
- `search_candidates(entry, lane, clients, cache, log, bucket)` L530 — lane order, `bucket.wait()` per request, `_STREAM_PER_PAGE=100` L472 window-drift fix, bare-title retry merge (`_title_recall` L487 / `_title_only_query` L505 / `_needs_retry` L515), degraded pool fallback.
- Gate internals: `_credit_state` L608 (full/partial/token/title/title_partial/unknown), `_tokens_in` L642, `_row_years` L648 (raw-title regex), `_mix_groups` L662 / `_edit_names` L674, `_mix_kind` L693 (ext/orig/radio/plain), `_sc_asks_edit` L706, `_title_exact` L715 (year-strip pre-fold, vocab strip, group-superset rule), `_eval_candidate` L752 (identity via `sm._same_song` on title cores w/ artist_context=credit; remix aligned/conflict/bare/not_asked; duration ok/near/off; year; isrc; bpm), `_tier_of` L835 (EXACT/STRONG + WEAK rules A' title_exact+author_ok+1-word guard / B' labelled mismatch; unknown credit caps WEAK).
- `gate(entry, candidates, sc_dur)` L907 — yt_match_candidate for ORDERING only (try/except); author vouch; credit pool filter; sel_key sort; extended-sibling swap §3.4.1 w/ ≥br_dur−15 s guard (2.2.58); edit_mismatch label; reason string; `chosen_variant` incl. genre/key/artwork_url (2.2.83).
- `match_bp(entry, lane, clients, cache, log)` L1131 — search + gate wrapper; returns tier/query/n_candidates/gates/chosen_variant/edit_mismatch/lane/reason.

**External touchpoints.** No HTTP of its own — drives `bpe`/`pe` clients passed in (or resolves lanes via token files). Imports `scyt_match` as `sm` L131-138: `_norm_title`, `_tokens_in`, `_identity_tokens`, `_same_song`, `yt_match_candidate`, `clean_freedl_title`. `DUR_OK` is **mutated at plan time** by source_router L388.

**pyw drives it.** Import `_bm` L72. `resolve_lanes` L7669 + L14206; `plan_rows`/`_summarize` via router L7957/L13712/L14211; gate reached through `match_bp` inside `plan_rows`.

**Tests.** test_bp_match.py (custom runner, PASS/FAIL/SKIP, NetSkip for missing lanes): offline — t_parse_duration, t_lane2_row, t_titles (split/resolve/clean), t_resolve_lanes_absent, t_search_candidates (fakes pin page windows 100/25 + dup rows), t_lazarus_trap (bare-title retry), t_leet, t_duration_arbitration, t_djmix, t_year_gate, t_near_dupes, t_tier_matrix, t_edit_mismatch, t_corpus_offline (97-row TSV corpus, credit resolution), t_weak_evidence_gates (A'/B'), t_ext_sibling_swap, t_embedded_credit, t_title_retry; live — t_live_lanes, t_live_anderex, t_live_chart, t_live_anthem, t_live_corpus.

**Rust port notes.**
- Pure decision logic over (entry, rows) — the easiest module to port; state lives in the cache dict (caller-owned, lane-nested).
- `DUR_OK` global read at call time: router sets it per plan. Model as a gate-config struct field.
- Gate ordering uses yt_match_candidate but tiering does NOT — ordering-only dependency (can fail → still gates).
- Extended-sibling swap can re-pick the chosen track; guard is duration-based.
- Reason strings are user-visible; port them verbatim if the GUI shows them.

---

## 4. scyt_match.py (964 ln) — SC/YouTube scorer + title cleaning

**Role.** Extracted-from-pyw scorer deciding which YouTube/SoundCloud candidate matches an
entry (coverage+precision score with channel-authority bonuses), plus the title-cleaning stack
(freedl strip, premiere strip, YT junk) and the uncensor engine (curated map + embedded
frequency dictionary). Shared with bp_match and the pyw.

**Public API.**
- Identity core: `_norm_title` L43, `_IDENTITY_TRANSLATE` L58, `_identity_tokens` L79, `_same_song(sc_title, yt_title, artist_context)` L94 (1-token+artist_context path; named-remix-group guard; ≥2-token subset floor).
- Author/credit: `AUTHOR_STOPWORDS` L140, `_artist_aliases(credit)` L190 (`_ARTIST_SPLIT` L187), `_tokens_in` L199, `_credit_in` L212 (full / partial ≥half 2+ tokens), `_is_own_channel(channel, author, artist)` L226.
- Edit vocabulary: `EDIT_WORDS` L148, `_drop_edit_only_groups` L153, `FAMILY` L166, `_named_remix_groups` L170; `VERSION_QUALIFIERS` L244, `_missing_version_qualifier` L249.
- `yt_match_candidate(sc_title, author, artist, candidates, sc_dur)` L256 — score = 0.55·coverage + 0.25·precision; own-channel +0.25/+0.20 (+0.10 personal), Topic +0.10, uploader_exact +0.10, credit full +0.20/+0.15, partial +0.10, absent ×0.6 unless same_rec (tokens equal + ≤3 s); dur ±5 s +0.05; >45 s reject unless own channel ×0.9; tie-break (score, uploader_exact, duration); ranked list.
- Cleaning: `FREEDL_*` regexes L393-428, `YT_JUNK` L432, `clean_yt_title` L438, `strip_premiere_label` L462; `_DEFAULT_CATS` L480 all-False (2.2.13) + module-global `_CLEAN_CATS` L483, `_active_clean_cats` L485, `_set_clean_cats` L489; `_core_clean_title(title, force_freedl)` L496 (delegates `clean_core.clean`, force_freedl adds freedl); `clean_freedl_title` L514 → core or `_clean_freedl_title_legacy` L532 (wrapper-pair scanner + NFKC-when-filename-safe rule).
- Uncensor: `CENSOR_CHARS "*＊#!"` L626, `CURATED` map L633 (~30 entries), `_build_curated` L654 → `_CURATED_RX` L672, `_match_case` L680 (casing restore), `_WORDS_CACHE` L692 (zlib+base64 top-5000 list, `_WORDS_B64` L801), `_NEVER_TOKENS` L697 (slur guard), `uncensor_title(title, max_asks=6)` L716 → (new_title, asks) — curated pass then dict fallback (≤2 censor chars, "!" excluded; ambiguity → asks list w/ context windows L791-799); `_uncensor_fold` L957 (deterministic identity fold for skip-checks after rename).

**External touchpoints.** None at runtime except `_cc` (clean_core) import when `_CLEAN_CATS` has any True; embedded word list (no file I/O). Module-global state: `_CLEAN_CATS`, `_WORDS_CACHE`, `_CURATED_RX`.

**pyw drives it.** Optional import `_sm` L64; rewiring block L3927-3941 execs the module source into globals with skip set `{"os","re","sys","base64","zlib","unicodedata","_cc"}`. **Gotcha:** `_sm` name is shadowed by a source_mode string at L6752 — references after that point use the raw globals.

**Tests.** test_scyt_match.py — *differential* F1 acceptance: [1] BOUNDARY (AST: every gen.TARGETS def/const present in the pyw region), [2] CONTAINMENT (imports within allowlist; regex/mapping consts equal), [3] PAIRED corpus run (module fn vs pyw-original fn on TSV corpus: yt_match_candidate, _same_song, _missing_version_qualifier, _tokens_in, _artist_aliases, _credit_in, _is_own_channel, _identity_tokens, _active_clean_cats/_CLEAN_CATS state machine), [4] SPOT. Any divergence = FAIL.

**Rust port notes.**
- Pure functions except `_CLEAN_CATS` (mutable global set by pyw at runtime) and lazy caches. Port cats as a config struct.
- Weights/bonuses are hard-coded floats — corpus tests pin them; port the constants table exactly.
- Uncensor needs the embedded word list (port the base64 blob or ship the TSV) and the NEVER_TOKENS guard; asks list is GUI-facing.
- `_same_song` is the identity backbone used by bp_match — port first.

---

## 5. source_router.py (671 ln) — plan/policy layer

**Role.** Turns entry lists + gate results into a plan: per-row source (BP-FLAC/BP-AAC/SC/SKIP),
format, quota cost, WEAK-confirm pending flags; owns the policy knobs, quota metering, overflow
resolution, the parallel search pre-fill, and the plan document/report.

**Public API.**
- Constants: `SOURCE_MODES` L108 (auto/bp_first/sc_only/bp_only), `OVERFLOW_STEPS` L110 (aac/sc), `LEGACY_OVERFLOW` L112 (rev-3 preset migration), `SUBFOLDERS` L113, `DEFAULTS` L115 (source_mode, bp_lane, auto_weak, weak_edit_sc, duration_tol 10.0, bp_throttle, bp_only, bp_overflow, subfolder, quota_used {flac,aac}, quota_flac_limit 10, quota_aac_limit 50).
- `default_policy()` L144, `normalize_steps(raw)` L148 (preset strings → lists, unknown members dropped), `normalize_policy(policy)` L161 — enum validation (ValueError on bad source_mode/bp_lane/subfolder), type coercion, derived `strict = not bp_overflow` L189.
- `_split_entries(payload)` L193 — list or `{"playlist":..,"entries":..}`.
- `_sc_row(idx, entry, reason, pol, day, drm_yt)` L205 — SC-path row (format "best", sc_yt_expected from entry drm flag).
- `_route_bp(idx, entry, res, pol, quota, state, consume)` L216 — lane≠pro → BP-FLAC unmetered; pro: FLAC quota → consume; full → overflow aac (own 50/day) → sc → SKIP ("returns next window"); `consume=False` computes pending-WEAK impact without consuming.
- `class _RateBucket` L277 — lock + `_next` slot; `wait()` sleeps outside the lock. Spaces *requests* globally.
- `_prefill_searches(entries, pol, lanes, sub_cache, log, workers)` L302 — Phase A: dedupe by cache_key, ThreadPoolExecutor `max(max(2, workers))`, progress log every total//12; failures stay UNCACHED (serial loop retries the old way).
- `plan_rows(entries, policy, clients, cache, log, auto, workers=1)` L370 — **mutates `bm.DUR_OK = pol["duration_tol"]` L388**; cache nested per lane (`"lane:"+bp_lane` L393); serial loop L409: throttle only on searched-and-uncached entries; sc_only/titleless → `_sc_row`; EXACT/STRONG → route consume=True; WEAK → edit_mismatch rule L443 (SC names an edit, BP names a different one → SC/SKIP) else auto/auto_weak consume, else pending_confirm; NONE → SC or SKIP by opt-in L474. Returns (rows, meta).
- `_summarize(rows)` L492 — Counter (bp_flac/bp_aac/sc/sc_yt_expected/skip/wait/weak_pending/no_match) + per-day spread.
- `_spread_lines` L523, `plan(...)` L533 — full doc {generated, engine_version, playlist, policy, lanes, output (subfolder + safe_name playlist hint), summary, spread, rows}; `_print_summary` L576 (incl. "≈N more windows at FLAC/day").

**External touchpoints.** Calls `bm.match_bp`/`search_candidates`/`cache_key`/`resolve_lanes`/`LANE_PREFS` and `bpe.safe_name`; ThreadPoolExecutor + time.sleep; no HTTP/files of its own.

**pyw drives it.** Import `_sr` L68. `_sr.plan_rows` L7957 (workers=3, bp_cache) + L13712 + L14211 (CLI); `_sr._summarize` L8321 + L14214; `resolve_lanes` L14206.

**Tests.** test_source_router.py t01–t15: sc_only, bp_only_skip, auto_weak, overflow (15-row batch), lane2_unmetered, quota_preset, spread, duration_tol (tier flips w/ tol), cache, json_roundtrip, drm_titleless, stream_misses, doc_fields, dead_lane2, policy_validation, edit_mismatch. FakeClient counts calls; `base_pol`/`lane_clients` builders.

**Rust port notes.**
- The only module with real concurrency: pool (workers=3 from pyw) + rate bucket + module-global DUR_OK mutation. Model: gate-config + bucket as shared state; prefill order must stay deterministic (pool.map preserves order).
- Quota counters are per-plan local; `strict` is derived, never set directly.
- Cache nesting `"lane:<pref>"` prevents serving another lane's rows under this lane's metering.
- WEAK edit-mismatch rule fires *before* auto-confirm; order matters (rows differ).
- Plan doc is JSON-roundtripped by tests — keep field names stable.

---

## 6. clean_core.py (821 ln) — shared title-cleaning rules

**Role.** The ONE rule library for title junk: nine independent category functions, each
`(s) -> (new_s, changed_bool)`, plus the shared identity fold. Used by the downloader, the
Rekordbox Library Fixer, and scyt_match's core-clean delegation. Pure — no I/O, no state.

**Public API.**
- `CATEGORIES` L42 — 9 rules w/ tier metadata (HIGH/MEDIUM) + defaults {downloader, fixer}; `LEGIT_RE` L114 guard; `DECO_SEG_WORDS` L127.
- freedl family: `FREEDL_PROMO` L150 / `FREEDL_BARE` L157 (word-boundary-guarded alternatives; FFREE typo; bare "download" only as whole pair content), `FREEDL_LONE_FREE` L164, `FREEDL_DANGLING_I` L165, `FREEDL_LEFTOVER` L166, `FREEDL_PAIRS` L169 (incl. fullwidth); `strip_freedl(s)` L233.
- buymark family: `DECO_RE` L176, `REUPLOAD_RE` L182, `BRACKET_DL_RE` L189, `THANKS_RE` L195, `DOWNLOADBAR_RE` L199, `BUY_RE` L203, `WEIRD_RE` L213; `strip_buymark(s)` L286.
- `strip_official(s)` L350 (deco segs/brackets/dash-tail helpers L318-338), `strip_promo_out(s)` L388 (PROMO_HEAD/TAIL L375-377, DISCORD L384), `strip_premiere(s)` L434 (PREMIERE_PATTERNS L416), `strip_credit(s)` L462 (fullclip source credit L459).
- uncensor: `CENSOR_CHARS` L471, `CURATED` L476, `CENSOR_LITERAL` L501, `NEVER_TOKENS` L530, `_build_curated` L537, `uncensor(s, fallback=None)` L571 → (t, changed, asks) — different signature, wired specially in `clean`.
- fold: `PRE`/`POST` tables L604/L631, `GERMAN_KEEP` L603 (äöüß kept), `ZW` L641, `SKIP_RANGES` L642 (CJK/Cyrillic/Thai → literal PRE repairs only), `KEEP_SLASH` L648 (Windows-legal slash family protected via private-use placeholders), `_LOC_TRANSLIT` L651 (æøđßłı); `fold_unicode(s)` L705.
- `fix_mangled(s)` L735 — only Ҳ/U+0338 overlay, ᒼ, fullwidth comma; never re-spaces.
- `fold_for_identity(s)` L758 — the shared "same title" definition: PRE repairs → NFKC → translit → NFKD de-combine → bracket drop → deco-seg drop → lower → non-alnum collapse. NEVER builds a path.
- `clean(title, categories, censor_fallback)` L796 — `_ORDER` L781 fixed safe order (credit→premiere→freedl→buymark→official→promoout→mangled→censor→fold); categories independent; returns (new_title, changed_category_ids).

**External touchpoints.** None (pure). Shared verbatim-ish with scyt_match's copies (regexes duplicated at scyt L393-431).

**pyw drives it.** Import `_cc` L50; `_cc.clean` call L3456; category toggles come from GUI settings via `_set_clean_cats` in scyt_match.

**Tests.** No dedicated test file in reference\ (scyt_match's differential test covers the duplicated regexes; bp_match corpus exercises clean_entry_title indirectly).

**Rust port notes.**
- 100% stateless pure functions — ideal port target; regexes are the contract (word-boundary guards exist to protect "XFREE DLX" style tokens — keep them).
- `fold_for_identity` must stay byte-identical across tools (it's the skip/archive matching backbone).
- `uncensor`'s 3-tuple signature vs 2-tuple for everything else — the composite `clean` special-cases it.
- German umlauts + Windows slash family are deliberate keep-lists; CJK skip-ranges avoid mangling.

---

## Cross-module map

```
pyw ──imports──> _cc(L50) _sm(L64) _sr(L68) _bm(L72) _bpe(L76) _pe(L80)   [all optional try/except]
pyw ──scyt rewire──> exec module source into globals L3927-3941 (skip: os,re,sys,base64,zlib,unicodedata,_cc)
pyw ──plan──> _sr.plan_rows(workers=3) L7957 ──> bm.match_bp ──> bpe/pe clients (resolve_lanes L434)
pyw ──download──> dispatch L10988-90: row.format FLAC/AAC → _pe.pro_download_track L10996 (lane pro)
                                            else               → _bpe.download_track L11007 (lane stream)
pyw ──signup──> subprocess signup_host L11158-69 → ProClient rebuild L11207-33
bpe <──errors── pe (ProError subclasses BPError)          bpe ──> scyt_match (safe_name reuse via pyw)
bp_match ──sm.──> scyt_match (_same_song, yt_match_candidate ordering, clean_freedl_title)
scyt_match ──cc──> clean_core (_core_clean_title; cats default all-off)
source_router ──mutates──> bp_match.DUR_OK (L388)        source_router ──> bpe.safe_name (plan doc)
clean_core.clean ──used by──> pyw L3456, rekordbox_sync.py, scyt_match._core_clean_title
```

**Biggest port hazards, ranked:** (1) refresh-token rotation on both lanes' token files;
(2) `bm.DUR_OK` global + `_CLEAN_CATS` global + `_LAST_TS` throttle — three module globals the
pyw mutates/relies on; (3) quota error taxonomy (FLAC-limit downgrade vs daily-cap halt) and the
sign→fetch downgrade loop; (4) the differential contract — scyt_match must stay output-identical
to the pyw region it was extracted from; (5) `ProError(BPError)` cross-module inheritance.