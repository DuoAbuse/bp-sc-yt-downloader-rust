# pyw architecture facts — `reference/beatport-downloader.pyw` v2.3.15

Tkinter fused Beatport/SoundCloud/YouTube downloader. 14,347 lines (read-tool count; Measure-Object said 13,612).
Optional fusion modules imported beside the pyw (38–82): `clean_core` (_cc), `scyt_match` (_sm), `source_router` (_sr), `bp_match` (_bm), `beatport_engine` (_bpe), `pro_engine` (_pe), `signup_window` (pywebview). Without `_sr`: router UI disables, Plan button greys.
Constants (859–1076): `__version__` 859 · CONFIG_FILE `yt-dlp-gui-config.json` 864 · LOG_FILE `download-log.txt`, 512 KB rotate 865–866 · BP_CACHE_FILE `bp-search-cache.json` TTL 7 d, max 2000 873–876 · DEFAULT_FOLDER `C:\Music` 965 · FORMATS/_FMT_KEY 1029–1037 · QUALITIES `["best","320","256","192","128"]` 1038 · COOKIES dict 1039 · ZEN_PROFILE_CANDIDATES 1048 · COOKIE_TEST_URL 1056 · FILENAME_TEMPLATE `%(title)s.%(ext)s` 1057 · THROTTLE_MIN/MAX 1.0/1.5 1061 · palette BG/CARD `#25272e`, ACCENT `#4f7cff`, WARN `#ff7b72`, weak amber `#e8c46a` 1064–1076.

## 1. Section map

| Range | Topic |
|---|---|
| 1–857 | Header docstring + changelog (2.3.15 → ~2.2.48) + optional-module imports 38–82 |
| 859–1076 | Constants (above) |
| 967–1079 | Win32 helpers `_RECT`, `_win32_root_hwnd/_rect/_move/_is_iconic`; `_fit_lines` 1079 |
| 1117–2025 | **Downloader class** — `__init__` 1118, `_hook` 1128, `run` 1177, `preview`, `_is_drm/_is_rate_limit/_is_preview_only` 1623–1639, `_sleep`/`_wait_pause` 1640/1659, `_download_sc` 1667, `_entries_for` 1692, `_yt_search` 1713, `_yt_retry` 1732, `_clean_yt_copy` 1988 |
| 2026–2127 | **build_options(cfg, ffmpeg_path)** |
| 2130–2612 | Post-process/file helpers — snapshot_files 2137, fresh_files 2152, redownloaded_files 2174, tidy_tags 2220, _filename_artists 2324, fix_artist_tags 2473, remove_stray_images 2589 |
| 2614–2855 | SC api-v2 — sc_oembed_title, sc_set_slug/title, sc_api_client_id, sc_track_meta 2717 (_SC_PM stash), sc_permalink, sc_track_artwork |
| 2856–3571 | Matching/cleaning — bp_track_slug, plan_fmt_dur 2862, sc_entry_meta 2871, _same_song 2964, yt_match_candidate 3138, recheck_localized_titles 3268, clean_yt_title 3384, strip_premiere_label 3410, clean-cat toggles 3428–3439 (_DEFAULT_CATS: freedl/premiere/credit/censor/buymark/official/promoout/mangled/fold), clean_freedl_title 3475 |
| 3573–4230 | Uncensor engine — CURATED map, _load_words (top-5000 embedded b64), uncensor_title 3675, _scan_uncensor_file 4016, apply_uncensor_plan 4063, clean_freedl_names 4123, retag_rename 4191 |
| 4231–4405 | free-dl cleaner — playlist_folders 4235, collect_freedl_plan 4268, apply_freedl_plan 4340 (only the app's own playlist folders) |
| 4406–4600 | Auto-update — LOCAL_FFMPEG_DIR 4409, check_update_ytdlp 4441 (pip), check_update_ffmpeg 4479 (BtbN builds) |
| 4601–5050 | Archive/disk-skip — per-folder `archive.txt` (_ARCHIVE_LOCK 4612), load/append/drop_archive_line, _redo_engine_hit 4767, _find_ffprobe 4842, _audio_duration 4857, _disk_match 4910, already_on_disk 5044 |
| 5051–5397 | GUI widgets — apply_saved_window 5054, dark_titlebar 5073 (DWM), HudBar 5101 (tk.Canvas painted progress+text), _ModernBar 5205 (SB_* consts 5193) |
| 5398–14104 | **App class** (~180 methods) — see sub-map below |
| 14105–14347 | CLI/headless — router_entry_for 14108, run_plan_cli 14164, run_cli 14227, main 14273 |

App-class sub-map: `__init__` 5398 · load_cfg 5601 / save_cfg · _single_instance_guard 5851 · _build_ui 6096–6660 · router section + plan frame + plan table 6722–7410 · plan refit/align 7411–7726 · sign-in dialog 7727 · start_plan/_plan_worker 7865/7906 · _fit_plan_columns 8035 / _render_plan 8098 · plan-dup/bar/folded-review 8415–8690 · overlay engine 8690–9846 · _on_plan_rclick 9847 · compare strip 9881–10755 (covers 9935–10283, _render_plan_compare 10284, _cmp_build 10360) · _confirm_plan 10756 · _bp_worker 10845 · signup 11115 · quota 11279 · log helpers (log_line 11625, _persist_log 11639) · clean free-dl dialogs 11756–12212 · ambiguity chooser 12213–12350 · playlist rows/ghosts 12368–12605 · read_cfg 12651 · start/start_preview/_collect_jobs 12695/12758/12800 · _plan_review 12870 · _worker 13150 · rekordbox sync 13178–13452 · hover tips 13453–13622 · _launch 13623 · retry_failed/_retry_worker 13637/13667 · toggle_pause 13807 · _startup_updates 13818 · _notify_done 13833 · _drain_queue 13896 · on_close 14080.

## 2. GUI inventory

### Main window (root; 810×640 default + saved geometry)
Dark titlebar via DWM (dark_titlebar 5073). Top-to-bottom:
- **Head card**: urls Text (paste song/playlist URLs). `Ctrl-Return` → start; `KeyRelease` → `_on_tracks_changed` (sets `_tracks_dirty`, plan staleness guard).
- **Playlist grid**: cols Use (tick) / Playlist URL / Playlist name + Add button. Rows: FocusIn/Out/KeyRelease; blank-name ghost resolved by `_resolve_title_worker` 12588 (`pl_title` queue msg).
- **Settings disclosure card**: Save-to entry + Browse · Subfolder-per-playlist switch · Output format combo (mp3/m4a/opus/flac/keep/mp4) · MP3 bitrate combo (QUALITIES, mp3 only) · Login-cookies row (browser combo from COOKIES, Cookie-file entry + Browse, Test cookies 6052) · accordion buttons "Title cleaning" / "Download options" · Rekordbox Sync switch + Playlist folder entry + Browse.
- **Download options panel** (6 checks): Embed tags · Embed cover art · Retry DRM-blocked on YouTube · Skip already downloaded · Random pause (+ min/max spinboxes) · Retry rate-limited.
- **Title cleaning panel**: 9 cats, 3-across (freedl/premiere/credit/censor/buymark/official/promoout/mangled/fold).
- ffmpeg warning label; **actions row**: Download (Accent) / Plan / Cancel / Pause / Retry failed / Clean free-dl / Open folder / Clear log + minsize floor.
- **HudBar** (5101, tk.Canvas): painted progress + status text — the status bar. Texts: "Ready", "Planning…", "Downloading… title pct MB/s eta Ns", "Plan ready — …", "Done"/"Cancelled"/"Finished with errors".
- **Log card**: Text h=14, tags ok/err/info/skip/dl; persisted to `download-log.txt` (512 KB rotate).

### Router card (`_build_router_section` 6722)
- Row 1: source checkboxes Beatport/SoundCloud + **lbl_quota** (30 s `_quota_timer_tick`; site meter "PRO demo: x/y FLAC · x/y downloads (site meter, 24 h)" when verified, else "Local count: n FLAC · n AAC today" 11279–11333; countdown to local midnight derived per paint).
- Disclosure bar "Plan, lanes & boxes" (router_open).
- Row 2: lane radios Auto / My Streaming / PRO demo + dynamic hint.
- Row 3: Edit mismatch → SC · Auto confirm weak · Beatport AAC 256 · Beatport redo · Skip no match (+ "(implied — SoundCloud off)" tag) · SC-only info-strip swap · entitlement hint label.
- Row 3b PRO row: "PRO demo sign-up" button + lbl_signup + lane ghost + "Sign in with Beatport…".
- Router missing: section disables, Plan greys.

### Plan frame (packed above the bar once a plan lands; 8381)
- Chip row (`_phdr_pills`): platform counts BP/SC/YT/weak + duplicate count (`_plan_chip_args` 8333).
- phdr: hint label + **Reject all weak / Accept all weak** buttons (`_plan_weak_bulk` 9903).
- `_cmp_wrap` canvas h=178 pinning **plan_cmp** compare strip + 10 px xbar strip.

### Plan table (`plan_tv`, ttk.Treeview, 7263–7409)
- cols `("idx","frm","before","arr","after","sdur","bdur","fmt","quota","why")`
- heads `{"#","FROM","TRACK BEFORE","","TRACK AFTER","SC DUR","BP DUR","FORMAT","QUOTA","WHY"}` (7263–7281)
- widths (36,40,200,24,200,52,52,52,74,260); anchors w / center (arr) / e (quota); height=12 default, then row-count from `_align_plan_rows` cavity; selectmode=browse; show=headings.
- yscrollcommand `_tv_yscroll` → `_plan_ov_track` + `_plan_ov_sync_scheduled` (50 ms debounce); xscrollcommand → x_sync + ov sync (7303–7310).
- Row tags bpflac/bpaac/sc/yt/dim/weak (7403): all neutral body fg; only "weak" amber `#e8c46a`. Platform color lives in the FROM badge, not the row.
- `<Configure>` → debounced 250 ms refit (`_align_plan_rows` + `_plan_refit_pass` + ov sync; root too) + cache invalidation `_on_plan_tv_configure` (7327–7358). `<MouseWheel>` → manual scroll (Shift = sideways), `return "break"` (7365–7396).

### Overlay widgets per row (the real rendering; 8690–9846)
Row = **band** `tk.Frame` (child of clip canvas `_plan_ov_canvas` inside `_plan_ov_frame`, itself a child of the treeview); cells are band-relative children, placed lazily by `_plan_ov_labels_make` 9164, re-placed only on column/band-width change (`_ov_cells_place` 9246). Scroll moves bands only.
- **band**: full-row bg `#1a1c21`, selection flips to `#2b3a52`.
- **idx**: text label (Segoe UI 8, FG_GHOST).
- **frm**: PIL image `_ov_badge` 8843 — platform letters, 9 px Consolas, rounded rect on platform tint (BP green / SC orange / YT red).
- **before**: PIL image `_ov_before` 8860 — raw pair title; **cut** span (tail after longest common prefix with cleaned text) as red text; **ask** token widened to its enclosing `(...)` group, amber dotted underline.
- **arr**: "→" glyph (Segoe UI 11 bold `#85aaff`), anchor=center on row box.
- **after**: PIL image `_ov_after` 8971 — cleaned title + chip (`ask` / `dup`).
- **sdur / bdur / fmt**: text labels `#e8e9ec`.
- **quota**: text label (gnum, `#c9ccd4`), anchor e — "credit full" / "credit aac" (+ " · weak" when accepted-weak); SC rows "as-is" or "F → SC" (rejected BP fallback).
- **why**: PIL image `_ov_why_img` 9002 — match reason wrapped to column width, cached (iid, avail, bg).
- **_sep**: 1 px Frame `#262931` at rh−1.
- Cell images content-cached (`_ov_img_get` 9129, key = content, ≤8000); render epoch `_ov_ep` per `_render_plan` (8301). Column fit measures images (`_plan_ov_w`), not item values (8056–8062).

### Compare strip (`plan_cmp`; 9881–10755)
- No selection: hint label (YT-aware variant when plan carries a YouTube row, 10376–10384).
- Selected row: SC card + BP card side-by-side — 72 px covers (`_COVER_PX` 9937; 3 tries / 2500 ms / 30 s stale re-spawn), Open buttons, verdict (tier · rank · Δdur), reason signal chips between cards. Single-card mode for delivery-only SC/YT rows (2.3.10).
- `_render_plan_compare` 10284 wraps `_cmp_build` 10360: exception → log + one 250 ms retry; structural verify pass 180 ms after each render (`_cmp_verify_pass`, heals once per selection).
- Chip hues `_CMP_CHIP_BG/_CHIP_FG` 9925–9933; tier colors 9919 (WEAK amber / STRONG green / EXACT blue).

### Dialogs / popups (all dark Toplevels, `_stick_over_root` 11781 centers over root via Win32 SetWindowPos + follows drags)
- **Sign in with Beatport** (`_bp_signin` 7727): username + password (show/hide toggle), verdict label; Test keeps dialog open (verdict cb via `lane` queue msg); OK destroys → `_bp_signin_w` thread.
- **Uncensor "which word?"** (`_unc_ask_show` 12215): one radio row per file+token (leave unchanged / candidates, frequency-ordered), canvas + `_ModernBar`; Confirm → retag_rename writes word into tag + filename.
- **Clean free-dl**: folder chooser (`_clean_choose_target`) → scan threads (11991/12125) → plan dialog (`_clean_show_plan` via `clean_plan` queue) → apply (12152).
- **Close rekordbox?** (`_rb_close_ask` 13178): Yes/No; Yes → `_close_rekordbox_and_sync` thread.
- **Plan review pane** (`_plan_review` 12870): lives inside plan_frame (table/xbar/strip step aside, restore on Done); per-track chips ✓ clean / ? asks / as-is, struck-red before→after diff, per-row untick opts the song out of every cleaning pass (`_no_clean_titles`).
- Native messageboxes: already-running, nothing-to-plan, folder errors, nothing-to-download.

### Tooltips / hover tips (13453–13622)
`_bind_tip` / `_tip_show`: card after 350 ms; re-hover within 3 s of last hide shows instantly; hides on mouse-leave or click. `_CHIP_TIPS` explains compare-strip verdict chips (credit full/partial/unknown, same recording, title not identical, remix gates…). Bindings Enter/Leave/Button-1 13527–13530.

### Selection / interaction bindings (summary)
- urls Text: `Control-Return` start; `KeyRelease` dirty-mark.
- Disclosure bars (settings/router): `Button-1` toggle.
- plan_tv: `ButtonPress-3` → `_on_plan_rclick` 9847; `<<TreeviewSelect>>` → `_on_plan_select` 9883 (feeds strip + overlay re-ink); wheel/Configure as above.
- Overlay labels re-generate the tree event set (`_bind_overlay_events` 9317): ButtonPress/Release/Double/Motion/B1-Motion/Enter/Leave/MouseWheel forwarded with widget-relative coords; row hit-test from y via anchor arithmetic (9330–9354).
- **Right-click row** = plain BP-decision toggle (2.2.70/2.2.77: no menu, no double-click): selects row first (strip follows), flips `_plan_conf[i]` via single write path `_plan_set_conf` 8675, full re-render, selection restored (2.3.13). SC-only rows ignore.
- Bulk: Reject/Accept all weak 9897–9917.
- Playlist row keys, rb listbox Double-Button-1/Return 13435.

## 3. Data flow

**Plan path**
1. Paste URLs + playlist rows → `read_cfg` 12651 → urls list + checked playlists.
2. Plan button → `start_plan` 7865 (guards: `_router_ok`, no live worker, `_resolve_zen_for_run`) → **`_plan_worker` thread** 7906.
3. `_plan_worker`: per playlist `_playlist_folder_name` (subfolder or flat) → `_extract_plan_entries` (yt_dlp flat extract via `Downloader._entries_for` 1692) → `router_entry_for` 14108 (SC meta via `sc_entry_meta`/`sc_track_meta`; isrc/year/id stashed from `_SC_PM`) → `bp_cache_load` → **`_sr.plan_rows(entries, policy, clients, cache, workers=3)`** → (rows, meta) → queue `plan_done` → `bp_cache_save` → `_plan_entitlement`.
4. `_drain_queue` `plan_done` → **`_render_plan`** 8098: per row — FROM badge resolve (BP* keeps badge; rejected BP → SC; Youtube extractor → YT), fate tokens (weak / ? asks / cleaned / duplicate via `_plan_dup` 8415 → `_disk_match`), after-title ask-paren stripping, quota text, `plan_tv.insert` values + `_plan_ov_rows` spec; `_sr._summarize` counts; `_plan_chips_paint`; `_plan_overlay_build` 9046 (image widths) → `_fit_plan_columns` 8035 (content-fit; why stretches only when sum fits) → pack plan_frame above bar → **save `bp-plan-last.json`** 8396 → `_render_plan_compare` → deferred floor/align → auto-`start_preview` (2.3.1 chain) → `_preview_worker` 12840 → `preview_done` → `_plan_fold_preview` (verdicts fold into after cells/chips/bar).
5. Row select → compare strip; right-click → toggle BP decision (re-render).
6. Download → `start` 12695: stale-plan guard (`_tracks_dirty`), plan-running guard; with `_plan_doc` → **`_confirm_plan`** 10756: split rows into `sc_by_pl` ((sub,arch) → SC url lists) and `bp_jobs`; SKIP/WAIT download nothing; rejected weak → SC; quota bookkeeping into cfg `bp_quota` + save + quota label; `_plan_fetched=True` → **`_launch(jobs, bp_jobs)`** 13623.
7. `_launch` → **`_worker` thread** 13150: `d.run(urls, opts)` per SC job, then `_bp_worker(bp_jobs)` 10845 (same thread — engines share one global throttle), rekordbox-sync gate (`_rb_pending_sync` hold while asks popups open), queue `failed` + `finished`.
8. `Downloader.run` 1177: strip app-internal keys (1204) → progress_hooks/quiet/retries 3 → archive ids loaded → `bp_redo` flips overwrites → `snapshot_files(outdir)` → spawn `_yt_worker` thread (yt_q DRM fallback) → per entry: cancel/pause, drm → yt_q, archive/on-disk skip (`_disk_match` 4910 + `_audio_duration` 4857 via ffprobe; plain archive skips batch into one summary line) → download → per-run tidy: `tidy_tags` 2220, `fix_artist_tags` 2473, `_no_clean_titles` exclusion 1425, `clean_freedl_names` 4123, `remove_stray_images` 2589, uncensor `_scan_uncensor_file` 4016 → `apply_uncensor_plan` 4063 (asks → queue `unc_asks` → GUI chooser) → `append_archive`.
9. `_bp_worker` 10845: per job/row — `_router_clients`, planned tid, prefer_extended=False, lane-2 naming; strict/redo flags (`_redo_find_existing`); failures merge into run's failed list.
10. Logging: every worker sends `(kind, payload)` on `self.q`; `_drain_queue` 13896 drains on main thread every 120 ms; `log_line` 11625 → log Text + `_persist_log` 11639.

**Direct path** (no plan): `start` → `_collect_jobs` 12800 (urls job + one job per playlist; outtmpl = sub + FILENAME_TEMPLATE; archive_path = sub/archive.txt) → `_launch` → same worker. Preview: same collect with `create_dirs=False` → `_launch_preview` → `_preview_worker`.

## 4. Startup

- `main` 14273: argv present → `run_cli` (headless; exit code). GUI: `SetCurrentProcessExplicitAppUserModelID("Strata.BeatportSoundCloudYouTubeDownloader")`; console-attached → re-exec once under pythonw (CREATE_NO_WINDOW); `import yt_dlp` check → pip-install prompt (yt-dlp + mutagen); `tk.Tk()` withdraw → `App(root)` → deiconify → `wait_visibility` → `dark_titlebar` → mainloop.
- `App.__init__` 5398: queue + cancel/pause Events → `load_cfg` 5601 (defaults + CONFIG_FILE merge, non-dict guard, legacy single-playlist migration 5642, validation) → find_ffmpeg → **`_single_instance_guard`** 5851 (EnumWindows: visible windows whose title starts with APP_TITLE prefix and another pid; relaunch parent gets 1.5 s to vanish; survivor raised + this process exits; `BPDL_PROBE_NO_GUARD` escape) → icon → geometry 810×640 + `apply_saved_window` 5054 → `_tk_crash` report_callback_exception (reentrancy guard + 30 s dedup) → clam dark styles (Treeview rowheight 35, selected `#2b3a52`) → `_build_ui` → `_drain_queue` loop → WM_DELETE_WINDOW → on_close (asks before killing a running download) → **`_startup_updates` thread** 5598 (`check_update_ytdlp` 4441 pip; `check_update_ffmpeg` 4479 BtbN builds).
- Config keys (load_cfg 5602–5625): folder, format, quality, embed_meta, embed_cover, cookies, cookie_file, urls, playlists[{url,name,on}], clean_freedl, yt_retry, skip_seen, window, opt_panel, throttle, rl_retry, throttle_min/max, rekordbox_sync{auto_apply,parent_folder}, source_mode, bp_lane, auto_weak, bp_only, bp_overflow[], bp_subfolder, bp_redo_flac, bp_duration_tol, bp_throttle, bp_quota{flac,aac,day}.
- Plan record: `bp-plan-last.json` written beside config on every render (8396) — {generated, policy, lanes, summary, rows}. Write-only from the pyw (single write site, no startup restore read — an external artifact).
- **Signup** (`_bp_signup` 11115): with `signup_window`+pywebview → spawn `signup_host.py` child process (pywebview needs its own main thread) → user signs up in-app → poll `bp-signup-result-<pid>.json` (pid-unique); fallback scripted email-only demo checkout (`bp-demo-<ts>@gmail.com`) via `_bp_signup_w` 11246; verdict → `signup_status` queue → lbl_signup.
- **Sign-in** (`_bp_signin` 7727): two-field dialog → `_bp_signin_w` threads 7782/7807 → engine login() → token bundle → `beatport-tokens.json` (or `beatport-tokens-link.json`, LINK wins 2.2.39; CLI reads same at 14203–14205). Password memory-only until login returns.
- Quota: site meter view (flac_used_today/flac_daily_limit/used_today/daily_limit, authenticated) vs local count; countdown to local midnight recomputed every paint (`_quota_countdown` 11328); 30 s tick.

## 5. build_options (2026–2127) — yt-dlp options surface

Set by build_options:
- `outtmpl` (callers override per job: `os.path.join(sub, FILENAME_TEMPLATE)`)
- `restrictfilenames: False`, `windowsfilenames: True`, `ignoreconfig: True`, `overwrites: False` (bp_redo flips True in run 1237)
- `concurrent_fragment_downloads: 4`
- `bp_redo` — custom, app-read only
- `ffmpeg_location` — only when a real binary exists
- `format` by cfg format: mp4 → `bestvideo[ext=mp4]+bestaudio[ext=m4a]/best[ext=mp4]/best[format_id!*=preview]` + `merge_output_format: "mp4"`; else `bestaudio[format_id!*=preview]/best[...]`; "keep" → `format_sort: ["acodec","asr"]`; m4a → ext=m4a first
- mp3/opus/flac → postprocessors: `FFmpegExtractAudio` (preferredquality "0" only for best on mp3) + optional `FFmpegMetadata` (embed_meta) + `writethumbnail`/`EmbedThumbnail` (embed_cover)
- cookies: `cookiefile` (explicit file wins) elif zen → `cookiesfrombrowser: ("firefox", zprof)` elif browser → `(name,)`
- `extractor_args: {"youtube": {"player_client": ["tv_embedded","web","tv","mweb"]}}`
- `remote_components: ["ejs:npm"]`
- custom app keys (stripped before YoutubeDL, 1204–1206): `clean_freedl` (any cat except censor), `clean_censor`, `yt_retry`, `throttle`, `rl_retry`, `throttle_min`, `throttle_max`

Added by Downloader.run: `progress_hooks`, `quiet`, `no_warnings`, `noprogress`, `retries: 3`, `fragment_retries: 3`; `archive_path` popped (app owns archive decisions, 1219–1227).
No `noplaylist` on purpose — the app expands playlists itself via `_entries_for`.

Headless CLI (run_cli 14227–14270): `--url` (append, required) · `--folder` (default DEFAULT_FOLDER) · `--format` (6) · `--quality` · `--no-meta` · `--no-cover` · `--plan` + `--out` (plan doc, default bp-plan.json) · `--source-mode` auto|bp_first|sc_only|bp_only · `--lane` auto|pro|stream · `--overflow` aac|sc|wait · `--auto-weak`/`--auto` · `--bp-only` · `--dur-tol` (10.0) · `--throttle` (0.5) · `--subfolder` playlist|flat · `--quota-flac-used` · `--quota-aac-used`. `--plan` writes {generated, policy, lanes, summary, rows} JSON (token path: link-first, 14203–14205); plain mode reuses build_options via `shutil.which("ffmpeg")`. Exit 0 on done/cancelled.

## 6. Threading

**Main thread**: Tk mainloop; `_drain_queue` every 120 ms; every widget update, overlay sync, strip render, popup.
**Queue protocol**: `self.q` of `(kind, payload)` tuples. Kinds: log, error, progress, failed, retry_done, clean_plan, clean_err, clean_done, unc_asks, preview_done, pl_title, rb_close_ask, plan_done, plan_err, entitle, signup_status, lane, quota, finished.
**Cancel/pause**: `threading.Event`s; pause holds between tracks (`_wait_pause` 1659); cancel never aborts mid-file (run checks between entries; hook comment 1129).

Worker threads (all daemon; workers touch queue/cfg/files only — never Tk):
- `_plan_worker` 7906 — extract + route (SC api-v2, BP search).
- `_worker` 13150 — SC download jobs → BP phase (`_bp_worker`) → rekordbox gate → failed/finished.
- `_yt_worker` 1265 (inside Downloader.run) — DRM→YouTube fallback queue, one at a time, own hook state (`_yt_hook_state`).
- `_preview_worker` 12840 — dry-run checks.
- `_retry_worker` 13667 — re-route failed subset through router (pending-WEAK auto-accepted), `retry_done` → main thread launches; degrades to verbatim replay on re-plan failure.
- `_bp_signup_window` 11144 (child-process poll) / `_bp_signup_w` 11246 (scripted).
- `_bp_signin_w` 7782/7807 — engine login.
- `_clean_scan` 11991/12125 — free-dl folder scan; apply run 12152.
- `_resolve_title_worker` 12588 — playlist ghost titles.
- `_close_rekordbox_and_sync` 13224 — shut rekordbox down off-thread, retry sync.
- `_startup_updates` 5598 — yt-dlp/ffmpeg update checks.
- Cover-fetch pool 10105/10226 — 8-thread `_cmp_preload` + per-cover after_idle applies.