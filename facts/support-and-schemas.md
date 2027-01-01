# Support modules & schemas — fact sheet

Source-level facts from `reference\` (read-only) for the Rust rewrite. Call sites = `reference\beatport-downloader.pyw` (762 KB, ~14.3k lines).

> **bp-search-cache.json is NOT in reference\.** Live at `E:\Strata Workspace\Beatport Downloader\bp-search-cache.json` (22,357,334 B) with an identical copy in `Beatport-Portable\`. Pyw resolves it beside the config (`BP_CACHE_FILE`, pyw:874).

## 1. Modules

### rekordbox_sync.py — 763 lines

**Role.** Opt-in, gated sync of downloaded tracks into rekordbox's library DB. No watch-folder exists; the DB (`%APPDATA%\Pioneer\rekordbox\master.db`, SQLCipher4) is written directly. Safety gates: (1) refuse writes while `rekordbox.exe` runs, (2) timestamped backup (+`-wal`/`-shm`) before any write, (3) dry-run default on a temp snapshot copy, (4) one transaction + rollback, (5) post-write `PRAGMA integrity_check` + re-read counts.

**Key recovery.** `load_password()`: read `%APPDATA%\Pioneer\rekordboxAgent\storage\options.json` → `options["dp"]` (base64 blob) → Blowfish-ECB decrypt with published magic `ZOwUlUZYqe9Rdm6j` (chrisle/rekordbox-connect) → SQLCipher key.

**Public API.**
| fn | sig → result |
|---|---|
| `load_password()` | → key str (never printed) |
| `rekordbox_processes()` | → lowercased running `*rekordbox*` names, or None (no psutil) |
| `gate_apply_allowed(log)` | → bool; False if `rekordbox.exe` running or psutil missing; agents-only = note, not block |
| `close_rekordbox(log)` | → bool; terminate → wait 8 s → kill → wait 3 s; only `rekordbox.exe` gates |
| `backup_database(log, dir)` | → backup path `master.pre-sync-<YYYYmmdd-HHMMSS>.db` |
| `prune_backups(dir, ...)` | → (kept, removed); keep 10 newest + newest/day ×30 d + newest/month ×12 mo |
| `open_db(path, password)` | sqlcipher3 conn; `PRAGMA cipher='sqlcipher'`, `legacy=4`, `key='…'` |
| `snapshot_live_db(tmp)` | copy master.db(+wal/shm) → tmp; dry-runs never touch live |
| `stamp_now()` | `'YYYY-MM-DD HH:MM:SS.mmm +00:00'` (UTC) |
| `next_id(con, table)` | `MAX(CAST(ID AS INTEGER))+1` as str |
| `build_content_row(con, path, today)` | dict over `CONTENT_COLUMNS` (78 cols) |
| `_alphabetical_seq(con, parent, name)` | Seq slot so a new playlist lands alphabetically; shifts siblings +1 |
| `ensure_folder(con, name, log)` | folder = `djmdPlaylist` row `Attribute=1`; → (id, is_new, insert_tuple) |
| `ensure_playlist(con, name, parent, log)` | playlist = `Attribute=0`; → (id, is_new, insert_tuple) |
| `sync(files, playlist_name, parent_folder="Soundcloud Playlists", apply=False, log=None)` | report `{created[], added_tracks[], assigned[], skipped[], applied, backup, ok}` |
| `delete_playlist(name, apply, log)` | remove playlist; unassign-only when track referenced elsewhere, content row deleted when only here; files on disk never touched → `{deleted[], ok, backup}` |
| `prune_replaced(paths, playlist_name, apply, log)` | undo Redo-as-FLAC rows (old files already moved to `_replaced\`); same delete rule → `{removed[], content_deleted[], missing[], applied, backup, ok}` |
| `missing_from_playlist(files, playlist_name, parent_folder, log)` | READ-ONLY snapshot check → list of missing paths, or **None = unknown → fall back to asking** (lets GUI skip the "close rekordbox?" prompt when all present) |
| `main(argv)` | CLI: `--playlist --files… --delete NAME --apply --parent` |

**DB model touched.** `djmdContent` (78 cols; notable defaults: `FolderPath` fwd-slash norm path = identity key, `FileNameL` basename, `Title` = stem, `FileType` copied from an existing row with same ext else 1, `Length` via mutagen MP3, `UUID` uuid4, `HotCueAutoLoad`/`DeliveryControl` `"on"`, `ExtInfo` `"null"`, `StockDate`/`DateCreated` today, `created_at`/`updated_at` stamp_now, usn NULL). `djmdPlaylist` (`ID`, `Seq`, `Name`, `Attribute` 1=folder/0=playlist, `ParentID` `'root'`, `UUID`, timestamps). `djmdSongPlaylist` (`PlaylistID`, `ContentID`, `TrackNo` = running max+1, `UUID`, timestamps). Insert SQL: `INSERT_FOLDER_SQL` / `INSERT_PLAYLIST_SQL`.

**Externals/deps.** sqlcipher3, psutil, pycryptodome (`Crypto.Cipher.Blowfish`), mutagen (optional, length only); stdlib base64/glob/shutil/tempfile/uuid. Backups default `%USERPROFILE%\Desktop\Rekordbox backup`.

**pyw call sites.** Config block `rekordbox_sync: {auto_apply, parent_folder}` — default pyw:5613, load 5656–5663, read 6471, 13251, 13351 (`setdefault`). Post-download hook: thread spawn 12359; auto-apply check 13166–13174. `_rekordbox_sync_after_download` (13239–13362): `close_rekordbox` 13233, `rekordbox_processes` 13275, `missing_from_playlist` 13293, `sync` 13311, `prune_replaced` 13329, `import rekordbox_sync as rbs` 13362.

### signup_window.py — 422 lines

**Role.** Page-side library for the Beatport PRO sign-up/sign-in pywebview window. Runs in its own process (pywebview 6 `start()` needs a main thread; GUI's main thread is tkinter's mainloop). GUI's ONLY direct use: the dependency probe — `_sw.webview is not None` ⇒ spawn host; else fall back to scripted demo checkout via pro_engine.

**Public API.** `APP_WIN_TITLE` ("Beatport PRO sign-in — in-app browser"), module attr `webview` (None = dep missing), `setup_page(win, prefill, password)`, `harvest(win, ttl=600.0, prefill=None, password=None) → dict`, `show_status(win, msg, retry=False)`. JS constants: `DISMISS_COOKIE_JS` ("Essential only" banner), `CLICK_SIGNIN_JS`, `CLICK_CREATE_JS` (Create Account tab), `BANNER_JS`, `FILL_JS` (React-safe native-setter fill), `EMVAL_JS`, `CAPTURE_JS`, `HOOK_JS` (fetch/XHR net log → `window.__bpNet`), `POST_JS`, `SLOT_JS`, `STOK_JS`, `RESP_JS`, `NET_JS`, `COOKIE_JS`. Cookie pickers `_pick_cookie`, `_COOKIE_NAMES = (beatport_account_session, bp_csrf_token)`, `_SESSION_COOKIE_NAMES = (beatport_account_session,)` — only the session cookie enters the jar (csrf-as-session observed to break Bearer auth, 2.2.2).

**harvest flow.** readyState wait ≤60 s → setup_page → poll loop until TTL/close: read `.bp-turnstile-slot` dataset (`bpTsToken`, `bpTsAction`) + capture typed creds (`#bp-magic-email`, password input) → POST page-side `/api/account/login` with `{email, password, cf_token}` (SPA never fetches; cf token single-use, action-bound) → 4xx: click Create Account, wait for fresh token with action `register`, POST `/api/account/register` → 2xx body: `token`/`session_token`, `account.licenses[0].public_id` (auto-granted demo license), `license_key`; in-window status banner + Retry button for 429 register.

**Returns.** win `{"tok", "cookie", "lk", "em", "cap"}` · loss `{"gone": true, "cap": netlog}`.

**Externals.** pywebview; beatport-downloader.com SPA DOM (`.bp-turnstile-slot[data-bp-ts-token|-action]`, `#bp-magic-email`, `input[type=password]`, `.bp-turnstile-slot` guard slot); APIs `/api/account/login`, `/api/account/register`.

**pyw call sites.** 539 (comment), 11127 `import signup_window as _sw` probe, 11135 thread → `_bp_signup_window`, 11144 def.

### signup_host.py — 134 lines

**Role.** Child-process host for the sign-up window. CLI: `pythonw signup_host.py --url URL --result FILE [--ttl 600] [--email E] [--password P]`. Creates window 1020×780, polls `sw.harvest` on a daemon thread, `webview.start()` on main thread. Writes verdict via `.tmp` + `os.replace` (atomic for the GUI poller). Exit 0 iff `tok` present, else 1. Tees stdout/stderr to `bp-signup-host-<pid>.log` next to result (spawned CREATE_NO_WINDOW — otherwise silent). Crash ⇒ `{"gone": true, "err": "host crashed — see <log>"}`.

**Result-file contract** (written by host, polled by GUI): `{"tok", "cookie", "lk", "em", "cap"}` win / `{"gone": true, "cap", ["err"]}` loss.

**pyw call sites.** 537 (comment), `_bp_signup_window` 11144–~11205: result path `bp-signup-result-<pid>.json` (pid-unique, pre-removed), `subprocess.Popen([sys.executable, host, "--url", (PRO_BASE or "https://beatport-downloader.com")+"/", "--result", result, "--ttl", "600"], cwd=here, CREATE_NO_WINDOW)`; error copy names the log (11193, 11202).

### bp_media_probe.py — 121 lines

**Role.** Standalone diagnostic (no pyw call sites — manual probe). Tests the Beatport file-delivery doors on hardcoded TID `29160429`: (1) GET `/catalog/tracks/<id>/audio-files/` rendition list, (2) Range-GET `bytes=0-65535` of every rendition URL with bearer only, (3) `/catalog/tracks/<id>/download/?quality=flac|wav` gate comparison: bearer vs bearer+`X-LINK-DEVICE-ID` vs +dummy `X-LINK-SIGNATURE`, (4) `/media/audio-files/<fid>/` guesses. Prints status + selected headers + body head per request.

**Externals.** `beatport_engine` (`http_send`, `ensure_token`, `API_BASE`), `beatport-tokens.json` (default token path). Rust relevance: documents the rendition/download endpoint shapes and X-LINK gating.

### gen_scyt_match.py — 148 lines

**Role.** Build tool (no pyw call sites; re-run only if the pyw block changes). AST-node extraction: copies 55 named targets (24 defs + 31 consts — matcher block, FREEDL/YT-junk/premiere stack, clean-cat toggles + delegation, uncensor engine incl. `_WORDS_B64`) verbatim from `beatport-downloader.pyw` into `scyt_match.py`; absorbs comment blocks above each node, merges touching segments, copies the `clean_core` optional-import header marker-bounded. Acceptance: `test_scyt_match.py`. Usage `python gen_scyt_match.py [src.pyw] [out.py]`.

**pyw side of the generated module.** `scyt_match` optional import at pyw:64 (`import scyt_match as _sm`, None-fallback = in-file legacy defs); pattern shared with `clean_core`, `source_router`, `bp_match`, `beatport_engine`, `pro_engine` (all optional; without them app runs SC/YT-only).

### refresh_syt_titles.py — 110 lines

**Role.** Maintenance CLI (no pyw call sites). Repairs U+FFFD-mangled titles in the SoundCloud corpus TSV by re-reading each track page's `<meta property="og:title">` (SC API mangles diacritics; HTML doesn't). Corpus format `idx \t title \t dur_s \t uploader \t url` + `# DRM\t<id>` comment rows (skipped). Default corpus `../_research/lvga_hard_techno_v2.txt`. Flags: positional corpus, `--idx 002,009`, `--all`, `--dry-run`, `--sleep 1.2`. Patches title column only; utf-8 no BOM; exit 1 on errors. Public fns: `og_title(url, timeout=30)`, `main()`.

## 2. bp-plan-last.json — THE plan table data model

Written by the pyw (8396) when a plan is saved: `{generated, policy, lanes, summary, rows}` dumped beside the config. Sample: **1 row** (`rows` length 1; single keyset across rows).

**Top level**

| key | type | example |
|---|---|---|
| `generated` | str | `"2026-12-31T05:11:38"` |
| `policy` | dict(10) | router policy snapshot — mirrors config keys |
| `lanes` | dict(2) | `{"stream": bool, "pro": bool}` |
| `summary` | dict(3) | `{"bp_flac": 1, "weak_pending": 1, "bp_flac_pending": 1}` |
| `rows` | list | plan rows, see below |

**policy (10):** `source_mode` str `"auto"` · `bp_lane` str `"stream"` · `auto_weak` bool · `weak_edit_sc` bool · `bp_only` bool · `bp_overflow` list `["sc"]` · `subfolder` str `"playlist"` · `duration_tol` float `10.0` · `bp_throttle` float `0.5` · `quota_used` dict `{"flac": int, "aac": int}`.

**row (16 keys)** — full field list of row[0]:

| key | type | example / shape |
|---|---|---|
| `idx` | int | `1` |
| `entry` | dict(13) | source SC entry — see below |
| `source` | str | `"BP-FLAC"` |
| `format` | str | `"flac"` |
| `tier` | str | `"WEAK"` (match-strength tier) |
| `reason` | str | gate trace, ≤~200 ch: `"credit full; same recording; remix not_asked; duration off; …"` |
| `quota_cost` | dict(2) | `{"flac": int, "aac": int}` |
| `lane` | str | `"stream"` |
| `query` | str | search query: `"Klangkuenstler feat. Sant Klangkuenstler ft. Sant - Toter Sc…"` |
| `n_candidates` | int | `100` |
| `chosen_variant` | dict(15) | chosen BP candidate — see below |
| `gates` | dict(20) | gate evaluation — see below |
| `day` | int | `1` |
| `pending_confirm` | bool | `true` |
| `sc_yt_expected` | bool | `false` |
| `strict` | bool | `false` |

**entry (13)** — the SC source row: `idx` int · `url` str (SC track URL) · `id` str `"1931827583"` · `title` str · `duration` float `233.892` · `author` str · `artist` str · `drm` bool · `sub` str (output folder, `"C:\\Music\\Soundcould Playlists"`) · `arch` str (archive.txt path) · `extractor_key` str `"Generic"` · `isrc` str · `sc_year` str.

**chosen_variant (15)** — BP candidate picked: `id` str · `title` str · `mix_name` str · `artist` str · `label` str · `album` str · `isrc` str · `year` str · `bpm` int · `duration` float · `lane` str · `source` str `"beatport"` · `genre` str · `key` str (Camelot `"8A"`) · `artwork_url` str.

**gates (20):** `n_candidates` int · `credit` str (`"full"`) · `identity` bool · `remix` str (`"not_asked"`) · `duration` str (`"off"` / state) · `year` str (`"unknown"`) · `isrc` str (`"diff"`) · `bpm_diff` float\|null · `score` float `0.648` · `edit_mismatch` bool · `edit_sc` str · `edit_bp` str · `title_exact` bool · `author_ok` bool · `swap` str (preference note, e.g. `"Extended sibling 'Extended Mix' preferred over 'Original Mix'"`) · `lane` str\|null · `rows` list — full candidate pool, each item 15 keys: `id`, `title`, `mix_name`, `artist`, `duration` float, `year`, `credit`, `identity` bool, `remix`, `duration_state`, `year_state`, `isrc`, `title_exact` bool, `author_ok` bool, `score` float · `pool` int `97` · `dur_diff` float `79.108` · `author_known` bool.

## 3. yt-dlp-gui-config.json — GUI config (32 keys)

Lives beside the pyw (`CONFIG_FILE`, pyw:864). Values below are the live sample.

| key | type | meaning | sample |
|---|---|---|---|
| `folder` | str | SC/download output folder | `C:\Music\Soundcould Playlists` |
| `format` | str | yt-dlp output format | `"mp3"` |
| `quality` | str | audio quality | `"best"` |
| `embed_meta` | bool | embed ID3 metadata | true |
| `embed_cover` | bool | embed artwork | true |
| `cookies` | str | cookie source; `"zen"` = Zen browser profile | `"zen"` |
| `cookie_file` | str | explicit cookie file (yt-dlp) | `""` |
| `urls` | str | URL box content | `"https://on.soundcloud.com/…"` |
| `playlists` | list[dict] | saved SC playlists; item: `url`, `name` (rb name override), `folder`, `on` bool, `sc_title` | 1 item |
| `clean_freedl` | bool | legacy free-dl title cleaning toggle | true |
| `yt_retry` | bool | retry failed YT downloads | true |
| `skip_seen` | bool | skip already-downloaded | true |
| `window` | dict | `{x, y, w, h}` geometry | `{-1287, 0, 1278, 1401}` |
| `opt_panel` | str | options panel left open across restarts (`""` = none; pyw:619) | `""` |
| `throttle` | bool | throttle on | true |
| `rl_retry` | bool | retry on rate-limit | true |
| `throttle_min`/`throttle_max` | float | throttle range (s) | `1.0` / `1.5` |
| `rekordbox_sync` | dict | `{auto_apply: bool, parent_folder: str}` | `{false, ""}` |
| `source_mode` | str | router source policy `auto`/… | `"auto"` |
| `bp_lane` | str | `"stream"` \| `"pro"` | `"stream"` |
| `auto_weak` | bool | auto-confirm WEAK-tier matches | false |
| `bp_only` | bool | Beatport-only mode | false |
| `bp_overflow` | list | overflow target when BP misses | `["sc"]` |
| `bp_subfolder` | bool | BP downloads into subfolder | true |
| `bp_redo_flac` | bool | Redo-as-FLAC replacement (→ `prune_replaced`) | false |
| `bp_duration_tol` | float | match duration tolerance (s) | `10.0` |
| `bp_throttle` | float | BP API throttle (s) | `0.5` |
| `bp_quota` | dict | daily BP quota counters `{flac, aac, day}` | `{0, 0, "2026-12-31"}` |
| `clean_cats` | dict(9) | title-cleaning toggles: `freedl, premiere, credit, censor, buymark, official, promoout, fold, mangled` (all bool) | all true |
| `weak_edit_sc` | bool | WEAK-edit handling on SC side | true |
| `zen_profile` | str | Zen browser profile root (holds `cookies.sqlite`; pyw:5945–5969) | `C:\Users\Luka\AppData\Roaming\Zen` |

Policy cross-check: plan `policy` block = these keys renamed (`subfolder`, `duration_tol`, `quota_used`) — config is the source of truth.

## 4. Token/session JSONs — shapes only (values redacted; live credentials)

All beside the app dir.

**beatport-client-id.json** — owned by `beatport_engine.py` (`CLIENT_ID_CACHE`, `--scrape-client-id` scrape; cached fallback counts as alive):
`client_id: str` · `saved_at: float`

**beatport-pro-session.json** — owned by `pro_engine.py` (`PRO_TOKEN_FILE`); harvested PRO demo account:
`token: str` · `cookie: str` · `tab_id: str` · `saved_at: float` · `email: str`

**beatport-tokens-link.json** — Link-device OAuth bundle (pyw:7662, 14204):
`client_id: str` · `access_token: str` · `refresh_token: str` · `expires_in: int` · `token_type: str` · `scope: str` · `application_id: int` · `user_id: int` · `username: str` · `subscription: str` · `link_device_id: str` · `user_agent: str` · `redirect_uri: str` · `captured_at: str` · `expires_at: float` · `refreshed_at: str` · `saved_at: float`

**beatport-tokens.json** — router token bundle read by `beatport_engine.ensure_token(path=…)` (pyw:7661, 7676, 14203; default path for bp_media_probe):
`client_id: str` · `username: str` · `access_token: str` · `refresh_token: str` · `expires_at: float` · `scope: str` · `token_type: str` · `saved_at: float`

`ensure_token` bundle keys used at runtime: `expires_at`, `scope`, `token_type`, `access_token` (probe:59–61).

## 5. bp-search-cache.json — structure only

Persistent Beatport search cache (pyw:868–877): beside config, `BP_CACHE_TTL = 7*86400`, `BP_CACHE_MAX = 2000` keys across lanes, oldest evicted; load merges disk into in-memory dict (in-memory wins on collision). Single-line JSON, 22,357,334 B.

```
{
  "saved": "<iso ts>",
  "comps": {
    "<comp>": { "<query_key>": [ts_float, lane_str, [candidate, …]] }
  }
}
```

- `comps` keys (3): `"lane:stream"` (206 queries), `"lane:pro"` (2), `"lane:auto"` (272) — **480 cached queries total**.
- query key = JSON-encoded token list string, e.g. `'["raveart", "polska jumpstyle raveart edit"]'` (raw user tokens, may include whitespace/dupes).
- value = `[unix_ts float, resolved_lane str, candidates list]`. `lane:auto` entries carry the resolved lane (e.g. `"stream"`).
- candidate item — 19 keys, uniform across 1,429 sampled: `id`, `title`, `mix_name`, `artist`, `label`, `album`, `genre`, `bpm` int, `key`, `isrc`, `year`, `duration` float, `duration_raw` (`"2:20"`), `preview_url` (geo-samples LOFI mp3), `stream_url` (null on stream lane), `artwork_url` (geo-media 1500x250 png), `source` (`"beatport"`), `lane`, `channel`.
- candidate counts: stream lane 100, pro lane 22 (quota-shaped).
- Candidate superset of plan `chosen_variant` (+ `duration_raw`, `preview_url`, `stream_url`, `channel`).

Rust model: two-level map `lane-compartment → query-key → (ts, lane, Vec<Candidate>)`, TTL 7 d, global cap 2000 with LRU eviction.