# pyw Pasted-URL → Plan Entries — Exact Map

Source: `E:\Strata Workspace\beatport-downloader-rs\reference\beatport-downloader.pyw`
(14,347 lines). Read-only map; every line number below is a true file line of that
file. Router internals (`plan_rows`, `_summarize`) live in the sibling module
`source_router.py` (imported as `_sr`); the pyw side is mapped completely.

---

## Q1 — Plan button flow (`start_plan` 7865 → `_plan_worker` 7906)

**`start_plan` (7865-7904)** — docstring 7866-7867:

```python
def start_plan(self):
    """Plan button: extract + route the checked playlists (and pasted
    URLs) into the preview table. Nothing downloads."""
```

Step by step:

1. Guard `_router_ok` (7868); guard "a download, preview or plan is already running"
   (7870-7873).
2. `urls = self.read_cfg()` (7875). `read_cfg` (12651-12692) refreshes `self.cfg`
   from the widgets — including `"urls": self.urls.get("1.0", "end").strip()`
   (12676) and `"playlists": self.collect_playlists()` (12677) — and returns the
   paste-box lines as a list (12691-12692):
   ```python
   urls = [u for u in self.cfg["urls"].replace("\r", "\n").split("\n") if u.strip()]
   return [u.strip() for u in urls]
   ```
   Playlist spec shape (`collect_playlists`, 12394-12408):
   `{"url": url, "name": name, "folder": f.get().strip(), "on": on, "sc_title": cache}`
   (a visible ghost placeholder counts as blank name, 12397-12399).
3. Split checked vs unticked (7880-7881):
   ```python
   with_url = [p for p in self.cfg["playlists"] if p["url"]]
   playlists = [p for p in with_url if p.get("on", True)]
   ```
   Empty-input warnings (7882-7891). Zen profile resolve guard (7897).
4. Spawn `threading.Thread(target=self._plan_worker, args=(urls, playlists))`
   (7903-7904).

**`_plan_worker` (7906-7973)** — "Extract per-entry data + run the router — all
network (SC api-v2 for titles/durations, BP search for matches), worker thread only.
Emits plan_done / plan_err on the queue." (7907-7909)

1. `policy = self._router_policy_cfg()` (7911; def 7613-7641 — Tk-free policy dict
   from cfg: source_mode, bp_lane, auto_weak, weak_edit_sc, bp_only, bp_overflow,
   `subfolder: "playlist" if cfg bp_subfolder else "flat"` (7635-7636), duration_tol,
   bp_throttle, quota_used).
2. **Checked playlists first** (7918-7927):
   ```python
   for p in playlists:
       _name, sub = self._playlist_folder_name(p, used_names)
       if not self.cfg.get("bp_subfolder", True):
           sub = self.cfg["folder"]       # flat: one shared folder
       arch = (os.path.join(sub, "archive.txt")
               if self.cfg.get("skip_seen", True) else None)
       n = 0
       for e in self._extract_plan_entries(p["url"]):
           n += 1
           entries.append(self._plan_entry_for(e, sub, arch, n))
   ```
3. **Pasted URLs** (7928-7935): same loop but `sub = self.cfg["folder"]` (7929,
   always flat — pasted URLs never get a playlist subfolder), same arch rule
   (7930-7931), same `_extract_plan_entries` / `_plan_entry_for` (7932-7935).
4. Empty → `plan_err "nothing to plan — no entries extracted"` (7936-7939).
5. `clients = self._router_clients(log=log, lane=policy["bp_lane"])` (7944; def
   7643 — LINK token bundle first, web fallback).
6. `bp_cache_load(self._bp_cache)` (7956);
   `rows, meta = _sr.plan_rows(entries, policy, clients=clients, cache=self._bp_cache, log=log, workers=3)`
   (7957-7959).
7. Queue `("plan_done", {"rows": rows, "meta": meta, "policy": policy, "generated": ...})`
   (7967-7969) BEFORE `bp_cache_save` (7970).

**Which URLs are flat-extracted vs api-v2-resolved:** *every* URL — playlist rows
and pasted tracks alike — goes through `_extract_plan_entries` (yt-dlp flat
extraction, Q2). There is no URL-class branch at plan time. api-v2 `track_meta`
is a **per-entry metadata enrichment**, applied inside `router_entry_for` only to
entries whose url contains `"soundcloud.com"` (14125). BP/YouTube entries get no
SC enrichment; Beatport matching happens inside `_sr.plan_rows`.

**plan_done handler** (queue pump, 13977-13985): re-enables the Plan button, then
`self._render_plan(payload)` (def 8098).

---

## Q2 — Flat extraction (`_extract_plan_entries` 7975, `_entries_for` 1692)

**`_extract_plan_entries` (7975-7983)**:

```python
def _extract_plan_entries(self, url):
    """Flat-extract one URL (track or playlist) into the Downloader's
    entry shape — the same _entries_for the download path uses."""
    import yt_dlp
    d = Downloader(self.q.put, self.cancel, self.pause)
    opts = build_options(self.cfg, self.ffmpeg)
    opts["extract_flat"] = "in_playlist"
    with yt_dlp.YoutubeDL(opts) as ydl:
        return d._entries_for(ydl, url)
```

`_plan_entry_for` (7985-7988) is a one-liner delegating to module-level
`router_entry_for(e, sub, arch, idx)` (14108).

**yt-dlp options** — `build_options(cfg, ffmpeg_path)` (2026-2110+):

- `outtmpl = os.path.join(cfg["folder"], FILENAME_TEMPLATE)` (2028;
  `FILENAME_TEMPLATE = "%(title)s.%(ext)s"` at 1057).
- No `noplaylist` key on purpose (2031-2034): "playlist/mix/set links are expanded
  by this app itself (Downloader._entries_for)".
- `restrictfilenames: False`, `windowsfilenames: True`, `ignoreconfig: True`,
  `overwrites: False`, `concurrent_fragment_downloads: 4`, `bp_redo` (2035-2044).
- `ffmpeg_location` only when a real binary (2046-2049).
- Format: mp4 → `bestvideo[ext=mp4]+bestaudio[ext=m4a]/best[ext=mp4]/best[format_id!*=preview]`
  (2057-2060); audio → `bestaudio[format_id!*=preview]/best[format_id!*=preview]`
  (2062-2063) — the `!*=preview` filter makes Go+ 30s stubs fail extraction so
  they route to the YouTube retry (2051-2056). Postprocessors FFmpegExtractAudio /
  FFmpegMetadata / EmbedThumbnail (2076-2085).
- Cookies: explicit `cookiefile` wins, else `cookiesfrombrowser` zen/browser
  (2086-2101). `extractor_args.youtube.player_client = [tv_embedded, web, tv, mweb]`
  (2106-2107).
- Plan path then overrides/adds: `opts["extract_flat"] = "in_playlist"` (7981;
  CLI twin 14186).

**`Downloader._entries_for` (1692-1711)** — the iteration source:

```python
def _entries_for(self, ydl, url):
    """Flat entry list for a URL. DRM-protected single tracks already fail
    here (extraction refuses them), so they are returned pre-flagged."""
    try:
        res = ydl.extract_info(url, download=False, process=False)
    except Exception as exc:                                  # noqa: BLE001
        if self._is_drm(exc):
            return [{"url": url, "drm": True}]
        raise
    ents = res.get("entries") if isinstance(res, dict) else None
    if ents:
        return [{"url": e["url"], "drm": False, "id": e.get("id"),
                 "title": e.get("title"),
                 "extractor_key": e.get("extractor_key")}
                for e in ents if e and e.get("url")]
    if isinstance(res, dict) and res.get("url"):
        return [{"url": res["url"], "drm": False, "id": res.get("id"),
                 "title": res.get("title"),
                 "extractor_key": res.get("extractor_key")}]
    return [{"url": url, "drm": False}]
```

- Call: `extract_info(url, download=False, process=False)` (1696).
- **Entry fields carried:** `url`, `drm` (bool), `id`, `title`, `extractor_key`.
  **No duration** — flat entries carry none; duration is filled later from
  api-v2 (Q4).
- DRM exception (`_is_drm` = `"drm" in str(exc).lower()`, 1623-1624) →
  single pre-flagged entry `[{"url": url, "drm": True}]` (1699).
- Playlist → one dict per flat entry with a url (1701-1706).
- Single resource → one dict from `res["url"]` (1707-1710).
- Nothing usable → bare `[{"url": url, "drm": False}]` (1711).

**Where `sub`/`arch` come from:** not from the extractor — `_plan_worker` assigns
them per source (7919-7923 playlists, 7929-7931 pasted) and `router_entry_for`
rides them onto the entry (14122: `"sub": sub, "arch": arch`).

**CLI twin — `run_plan_cli` (14164-14224)**, extraction at 14176-14192:

```python
for u in a.url:
    if a.subfolder == "playlist":
        slug = re.sub(r"[^A-Za-z0-9]+", "_",
                      u.rstrip("/").split("/")[-1]).strip("_")[:60] or "playlist"
        sub = os.path.join(cfg["folder"], slug)
    else:
        sub = cfg["folder"]
    arch = os.path.join(sub, "archive.txt")
    opts = build_options(cfg, shutil.which("ffmpeg") or "")
    opts["extract_flat"] = "in_playlist"
    with yt_dlp.YoutubeDL(opts) as ydl:
        flat = d._entries_for(ydl, u)
    for n, e in enumerate(flat, 1):
        entries.append(router_entry_for(e, sub, arch, n))
```

Differences vs GUI: subfolder slug is derived from the URL's last path segment
(non-alnum → `_`, max 60 chars, fallback "playlist") instead of `_playlist_folder_name`;
`arch` is unconditional (no skip_seen gate); `--subfolder flat` option at
14252-14255.

---

## Q3 — Set slug (`sc_set_slug` 2637)

```python
def sc_set_slug(url: str):
    """The set slug — the last path segment of a SoundCloud /sets/ URL — or ""
    for anything else. Shown instantly as the ghost placeholder while the real
    title resolves (oEmbed can take seconds), and used as the oEmbed-failure
    fallback — same string either way."""
    if "/sets/" not in url:
        return ""
    clean = url.split("?", 1)[0].split("#", 1)[0].rstrip("/")
    seg = clean.rsplit("/", 1)[-1].strip()
    return seg
```

Two uses, both about the playlist **name field / display title**, not the folder
directly:

1. **Instant ghost placeholder** in the playlist row's blank name field:
   - `_refresh_all_ghosts` (12530-12539): `title = (self._pl_title_cache.get(u.get().strip(), "") or sc_set_slug(u.get().strip()))` (12534-12535) → `_set_ghost(i, title)`.
   - `_pl_name_focus_out` (12545-12553): same cache-or-slug on focus leave (12551).
   - `_schedule_title_resolutions` (12571-12589): "Instant placeholder: for /sets/
     URLs the slug is the resolver's own fallback title, so show it right away
     instead of leaving the field blank while oEmbed is in flight" (12577-12580);
     `slug = sc_set_slug(url)` → `_set_ghost(i, slug)` (12582-12584); then a worker
     thread resolves the real title via `sc_set_title` (12588-12589, 12591-12593).
2. **oEmbed-failure fallback title** inside `sc_set_title` (2649-2669):
   `if not title: title = sc_set_slug(url)` (2667-2668). `sc_set_title` is what
   `_playlist_folder_name` uses for blank names (8008) — so the slug reaches
   **folder naming indirectly** when oEmbed fails.

`_set_ghost` (12493-12515) only fills a *blank* name field, styled `Ghost.TEntry`;
`collect_playlists` treats a visible ghost as blank (12397-12399).

---

## Q4 — Entry constructors (2717 / 2788 / 2871 + the real builder 14108)

### `sc_track_meta(url)` (2717-2785) — api-v2 resolver

- URL form: `api-v2.soundcloud.com/tracks/(\d+)` → direct `.../tracks/{id}`
  (2736-2738); anything else → `https://api-v2.soundcloud.com/resolve?url=<quoted>`
  (2740-2741). `client_id` appended with `&`/`?` correctly (2746-2748); client id
  scraped from soundcloud.com JS assets (`sc_api_client_id`, 2675-2699), with a
  401/403 invalidate-and-retry-once path (2756-2764).
- Resolve miss / no title → oEmbed fallback, returns `(title, author, None, "")`
  (2767-2770).
- On success: `pm = d.get("publisher_metadata")`; `artist = pm.artist` (2771-2772);
  upload year from `published_at`/`release_date`/`created_at` (2773-2778);
  **stash** `_SC_PM[url] = {"id": d.get("id"), "artist": artist, "isrc": pm.isrc, "year": year}`
  (2779-2781; `_SC_PM` declared 2714); returns
  `(title, author=user.username, dur_ms/1000 or None, artist)` (2782-2785).

### `sc_permalink(track_id)` (2788-2817)

api-v2 track id → `permalink_url` (human URL), same 401/403 retry. Not an entry
constructor — it feeds the compare strip's Open button (10676-10686 area).

### `sc_entry_meta(entry)` (2871-2907) — flat-entry resolver

```python
eid = entry.get("id")
url = entry.get("url") or ""
if eid is not None and str(eid).isdigit():
    ... sc_track_meta(f"https://api-v2.soundcloud.com/tracks/{eid}") ...
if "soundcloud.com" in url:
    ... sc_track_meta(url) ...
return None, "", None, ""
```

Numeric id first (2890-2899), else the entry url if it contains
`soundcloud.com` (2900-2906), else `(None, "", None, "")` (2907).

### `router_entry_for(e, sub, arch, idx)` (14108-14161) — THE router entry builder

```python
ent = {"idx": idx, "url": e.get("url"), "id": e.get("id"),
       "title": e.get("title"), "duration": None, "author": "",
       "artist": "", "drm": bool(e.get("drm")),
       "sub": sub, "arch": arch,
       "extractor_key": e.get("extractor_key")}
url = e.get("url") or ""
if "soundcloud.com" in url:
    t, author, dur, artist = sc_entry_meta(e)
    if t:
        ent["title"] = t
    ent["duration"] = dur
    ent["author"] = author
    ent["artist"] = artist
    if e.get("drm") or not t:
        # second pass: sc_track_meta(url) fills title/duration/author/artist gaps
        ...
    pm = _SC_PM.get(url)
    if pm and pm.get("isrc"):
        ent["isrc"] = pm["isrc"]
    if pm and pm.get("year"):
        ent["sc_year"] = pm["year"]
    if not ent["id"] and pm and pm.get("id"):
        ent["id"] = str(pm["id"])
return ent
```

Exact field set: **always** `idx, url, id, title, duration, author, artist, drm,
sub, arch, extractor_key`; **conditionally** `isrc` (14147-14149), `sc_year`
(14150-14153), `id` backfill from the stash (14154-14160). DRM or no-title entries
get one more `sc_track_meta(url)` pass that fills whatever the first missed
(14132-14146). **No `bpm` field on router entries** — bpm only rides the BP
side (`chosen_variant`): compare card 10489-10490, BP meta 10980-10981.

Note: `"api-v2.soundcloud.com/tracks/..."` contains `"soundcloud.com"` as a
substring, so the 14125 check accepts both the flat-entry api-v2 url and a
human permalink.

---

## Q5 — Folder + archive naming

### Playlist folder name (`_playlist_folder_name`, 7990-8033)

- `raw_name = (p["name"] or "").strip()` (7994). Named → `base = safe_folder_name(raw_name)`
  (7996-7997). Blank → resolved title: `_pl_title_cache` hit, else
  `sc_set_title(p["url"])` (oEmbed with " by <author>" tail stripped, slug
  fallback) cached (7998-8011); `base = self.safe_folder_name(sc_title)` (8011).
- `safe_folder_name` (12364-12366): strips `< > : " / \ | ? *`, strips `" ."`,
  empty → `"Playlist"`.
- Duplicate uniquification: `name, n = base, 2; while name.casefold() in used_names:
  name, n = f"{base} ({n})", n + 1` (8012-8015). Log line names the final folder
  (8016-8025).
- **Position relative to save-to** (8026-8032): per-row `folder` override —
  absolute → `sub = pf`; relative → `sub = os.path.join(self.cfg["folder"], pf)`;
  no override → `sub = os.path.join(self.cfg["folder"], name)`. So the playlist
  folder is a **subfolder of the save-to folder** (`cfg["folder"]`, from the
  folder widget or `DEFAULT_FOLDER`, read_cfg 12654).
- `bp_subfolder` off → everything collapses to the shared folder: plan side
  7920-7921 (`sub = self.cfg["folder"]`), download side `_collect_jobs`
  12815-12818 ("every playlist shares the main folder and its single
  archive.txt").
- So: folder name = playlist row's typed name, else the SC set title (oEmbed,
  slug fallback) — **not** the raw slug directly, and not the playlist title from
  flat extraction.

### archive.txt

- Location: **inside the playlist's own music folder** — design comment 4601-4606:
  "Each playlist's archive is 'archive.txt' inside its own music folder — it
  travels with the music, survives renames, and can never be shared between
  folders." Constructed at 7922 / 7930 (plan), 12835 (`_collect_jobs`), 14184
  (CLI), all `os.path.join(sub, "archive.txt")`; gated by `cfg["skip_seen"]`
  (7922-7923, 12828-12835).
- It is handed to the SC job as yt-dlp's `archive_path` (10815 confirm, 12835
  collect, 13766/13802 retry) — but `Downloader.run` **pops it back out** so the
  app, not yt-dlp, owns skip/append (1219-1227):
  ```python
  arch_path = opts.get("archive_path")
  if arch_path:
      # Skip decisions are made by this app ... New ids are appended to
      # the archive file by append_archive() after each success instead.
      ydl_opts.pop("archive_path", None)
  arch_ids = load_archive_ids(arch_path) if arch_path else set()
  ```
- Line format (`archive_id_for`, 4629-4639): `"<extractor_key> <id>"`, e.g.
  `soundcloud 12345678`; extractor inferred from the url when the entry lacks
  `extractor_key` (soundcloud.com → "soundcloud", youtube.com/youtu.be →
  "youtube", 4631-4637).
- **Append after a successful download:**
  - SC worker success branch (1381-1386): `aid2 = archive_id_for(e)` →
    `append_archive(arch_path, aid2)` (1383-1385).
  - YouTube retry worker (1949-1950): `append_archive(arch_path, yt_line)`.
  - BP worker (a Beatport delivery still records the SC id so the SC-side
    archive/skip stays consistent, 11036-11037):
    `append_archive(job["arch"], "soundcloud %s" % ent["id"])`.
- `append_archive` (4672-4678): lock + open "a" + `line + "\n"`. `load_archive_ids`
  (4615-4626) reads lines into a set. `drop_archive_line` (4642-4669) removes one
  line (temp-file + `os.replace`) when the archived file was deleted (used at
  1353-1358). All file ops serialized by `_ARCHIVE_LOCK` (4608-4612).
- Skip logic per entry (1308-1358): flat entries carry no title → resolve via
  `sc_entry_meta` for the on-disk check (1317-1320); archive-id hit + disk hit →
  silent archive skip (1330-1334); disk hit only → "already on disk" skip;
  archived but file gone → drop the archive line and re-download (1346-1358).

---

## Q6 — Single track vs playlist

**Same path for both.** A pasted non-playlist SC track URL goes through the exact
same `_extract_plan_entries` → `_entries_for` call (plan side 7928-7935; CLI
14177-14190). The branch is inside `_entries_for` (1701-1711):

- Playlist URL → `res["entries"]` present → N flat entries (1702-1706).
- Non-playlist track URL → no `entries` key; `extract_flat="in_playlist"` means
  yt-dlp flat-extracts *only inside* playlists, so a standalone URL is fully
  extracted (with `process=False` it stays a plain info dict) → the
  `isinstance(res, dict) and res.get("url")` branch (1707-1710) returns **exactly
  one entry** `{url, drm: False, id, title, extractor_key}`.
- Degenerate → `[{"url": url, "drm": False}]` (1711).
- DRM-refused single track → exception path, `[{"url": url, "drm": True}]`
  (1697-1700; `_is_drm` 1623-1624) — this is why a DRM paste's entry is "born
  id-less" (14154-14159 comment) and why `router_entry_for` backfills the id from
  `_SC_PM` (14154-14160).

So: **yes, a pasted single track is still flat-extracted** (yielding 1 entry);
api-v2 `track_meta` is never the URL's first stop — it is per-entry enrichment
applied to that 1 entry by `router_entry_for` (14124-14160).

---

## Q7 — `_confirm_plan` split (10756-10843)

```python
def _confirm_plan(self):
    """Split the confirmed plan into SC jobs (the existing Downloader
    path) and Beatport jobs (the single BP worker). SKIP/WAIT rows
    download nothing; rejected weak rows fall back to SC."""
    doc = self._plan_doc
    ...
    rows = doc["rows"]
    lane0 = (doc.get("policy") or {}).get("bp_lane")
    sc_by_pl = {}          # (sub, arch) → [sc urls], insertion-ordered
    bp_jobs = {}           # (sub, arch) → {"rows": [...], folder, arch}
    ...
    for i, r in enumerate(rows):
        ent = r.get("entry") or {}
        sub = ent.get("sub") or self.cfg["folder"]
        arch = ent.get("arch")
        src = r.get("source") or ""
        if src == "SKIP":
            n_skip += 1
            continue
        if src == "WAIT":
            n_wait += 1
            wait_days.add(r.get("day") or 2)
            continue
        # 2.2.69: any rejected BP row falls back to its SC upload
        weak_rejected = (not self._plan_conf[i]
                         and src.startswith("BP"))
        if src.startswith("BP") and not weak_rejected:
            key = (sub, arch)
            job = bp_jobs.setdefault(key, {"rows": [], "folder": sub,
                                           "arch": arch,
                                           "lane": lane0})
            job["rows"].append(r)
            n_bp += 1
            continue
        # SC row: plain SC, overflow=sc pending, or rejected weak
        url = ent.get("url")
        if not url:
            continue
        key = (sub, arch)
        if key not in sc_by_pl:
            sc_by_pl[key] = []
        sc_by_pl[key].append(url)
        n_sc += 1
```

Job building (10808-10816):

```python
jobs = []
for key, sc_urls in sc_by_pl.items():
    sub, arch = key
    popts = build_options(self.cfg, self.ffmpeg)
    popts["outtmpl"] = os.path.join(sub, FILENAME_TEMPLATE)
    if arch:
        popts["archive_path"] = arch
    jobs.append((sc_urls, popts))
bp_list = [bp_jobs[k] for k in bp_jobs]
```

Then quota bookkeeping into `cfg["bp_quota"]` (10818-10831), log line (10834-10838),
`self._plan_fetched = True` (10842), and `self._launch(jobs, bp_jobs=bp_list)`
(10843). The grouping key is exactly the `(sub, arch)` pair `router_entry_for`
stamped per entry — that is why pasted URLs (shared cfg folder) and each playlist
(subfolder + its archive.txt) become separate SC download jobs.

Twin on the retry re-route path (13715-13767): "Split exactly like _confirm_plan,
minus the _plan_conf gate: every pending-WEAK row arrives pre-accepted" (13715-13716);
`sc_by_key.setdefault((sub, arch), []).append(url)` at 13747; jobs at 13761-13767.

---

## Q8 — `bp-plan-last.json` (written in `_render_plan`, 8393-8403)

Written at the end of every `_render_plan(payload)` call (def 8098) — i.e. on the
first paint after `plan_done` (handler 13977-13985) *and* on every toggle
re-render:

```python
# the document beside the config, for the record
try:
    doc_path = os.path.join(os.path.dirname(CONFIG_FILE),
                            "bp-plan-last.json")
    with open(doc_path, "w", encoding="utf-8") as fh:
        json.dump({"generated": payload.get("generated"),
                   "policy": payload.get("policy"), "lanes": lanes,
                   "summary": dict(s) if s else {}, "rows": rows},
                  fh, indent=1, ensure_ascii=False, default=str)
except (OSError, TypeError, ValueError):
    pass
```

- `lanes = meta.get("lanes") or {}` (8325); `s = _sr._summarize(rows)[0]` (8321).
- Document shape: `{"generated", "policy", "lanes", "summary", "rows"}` — rows are
  the full router row dicts (each carrying `entry` with sub/arch, `source`,
  `chosen_variant`, ...).
- Location: beside the config file (`dirname(CONFIG_FILE)`).
- CLI twin writes the same shape to `--out` (default `bp-plan.json`, 14240-14241):
  `doc = {"generated": ..., "policy": policy, "lanes": meta.get("lanes"),
  "summary": counts, "rows": rows}` (14217-14219), dumped `indent=1,
  ensure_ascii=False, default=str` (14220-14221).

---

## Port checklist — what Rust `matcher.rs::run_batch` must add

Current Rust: `parse_urls → per-link sc_entry via api-v2 track_meta → route_one`.
Pyw-equivalent for playlist URLs, in order:

1. **Two input sources, one URL list.** Playlist rows (`{url, name, folder, on,
   sc_title}` — collect_playlists 12394-12408; ghost placeholder = blank name)
   and paste-box lines (read_cfg 12691-12692). Plan order: checked playlists
   first (7918), then pasted URLs (7928). Unticked/empty-name rules 7880-7891.
2. **Flat-extract every URL** (not per-link api-v2): yt-dlp
   `extract_flat="in_playlist"`, `extract_info(url, download=False,
   process=False)` (7981, 1696). Playlist → N entries; single track → 1 entry;
   DRM refusal → `[{url, drm: true}]` (1697-1700). Entry fields: `url, drm, id,
   title, extractor_key` — **no duration** (1701-1711).
3. **Per-source `sub`/`arch` assignment** (7919-7935):
   - Playlist: `_playlist_folder_name` (7990-8033) — row name → `safe_folder_name`
     (12364-12366); blank → SC set title (oEmbed, author-tail stripped, slug
     fallback, cached) → safe name; duplicates → `" (2)"`, `" (3)"`…; per-row
     folder override (absolute wins, else joined under save-to); default
     `save-to/<name>`. `bp_subfolder` off → flat save-to folder (7920-7921).
   - Pasted URL: `sub = save-to folder` always (7929).
   - `arch = sub/archive.txt` when skip_seen, else None (7922-7923, 7930-7931).
4. **`router_entry_for` per flat entry** (14108-14161): base fields
   `idx/url/id/title/duration/author/artist/drm/sub/arch/extractor_key`; SC
   entries (`"soundcloud.com" in url`) enriched via `sc_entry_meta` (numeric-id
   api-v2 first, then resolve/oEmbed — 2871-2907, 2717-2785); DRM/no-title get a
   second `sc_track_meta` pass; `_SC_PM` stash adds `isrc`, `sc_year`, and
   backfills `id` (14147-14160). Non-SC entries pass through unenriched.
5. **Router run:** `plan_rows(entries, policy, clients, cache, workers=3)` →
   `(rows, meta)` with `meta.lanes`, `meta.quota_used` (7957-7959); policy shape
   7628-7641.
6. **Plan document:** `{generated, policy, lanes, summary, rows}` → queue
   `plan_done` (7967-7969) + `bp-plan-last.json` beside the config (8393-8403).
7. **Confirm split by `(sub, arch)`** (10756-10843): SKIP/WAIT drop out; rejected
   weak BP rows fall back to SC; BP rows → `bp_jobs[(sub,arch)]`; SC rows →
   `sc_by_pl[(sub,arch)] = [urls]`; each key becomes one SC job with
   `outtmpl = sub/%(title)s.%(ext)s` and `archive_path = arch` (10808-10816).
8. **Download-side archive semantics:** app-owned archive (yt-dlp's
   `archive_path` popped, 1219-1227); skip checks per entry (1308-1358, with
   `sc_entry_meta` title resolution for flat entries and drop-line-and-redownload
   when the file was deleted); **append `"<extractor> <id>"` after each success**
   — SC 1382-1385, YT retry 1949-1950, BP worker records the SC id too
   (11036-11037); `archive.txt` lives inside the playlist folder (4601-4606).
9. **Set-slug ghost** (optional UI parity, but affects naming): slug = instant
   placeholder in blank name fields (12534-12535, 12551, 12582-12584) and the
   oEmbed-failure title that `_playlist_folder_name` falls back to (2667-2668,
   8008).

Facts only; no changes made. Nothing was edited — the pyw was read via read/grep
only. (This map file is the sole new file.)