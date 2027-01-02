# ROADMAP.md — bpdl (Rust rewrite), R-phases

*Written 2027-01-02 (Europe/Berlin) at v0.3.1 (HEAD `157dde5`), tree clean.
Replaces `FUSED_APP_ROADMAP.md` (F0–F7, closed at tag `fused-v2.0.0`) as the
active plan for the Rust rewrite. The pyw fused app (`Beatport Downloader\`,
v2.3.15 on disk) is the read-only parity target; `reference\` is its
source-level copy. Ground rules and workspace rules live in the workspace
`AGENTS.md`; §6 below carries the subset that binds this repo.*

---

## 0. End goal

> Paste a **SoundCloud playlist** (or any BP/SC/YT links). Every track is
> planned once through the source router — engine search → match gate →
> tier → quota policy — reviewed in the plan table, then downloaded:
> **engine/Beatport FLAC first, gated SoundCloud next (sc-gate-dl),
> SoundCloud best-available, YouTube as the DRM/gate fallback** — into
> `C:\Music`, tagged, drawn from state (no widget sync), with a headless
> CLI twin of the whole cascade.

## 1. Phase ledger (shipped)

| Step | What | Commits / tag | Date |
|---|---|---|---|
| Design | grill rounds 1–2 answered; layout (b) preview; identity + port-order decisions (README) | `af77a7d`, `62d22d7`, `dd60ede` | 2027-01-01 |
| P1 — egui shell | topbar, 9-group rail, plan table, plan bar, detail strip, log; JetBrains Mono; wgpu came later | `edc3129`, `370b0e4` — **tag v0.1.0** | 2027-01-01 |
| P2 — real plan | plan from pasted BP/SC/YT links; flat-extract playlists into per-track rows at plan time; table scroll, persistent playlist rail, auto format, hover tips; startup resolve drops the mock seed | `754abf3`, `fd4ed1c`, `a2c56c6`, `c4ffe2f`, `2be5584`, `72edfd4` | 2027-01-01 |
| P3a/3b — download run | Beatport download-engine ladder port; the end-to-end Download run wired; finalize + clippy sweep | `8ef89e5`, `9382c9b`, `467a2b3` | 2027-01-01/02 |
| Runtime fixes | wgpu renderer (glow presented blank on this machine); windowless subsystem (PE 3 → windows); CREATE_NO_WINDOW on every child spawn | `6277c95`, `60cc196`, `577c2b9` | 2027-01-02 |
| Accounts + lanes | Beatport sign-in + lane switching in the topbar; topbar cluster work (brand drop, theme pin, lane ghost slot, left anchor) | `7d48ebf`, `98ec317`, `3a48919`, `c763501`, `a2a29e9`, `6bb700f`, `7a32ee6`, `f019172` | 2027-01-02 |
| Go+ routing | plan-time Go+ detection from media.transcodings; SC identity stamp on YT fallback; US date normalize | `d4c5007`, `f2dd85f` | 2027-01-02 |
| Compare-strip semantics | feed the strip from real plan rows; from badge split into source + delivery columns; three cards for delivery-only rows; source-left/delivery-right; delivery card labels the variant's provider (TIDAL/QOBUZ/… instead of hardcoded BEATPORT) | `a873114`, `b4a9d39`, `752b8f0`, `6cb61a6`, `c04ecfa`, `96e3dfb`, `a9e726c`, `d7ed81f`, `79980dc`, `d3a5de9` | 2027-01-02 |
| v0.2.0 | version readout in the topbar (`env!("CARGO_PKG_VERSION")`) | `850dcd5` — **tag v0.2.0** | 2027-01-02 |
| v0.2.1 | 2027-01-02 m4a-run forensics → two gate fixes: **title-vouch credit rescue** (uploader-credit rows like "Kobosil / Vlace & KSN \| Hurt You" stop emptying the candidate pool) + **one retry on empty searches** (cache-evict, 2 s backoff — the burst-flap class) | `bb6149a` (tests), `3763ee6` — **tag v0.2.1** | 2027-01-02 |
| v0.3.0 | **SC-GATE source**: Hypeddit/Droploud/… download gates walked by the DuoAbuse/Hypeddit fork (Bun + CloakBrowser, ten providers); `sc_gate.rs` detection + batch runner, gate worker phase, retry-list landing, preflight warn | `bf4c27d` — **tag v0.3.0** | 2027-01-02 |
| v0.3.1 | SC-GATE lane identity (violet; per-provider tooltip; strip delivery card reads SC-GATE); envelope top-level-error pin | `129718c`, `157dde5` — **tag v0.3.1** | 2027-01-02 |

Tests: **227+** passing at v0.3.0 (gate corpus, matcher, routing, sc-gate
provider matrix + envelope, bp_client retry, strip labels, …); 5 ignored
(live-network pins).

## 2. Live state at roadmap time (2027-01-02 ~18:50)

- **Repo:** v0.3.1, HEAD `157dde5`, tree clean, tags v0.1.0…v0.3.1 on
  `DuoAbuse/bp-sc-yt-downloader-rust` (branch `master`). 25 Rust modules,
  ~950 KB src. App running the current build.
- **Engine provider outage (server-side):** the beatport-downloader.com
  engine's non-BP providers are dark — its own `provider_statuses` in the
  search response: `tidal = EMPTY`, `qobuz/deezer/amazon = DISABLED`,
  `spotify/beatport = SUCCESS`. Down since before 13:18; five authenticated
  probes (13:25→18:45) all return beatport-only rows. A watcher
  (`_probe\watch_tidal.pyw`, poll 56/72 at 18:45, timeout ~20:08) polls five
  morning-tidal queries every 5 min and restarts bpdl on the first
  non-beatport row. Consequence in the plan: row 007 USH — CHERRY BLOSSOM
  (on tidal.com as track 558124645) has no match → SC(Go+)→YouTube, the
  correct steady state until the provider answers.
- **The 2027-01-02 14:27 download run:** 21 rows → 7 BP-FLAC, 11 SC .m4a,
  3 YT .mp4. All 14 SC-source searches returned 0 candidates (burst-flap
  tail of the outage window); re-probes minutes later all returned rows.
  12 of 14 fell through correctly (8 SC-only edits, 4 genuinely absent from
  BP); **2 misroutes** — WATCH OUT (pure flap victim) and Hurt You (flap +
  the uploader-credit gate bug) — both fixed in v0.2.1, pinned by
  characterization tests, **awaiting a real plan re-run to verify**.
- **SC-GATE is live:** gated SC rows route through the sc-gate-dl fork;
  gated pill + violet lane identity in the UI.

## 3. In flight (pre-R1, no phase needed)

1. **Tidal revival watch** — watcher until ~20:08; on BACK it restarts
   bpdl, the resolve re-finds `ti_558124645`, and the strip's card goes
   TIDAL. Then verify end-to-end: the download delivers a genuine FLAC
   through the engine's tidal lane (quota charges 1 FLAC). Still down at
   poll 62/72 (19:16); R1 fallback proof taken (both pinned tests pass),
   watcher runs on to ~20:08 for the live card.
2. **Real plan re-run** — re-resolve + download the 21-track playlist on
   v0.2.1+: Hurt You and WATCH OUT must land as BP FLAC; the m4a class
   should shrink to the true SC-only edits. ✅ re-resolve proven 19:16
   (rows 3 + 10 land BP FLAC); the download run folds into R4/R6.
3. **Engine-side recovery** — the operator re-pairs tidal on the engine
   (outside the app; `check_tidal.pyw` / the watcher tell us when).

## 4. Phases

### R1 — Match trust & visibility

- **Verdict card redesign** (the standing "should still be worked on"
  item). Strip semantics are settled (source left, delivery right,
  provider-labelled card); the verdict content is the open half. The
  data path already exists end-to-end — `gate()` fills the full
  `Gates` surface (pool, credit, identity, remix, duration+Δ, year,
  ISRC, BPM diff, score, edit states, swap, reason_note,
  `rows: Vec<RowInfo>`), `route_bp`/`route_one` carry it on
  `Routed.gates`, `plan.rs` serialises it into the plan JSON, and
  `plan_row()` is the one place that drops it for the flat `why`
  string. R1 is rendering work: `PlanRow` carries `gates`; the verdict
  card renders:
  - header: tier word + chosen id (`EXACT · 23288829`);
  - one line per gate — artist/credit, title, remix, duration (Δ),
    year, ISRC — state-coloured marks, mono aligned columns;
  - footer: score + pool context (`score 0.94 · pool 9/38`), swap /
    reason_note when present;
  - WEAK-pending keeps its Accept/Reject buttons (the signature chips
    die — the gate lines are the same information, untruncated);
  - no-match rows stop being an empty card: the failure-side why
    renders there (reason_note, or the pool/credit state that killed
    it) — the misroute-debugging case from the 14:27 run.
- **Match-why depth** (FUSED §8 idea 8): the per-candidate inspector.
  `RowInfo` (id, title, mix, artist, duration, year, credit, identity,
  remix/duration/year/ISRC states, title_exact, author_ok, score) is
  built by the gate and mirrored from pyw but never read (`dead_code`
  today); the inspector lists the top candidates by score with their
  per-state verdicts, behind the verdict card.
- **Close the in-flight items**: the re-run verifies the v0.2.1 fixes;
  TIDAL gets its live render proof (`d3a5de9`'s one unproven branch —
  unit-tested, never eye-verified because no tidal row existed at
  capture time).
- **Acceptance:** verdict card reviewed in the GUI on real rows; the
  re-run lands Hurt You + WATCH OUT as BP FLAC; the TIDAL card
  captured live (or pinned-test proof + provider-return note if it
  stays down).

### R2 — Plan persistence & pinning

- `bp-plan-last.json` becomes **readable** (write-only today, both repos):
  load/merge on start instead of discarding.
- A fresh resolve that finds **nothing keeps a known match** (outage
  survival — the exact hole that erased this morning's tidal match at the
  13:18 re-resolve).
- **Per-row pin**: manual variant override (e.g. pin `ti_558124645` onto
  row 007) that survives re-resolves.
- **Acceptance:** provider-down restart → matches survive; a pinned row
  survives; a deliberate re-resolve can still replace unpinned rows.
- **Implemented 19:30 (no tag — a feature, not a release).** The
  plan doc is read back on start: `load_known` keeps the last plan's
  non-Skip rows keyed by SC permalink, `merge_routed` overlays them
  onto a fresh resolve (pin > fresh match > old known; the old plan
  still shows rows the new resolve never saw). Pins live in a sibling
  `bp-plan-pins.json`, toggled per row from the verdict card. Seven
  unit tests pin the merge; the live acceptance ride is the next
  restart (provider down) plus a pin toggle on a real row.

### R3 — Library & dedup

- The dup probe (`library.rs`, ported from `_disk_match`/`already_on_disk`)
  is wired into the YT path and the plan-bar dup chip; R3 makes it a
  **plan-time skip policy**: playlist folder first, then `C:\Music`,
  skipped rows stay visible with reason. Quota + time savings on re-runs.
- **Acceptance:** re-running a downloaded playlist skips existing files;
  dedup visible in the plan bar; no false skips on near-title edits.
- **Implemented 20:33 (no tag — a feature, not a release).** pyw 2.2.63's
  `_library_scan` + `_plan_dup_scan` ported into `library.rs`: walk the
  playlist folder first, then `C:\Music`, index the six `LIBRARY_EXTS`
  under a folded `norm_stem` key — a **name-only key** (pyw dropped the
  duration from the dedup key: the flat `artist|title|dur` key mismatched
  4.09% across 4708 real rows — same name, differing tag durations:
  re-rips, different masters). Three lookup keys per file: the title part
  of `artist - title` (first " - "), the full stem, and the
  bracket-stripped core — a row titled "Bassface" finds
  "Sant - Bassface (Original Mix).flac" through the core key. `plan.rs`
  marks each hit row `dup` + `skip_why` (folder · kind · file) in the
  plan doc; rows stay visible in the table carrying a `dup` chip; the
  plan bar gains an "N dup" pill whose hover breaks the count down by
  folder. The old on-disk probe stack stays for the download phase's
  per-row skip check (R4). walkdir dep; 240 tests pass; clippy swept to
  clean (5 pre-existing warnings from R2/v0.3.x + the 1 new: let-chains,
  `sort_by_key`, two `allow`s on the paint helpers).

### R4 — Bulk & overnight ramp (F5 parity)

- `retry_failed` exists (button + retry list, sc-gate rows included);
  R4 adds the full re-routing: day-reset quota, re-plan through the router,
  pending-WEAK auto-accepted at retry, verbatim replay as fallback.
- **Headless CLI `--plan/--out`** (house rule; `main.rs` is GUI-only
  today — entries in, plan out, whole cascade without the window).
- Rate ramp/throttle discovery, worker caps, progress persistence.
- **Acceptance:** 50+ track playlist unattended; failures re-routable the
  next day; CLI plan ≡ GUI plan on the same entries.

### R5 — Rekordbox rewire (F6)

- Post-download sync port: SQLCipher4 `master.db` write (key via
  Blowfish-ECB on the rekordboxAgent options blob), 78-column djmdContent
  insert, 5 safety gates, `prune_replaced`, `auto_apply`/`parent_folder`
  config (pyw hooks live at 12359 / 13166–13362).
- **Acceptance:** the user's existing rekordbox flow works unchanged on
  bpdl output.

### R6 — Live acceptance (F7)

- **Hard Techno V2** (`soundcloud.com/lvga_mp3/sets/hard-techno-v2`, 144
  entries — 47 DRM, gated cohort, covers/leet/diacritics) full cascade into
  `C:\Music`: counts reconciled (delivered + explained failures), matcher
  spot-checks, DRM→YT + SC-GATE + BP lanes all exercised, quota spread
  across days per the overflow policy.
- **Acceptance:** 144 reconciled, zero unexplained failures, user launches
  and confirms — **declare ready, tag v1.0.0**.

## 5. Parked / candidates

- **BPM cross-check** when the SC description exposes BPM (FUSED §8 #10).
- **Spectral fake-lossless spot check** on PRO "24-bit"-claimed deliveries
  (FUSED §8 #11).
- **Future BP acquisition lanes** behind the lane interface: trial
  stacking, dj-pool packs, StreamToFlac, soulseek (FUSED §4.3).
- **Engine-era housekeeping**: token watch + rekordbox re-link after
  rotation, pick keeper of the duplicate `C:\Music` FLAC, remux tidy of the
  256k test file.
- **Credential policy** (decided, to document): save session (Bearer +
  cookie + license + email), never the password.
- **pyw parity audits** (verify per item during R4/R6, don't rebuild what
  the state-drawn rewrite already covers): quota day-rollover meter, WEAK
  double-click confirm UX, signup widget re-test (429 rate-limit), lane-2
  trial activation, pyw-era compare-strip audit fixes F1/F5/F6.
- **Compare-strip pyw-era audit items** (`_cmp_cover_mem` clear per plan
  change, dead-worker ghost, stale-idx fallback) — most die in the
  state-drawn rewrite; confirm each against the Rust strip before closing.

## 6. Rules of the road (this repo)

1. **GUI change = rebuild + relaunch + commit + push, same turn** — stop
   the running `bpdl` first (it holds the release exe), `cargo build
   --release`, `Start-Process` detached, confirm the PID; explicit-path
   `git add`, conventional commit, branch `master`. (AGENTS.md, permanent.)
2. **Version bumps**: `Cargo.toml` `version` is the single authority
   (`--version`, engine User-Agent, topbar readout); `plan.rs
   ENGINE_VERSION` is the pyw plan-format port — never bump it with the
   app. The bump commit carries `Cargo.lock` and gets the annotated tag
   `vX.Y.Z` on the same commit; `git push origin master --tags`. Tags so
   far: v0.1.0, v0.2.0, v0.2.1, v0.3.0, v0.3.1.
3. **Shared workspace**: fresh reads before edits, explicit-path staging
   (parallel sessions share `E:\Strata Workspace`), no exotic glyphs in
   commit anchors.
4. **Windowless everything**: probes via pythonw + file redirects (no
   console children); no-flash hop/occluded capture rule; `CREATE_NO_WINDOW`
   on every child spawn.
5. **Read-only**: `reference\` and the pyw project — the rewrite copies
   from them, never the reverse.

## Status log

| Date | Event |
|---|---|
| 2027-01-02 | Roadmap written at v0.3.1 (HEAD `157dde5`): phase ledger from git (v0.1.0…v0.3.1), live state (engine provider outage under watcher poll 56/72, the 14:27 run forensics, SC-GATE live), in-flight items (tidal revival watch, Hurt You/WATCH OUT re-run), R1–R6 with acceptance criteria, parked list, repo rules. Docs only, no code. |
| 2027-01-02 | In-flight probe round (18:58): watcher alive at poll 58/72 (timeout ~20:08); tidal still down - trace shape changed from EMPTY/DISABLED to all four non-BP providers NOT_FOUND, conclusion unchanged (beatport FALLBACK_ACCEPTED). New probe `_probe\check_misroutes.pyw`: both misroute queries return Beatport rows (Samuel Moriero - WATCH OUT = 23288829, Vlace, KSN - Hurt You = 29874833) - engine side of the re-run is healthy; with the unit-pinned v0.2.1 gate rescue, only the GUI re-run itself remains open. |
| 2027-01-02 | R1 built + shipped (19:02): verdict card live - `PlanRow` carries `Gates`, the strip's middle card paints the per-gate states (credit / identity / remix / duration with Δ / year / ISRC) plus score·pool footer and swap/reason notes, Accept BP / Reject → SC act on weak-pending rows, and a toggleable inspector lists the candidate rows behind the score with their per-row states; the plan doc gains the `rows[]` per-row detail. check clean, 228 tests + 6 ignored pass, release build 19:02, relaunched (pid 12904, resolving the 21-track playlist). Still open: eye-verification of the card on a real row + the re-run proof (engine down, watcher poll 59/72). |
| 2027-01-02 | R1 verified live (19:16-19:20) - acceptance met. The 21-track playlist re-resolved on relaunch (pid 28628): row 006 THIS IS NOT HOUSE reproduced weak-pending (summary `weak_pending: 1`; gates fully evaluated - credit full / title exact / remix not_asked / duration off Δ76.0s / year+isrc unknown; 25 candidates, best 0.945). Verdict card eye-verified on the real row: header "WEAK · row #6 · pending", six state-coloured gate lines, and the three pending buttons [Accept BP] [Reject → SC] [candidates] all render - the earlier "no buttons" capture was a post-Accept state, not a render gap. Re-run proof: Hurt You (row 3) + WATCH OUT (row 10) land as BP FLAC. TIDAL still down (watcher poll 62/72 @19:16; tidal_check 18:58: all four non-BP providers NOT_FOUND, beatport FALLBACK_ACCEPTED) - fallback proof taken: the two pinned tests (`source_label_maps_providers`, `bp_source_carries_the_variant_provider`) pass; provider-return note = watch_tidal.log + tidal_check.txt. Watcher runs to ~20:08; a tidal return auto-restarts bpdl for the live TIDAL card. |
| 2027-01-02 | R2 built + shipped (19:30): plan persistence + per-row pinning. `bp-plan-last.json` is read back on start (`load_known` keeps non-Skip rows keyed by SC permalink), `merge_routed` overlays them onto a fresh resolve (pin > fresh match > old known; old-plan-only rows survive), pins live in sibling `bp-plan-pins.json` and toggle per row from the verdict card's new pin/pinned pill. 235 tests + 6 ignored pass, clippy clean, release build 19:30, relaunched (pid 29592). Live acceptance rides the next provider-down restart + a pin toggle. Tidal still down (watcher poll 64/72 @19:26). |
| 2027-01-02 | R2 verified live (19:40-19:47) - acceptance met. Pin toggle clicked live on row #1 (Isoxo - FUCK THE SPEAKERZ UP): the verdict-card pill flips pin → **pinned** (gold accent), the status log prints `[plan] #001 pinned - BP-FLAC flac`, and `bp-plan-pins.json` (1024 B) is written with the row's full chosen variant + reason. Pin click proven via a real `mouse_event` after an AttachThreadInput foreground steal (PostMessage alone doesn't reach the winit window); geometry probe confirms capture is 1:1 with the window rect. Plan doc readable (75 KB, 21 rows). Outage survival + pin-survives-re-resolve + unpinned-rows-replaced covered by `merge_routed`/`load_known` + 7 unit tests. Tidal still down (watcher to ~20:08). |
| 2027-01-02 | R3 built + shipped (20:33): plan-time library dedup. `library.rs` ports pyw 2.2.63's `_library_scan`/`_plan_dup_scan` - playlist folder first, then `C:\Music`; six extensions; folded name-only key, three lookup keys per file (title part, full stem, bracket-stripped core); `plan.rs` marks hit rows `dup` + `skip_why` (folder · kind · file) in the doc; rows stay visible with a `dup` chip; the plan bar's "N dup" pill breaks down by folder on hover. walkdir dep; 240 tests + 6 ignored pass; clippy swept clean (5 pre-existing warnings from R2/v0.3.x + 1 new - let-chains, `sort_by_key`, two paint-helper `allow`s). Release build 20:33, relaunched (pid 32468, 21-track playlist). |
| 2027-01-02 | R3 verified live (20:35-20:45) - acceptance met. Re-plan of the 21-track `C:\Music\test` playlist: 21 rows routed (BP 10 · SC 12 · YT 3 · weak 1 pending · **dup 19**); every dup row carries its chip; the chip hover reads the row's reason ("already in library — C:\Music\test · flac · Isoxo - FUCK THE SPEAKERZ UP (Vieze Asbak Remix).flac"); the pill hover aggregates "19 rows already in the library - skipped at plan time. Folders: C:\Music\test ×17, C:\Music ×2" (17+2=19 ✓, count-desc ✓). No false skips: near-title edits covered by the scan tests (one-letter drift, near-token one-to-one, tail-core, reverse-subset, miss). Probe forensics: the window sat **under the Strata panel** - PrintWindow captures through occlusion but the cursor landed on the panel, so bpdl never saw a mouse move (fix: TOPMOST via SetWindowPos, no activation needed); a wrong flag (0x2 = NOMOVE only, not NOMOVE\|NOSIZE = 0x13) **collapsed the window to 0×0** mid-probe (restored 1296×859); the first pill hover parked 28 px left of the pill (measured from a 4× crop: centre at capture-x ≈650 → screen 810). Post-sweep rebuild + relaunch (pid 39040). Tidal watcher expired ~20:08 without a return - the live TIDAL card stays a bonus item. |
| 2027-01-02 | R4 built + shipped (21:05): reliability round, five parts. (1) **Quota day-roll** - `BpQuota::roll()` at every config load + policy read, so a session open across midnight never plans (or halts) against yesterday's counts; the run result stamps the post-run counts back into the config, so the pill meter can't go stale between runs. (2) **Retry re-routing** - `matcher::reroute_failed` recovers the failed entries (BP keeps its entry, SC re-extracts), re-routes through the router with pending-WEAK rows accepted at the retry (the retry IS the confirm moment), meters quota as policy base + accepted pendings' costs, verbatim-replay fallback on any router error; ui.rs wires the button to a background thread (busy guards, reroute poll, plan-quota carry-over, Finished drain hint). (3) **Headless CLI twin** - `src/cli.rs`: `--cli --url ... [--folder/--out/--source-mode/--lane/--overflow/--auto-weak/--bp-only/--dur-tol/--throttle/--subfolder/--quota-*-used]`, same links through the same `run_batch` + `Policy::from_cfg`, plan doc to `--out` (default = the GUI's `bp-plan-last.json`); the pyw CLI's policy drift (overflow "aac" default, no weak_edit_sc key) is fixed by the config-twin construction. `Config` gains `source_mode` (GUI keeps auto). (4) **Planning throttle** - `matcher::RateBucket` spaces Beatport planning calls (bp_throttle) in both the plan and re-route loops. (5) **http_send backoff** - StreamClient's GETs (search/track/stream_info/download_info/image_bytes) ride the pyw beatport_engine retry stack: 4 attempts, 2·2ⁿ (2/4/8 s) capped 60 s, Retry-After raises the ladder (max), jitter(0, 0.8); `net::get_bytes_hdrs` added for the binary variant; the pro lane's stream-429 stack + the SC rl_retry stack + the client-id deploy-window sleep were already ported. 244 tests + 6 ignored pass, zero warnings, release build clean. Live: CLI smoke, two links (SC + YT) exit 0 in 49 s, plan doc = the GUI's 9-key shape, quota metered flac 0→1, dup/skip_why intact, throttle + backoff exercised. Open: the GUI's live Retry-failed click + the R6 144-entry acceptance. |