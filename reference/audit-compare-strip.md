# Compare-strip audit — beatport-downloader.pyw (READ-ONLY, 2026-12-30)

File: `E:\Strata Workspace\Beatport Downloader\beatport-downloader.pyw` (13,888 lines).
Audited range 9544–10230 plus call sites / supporting defs. All quotes verbatim with line
numbers. Helpers referenced: `_cmp_artist_lines` (2440), `sc_track_artwork` (2820),
`_open_plan_bp` (10252), `_open_plan_yt` (10280), `_chip_tip` (13066), `_bind_tip` (13073).
Constants: `_COVER_PX=72` (9530), `_COVER_TRIES=3` (9531), `_COVER_RETRY_MS=2500` (9532),
`_COVER_STALE_S=30.0` (9533), `_CMP_INFLIGHT/_CMP_RETRY` sentinels (9541–9542),
`_COVER_POOL=8` (9713). Strip widget home: `_cmp_wrap` Canvas h=178 (7190),
`plan_cmp` Frame in `_cmp_win` window item (7193–7196), fonts (7225–7227).

---

## 1. `_render_plan_compare` (9831–9869) — verbatim

```python
9831:     def _render_plan_compare(self, idx=None):
9832:         """SC-vs-BP compare strip under the plan table: the two uploads side
9833:         by side with Open buttons, the verdict (tier · rank · Δdur) and the
9834:         reason's signal chips between them. Listen, then right-click the
9835:         row to opt it out.
9836:
9837:         2.2.59: the build is wrapped - the app runs under pythonw, so a
9838:         throw inside a Tk callback (the worker's after(0) render included)
9839:         had no console and left a half-built strip that nothing re-rendered;
9840:         now it logs, retries once, and a structural verify pass 180ms after
9841:         each render heals any incomplete strip once per selection."""
9842:         if idx is not None:
9843:             self._plan_cmp_idx = idx
9844:         idx = self._plan_cmp_idx
9845:         try:
9846:             self._cmp_build(idx)
9847:         except Exception as exc:                              # noqa: BLE001
9848:             for w in self.plan_cmp.winfo_children():
9849:                 w.destroy()
9850:             self._cover_imgs = []
9851:             again = not getattr(self, "_cmp_exc_tried", False)
9852:             self.log_line("Compare strip: render error (%s)%s."
9853:                           % (type(exc).__name__,
9854:                              " - rebuilding once." if again
9855:                              else " - see log."), "err")
9856:             if again:
9857:                 self._cmp_exc_tried = True
9858:                 self.root.after(250, self._render_plan_compare)
9859:             else:
9860:                 tk.Label(self.plan_cmp, bg=CARD, fg=FG_GHOST,
9861:                          font=self._cmp_f_body, anchor="w",
9862:                          text="Compare strip: render error (%s) - see log."
9863:                               % type(exc).__name__).pack(side="left",
9864:                                                          padx=6, pady=6)
9865:         else:
9866:             self._cmp_exc_tried = False
9867:         if idx is not None and not getattr(self, "_cmp_pass_pending", False):
9868:             self._cmp_pass_pending = True
9869:             self.root.after(180, self._cmp_verify_pass)
```

Facts:
- **idx protocol**: `idx is not None` → stash into `_plan_cmp_idx` (9843); then re-read
  (9844) so the no-arg call sites (8331, 9858) rebuild whatever the strip last showed.
- **try/except**: wraps only `_cmp_build(idx)` (9845–9846). On throw: destroy all
  `plan_cmp` children, reset `_cover_imgs`, log; `_cmp_exc_tried` latch allows exactly
  one retry — `after(250, self._render_plan_compare)` **with no idx** (9858, re-reads
  state); second failure packs a visible error Label (9860–9864). Success clears the
  latch (9866).
- **verify schedule**: 9867–9869 — only when `idx is not None` (hint-only renders never
  schedule) and `_cmp_pass_pending` is False; `after(180, self._cmp_verify_pass)`.
  The pending flag is consumed by `_cmp_verify_pass` (9897).
- **passes to `_cmp_build`**: only `idx`. Everything else is re-derived inside
  `_cmp_build` from `self._plan_doc["rows"][idx]`.

---

## 2. `_cmp_build` (9907–10220) — stage inventory

Structure (313 lines; anchors, widget groups; B = blocking/idle, D = deferred):

| # | Lines | Stage | Blocking? |
|---|-------|-------|-----------|
| 0 | 9908–9911 | `for w in self.plan_cmp.winfo_children(): w.destroy()`; `self._cover_imgs = []`; `self._cmp_cover_slots = {}` ("slots belong to this build") | B (trivial) |
| 1 | 9912–9936 | idx guard: `if idx is None or not (0 <= idx < len(rows))` → mode-aware HINT Label (9926–9931; `_has_yt` scan 9923–9925) → `return` | B |
| 2 | 9937–9955 | row unpack: `r`, `ent`, `cv`, `pending`; `accepted = self._plan_conf[idx]` when pending/BP (9942–9943); `_cmp_artist_lines` order (9947–9948); `yt_row` (9953); `mode = "bp" if accepted is not None else ("yt" if yt_row else "sc")` (9954); **`self._cmp_mode = mode`** (9955) | B |
| 3 | 9957–9968 | local helpers `panel(side, head_txt, anch)` (9957–9962) and `line(f, txt, fg, bold, anch, just)` (9964–9968) | B |
| 4 | 9970–10005 | **LEFT card**: panel Frame + header Label ("YOUTUBE"/"SOUNDCLOUD", 9970); `side` Frame (9971–9972); cover key `("sc", id)` or `("yt", id)` (9976–9978); **cover thumb** via `_cmp_cover_thumb` (9979–9981, may spawn fetch thread); `tx` Frame + 4 line Labels (title, credit, author·year, duration) (9982–9999); `ttk.Button` "Open on YouTube/SoundCloud" (10000–10005) | B (+thread D) |
| 5 | 10006–10044 | **RIGHT card** (mode=="bp" only): mirrored panel, cover thumb `("bp", cv.get("id"))` packed `side="right"` (10017–10019), tx + 4 lines (title+mix, artist, label·year·BPM, duration), "Open on Beatport" button (10042–10044) | B (+thread D) |
| 6 | 10046–10088 | **MID panel** (10046–10047): verdict Label — bp: `"%s · rank %s · duration gap %s"` with tier color `_CMP_TIER_COL`, score from `gates.score` or regex on reason (10048–10068); sc/yt: delivery verdict text (10069–10077); state Label accepted/rejected / `YT · fmt` / `source · format` (10078–10088) | B |
| 7 | 10089–10103 | rev opt-out: if `self._plan_rev[title][3]` → `ttk.Button` "✓ clean"/"— as-is" → `_plan_rev_toggle` (10098–10100) + ghost hint Label (10101–10103) | B |
| 8 | 10104–10129 | **chiprow** Frame + up to 8 reason-segment chips (`split(";")[:8]`, rank/Δdur/plan-preview filtered 10109–10111), kind good/bad/flat, `_chip_tip`/`_bind_tip` tooltips (10126–10128) | B |
| 9 | 10131–10174 | `_relayout` closure def (10131) + **synchronous first call** `_relayout()` (10173) + `chiprow.bind("<Configure>", _relayout)` (10174) | B |
| 10 | 10178–10195 | `_size_cmp` closure def (10178–10185); schedules: `after_idle` (10186), `after(120)` (10191), `after(400)` (10194), `after(1500)` (10195) | D |
| 11 | 10205–10210 | **blocking geometry pass** (2.2.68 fix): `self.plan_cmp.update_idletasks()` (10206); `_size_cmp()` (10207); `self.plan_cmp.update_idletasks()` (10208); wrapped in try/except | **B** |
| 12 | 10215–10218 | `self.plan_cmp.bind("<Configure>", lambda e: ... itemconfigure(self._cmp_win, height=self.plan_cmp.winfo_reqheight()))` — replace-bind each build, not `add="+"` | D |
| 13 | 10219–10220 | `if getattr(self, "_xbar", None) is not None: self.root.after_idle(self._xbar.sync)` | D |

The only `update*` calls in the whole strip region (verified by grep): 10206 and 10208
(`plan_cmp.update_idletasks()`), plus `self.root.update_idletasks()` at 8330 in the
render tail immediately before the 8331 call. **No bare `.update()` anywhere in the
strip code.**

Every `after()` the build itself schedules: 10186 `after_idle(_size_cmp)`, 10191
`after(120, _size_cmp)`, 10194 `after(400, _size_cmp)`, 10195 `after(1500, _size_cmp)`,
10220 `after_idle(self._xbar.sync)`.

`_size_cmp`/`_relayout` call sites: `_relayout()` sync at 10173, bind at 10174;
`_size_cmp()` sync at 10207 + 4 scheduled ticks (above).

Final state attributes set by the build chain: `_cmp_mode` (9955), `_cover_imgs`
(9910), `_cmp_cover_slots` (9911); via `_cmp_cover_thumb`: `slots[key]`, `_covers[key]`
(`_CMP_INFLIGHT`), `_cover_ts[key]`, `_cover_tries[key]`, `_cmp_cover_mem[key]`
(9828); via `_cmp_blank`: `_cover_blanks[kind]`.

---

## 3. `_cmp_verify_pass` (9894–9905) + `_cmp_strip_ok` (9871–9892) — verbatim

```python
9894:     def _cmp_verify_pass(self):
9895:         """2.2.59: 180ms after a select render, confirm the strip really
9896:         built; one heal re-render per selection, never a loop."""
9897:         self._cmp_pass_pending = False
9898:         if self._plan_cmp_idx is None or getattr(self, "_cmp_healed", False):
9899:             return
9900:         if self._cmp_strip_ok():
9901:             return
9902:         self._cmp_healed = True
9903:         self.log_line("Compare strip: incomplete render - rebuilding once.",
9904:                       "info")
9905:         self._render_plan_compare(self._plan_cmp_idx)
```

```python
9871:     def _cmp_strip_ok(self):
9872:         """2.2.59: both panel headers and both Open buttons present, or the
9873:         last render died mid-build / never ran. 2.3.0: the single-card
9874:         modes (sc/yt delivery rows) build ONE header and ONE button, so
9875:         the floor follows the selected row's mode - otherwise the verify
9876:         pass would heal a complete single-card strip on every click."""
9877:         heads = btns = 0
9878:         for w in self.plan_cmp.winfo_children():
9879:             for c in w.winfo_children():
9880:                 try:
9881:                     if c.winfo_class() == "Label":
9882:                         if (c.cget("text") or "") in ("SOUNDCLOUD",
9883:                                                       "YOUTUBE",
9884:                                                       "BEATPORT"):
9885:                             heads += 1
9886:                     elif c.winfo_class() == "TButton":
9887:                         btns += 1
9888:                 except Exception:                             # noqa: BLE001
9889:                     pass
9890:         if getattr(self, "_cmp_mode", "bp") != "bp":
9891:             return heads >= 1 and btns >= 1
9892:         return heads >= 2 and btns >= 2
```

Re-checks: structural only — counts header Labels (text in SOUNDCLOUD/YOUTUBE/BEATPORT)
and TButtons two levels deep (panel grandchildren). Floor: 2+2 in bp mode, 1+1 in sc/yt
mode per `_cmp_mode`. Heals by calling `_render_plan_compare(self._plan_cmp_idx)`;
`_cmp_healed` (reset per click at 9486) allows one heal per selection. The heal's own
render re-schedules a verify (pass_pending was just cleared at 9897) but that pass exits
on the `_cmp_healed` guard — never a loop.

---

## 4. `_size_cmp` and `_relayout` — definitions + tick schedule

Both are **closures inside `_cmp_build`** (no module/method-level defs; grep confirms the
only defs are 10131 and 10178).

```python
10178:         def _size_cmp():
10179:             try:
10180:                 self._cmp_wrap.itemconfigure(
10181:                     self._cmp_win,
10182:                     width=self._cmp_wrap.winfo_width(),
10183:                     height=self.plan_cmp.winfo_reqheight())
10184:             except Exception:                                      # noqa: BLE001
10185:                 pass
```

Tick schedule (each build re-arms all four; none are cancelled):

```python
10186:         self.root.after_idle(_size_cmp)
10191:         self.root.after(120, _size_cmp)
10194:         self.root.after(400, _size_cmp)
10195:         self.root.after(1500, _size_cmp)
```

```python
10131:         def _relayout(_ev=None, chips=chips, box=chiprow, midf=mid):
10132:             """2.2.48: chips wrap instead of clipping at the panel edge.
10133:             Rows of chips packed top-to-bottom inside chiprow, split
10134:             whenever the next chip would cross the middle panel's width;
10135:             re-runs on resize so a narrowed window re-wraps, never cuts.
10136:             2.2.67: rows pack without fill="x" so each shrinks to its chips
10137:             and pack's center anchor centres it in the full-width chiprow
10138:             (2.2.65's changelog claimed this; the diff never landed it)."""
10139:             # 2.2.49: re-rendering the strip destroys the old chiprow, but
10140:             # Configure events queued on it can fire afterwards; the
10141:             # closure's widgets are gone by then and the callback TclErrors
10142:             # into the app's error dialog. Bail out on dead widgets.
10143:             if not box.winfo_exists() or not midf.winfo_exists():
10144:                 return
10145:             chips = [c for c in chips if c.winfo_exists()]
10146:             if not chips:
10147:                 return
10148:             budget = midf.winfo_width() - 22
10149:             if budget < 120:
10150:                 budget = 342          # unmapped mid: the preview's clip width
10151:             for w in box.winfo_children():
10152:                 if w.winfo_class() == "Frame":   # rows only, never the chips:
10153:                     w.destroy()                  # chips stay chiprow children
10154:             row = None
10155:             rows = []
10156:             used = 0
10157:             for chip in chips:
10158:                 wdt = chip.winfo_reqwidth() + 4
10159:                 if row is None or used + wdt > budget:
10160:                     row = tk.Frame(box, bg=CARD)
10161:                     row.pack(side="top")
10162:                     if rows:
10163:                         row.pack_configure(pady=(4, 0))
10164:                     rows.append(row)
10165:                     used = 0
10166:                 chip.pack_forget()
10167:                 chip.pack(in_=row, side="left", padx=(0, 4))
10168:                 used += wdt
10169:             # rows are created after the chips, so they stack above them:
10170:             # lift every chip back on top or the row frames paint over it
10171:             for chip in chips:
10172:                 chip.lift()
10173:         _relayout()
10174:         chiprow.bind("<Configure>", _relayout)
```

Scheduling: `_relayout` runs once synchronously (10173) and on every chiprow `<Configure>`
(10174) — no timed ticks. Dead-widget guard (10143–10144) is the 2.2.49 fix for queued
Configure events firing after a rebuild destroyed the chiprow.

---

## 5. Cover path

### `_spawn_cover_fetch` (9653–9670) — one daemon thread per key

```python
9653:     def _spawn_cover_fetch(self, key):
9654:         """2.2.59: one background fetch per in-flight sentinel. 2.2.60: the
9655:         landing goes through _cmp_cover_apply, which swaps pixels inside
9656:         the slot Label instead of rebuilding the strip, so a cold click
9657:         swaps a "?" square for art without a blink; a transient miss
9658:         re-applies after _COVER_RETRY_MS so the retry budget fires."""
9659:         cache = self._cover_cache()
9660:
9661:         def worker():
9662:             try:
9663:                 got = self._cmp_cover_fetch(key)
9664:             except Exception:                                  # noqa: BLE001
9665:                 got = self._CMP_RETRY
9666:             cache[key] = got
9667:             delay = (self._COVER_RETRY_MS
9668:                      if got is self._CMP_RETRY else 0)
9669:             self._post_after(delay, self._cmp_cover_apply)
9670:         threading.Thread(target=worker, daemon=True).start()
```

Thread: yes — `threading.Thread(daemon=True)`, one per key, **no pool cap on this path**
(the cap `_COVER_POOL=8` applies only to `_cmp_preload`). Landing posts
`_cmp_cover_apply` via `_post_after` (9637–9651: retries `root.after` up to 150×20 ms on
RuntimeError "main thread is not in main loop", then gives up returning None). Fetch
backends in `_cmp_cover_fetch` (9604–9635): `("sc", id)` → `sc_track_artwork` +
urllib GET (timeout 20); `("bp", tid)` → BeatportClient track detail →
`release.image` then `image` bytes; anything else → None.

### `_cmp_cover_apply` (9672–9711) — Tk-side mutations

Walks `self._cmp_cover_slots` (snapshot via `list(slots)`); per key:
- dead/missing Label → `del slots[key]` (9683–9688);
- `_CMP_RETRY` in cache: tries < 3 → `_cover_tries[key] += 1`, `cache[key] =
  _CMP_INFLIGHT`, `_cover_ts[key] = time.monotonic()`, re-`_spawn_cover_fetch(key)`
  (9690–9697); budget spent → `lab.configure(image=self._cmp_blank("e"))`,
  `del slots[key]` (9698–9699);
- still `_CMP_INFLIGHT` or `"?"` → `continue` (9701–9702, leave slot alone);
- falsy (permanent miss) → plain square `"e"`, `del slots[key]` (9703–9706);
- bytes → `ph = self._cmp_cover_photo(b)` (builds 72px LANCZOS center-crop PhotoImage,
  appends to `_cover_imgs`, 9559–9572); `None` → `continue` (9707–9709); else
  `lab.configure(image=ph)`, `del slots[key]` (9710–9711).

Mutates: the slot Label's `image` (in-place, no rebuild), `_cmp_cover_slots` (deletes),
`_cover_tries`, `_cover_ts`, `_covers` (via spawn path), `_cover_imgs` (append).
Note: apply does **not** consult `_cmp_cover_mem` — a landing builds a fresh
PhotoImage even if a memoized one exists for the key.

### `_cmp_preload` (9718–9773) — what it warms

After every plan render (called at 8287 inside `_render_plan`'s try block). Per row:
keys `("sc", ent.id)` (skipped for `extractor_key == "Youtube"`, 9738–9740) and
`("bp", cv.id)` (skipped when no id, 9736–9737). Skips keys already bytes/permanent-miss
(9746–9747) and in-flight markers younger than `_COVER_STALE_S` (9742–9745). Remaining
keys are marked `_CMP_INFLIGHT` **first** (9748–9750, so a click mid-burst reuses the
fetch), logged ("Cover preload: N covers started.", 9753), then drained by
`min(_COVER_POOL, len(todo))` worker threads (9772–9773) sharing one `queue.Queue`;
each worker posts `_cmp_cover_apply` after every key (9770).

### `_cmp_cover_thumb` (9775–9829) — verbatim

```python
9775:     def _cmp_cover_thumb(self, parent, key):
9776:         """Fixed _COVER_PX cover slot inside `parent`, ALWAYS a Label:
9777:         cached bytes render the photo; a key a fetch owns renders the ghost
9778:         "?" square and registers in _cmp_cover_slots so _cmp_cover_apply
9779:         can swap it in place; a permanent miss renders the plain square.
9780:         Image-sized Labels keep the strip the same height either way, so
9781:         art landing is a pixel swap - no jump, no blink, no loading frame
9782:         (2.2.60). A cold key still spawns its fetch here; the preload pool
9783:         warms every row's keys before the first click ever looks."""
9784:         cache = self._cover_cache()
9785:         slots = self._cmp_cover_slots
9786:         b = cache.get(key, "?")
9787:         if b is self._CMP_INFLIGHT:
9788:             if time.monotonic() - self._cover_ts.get(key, 0.0) \
9789:                     < self._COVER_STALE_S:
9790:                 # genuinely in flight: reserve the slot, no dupe fetch
9791:                 lab = tk.Label(parent, bg=BG, bd=0,
9792:                                image=self._cmp_blank("q"))
9793:                 slots[key] = lab
9794:                 return lab
9795:             b = "?"                      # dead worker: fall through
9796:         if b == "?":
9797:             cache[key] = self._CMP_INFLIGHT
9798:             self._cover_ts[key] = time.monotonic()
9799:             self._spawn_cover_fetch(key)
9800:             b = self._CMP_INFLIGHT
9801:         if b is self._CMP_RETRY:
9802:             if self._cover_tries.get(key, 0) < self._COVER_TRIES:
9803:                 self._cover_tries[key] = self._cover_tries.get(key, 0) + 1
9804:                 cache[key] = self._CMP_INFLIGHT
9805:                 self._cover_ts[key] = time.monotonic()
9806:                 self._spawn_cover_fetch(key)
9807:                 b = self._CMP_INFLIGHT
9808:             else:
9809:                 b = None                 # budget spent: plain square
9810:         if b is self._CMP_INFLIGHT:
9811:             # cold-spawned or retry-respawned: reserve the "?" slot; the
9812:             # worker's landing swaps this Label in place (2.2.60)
9813:             lab = tk.Label(parent, bg=BG, bd=0,
9814:                            image=self._cmp_blank("q"))
9815:             slots[key] = lab
9816:             return lab
9817:         if b is None:
9818:             return tk.Label(parent, bg=BG, bd=0,
9819:                             image=self._cmp_blank("e"))
9820:         # 2.2.63: reuse the pixmap this key already owns when present -
9821:         # a re-clicked row shows the finished art on its first frame
9822:         ph = self._cmp_cover_mem.get(key)
9823:         if ph is None:
9824:             ph = self._cmp_cover_photo(b)
9825:         if ph is None:
9826:             return tk.Label(parent, bg=BG, bd=0,
9827:                             image=self._cmp_blank("e"))
9828:         self._cmp_cover_mem[key] = ph
9829:         return tk.Label(parent, bg=BG, bd=0, image=ph)
```

Always returns a Label (the `if th is not None` guards at 9980/10018 are dead defense).
Blank pixmaps `_cmp_blank` (9574–9602): `"q"` = BG square with ghost "?", `"e"` = plain
BG square, both memoized in `_cover_blanks`, PIL-fallback to bare `tk.PhotoImage`.

---

## 6. Call sites of `_render_plan_compare` + the `_plan_cmp_idx` state machine

Grep: call sites 8331, 9487, 9858, 9905; def 9831; comment refs 354, 366, 9920.

**a) 8331 — render tail of `_render_plan` (8034), no idx:**

```python
8323:             with open(doc_path, "w", encoding="utf-8") as fh:
8324:                 json.dump({"generated": payload.get("generated"),
8325:                            "policy": payload.get("policy"), "lanes": lanes,
8326:                            "summary": dict(s) if s else {}, "rows": rows},
8327:                           fh, indent=1, ensure_ascii=False, default=str)
8328:         except (OSError, TypeError, ValueError):
8329:             pass
8330:         self.root.update_idletasks()
8331:         self._render_plan_compare()
8332:         # 2.2.61: deferred - the table's own reqheight only refreshes once
8333:         # the freshly inserted rows are laid out, and a synchronous read
8334:         # there sees an empty table and undershot the floor.
8335:         self.root.after_idle(self._enforce_plan_floor)
8336:         self.root.after(150, self._enforce_plan_floor)
```

Reached from every full re-render: fresh plan landing, `_plan_set_conf` (8601–8610,
rclick/bulk toggle), `_plan_rev_toggle` (8443–8458, strip's clean toggle),
`_plan_weak_bulk` (9496–9506). No idx → rebuilds the stashed `_plan_cmp_idx`.

**b) 9487 — `_on_plan_select` (bound at 7356 `plan_tv.bind("<<TreeviewSelect>>", ...)`):**

```python
9479:         sel = self.plan_tv.selection()
9480:         idx = None
9481:         if sel:
9482:             try:
9483:                 idx = int(sel[0])
9484:             except ValueError:
9485:                 idx = None
9486:         self._cmp_healed = False        # 2.2.59: fresh heal budget per click
9487:         self._render_plan_compare(idx)
9488:         self._plan_overlay_sync()       # 2.3.4: selection band + labels
```

Treeview iids are `str(i)` (8215), so `int(sel[0])` is the row index. Right-click
(`_on_plan_rclick`, 9446–9472) reaches this via `selection_set` (9466–9467) — it does
not call the render directly; its decision flip then goes through `_plan_set_conf` →
`_render_plan` → 8331.

**c) 9858 — exception retry, no idx** (re-reads `_plan_cmp_idx`; quoted in §1).

**d) 9905 — verify heal, with idx** (quoted in §3).

### `_plan_cmp_idx` reads/writes (grep, complete)

| Line | Kind | Context |
|------|------|---------|
| 6756 | write None | init in the router-card builder ("row the compare strip shows (2.2.12)") |
| 8274 | write None | `_render_plan`, `if fresh:` — fresh payload resets the strip to the hint |
| 8587 | write None | `_plan_clear` (8575+) — plan window hidden, idx cleared |
| 9843 | write idx | `_render_plan_compare` from arg |
| 9844 | read | fallback for no-arg calls |
| 9898 | read | verify-pass None guard |
| 9905 | read | heal re-render target |

`fresh` (8041–8042): `self._plan_doc is not payload or len(self._plan_conf) != len(rows)`
— same-object re-renders (toggles) keep idx; new payloads clear it.

State machine: **None → hint strip** (fresh render / clear / empty selection). **idx →
that row's card**, kept across same-doc re-renders (toggles, clean toggle, bulk) so the
comparison survives. Note `_render_plan` deletes all tree children (8053) and never
re-selects, so after any re-render the *table* has no selection while the *strip* keeps
its row — documented intent ("the last row stays shown across re-renders", 9477–9478).

---

## 7. `_ov_steps` (7486–7496) / `_ov_hint_text` (7498–7521) — verbatim

```python
7486:     def _ov_steps(self):
7487:         """rev-4.1 opt-in checkboxes → the router's step list (fixed
7488:         aac → sc order; the router re-sorts anyway). 2.2.52: the "sc"
7489:         step rides the source pair - both boxes checked = the old
7490:         SoundCloud opt-in."""
7491:         steps = []
7492:         if self.var_ov_aac.get():
7493:             steps.append("aac")
7494:         if self._src_sc_fallback():
7495:             steps.append("sc")
7496:         return steps
```

```python
7498:     def _ov_hint_text(self):
7499:         """Live hint for the opt-in row — one plain sentence per state:
7500:         the hint states the ROUTE, the hint-tooltip keeps the mechanism.
7501:         2.2.28 (preview §3, 1B+2D): the static "After the 10 FLACs:" row
7502:         label dies — its claim was false in two of three lane states —
7503:         and the cap words live inside the PRO sentences where the lane
7504:         makes them true (user's wording: "After the 10 FLACs", not the
7505:         draft's "Past the")."""
7506:         if self._lane_effective() == "stream":
7507:             return ("Every track as FLAC — no meter. The boxes only catch "
7508:                     "Beatport's misses.")
7509:         aac = self.var_ov_aac.get()
7510:         sc = self._src_sc_fallback()
7511:         if aac and sc:
7512:             return ("After the 10 FLACs: AAC (50/day), then SoundCloud, "
7513:                     "then skip.")
7514:         if aac:
7515:             return ("After the 10 FLACs: AAC 256 continues (its 50/day), "
7516:                     "then skip.")
7517:         if sc:
7518:             return ("After the 10 FLACs: SoundCloud takes the rest (AAC "
7519:                     "first when checked).")
7520:         return ("After the 10 FLACs: nothing checked — the rest skips and "
7521:                 "returns tomorrow.")
```

(These two are the router opt-in row's helpers, not compare-strip code — audited as
requested; no interaction with the strip.)

---

## 8. Failure modes

**F1 — Hint vs selected row (by design + one real edge).**
- Toggle paths: `_render_plan` deletes all children (8053) → selection empties →
  `<<TreeviewSelect>>` fires → `_on_plan_select` builds with the still-stashed idx
  (8274's reset only runs on fresh) → tail 8331 rebuilds the same idx. Net: **card shown
  with no row selected** — intentional (9477–9478 docstring).
- Fresh render with a prior selection: the delete-triggered select fires *before* 8274
  clears idx → old card built → 8274 sets None → tail builds the **hint**. Net state is
  consistent (hint, no selection) but costs two extra builds per fresh render, and the
  delete-triggered build (idx not None) also arms a verify pass that fires at +180 ms and
  exits on the None guard.
- True "hint while a row IS selected": only the defensive `ValueError` path in
  `_on_plan_select` (9482–9485) — iids are always `str(i)` (8215), so unreachable in
  practice. The out-of-range idx guard (9913) likewise falls back to the hint **silently**
  (no log line) — safe but hides a stale-idx bug if one ever appears.

**F2 — `_plan_cmp_idx` vs rendered strip disagree.**
- `_cmp_build` guard 9913: stale idx (row count shrank) → hint, silent. `fresh` forces a
  reset on any length change (8041–8042), so the window for divergence is narrow.
- `_plan_conf[idx]` IndexError (9942) if conf is shorter than rows → caught by the
  try/except → retry → error label. Guarded by the same `fresh` length check.
- Retry at 9858 carries no idx: if the user clicked another row inside the 250 ms window,
  the retry renders the *newer* idx — correct, not a divergence.

**F3 — Verify/retry interleave on a double failure.** First failure at t=0 arms BOTH the
+180 ms verify and the +250 ms retry. At +180 the strip is empty (children destroyed) →
verify heals (`_cmp_healed=True`) → that heal arms another verify (+360, exits on the
healed guard). At +250 the exception retry fires on top of the healed strip — harmless
(idempotent destroy-then-build) but a redundant rebuild; if the retry's build also fails,
`_cmp_exc_tried` is still True → error label, and the +360 verify can rebuild over it.
Converges; no loop (both latches hold). Latch reset only on success (9866) and per click
(9486).

**F4 — `_cmp_mode` staleness.** Set at 9955, *after* which a death in stage 4+ (e.g.
`_cmp_cover_thumb` at 9979) leaves the *previous* build's mode for `_cmp_strip_ok`'s
floor (9890). A one-card death could be judged against a 2+2 floor → heal fires (harmless,
one rebuild) or a 2-card death against a 1+1 floor (missed heal until next click).

**F5 — Dead-worker "?" ghost.** A worker that dies without posting (killed thread, or
`_post_after` giving up after 150×20 ms, 9646–9651) leaves `cache[key]=_CMP_INFLIGHT`:
- the live strip's slot keeps its "?" until the next rebuild — `_cmp_cover_apply` only
  runs on landings, and other slots that are still inflight hit `continue` (9701–9702);
- the stale-window re-spawn (9788–9795 / 9742–9745, `_COVER_STALE_S=30`) only fires on a
  later thumb build or preload, i.e. after a rebuild. Ghost persists across clicks of the
  same row until then.
- Related: apply's PIL-failure path (9707–9709) `continue`s with bytes already cached —
  slot keeps the "?" image until a rebuild's thumb builds the photo.

**F6 — Unbounded growth.** Per-rebuild: none — `plan_cmp` children destroyed at 9908–9909;
chiprow + its `<Configure>` bind die with it; `plan_cmp`'s own bind (10215) is a
replace-bind, not `add="+"`; `_cmp_cover_slots` reset at 9911. Session-bounded (not
rebuild-bounded) growth:
- **`_cmp_cover_mem` (9552, written 9828) is never cleared** — not on fresh render, not on
  `_plan_clear`. ≤2 keys per row (~72×72×4 ≈ 20 KB/pixmap); a 400-row plan ≈ 16 MB worst
  case, accumulating across plan changes for the session. The only other unbounded-ish
  dicts (`_covers`, `_cover_tries`, `_cover_ts`, `_cover_blanks`) are per-key and small.
- `_cover_imgs` (9547/9910/9850): cleared per build but appended per `_cmp_cover_photo`
  call — including every apply landing (9707→9569) and every thumb build; bounded within
  one strip generation.
- `_size_cmp` ticks (10186–10195) are never cancelled: rapid row clicks stack up to
  4×N pending idempotent callbacks (try/except-guarded, reqheight re-reads — no leak,
  minor churn).

**F7 — Comment/structure drift (cosmetic).** 9919–9922 says "the same place
_render_plan_compare's yt_row reads it below" but `yt_row` lives in `_cmp_build` (9953),
not `_render_plan_compare` — stale reference from when the two were one function.
Behavior correct (both read `ent["extractor_key"]`); only the comment misleads.

**F8 — `_relayout` churn.** Every chiprow `<Configure>` destroys and recreates all row
frames and re-packs every chip (10151–10168) — O(chips) per event, bounded by ≤8 chips;
the dead-widget guard (10143) covers post-destroy queued events.

**Verdict:** no unbounded child accumulation; the strip's rebuild/verify/retry machinery
converges in every traced race. Real (small) issues: never-cleared `_cmp_cover_mem`
(F6), dead-worker ghost persisting until rebuild (F5), `_cmp_mode` staleness window (F4),
silent hint fallback for out-of-range idx (F1), double-failure interleave double-build
(F3), stale comment (F7).

---

*Audit method: direct reads of 9544–10233, 7470–7539, 8034–8108, 8195–8344, 8443–8467,
8575–8645, 6745–6769, 7180–7239, 270–379, 9430–9545; greps for `_render_plan_compare`,
`_plan_cmp_idx`, `_size_cmp|_relayout`, `plan_cmp`, `_cmp_preload|_cmp_cover_apply|
_cmp_cover_mem|_cmp_healed|_cmp_pass_pending|_cmp_exc_tried|_cmp_mode`, constant defs,
`_on_plan_select|TreeviewSelect`, `_plan_rev_toggle|_no_clean_titles`, helper defs, and
`update_idletasks|.update()`. No edits, no writes to the source.*