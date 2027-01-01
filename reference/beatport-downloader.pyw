#!/usr/bin/env python3
"""
SoundCloud + YouTube audio downloader — a small Tkinter GUI around yt-dlp.

Double-click this file (it opens with pythonw.exe, no console window).
Needs:  python 3.x with tkinter (bundled),  pip install yt-dlp,  ffmpeg on PATH.

Headless / testing mode:
    python soundcloud-youtube-downloader.pyw --url URL [--format mp3|m4a|opus|flac|mp4]
                                             [--folder DIR] [--quality best] [--playlist]
"""

from __future__ import annotations

import ctypes
from ctypes import wintypes

import base64
import difflib
import glob
import json
import os
import queue
import re
import shlex
import shutil
import subprocess
import sys
import threading
import time
import tkinter as tk
import tkinter.font as tkfont
import traceback
from tkinter import filedialog, messagebox, ttk
import unicodedata
import zlib

# --- shared cleaning core --------------------------------------------------
# clean_core.py is the single title-cleaning engine shared with the Rekordbox
# Library Fixer, so both tools clean names identically. It lives next to this
# file, or one folder up (the workspace root) while developing. If it cannot be
# found the downloader keeps its own legacy cleaning and never fails to start.
_DL_DIR = os.path.dirname(os.path.abspath(__file__))
for _cand in (_DL_DIR, os.path.dirname(_DL_DIR)):
    if os.path.isfile(os.path.join(_cand, "clean_core.py")):
        if _cand not in sys.path:
            sys.path.insert(0, _cand)
        break
try:
    import clean_core as _cc
except Exception:                                              # noqa: BLE001
    _cc = None

# --- F4 fusion modules (all optional) ----------------------------------------
# The Beatport router stack sits next to this file: source_router (policy +
# plan generation), bp_match (search/gate), beatport_engine + pro_engine (the
# two BP lanes), scyt_match (the shared SC<->YT matcher — clean_core pattern:
# the in-file defs below stay as the fallback when the module is missing).
# Every one is optional — without them the app runs exactly as before,
# SC/YT-only, and the router section of the UI disables itself.
if _DL_DIR not in sys.path:
    sys.path.insert(0, _DL_DIR)
try:
    import scyt_match as _sm
except Exception:                                              # noqa: BLE001
    _sm = None
try:
    import source_router as _sr
except Exception:                                              # noqa: BLE001
    _sr = None
try:
    import bp_match as _bm
except Exception:                                              # noqa: BLE001
    _bm = None
try:
    import beatport_engine as _bpe
except Exception:                                              # noqa: BLE001
    _bpe = None
try:
    import pro_engine as _pe
except Exception:                                              # noqa: BLE001
    _pe = None

# Bump per shipped round, in the same commit as the change: patch = copy
# fixes, minor = features.
# 2.2.86 = fix: the plan table and review window vanished when Preview ran
# before Plan - the review froze the plan frame at its current height,
# which on a never-packed frame read 1 px, so the review opened inside a
# 1 px sliver and every plan table rendered afterwards packed into the
# same sliver (the review build also left the table, x bar and strip
# unpacked). The review now packs the frame before freezing it, and a plan
# landing over an open review restores the table stack and re-enables the
# buttons instead of hiding the rows.
# 2.2.85 = fix: the plan's input is editable after routing - swapping a
# song in the track box, ticking/unticking a playlist, or adding/removing
# a playlist row used to leave the old plan pending, so Plan/Preview kept
# their stale verdict and only a restart cleared it. Any such edit now
# marks the plan stale: the window steps aside, the doc drops, Plan turns
# blue again, and a mid-route edit is applied the moment routing ends.
# The track label is shortened to "Song tracks — one per line".
# 2.2.84 = fix + move: the preview review leaves its popup and lives in
# the plan window - table, x bar and compare strip step aside while it
# is open, Done brings them back. And the two GetWindowRect calls that
# pass ctypes.byref against a declared POINTER(_RECT) argtype now pass
# ctypes.pointer: Python 3.15 raises ArgumentError on the CArgObject,
# which killed the review popup mid-placement (the "Internal error"
# dialog after Preview) and silently starved _win_origin of its Win32
# coordinates.
# 2.2.83 = fix: one artist order on the compare cards + the SoundCloud
# card gains the author/year meta line. The PRO and BP files write
# "Anderex, Samuel Moriero"; the SC credit line reads "Samuel Moriero,
# Anderex" and the strip showed both orders side by side. Both cards
# now render one canonical order (the Beatport side leads - it is the
# order the files get written in). The SC card also carries the
# uploader/year line in the BP card's slot ("Bounce & Bass · 2026") -
# the uploader stays display-only, never a tag. Stream-lane BP
# downloads get the cover and the full tag set (label, genre, key,
# bpm, year, isrc) from the match row instead of four bare keys.
# 2.2.79 = fix: tracknumber joins the drop set. 2.2.78 kept it as a
# library field; on a Beatport single the bake's tracknumber is
# store-context noise - the position of the track in a release or chart
# the DJ never bought, and in practice always 1 on solo downloads. The
# fresh 21:51 Exproz - Jurassic (Extended Mix).flac landed exactly the
# 2.2.78 keep-eight (artist, bpm, date, genre, isrc, label, title,
# tracknumber=1) and the tag editor still showed a Track column.
# Neither tag writer supplies its own: the GUI meta carries
# name/artists/mix_name/slug only, the SC mp3's ID3 has no TRCK frame,
# and the PRO bake carries no tracknumber - so the bake's value is the
# only one that ever lands and the tidy is the only place it can go.
# DROP_KEYS grows tracknumber; the keep-set is now seven.
# 2.2.78 = fix: a solo Beatport download still landed 12 keys after the
# 2.2.76 tidy. The 21:33 single-URL run on Exproz - Jurassic (Extended
# Mix).flac proved the tidy works and stops one level early: the store
# bakes the whole catalog row into the served FLAC (22 keys), tag_file
# only rewrites title/artist/albumartist - and mutagen's FLAC setitem is
# case-insensitive, so those writes fold into the bake's existing
# lowercase keys instead of adding uppercase siblings - and the tidy
# drops the 10 provenance/playlist keys, leaving the bake's own field
# set. Four of the twelve are redundant or store-specific: year
# (duplicate of date), recording_date + release_time (full-precision
# twins of each other and of date), initial_key (Beatport's key
# spelling; the engine's KEY never lands on the GUI path, whose
# synthesised meta carries name/artists/mix_name/slug only). DROP_KEYS
# grows those four; date=2026 remains the single date field, and the
# folder-wide Clean-free-dl scan reads the same set, so existing
# library files pick it up too. Observed 2026-12-29 on the live file:
# year=2026, recording_date=2026-05-15, release_time=2026-05-15 and
# initial_key=C Minor alongside the eight keepers.
# 2.2.77 = fix: the plan table loses its double-click. A row's opt-out/in
# is right-click only, as 2.2.70 intended - the <Double-1> binding ran a
# second write path into the same _plan_set_conf decision, so a quick
# double click while reading a row flipped it and re-rendered the table
# under the cursor. _on_plan_dblclick and its binding are gone;
# right-click and the bulk buttons remain the two paths, and the Plan
# tooltip plus the _render_plan, _plan_set_conf and compare-strip docs
# all say right-click now. The 2.2.12/2.2.69/2.2.70 entries keep their
# double-click sentences - they are history.
# 2.2.76 = fix: a solo (single-URL) Beatport download kept the store's
# baked tags - "Purchased at Beatport.com" comment, album/album-artist,
# fileowner=track-<id>, track_url, label_url, organization, encoder -
# because the tidy pass lives in the SC run (Downloader.run) and _worker
# runs _bp_worker AFTER it: every Beatport-served file landed after tidy,
# on every path. A BP-only plan has zero SC-run files, so its tidy pass
# finds nothing; playlist runs kept the junk on their BP rows too - only
# the SC lane was ever cleaned. _bp_worker now collects the paths it
# writes and tidies them itself, and DROP_KEYS grows the Beatport
# provenance set (the SC trio - playlist-creator album_artist, source-URL
# comment, playlist-title album - was already dropped; the store bake
# adds the rest). The folder-wide "Clean free-dl" preview scan reads the
# same DROP_KEYS, so it picks the set up too. Observed 2026-12-29 on
# Exproz - Jurassic (Extended Mix).flac: ffprobe still showed the full
# bake after the run whose own log ended "All downloads finished." with
# no Cleaned line.
# 2.2.75 = fix: the SC card's cover was a blank square on every pasted
# single track. The slot keys on ("sc", entry id) and a DRM paste's
# synthetic entry is born id-less - yt-dlp refuses the track before any
# info dict exists - so _cmp_cover_fetch answered a permanent miss (no
# bytes, no retry) for paste rows while set rows, whose flat entries
# carry the numeric id, showed art fine. sc_track_meta now stashes the
# resolved id in _SC_PM next to artist/isrc and router_entry_for
# carries it onto the entry when the flat one has none, so the preload
# pool and the slot both fetch the artwork through the same key set
# rows already use. Observed 2026-12-29 on the gearbox-digital/jurassic
# paste: title/duration/credit/isrc all filled by 2.2.74's resolve
# path, cover still blank, entry id null in the plan doc.
# 2.2.74 = fix: the SC card's name line and the web-URL metadata path
# both printed the uploader account. sc_track_meta sent soundcloud.com
# URLs to oEmbed, which carries no duration, no credit and a "by
# <account>" title tail, so a DRM paste (yt-dlp refuses the track
# outright; _entries_for synthesises {url, drm: True} and the id-less
# entry falls to the oEmbed branch) planned as title "TAKE AWAY THE
# PAIN by Bounce & Bass", duration ?, artist "" and WEAK 0.48 while the
# same track through the playlist row - which carries the numeric id -
# planned STRONG 1.00 with the real credit. Web URLs now go through
# /resolve, which answers the full track object for DRM tracks too:
# clean title, duration, publisher_metadata credit, and the isrc
# stashed in _SC_PM for router_entry_for (gate() already reads entry
# isrc, boost-only, so the chip turns honest without moving tiers -
# simulated on the stray row's own 100-candidate pool: WEAK 0.48 ->
# STRONG 1.00). The card's name line prints the artist credit, falling
# back to the account only when SC carries no credit at all (16 of 144
# rows in the 2026-12-29 plan); 69 of 144 rows were printing a label or
# a half credit where the entry already held the full one ("Gearbox
# Digital" over "SLVL, So Juice"). oEmbed stays as the resolve-miss
# fallback; the 4-tuple signature and every caller are unchanged.
# sc_oembed_title never raises now either — a dead permalink 404s oEmbed
# as easily as resolve, and the fallback path was one 404 away from
# taking an entry down ("", "" is the no-title signal the router already
# handles).
# 2.2.73 = fix: clean_entry_title drops a trailing "by <author>" credit
# that repeats the entry's own author field. SC card titles arrive as
# "Song by Uploader" with the uploader also in the author field, so
# build_query's 2.2.58 fallback appended the credit a third time
# ("Bounce & Bass TAKE AWAY THE PAIN by Bounce & Bass"); the PRO
# service's fuzzy search anchored on the repetition and answered with
# tracks *titled* Bounce & Bass (Tony Romera) and "Bounce The Bass" -
# 21 rows, none the recording, while the clean query returned the target
# at rank 1 three times out of three (probed live 2026-12-29). The
# suffix only goes when it names the entry's own author
# (alphanumeric-folded compare, so case/spacing/"&" variants match) and
# carries no closing bracket, so "(Remixed by Bob)" or "Cover by Bob"
# under a different author field stay. Query-side only: the dialog, the
# filenames and the archive are untouched. Suite T3 gained the cases.
# A second fix rode the same probe: _title_exact let a 4-digit year
# token in the entry title block WEAK rule A'. "Anderex & SLVL - Don't
# Rip My Kick Bitch (1998)" against a 2024 row tiered NONE - identity,
# credit and duration all green, the year labelled "mismatch" - because
# the token folds to "i99b" and made the SC core a strict superset of
# the candidate: exactness failed, A' was blocked, and B' (the labelled-
# mismatch rule) needs identity absent - the year gate's own demotion
# path was self-defeating. Years are the year gate's jurisdiction:
# exactness now strips 4-digit year tokens from both sides pre-fold and
# lets the mismatch demote EXACT->WEAK. Router suite T3 (red since
# 2.2.58, stash-proven) is green again; suite T17 gained the case. The
# live L3 chart-Peach NONE is the documented PRO degraded-answer flap -
# identical on stashed original code, service-side, not a regression.
# 2.2.72 = feature: "Redo as FLAC" becomes "Beatport redo" - the name
# undersold it twice: the redo only fired on FLAC rows (the want_flac
# gate), and the replace rule was a plain ".flac" check. Both rows now
# take the redo treatment and the replace rule is a quality ladder:
# mp3 (or anything lossy) is replaced by FLAC or AAC 256, m4a by FLAC,
# but a file already at the row's quality or better is left alone - a
# FLAC is never swapped down for an AAC row, a same-format file is
# never replaced. Old files still move to _replaced\, never deleted.
# Unchecked behaviour is unchanged: new files land beside the old ones,
# a row skips only when its own format is already on disk. The cfg key
# stays bp_redo_flac (internal).
# 2.2.71 = fix: the PRO lane's skip scan had no extension filter, so a
# SoundCloud mp3 already in the playlist folder made pro_download_track
# answer "already on disk" — with redo off the planned FLAC never landed
# and the mp3 silently won (redo on only worked because force bypasses
# the scan). The skip now fires only when the folder already holds a
# file in the requested format's extension — stream-lane parity: an mp3
# no longer blocks a FLAC request, an existing FLAC still skips. The
# engine validates the format before scanning, and _redo_engine_hit
# stays broad: under redo any same-stem file is a replacement candidate
# for _replaced\.
# 2.2.70 = feature: right-click a plan row is the plain opt-out toggle -
# on camera the 2.2.69 menu worked but was ceremony for a yes/no. One
# right-click opts the row out of Beatport (SoundCloud fallback), the next
# right-click opts it back in; SC-only rows stay put. The menu, its header
# and the greyed "(current)" entries are gone; double-click remains the
# same toggle, _plan_set_conf stays the single write path.
# 2.2.69 = feature: right-click a plan row for the Accept/Reject menu -
# the per-row confirm no longer hides in a double-click. The menu posts
# at the pointer: a disabled title header, then "Accept - Beatport" and
# "Reject - SoundCloud" with the current decision greyed; SC-only rows
# grey both (nothing to decide). The decision extends from pending-weak
# rows to any row with a Beatport match: rejecting a strong BP row falls
# back to its SoundCloud upload - the table, the compare strip's state
# line and the download lane all follow _plan_conf. Double-click stays
# as the toggle shortcut; _plan_set_conf is the single write path.
# 2.2.68 = fix: the compare strip showed a clipped card for ~120ms after
# clicking a different plan row (left card lost its Open button, right card
# lost everything under its title - user screenshots). plan_cmp is a canvas
# window item whose rect is only ever set by _size_cmp, and the frame is a
# canvas window so its allocated size comes from that rect: right after a
# rebuild the pack pass never reruns on its own, pc's cached reqheight is
# still the pre-build sliver, and the after_idle _size_cmp forced the item
# to ~5px - cards clipped to a button-less frame until the 120ms tick
# corrected the rect and the frame ramped back up mid-paint. _cmp_build now
# forces a geometry pass, sizes the item, and forces a second pass so the
# canvas applies the new rect to the window frame in the same idle phase as
# the build; the after-idle/120/400/1500 ticks stay as backstop for the
# async cover landings.
# 2.2.67 = fix: the compare strip's chip rows actually centre now. 2.2.65's
# changelog claimed the chip rows "shrink to their chips and pack centered"
# but its diff only touched the two labels above them - the row frames
# still packed fill="x" with chips side="left", so every chip sat hard left
# under the centred lines (user screenshot, 2.2.66). _relayout's rows now
# pack without fill: each shrinks to its chips and pack's default center
# anchor centres it inside the full-width chiprow; multi-row wraps centre
# per row.
# 2.2.66 = fix: the startup ffmpeg update check died with "no usable BtbN
# release asset found" - BtbN renamed the assets in the rolling Auto-Build
# release: ffmpeg-n9.1-latest-win64-gpl-9.1.zip became
# ffmpeg-n9.1-69-g8cae55430e-win64-gpl-9.1.zip (build number + short hash
# instead of "latest") and the tag became autobuild-<date>, so both the
# asset regex and the versioned-tag fallback missed. The asset pattern now
# accepts both namings, and the up-to-date compare uses (line version,
# build number) from asset name and installed binary alike - a 9.1-69
# asset now correctly outranks an installed 9.1-54 (the old compare saw
# only "9.1" vs "9.1" and would call it up to date forever).
# 2.2.65 = polish: the compare strip's middle verdict panel centers -
# tier/rank/gap line, source-format line and every chip row align
# center instead of left (chip rows shrink to their chips and pack
# centered instead of filling the panel width).
# 2.2.64 = fix: the mirrored Beatport card mirrored only the cover -
# its header, text column and Open button stayed left-aligned, so the
# card read half-mirrored. The panel builder takes a header anchor, the
# line helper takes anchor/justify, and the BP card's header, lines and
# button anchor right: cover right, text right, button under the cover.
# 2.2.63 = polish: 178px strip pin (was 236, the dead shadow band),
# Beatport card mirrored (cover right), display-level title cleaning
# (table Track column + both card titles run the clean core), cover
# photo memo per key + preload pool 4 -> 8.
# 2.2.62 = fix: pinned compare strip, row-aligned table, no ISRC chip.
# 2.2.61 = fix: the two horizontal scrollbars and the pushed-up GUI.
# Capture frames from 2026-12-29 showed a second scrollbar band under
# the plan table, the compare strip empty for a frame, the Open-on
# buttons half-clipped and the status text doubled. Root cause was two
# stacked windows, not the layout: no single-instance guard, so a
# second launch mapped a second window ~11 px off the first, and the
# front window - a short saved height - clipped its own strip and bar
# at the root's bottom edge while the back window's xbar, strip and bar
# peeked out below it. Two fixes: (1) _single_instance_guard, called in
# __init__ before the first map - EnumWindows for a surviving instance
# (a relaunch parent gets 1.5 s to die first), raise it, exit; (2)
# _enforce_plan_floor after every plan render - lift a window too short
# for the rendered stack to the height where clipping begins (log
# slack excluded, lift-only).
# 2.2.60 = feature: no flash, flicker, blink or loading frame on the
# compare strip - covers are preloaded and land as pixel swaps inside
# fixed-size slots. A row click used to render the strip, then re-render
# it wholesale every time a cover worker landed, so art arriving 0.3 s
# after the click redrew the whole card (a visible blink) and a slow
# cover showed a height jump as the strip relaid out. Three changes:
# (1) _cmp_cover_thumb always returns a fixed 72 px Label - photo when
# bytes are cached, a ghost "?" square while a fetch owns the key
# (registered in _cmp_cover_slots), a plain reserved square on a
# permanent miss - so the strip is the same height either way and a
# landing is one label.configure(image=...) via _cmp_cover_apply, never
# a rebuild; (2) _cmp_preload runs after every plan render and warms
# every row's keys through a 4-thread pool (SC for all rows, BP only
# where a match has an id), marking keys in-flight first so a click
# during the burst reuses the fetch instead of dueling it - ~2 requests
# per row per plan, once per track per session; (3) the worker landing
# goes through _cmp_cover_apply (in-place swap, retry respawn keeps the
# "?" square, spent budget leaves the plain square). Offline probe:
# constant strip height 164 px cold and warm; in-place swap confirmed;
# retry budget 1->2->3 then plain square.
# 2.2.59 = fix: the compare strip under the plan table could die
# half-built and never rebuild. Clicking a row calls
# _render_plan_compare from the TreeView selection binding; under
# pythonw there is no console, so any throw inside that callback (a
# dead widget between selection and build, the worker's after(0)
# re-render landing mid-destroy, a cover fetch racing the cache) killed
# the build silently and the strip stayed half-drawn - the user's
# 2026-12-28 frames: one with two stacked app windows each showing a
# bar, one a card missing header/art/button beside an empty right
# shell, one art still "?" with nothing there. Three changes:
# (1) the cover cache no longer conflates in-flight with permanent
# miss - _CMP_INFLIGHT/_CMP_RETRY sentinels, a transient fetch failure
# retries up to three times on a 2.5 s timer, a stale in-flight
# re-spawns instead of caching None forever (the frame-2/3 missing art
# on its own); (2) _render_plan_compare wraps the build in try/except,
# logs the throw, retries once after 250 ms, and leaves a visible hint
# line if even that fails; (3) a structural verify pass 180 ms after
# each select checks both panel headers and both Open buttons exist and
# heals one incomplete strip per selection. Empty BP art on NONE rows
# is expected (no BP match) and stays as-is. Offline probe: injected
# mid-render death rebuilds to a complete strip; retry budget exhausts
# at three; live mainloop probe: art on the strip at +1.2 s, one bar.
# 2.2.58 = fix: the two weak matches of the
# 2026-12-29 plan (row 41 and row 13).
# Row 41 ("Alan Fitzpatrick - We Do What We Want", SC 8:37): gate()
# chose the Original Mix (8:25, rank 0.86, duration near) and the
# §3.4.1 sibling block then swapped in a 5:50 branded "Extended Mix" -
# 155 s SHORTER than the chosen mix, a different edit wearing the same
# title. The sibling rule checked sibling eligibility but never
# duration sanity against the chosen row; an Extended ADDS the 20-30 s
# tail of the Jurassic report, it never subtracts a third of the
# track. Siblings now need duration >= chosen - 15 s, so row 41 keeps
# the Original Mix and tiers STRONG.
# Row 13 ("Moment", SC 2:11, artist field empty): title-only query,
# credit unknown, Vierre Cloud's unrelated one-word-title track (Δ1.8 s,
# rank 0.85) took WEAK on title-exactness alone; the SC author
# (Oblivios) appears nowhere on the row side and only the duration-near
# bucket consulted author_ok. WEAK rule A' now counts a known author
# the row side never mentions as counter-evidence on ONE-WORD titles
# (2.2.42's own words: on generic one-word titles the identity gate is
# true for every row); two-word+ titles keep the 2.2.42 contract
# (Hands Up idx 44, off bucket, author absent, WEAK correct). Row 13
# falls to NONE and the SC lane downloads it. build_query/cache_key
# fall back to the SC author field when the artist field is empty and
# the title carries no split credit, so future author-empty uploads
# search with the act name instead of the whole pool. Suite 23/23;
# offline gate() over the cached rows: 13 -> NONE, 41 -> STRONG
# (8226825, Original Mix, no swap).
# 2.2.57 = fix: the plan-overview jump. The
# plan frame and the log card were both packed expand=True, so Tk split
# the free window space 50/50 between them; every compare-strip re-render
# (row click, cover art landing) or new log line changed one sink's
# request height and re-split, moving plan_frame's allocation - and the
# tree inside it, fill=both expand, changed pixel height, shifting the
# visible rows (probe: 14 rows -> 12 across one click). The log card is
# the sole expand sink now; the table stays put.
# 2.2.56 = fix: the black underline under the
# source row. Row 1 of the router card still carried the plain
# TFrame/TLabel/TCheckbutton styles - all bg=BG - so on the Card.TFrame
# card it painted a near-black stripe across the row (pixel-probed: the
# band sampled #1b1d23 while the card, the 6 px gap and the disclosure
# bar all sampled #25272e). The body rows had been on the CARD-based
# Row.T* styles since the disclosure-bar round; row 1 joins them now.
# 2.2.55 = fix: the window rect round-trip.
# _save_window stored the client-area origin (winfo_rootx) while
# geometry("+x+y") places the outer frame, so every restore slid the
# window 8/31 px further down-right - three restarts walked it 24/93 px.
# Saving GetWindowRect's outer origin on Windows keeps both halves in one
# space; the width-floor lift path went through the same helper. The frame
# query carries an explicit argtypes prototype - the bare windll call
# rejects the byref pointer, and a silent except-pass hid that for a whole
# round of probes.
# 2.2.54 = copy: the two weak-match boxes trade
# places - Edit mismatch → SC leads the toggle row, Auto confirm weak
# follows.
# 2.2.53 = copy: the toggle row's two boxes trade
# places - "Beatport AAC 256" takes the third slot and "Skip no match"
# (the box that qualifies the SoundCloud source) rides the right edge.
# 2.2.52 = feature: the source pair becomes two
# independent checkboxes - Beatport and/or SoundCloud, both selectable;
# the SoundCloud opt-in box under Beatport dies into the pair (both
# checked = the old bp+SC-fallback behaviour, unchecking the only checked
# box switches to the other, radio-like), and the toggle row picks up
# "Beatport AAC 256" from the lane row; the three policy labels
# de-hyphenate (Auto confirm weak, Edit mismatch → SC, Skip no match).
# 2.2.51 = cleanup: the router card's full-
# precision plan line is gone - the row-1 chip cluster and the bar's
# lanes/quota chips carry the same counts, and the body now opens with the
# lane row (bp) or the SoundCloud strip (sc). SC->YT and wait counts
# leave the screen with it; PLAN_EMPTY_HINT dies with the row.
# 2.2.50 = feature: the router card takes the
# D3-a collapse - the compressed plan counts ride row 1 as a chip cluster
# next to the source radios (FLAC 55 + 9 weak in amber, no match, skip,
# SC), and everything below a new "Plan, lanes & boxes" disclosure bar
# hides behind it; the bar carries the lane, redo, lanes and quota chips,
# the full-precision plan line stays the body's opening row, and the open
# state lives in the config (router_open). 2.2.49 = fix: re-rendering the
# compare strip
# destroyed the old chip row while Configure events queued on it were
# still in Tk's event queue; one fired after the destroy and TclError'd
# inside the relayout callback - the app's error dialog, three stacked
# copies in the user's screenshot. _relayout now bails out when its
# box/mid or all of its chips are gone. 2.2.48 = the compare strip's
# verdict chips stop
# clipping: they wrap onto extra rows whenever the next chip would cross
# the middle panel's right edge (P1 of the chip-row preview round - Tk's
# pack had no wrap, so a narrow window cut the row mid-glyph at
# "duration o"), and re-wrap on window resize via a Configure binding on
# the chip row. Each chip also carries a hover explanation now: the same
# floating black card the settings rows use, text from _CHIP_TIPS via
# _chip_tip. 2.2.47 = two picks from the collapse/delta
# preview round: the settings card collapses behind one disclosure bar
# (V1 - the bar carries chip summaries of format/bitrate, cookie source
# and save-to folder, the open state lives in the config), and the
# compare strip spells the delta out - "duration gap 118.9 s" where it
# read "Δdur 118.9 s" (F1). 2.2.46 = cleanup: the plan builder stored both
# scrollbars in self._plan_bars and nothing ever read the tuple back -
# the write-only line is gone (both bars place themselves). Same round
# live-verifies 2.2.45's author-title fallback: an SC title without
# " - " searches "author - title" (row 39 -> "USH - ME SO HORNY
# (USH REMIX)"). 2.2.45 = fix: the compare strip's Open-on-
# Beatport button was a silent no-op on rows without a Beatport match
# (bare return when chosen_variant carries no id); it now opens
# beatport.com/search?q= with the song title pre-typed - the SC title
# as-is when it already reads "artist - track", else "author - title" -
# so a skipped row can be hunted by hand (2026-12-28 compare-strip
# round, user screenshot of the NONE panel). 2.2.44 = fix: the plan
# table's horizontal bar
# gets a 10px strip of its own below the table - packed after the compare
# strip, x bar reparented onto it - because the overlay bar used to sit on
# the table's bottom edge and ate the last row's bottom 8px (row 144 of the
# 144-row plan at 1240x1212, measured with the real widgets). The log Text
# is the pack's expand sink and absorbs the 10px; the table keeps all 12
# rows at every window height probed. 2.2.43 = fix: the playlist
# folder-name log
# reports the FINAL folder name for BOTH branches, after duplicate
# uniquification: typed-in rows log "Folder name set: ..." (previously
# silent), blank rows log "Folder name from SoundCloud: ..." (replacing
# "Playlist name blank — using SoundCloud title ...", which read like a
# bug while the field shows a dimmed ghost title), and the unresolvable
# fallback logs "Folder name unresolvable — using ...". User-picked
# "shortest" scheme (2026-12-28 preview round 2). 2.2.42 = feature: BP↔SC
# matching hardening after
# the 2026-12-28 144-row audit (11 of 20 WEAK rows were wrong-song
# coincidences; none of the 9 correct WEAK rows moved). The WEAK rules
# demand evidence now: rule A' (identity + credit) additionally requires
# title-exactness (identity-token sets equal after stripping edit/family/
# version vocabulary, or BP title = SC title + bracketed-group tokens only,
# "Prophecies" vs "Prophecies (Anderex Remix)"); the duration-near bucket
# also requires the SC author to appear on the row side (artist/title/mix).
# Rule B' (no identity + credit) narrows to labelled mismatches: year
# mismatch or a both-named edit conflict. Extended-sibling preference
# (§3.4.1): when the chosen row is an Original/Radio/Club-type mix, the SC
# title does not itself ask for one, and the rows carry an Extended sibling
# (same title, same artist, credit full/token, no remix conflict, no year
# mismatch, duration known), the sibling wins and the row tiers at most
# STRONG — SC rips of hard-techno tracks are the Extended version even when
# the SC duration sits on the Original (2026-12-28 user report: Jurassic,
# Don't Rip My Kick B*tch, Funky Fat Beat all shipped the Original; the
# Extended runs 20-30 s longer and the user's rips are Extended).
# Closest duration wins when several siblings exist. 2.2.41 = feature: the
# compare strip shows cover art on both sides - SoundCloud artwork_url
# (t300x300 square) left, and right the release's square poster from the
# track detail (the track's own image field is only the 1500x250 waveform
# banner, so release.image leads and the banner is the fallback); each
# fetched once per row in a background thread, cached, center-cropped to
# 72px. 2.2.5 = fix: the harvest captures the auto-
# granted demo license (account.licenses[0].public_id) from the auth
# response and the save retries cookie-less when a harvested cookie
# poisons it (the Bearer alone authenticates, measured live) — no inbox
# hunt, no crash-look on a won sign-up; the Save-to entry stretches
# with the window (sticky ew) and the format combo's 34-char width
# gives way to short keys (descriptions moved to its tooltip). 2.2.4 =
# fix: the sign-up result file is pid-unique per spawn — a concurrently
# running host can no longer land its verdict in the GUI's poll window.
# 2.2.3 = fix: the harvest keeps bp_csrf_token out of the saved session
# cookie — a csrf value seeded as
# beatport_account_session made the server ignore a valid Bearer token
# (token-only authenticated live; token+csrf did not). 2.2.2 = fix: the
# harvested-cookie jar seed no longer KeyErrors on a fresh jar, and the
# session save takes the account email from the register capture when the
# row's field was empty; carries the v20 auto-auth window (login posted
# page-side first, Create Account tab + fresh register-action token on
# 4xx, ttl 600). 2.2.1 = fix: the sign-up window lives in its own process
# — pywebview's start() must own a main thread and the GUI's is tkinter's
# mainloop — so the GUI spawns signup_host.py and polls its result file
# for the verdict. 2.2.0 = option C built: the in-app WebView2 sign-up
# window (signup_window.py + the row's window path) — the auth modal
# auto-opens, the harvest reads the register response itself, and the
# lane row reads Auto / My Streaming / PRO demo. 2.1.4 = preview: the
# option-C in-app WebView2 signup window. 2.1.3 = doc: B opens a second
# window, not a tab.
# 2.1.2 = deepdive correction: B relays through the
# standard browser. 2.1.1 = the turnstile deepdive (probes + options
# writeup). 2.1.0 (2026-12-28) = the sign-in/Test/signup
# arc, the no-clip audit, and the variant-B lane row.
# 2.2.6 (2026-12-28) = redo-as-FLAC becomes redo-aware
# at every skip layer: the SC loop bypasses archive+on-disk
# skips (yt-dlp overwrites flips True), the YouTube retry
# bypasses its archive checks, and the BP worker's scan
# gains an engine-mirror second stage so the engines' own
# stem-skip can no longer silently beat the redo. The cookie
# row's combo sheds its 16-char clip ("No browser cookies"
# is 18 chars) and the file entry gains the row-1 width. The
# sign-up window's verdict is no longer invisible: an in-window
# status banner narrates every step, a failed register (429 and
# friends) shows the server's own error with a Retry button
# instead of ending the harvest silently, and the host tees its
# prints to bp-signup-host-<pid>.log.
# 2.2.7 (2026-12-28) = one download button: the day-one Download
# button now fetches a pending plan too — the router card's separate
# "Download plan" button is gone (a fetch that completes consumes the
# plan and Download returns to its classic job; a cancel or error
# keeps the plan so Download resumes the fetch). The card header
# renames from "Beatport router" to "Playlist source".
# 2.2.8 (2026-12-28) = the plan gets fast twice. The search cache
# persists to bp-search-cache.json (7-day TTL, 2000-key cap) beside the
# config, so a restart stops re-paying for a playlist planned minutes
# ago. And plan_rows grows a workers>1 pre-fill phase: every search
# runs across a small thread pool under one rate bucket before the
# serial decision loop, which then hits the warm cache — zero calls,
# zero sleeps, byte-identical rows and quota order.
# 2.2.9 (2026-12-28) = the act must vouch. Playlist entries stop
# searching title-only: sc_entry_meta keeps the publisher_metadata
# artist it was already fetching and discarding, so the Beatport query
# and the artist gate get the real act ("Glow" becomes "Toxic Machinery
# Glow", not whoever BP likes). Unknown credit caps at WEAK instead of
# STRONG, a title-only credit needs the identity itself, and the stream
# lane asks per_page 100 (the window had drifted past the right
# variant). Edit mismatches (SC "[Jathew Edit]" vs BP "Alex Dreamz
# Remix") route to SoundCloud by default (weak_edit_sc) — the right
# edit downloads, no quota spent. The preview table stops truncating
# titles and reasons.
# 2.2.10 (2026-12-28) = the plan was never broken — the hint was.
# /my/streaming-quality/ answers with a list of quality objects, not a
# dict keyed by tier, so the post-plan entitlement check died on
# 'list'.get after the plan was already written and tabled: the bar
# said "Plan failed — see log" while the plan sat complete.
# streaming_quality() now normalizes the list to tier keys; the check
# reads its tiers again and only complains when they're truly gone.
# 2.2.11 (2026-12-28) = the table joins the log's scrollbar. The plan
# preview wore the last native ttk bar in the app — light system arrows
# and trough in the middle of the dark cards — while the log wears the
# painted dark one. _add_dark_scrollbar() factors the log's bar out
# (same track, thumb, hover glow, drag, wheel) and the table's yview
# plugs into it; the plan table scrolls like everything else that does.
# 2.2.12 (2026-12-28) = the match gets a face. Clicking a plan row now
# opens a compare strip under the table: the SoundCloud upload on one
# side, the Beatport match on the other, each with an Open button (the
# api-v2 URLs resolve to their permalink first), and between them the
# verdict — tier, rank, Δdur and the signal chips parsed from the reason
# string. "Reject all weak" / "Accept all weak" flip every pending weak
# row at once; the per-row double-click stays the fine-grained toggle,
# and the auto-weak tooltip finally says which way the default goes.
# 2.2.13 (2026-12-28) = the settings card stops shouting. The two option
# blocks — the six download toggles with the pause range, and the nine
# title-cleaning rules — collapse behind one row of two accordion
# buttons, each carrying a live "n of m on" count so the state stays
# visible while closed; opening one closes the other. A new user now
# starts with no cleansing at all (every rule off, names exactly as
# downloaded) and only embed tags, cover art and the playlist archive
# skip on — the DRM retry, the SoundCloud pause and the rate-limit
# retry became opt-ins. Saved configs keep whatever they stored.
# 2.2.14 (2026-12-28) = the collapsed options get their recess. The open
# panel now sits in a sunken box — darker fill inside a 1px border — so it
# reads as a recess carved into the settings card instead of a flat patch,
# and the two accordion buttons sit directly on the card. The panel you
# leave open stays open across restarts (config key opt_panel).
# 2.2.15 (2026-12-28) = one row less shouting. The rekordbox sync row
# (switch, playlist folder, Browse…) moves onto the accordion-button
# row — two rows squeezed into one — so the settings card starts a line
# shorter. The entry still takes the slack on narrow windows.
# 2.2.16 (2026-12-28) = the switch gets a name tag. "Sync playlists to
# rekordbox (rekordbox must be closed)" was shouting what the hover
# card already says — the row switch now reads "Rekordbox Sync" and the
# full sentence lives in the hover card, emphasis-free ("really" gone).
# And Browse… survives the squeeze: it packed left after the expanding
# entry, so on a window narrower than the row's full request the entry
# ate the cavity and pushed Browse off-screen. It now packs to the
# right edge before the entry, so it stays put at any width.
# 2.2.17 (2026-12-28) = a breath between entry and button. The pinned
# Browse… packed bare, so the folder entry touched its edge while every
# other pair on the row had a gap. padx=6 on both sides now.
# 2.2.18 (2026-12-28) = the window follows the release. Every version
# lands on this same file, but an open window keeps the old code in
# memory until it closes. A 20-second watch now compares the on-disk
# __version__ with the running one; when they differ and no download or
# plan is going, the app relaunches itself so the open window is the new
# version. A busy window logs once and retries each tick, so a release
# landing mid-download restarts the moment the task ends.
# 2.2.19 (2026-12-28) = one pixel of honesty. "Rekordbox Sync" and
# "Playlist folder:" share the button row but not the same line: the
# theme hands TCheckbutton a stray 1.5px vertical padding, so the
# switch's box grew to 22px against the label's 19px, and the half-pixel
# centre difference rendered the switch's text a pixel high. Padding
# (0,1,0,0) on the row style puts both boxes on 19px — pixel-measured,
# both texts now start on the same row.
# 2.2.20 (2026-12-28) = the buttons follow the source. Beatport routes
# through Plan: a Download with no plan would bypass the router and grab
# the SoundCloud side as-is, so with the Beatport radio on and no plan
# pending the Download button greys out and Plan turns blue; the pending
# plan re-blues Download (it fetches the plan). SoundCloud downloads
# direct, so Download turns blue again and Plan greys out.
# 2.2.21 (2026-12-28) = no cmd in your face, ever. The relaunch and the
# bootstrap pip were the two spawn sites still free to own a console
# window when the running window is console Python; both carry
# CREATE_NO_WINDOW now, and a `python beatport-downloader.pyw` start
# (terminal attached) re-execs itself once under pythonw.exe so the
# terminal window never survives into the app's life.
# 2.2.22 (2026-12-28) = the router header says what it picks: "Playlist
# download source:" instead of "Playlist source:" — the longer label is
# pixel-checked against the quota label on the same row.
# 2.2.23 (2026-12-28) = the PRO row drops its license-key field and
# Verify button. The sign-up window captures the session and the
# auto-granted license key on its own (from the auth response, with a
# me() fallback), so a key is never pasted by hand; the Verify box was
# only the no-pywebview fallback's last resort, and the CLI routes
# (--import-session / --cf-token) still cover that case.
# 2.2.24 (2026-12-28) = the PRO row explains itself in one place. "Sign
# in with Beatport…" moves from the opt-in row's right edge to the PRO
# row's right edge — demo sign-up left, subscription sign-in right, the
# two worlds on one row. The email field is gone (the window collects the
# email itself; the scripted fallback generates one) and the label becomes
# "PRO demo sign-up:". The "No plan yet" hint becomes one constant with a
# worked example instead of the same sentence carried in two places.
# 2.2.25 (2026-12-28) = the router card's ghost labels find their homes.
# The "resolves to:" ghost moves from the caption row to the PRO row's
# right edge, parked left of "Sign in with Beatport…" — the diagnostic
# next to the button that flips it. The dynamic hint rides the opt-ins
# row's right edge instead, and asks the lane first: with a token cache
# (auto → My Streaming) every track downloads as FLAC, so the old
# "only the 10 FLACs download" claim no longer lies on the subscription
# lane. The caption row between them dissolves. The AAC tooltip names
# whose AAC it is: the beatport-downloader.com PRO demo account's own
# 50/day allowance, not a Beatport subscription feature.
# 2.2.26 (2026-12-28) = one lane question for the whole card. The hint's
# "asks the lane first" checked only the token cache, so with a token it
# claimed My Streaming under every radio — PRO demo pin included. Now the
# pin wins and auto delegates (_lane_effective), and the ghost says so
# too: under a pin it names the pin ("lane: PRO demo (pinned)"), under
# auto it keeps naming what auto would pick. The PRO row's label and
# button merge into one "PRO demo sign-up" button; their two tips become
# one.
# 2.2.27 (2026-12-28) = the stream-lane hint stops overclaiming. "The
# opt-ins only apply on the PRO demo lane" was true for matched tracks
# (the router returns them as unmetered BP-FLAC before the overflow
# steps run) but not for misses: a NONE row's fate keys to the SC opt-in
# on ANY lane — a track Beatport doesn't have cannot be streamed. The
# hint now says what the checkboxes still decide on My Streaming; the
# router test gains t11b pinning the stream-lane miss derivation.
# 2.2.28 (2026-12-28) = preview-first r2 row: variant mockups first
# (_probe\preview-r2-variants.html — §1 hint treatments 1A–1D, §2 label
# fates 2A–2D); the pick is §3 combined (1B+2D) with "After the 10
# FLACs:" kept as the PRO opener over the draft's "Past the". The static
# "After the 10 FLACs:" row label is REMOVED (its claim was false in two
# of three lane states — My Streaming has no cap, and Beatport's misses
# escape the framing on every lane — and its width goes back to the
# cavity); _ov_hint_text becomes the route sentence per state — stream
# "Every track as FLAC — no meter. The boxes only catch Beatport's
# misses.", PRO "After the 10 FLACs: …" per checkbox combo. The
# mechanism lives on in the hint tooltip, which gains a first line
# saying so; tooltip/plan-log references to the dead label now say
# "overflow checkboxes/opt-ins". Probe: label-gone pin + route-wording
# pin (all five states exact), header 2.2.28.
# 2.2.29 (2026-12-28) = the actions row reorders one slot: Plan rides
# right of Download (the fetch follows the plan it fetches), Preview
# slides one slot right. Pack order is the only change — same 4 px each
# side, uniform 8 px gaps, fixed positions. Probe: geometry pin
# "plan right of download", header 2.2.29 → 46 checks.
# 2.2.30 (2026-12-28) = the ghost speaks with one voice: _lane_status
# keys on the EFFECTIVE lane only — "lane: My Streaming" or "lane: PRO
# demo (10 FLACs + 50 AAC per 24 h)". The old pair said the same thing
# two ways ("lane: … (pinned)" vs "resolves to: … (token cache
# found)"); the radio shows the pin and the Auto tip shows the rule, so
# the reasons were noise. Pinned and auto My Streaming now read
# identically. Probe: uniformity pin, header 2.2.30 → 47 checks.
# 2.2.31 (2026-12-28) = the degraded log line speaks plain (preview §2/A):
# "no search recalled the title — keeping %d best-effort results (%s) for
# the gate to judge", lane in plain words via a new _LANE_PLAIN map (the
# old "all lanes degraded - keeping lane %s rows (%d)" named two pieces of
# jargon; on a stream pin "all lanes" was always the one search). The
# companion "recall miss … retrying" line stays. Pinned: test_bp_match.py
# T15 asserts the exact string off a captured log (2-row pool). The same
# run caught two more reds, both pre-existing at HEAD: T3/T13 —
# clean_entry_title delegates the promo strip to clean_freedl_title, which
# obeys the 2.2.13 filename toggles; once clean_core.py was importable at
# the workspace root the core path took over and, with every rule off,
# returned titles untouched ("FREE DL | …" poisoned recall). Toggles govern
# names, queries are a different job: scyt_match grows force_freedl
# (default False) and clean_entry_title passes True. test_scyt_match's
# exec region had grown to swallow the rewiring block ("if _sm is not
# None:") and died on _sm; the test namespace stubs it None. Suites:
# bp_match 16/16, scyt_match 11378 paired calls 0 fail, probe 47/47,
# router green.
# 2.2.32 (2026-12-28) = Plan learns the Zen guard Download and Preview do:
# start_plan now carries the _resolve_zen_for_run guard before the worker
# spawns. build_options routes the Zen cookies dropdown to the Gecko
# extractor and reads cfg["zen_profile"] verbatim, raising on an empty one —
# start() and start_preview() resolved that root first, Plan was the button
# that skipped it, so a Zen session that had never downloaded died at Plan
# with "Zen profile folder not resolved" in the log (screenshot, 05:08, on
# hard-techno-v2). The guard probes the known Zen roots (silent resolve on
# this machine) then falls back to the picker; the raise stays as a backstop.
# Suites: bp_match 16/16, scyt_match 11378 paired calls 0 fail, probe 47/47,
# router green.
# 2.2.33 (2026-12-28) = heading hover stops flashing white: under clam an
# unmapped Treeview.Heading paints its active state with the theme element's
# default white, so hovering #/Track/Beatport match/SC dur/BP dur/Source/
# Format/Quota/Why flashed the whole column white (screenshot 05:15). The
# heading style had a configure but no map — only Treeview rows had one; the
# fix pins active/pressed to the configured #31343d. Proven in a 400x120
# harness (_probe/heading_probe.py): synthesised <Motion> over the heading,
# captured heading row is a white bar without the map, clean with it.
# Suites: bp_match 16/16, scyt_match 11378 paired calls 0 fail, probe 47/47,
# router green.
# 2.2.34 (2026-12-28) = plan columns size to their content: track/bp/why
# were the stretch=True columns and ate every spare pixel on a fullscreen
# window, so the table looked stretched (screenshot 05:24).
# _fit_plan_columns() sizes each column to its longest cell (heading
# included) + 30px pad, stretch off, re-run on every _render_plan; a
# horizontal scrollbar keeps overflow reachable in narrow windows. Preview
# harness _probe/colfit_probe.py (same 12 rows at 2534px): idx=42 track=350
# bp=342 sdur=65 bdur=65 src=77 fmt=68 quota=63 why=737, sum 1789 < 2534 —
# no stretch, dark remainder is honest list-view space. Suites: bp_match
# 16/16, scyt_match 11378/0, probe 47/47, router green.
# 2.2.35 (2026-12-28) = the plan table's spare width gets a home: 2.2.34
# pinned stretch off on all nine columns, so on a fullscreen window the
# content hug left a flat dark void right of Why (fit sum ~1789 vs a 2534
# viewport). _fit_plan_columns() keeps the content hug on the eight data
# columns and makes Why the single stretchable column, so it absorbs the
# surplus and the table runs edge to edge; a stretchable column only grows
# when spare width exists, so narrow windows keep the hug plus the
# xscrollbar. rowheight 22 was already in the style - the preview's tight
# rows were a probe artefact. Preview harness _probe/planfix_probe.py
# (A/B stack at 2534px): A's heading band ends 1691, B's runs 28..2516.
# Suites: bp_match 16/16, scyt_match 11378/0, probe 47/47, router green.
# 2.2.36 (2026-12-28) = the horizontal scrollbar stops standing up: 2.2.34
# hung a painted x bar under the plan table by reusing _add_dark_scrollbar(),
# but the helper was written for the y bar - canvas width=14 and no height,
# thumb a vertical rect, drag on event.y. Packed fill="x", the canvas kept
# its default ~296px height and the xview thumb painted as a vertical strip
# at the strip's left end (screenshot: a grey bar standing at the table's
# left edge instead of a bar lying under it). The helper now takes axis: "x"
# gets a 14px-tall canvas, a horizontal thumb sized from winfo_width and
# drag on event.x; "y" (the default) is byte-identical to 2.2.11. Proven by
# _probe/xsb_probe.py, which slices both helpers verbatim out of the app
# file / git HEAD and stacks them at 760px: A (old) is a ~430px empty strip
# between table and compare panel, B (new) a 14px bar with a horizontal
# thumb that tracks xview_moveto. Suites: bp_match 21/0, scyt_match 11378/0,
# probe 47/47, router green.
# 2.2.40 (2026-12-28) = the last console flash dies in the engine module.
# The 2.2.2x no-cmd pass flagged every subprocess call site in this file,
# but beatport_engine.py kept two unflagged: ffprobe_report (runs after
# EVERY download - the per-FLAC flash) and the HLS ffmpeg copy. A console
# child of a console-less pythonw parent gets a brand-new console from
# Windows, and on this machine the terminal host maps a window for it -
# the split-second cmd. Both spawns now pass CREATE_NO_WINDOW, which
# removes the console allocation itself rather than hiding a window.
# Measured (_probe/snw_probe.py, run under pythonw via snw_drv.py so the
# lineage matches the watchdog relaunch): unflagged ffprobe allocates a
# fresh conhost and a PseudoConsoleWindow (plus Windows Terminal churn);
# flagged allocates neither; the patched ffprobe_report path shows zero.
# Visibility of that window is a race - Terminal maps slower than ffprobe's
# ~300 ms life in a background probe, faster in the foreground app, which
# is why the flash was user-visible but probe-invisible at first - the
# flag wins in both worlds because there is no console to window at all.
# 2.2.39 (2026-12-28) = the token-bundle precedence flip. A 66-track run
# failed 12/12 with "You do not have permission to perform this action."
# on every /download/ quality tier and on /stream/, while the same
# account answered 200 a minute later on the other cached bundle. Live
# cross-test (_probe/bp403_probe.py): the web bundle (OAuth app scope
# app:docs) 403s on download+stream, the rekordbox LINK bundle (scope
# app:locker + X-LINK-DEVICE-ID) 200s on all four tiers and stream. The
# engine's _link_token_path() always preferred LINK; the GUI's two bundle
# picks (_router_clients and the CLI --plan path) preferred web whenever
# both files existed - harmless while web was the only bundle (the
# pre-LINK days), fatal once both were present. Both picks now follow the
# engine: LINK first, web fallback.
# 2.2.38 (2026-12-28) = scrollbar behaviour fixes on _ModernBar, all six
# bars share the class so one edit site covers log, plan x+y, both
# scrollframes and the uncensor dialog. (1) Auto-hide is gone: the bar is
# placed once at construction and stays visible - no fade in/out, no
# unplace, no idle timer; flash() and its four wheel call sites die with
# it. (2) Press no longer teleports the thumb under the cursor: Button-1
# on the thumb grabs it with the offset under the cursor preserved
# (relative drag, Chrome/Firefox style), Button-1 on the track pages one
# viewport toward the click and the drag that follows stays relative to
# the new position; B1-Motion moves by the preserved grab offset,
# ButtonRelease-1 ends the grab. (3) Cursor is the plain arrow instead of
# sb_v/sb_h_double_arrow. Probe: _probe/sbalways_probe.py (press/motion/
# release/page/cursor/idle prints + at-rest capture).
# 2.2.37 (2026-12-28) = every scrollbar in the GUI becomes the modern
# overlay bar, one recipe for all six: plan table x+y, both scan-preview
# scrollframes, the uncensor dialog, the log. _ModernBar (module level,
# between HudBar and App): the canvas is a child of the scrolled widget and
# place()s over its edge - off = unplaced, so the bar reserves no gutter and
# clicks pass through to the widget underneath; fades in over 3x25ms ticks
# on hover / wheel / drag, out after 900ms idle; 10px track, capsule thumb
# 6px at rest / 8px on hover, min span 18px, double-arrow cursors; track and
# thumb lerp fixed dark RGB tuples, never the system palette. The old 14px
# packed canvases (the _sb_* handler family, _add_dark_scrollframe's sb, the
# uncensor dialog's native ttk.Scrollbar) all move to the overlay. The plan
# table gains the wheel set: plain wheel scrolls (ttk treeview does not
# scroll natively - probe-checked), Shift+wheel goes sideways, either flashes
# both bars. Preview: _probe/sbmodern_probe.py, states S1-S6 captured
# through shot.capture_occluded. Suites: bp_match 21/0, scyt_match 11378/0,
# probe 47/47, router green.
__version__ = "2.3.15"
APP_TITLE = f"Beatport / SoundCloud / YouTube Downloader  v{__version__}"
# Frozen at import: the 2.2.18 new-version watch compares the on-disk
# __version__ against this and relaunches an idle window on a difference.
RUNNING_VERSION = __version__
CONFIG_FILE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "yt-dlp-gui-config.json")
LOG_FILE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "download-log.txt")
LOG_MAX_BYTES = 512 * 1024     # past this the log rotates to download-log.txt.1

# Persistent Beatport search cache (2.2.8): JSON beside the config. The
# file mirrors the router's per-lane compartments —
# {"saved": iso, "comps": {comp: {json_key: [ts, lane, rows]}}} — with a
# per-entry timestamp, a 7-day TTL and a 2000-key cap. It only ADDS
# searches across restarts; the in-session dict always wins on collision.
BP_CACHE_FILE = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                             "bp-search-cache.json")
BP_CACHE_TTL = 7 * 86400       # seconds — a week of Beatport searches
BP_CACHE_MAX = 2000            # keys kept across all lanes; oldest evicted


def bp_cache_load(cache, path=BP_CACHE_FILE):
    """Merge the on-disk search cache into `cache` (in-memory wins).

    Entries older than BP_CACHE_TTL are dropped; BP_CACHE_MAX caps the
    total (oldest evicted first). A corrupt or partial file is ignored:
    the cache is an optimisation, never a correctness layer."""
    try:
        with open(path, encoding="utf-8") as fh:
            doc = json.load(fh)
        comps = doc.get("comps") or {}
    except (OSError, ValueError, TypeError, AttributeError):
        return
    now = time.time()
    fresh = []                                   # (ts, comp, key, lane, rows)
    for comp, entries in comps.items():
        if not isinstance(entries, dict):
            continue
        for k, v in entries.items():
            try:
                ts, lane, rows = float(v[0]), v[1], v[2]
                key = tuple(json.loads(k))
            except (TypeError, ValueError, IndexError):
                continue
            if now - ts <= BP_CACHE_TTL:
                fresh.append((ts, comp, key, lane, rows))
    fresh.sort(key=lambda t: t[0], reverse=True)
    for _ts, comp, key, lane, rows in fresh[:BP_CACHE_MAX]:
        cache.setdefault(comp, {}).setdefault(key, (lane, rows))


def bp_cache_save(cache, path=BP_CACHE_FILE):
    """Write the cache back: per-key timestamps survive from the file, new
    keys are stamped now, the oldest are trimmed past BP_CACHE_MAX.
    Atomic (.tmp + os.replace) so a second GUI instance can't catch a
    half-written file. Never raises — a failed cache write must never
    fail a plan."""
    old_ts = {}
    try:
        with open(path, encoding="utf-8") as fh:
            doc = json.load(fh)
        for comp, entries in (doc.get("comps") or {}).items():
            for k, v in (entries or {}).items():
                old_ts[(comp, k)] = float(v[0])
    except (OSError, ValueError, TypeError, AttributeError):
        pass
    now = time.time()
    comps = {}
    # 2.3.10: snapshot BOTH dict levels - a re-route can hand the same
    # live cache dict to plan_rows while this save iterates it (its
    # prefill mutates the cache), and an unguarded .items() iteration
    # raises RuntimeError mid-loop, outside every try below (review
    # finding 2).
    for comp, entries in list(cache.items()):
        bucket = {}
        for key, val in list(entries.items()):
            try:
                lane, rows = val
            except (TypeError, ValueError):
                continue          # malformed in-memory value — skip it
            k = json.dumps(list(key), ensure_ascii=False)
            bucket[k] = [old_ts.get((comp, k), now), lane, rows]
        comps[comp] = bucket
    total = sum(len(b) for b in comps.values())
    if total > BP_CACHE_MAX:
        flat = [(v[0], comp, k, v)
                for comp, b in comps.items() for k, v in b.items()]
        flat.sort(key=lambda t: t[0], reverse=True)
        comps = {}
        for _ts, comp, k, v in flat[:BP_CACHE_MAX]:
            comps.setdefault(comp, {})[k] = v
    tmp = path + ".tmp"
    try:
        with open(tmp, "w", encoding="utf-8") as fh:
            json.dump({"saved": time.strftime("%Y-%m-%dT%H:%M:%S"),
                       "comps": comps}, fh, ensure_ascii=False, default=str)
        os.replace(tmp, path)
    except (OSError, TypeError, ValueError):
        try:
            os.remove(tmp)
        except OSError:
            pass

# House rule (2026-12-26): tool output folders live at drive roots, never
# under C:\Users\<profile>. C:\Music is the canonical audio landing spot
# (the user's real music library); it exists on this machine and is created
# on demand elsewhere.
DEFAULT_FOLDER = r"C:\Music"

# --- Win32 window placement ---------------------------------------------
# Tk's own geometry setter misplaces windows on monitors that live at
# NEGATIVE screen coordinates (a second monitor placed left of the primary).
# These helpers talk to the Win32 API directly, which always reports and sets
# the true position — so the "Clean free-dl" popups stay glued to the main
# window on every monitor.
class _RECT(ctypes.Structure):
    _fields_ = [("left", ctypes.c_long), ("top", ctypes.c_long),
                ("right", ctypes.c_long), ("bottom", ctypes.c_long)]


_u32 = ctypes.windll.user32
# Explicit prototypes: on 64-bit Windows the default ctypes conversions can
# mis-size arguments, so we declare them exactly.
_u32.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(_RECT)]
_u32.GetWindowRect.restype = wintypes.BOOL
_u32.SetWindowPos.argtypes = [wintypes.HWND, wintypes.HWND, ctypes.c_int,
                              ctypes.c_int, ctypes.c_int, ctypes.c_int,
                              ctypes.c_uint]
_u32.SetWindowPos.restype = wintypes.BOOL
_u32.GetAncestor.argtypes = [wintypes.HWND, ctypes.c_uint]
_u32.GetAncestor.restype = wintypes.HWND
_u32.IsIconic.argtypes = [wintypes.HWND]
_u32.IsIconic.restype = wintypes.BOOL
_GA_ROOT = 2


def _win32_root_hwnd(widget):
    """The REAL top-level HWND of a Tk window.

    ``widget.winfo_id()`` can hand back an inner window; asking Win32 to move
    *that* misplaces it (it lands at target + the window's own origin).  Walking
    up to the root with ``GetAncestor(GA_ROOT)`` gives the true top-level, whose
    SetWindowPos/GetWindowRect agree up to a small constant frame offset."""
    h = _u32.GetAncestor(wintypes.HWND(widget.winfo_id()), _GA_ROOT)
    return int(h) if h else widget.winfo_id()


def _win32_rect(hwnd):
    """True screen rectangle (left, top, right, bottom) of a window."""
    r = _RECT()
    _u32.GetWindowRect(wintypes.HWND(hwnd), ctypes.pointer(r))
    return (r.left, r.top, r.right, r.bottom)


def _win32_move(hwnd, x, y):
    """Move a window to absolute screen coordinates (negative ones included)."""
    # SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE
    _u32.SetWindowPos(wintypes.HWND(hwnd), None,
                      int(x), int(y), 0, 0, 0x1 | 0x4 | 0x10)


def _win32_is_iconic(hwnd):
    """True while the window is minimised."""
    return bool(_u32.IsIconic(wintypes.HWND(hwnd)))


# Short keys since 2.2.5: the combo's 34-char width existed only to fit
# the old verbose labels ("M4A  (original codec, no re-encode)" is 35
# chars) and stretched the row past the window; the descriptions moved
# to the dropdown's tooltip. cfg["format"] keeps storing the VALUES
# (validated against FORMATS.values()); the box shows the keys.
FORMATS = {
    "MP3": "mp3",
    "M4A": "m4a",
    "Opus": "opus",
    "FLAC": "flac",
    "Original": "keep",
    "Video MP4": "mp4",
}
_FMT_KEY = {v: k for k, v in FORMATS.items()}
QUALITIES = ["best", "320", "256", "192", "128"]  # "best" = VBR V0, yt-dlp quality 0
COOKIES = {"No browser cookies": None, "Chrome": "chrome", "Edge": "edge",
           "Firefox": "firefox", "Zen": "zen", "Brave": "brave", "Opera": "opera",
           "Safari": "safari"}
# Zen Browser is a Gecko fork: yt-dlp lists no "zen" browser, but its firefox
# extractor reads any Gecko cookies.sqlite when handed a profile root
# (yt_dlp/cookies.py _extract_firefox_cookies: an explicit path becomes the
# search root, then '', '*/' and 'Profiles/*/' are globbed for cookies.sqlite).
# The "Zen" dropdown entry therefore routes to ("firefox", <profile root>),
# auto-detected from these roots or remembered from a manual pick.
ZEN_PROFILE_CANDIDATES = (
    os.path.join(os.environ.get("APPDATA", ""), "Zen"),
    os.path.join(os.environ.get("LOCALAPPDATA", ""), "Zen"),
    os.path.join(os.environ.get("LOCALAPPDATA", ""), "Programs", "Zen"),
    os.path.join(os.environ.get("ProgramFiles", ""), "Zen Browser"),
)
# Age-gated YouTube video used by the "Test cookies" button: extraction only
# succeeds when the supplied cookies pass the sign-in check.
COOKIE_TEST_URL = "https://www.youtube.com/watch?v=cmtcsfpooPE"
FILENAME_TEMPLATE = "%(title)s.%(ext)s"
# Random pause range (seconds) between SoundCloud track downloads when the
# throttle option is on: the jitter keeps a big playlist from looking like a
# tight request loop to SoundCloud's rate limiter.
THROTTLE_MIN = 1.0
THROTTLE_MAX = 1.5

# --- dark palette ---
BG = "#1b1d23"          # window background
CARD = "#25272e"        # cards / inputs
CARD_BORDER = "#3a3d47"
FG = "#e8e9ec"          # main text
FG_DIM = "#c9ccd4"
# ~50% of FG laid over the entry background (CARD): the ghost/placeholder tint
# used for the "this is what a blank playlist name resolves to" preview.
FG_GHOST = "#86888d"
ACCENT = "#4f7cff"
WARN = "#ff7b72"
OK = "#4caf7d"
SKIP = "#e3b341"      # amber: skipped / already-have-it lines


def _fit_lines(text, measure, max_px):
    """Word-wrap `text` into lines whose measured width stays under max_px
    (`measure` = a tkfont measure callable); a single word wider than max_px
    is split at the character level. Tk's wraplength wraps at the *allocated*
    width and happily splits mid-word when a line happens to end exactly at
    the edge — pre-broken lines read cleanly and keep their shape at any row
    width (2026-12-28: the HTTP 429 signup verdict read as "…per hour fro /
    m IP." at the window edge)."""
    out = []
    for para in text.split("\n"):
        words = para.split(" ")
        cur = ""
        for w in words:
            cand = w if not cur else cur + " " + w
            if measure(cand) <= max_px:
                cur = cand
                continue
            if cur:
                out.append(cur)
                cur = ""
            if measure(w) > max_px:          # one giant word: char-split it
                line = ""
                for ch in w:
                    if measure(line + ch) <= max_px:
                        line += ch
                    else:
                        out.append(line)
                        line = ch
                cur = line
            else:
                cur = w
        out.append(cur)
    return "\n".join(out)


# --------------------------------------------------------------------------- #
#  yt-dlp worker (runs in a background thread, reports through a queue)
# --------------------------------------------------------------------------- #
class Downloader:
    def __init__(self, send, cancel_flag, pause_flag=None):
        self.send = send              # send(kind, payload)
        self.cancel_flag = cancel_flag
        self.pause_flag = pause_flag  # set => hold between tracks (None => never)
        self.failed = []              # {"url":…, "opts":…} per failed track
        # Per-worker progress state: the SoundCloud worker and the YouTube
        # fallback can overlap briefly and must not fight over one counter.
        self._hook_state = {"seen": 0, "last": 0.0}
        self._yt_hook_state = {"seen": 0, "last": 0.0}

    def _hook(self, d, st=None):
        # Cancel never aborts mid-file: the track in progress is allowed to
        # finish; run() checks the flag between entries and skips the rest.
        # `st` carries the seen/last counters so each worker (SoundCloud vs
        # YouTube fallback) tracks its own progress; None => this worker's own.
        st = st if st is not None else self._hook_state
        status = d.get("status")
        if status == "downloading":
            import time
            total = d.get("total_bytes") or d.get("total_bytes_estimate") or d.get("estimated_total_bytes")
            done = d.get("downloaded_bytes") or 0
            if total:
                # Fragmented streams (SoundCloud/HLS) report unstable totals, so keep the largest one seen.
                st["seen"] = max(st["seen"], int(total))
                total = st["seen"]
            else:
                total = None
            now = time.monotonic()
            complete = bool(total) and done >= total
            if not complete and now - st["last"] < 0.2:
                return
            st["last"] = now
            self.send(("progress", {
                # info_dict/filename can arrive as None mid-extraction; this
                # hook must never raise — an exception here aborts the
                # download yt-dlp is in the middle of.
                "title": ((d.get("info_dict") or {}).get("title")
                          or os.path.basename(d.get("filename") or "")),
                "done": done,
                "total": total,
                "speed": d.get("speed"),
                "eta": d.get("eta"),
            }))
        elif status == "finished":
            st["seen"] = 0
            # Name the track in the finish line: in a long playlist a bare
            # "Download finished" doesn't say which track just landed. Same
            # title sources as the progress branch; fall back to the plain
            # message if neither source is available (this hook must never
            # raise — it runs inside yt-dlp's download loop).
            title = (d.get("info_dict") or {}).get("title")
            if not title:
                title = os.path.splitext(
                    os.path.basename(d.get("filename") or ""))[0].strip()
            if title:
                self.send(("log", f"“{title}” — Download finished, processing audio…"))
            else:
                self.send(("log", "Download finished, processing audio…"))

    def run(self, urls, opts):
        import random
        import time

        import yt_dlp
        from yt_dlp.utils import DownloadCancelled

        run_start = time.time()
        self._tidy_done = False
        self._before_files = None  # set once outdir is snapshotted; None means
        #                            "no snapshot taken yet" - the interrupted-
        #                            run tidy below must then do nothing rather
        #                            than treat every file as fresh.

        # Fresh progress denominators per job: a track that fails mid-download
        # never fires the hook's "finished" reset, so clear `seen` here too —
        # otherwise the next track's bar is measured against the failed
        # track's total and crawls.
        self._hook_state["seen"] = 0
        self._yt_hook_state["seen"] = 0

        ydl_opts = dict(opts)
        # App-internal keys: this app's own logic reads them from `opts` (the
        # original dict), never from ydl_opts. yt-dlp silently ignores unknown
        # parameters, so letting them leak is dead weight and hides typos —
        # strip them before the dict reaches YoutubeDL (and the YouTube worker,
        # which is derived from ydl_opts below).
        for _k in ("clean_freedl", "clean_censor", "yt_retry", "throttle",
                   "rl_retry", "throttle_min", "throttle_max"):
            ydl_opts.pop(_k, None)
        ydl_opts["progress_hooks"] = [self._hook]
        ydl_opts["quiet"] = True
        ydl_opts["no_warnings"] = True
        ydl_opts["noprogress"] = True
        # No ignoreerrors: the per-entry loop below isolates failures itself,
        # and DRM errors must raise so the YouTube retry can kick in.
        ydl_opts["retries"] = 3
        ydl_opts["fragment_retries"] = 3
        # Per-playlist download memory: yt-dlp records every finished track in
        # the archive file and skips archived entries on later runs. Seeding
        # from the folder itself covers tracks downloaded before archives
        # existed (or renamed since), so nothing downloads twice either way.
        arch_path = opts.get("archive_path")
        if arch_path:
            # Skip decisions are made by this app (archive + on-disk check
            # below), not by yt-dlp: it loads the archive file once at
            # construction, so lines dropped mid-run for deleted files would
            # still be skipped by this very instance. New ids are appended to
            # the archive file by append_archive() after each success instead.
            ydl_opts.pop("archive_path", None)
        arch_ids = load_archive_ids(arch_path) if arch_path else set()
        # Beatport redo (2.2.6; renamed 2.2.72): the archive lines and the
        # on-disk stems below are memories of earlier runs; the toggle says
        # THIS run ignores that memory — every track downloads again
        # (Beatport matches upgrade in the BP worker, everything else
        # re-lands here). yt-dlp's overwrites flips True so a re-download
        # replaces the file on disk instead of stalling on it (build_options
        # sets it False).
        redo = bool(opts.get("bp_redo"))
        if redo:
            ydl_opts["overwrites"] = True
            if arch_path:
                self.send(("log", "Beatport redo: archive + on-disk skips "
                                  "bypassed — this run re-downloads the "
                                  "playlist fresh."))
        outdir = os.path.dirname(opts["outtmpl"])
        stems = folder_stems(outdir) if arch_path else {}
        # Safety snapshot: every file already sitting in the output folder,
        # taken before anything downloads. The tidy-up passes at the end of
        # the run — and the YouTube title cleaner in the retry worker — may
        # ONLY touch files that appeared since this point. Pre-existing files
        # and anything in subfolders are never modified, whatever they carry.
        before_files = snapshot_files(outdir)
        self._before_files = before_files

        import queue
        import threading

        # DRM-blocked tracks fall back to YouTube in the background while the
        # SoundCloud worker keeps chewing through the playlist in order: one
        # YouTube download at a time (different domain, no shared throttle).
        yt_q = queue.Queue()
        # The fallback worker reports progress too — otherwise the bar freezes
        # for the whole DRM→YouTube phase. Its own state dict keeps the
        # SoundCloud worker's counters untouched when both run briefly.
        yt_worker_opts = dict(ydl_opts)
        yt_worker_opts["progress_hooks"] = [lambda d: self._hook(d, self._yt_hook_state)]

        def _yt_worker():
            while True:
                item = yt_q.get()
                if item is None:
                    return
                url, reason = item
                if self.cancel_flag.is_set():
                    continue
                self._wait_pause()
                try:
                    with yt_dlp.YoutubeDL(yt_worker_opts) as wydl:
                        self._yt_retry(wydl, opts, url, reason)
                except DownloadCancelled:
                    return
                except Exception as exc:                          # noqa: BLE001
                    self.failed.append({"url": url, "opts": opts})
                    self.send(("error", f"YouTube retry failed: {exc}"))

        yt_thread = threading.Thread(target=_yt_worker, daemon=True)
        yt_thread.start()
        first_sc = True    # no pause before the very first SoundCloud track

        try:
            with yt_dlp.YoutubeDL(ydl_opts) as ydl:
                for url in urls:
                    if self.cancel_flag.is_set():
                        break
                    self._wait_pause()
                    self.send(("log", f">> {url}"))
                    try:
                        entries = self._entries_for(ydl, url)
                    except Exception as exc:                      # noqa: BLE001
                        self.failed.append({"url": url, "opts": opts})
                        self.send(("error", f"{url}: {exc}"))
                        continue
                    arch_skipped = 0
                    for e in entries:
                        if self.cancel_flag.is_set():
                            break
                        self._wait_pause()
                        if e.get("drm"):
                            yt_q.put((e["url"], "DRM-protected on SoundCloud"))
                            continue
                        if arch_path and not redo:
                            aid = archive_id_for(e)
                            # Flat playlist entries carry no title; resolve it
                            # (api-v2 by track id, oEmbed as fallback) so the
                            # on-disk check can work without downloading. The
                            # api-v2 answer also carries the track duration:
                            # with it, a same-named but differently-edited
                            # file (a kick EDIT, a mashup) no longer passes as
                            # "already on disk" and the track still downloads.
                            title = e.get("title")
                            dur = None
                            if not title and "soundcloud.com" in e.get("url", ""):
                                title, _a, dur, _ar = sc_entry_meta(e)
                            label = title or e["url"]
                            kind, fname = _disk_match(stems, {"title": title or "",
                                                              "dur": dur},
                                                      folder=outdir)
                            if kind:
                                # Bracket closes right after the reason, colon
                                # outside it, matched filename at the end — a
                                # filename with its own quotes/brackets looked
                                # broken nested inside the bracket.
                                if aid and aid in arch_ids and kind != "near":
                                    # Plain archive skip: no per-track line —
                                    # one summary line closes the playlist.
                                    arch_skipped += 1
                                    continue
                                if aid and aid in arch_ids:
                                    reason = "in playlist archive"
                                    near = " — similar file on disk"
                                else:
                                    reason = "already on disk"
                                    near = " — similar file"
                                if kind != "near":
                                    near = ""
                                tail = f" — on disk as “{fname}”" if kind == "near" else ""
                                self.send(("log", f"Skipped ({reason}{near}): “{label}”{tail}"))
                                continue
                            if aid and aid in arch_ids:
                                if not title:
                                    # Both lookups failed: the on-disk check
                                    # can't run. The track IS archived — never
                                    # re-download on a guess.
                                    self.send(("log", f"Skipped (title lookup failed — already in archive): “{label}”"))
                                    continue
                                # Archived, but the file is gone: drop the
                                # archive line so yt-dlp doesn't skip it and
                                # download the track again.
                                if drop_archive_line(arch_path, aid):
                                    arch_ids.discard(aid)
                                self.send(("log", f"Re-downloading (file was deleted): “{label}”"))
                        if opts.get("throttle") and not first_sc:
                            lo = float(opts.get("throttle_min", THROTTLE_MIN))
                            hi = float(opts.get("throttle_max", THROTTLE_MAX))
                            if hi < lo:
                                lo, hi = hi, lo
                            self._sleep(random.uniform(lo, hi))
                        first_sc = False
                        try:
                            self._download_sc(ydl, e["url"], opts)
                        except DownloadCancelled:
                            raise
                        except Exception as exc:                  # noqa: BLE001
                            if self._is_drm(exc) and opts.get("yt_retry"):
                                yt_q.put((e["url"], "DRM-protected on SoundCloud"))
                            elif (self._is_preview_only(exc)
                                  and opts.get("yt_retry")):
                                # Go+ track: SoundCloud only serves a 30s preview,
                                # the selector rejected it — try YouTube instead.
                                yt_q.put((e["url"], "SoundCloud Go+ track — only a 30-second preview is available"))
                            else:
                                self.failed.append({"url": e["url"], "opts": opts})
                                self.send(("error", f"{e['url']}: {exc}"))
                        else:
                            if arch_path:
                                aid2 = archive_id_for(e)
                                if aid2:
                                    append_archive(arch_path, aid2)
                                    arch_ids.add(aid2)
                    if arch_skipped:
                        self.send(("log",
                                   f"{arch_skipped} track(s) skipped — already in playlist archive."))
            yt_q.put(None)
            yt_thread.join()
            if self.cancel_flag.is_set():
                self.send(("log", "Cancelled — remaining tracks skipped."))
            # Tidy-up passes — scoped to the files THIS run created: the diff
            # against the pre-run snapshot is the only source of candidates.
            # Pre-existing files are never walked and never touched, even if
            # they carry junk tags or free-dl markers. audio_stems is captured
            # before the rename pass so thumbnails of renamed tracks still
            # match.
            fresh = fresh_files(before_files, outdir)
            audio_stems = {os.path.splitext(os.path.basename(p))[0].casefold()
                           for p in fresh
                           if os.path.splitext(p)[1].lower() in AUDIO_EXTS}
            # Tidy scope = fresh files PLUS snapshot paths this run replaced
            # mid-flight (a deleted-and-re-downloaded track keeps its pre-run
            # key, so the fresh-diff alone would miss it).
            fresh_set = {os.path.normcase(os.path.abspath(p)) for p in fresh}
            tidy_scope = fresh + [p for p in redownloaded_files(before_files, outdir, run_start)
                                  if os.path.normcase(os.path.abspath(p)) not in fresh_set]
            n = tidy_tags(tidy_scope)
            self._tidy_done = True
            if n:
                self.send(("log", f"Cleaned {n} file(s): removed playlist-creator, source-URL and playlist-title album tags."))
            # 2.2.80: artist credit from the filename's artist list (the
            # label/upload credit problem — see fix_artist_tags). Same scope,
            # same run-created files; the rename passes below only touch
            # title sides, so the artist side is already final here.
            n_af = fix_artist_tags(tidy_scope)
            if n_af:
                self.send(("log", f"Corrected the artist credit on {n_af} file(s) from the filename's artist list."))
            # Per-song no-clean opt-out: songs unticked in the preview review
            # window skip every cleaning pass below (free-dl rename and
            # uncensor) and download exactly as-is. Matching is by title tag
            # (_file_title), the same string the review listed.
            excl = getattr(self, "no_clean_titles", None) or set()
            if excl:
                clean_scope = [p for p in fresh if _file_title(p) not in excl]
                n_excl = len(fresh) - len(clean_scope)
                if n_excl:
                    self.send(("log", f"Left {n_excl} song(s) untouched — opted out in the preview review."))
            else:
                clean_scope = fresh
            # clean_live: the same files under the names they have AFTER the
            # free-dl rename pass — the uncensor scan must walk the new names
            # or renamed tracks silently drop out of it.
            clean_live = clean_scope
            if opts.get("clean_freedl"):
                m, clean_live = clean_freedl_names(clean_scope)
                if m:
                    self.send(("log", f"Renamed {m} file(s): removed free-dl markers from title and filename."))
            stray = remove_stray_images(fresh, audio_stems)
            if stray:
                self.send(("log", f"Removed {stray} stray cover-image file(s) left over from embedding."))
            # Uncensor pass — restore confident censored words (b*tch → Bitch)
            # in files THIS run created, on both the SoundCloud and the
            # YouTube path, and hand the ambiguous ones to the GUI chooser via
            # "unc_asks". Pre-existing files are never walked here — the
            # "Clean free-dl" button is their preview-first cleanup pass.
            try:
                uc_plan = []
                if opts.get("clean_censor", True):    # censor toggle off = no pass
                    uc_plan = [ent for ent in (_scan_uncensor_file(p, outdir) for p in clean_live)
                               if ent]
                if uc_plan:
                    uc_counts = apply_uncensor_plan(uc_plan)
                    # Entries may carry asks even when a confident rename
                    # already happened ("F*ck L*ve" -> "Fuck L*ve" + ask).
                    # final_path is None for entries whose file was dropped
                    # (byte-identical duplicate) or errored — those must not
                    # reach the chooser.
                    uc_asks = [ent for ent in uc_plan
                               if ent["asks"] and ent.get("final_path")]
                    parts = []
                    if uc_counts["renamed"]:
                        parts.append(f"{uc_counts['renamed']} renamed")
                    if uc_counts["tagged"]:
                        parts.append(f"{uc_counts['tagged']} retagged")
                    if uc_counts["deleted"]:
                        parts.append(f"{uc_counts['deleted']} duplicate(s) dropped")
                    if parts:
                        self.send(("log", "Uncensored titles: " + ", ".join(parts) + "."))
                    if uc_asks:
                        self.send(("unc_asks", uc_asks))
                        # This run left ambiguous words for the user to settle.
                        # The rekordbox sync must wait for those popups, or a
                        # late rename would postdate the sync.
                        self._asks_emitted = getattr(self, "_asks_emitted", 0) + len(uc_asks)
            except Exception as exc:                              # noqa: BLE001
                self.send(("log", f"Uncensor pass failed: {exc}"))
            return "cancelled" if self.cancel_flag.is_set() else "done"
        except DownloadCancelled:
            self.send(("log", "Cancelled."))
            return "cancelled"
        except Exception as exc:                                  # noqa: BLE001
            self.send(("error", str(exc)))
            return "error"
        finally:
            yt_q.put(None)
            yt_thread.join()
            if not getattr(self, "_tidy_done", False) and getattr(self, "_before_files", None) is not None:
                # Cancelled or errored runs skip the tidy block above, but the
                # YouTube fallback worker may already have landed files with
                # URL junk in them. Tidy those too, so a fallback download is
                # never left untidied no matter how the run ended. Runs after
                # the join, so no worker thread is still writing. Skipped when
                # no pre-run snapshot was ever taken (failures before the
                # snapshot), where "fresh" would wrongly mean every file.
                try:
                    af_scope = fresh_files(self._before_files, outdir)
                    n = tidy_tags(af_scope)
                    if n:
                        self.send(("log", f"Cleaned {n} file(s) after interrupted run: removed playlist-creator, source-URL and playlist-title album tags."))
                    n_af = fix_artist_tags(af_scope)
                    if n_af:
                        self.send(("log", f"Corrected the artist credit on {n_af} file(s) after interrupted run."))
                except Exception:                              # noqa: BLE001
                    pass

    def preview(self, urls, opts):
        """Dry run for one job: read each playlist, then report track by
        track what a real Download would skip and what it would fetch. The
        checks are exactly the ones run() makes — archive + on-disk match —
        but nothing is downloaded, no archive line is written or dropped,
        and no file is renamed or touched."""
        import yt_dlp

        arch_path = opts.get("archive_path")
        arch_ids = load_archive_ids(arch_path) if arch_path else set()
        # Redo-as-FLAC (2.2.6): preview reports what the REAL run would do,
        # and the real run bypasses the archive/disk skips when redo is on.
        redo = bool(opts.get("bp_redo"))
        outdir = os.path.dirname(opts["outtmpl"])
        stems = folder_stems(outdir) if arch_path else {}
        ydl_opts = dict(opts)
        # Same app-internal keys stripped as in run(); archive_path goes too —
        # a preview must never let yt-dlp load (or later write) the archive.
        for _k in ("clean_freedl", "clean_censor", "yt_retry", "throttle",
                   "rl_retry", "throttle_min", "throttle_max", "archive_path"):
            ydl_opts.pop(_k, None)
        ydl_opts["progress_hooks"] = []
        ydl_opts["quiet"] = True
        ydl_opts["no_warnings"] = True
        n_dl = n_skip = n_drm = 0
        tracks = []          # would-download list for the review window
        excl = getattr(self, "no_clean_titles", None) or set()
        try:
            with yt_dlp.YoutubeDL(ydl_opts) as ydl:
                for url in urls:
                    if self.cancel_flag.is_set():
                        break
                    self.send(("log", f">> {url}"))
                    try:
                        entries = self._entries_for(ydl, url)
                    except Exception as exc:                      # noqa: BLE001
                        self.send(("error", f"{url}: {exc}"))
                        continue
                    arch_skipped = 0
                    for e in entries:
                        if self.cancel_flag.is_set():
                            break
                        if e.get("drm"):
                            n_drm += 1
                            self.send(("log",
                                       f"Would download (DRM — via YouTube fallback): {e['url']}"))
                            continue
                        # Flat playlist entries carry no title; resolve it
                        # exactly like run() so the on-disk check and the
                        # cleaning preview make the same call the real
                        # download would make.
                        title = e.get("title")
                        dur = None
                        if not title and "soundcloud.com" in e.get("url", ""):
                            title, _a, dur, _ar = sc_entry_meta(e)
                        if arch_path and not redo:
                            aid = archive_id_for(e)
                            label = title or e["url"]
                            kind, fname = _disk_match(stems, {"title": title or "",
                                                              "dur": dur},
                                                      folder=outdir)
                            if kind:
                                n_skip += 1
                                if aid and aid in arch_ids and kind != "near":
                                    # Plain archive skip: no per-track line —
                                    # one summary line closes the playlist.
                                    arch_skipped += 1
                                    continue
                                if aid and aid in arch_ids:
                                    reason = "in playlist archive"
                                    near = " — similar file on disk"
                                else:
                                    reason = "already on disk"
                                    near = " — similar file"
                                if kind != "near":
                                    near = ""
                                tail = f" — on disk as “{fname}”" if kind == "near" else ""
                                self.send(("log", f"Would skip ({reason}{near}): “{label}”{tail}"))
                                continue
                            if aid and aid in arch_ids:
                                if not title:
                                    n_skip += 1
                                    self.send(("log",
                                               f"Would skip (title lookup failed — already in archive): “{label}”"))
                                    continue
                                n_dl += 1
                                _cl = clean_freedl_title(title)
                                tracks.append(_preview_track_row(title, _cl))
                                _arrow = (f" → {_cl}" if _cl != title
                                          and title not in excl else "")
                                self.send(("log",
                                           f"Would re-download (file was deleted): “{label}{_arrow}”"))
                                continue
                        n_dl += 1
                        _orig = title or e["url"]
                        _arrow = ""
                        if title:
                            _cl = clean_freedl_title(title)
                            tracks.append(_preview_track_row(title, _cl))
                            if _cl != _orig and title not in excl:
                                _arrow = f" → {_cl}"
                        self.send(("log", f"Would download: {_orig}{_arrow}"))
                    if arch_skipped:
                        self.send(("log",
                                   f"{arch_skipped} track(s) skipped — already in playlist archive."))
        except Exception as exc:                                  # noqa: BLE001
            self.send(("error", str(exc)))
        self.send(("log",
                   f"Preview finished: {n_dl} would download, {n_skip} would be skipped"
                   + (f", {n_drm} via YouTube fallback" if n_drm else "")
                   + " — nothing was downloaded or changed."))
        return {"download": n_dl, "skip": n_skip, "drm": n_drm, "tracks": tracks}

    @staticmethod
    def _is_drm(exc):
        return "drm" in str(exc).lower()

    @staticmethod
    def _is_rate_limit(exc):
        s = str(exc).lower()
        return ("403" in s or "429" in s or "too many requests" in s
                or "rate-limit" in s or "rate limit" in s)

    @staticmethod
    def _is_preview_only(exc):
        """Go+ tracks expose nothing but 30-second previews; the preview-
        excluding format selector turns that into a hard extraction error
        ("Requested format is not available") instead of a silent stub
        download, so the track can be routed to the YouTube retry."""
        return "requested format is not available" in str(exc).lower()

    def _sleep(self, secs):
        """Sleep in short slices so the Cancel button stays responsive; while
        Pause is set the countdown freezes (paused time does not count down)."""
        import time
        end = time.time() + secs
        while not self.cancel_flag.is_set():
            if self.pause_flag is not None and self.pause_flag.is_set():
                # Freeze the countdown while paused: push `end` forward by the
                # wall time spent paused.
                t0 = time.time()
                while self.pause_flag.is_set() and not self.cancel_flag.is_set():
                    time.sleep(0.2)
                end += time.time() - t0
                continue
            left = end - time.time()
            if left <= 0:
                return
            time.sleep(min(0.25, left))

    def _wait_pause(self):
        """Hold between tracks while Pause is set; Cancel always wins."""
        import time
        if self.pause_flag is None:
            return
        while self.pause_flag.is_set() and not self.cancel_flag.is_set():
            time.sleep(0.2)

    def _download_sc(self, ydl, url, opts):
        """One SoundCloud download. On 403/429 rate-limit errors, cool down and
        retry while the shared rate-limit-retry option is on; everything else
        (including DRM) raises straight away so the caller can route it."""
        from yt_dlp.utils import DownloadCancelled
        # Fresh denominator per track (see run()): a failed download never
        # fires the hook's "finished" reset.
        self._hook_state["seen"] = 0
        attempts = 4 if opts.get("rl_retry") else 1
        for attempt in range(1, attempts + 1):
            try:
                ydl.download([url])
                return
            except DownloadCancelled:
                raise
            except Exception as exc:                              # noqa: BLE001
                if (attempt < attempts and not self.cancel_flag.is_set()
                        and self._is_rate_limit(exc)):
                    wait = 10 * attempt
                    self.send(("log", f"SoundCloud rate-limited — cooling down "
                                      f"{wait}s, retry {attempt + 1}/{attempts - 1}…"))
                    self._sleep(wait)
                    continue
                raise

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

    def _yt_search(self, variant):
        """One anonymous ``ytsearch10:`` query for the YouTube retry worker.

        Searches must NEVER ride the app's logged-in YouTube session: with
        the exported cookies attached, YouTube answers artist+title queries
        with EMPTY result pages ("Domination KX CHR" -> 0 entries while the
        same query, run anonymous, lists the upload instantly — observed
        2026-12-17; every retry of that track failed exactly this way).
        The cookies stay on the download side, where age-gated videos need
        them; search result pages do not."""
        import yt_dlp
        with yt_dlp.YoutubeDL({"quiet": True, "no_warnings": True,
                               "ignoreconfig": True}) as ydl:
            # process=False: search results keep title/channel/duration/id
            # but are NOT fully extracted, so one broken result (age-gated
            # video, dead stream) cannot kill the whole query.
            return ydl.extract_info(f"ytsearch10:{variant}", download=False,
                                    process=False)

    def _yt_retry(self, ydl, opts, sc_url, reason="DRM-protected on SoundCloud"):
        """DRM-blocked or preview-only (Go+) on SoundCloud: find the track on
        YouTube by title and download that copy instead."""
        try:
            title, author, sc_dur, artist = sc_track_meta(sc_url)
        except Exception:                                          # noqa: BLE001
            title, author, sc_dur, artist = "", "", None, ""
        if not title:
            m = re.search(r"/([^/?#]+)\s*$", sc_url.rstrip("/"))
            title = m.group(1).replace("-", " ").replace("_", " ") if m else sc_url
        # Go+ tracks report the 30-second PREVIEW length as their duration
        # (api-v2 withholds the real one), so the +-45s duration gate would
        # reject every real upload as the "wrong edit" before it is even
        # scored. When the retry came in as preview-only, score on titles.
        if sc_dur and reason and ("Go+" in reason or "preview" in reason.lower()):
            sc_dur = None
        q = clean_freedl_title(title)
        # A "Title by Artist" tail dilutes title scoring and buries the real
        # upload in search results; drop it when it names the SC author and put
        # the author into the query instead. Second chance: bare title query.
        m = re.search(r"(?i)\s+by\s+(.{1,60})$", q)
        if m and author:
            atoks = set(_norm_title(author).split())
            ctoks = set(_norm_title(m.group(1)).split())
            if atoks and (atoks <= ctoks or ctoks <= atoks):
                q = q[:m.start()].strip() or q
        self.send(("log", f"{reason}: “{q}” — trying YouTube…"))
        # DRM entries skip the SC-side on-disk check, so repeat it here before
        # spending three searches: the song may already be in the library from
        # an earlier run (possibly a different YouTube upload of the same
        # song). YouTube rotates search results per request, so without this
        # a re-run downloads a second copy under a different filename. For
        # DRM tracks sc_dur is the real track length (Go+ previews suppress it
        # above), so the check is duration-aware too: a same-named file that
        # is clearly a different edit no longer blocks the retry.
        outdir = os.path.dirname(opts.get("outtmpl") or "")
        stems = folder_stems(outdir)
        if already_on_disk(stems, {"title": title, "dur": sc_dur}, folder=outdir):
            self.send(("log", f"“{q}” is already on disk — skipping the YouTube retry."))
            return
        ranked = []
        score = 0.0
        # The SC uploader account is frequently NOT the artist (a label uploads
        # under its own name, e.g. "Gearbox Digital" for an Anderex track), so
        # search the publisher credit line too — and merge the result sets:
        # YouTube rotates search results per request, so one query alone can
        # miss the right upload entirely.
        seen_ids = set()
        merged = []
        # YouTube search is order-sensitive: "Domination KX CHR" can return
        # zero results while "KX CHR Domination" surfaces the upload — try
        # the author-first phrasing before falling back to the bare title.
        for variant in dict.fromkeys((f"{q} {artist}".strip(),
                                      f"{q} {author}".strip(),
                                      f"{author} {q}".strip(),
                                      q)):
            # YouTube search is flaky: the same query can return an empty
            # result page one minute and a full list the next (observed on
            # "Domination": every variant came back empty and the track was
            # reported unmatched although the right upload existed). Retry an
            # empty variant with a short backoff before moving on.
            entries = []
            for delay in (0, 2, 5):
                if delay:
                    self._sleep(delay)
                try:
                    # Anonymous search (see _yt_search): riding the logged-in
                    # session cookies makes YouTube return empty pages for
                    # artist+title queries, which silently unmatched tracks.
                    res = self._yt_search(variant)
                    entries = list(res.get("entries") or [])
                except Exception as exc:                          # noqa: BLE001
                    self.send(("error", f"YouTube search failed for “{variant}”: {exc}"))
                    # One failing query (age-gate, network blip) must not kill
                    # the track: fall through and try the next variant.
                    entries = []
                    break
                if entries:
                    break
            for e in entries:
                eid = (e or {}).get("id")
                if e and eid and eid not in seen_ids:
                    seen_ids.add(eid)
                    merged.append(e)
            _, score, ranked = yt_match_candidate(q, author, artist, merged, sc_dur)
            # Stop early only when the top match sits on the artist's or the
            # uploader's own channel. A label re-upload scores high just by
            # repeating the song name, and search results rotate per request:
            # breaking on it ended the search before the artist's own upload
            # was ever looked for (the N4C/YuB "Like This" miss of
            # 2026-12-18 — variant 1 returned only the label copy, which won
            # at 88% while the artist channels sat one rotation away).
            # The top own-channel match must ALSO pass the same-song gate (the
            # pool below enforces it): a high-scoring own-channel upload that is
            # a different recording (the 93% "Defqon Anthem 2006" copy of the
            # LAZARUS Remix) must not end the search before the real upload is
            # looked for — it would be rejected by the pool anyway.
            if score >= 0.70 and ranked and _is_own_channel(
                    ranked[0][1].get("channel") or ranked[0][1].get("uploader"),
                    author, artist) and _same_song(
                    title, ranked[0][1].get("title") or "", artist or author):
                break
        # YouTube localizes search-result titles per audience language while
        # the video page keeps the original, so an artist's own upload can
        # come back under a translated title that shares no token with the
        # SC one (KUKO "JUST BECAUSE OF YOU" vs page title "NUR WEGEN DIR",
        # 2026-12-20) — the same-song gate below would then reject the
        # artist's own channel and a re-upload wins. Re-check the real page
        # titles first and re-score when any entry was patched.
        if recheck_localized_titles(merged, q, author, artist, sc_dur,
                                    log=lambda m: self.send(("log", m))):
            _, score, ranked = yt_match_candidate(q, author, artist, merged,
                                                  sc_dur)
        # The top match can be an upload with no playable audio at all (age-
        # gated, storyboard-only, removed). Fall through the ranked pool in
        # score order until one actually downloads instead of betting on #1.
        # But only uploads that ARE this song may enter the pool: score alone
        # let "…(Vieze Asbak Remix)" fall through to "…(DJ Snake Remix)" at
        # 77% and download a different remix (2026-12-18).
        scored = [(s, c, ct, ch) for s, c, ct, ch in ranked if s >= 0.70]
        arch_path = opts.get("archive_path")
        if arch_path and not opts.get("bp_redo"):
            # Recorded-copy skipping goes first: an archive line means an
            # earlier run already downloaded this exact upload. Check the
            # disk for it even when the candidate's title would fail the
            # identity gate below — short titles like "HMF" vs "XVI - HMF"
            # miss the subset floor, yet the archive names that file.
            arch_ids = load_archive_ids(arch_path)
            for _s, cand, _ct, _ch in scored:
                yt_line = f"youtube {cand.get('id')}"
                if yt_line not in arch_ids:
                    continue
                raw_t = cand.get("title") or ""
                if already_on_disk(stems, {"title": raw_t}) or \
                        already_on_disk(stems, {"title": clean_yt_title(raw_t)}):
                    self.send(("log", f"Skipped: YouTube copy of “{q}” already recorded in the playlist archive."))
                    return
        pool = [(s, c) for s, c, ct, ch in scored
                if _same_song(title, c.get("title") or "", artist or author)]
        if not pool:
            self.failed.append({"url": sc_url, "opts": opts})
            if not merged:
                # Every search variant came back empty — YouTube throttling,
                # not a missing match. Say so instead of looking like a dud.
                self.send(("log", "    (YouTube search returned no results at all — "
                                  "it was likely throttling; Retry failed may "
                                  "succeed later.)"))
            for s, c, ct, ch in ranked[:3]:
                d = c.get("duration")
                self.send(("log", f"    closest {s:.0%}: “{ct}” by {ch}"
                                  + (f" ({d}s)" if d else "")))
            if scored:
                self.send(("log", "    (those uploads carry different titles or "
                                  "credits — refusing to substitute a different song)"))
            self.send(("log", f"No confident YouTube match for “{q}” — skipped."))
            return
        from yt_dlp.utils import DownloadCancelled
        for ci, (cs, cand) in enumerate(pool):
            yt_line = f"youtube {cand.get('id')}"
            if arch_path and not opts.get("bp_redo") and \
                    yt_line in load_archive_ids(arch_path):
                # The archive line can name a different upload than the file
                # on disk carries (search results rotate, titles get cleaned
                # after download), so check both the raw and the cleaned title.
                raw_t = cand.get("title") or ""
                if already_on_disk(stems, {"title": raw_t}) or \
                        already_on_disk(stems, {"title": clean_yt_title(raw_t)}):
                    self.send(("log", f"Skipped: YouTube copy of “{q}” already recorded in the playlist archive."))
                    return
                # The file is gone: drop the archive line so the retry downloads.
                if drop_archive_line(arch_path, yt_line):
                    self.send(("log", f"Re-downloading deleted YouTube copy of “{q}”…"))
            # Search entries carry a resolved stream URL in 'url'; the watch
            # URL is what re-extracts to the real video title (for filenames).
            watch = cand.get("webpage_url") or (
                "https://www.youtube.com/watch?v=" + str(cand.get("id")))
            last = None
            for attempt in (1, 2, 3):
                try:
                    self._yt_hook_state["seen"] = 0   # fresh denominator per attempt
                    ydl.download([watch])
                    last = None
                    break
                except DownloadCancelled:
                    raise
                except Exception as exc:                          # noqa: BLE001
                    last = exc
                    # YouTube occasionally 403s a delivery URL for a while; back
                    # off and retry instead of giving up on a transient blip —
                    # only while the shared rate-limit-retry option is on.
                    msg = str(exc).lower()
                    if not ("403" in msg or "429" in msg or "too many requests" in msg
                            or "unable to download" in msg):
                        break
                    if not opts.get("rl_retry"):
                        break
                    # Pause-aware, cancel-interruptible backoff (was a bare
                    # time.sleep that ignored both for up to 9 s).
                    self._sleep(3 * attempt)
            if last is None:
                self.send(("log", f"Retried on YouTube (match {cs:.0%}): “{q}” ⇒ “{cand.get('title')}”"))
                # Audit trail: the runner-up pool with scores, so a future
                # "why did it pick THIS upload" question is answerable from
                # the log instead of re-running searches by hand.
                for s2, c2, ct2, ch2 in ranked[:3]:
                    d2 = c2.get("duration")
                    self.send(("log", f"    candidate {s2:.0%}: “{ct2}” by {ch2}"
                                      + (f" ({d2}s)" if d2 else "")))
                # The SC title may name an edit type the winner cannot carry
                # (no "Extended" upload on YouTube): say it once instead of
                # letting a different edit land under the same name silently.
                qual = _missing_version_qualifier(q, cand.get("title") or "")
                if qual:
                    self.send(("log", f"    Note: “{q}” asks for the {qual} "
                                      f"version, but “{cand.get('title')}” is "
                                      f"the best YouTube match — that edit may "
                                      f"not exist there."))
                if arch_path:
                    append_archive(arch_path, yt_line)
                self._clean_yt_copy(opts, cand.get("title") or "")
                return
            last = str(last)
            if "Requested format is not available" in last or "Sign in to confirm your age" in last:
                why = "no playable streams / age-restricted"
            elif "403" in last:
                why = "rate-limited (403)"
            else:
                why = last[:90]
            if ci == len(pool) - 1:
                hint = ""
                if "403" in last:
                    hint = (" — YouTube is rate-limiting this connection; "
                            "wait a few minutes and try again")
                elif "Requested format is not available" in last:
                    hint = (" — YouTube currently exposes no playable streams for this "
                            "video (removed, private, or storyboard-only); cookies can't fix that")
                elif "Sign in to confirm your age" in last:
                    # Age-restricted upload: the configured cookies did not pass
                    # YouTube's sign-in/age check (observed 2026-12-18 with a
                    # cookies.txt that looked valid but came from a session that
                    # cannot open age-gated videos). Say what fixes it instead
                    # of dumping the raw yt-dlp wall text on the user.
                    if opts.get("cookiefile") or opts.get("cookiesfrombrowser"):
                        hint = (" — YouTube's age check rejected the configured cookies: "
                                "open the video in Chrome signed in (set/verify the account "
                                "birthday if Chrome shows an age wall), re-export the cookie "
                                "file, then press Test cookies and download again")
                    else:
                        hint = (" — age-restricted video: set Login cookies (a cookies.txt "
                                "exported from signed-in Chrome) so the retry can pass "
                                "YouTube's sign-in check")
                self.failed.append({"url": sc_url, "opts": opts})
                self.send(("error", f"YouTube retry failed for “{q}”: {last}{hint}"))
            else:
                self.send(("log", f"Match “{cand.get('title')}” unusable ({why}) — trying next match…"))

    def _clean_yt_copy(self, opts, raw_title):
        """Retag + rename the YouTube copy just downloaded when its title ends
        in junk like '(Official Video)' or carries censored words (b*tch...).
        Ambiguous uncensor candidates are not touched here — the end-of-run
        pass re-scans the fresh files and hands them to the chooser popup."""
        cleaned = clean_yt_title(raw_title)
        if opts.get("clean_censor", True):            # censor toggle off = no repair
            cleaned, _asks = uncensor_title(cleaned)
        if not cleaned or cleaned == raw_title:
            return
        folder = os.path.dirname(opts["outtmpl"])
        try:
            names = os.listdir(folder)
        except OSError:
            return
        # The SoundCloud worker downloads into the same folder concurrently, so
        # a plain "fresh file" scan can grab one of ITS files and stamp this
        # track's title onto it — how an unrelated track once ended up tagged
        # "Exproz - Jurassic". The file this retry downloaded is named after
        # the YouTube title just fetched, so only retag a file whose stem
        # normalizes to that exact title. It must also be absent from the
        # pre-run snapshot — i.e. created by this very run — so a file that
        # was already in the folder can never be touched.
        before = getattr(self, "_before_files", None) or set()
        want = _norm_stem(raw_title)
        for name in names:
            path = os.path.join(folder, name)
            if os.path.splitext(name)[1].lower() not in AUDIO_EXTS:
                continue
            if not want or _norm_stem(os.path.splitext(name)[0]) != want:
                continue
            if os.path.normcase(os.path.abspath(path)) in before:
                continue                                    # pre-existing — not ours
            if retag_rename(path, cleaned):
                self.send(("log", f"Cleaned YouTube title: “{raw_title}” ⇒ “{cleaned}” (filename + tags)"))
                return


def build_options(cfg, ffmpeg_path):
    fmt = cfg["format"]
    outtmpl = os.path.join(cfg["folder"], FILENAME_TEMPLATE)
    opts = {
        "outtmpl": outtmpl,
        # No "noplaylist" key on purpose: playlist/mix/set links are expanded
        # by this app itself (Downloader._entries_for), which fetches every
        # track one by one, so yt-dlp's playlist switch is never consulted —
        # a playlist link in the URL box always downloads in full.
        "restrictfilenames": False,
        "windowsfilenames": True,
        "ignoreconfig": True,
        "overwrites": False,
        "concurrent_fragment_downloads": 4,
        # Redo-as-FLAC rides along in opts (2.2.6): every skip layer — this
        # loop's archive/disk check, the YouTube retry's archive checks, the
        # BP worker's scan — reads opts to decide whether "already seen" may
        # win. download() flips overwrites to True when it's on.
        "bp_redo": bool(cfg.get("bp_redo_flac", False)),
    }
    if ffmpeg_path:
        # Only set the key with a real binary: an explicit empty string
        # disables yt-dlp's own PATH search and breaks postprocessing.
        opts["ffmpeg_location"] = ffmpeg_path

    # [format_id!*=preview] keeps preview-only tracks (SoundCloud Go+ with no
    # subscription) from silently "downloading" a 30-second stub: with no
    # preview format selectable, extraction fails with "Requested format is
    # not available" and the track is routed to the YouTube retry worker like
    # a DRM track. YouTube format ids never contain "preview", so the filter
    # is a no-op on the YouTube side.
    if fmt == "mp4":
        opts["format"] = ("bestvideo[ext=mp4]+bestaudio[ext=m4a]/"
                          "best[ext=mp4]/best[format_id!*=preview]")
        opts["merge_output_format"] = "mp4"
    else:
        opts["format"] = ("bestaudio[format_id!*=preview]/"
                          "best[format_id!*=preview]")
        if fmt == "keep":
            opts["format_sort"] = ["acodec", "asr"]
        elif fmt == "m4a":
            opts["format"] = ("bestaudio[ext=m4a]/"
                              "bestaudio[format_id!*=preview]/"
                              "best[format_id!*=preview]")
        else:
            # "best" (and the legacy label "0") map to yt-dlp quality 0, which
            # FFmpegExtractAudio turns into -q:a 0 = lame VBR V0, the
            # highest-quality MP3 preset; numeric values above 10 stay CBR
            # bitrates (-b:a Nk). Non-MP3 formats ignore the value entirely.
            pq = str(cfg["quality"]).strip().lower()
            opts["postprocessors"] = [
                {"key": "FFmpegExtractAudio",
                 "preferredcodec": fmt,
                 "preferredquality": ("0" if pq in ("best", "0") else pq) if fmt == "mp3" else "0"},
            ]
            if cfg["embed_meta"]:
                opts["postprocessors"].append({"key": "FFmpegMetadata", "add_metadata": True})
            if cfg["embed_cover"]:
                opts["writethumbnail"] = True
                opts["postprocessors"].append({"key": "EmbedThumbnail"})
    ck_file = str(cfg.get("cookie_file") or "").strip()
    if ck_file and os.path.isfile(ck_file):
        # An explicit cookies.txt wins over the browser dropdown when both are set.
        # The yt-dlp parameter is "cookiefile": "cookies" is not a valid key and
        # is silently ignored, which left every request unauthenticated.
        opts["cookiefile"] = ck_file
    elif cfg.get("cookies") == "zen":
        # Zen has no yt-dlp browser name: route to the Gecko extractor with
        # the profile root start() resolved into cfg["zen_profile"].
        zprof = str(cfg.get("zen_profile") or "").strip()
        if not zprof:
            raise RuntimeError("Zen profile folder not resolved — start a download "
                               "once so the Zen picker can locate it")
        opts["cookiesfrombrowser"] = ("firefox", zprof)
    elif cfg.get("cookies"):
        opts["cookiesfrombrowser"] = (cfg["cookies"],)
    # tv_embedded is the client that currently returns downloadable streams
    # for age-restricted videos (web/web_music are SABR-only there and hand
    # out no stream URLs; ios/android give storyboards only). yt-dlp walks
    # the list in order and falls back when a client is blocked.
    opts["extractor_args"] = {"youtube": {"player_client": [
        "tv_embedded", "web", "tv", "mweb"]}}
    # Lets the JS-challenge solver download its npm package instead of being
    # skipped; without this every signatureCipher format is dropped and only
    # storyboards survive extraction.
    opts["remote_components"] = ["ejs:npm"]
    # Post-download rename gate: on when ANY title-cleaning rule (other than
    # the censor repair, which runs in its own end-of-run pass) is enabled.
    # The censor toggle travels with opts so the worker honours it too.
    _cats = cfg.get("clean_cats") or _DEFAULT_CATS
    opts["clean_freedl"] = any(v for k, v in _cats.items() if k != "censor")
    opts["clean_censor"] = bool(_cats.get("censor", True))
    opts["yt_retry"] = bool(cfg.get("yt_retry", True))
    opts["throttle"] = bool(cfg.get("throttle", True))
    opts["rl_retry"] = bool(cfg.get("rl_retry", True))
    try:
        opts["throttle_min"] = float(cfg.get("throttle_min", THROTTLE_MIN))
        opts["throttle_max"] = float(cfg.get("throttle_max", THROTTLE_MAX))
    except (TypeError, ValueError):
        opts["throttle_min"] = THROTTLE_MIN
        opts["throttle_max"] = THROTTLE_MAX
    return opts


# --------------------------------------------------------------------------- #
#  run-scoped file tracking. A file is only ever "ours to clean" when this
#  run itself created it: the snapshot below is taken before the first
#  download and diffed against the folder afterwards. Anything already there
#  (and anything in subfolders — the download template is flat) is invisible
#  to every tidy-up pass, so foreign files can never be modified by accident.
# --------------------------------------------------------------------------- #
def snapshot_files(folder):
    """Absolute paths (normcased) of the files already sitting in `folder`
    when a download run starts. A missing folder gives an empty set — the
    run's files will all count as fresh."""
    out = set()
    try:
        for name in os.listdir(folder):
            p = os.path.join(folder, name)
            if os.path.isfile(p):
                out.add(os.path.normcase(os.path.abspath(p)))
    except OSError:
        pass
    return out


def fresh_files(before, folder):
    """Files in `folder` that were NOT in the pre-run `before` snapshot —
    i.e. files this very run created (downloads plus leftover thumbnails).
    Pre-existing files can never end up in this list."""
    out = []
    try:
        names = os.listdir(folder)
    except OSError:
        return out
    for name in names:
        p = os.path.join(folder, name)
        try:
            if not os.path.isfile(p):
                continue
            key = os.path.normcase(os.path.abspath(p))
        except OSError:
            continue
        if key not in before:
            out.append(p)
    return out


def redownloaded_files(before, folder, run_start):
    """Snapshot paths whose file on disk is NEWER than run start.

    A track deleted mid-run and re-downloaded ("Re-downloading (file was
    deleted)") keeps its pre-run snapshot key, so the plain fresh-diff never
    sees it and its tags stay untidied. An mtime past run start is the tell
    that this run put the current file there. Snapshot keys are normcase
    absolute paths, which isfile/getmtime accept directly.
    """
    out = []
    for key in before:
        try:
            if os.path.isfile(key) and os.path.getmtime(key) > run_start:
                out.append(key)
        except OSError:
            pass
    return out


DROP_PREFIXES = ("txxx:comment", "txxx:purl", "txxx:album", "comm")
DROP_KEYS = {"comment", "purl", "albumartist", "tpe2", "aart", "©cmt",
             "album", "talb", "©alb",
             # 2.2.76: Beatport bakes the store's provenance into every
             # served file — fileowner=track-<id>, track_url, label_url,
             # organization (label's twin), encoder/encoded_by=Beatport,
             # filetype. Pure provenance; no DJ library reads them. The
             # folder-wide Clean-free-dl scan reads this same set.
             "fileowner", "track_url", "label_url", "organization",
             "encoder", "encoded_by", "filetype",
             # 2.2.78: the bake's redundant date/key fields. Beatport
             # serves year, date, recording_date and release_time all at
             # once (year=2026, date=2026, recording_date=release_time=
             # 2026-05-15) plus initial_key in the store's own spelling;
             # tag_file never rewrites them on the GUI path (its meta
             # carries name/artists/mix_name/slug only), so the tidy is
             # the only place they can go. date stays as the single date;
             # key, bpm, label, genre, isrc, tracknumber survive.
             "recording_date", "release_time", "year", "initial_key",
             # 2.2.79: tracknumber. 2.2.78 kept it as a library field,
             # but on a store single it is the position in a release the
             # DJ never bought - always 1 in practice on solo downloads -
             # and no tag writer supplies its own (the GUI meta carries
             # name/artists/mix_name/slug only, the SC mp3's ID3 has no
             # TRCK frame, the PRO bake carries none), so the bake's
             # value is the only one that ever lands.
             "tracknumber"}
def tidy_tags(paths) -> int:
    """Remove library-irrelevant tags from the given files — which the caller
    must have scoped to the files the download run itself created (see
    fresh_files): album_artist (playlist creator), source-URL comment/purl
    frames, the playlist-title album tag, and (2.2.76) the Beatport-baked
    provenance set, which arrives on every store-served file, (2.2.78)
    the bake's redundant year/recording_date/release_time/initial_key
    fields and (2.2.79) its tracknumber. No album tag is ever written.
    Files outside `paths` are never
    opened. Returns files touched."""
    try:
        import mutagen
    except ImportError:
        return 0
    import time
    n = 0
    for path in paths:
        if os.path.splitext(path)[1].lower() not in AUDIO_EXTS:
            continue
        for attempt in (0, 1):
            # A save can silently no-op while the downloader's post-processor
            # still holds the file (observed on 2026-12-18: a YouTube-fallback
            # track landed seconds before the tidy pass and kept its URL
            # frames because the first save failed under a transient lock).
            # Retry once, then re-open the file and confirm the frames are
            # really gone before counting it as cleaned.
            try:
                f = mutagen.File(path)
                if f is None or f.tags is None:
                    break
                hit = [k for k in f.keys()
                       if k.lower() in DROP_KEYS or k.lower().startswith(DROP_PREFIXES)]
                if not hit:
                    break
                for k in hit:
                    del f[k]
                f.save()
                chk = mutagen.File(path)
                if chk is None or not any(k in chk.keys() for k in hit):
                    n += 1
                break
            except Exception:                              # noqa: BLE001
                if attempt == 0:
                    time.sleep(0.7)
                    continue
                break
    return n


# 2.2.80: artist-credit self-correction. The TPE1 a download carries comes
# from the source, not from us: SoundCloud writes its publisher-metadata
# credit verbatim (a label that uploaded its own roster gets the label's
# name there — "UNIT-13 INDUSTRIES" on a VIEZE ASBAK & KRUELTY rip, and on
# MOTHERFUCKER even the credit line itself was the label), and the YouTube
# DRM-retry lane writes the video's creator field verbatim ("Gearbox
# Digital, Dejection " on ANYONE — the label's channel credit, trailing
# space and all). The filename is the one place the real crew always
# survives: library names carry "Artist & Artist - Title". These rules
# rewrite the artist credit from the filename's artist list when the tag is
# provably wrong about it, and never otherwise:
#   - a label credited as the artist (keyword or known-name match) with a
#     real crew in the filename -> the filename crew replaces the credit;
#   - the tag names a strict subset of the filename's artists -> the
#     filename's full list fills in the missing collaborators;
#   - equal or disjoint sets -> untouched (disjoint covers the filename's
#     left side being a title — "NOT THE SAME - Shlomo x Junkie Kid" — and
#     the remix convention "Modjo - Lady ... (Remix)");
#   - no credit at all -> the filename's list is written.
# Catalog prefixes ("PRFDL039 - EMAC - ...") are dropped from the filename
# side so a catalogue number never becomes an "artist". A second pass is a
# no-op: after the write the sets are equal, so the rules stay silent.
# 2.2.81: dashless stems anchor on the title frame — when the stem ends
# with the title text ("Fraw GOT YOU A BASS" + TIT2 "GOT YOU A BASS"), the
# prefix before it becomes the artist side. The anchor only runs when the
# file carries an existing credit to correct; a credit-less dashless file
# stays put rather than writing a guessed prefix.
# 2.2.82: order normalization through siblings. The SC/YT lanes take the
# credit in the order the source wrote it (YT the channel's "A · B", SC the
# publisher-metadata order) while the BP lanes write the store row's order
# — same crew, different order: PAIN's mp3 copies disagreed with the FLACs
# next to them. A dash-carrying stem IS "Artists - Title" in store order,
# so same-folder siblings are a second opinion on the order: when a file's
# credit names exactly the same crew as every dash-carrying sibling whose
# title matches (same set, unanimous order, the file itself excluded), the
# credit is rewritten to that order. Siblings disagreeing, or none
# existing, cancels the vote — nothing is touched.
_LABEL_WORDS = ("records", "recordings", "digital", "industries",
                "music", "audio", "sound", "productions")
_LABEL_NAMES = {"gearbox digital", "unit-13 industries", "dirty workz",
                "acid reign", "techno autopsy", "altruism records",
                "pulse records", "technogasm"}
_CATALOG_RE = re.compile(r"^[A-Za-z]{2,8}\d{2,5}$")
# Dry-run diagnostics: (basename, old credit, new credit) per proposal.
ARTIST_FIX_PLAN = []


def _is_label_name(seg: str) -> bool:
    s = seg.strip()
    if s.casefold() in _LABEL_NAMES:
        return True
    padded = " " + s.casefold() + " "
    return any(w in padded for w in _LABEL_WORDS)


def _filename_artists(stem: str, title: str = "", anchor: bool = True):
    """Artist list from an "Artist - Title" stem: the artist side split on
    " - ", a spaced "&", " and ", a spaced x/X, feat./ft. and commas, with
    catalogue prefixes dropped. Without a " - " the left side could just as
    well be the title, so the stem falls back to the 2.2.81 title anchor:
    when it ends with the title frame's text, the prefix before it is the
    artist side ("Fraw GOT YOU A BASS" + TIT2 "GOT YOU A BASS"). `anchor`
    gates that fallback — fix_artist_tags only enables it when the file
    carries an existing credit to correct; guessing is what this whole
    pass avoids."""
    i = stem.rfind(" - ")
    if i > 0 and stem[i + 3:].strip():
        side = stem[:i]
    elif anchor and title:
        t_norm = re.sub(r"\s+", " ", title).strip()
        s_norm = re.sub(r"\s+", " ", stem).strip()
        if not t_norm or len(s_norm) <= len(t_norm) or \
                not s_norm.casefold().endswith(t_norm.casefold()):
            return None
        side = s_norm[:len(s_norm) - len(t_norm)].strip(" -")
    else:
        return None
    if not side:
        return None
    out = []
    for part in side.split(" - "):
        for tok in re.split(r",|\s+&\s+|\s+and\s+|\s+[xX]\s+|,?\s*(?:feat\.?|ft\.?)\s+",
                            part, flags=re.I):
            tok = re.sub(r"\s+", " ", tok).strip()
            if not tok or _CATALOG_RE.match(tok):
                continue
            if tok not in out:
                out.append(tok)
    return out[:8] or None


def _read_artist(f):
    """(kind, joined credit) for a mutagen file's artist frame, or None:
    TPE1 / ©art / Vorbis artist, values joined the same way each tag type
    stores them."""
    tn = type(f).__name__
    if tn == "MP3":
        cur = f.get("TPE1")
        if cur is None:
            return None
        return ("id3", ", ".join(str(x) for x in cur.text))
    if tn == "MP4":
        cur = f.get("©art")
        if cur is None:
            return None
        if isinstance(cur, (list, tuple)):
            cur = ", ".join(str(x) for x in cur)
        return ("mp4", str(cur))
    cur = f.get("artist")
    if cur is None:
        return None
    return ("vorbis", ", ".join(str(x) for x in cur))


def _read_title(f):
    """Title frame text for the 2.2.81 dashless-filename anchor: TIT2 /
    ©nam / Vorbis title, empty when absent."""
    tn = type(f).__name__
    if tn == "MP3":
        cur = f.get("TIT2")
        if cur is None or not cur.text:
            return ""
        return str(cur.text[0])
    if tn == "MP4":
        cur = f.get("©nam")
        if cur is None:
            return ""
        if isinstance(cur, (list, tuple)):
            cur = ", ".join(str(x) for x in cur)
        return str(cur)
    cur = f.get("title")
    if cur is None:
        return ""
    return ", ".join(str(x) for x in cur)


def _norm_title_side(text: str) -> str:
    """Match key for the 2.2.82 sibling vote: casefold, drop trailing
    bracketed suffixes — parenthetical AND bracketed, in any order (the
    PRO lane appends "[Beatport PRO]" after the mix name) — collapse
    whitespace."""
    t = text or ""
    t = re.sub(r"(?:\s*[\(\[][^\)\]]*[\)\]])+\s*$", "", t)
    return re.sub(r"\s+", " ", t).strip().casefold()


def _sibling_artist_orders(folder: str) -> list:
    """[(title key, artist list, path)] for every dash-carrying stem in
    `folder` — the 2.2.82 sibling vote. A BP-lane file is named
    "Artists - Title" from the same meta as its tags, so its stem carries
    the store's artist order; the vote consumer excludes the file itself
    and requires unanimity among the rest."""
    out = []
    try:
        names = os.listdir(folder)
    except OSError:
        return out
    for name in names:
        stem = os.path.splitext(name)[0]
        i = stem.rfind(" - ")
        if i <= 0:
            continue
        side, title = stem[:i], stem[i + 3:].strip()
        artists = [a.strip() for a in side.split(",") if a.strip()]
        key = _norm_title_side(title)
        if not artists or not title or not key:
            continue
        out.append((key, artists, os.path.join(folder, name)))
    return out


def _cmp_artist_lines(sc_artist, bp_artist):
    """(sc_line, bp_line) for the compare cards, 2.2.83: one canonical
    artist order on both sides. The Beatport credit leads when the two
    disagree — it is the order the files get written in — and every
    multi-name credit line is re-sorted into it. A line only sets the
    order when it names two or more artists and none of the names is a
    label name. No candidate -> both lines unchanged."""
    def segs_of(txt):
        return [s.strip() for s in (txt or "").split(",") if s.strip()]

    def multi(segs):
        return (len(segs) >= 2
                and not any(_is_label_name(s) for s in segs))

    sc_segs, bp_segs = segs_of(sc_artist), segs_of(bp_artist)
    order = None
    for segs in (bp_segs, sc_segs):           # the BP side leads
        if multi(segs):
            order = segs
            break
    if order is None:
        return (sc_artist or ""), (bp_artist or "")

    def into_order(segs):
        if len(segs) < 2:
            return ", ".join(segs)
        head = [s for s in order if s in segs]
        tail = [s for s in segs if s not in order]
        return ", ".join(head + tail)

    return into_order(sc_segs), into_order(bp_segs)


def fix_artist_tags(paths, dry: bool = False) -> int:
    """Correct the artist credit on the given files from the filename's
    artist list — the 2.2.80/2.2.82 rules above. Same scope contract as
    tidy_tags: the caller scopes to the files the run itself created.
    Returns files changed (or that would change under `dry`, with the
    proposals recorded in ARTIST_FIX_PLAN)."""
    try:
        import mutagen
    except ImportError:
        return 0
    import time
    n = 0
    folder_orders = {}
    for path in paths:
        if os.path.splitext(path)[1].lower() not in AUDIO_EXTS:
            continue
        try:
            f = mutagen.File(path)
            if f is None or f.tags is None:
                continue
            got = _read_artist(f)
            # 2.2.81: the title anchor only applies when there is an
            # existing credit to correct — with no credit the anchor's
            # prefix is too weak a source to write from.
            title = _read_title(f)
            stem = os.path.splitext(os.path.basename(path))[0]
            fn = _filename_artists(stem, title, anchor=bool(got))
            segs = [s.strip() for s in (got[1] if got else "").split(",")
                    if s.strip()]
            fn_rem = [a for a in fn if not _is_label_name(a)] if fn else []
            t1_lab = [s for s in segs if _is_label_name(s)]
            t1_rem = [s for s in segs if not _is_label_name(s)]
            new = None
            # 2.2.82: unanimous same-crew siblings with a matching title
            # carry the store order -> adopt it when it differs.
            if t1_rem:
                key = _norm_title_side(title)
                if key:
                    folder = os.path.dirname(os.path.abspath(path))
                    if folder not in folder_orders:
                        folder_orders[folder] = \
                            _sibling_artist_orders(folder)
                    mine = os.path.abspath(path)
                    cand = []
                    for sk, sv, sp in folder_orders[folder]:
                        if os.path.abspath(sp) == mine:
                            continue
                        if key != sk and not key.startswith(sk + " ") \
                                and not sk.startswith(key + " "):
                            continue
                        o_rem = [a for a in sv if not _is_label_name(a)]
                        if o_rem:
                            cand.append((o_rem,
                                         [a.casefold() for a in o_rem]))
                    uniq = {tuple(cf) for _, cf in cand}
                    if len(uniq) == 1:
                        o_rem, o_cf = cand[0]
                        t_cf = [s.casefold() for s in t1_rem]
                        if set(t_cf) == set(o_cf) and t_cf != o_cf:
                            new = list(o_rem)
            if new is None and not fn:
                continue
            if new is None:
                if fn_rem and (t1_lab or not t1_rem):
                    # A label credited as the artist (or nothing but
                    # labels), and the filename names a real crew -> the
                    # filename wins.
                    new = fn_rem
                elif fn_rem and t1_rem and \
                        {s.casefold() for s in t1_rem} < \
                        {a.casefold() for a in fn_rem}:
                    # The tag carries a strict subset of the filename's
                    # artists -> fill in the missing collaborators.
                    new = fn_rem
            if new is None:
                continue
            joined = ", ".join(new)
            if got and got[1].strip() == joined:
                continue
            if dry:
                ARTIST_FIX_PLAN.append((os.path.basename(path),
                                        got[1] if got else "", joined))
                n += 1
                continue
            tn = type(f).__name__
            enc = 3
            if tn == "MP3" and f.get("TPE1") is not None:
                enc = f["TPE1"].encoding
            for attempt in (0, 1):
                try:
                    if tn == "MP3":
                        import mutagen.id3 as i3
                        f["TPE1"] = i3.TPE1(encoding=enc, text=[joined])
                    elif tn == "MP4":
                        f["©art"] = joined
                    else:
                        f["artist"] = [joined]
                    f.save()
                    chk = mutagen.File(path)
                    chk_got = _read_artist(chk) if chk is not None else None
                    if chk_got and chk_got[1] == joined:
                        n += 1
                    break
                except Exception:                              # noqa: BLE001
                    if attempt == 0:
                        time.sleep(0.7)
                        continue
                    break
        except Exception:                                      # noqa: BLE001
            pass
    return n


IMG_EXTS = {".jpg", ".jpeg", ".png", ".webp"}


def remove_stray_images(paths, audio_stems) -> int:
    """Delete cover-image files yt-dlp left next to the audio in this run.

    EmbedThumbnailPP normally deletes the thumbnail file after embedding it,
    but an interrupted or skipped embed leaves the image on disk. Only images
    in `paths` (files this very run created) whose stem matches one of
    `audio_stems` (the audio files from the same run) are removed — a
    pre-existing image, or a fresh image not paired with a track downloaded
    this run, is never touched. Returns files removed."""
    removed = 0
    for path in paths:
        name = os.path.basename(path)
        if os.path.splitext(name)[1].lower() not in IMG_EXTS:
            continue
        stem = os.path.splitext(name)[0].casefold()
        if not stem or stem not in audio_stems:
            continue
        try:
            os.remove(path)
            removed += 1
        except OSError:
            pass
    return removed


def sc_oembed_title(url: str):
    """(title, author) of a SoundCloud track via the public oEmbed endpoint —
    works for DRM-protected tracks, which full extraction refuses. Never
    raises: ("", "") on any transport error (a dead permalink 404s oEmbed as
    easily as resolve)."""
    import json as _json
    import urllib.parse
    import urllib.request
    req = urllib.request.Request(
        "https://soundcloud.com/oembed?format=json&url="
        + urllib.parse.quote(url, safe=""),
        headers={"User-Agent": "Mozilla/5.0"})
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            data = _json.load(resp)
    except Exception:                                      # noqa: BLE001
        # ("", "") is the no-title signal every caller already handles:
        # sc_set_title falls to the slug, sc_track_meta hands the router's
        # no-title path an empty entry.
        return "", ""
    return (data.get("title") or "").strip(), (data.get("author_name") or "").strip()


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


def sc_set_title(url: str):
    """Best-effort display name of a SoundCloud set/playlist URL — the name a
    blank "Playlist name" field falls back to. oEmbed titles sets
    "<playlist> by <channel>", so that exact tail (when it matches the author)
    is stripped to leave the bare playlist name; the URL's last path segment
    (the set slug) is the fallback when oEmbed fails. Returns "" when neither
    works and never raises, so callers fall back to the generic "Playlist"."""
    title = ""
    try:
        t, author = sc_oembed_title(url)
        t = (t or "").strip()
        if t and author:
            tail = f" by {author}"
            if t.lower().endswith(tail.lower()) and len(t) > len(tail):
                t = t[: len(t) - len(tail)].strip()
        title = t
    except Exception:                                      # noqa: BLE001
        title = ""
    if not title:
        title = sc_set_slug(url)
    return title


_SC_CLIENT_ID = None


def sc_api_client_id():
    """SoundCloud's public web client_id, scraped from its JS assets the same
    way yt-dlp does (the api-v2 endpoints reject requests without it)."""
    global _SC_CLIENT_ID
    if _SC_CLIENT_ID:
        return _SC_CLIENT_ID
    import urllib.request

    def fetch(url):
        req = urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"})
        with urllib.request.urlopen(req, timeout=15) as r:
            return r.read().decode("utf-8", "replace")

    webpage = fetch("https://soundcloud.com/")
    for src in reversed(re.findall(r'<script[^>]+src="([^"]+)"', webpage)):
        try:
            script = fetch(src if src.startswith("http")
                           else "https://soundcloud.com" + src)
        except Exception:                                          # noqa: BLE001
            continue
        m = re.search(r'client_id\s*:\s*"([0-9a-zA-Z]{32})"', script)
        if m:
            _SC_CLIENT_ID = m.group(1)
            return _SC_CLIENT_ID
    raise RuntimeError("could not find SoundCloud client id")


def sc_invalidate_client_id():
    """Drop the cached client_id so the next call re-scrapes a fresh one.
    SoundCloud rotates it; a stale id makes api-v2 answer 401/403 for the
    whole session (and every track silently falls back to slow oEmbed)."""
    global _SC_CLIENT_ID
    _SC_CLIENT_ID = None


# 2.2.74: url -> {"artist", "isrc"} from the last api-v2 answer, for
# router_entry_for to carry the isrc onto the entry (gate() reads it).
# 2.2.75: also the resolved id - the compare strip's cover slot keys on
# it, and a DRM paste's entry is born id-less.
_SC_PM = {}


def sc_track_meta(url: str):
    """(title, author, duration_seconds, artist) for a SoundCloud track —
    works for DRM-protected tracks. Handles soundcloud.com URLs and the
    api-v2 track URLs that flat playlist entries contain (public API).
    Web URLs go through /resolve, not oEmbed: resolve answers the full
    track object - id, duration, publisher_metadata - for DRM tracks too,
    none of which oEmbed carries (observed 2026-12-29 on a DRM paste:
    title "TAKE AWAY THE PAIN by Bounce & Bass", duration None, artist
    ""). oEmbed stays as the fallback when resolve misses. `artist` is
    the publisher_metadata credit line — the real artists, e.g. "Anderex,
    Toxic Machinery" — which is often nothing like the uploader's username
    ("Gearbox Digital"); "" when the API didn't provide one. The credit
    line, the isrc, the track id and the upload year also land in
    _SC_PM (keyed by url) for router_entry_for."""
    import json as _json
    import urllib.error
    import urllib.parse
    import urllib.request

    m = re.search(r"api-v2\.soundcloud\.com/tracks/(\d+)", url)
    if m:
        target = f"https://api-v2.soundcloud.com/tracks/{m.group(1)}"
    else:
        target = ("https://api-v2.soundcloud.com/resolve?url="
                  + urllib.parse.quote(url, safe=""))

    def _fetch(client_id):
        # the resolve target already carries ?url=... — a second "?" would
        # swallow the client_id into the url value and resolve would miss
        sep = "&" if "?" in target else "?"
        req = urllib.request.Request(
            f"{target}{sep}client_id={client_id}",
            headers={"User-Agent": "Mozilla/5.0"})
        with urllib.request.urlopen(req, timeout=10) as r:
            return _json.load(r)

    d = None
    try:
        d = _fetch(sc_api_client_id())
    except urllib.error.HTTPError as exc:
        if exc.code in (401, 403):
            # Stale cached client_id (SoundCloud rotated it): clear it and
            # retry once with a freshly scraped one.
            sc_invalidate_client_id()
            try:
                d = _fetch(sc_api_client_id())
            except Exception:                                  # noqa: BLE001
                d = None
    except Exception:                                          # noqa: BLE001
        d = None
    if not d or not d.get("title"):
        # resolve miss (dead/private/odd URL) -> the old oEmbed path
        title, author = sc_oembed_title(url)
        return title, author, None, ""
    pm = d.get("publisher_metadata") or {}
    artist = ((pm.get("artist")) or "").strip()
    # 2.2.83: the upload year rides with the stash - the compare card's
    # author/year line reads it off the entry (published_at is the
    # track's own publish date; release_date/created_at as fallbacks)
    pub = (d.get("published_at") or d.get("release_date")
           or d.get("created_at") or "")
    year = pub[:4] if pub[:4].isdigit() else ""
    _SC_PM[url] = {"id": d.get("id"), "artist": artist,
                   "isrc": (pm.get("isrc") or "").strip(),
                   "year": year}
    dur = d.get("duration")
    author = ((d.get("user") or {}).get("username") or "").strip()
    return ((d.get("title") or "").strip(), author,
            dur / 1000 if dur else None, artist)


def sc_permalink(track_id):
    """Human URL for an api-v2 track id (the compare strip's Open button —
    flat playlist entries carry the api URL, which only answers in JSON);
    None when the public API doesn't answer. Same 401/403 client_id retry
    as sc_track_meta above."""
    import json as _json
    import urllib.error
    import urllib.request

    def _fetch(client_id):
        req = urllib.request.Request(
            f"https://api-v2.soundcloud.com/tracks/{track_id}"
            f"?client_id={client_id}",
            headers={"User-Agent": "Mozilla/5.0"})
        with urllib.request.urlopen(req, timeout=10) as r:
            return _json.load(r)

    try:
        d = _fetch(sc_api_client_id())
    except urllib.error.HTTPError as exc:
        if exc.code not in (401, 403):
            return None
        sc_invalidate_client_id()
        try:
            d = _fetch(sc_api_client_id())
        except Exception:                                      # noqa: BLE001
            return None
    except Exception:                                          # noqa: BLE001
        return None
    return (d.get("permalink_url") or "").strip() or None


def sc_track_artwork(track_id, size=300):
    """Square cover URL (the tWxH jpg variant) for an api-v2 track id, None
    when the track carries no artwork or the API doesn't answer. DRM tracks
    answer here too (yt-dlp refuses them). Same 401/403 client_id retry as
    sc_track_meta above."""
    import json as _json
    import urllib.error
    import urllib.request

    def _fetch(client_id):
        req = urllib.request.Request(
            f"https://api-v2.soundcloud.com/tracks/{track_id}"
            f"?client_id={client_id}",
            headers={"User-Agent": "Mozilla/5.0"})
        with urllib.request.urlopen(req, timeout=10) as r:
            return _json.load(r)

    try:
        d = _fetch(sc_api_client_id())
    except urllib.error.HTTPError as exc:
        if exc.code not in (401, 403):
            return None
        sc_invalidate_client_id()
        try:
            d = _fetch(sc_api_client_id())
        except Exception:                                      # noqa: BLE001
            return None
    except Exception:                                          # noqa: BLE001
        return None
    art = (d.get("artwork_url") or "").strip()
    if not art:
        return None
    return art.replace("-large.jpg", "-t%d x%d.jpg" % (size, size)).replace(
        " ", "")


def bp_track_slug(text):
    """Beatport URL slug from a track title (+ mix name)."""
    s = re.sub(r"[^a-z0-9]+", "-", (text or "").lower()).strip("-")
    return s or "track"


def plan_fmt_dur(s):
    """Seconds → m:ss for the compare strip ('?' when unparseable)."""
    try:
        s = int(round(float(s)))
    except (TypeError, ValueError):
        return "?"
    return "%d:%02d" % (s // 60, s % 60)


def sc_entry_meta(entry):
    """(title, author, duration_seconds, artist) for a flat playlist entry —
    title None when it can't be resolved.

    SoundCloud's api-v2 track endpoint first (keyed by the entry's numeric
    track id): it is the reliable source — some tracks' oEmbed answers are
    permanently 403-blocked, which once made the skip check fall through
    (no title => never matches a file) and re-download an archived track on
    every single run. oEmbed on the entry URL is the fallback for entries
    without a numeric id; oEmbed carries no duration, so entries resolved
    that way keep dur=None and the on-disk check falls back to name-only
    matching, exactly as before.

    `artist` is the publisher_metadata credit line — the real act (e.g.
    "Toxic Machinery"), which is often nothing like the uploader's username;
    "" when the API didn't provide one (oEmbed never does). The router feeds
    it into the Beatport query + artist gate: without it, playlist entries
    search title-only and a bare "Glow" matches whoever BP likes (the
    2026-12-27 false-STRONG run)."""
    eid = entry.get("id")
    url = entry.get("url") or ""
    if eid is not None and str(eid).isdigit():
        try:
            t, a, dur, ar = sc_track_meta(
                f"https://api-v2.soundcloud.com/tracks/{eid}")
            if t.strip():
                return t.strip(), a, dur, ar
        except Exception:                                      # noqa: BLE001
            pass
    if "soundcloud.com" in url:
        try:
            t, a, dur, ar = sc_track_meta(url)
            if t.strip():
                return t.strip(), a, dur, ar
        except Exception:                                      # noqa: BLE001
            pass
    return None, "", None, ""


def _norm_title(t):
    # Same accent/lookalike folding as _identity_tokens below (NFKD + strip
    # combining marks + casefold + the hand-mapped lookalikes), so "Tiësto"
    # and "Tiesto", "KØTZ" and "KOTZ" normalise identically wherever titles,
    # artists and channels are compared. _identity_tokens just re-folds.
    t = unicodedata.normalize("NFKC", t or "")
    t = unicodedata.normalize("NFKD", t)
    t = "".join(c for c in t if not unicodedata.combining(c))
    t = t.casefold().translate(_IDENTITY_TRANSLATE)
    return re.sub(r"[^a-z0-9 ]+", " ", t)


# Accent/lookalike folding for same-song title comparison: SC and YouTube
# copies of one track spell names differently ("Härtere" vs "Hartere",
# "KØTZ" vs "KOTZ", "Shlømo" vs "Shlomo"), and NFKD alone does not decompose
# ø/æ/đ/ł/þ, so the ones hard-techno titles actually use are mapped by hand.
_IDENTITY_TRANSLATE = str.maketrans({
    "ø": "o", "æ": "ae", "œ": "oe", "đ": "d", "ð": "d", "ł": "l",
    "þ": "th", "ß": "ss", "ı": "i", "ĸ": "k", "ŀ": "l", "ſ": "s",
    # Polish/Scandinavian diacritics NFKD leaves intact (hard-techno acts
    # use them in credits: "BØĘRY X SOSEVN"):
    "ą": "a", "ć": "c", "ę": "e", "ń": "n", "ś": "s", "ź": "z", "ż": "z",
    # Leet stand-ins for letters in title art: "$" for S ("GO$PEL" ≡
    # "GOSPEL" — the 2026-12-20 duplicate pair). The turned-A pair covers
    # "VERBRⱯUCHT" ≡ "VERBRAUCHT": casefold() turns U+2C6F into U+0250
    # BEFORE the translate runs, so the small turned-A is the key that
    # matters (the capital is kept in case a caller translates first).
    # Folding only — names on disk never change.
    "$": "s", "ɐ": "a", "Ɐ": "a",
    # Digits standing in for letters in stylised names: the official uploads
    # of "The Colour Of The Harder Styles (LAZARUS Remix)" spell the act
    # "L4ZARUS" while the SC playlist entry does not, so without this fold the
    # two sides never compare equal. 2/6/9 have no common leet letter and stay
    # digits. Folding only — titles never change.
    "4": "a", "0": "o", "1": "i", "3": "e", "5": "s", "7": "t", "8": "b",
})


def _identity_tokens(t):
    """Comparable token set for one side of a same-song title check: junk
    suffixes and free-download promos stripped, confident censored words
    restored, trailing 'by Artist' tails removed, accents folded, everything
    else punctuation->space."""
    t = clean_yt_title(t or "")
    t = clean_freedl_title(t)
    t = _drop_edit_only_groups(t)
    t = _uncensor_fold(t)
    t = re.sub(r"(?i)\s+by\s+[^\s].*$", "", t).strip()
    t = unicodedata.normalize("NFKD", t)
    t = "".join(c for c in t if not unicodedata.combining(c))
    t = t.casefold().translate(_IDENTITY_TRANSLATE)
    return set(_norm_title(t).split())


def _same_song(sc_title, yt_title, artist_context=""):
    """True when a YouTube candidate is the same recording as the SoundCloud
    entry rather than a different remix/edit sharing its name. Equal token
    sets (junk/promos/diacritics folded) always pass; a proper subset passes
    too when the shorter side still carries >= 2 tokens, so less-specific
    uploads ("Song", "Song (Extended Mix)") still match while credit-swapped
    ones ("(Vieze Asbak Remix)" vs "(DJ Snake Remix)") never do — score alone
    let that pair through at 77% and downloaded the wrong song (2026-12-18).

    Single-word SoundCloud titles ("TECHNO") can never clear the >= 2-token
    subset floor — every real upload carries more words ("Holy Priest &
    Vieze Asbak - TECHNO (Official Music Video)") — so the gate structurally
    blocked exactly the tracks that most need the fallback (2026-12-20).
    When the SC title is one token and an artist credit line is given, the
    gate instead demands that every credit token (connectors stripped) plus
    the title word all appear in the candidate's title: the credit names the
    actual artists, so an upload carrying all of them plus the title word is
    the same song even though the bare title alone proves nothing."""
    want = _identity_tokens(sc_title)
    cand = _identity_tokens(yt_title)
    if not want or not cand:
        return False
    if cand == want:
        return True
    if len(want) == 1 and artist_context:
        atoks = {t for t in _norm_title(artist_context).split()
                 if t not in AUTHOR_STOPWORDS}
        if atoks and atoks <= cand and want <= cand:
            return True
    # A named edit group on the SC side ("(L4ZARUS Remix)", "(Defqon Anthem
    # 2006)") must be represented on the candidate side when the candidate is
    # the LESS specific one — the bare original is not the remix. Only fires
    # when cand <= want, so an upload carrying the group (even with extra
    # junk) is unaffected, and groups naming no edit (label/live tags) never
    # gate. Without this the bare 2006 original matched the LAZARUS Remix
    # entry at ~90% and got downloaded instead of the actual remix.
    if cand <= want:
        groups = _named_remix_groups(sc_title)
        if groups and not any(g & cand for g in groups):
            return False
    short, long = (want, cand) if len(want) <= len(cand) else (cand, want)
    return len(short) >= 2 and short <= long


# Connectors in artist credit lines carry no search signal: "TNT, Darren
# Styles and Technoboy" vs a YouTube title "TNT & Darren Styles - Hard Beat"
# must still count as a full author match.
AUTHOR_STOPWORDS = frozenset(
    {"and", "ft", "feat", "the", "with", "presents", "x", "vs"})

# Bracketed groups that only name an edit type ("(Extended Mix)",
# "[Radio Edit]") carry no identity: two edits of one song must still
# compare equal in the same-song gate. A group naming actual people
# ("(Vieze Asbak Remix)") is NOT such a group — it keeps distinguishing
# one remix from another.
EDIT_WORDS = frozenset({
    "extended", "original", "radio", "club", "vocal", "instrumental",
    "mix", "edit", "version", "remix", "cut", "and", "the", "of", "a"})
_EDIT_GROUP = re.compile(r"[\[(]([^\])]*)[\])]")


def _drop_edit_only_groups(t):
    """Remove bracketed groups whose words are all edit vocabulary."""
    def rep(m):
        toks = _norm_title(m.group(1)).split()
        return " " if toks and all(w in EDIT_WORDS for w in toks) else m.group(0)
    return _EDIT_GROUP.sub(rep, t)


# Words that name a specific edit/version of a track. A bracketed group that
# carries one of these AND a distinguishing name ("(L4ZARUS Remix)",
# "(Defqon Anthem 2006)") is a NAMED edit: the bare original is a different
# recording and must not stand in for it. Groups with none of these words are
# label tags ("[No War Records]") or performance tags ("(Live At Studio)")
# and never gate.
FAMILY = frozenset({"remix", "rmx", "edit", "version", "mix", "rework",
                    "bootleg", "remaster", "remastered", "vip", "dub",
                    "anthem"})


def _named_remix_groups(t):
    """Identity tokens of each bracketed group in t that names an actual
    edit/remix — has a FAMILY word plus a distinguishing name — with the edit
    vocabulary stripped. Edit-only groups ("(Extended Mix)") and tag-only
    groups ("[No War Records]") contribute nothing."""
    out = []
    for m in _EDIT_GROUP.finditer(clean_freedl_title(t or "")):
        toks = set(_norm_title(m.group(1)).split())
        if not toks or all(w in EDIT_WORDS for w in toks):
            continue
        if toks & FAMILY:
            out.append(toks - EDIT_WORDS)
    return out


# Credit lines name several acts ("Anderex, Toxic Machinery"); the artist's
# own channel usually carries just one name. Split the line into per-act
# aliases so a channel named after any single act counts as the artist's.
_ARTIST_SPLIT = re.compile(
    r"[,;]|&|\b(?:and|ft|feat|featuring|with|vs|presents)\b", re.I)


def _artist_aliases(credit):
    """Token set for each act named in a credit line."""
    out = []
    for part in _ARTIST_SPLIT.split(credit or ""):
        toks = [t for t in _norm_title(part).split() if t not in AUTHOR_STOPWORDS]
        if toks:
            out.append(set(toks))
    return out


def _tokens_in(tokens, where):
    """True when every token appears in `where` — whole token or inside a
    run-together token of 3+ chars ("jujuvierundvierzig" credits "juju")."""
    if not tokens:
        return False
    for t in tokens:
        if t in where:
            continue
        if any(len(t) >= 3 and t in h for h in where):
            continue
        return False
    return True


def _credit_in(tokens, aliases, where):
    """'full' when the whole credit or one whole act alias sits in `where`,
    'partial' when at least half of the credit tokens (2+) sit in it, else
    ''."""
    if not tokens:
        return ""
    if _tokens_in(set(tokens), where) or any(_tokens_in(a, where) for a in aliases):
        return "full"
    present = sum(1 for t in tokens if t in where
                  or any(len(t) >= 3 and t in h for h in where))
    if present >= 2 and present / len(tokens) >= 0.5:
        return "partial"
    return ""


def _is_own_channel(channel, author, artist):
    """True when `channel` is the SC uploader account or an act named in the
    publisher credit line. Shared by the scorer's own-channel bonus and the
    retry's early-break check so both agree on who "owns" a channel."""
    ch_set = set(_norm_title(channel or "").split())
    if not ch_set:
        return False
    au_set = {t for t in _norm_title(author).split()
              if t not in AUTHOR_STOPWORDS}
    if au_set and (au_set <= ch_set or ch_set <= au_set):
        return True
    return any(_tokens_in(a, ch_set) for a in _artist_aliases(artist or author))


# Version words that name an edit type. When the SoundCloud title asks for
# one ("Extended Remix") but the best YouTube match carries a different one
# ("Remix"), the download is a DIFFERENT edit — the log says so instead of
# pretending the versions are identical (the SINNER "Extended Remix" ->
# "Remix" surprise of 2026-12-20).
VERSION_QUALIFIERS = frozenset({
    "extended", "radio", "club", "vocal", "instrumental", "original",
    "alternate", "bonus",
})


def _missing_version_qualifier(sc_title, yt_title):
    """Edit words the SC title asks for that the YouTube title lacks — ""
    when the winner carries the same version, or none was ever asked for."""
    want = {t for t in _norm_title(sc_title).split() if t in VERSION_QUALIFIERS}
    have = {t for t in _norm_title(yt_title).split() if t in VERSION_QUALIFIERS}
    return ", ".join(sorted(want - have))


def yt_match_candidate(sc_title, author, artist, candidates, sc_dur=None):
    """Best YouTube search candidate for a SoundCloud title.
    Returns (candidate_or_None, score, ranked). Score = 0.55*title-coverage +
    0.25*title-precision, then author signals: +0.25 when the channel is the
    artist's own (an act named in the credit line, or the SC uploader account
    — labels upload under their own name while the artist uploads under
    theirs), +0.10 more when the channel is exactly one act's name (the
    act's personal channel, over "X - Topic" derivatives — Topic auto-uploads
    get only +0.10, never the personal-channel pair), +0.10 when the channel
    is exactly the SC uploader account, +0.20/+0.15 when
    the full credit appears in the channel/title, +0.10 for a strong partial
    credit, *0.6 when the artist is known but essentially absent (soft gate
    against wrong-artist uploads — waived when the candidate is the same
    recording: identical title tokens and duration within 3 s, which is how
    distributor 'Topic' uploads of the full-length audio look), +0.05 when
    the duration matches the SoundCloud original within 5 s (the right edit).
    Candidates whose duration differs from the SoundCloud original by more
    than 45 s are rejected (teasers, livesets, wrong edit) — unless the
    candidate is on an artist/uploader channel, where a different-length
    upload is still the same song in another edit; those get *0.9 instead of
    rejection. Equal scores order by the uploader's own channel first, then
    by the longer edit. `ranked` is the full score-sorted list of (score,
    entry, title, channel): the caller falls through it until a candidate
    actually downloads, and logs the top few when nothing passes."""
    # Edit qualifiers fold on BOTH sides — this want list and the candidate
    # tokens below — so the same-recording override can fire when only one
    # side of the pair carries "(Extended Mix)"-style suffixes.
    want = _norm_title(_drop_edit_only_groups(clean_freedl_title(sc_title))).split()
    want_set = set(want)
    au_set = set(_norm_title(author).split())
    # Publisher credit line first (the real artists); SC username as fallback.
    atoks = [t for t in _norm_title(artist or author).split()
             if t not in AUTHOR_STOPWORDS]
    aliases = _artist_aliases(artist or author)
    au_stripped = {t for t in au_set if t not in AUTHOR_STOPWORDS}
    best, best_score = None, 0.0
    best_key = None
    ranked = []
    for c in candidates or []:
        cd = c.get("duration")
        ch_toks = _norm_title(c.get("channel") or c.get("uploader") or "").split()
        ch_set = set(ch_toks)
        # Own channel: the SC uploader account, or any act named in the
        # artist credit line — labels upload under their own name while the
        # artist uploads under theirs ("Gearbox Digital" vs "Anderex"), and
        # both are author signals; the credit line is what knows the artists
        # when the uploader is a label.
        own_channel = _is_own_channel(c.get("channel") or c.get("uploader") or "",
                                      author, artist)
        artist_channel = any(_tokens_in(a, ch_set) for a in aliases)
        # "X - Topic" is a distributor's auto-upload of an artist channel:
        # artist-adjacent but NOT a personal upload. It must not out-rank the
        # act's own channel on title precision alone — "N4C - Topic / Like
        # This" tied the personal uploads at 100% and won the duration
        # tie-break (the N4C/YuB "Like This" miss of 2026-12-19).
        derivative = "topic" in ch_set
        uploader_exact = bool(au_stripped) and ch_set == au_stripped
        if sc_dur and cd and abs(cd - sc_dur) > 45 and not own_channel:
            continue
        # Edit suffixes ("(Extended Mix)", "[Radio Edit]") name an edit, not
        # the song: fold them out of the title tokens so a credited upload
        # and its bare twin score on the same footing (the same-song gate
        # folds them the same way).
        toks = _norm_title(_drop_edit_only_groups(clean_yt_title(c.get("title")))).split()
        if not toks or not want:
            continue
        # Same-recording override: identical title tokens AND within 3 s of
        # the SoundCloud duration is the same master — e.g. a distributor's
        # auto-generated "Release - Topic" upload that credits no artist in
        # the title. Without this the wrong-artist penalty below buries the
        # full-length official audio in favour of a shortened video edit.
        same_rec = bool(want_set) and set(toks) == want_set and \
            bool(sc_dur and cd and abs(cd - sc_dur) <= 3)
        inter = len(want_set & set(toks))
        score = 0.55 * (inter / len(want)) + 0.25 * (inter / len(toks))
        if sc_dur and cd and abs(cd - sc_dur) <= 5:
            score += 0.05       # same-length upload: the right edit
        hay = set(toks + ch_toks)
        if own_channel:
            # Artist's own channel: strongest author signal. A channel that
            # IS one act's name (bare "Anderex", not "Anderex - Topic") is
            # the act's personal channel and ranks above derivative names.
            if derivative:
                score += 0.10   # "X - Topic" auto-upload: adjacent, not personal
            else:
                score += 0.25 if artist_channel else 0.20
                if artist_channel and any(ch_set == a for a in aliases):
                    score += 0.10
            if uploader_exact:
                # The SC uploader account's own YouTube channel ("N4C" on
                # SoundCloud, "N4C" on YouTube): the source account itself
                # published the upload — outranks same-scored peers on
                # another act's channel (the N4C/YuB "Like This" case).
                score += 0.10
            if sc_dur and cd and abs(cd - sc_dur) > 45:
                score *= 0.9    # …but a wildly different length is suspect
        elif not same_rec:
            # Channel credit (who uploaded) outranks title credit (who is
            # named): a full credit in the channel is the act's own upload,
            # a full credit only in the title is someone crediting them.
            # Channel names are often run together ("jujuvierundvierzig" for
            # "Juju Music SC"), so token-inside-token counting applies.
            chan = _credit_in(atoks, aliases, ch_set)
            anyw = _credit_in(atoks, aliases, hay)
            if anyw == "full":
                score += 0.20 if chan == "full" else 0.15
            elif anyw == "partial":
                score += 0.10   # upload credits a subset of the artists
            else:
                score *= 0.6    # soft gate against wrong-artist uploads
        score = min(score, 1.0)
        ranked.append((score, c, c.get("title") or "?",
                       c.get("channel") or c.get("uploader") or "?"))
        # Equal scores tie-break toward the SC uploader's own channel first
        # (the source account itself published that upload), then toward the
        # fuller edit: an artist channel hosting both a radio edit and the
        # extended mix should yield the extended one (the capped score alone
        # cannot tell them apart).
        key = (score, 1 if uploader_exact else 0, cd or 0)
        if best_key is None or key > best_key:
            best, best_score, best_key = c, score, key
    def _ux(entry):
        cs = set(_norm_title(entry.get("channel") or entry.get("uploader")
                             or "").split())
        return 1 if (au_stripped and cs == au_stripped) else 0
    ranked.sort(key=lambda r: (-r[0], -_ux(r[1]),
                               -(r[1].get("duration") or 0)))
    return best, best_score, ranked


def recheck_localized_titles(merged, q, author, artist, sc_dur, log=None):
    """Patch search entries whose channel is the artist's own but whose
    SEARCH title shares no token with the SC title. YouTube localizes
    search-result titles per audience language while the video page keeps
    the original: KUKO's official upload came back as "JUST BECAUSE OF YOU
    | OFFICIAL VISUALIZER ..." in every search while its page title said
    "NUR WEGEN DIR" — zero shared tokens, so the same-song gate rejected
    the artist's own upload and a third-party re-upload won (2026-12-20).
    Fetches the real page title for such candidates — at most three per
    track, closest to the SC duration first — and replaces the entry's
    title when the page differs; the caller re-scores afterwards. Returns
    how many entries were patched. A failed fetch leaves the entry's
    search title standing in, so nothing here can break the retry."""
    want = set(_norm_title(q).split())
    if not want or not merged:
        return 0
    cands = []
    for e in merged:
        if not (e or {}).get("id"):
            continue
        if not _is_own_channel(e.get("channel") or e.get("uploader") or "",
                               author, artist):
            continue
        toks = set(_norm_title(_drop_edit_only_groups(
            clean_yt_title(e.get("title")))).split())
        if not toks or (want & toks):
            continue
        cd = e.get("duration")
        if sc_dur and cd and abs(cd - sc_dur) > 45:
            continue
        gap = abs(cd - sc_dur) if (cd and sc_dur) else 0
        cands.append((gap, e))
    if not cands:
        return 0
    cands.sort(key=lambda p: p[0])
    import yt_dlp
    patched = 0
    with yt_dlp.YoutubeDL({"quiet": True, "no_warnings": True,
                           "ignoreconfig": True}) as ydl:
        for _gap, e in cands[:3]:
            watch = e.get("webpage_url") or (
                "https://www.youtube.com/watch?v=" + str(e.get("id")))
            try:
                info = ydl.extract_info(watch, download=False,
                                        process=False)
            except Exception:                                      # noqa: BLE001
                continue
            new_t = (info or {}).get("title")
            if new_t and new_t != (e.get("title") or ""):
                e["title"] = new_t
                patched += 1
                if log:
                    log(f"Search title localized; video page says: “{new_t}”")
    return patched


# Free-download promo vocabulary for the cleaner. FREEDL_PROMO is the
# content test for wrapped markers: any bracket pair holding one of these
# phrases gets rewritten (leftover kept, e.g. "[FREE DL 06]" -> "[06]") or
# dropped entirely when nothing is left ("{FREE DOWNLOAD}", "＂FREE
# DOWNLOAD＂", "*CLICK BUY FOR FREE DOWNLOAD*", "(Limited Free Download)").
# FREEDL_BARE strips the same phrases outside wrappers plus one separator on
# either side ("# FREE DOWNLOAD", "I FREE DL", "~ free dl"). A bare
# "(Limited)" with no promo words is never touched.
FREEDL_PROMO = re.compile(
    r"limited[\s._\-]+(?:edition[\s._\-]+)?free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)"
    r"|free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)"
    r"|click[\s._\-]*buy(?:[\s._\-]*for)?"
    r"|download(?![a-z0-9])", re.I)
FREEDL_BARE = re.compile(
    r"\s*(?:[|/~#>:\-–—⧸]\s*)?"
    r"(?:limited[\s._\-]+(?:edition[\s._\-]+)?free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)"
    r"|free[\s._\-]*(?:wav[\s._\-]*)?(?:dl|d/l|download|dload)"
    r"|click[\s._\-]*buy(?:[\s._\-]*for)?)"
    r"(?![a-z0-9])\s*(?:[|/~#>:\-–—⧸]\s*)?", re.I)
FREEDL_LONE_FREE = re.compile(r"([\]\)\}])\s+free\s*$", re.I)
FREEDL_DANGLING_I = re.compile(r"([\]\)\}])\s+I\s*$")
FREEDL_LEFTOVER = re.compile(r"\bfree\b|\bfreedl\b|\bdl\b|\bd/l\b|\bdownload\b", re.I)
FREEDL_EDGE_TRIM = re.compile(r"^[\s|/~#>:,\-–—⧸]+|[\s|/~#>:,\-–—⧸]+$")
FREEDL_SPACES = re.compile(r"\s{2,}")
FREEDL_SOURCE_CREDIT = re.compile(r"^\s*fullclip\s*[-–—:]\s*", re.I)
# Leading "PREMIERE" label prefix that labels/uploaders put on premiere
# tracks: "PREMIERE - ", "PREMIERE I ", "Premiere： ", "Premiere: ",
# "[PREMIERE] " and the bare "Premiere Artist - ..." form. It is a label
# tag, not part of the artist or title — SoundCloud's "Premiere: Nancy -
# El Ritmo (Edit)" by Techno Wereld used to land as "Premiere Nancy - El
# Ritmo (Edit)". The bare form is only stripped when the rest still reads
# "Artist - Title", so titles merely starting with the word "Premiere"
# (e.g. "Premier Dance ...") are left alone. NFKC runs before this, so the
# fullwidth ： and ｜ forms have already folded to : and |.
FREEDL_PREMIERE = re.compile(
    r"^\s*(?:\[\s*PREMIERE\s*\]\s*|PREMIERE\s*(?:[-–—|｜:：]\s*|I\s+))", re.I)
FREEDL_PREMIERE_BARE = re.compile(r"^\s*PREMIERE\s+", re.I)
# Wrapper characters the pair scanner understands (post-NFKC; fullwidth
# forms fold to these already). Pairs whose content holds no promo phrase
# are copied through untouched, so real titles like "(Limited )" or
# "( Juliën Moureau Schranz Edit )" are never re-spaced.
FREEDL_PAIRS = {"[": "]", "(": ")", "{": "}", "*": "*", '"': '"',
                "'": "'", "<": ">"}
FREEDL_ILLEGAL = set('<>:"/\\|?*')

# Trailing junk YouTube uploads carry; stripped from retry copies so the
# library keeps SoundCloud-style clean names.
YT_JUNK = re.compile(
    r"\s*[\[(]\s*(?:official(?:\s+(?:music|hardstyle))?\s+(?:video|audio|audio\s+track|visuali[sz]er)"
    r"|music\s+video|lyric(?:s)?\s+video|lyrics|visuali[sz]er|official"
    r"|hd|hq|4k|remastered(?:\s*\d{4})?)\s*[\])]\s*$",
    re.I)

AUDIO_EXTS = {".mp3", ".m4a", ".mp4", ".flac", ".ogg", ".opus", ".wav", ".webm", ".mkv"}
# Redo-as-FLAC scan set: the formats a playlist folder can hold from the
# Beatport/SoundCloud/YouTube paths. Container/video extensions (.mp4/.webm/
# .mkv) are excluded — the redo scan only ever matches audio files.
REDO_EXTS = {".mp3", ".m4a", ".flac", ".wav", ".ogg", ".opus", ".aac"}


def clean_yt_title(title: str) -> str:
    """Strip trailing '(Official Video)'-style junk from a YouTube title.
    Returns the original when nothing matches."""
    t = (title or "").strip()
    while True:
        new = YT_JUNK.sub("", t).strip()
        if new == t:
            return t or (title or "").strip()
        t = new


def _strip_premiere_prefix(t: str):
    """Strip a leading PREMIERE label prefix from an NFKC-normalized title.
    Returns (title, changed). The bare "Premiere " form is only stripped
    when the rest still contains " - " (Artist - Title), so names merely
    starting with that word are untouched."""
    t2 = FREEDL_PREMIERE.sub("", t)
    if t2 == t:
        t3 = FREEDL_PREMIERE_BARE.sub("", t)
        if t3 != t and " - " in t3:
            t2 = t3
    if t2 != t and t2.strip():
        return t2, True
    return t, False


def strip_premiere_label(title: str) -> str:
    """Strip only a leading PREMIERE label prefix ("PREMIERE - ",
    "Premiere： ", "[PREMIERE] ", bare "Premiere " before "Artist - Title").
    Returns the original title when there is no such prefix. Used by the
    free-dl cleaner and by the one-off library cleanup."""
    orig = (title or "").strip()
    t, changed = _strip_premiere_prefix(unicodedata.normalize("NFKC", orig))
    if changed:
        return t.strip() or orig
    return orig


# --- per-rule cleaning toggles ---------------------------------------------
# Which cleaning rules run on future downloads. Mirrors clean_core's
# CATEGORIES; the GUI checkboxes and yt-dlp-gui-config.json drive this dict.
# 2.2.13: a new user starts with NO cleansing at all — every rule off, names
# exactly as downloaded. Saved configs keep their stored clean_cats (before
# this the four always-on rules were freedl/premiere/credit/censor).
_DEFAULT_CATS = {"freedl": False, "premiere": False, "credit": False,
                 "censor": False, "buymark": False, "official": False,
                 "promoout": False, "fold": False, "mangled": False}
_CLEAN_CATS = dict(_DEFAULT_CATS)


def _active_clean_cats():
    """Categories enabled for core cleaning (censor runs via uncensor_title)."""
    return [c for c in _CLEAN_CATS if _CLEAN_CATS.get(c) and c != "censor"]


def _set_clean_cats(mapping):
    """Point the module-level rule dict at a toggle mapping (config or GUI).
    Unknown keys are ignored, missing keys keep their current value."""
    for k, v in (mapping or {}).items():
        if k in _CLEAN_CATS:
            _CLEAN_CATS[k] = bool(v)


def _core_clean_title(title):
    """Run the shared cleaning core over one title with the enabled rules.
    Returns the title unchanged when the core is missing, no rule is on, or
    nothing matched — so a clean name is never re-spaced or altered."""
    if _cc is None:
        return title
    cats = _active_clean_cats()
    if not cats:
        return title
    new, _changes = _cc.clean(title, cats)
    if not new or not new.strip():
        return title
    return new


def _disp_clean(t):
    """2.2.63: display-level cleaning. The clean core already runs on the
    saved files, their tags, the search queries and the match scoring, but
    everything the user READS - the plan table's Track column and the two
    compare-card titles - still showed the raw upload names. Same core,
    same per-rule toggles, no-op when a title is clean or the core is
    missing, so a name is never altered twice."""
    if not t:
        return t
    c = _core_clean_title(t)
    return c or t


def clean_freedl_title(title: str) -> str:
    """Strip free-download promo markers from a track title and apply the
    other enabled cleaning rules.

    Delegates to the shared cleaning core (clean_core.py) so this downloader
    and the Rekordbox Library Fixer clean names identically. Which rules run
    is controlled by the per-rule toggles (_CLEAN_CATS, from the config file).
    Censored-word repair is handled separately by uncensor_title below. If the
    shared core is unavailable the original implementation
    (_clean_freedl_title_legacy) is used instead, so nothing ever breaks."""
    if _cc is not None:
        return _core_clean_title(title)
    return _clean_freedl_title_legacy(title)


def _clean_freedl_title_legacy(title: str) -> str:
    """Strip free-download promo markers from a track title — bracketed
    ([FREE DL], {FREE DOWNLOAD}, ＂FREE DOWNLOAD＂, ＊CLICK BUY FOR FREE
    DOWNLOAD＊), bare (trailing "# FREE DOWNLOAD", "I FREE DL", leftovers
    of "-＞[FreeDL]"), "(Limited Free Download)" -> "(Limited)",
    "[FREE DL 06]" -> "[06]" — leading "PREMIERE" label prefixes — and
    normalize fancy Unicode to plain ASCII.
    Without any marker the name is only normalized when NFKC introduces no
    character a filename may not contain, so decorative names (egosh＊t,
    C：ØDE, 𝐄𝐃𝐓-style titles stay as they are on disk) are not mangled.
    Returns the original when cleaning would empty it."""
    orig = (title or "").strip()
    t = unicodedata.normalize("NFKC", orig)
    marker = False

    # Known source-credit prefixes ("FULLCLIP - ...").
    t2 = FREEDL_SOURCE_CREDIT.sub("", t)
    if t2 != t:
        marker = True
        t = t2

    # Leading "PREMIERE" label prefix ("PREMIERE - ", "Premiere： ",
    # "[PREMIERE] ", bare "Premiere " before "Artist - Title").
    t2, premiere_changed = _strip_premiere_prefix(t)
    if premiere_changed:
        marker = True
        t = t2

    # Wrapper pass: rewrite bracket pairs whose content holds a promo
    # phrase; keep the leftover ("[06]", "(Limited)"), drop empty pairs.
    # Pairs with nested wrappers are skipped so the inner pair handles it.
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
                        and not any(k in content for k in FREEDL_PAIRS)):
                    inner = FREEDL_PROMO.sub(" ", content)
                    inner = FREEDL_EDGE_TRIM.sub("", inner)
                    if FREEDL_LEFTOVER.search(inner):
                        # Still promo-ish after stripping (e.g. "[FREE
                        # SCHRANZ DOWNLOAD]" -> "FREE SCHRANZ"): the whole
                        # pair is junk, drop it including its brackets.
                        inner = ""
                    marker = True
                    if inner:
                        out += ch + inner + close
                    i = j + 1
                    continue
        out += ch
        i += 1
    t = out

    # Bare pass, standalone trailing FREE, dangling lone "I" before it.
    t2 = FREEDL_BARE.sub(" ", t)
    if t2 != t:
        marker = True
        t = t2
    t2 = FREEDL_LONE_FREE.sub(r"\1", t)
    if t2 != t:
        marker = True
        t = t2
    t2 = FREEDL_DANGLING_I.sub(r"\1", t)
    if t2 != t:
        marker = True
        t = t2

    if not marker:
        # No promo anywhere: normalize only when the NFKC result stays a
        # valid filename (otherwise <>:"/\|?* would be silently dropped
        # later and the decorative name would change meaning).
        if t == orig or FREEDL_ILLEGAL.intersection(t):
            return orig
        return t
    t = FREEDL_SPACES.sub(" ", FREEDL_EDGE_TRIM.sub("", t))
    return t.strip() or orig


# --------------------------------------------------------------------------- #
#  uncensor engine: restore censored words in titles ("B*tch" -> "Bitch",
#  "F-K" -> "Fuck"). The curated profanity map always resolves; an embedded
#  frequency list (top-5000 English words, slurs removed at build time)
#  resolves unique dictionary matches only — ambiguous fragments become
#  asks for the user instead of guesses. Powers the end-of-run cleanup and
#  the "Clean free-dl" repair pass.
# --------------------------------------------------------------------------- #
# --------------------------------------------------------------- engine ----
# Censor stand-ins seen in real titles: ASCII *, fullwidth ＊ (what yt-dlp's
# sanitizer produces), #, and !. Dash censoring ("f-k") is curated-only —
# real hyphenated words must never be touched.
CENSOR_CHARS = "*＊#!"
_CENS = re.escape(CENSOR_CHARS)

# Curated censored forms -> the word they hide. Profanity only, no slurs.
# Keys are lowercase; matching is case-insensitive and casing is restored
# from the matched text. Plural/past suffixes ride along via the suffix
# group, so "b*tches" -> "Bitches", "f*cked" -> "fucked".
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

def _build_curated():
    """Compile each curated key: letters escaped, each censor slot matches
    any censor char, optional suffix, word-boundary guards."""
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

# Fast-path gates: censor chars, and the curated dash forms only — ordinary
# hyphenated words ("Artist - Title", "well-known") must not trigger a scan.
_CENS_GATE = re.compile(f"[{_CENS}]")
_DASH_RX = re.compile("|".join(re.escape(k) for k in CURATED if "-" in k),
                      re.IGNORECASE)

def _match_case(src, word):
    """Apply src's casing pattern to word: ALLCAPS -> ALLCAPS, Capitalized ->
    Capitalized, else lowercase."""
    letters = [c for c in src if c.isalpha()]
    if not letters:
        return word
    if all(c.isupper() for c in letters):
        return word.upper()
    if letters[0].isupper():
        return word[0].upper() + word[1:]
    return word

_WORDS_CACHE = None

# Tokens that must never be auto-resolved even when the dictionary offers a
# unique word: the hidden word is a slur (excluded by design) or too close to
# one, and a wrong "restore" is worse than leaving the censor mark.
_NEVER_TOKENS = frozenset({
    "c*nt", "c!nt", "c-t", "n*gger", "n!gger", "n-gger", "n**ger",
    "f*gget", "f!gget", "f-gget", "f**get", "k*ke", "k!ke", "k-k",
    "sp*ck", "sp!ck", "ch*nk", "ch!nk", "d*ke", "d!ke", "d-k",
})

def _load_words():
    """Decompress the embedded frequency list once: (rank dict, by_len)."""
    global _WORDS_CACHE
    if _WORDS_CACHE is not None:
        return _WORDS_CACHE
    raw = zlib.decompress(base64.b64decode(_WORDS_B64)).decode("ascii").split()
    rank = {w: i for i, w in enumerate(raw)}
    by_len = {}
    for w in raw:
        by_len.setdefault(len(w), []).append(w)
    _WORDS_CACHE = (rank, by_len)
    return _WORDS_CACHE

def uncensor_title(title, max_asks=6):
    """Restore censored words in a title.

    Returns (new_title, asks). asks is a list of
    {"token", "candidates", "context"} for censored fragments where more than
    one plausible word fits — the caller decides (popup) or leaves them.
    Curated forms (b*tch, f-k, s*ck…) always resolve; the frequency-list
    fallback resolves only unique matches. Fragments with >2 censor chars or
    more than max_asks candidates are left untouched."""
    if not title:
        return title, []
    # Fast path: nothing to do unless a censor char or one of the curated
    # dash forms ("f-k", "b-tch"…) is present.
    if not (_CENS_GATE.search(title) or _DASH_RX.search(title)):
        return title, []
    work = title
    asks = []

    # Pass 1 — curated forms.
    for rx, word in _CURATED_RX:
        def _rep(m, word=word):
            suf = (m.group("suf") or "").lower()
            return _match_case(m.group(0), word + suf)
        work = rx.sub(_rep, work)

    # Pass 2 — frequency-list fallback for the remaining censored tokens.
    try:
        rank, by_len = _load_words()
    except Exception:
        return work, asks

    def _fallback(token):
        n_cens = sum(1 for c in token if c in CENSOR_CHARS)
        n_let = sum(1 for c in token if c.isalpha())
        if n_cens == 0 or n_cens > 2 or n_let < 2 or len(token) < 3:
            return token
        # "!" is sentence punctuation far more often than a censor mark:
        # "Crash It!" must stay, "Come On!" must not become "Come One".
        # Known "!"-censored words (b!tch, d!ck…) resolve via the curated
        # map; everything else carrying "!" is left alone.
        if "!" in token:
            return token
        if token.lower() in _NEVER_TOKENS:
            return token
        cands = []
        tl = token.lower()
        for w in by_len.get(len(token), ()):
            ok = True
            for a, b in zip(tl, w):
                if a in CENSOR_CHARS:
                    continue                    # censor slot: any letter fits
                if a != b:
                    ok = False
                    break
            if ok:
                cands.append(w)
        if not cands:
            return token
        if len(cands) == 1:
            return _match_case(token, cands[0])
        cands.sort(key=lambda w: rank.get(w, 10**9))
        cands = cands[:max_asks]
        asks.append({"token": token, "candidates": cands})
        return token

    out = []
    pos = 0
    for m in re.finditer(f"[A-Za-z{_CENS}]+", work):
        tok = m.group(0)
        out.append(work[pos:m.start()])
        out.append(_fallback(tok) if any(c in CENSOR_CHARS for c in tok) else tok)
        pos = m.end()
    out.append(work[pos:])
    work = "".join(out)

    for a in asks:
        i = work.lower().find(a["token"].lower())
        if i >= 0:
            s = max(0, i - 18)
            e = min(len(work), i + len(a["token"]) + 18)
            a["context"] = ("…" if s else "") + work[s:e] + ("…" if e < len(work) else "")
        else:
            a["context"] = work
    return work, asks


_WORDS_B64 = (
    "eNpVne2Wo8qORP/zlhiwTZuvQ0K53E8/sSMS9521Zt3p011lQ6ZSCoVCyuM5NO3SN/d1b45ne+h/xtK8x+PZfNazWdajafehue/rzF/sTTtNzbP9GZpleDfzqn97t/wCf73OQ9O1S9Pe1vNotvYx6EdL"
    "U4Z27576jGFobvoHPmZdhmY9noO+ddRv6U+fpozH0Mztp3nzIO/nqF/SP4w731UaPvMsPO6Hv9Y3F33gukyfxs/8HJamW5ej7Y7G/3w7y7gMhX9am/dw07OXVa/01j9PW/MYjuZn1FvoI/RzzX3cy9Hc"
    "Bn3Mez2nXu/z1q/5e/afsRv0JmueVU/RTWP3asajNNP4+v4Ia7jok7Si285/963e6dbqR491a7Zh3SYWpddv6cuWVp/359Sf1h8tRTn46Y+WS7/3acblWJthbsepOd6rHrqdtC3vddezLcOvV6Pnv1/N"
    "1Ooz5lX/s+1rf3Z6rFlv32kNPjxDq3V9+dHnpjz9dvUHm/Iph/5245fZj248Pk3b6wdWveKnWc75xrOd2g09fMsO/OiZ2pvepFu3zz4+nvqYc9vWXQ+hBWfj2/uh37oN+tSy3o83VnSwRX+0QI917bX2"
    "/cC+yHLe3q9xua+NP60023mbePx1fRVt7+PZlO65rlqJ576e+s+h1fNo3/TPRTa8D95K1k6Wsvf6bq3oh134afUWfJB2a5iLnnnesKF90DY89Gmbdu9XK6rFnPkHLavetx37pl/ZdNnJufCJj2EZ9nbS"
    "b1aTPpdR31JYMb3W2eoLvV33Uy81t1t9rMJiP/Z21gPfh+aFCT609bLMlu35FL5YqzYPC+dGy9h5jx56Rr5cD445HgPfrQfgRZpOP6yHGm76jBkbKgfH8dh1Oifekk/jk3uWx5uz3u/aIO9nPxx6UqxX"
    "pq/P0cLchjsf4O8pTa/3L4MMOft7fDYZ8tC1HMFp7Vq2YtWfOWQPluSc9G36Bsx+kGm1x7guMnH+n366w6qHMj6W5sAWMTi91chLLFpimdzOYeXBeeOPvdC45FQU3FCr9WKBnniP/kfP9xy3rX69DqA+"
    "rpy3P0PHMT7enGS90Tk393Ye5SamVT96azk13apVKZzw4Uc/dps4ot1z0P+WbehGPbAPcMFx2DHpTMtKbgNf95YfWLToMgG/0H3UWcAYm3XTPxwrx/cYuueyTutDnk2+66kV0HLJEvyAhaOPiyyNTUhL"
    "VfT3/P/1zXPL5PQo2jXZ/8qi78PUsmL6sXNnfW4rH6of5MDOgx5XR0uLI6+BddWdlvGt8mL4Uw4s51DLba/R800chxNDiiMonDD51WM9WAOti3bTAWKa1jcvz29Nq87Oc5y9R3b2+oC269hANu0lN7vr"
    "6bQv8vYso555t3Vr22Vq40OP14+tPNfbXnvX2X63PIecuQxZR3fsjnPnAI5/5U92f0mxLcnkOnakm86eR3qcY7Zzk9nuWkZ+/7a2e29T9ap28szyS1qGA4OX+ywzwWzXP2NBuN4HbnjxKey0XDLIpem1"
    "2Pr3s7R6Gz0QBnn2Plp8oc1Pb842OJYVxzEdrIFj2I+P0Qu5rzaSDY+g7cQwZ9seEURf26w673/W54IH0dM6zmrtSjPO+NN+wC/40Y7x0CcteqdxKefeshbtkmj6fsranvyyvlHrJdPoFBz0UAchetbJ"
    "+TT/ne2EAQ12kUQiXoJd8JvzKpfrPLDrg+/7GfVeMtsfbGPFc+jwyK/oXHXyPjoRnO8u3sU+VpY2r/J/pe4U4WKaBr3MTzud3tKx0yd/sEU5QIyTNbjZXxIetEoKFDGhptUZEkrpx/t9iCnZXygksSft"
    "xAf61OjB8xq7To0+DkzS9i0fGgPFMeyrEI0em8i8a8VZAb1X0+0yS8yUz/iz4n+6cWCJOfKypeGx7rxT2/+w8grAjnH6fpZEUWZYHlpSBafhrr0a5PWHBPbb+ssi6+Nlj8SVCUegM6UTVXJwi07uxyew"
    "5YOH1/WNH6AYe6Hln9pda/jQJrN9hwPxPjy0jZweHXawxJ8ThKWTwHYsMjDvy9zuL/naabztBCuCifavjd/RU+qQyZHyerMcpAKZ4o/PYCsUpgfVRmMZkzbrebJldaN6Rd6ij/vv1PGzi9J7Ekn0wkYm"
    "MoP4YgISobMM25Fnkqu2+2kxTC2VF+fPqef6tAr5OpTsDd7CQYfVvusRF5z4zMHojL6Mn87+gxURC1vFumphWmtQmQK8kVj74ITpJT7eMD59LOXkLWU6k9wjHwYKCFiYBq28XnzQygnFCZbU4ArQkw2M"
    "joX6mGIwZofAVzgkC1xj1Uf7W92X3peTM683Bw0M8qF1uilQOPRreduPP53V3Pwn/dv49Tv6neMCFA64PKeOlZ5CwPsHW+gqjngFE+CSdJgAxvo9mcvcsEsPjElBAusqq1+jPR8gif9OG5sc5onviT8u"
    "ILV1y/4Mvxt2wrnYHZ47oIqwzYDj1S4oWWAdEpbkw4hkrZdskKO7C6sNYNatJXIAITi/Dz/k+KMTwkdO501f1LIDeth94tDl9OBR5dW03PLw7RGUOQ/eBR1tgN14P772VJ1/aRZjmad3RJ9cOCGsN/F2"
    "16F/VRQuB33bdSqHWIbekdhxOxUT+AaWwl7ulKndh9tu6NdOb6BcoJCWsh9XnTS+8L0TdISBOYnZMm24Ptfws7AUH29HoERJYCDiB2/rfT9lzAGz/cuaFKAWw3oeqMZKg1gCfikjXmH2t38GTuCicDy3"
    "f1a/4G44pSh0+tfKRpjHquXrBxIUwMcZj1wuo8G/yVctZHws9KE/zjoUXvMCfvSBNKLjKR1CZRHD1gSq6vyOcgKLwr7MYSFQ8eWjwJme6KHvGpaK8+UmFK/YOm25bHUf7PTzlILv2AeBS/90a2+fRAEe"
    "BIguxLXr4eXARkc44OW2biffAtRlke387emEfr4gSI5He7oY4wd74e+Uo/jNOFbgf0fk4vgz+kTKN4N6HwpW+kydVf3QExe+txiB4qncSsf5UQRkB4bp7jjb6e/bt3M9R0i+zy4KR6vVahXuisKr8SF+"
    "kyO7sgwO9zoQShGSNgAoWpxD68OgoCVX4m1n32Sz7Z2/ieuUR2Df7+1/fGEPYB9zUMifag5XarhwaOTh7zJ3QMa59UaijjwiA2yBCQTKG/TfOuBa/3YijH3IYoZ4r5xqsgZsTV/X77yQEbfyBq3LjxOs"
    "x2ofcSPe5bxtwQ5dfUj9EfRPTtPuRlD6Q3mxWvHrsime0NCXH12nM45rHtqlfFGinpbE4OZscmudkutEtE5J/a79CTOghzw3fTNOT5tMALS1kVqTUBC9avKDG33LFz4TbvGiWineCxS3OttSYuBgltiv"
    "PTGG0xI6jgPsin9ND4mHy9PqRHT7SjINiriOQ36EN5LFyAuwOAMxx5EX3PfRJp37BIezHMmmbDDZRcecguM3HPyie5zSrqWZ7Y+KgdWF5m35jlCjX7N9rPq97vTH2icTBzEfHSnW4wb2VHC1IzzIkNrp"
    "pQ3uvdtKI+NDTr7q7tPT9vhQnSrZX1KKR44fQLQlU1N2vYApX2NfaiAm+T3xestJSFIWO9iE+X091A7YIy7on07QsSmAAD85UDmwlny0l831JzF9lGveppPVUU7VrYEFpzGTUeKxPmIl5jIK5uHQe8eS"
    "dARirncCLyktlJPf9DGtN2MZWR0eVD+iRF67umqPjUz0mTVTlHGLYumwLlZOCW7p9vE28KfZn7mbtWhnpyDKofSh1Z1wiAYn6lAmt1Z52T6Wl1mqVwn+z9r2QoLKRNvdycnbJqWE9vwFiV1ckc8e0Ge3"
    "lf8JhTGEHyCX1K7sh/HHSDKOJy9sio6DbQMebwrcq86sBGkXkyI61A927NH+hZUY9n0laOj7WvCsMcCVSGoLjtXRNsCXryMI4Dvu1yPIKp1NgQxWvZFgwHb4XL7sv4Vy8lbmuhxTViHFN2hJPuHEg5qY"
    "Mfh12Crxk1AY2gwcUM2fKmQmcOlrtOq8kZakxdXLRXAU5cbu8v+jkhFFPWCNIF5HsqzXfY/EezIaxZIFqqA9ObUjZMIEZSIeE5S0LFinGTJRXwFAO7wGHnRdPuY1gK67QljS2hV41T3P3QbHYuj39R+4"
    "rit7K8FenArxDn6Anb/pBgMmM3j38UHcuA42B8+M0eSH7OBth8XGFqqHIGHWRdYZK4PBlBOwV9+g3J7HPNWcMxugFbgDR5SiLL3jnw0bEhC6S+CJQxG8iU+qhNYFtXVQRjwOuAfKwnt72N3qVOwBVL0s"
    "/xgL3mN5yEjMCsk8AQg+LDjKUxnEHS/7NFbAf/9phT1kVTw+pmIOAFfjjFmP8EkAGcJBaknvxr/lnGcgovkDQhDI7621IKsjiutbPn4YQjZrGQ8FmR5A/DHX2kABZ33307CvOP8Ua8HbAVKEA0BJgmji"
    "jrdpTS6xOrBqXfTRxNw9aC/AQujvxdtVBoDUdFiqG+LdHpxGE4jtdDvnGqTgYSC1YX6n0fat029AxnHRoTjkhptKgE4Ou+sJZOgFR4ylBfaMDYbfys7AMhJtyEaxwZVzDUWJN9e+K4Q5/RKgWmAQCIgA"
    "z2W4Q8UDf51+tiRa7QY5QV7A8XqSd8hRxt+ZI/Aq1Hy8Ghb2rwRtlGusfwOu0GdqPwgshsXsT7L3oBGlL2uz9XeMF0/Ijw7L2fwIdQAb/ZD6ah5D2dbxcGWEAFTGib14wxdoycxiVajCIcOQds78HjwB"
    "I/AvCbJrzPKbHqhBUnmWXN5ZdFZ+RRXmSJ/BK5OpwGWAB8EeFZX0OX8GIVwSmA4s4U+Z6sfNcflGCWNnBH3HGhb7/h124XDhJ9UeXv1ByeeliE/a+UsV5lnxjEmTsQsLiRsedTLDQyyQZErlRxukHDn7"
    "gJ/QL8PXGG2LcyAbpTi0Qj7ITfAJ2N7fcdOZ7zlCfU3P8MR9P5mE4iuxvCPpkvknMNNPvk9vaBigv2Rv13DIcsa3sWUjyLVgvYVzBK4eOrc6lcEBC+8jF0UiI2hFLOgAuWMSOA68/rPdzAKGRIX7xfeP"
    "i+JfAqPRFG4bJku/E2+qWH3MrU+g4aDW3yZxc8Vuak0ykesOK4yQwi0P8x4C83Y7WfkfuTRRYf5Ic2KEBhGHEHaidXyuIf4hsvklqlHnYVsU4Bds4SvNZjqALotiWw3iRLzQ8eL4ehLK99AvWUTB0TNJ"
    "6d1U9jn7C70A/UBOEN4XcKSqIMlkzXf9KTYq0pTN8Xpy0PGJdbiSW9nllhSS22nOqRP1ZrKXMo4WamSJdTS1gWC1FZ+0XBzW6IIErPq24vL470KE6sgVpwPeGI5WX+bwKlObvmxY73c1g6ifGfxwcr6g"
    "eX2hmRQeQo6azZOnsevvAKh7LaeBW+yjoFIr1aAQtplqNvcf0lpOkwP7441N6oZLE/wVPh6+oJskVhup16mPKB8WeqwE2gzBejggeUURJN2zAqsQHdQNxDAQJGGNQ4k/x1SxSsg3jgAwkXDfV9oci9Bv"
    "6VyQforJMtcslLUR63QkZirJVG30PD02pI/vgz+dkeKB/uMHTzF45pwpRMsOUuRxAaRJGgl/pwXRak7NVVWYh9+xW2ty7xVTbLKXcpUEP/UzPvIv9cVIAl0+drHL1DhQDDacZL6r59ikEQcQA6q8cvvZ"
    "OMTtz2o+x0VBw45Ki2mxzMH+kJ9+Kg83fcyfyP1A7J7V17kq7iBo6m/lcB+p7Rp96pF2u61V561i1Ar49sb8vllgHSgZ71XQcc52kMjuNopF5Ka5N86YTtpSIJ5eozIEJ+T7mswefywrEZ2kg9fXbJ7i"
    "AZ5V2Vmc1yOrAJJwrZXiG7UqrFkozcBKgRzfa/ZR3pjf+5AVOZA+IZH17alIUN1tIbUAIvZu8eRICUZI89/w+63TwXfrPJjVdpon77ENziOKHEYJX7qY1NAiU1idwHuKwCQiqvYohRhqZW/6hKMyytxE"
    "rnwc3vwit7NHF7D7BLushA9KYWtuf8dZ8OdrSPrcWjsRjIcjNiYAAa3kY+1fY6tj9GY4nxhVGYYHdDB+J6h01SjFZmgFf2BeZZp+4bvjdZBV+K6SFSeyUGjOcSiQ1XxyiAK9n4nIsKIXR39l2IQzVxQd"
    "8ZwIjePYPOaDgIsLFKdhwsg1brNAv9BggQNJ+F2KCSg1asEpHriFX4F5rTVEyMVRI3EQYHatF64NZks1DR/ow9D34MTIXG6kagopUIPDgicgJTIXOfxSUHUgpgKpf3o4PYD69YvEpT9dGiHXLoagREdX"
    "fzjFHb52gSbTHpD7hZaUz4HAeZLtEwoc7cILKFUi03LS90P2c1hPYjig3xFrYPxElKFUddywuvZWEtVOQplCKS9NDCyp52v9kIxol6pDrDh9cJH78CbXUlUtbV+I8I+EFzJK7+sAHwsHnrpw3NoOef/T"
    "Vh3M6CJTIL4jIqRmdBX3YUhtQ04W45RGovo8/edpKChWEDKCk1pP3VUL6YF3ZDDt9gTsODVeXNpsII4c7igQ+CzYph4mGfvEFbkjs30mLFyK0RqIkk1mLkQHQhuerg2SPAam28w4uCktYyQ3/ZD9MpBE"
    "ZwWrMBuC7MX7ZzIEZ7YWB6B7C61U61SyLvGfN1gE7ZKNqoesntecT9v6G+MwajGzf4Q1SP3ICI8IBVxx0VAGJiQ5XjlnuRyL09ipHefv4SmpTzvX1TPFBY3mv8rzKt3jYa8kbfi4CBU6lOxcJ0XLCMkJ"
    "Y1yxU4+veFQSfjGVCvFxg24/F9MLO/wE3tQuRL/hpBZ73nGIxgc/TuO6V/X5B8fqsHffDp8y2bfJMImqbqOLyRJu3YYv6VVc80NusRv4W0hAkXPDTg79vHln2LlC+YHyFiIJtvVjlCraZDgMqsJuAP5c"
    "ViLAERlcuDAHFpdbDlfEOzapH24HtagQWcAX+W1gRQX8V43CKAm4pIP5ukBUuURGCBsK/GNv+38TpueyoPri8WROdmuuYfkVbXSOVQDDIZz3avxiknAnaeDYjy7Zl3eQIDW9lj/MOKUexlIRK/tHEuvy"
    "bpvMTOaVApJh1EBhblj+rB//tnwUYVdL49iGKRKw9NJn5VlN8VEHsDPl68dyA7iQLUB28YMCJOhgIqUJO2F/GvYEzmUjlN/5n045FEQAPCMIGgP+pSpucHETU5DM85n874LHleeVEwwNXSCMXtAJBgeD"
    "T47AwfrU+j0GcxIm7JVKtZao1UOsio3eQmjr3h7WXflPZopMGMCJSWLiiuYlT9pTd9i/CkF/fWuCG6+lkxLyrhYm/Mo6V2gtoOFR0u06mlsxZLNByl/3rpRvqxGsV7f5/f3l4KYwzGqL6FX56eychjpv"
    "g1UcXH5TVijkQnJDJuhQTLwYDQNbaxPNcySwcpSJKmFvo0+c4N4ffkrtXopDWujgR8jZVEnHSM8OR/fk4uCTDzX7B3SW9VJm45xMlYHTI+2gzP7H/7wEThqdU7kGtt1JMpRY18ylw1cMVpbi9eCun4Tl"
    "v+D6hJJfsEYVMozWD9SqBoDyW2Wwh5I9KuE9jIhCl6UCeADFTJNk61iswF+8ymJfKn+nHICgKDpGGT1nOgQktZIQh5V9/4RmtBRy2oBUrqChcdkriahiDdqqM9mSfUDYGBkoqIzgqZhFKaPC8sQ8SIOr"
    "qrd8Qz5YYri79ouXPtj9iwAvFzFXqq9OoQhCFNlUqVXtHiTs3e1z3lJkbHs5nvUDKprgEcsb3C8IWJwTO33Qe4agVDSXUNTCIgMKbaRW0Pg37BsiVTM3yUcE1UzkKeJ30k/e4MgO+6pxiHBFSybwzal2"
    "tYJwM6eqDFL+GcwSSYi0D8mzGhz8EtOJsgaUgZ6LD961M22tQDyw40lLdymBuhqg48xdKiNEeQfaujXTFPoLbDUOfPjTdZdRx7FYAij0Cr7gB9fRdGMya/sAr8C8uYZrov+0Uzb/X1moDyIBqGR0gz6U"
    "P4QeWUcJVeInmSxovVNAp/xpvO5waXkVsEAGZ7aC+Bg2IMX0lm9+P1M8reVE8TnRRjjUYg5dhFrITMCiw1LpvOQgbf0yV86Xq7Zcz6qrXDwm4u4WzvOxkmon++EsFBA+NUs+MBVMPXQ98FUmdRWNrQ/z"
    "QdKBIglM9uoAuW1sodZ3D+9dcbB3yAchNZ7OZf1UYcn1ZvIlOaa7zsU0X5lVpeKqbDAPdeBjbii/Uq0ajEIP81SK1U84jahxiq0IZvPIGxwpRLcUvLFU/C1JBjs0TVGouCBRyPAO08KD092l+UXhRbVv"
    "tXLoDgR4v9+Xv+G9ZqCpWawpdWZtBFSzUggt0rqbJNz7qGO1RhTELkyFKmFFUjUZzdaqiwIzaSyay79iZzhjN/4f8T+mdAHwEyILxZ7JesRZdl0tXMJtiIbpFb8oR9RMEwX5zhVm5E7OpIgjcjQGTdoc"
    "JSOoQY6r6EpEvaQAe2VF8JIJQabBsKG6hMGy1SY70wP3aiPi3jlbmytU1gxRnn0Qeg7EMiEgOS2cFdSVstF1Twnj93DyxwHQp+12THI00yXgnj7fEkLvvA3ihpISrQipNgEIYRVdqkd004y32fpMMmpX"
    "7UjgxOeSmVeNsF3n6AK+wb5hhr0/xhsYL2z2sDDdqckTffebSoiKQsX4Ic/oI/VSiG2LMwAq3nMizmocdCB32NFZg15TspIg18B0Wfd/yZ18gKlvFQNUti1sEWKQhZ6AEY6jBS8MSXqdqVCrU7JedqqY"
    "NRN1VeZ+VKVdcVVvuNQ/pQr+UM8szmJHRfn2AuBftC3HFz2UfvgCMPoKlHbuhHhbFSBwVAvOQxgkJ5dgbKv33u347TawwgOJAHJ9sjFToMIz+GEFuCgSgqK0DX+8JeejmJCwgHQmMbgMtvC7QgzfBMdR"
    "SanTAExNDpvj7fKdeQeYFENbBIKirdpLpkug0eMSl23Qbap0NYqFg2y3j0uHo3Uzx7/dJ49L+VQvCjM8pDC/2URVPyinnSUCAMV84vl6jikxlxTOI08GVIhMtoB4qqequNNCqKy/ip0up0psapTaow/W"
    "6VBEO7Xky7cMXFzvDv5fU13AMsKezx+b3mHJslKhwwJn68Rhg6bRUmIJFJUA9yQxi34w2PWedDZVllIrx6HQW+2VVvDnk5g3RBJjUdefdQC0FFvXI2vWkbfg8J/AF2sUj6tJIyJsCv6yAcqWuM+mQ+dQ"
    "dY5WsGGHa+R+BqljYmroCFehLM0DDQ9OpY3bW4onMzvNQ1HUchOQlygCRj3nhpY5OaIo1T1E6AiNIxNbsTqoUxQQOLV1amtgDhgKa2bXLe6HRZW/JF04rfdQPO9NwiX7JHTTOCM3/S1UlvNhyEdK3j0r"
    "WVZypP9t0lWaIJA/LpYGrbyWEtmOo0lrGdrg4shY2aXo+Q8wvhhy1hYG2dlTRBSgM3OXkP9R3JlmUXILvxHAJWRJQqVcGd3NLY0PVj3ypDpc2BG48YhEJmlXdV4mTCyILjU7h9MIi2bHfJpvgY0l4bdM"
    "5+WyD6lB5XT4EaoWBKTlW7TYG0v9xvsHMddimVEIup437Km1HCAHenPazUXH3jxrKluuuFgVPxbrJl3xhEhnfdYQ2L91FwtvXFscnvggHJ8OH/HTnGVxo0kUaG4P0Mm6mmA4IiNl9O4HObnIdd7LD1fd"
    "alPoQDIl00MaXm0kg3P6yTW7NZQXUJ7Qn0hnW2/gFuWOOKiEfZmBekWsqWRdRyDL0lbClOauEPpmhGqHE8X3sfbiGKdCaveVeiLGiUEOiD8iQ+ivzj7S/XKWSqlEIywr7JIjsrID3Q1WeCxH1aqENTZr"
    "4sMHJihpyTguy6mIq3wJz1AlDp1Ye/hMi6pNZ+i3khl9LL9IddVND/0/tNpHsuPmBBdo6FBJBqYT6jyYRaRoXbL7tRGodcvFV6tXrIgcli8FO5nAmd1GckRkXInB9qgSELMDEgMJHBhCE1msP3HQ3NM2"
    "QOjpv0xJpZvG1MrJDmoF2yTX4fj1xHBHyMu0L5qFatHlycZArEq8RtcyLd+4aj2obzpLh3fgBpgfPX86wKCP23/JEAiT/h0nlTGPykRZuapAhiAfP+xsQiFopri2nBGASWrv/gVchyPJZGRnWaHV3D0e"
    "EMJx+D0twiyml5eoRV1HcShfb7DTQMQWJWFnUV8UFPdhutqR4J7h4d18VhPg6irG/O5kKAC/OUHPlatuYBM05eeNNnVLt5cIRBVkkiWZn9FiiPx4WB/R+ywEg5Enm+19onSqgbO4gci8OsF4LHOqqmnr"
    "dJOesreNnogfY7fK48vNWOfxicHhzWY/1a0GMh1tMRVxUO/K6kX7R1rwYcHFqLuPRMtrCZXWfauYsXcV2AE0h8Qhok/jjc4HKP2YDEv79oVD0ZsFObraOEtKYuolnWuoGCvGN2BBRfTzLLV9p0QLCBeo"
    "X4N65DS9yfihGU3mIGAjK8WEe064/Ljq2E/CQfjZi6vERcr/qtqgFZNJD0s6cHb6BhycXOU1MiAuBMmHnXEtw9Rjj5qQ9J8ltVCRLbqzzj9JwRDrwecqpiFumdIJGxRTmuyt+xTVCyaXPSrUu1Xaul2R"
    "cA9rATdI1J8xhuHWJiCIq4J96jLTare4f1Ja21qcqxmAJYvmWOn2XhoiYcFpFMKA5FloVvGKJnajdpfUcXBHq/kKtyDcqnqfVNJfc09pvNeGoTlIwoJHoP9hqQUs5THHFXt8TFdUlncDBuW05dWKPkSt"
    "Bwt4i5OkBGoJefv6CojKV+dRZZ6rAjxWQgCV8VdFCLi1lpnHRA7e0dlAPgWFogIwykwHrW40ktuTuT/bSMtd2jva7R9I68QWEQa1tvNX1wvPQpHz43aZKtnvotOAy2DB7zlP31a/Zw7YQj/x30H6cL8n"
    "DsiVm3ioyHmmaKiHZDvrUrnuC0+7ZhwxrMFY71BvbLZrIR4Wmkm0utJme7M8OIQm6/xUKkfWTKyE1nwkvMNnYsNVEAEYRWO+JiR8BS3JYPFFjBrYZSqKrFYFkCKkrf3zdTjENFid4srLuPw5DfaF/Z6V"
    "Tds/lb/nOLw/Xo2Hc2e/y9BfQD9/UmCvu+VUnNA3OYu0UwNtErzVhdZ6SfCHKsJ6DSpssKjf2Abi2whb4VzG7SNKA50xg8WEtNTX6mukiw+4behG64Sg8cIH48vScdL+/Zv5AUZEj3I1i7JuOlNWp3Wl"
    "6p9qNzBays6YxTryxVUMtF/tfrXTVpCb1k7x3s4mpywyqfZQLu/VWRBxpdxa5NXpC+T51eJSrFTtrwaLYNbKP/RVPKSD4X6ezRgv21vFF0OyVp8eGkRcUhOrg1a01C55kjuaIWSBDrUpaPVm4kttEdPB"
    "+VAWjti9XCtNoqQzCZVIRHdB/yw6mxP13BvifzFJqgwzCWAXuT4132NitY+icwc+egYF11505zd0FO4fr/O9dZBzN9cewopis4LCZLR+R+O6vqYW5dd1VAvGiv9yRV1P+BFs0hc+Bs8UgADaXLRm1Xr3"
    "CMHXX7YqZyioXVNwFxzc1OR1Ffgt7p/hQ+zDLTYU+38y/kBs9P7tR6qiF7Etx6WZVNQXk7hq86pq6n/chnfl0vxDZd0ALi7Q7BXpmEkQ6bePVXh1iUcjD4Yxt4bjwK9463CR0g821SnUt5RSr/JH8IM6"
    "V31AmOlerb9FSMOCetrtIHwErVMW6FghRJmrv1JznkWoe6Z8QB9UZ1UB8dI9iD4zkThRXXKOFbg/55fJQyDCbRVxTm6ax0SjKRiv010rovnbP19BzBLXE/kYho7g+V/PESnGlsJqpIhN616x2arnzsRC"
    "NumTdnE5zPvkToQl77KPv5fl1+qf9rWFop1jRCi20rJqseqX4+tJAGjRTANwjY6bCXYWMces3QAIMjQ8oouGSgLdJbu4YihpnqC3H+FacMfCcsVIzLQlwF+y/KCgD2S5XJFzFteoqEICcV3SsmKen3y5"
    "GDHpxAYEc1hPM5frcpZvCz1zX4ZM9nCTz9WdWa4JDtZcHbgsCDy7TUsXoyVID/dKI82cJuDbras9jCUBBiZzhutUj5cOtDKuS5fXW4IG0UHz/9Ny8as3hF/GLNFKsgAv8WhH+zS4Uqcik3S6GqcQSlr+"
    "rt8FMqpiCfWC4SECtF/wWIkwYvyIUNZtyim7R0I9hQipZZ+qZCmRcPvUeUzMdP6eTqpu9vuWb6uTSsHukozbQ/QYCW06acxVi412Z+9OEuXalTS6JFvS/j87X+cQ8Kp7J8u6BCFfgUcDK1MF95Ar/9GH"
    "ixI1WsMXiXr3+nh+DejTNXvpcoWpPlMqYd3L3K8/xPtrRJk5D/5cHA12wavCzX4HYhRXIbqwf7UIF8UUAGam0Gq5O7AaZDv+1OxNb+BaZYmdZ0QH7VSRxvak42HKnC0rZTCiNFXr/tGJdGm/FCc3upIt"
    "3Bb5Op1X5zS+vf/XH+2/ROEBiuqLB3CgSFaBoWpL1QWSUjkcT/MX9hquwYqwqtxcJU1xPq3+FaCBwYzbJHpPPVDt+fhUt9e5e8diSpRB/XB1H9HJCnBfGWqhs6VXPe37dF7+c3ts7QG0FGS0MJhzV2og"
    "MCe2pNhaKpowjYDgpx/tyoLetJ+fnhOKvyrp7JnpWEDQ5oxfU32eaQRyl//wu150BJnEr4UPchBmEZ5uPEApV7NPOrupvavzAD5i+EnLLYOrNP8mvmuDTrhUdmJmBXxCOdgJVD1wuQhUTGwrFU67elqF"
    "fSUF5XLF4rSNrFUw6s7rqomvRL8M/fS0JIXGhnNuyqtc1anofVDTsCW4PpIci07pTx2mqDBGfJwFO6YfWFBFraQVUFbrcHjMh9NJHybn3IgU6HWZ3KLtv9KayjZq99xXQDeU2hkSFdTYu28Jh5zWILNQ"
    "D5fpSYlrVXnoKypzJBJ6x9FN4185IPjGKTh0A7ypu1pG6D7hV9KTPKAgZ8VoqaHvEvK8KwVNHmsSZ7Z8BJ/F+iPTcaG5eagBJ/7VWMlZHlIS1UBCtR2OWtvV5uE2ImoBFpC0ZkWalxtXV6eJnm6VbkDP"
    "w+hMUkYLUGAXQtDpdI/dNxeA6IjvKJfmQ5iMdbmaRdl+1Eblq5W4zMcKvHO7+O8hEum/NMOI0Bv9m9dIHMbEmIA/fKDT1bqn3UpZmHWwVv2/dAAccSLG2K5KDuMKIqUotfL0xzvepNV9Oh9XWE2mo26L"
    "Nv1R6cTAb7kq7Yi7BwIlBF4T4FL4qN8Hqq+l0al+kvOlm5Dmq44fmjxq5Aj5upQhUtPOs1QYRTA49Twtxm8txodPkGiwNyGCQndXbcyN5cMrzWuupLbmVZyW1Frwbm75kTrDM6Opqqj9e5y/WGu13g+6"
    "4KedMixIhUQnpgf9lxogwryZ1+jWZWalaa0vNjl6Ov2zGsLe7b9KdD2a5fJUdIzMVkKgTjhnDwHpGk6o18RYa3B0Zo/XZK7WJeiDPVBtKx/1BHkC1dXTWSrLpk96o+jsncymE4kQyoyyIR39lKU9r8yc"
    "cFu1HRIG1EpNqvmBTs516v5C++ISfhGc1j78fH3vUU4uD9oGxyMKbKD0jqmJDhA6Jes6KXy8oeXMQSWJ1dnGYT1SswWGewDBmhE2xXqlCB+o4sJ9KSZ95tsKgmzp+0aMwqJL5q+8LkoGYopmDoWk7C2V"
    "Eum9oeGdjC5rx3Y65iRQAExICDTcDPjdYM/hXdweDjCm7GFJKpqJdEwVw5pS2xKR5fx6aoTKSTf3ommjBIm9sVLu+ZSEPttov5234lre5eLTzoZlunGKj1Ankes4zv399WO2vk+p6XU9lIfjoSNLrnCL"
    "g25TEhkeNNJ/ghrBv1WDoA+zR4QDGkutuDnCwQt4ul5lFvevEieFK6L+Gi+sxoxb7enl8furj+Avrk1pOVX22orH2lZqC3hKHWLcUz1ys93V8l+1IqPFRy7BDD0892rt4fUvBlD0NFCyaWvva+28i1M7"
    "PAQCNgYDoEwTjL6bKkz9qVaF9PBUF7TY6puMWDua/uVVSytTYF6lrstFr2KgYMa75z5tZ5IsC1GT9ZrH90ggwsV9P1PdB2R4ZFdVoqayThgwb17SYD/0X4gEP6ZQqZL8f1MtwNRfnSKE0N+4MVXBqvY8"
    "QUtVkf9iUdybw7jUAQ8TL8poKZyFCAIPDXST5tUe7AWAzP54KuTiiB19vEfImY9vk26TNNq/GVcfGS75cmqS015SLzVRftmD0g1GealnTH70Hzr7RgSC2YOthV/UNCRAEDNeDIwyMc8ZHyV2Qe7j2zZR"
    "9TF0US6csAkQjOoTNAkoJHHerQHzEnqM4bx2uwmCYYnozhQ7tLb7ESq3JzvMvIEqolmZ/+OpZu5B6UVcL4EGPrbjDfbbqcgTVcvHbedz5n5cs9NKpfg9ICcjDM01VO1AqdQ29MpS6iQxUPIbJd9mIq5W"
    "BMslsDWvo2RreUVPHzaciu+/MpBelObR1rXdH1rV+4s0Sg4W9e26fHtLSzoep6hUmLqm8+QfnlvzCIcbmtvNhTDLd3QaWub+Mc1FB4w5VzU6Qrt1f+HiM10pfUpzrTZHxhbh4vrjetxyNT9bZVmunPTS"
    "sBeYUKW+7yQiChvP9YsDyBI2heDe3aFHujeeLkTTIKaFhvW+DK+kEUNlm18r97TnMxUjMtlvna+tBe9rxFJ/VXujvABpEcqqVMVTdDV/s3U3QCbM8CEBrazOVramipo8i8bltVrnnlZP0bA052GKwHM0"
    "Dg82CkFUZypYL7RPqRyXWOKLvMVx71YyH69EsvgdjeSK4edqE1PB6w855j29iCIv1qos6ZPzyrBGlf7oliTIFXSnOj9G+0gR3qjbFFpbkoLWs2xv8JdPV95cR/+faRd7neFVXI7zaA2dmxtOe5JOD6uk"
    "drcoOLtcpILbRjrk0O1WmIc+HMUmpFhf6S9LLydPBkpVtBGKrwmeI8y8jdGY4zYPOqxBeW+qfsDeq6rJZNwjo6yIu1uV3xJ5H6k1tanw//ADIpvFFEGrMrdBK8C8Ix2zaTE6DqU5j6Zh1JMEq3EN7YCl"
    "n161IOwj533doamsJK7QGk9zzez0hBZ5lczFtFDSSH66mhYtY7shh4T4iPLh5uazIYOApoiHjc16ocPVWQOhLKI5z+EQCFOMveRPnkMMQE1jcmbtrY2Hn0ScxxzliE7T1OzBwzIyjYLIwD8X3N0TRBM5"
    "taSOMkoX3+MGZKqEAOPVUw2tJO/jGuk4N6LLTvypTdeZA9eb3Dy/IIHEyQOSh8zP/AnCFnlMD3WzKvnW/oY9cCMgOvX1JIBncujKNENTFAOVD9n2PAcVfzI+Rduhx666fv/Liqzmj1XdVoT+SQL6sgbF"
    "LJI3wj1vmTQ57p6jcTQefMk6G3f6xzKfqiTom+xBJ1quiNV9qpgIzcnsJtnwfEY3LvZUUigcosCzYs1cqtTdc1stIfPUwNECphK1Os3vd/fCKBaA2CTcUOhYTVkegwcdu66H0Go0QIkTr46uRLOPvw0T"
    "/EWw6bq4JC6V8YhMBCQNHWhWtb3I/D2yT03lw78IL1e5Xp2EG0UhQ3/Hf5D34A0o4dDyj3t+fLaj1rVGI0Jlo24AU8XKlfv3qPYES95oCnDP+ULb7oeEf04J81WhCwuexlO69639s2S9aqD1ISJF3GkM"
    "kfccLX4ayfw9TZaJih6ddqZv5c0MiZHRHClFRXOPulY51c1dkz8u8NbkmH/PoNqFyLye5UuBMvxs3F3a+aIBNiLjjjmMCldF9B8TuM8tROv2rw7U/pjU+2Qv98M1jCdtFipnsPd7ev8zm8JqlpuHu9QD"
    "KfGa+M2xqy0JV/nIubTIEPrDQQLkF2i0PdNpWMwqVzqFMJMJVB6W/YyKeeM8RrAw+y2kUVElXlH+P49dpEuODhCH1R2QuEkdcNCr9yUCa63T+apopjSZRMtrMqCgYdmA2W5N9IQT17ji+QfXlMj/bMGO"
    "nsPHIMfOQBW1lMtGTugt1Z2qv1qq+i21bWxO/9dGpeeqjU8jTOtjcfpkxVJxL9bDWBzG0A7msFt3Q1qIJ3cOCn5ktrqSupFhUB7rPxK2viPNOw/9yBy6wBK92OopwANReY/6sxUiLG0ISaieX3iLdM5R"
    "jz087HWpLdQXfVHqvEKEE7e6YAk+xW64akHsmVAh1AmFLopGT5J+HU/illmV76jW0ZoSC4/1VmX4p+F370it8EqTEzx27qltV+tMWOFNlUaPuCshe3tYgxkXpq+8BdG+fkrhREf21ro7lxn/LYxW19XR"
    "kNhWJmP7aOaPq4fe1OmRG4juP6p9mdv5gV3MXPbEQIuLHoYrNCGZAC6Urcj4hRmRO7xu/v4XduWYr3CcGTE+963hg4fyL5xRJwZHHbthJ5PFrR6mKkpshxejsNdhDzim76hQOGkKDEp0j8XAF1UJUHCJ"
    "Yo72JA/2jArEghMOFWVP2TLb4u6TOvjBkoxVzkOgxD5V8qCXWzi649Jdlky17S2t9lSeci0mmWxV7DtBupfrW8zQ2Kwr7Gr2T7t8qXnr9zPk1fIlt3+UqybM6BgVujKGo/vH5Lqj363bpF902JrYmyOS"
    "y2cP1kJh2yk9Puvkacdr/4iMcaltHaVm/w3TVnA5qGDoU1y+Mu6qJ/ifpDjpsh9Oc+yX15WU9h5ncHhUJgd4+HYX8PVjusG/tb5/kz4ssTx/UUPMyPUfVnssSSvTA+5WNs/468/arKLECEkeEy6LlXV7"
    "Od2I2o2KRDf4oKE/AhiuqTj0PB2BYmuKKRs9KUnErLaMWn6k158jQQi8WN2/KScxSm+wEzDr492aA94elTjOnGMbs3JnF1oj2roJ+ymJSZXtKil4uSIdyviKSKj2oUrxwPvVr5fZimgjS2ZoeSD37LCi"
    "/7rj5bfBbJ3lbtYnZGyUm+T6lJmXSzKIQ7Gq2J2gHohcp7uWrwX+WLqXEe9ERCu3ztutukoUIW4/Wut8D9WAvk0qfA+CZ/hnIjPwiH9ozAn1BJBN89GQp4MHDZ6586C1JFLCPSjNoYrlPfSlTrm70VPz"
    "pGkYNhL5c518eWyhiE3dE9/i9T1B8awKPGuEKomUCRzEHlf8i7FjcPn+1XJl0mIqaten+JqOo+YURMfzYVHlu05J9bwwBSOexE3Kbona8fuNuwWZHd05KmUMqqgOG3X52Gis1XTvGb/BAGBvU5Qsz5qK"
    "a2WZrfZq3vGlztWS21CKpJ+hc8qte08U6NdU0g/3z1Eq+ccQ6FQszi2nKxbQtHnzuFTOHSH2D5Pid5S8Umx4wreC6XmLyJtYpoQKuvywNN66mbGuvfKkrk7Uepouy60uY/71ud5uVRpyWmZkNYNIlFqA"
    "FsE/DdfYnlIhd7qixtYNmRZE9BHvpdlQ93SYzmOekpmY4iLMNYyK3pvxL7ma+C4BMNe29FlPl1PS3bJm9qp7iiqyES1eddLAXWSi+IjWw8Q1cwkZ7GdKB2pIg/lSzEQSiYOfbgZmKrln0Lz0xfI82eGH"
    "h9NnB90bWo66D1xP8rmoSS2vO9RhPRYjosFgzTChTu+2EOgR8P1oTaRpZQNpeE2E2CokfwnHUtlzG/TVvUq2Z/Qz2wVS57IT9r08pydxkoNKX4TuK73zatJ0p7anKwB3o5ujFf4s7sLyoM+PwVRaFGTR"
    "LjvhFMWpMBHNTXlrZovULpL9O8sQ6/D0nWHIaGdmNGpPMo7hz3B8C0xU9z1trHWj4WNZQfizJa3dfkk8LLN1+9y/yTSsmnmqOczhF6oxOWt2N6vmW8PTtXUcZeYyXgaSJiopfahn+Whk4kxJaUg//Rq+"
    "tYwSCS4yfyuNJ3qeJybac2iYacolEMdzNhLWG1sHsHjW9erLNph+QWmREWcpEuIvnnGQ0BV1jIzHPkHPKbbUsQtthlxkUObJRDWqNJaejt+hVuF3lrqw8d/fSTFbZA1r7f1iiWgiGKNszzB/W1Hbuxnp"
    "cMMg0YxBIsN1QUW3RfEBk3kwsZrOLbaOdp7aeR2laO8S7/90g1OeuaO6mK6RfLV03Xjwapq0o4UgAgjDVtlYLYEbIPwdkrC4rfRLRV3VBdc5fXkYI5GPa4K2kLjrNZeEk5oyH4dahv516yPM/XkKwpAR"
    "hcqmL/2jwCmK93G6SieKChM9Ru0nI7pQm3jUlrtY3JH6WTza24xlQj3q4f3cju5TR39oKb75z/88crqlh2/pJr0Vj6rdjUzExdr2CGOvw0VO83QB1S9rUBo1WOhw1QbHxTP/YbNopuGMSc3gcBVAZblT"
    "+U7s0CdKLeSb1fY1vFslBvGAyMDoyMgdGJdc33PqfuoY9YzBgE4oT3MCBCF7x9O3HTBax03ITvPrZQO1iDy5w0VlgjXjWPg0GrzhDs2TsHmGReWzcJGGPGMtlmzppvO40Qhy61RrJN3p+nZvxjVqKk1o"
    "5boNICUB5sjYxHMRlUtQzi68vB4G9I4UCai576FY3R9BDOsH8114x3qnFXAFOu1JCWG5MedPhTEVrS7dIi2qpwcGe/QE7RQuoQruPa6Rhe4Yo4XpNCDg4NIrKp451zWAuuqVB2EdGAZhlZJSYt+gV4dg"
    "M6MH1YZ7tjyiccnI0iPucu98Q5haWd33XTRU18fbLO11kwR9PTSuwYweHoJR30YHPdeJfdsoopyxNdf6BBWc2S0RIeaiQytuJ+UDpsy5KNdI0aqQT3ulxylZcGmYd+RCDgZQHN+Ji+lyNrt05AxI64Gq"
    "EZrgRb5QLxxAa0rRGAv2IbyA6i4muyrpXEukmsXNYRweFI7ri8rUmiFUOsNPjy5UhuARhG4N5Jyn2NmKqF19AdevZ6vUmqqryGeaoEbfHHTxr8U1cyIRI12h/5Jx1CpyJj7stWxbalcIsKrl+oA9w/2k"
    "K7zeZqRI/Aun1l7aGSLTD+c1XZEZ4JF2D48Gmq6pyHXUoYeHHHULgx8LMKHOtELA39e5rXW6l/f251sfYzZRnYLqeJRSW21z7H1JS8kWuIEKHk4AnVDrTpS0EvnKKjmYqP4/dQgky+HWTrPQHrRjJZ83"
    "y1qCIRSTj0m64A43h/Nmum5KjsUqiOIB2z0tox7fuDin+PiKGrf7l4vUxGWcYBbT3xxTymyRr5PynB4ZFH2cdOeZI2jeprbZ6tNaJKrSxg0ecp4BfDefU8GpINrVMJmot13R6OWTfhwJMAnM8lv1BkJb"
    "hstQfUXv+v++rGevvuYVSbRG8R+X2pbgqEUr3MGzu7VQr6c0/WYcFvGN20LLUIVE2pBwolZI2VcVatQ2YfIaV/qEnYggo6+66c3xe6Sw0GQzulGiRA2ERBUhHzZ9SPa75TrPyCupTVitCgNQOZS+XjiU"
    "+888ja54EikKrW9VjKaYPmNxZPFTvWAiAXL8+7cFLfkBPu6Rj9Jt/gq4Otc2ldI6Ae49qwuLpW8MK7vNb3ygKLfXbiGsIIm3HE2Ja2nKvk0uuvWCmCs78QrqIT/ro00rZPEkOV/BktmTE13VuwfZMofN"
    "3UpYwp4ejUQ036qUgT9E4PIkI/fNROaC/qwYSocZHmTdSjGZa2t4Z5MsnK35uzg513FXmTJgqSCtT9aKKEwYivh6Qphc7qwYMmLSjsxzKYRX3+0p/Whj8J5LutKCoSXJvYXuDTDjrcNgpSrXRO17BuS6"
    "QRQZYiTH/egpMcvq131kZN24VmxmR+obCODP6tzBMYOnwhShy3GZ7AYO36xoRl2ZwoJnhnhgj2rME4D3NdRWf7E44U24Qgy8z4DnUr4CS8C8b1AUs0lDvUvAApSrZ3fbDAAKOs6yqdpgKRpMyDY3/dXB"
    "uJ7P7XtcM57GsRrjV55zKt70VdP0hTj/w/LTulRq+5F9rixa4nFXSLo6LVuKI8JVromqRXPp8sc6aT+XnXhG7nxbfLMs9TQAduura7lF1wQIbJMlPYbYKhI0LBBkFiT91QnKFCmG8OPGKq+v//Sdlp7P"
    "r9Fphq9gKyQvjJ3/lKuVli6lMQ1s1eFDdnwy7c4QlO12JcTXFco4UonyahoqgEOma8IzXJwFzW+SOQUqShtPKk47rK+r8rkelYrpzmCmIBK3t/69xizmEg4o14WGre38+5eDNgaOKHE2nHkbBSEAsyJ2"
    "dSmSGf7ufJ5Nerik6mt5MjXFw1fba1RccVoN/s0w9Tq3xNfd1GsJpzRibebqP+KtgRX4BGif1LmT+Ch0oWHrwSyPOkExwiaiY+dRp2NaZDyJEinln8Gd+S41Rp/z8RRViivcPGxSqA7RYdpV5hzMwKkP"
    "94fpHHzHLOCEN+6TLdR6PSrk9jVM0zxDeqmjPHZKajbnET5gzZWJqyuSHtdc6n0/HvDovl3Pay+WPeU2AeUqkBWQzlTez+nhM9caarl5eK9alP2aC+7LnqbQU9toMnOdcsEVnOjJ3TFZ/NNo4eJ5fVmA"
    "b9aYGAN5OWgdptcnbtt3AbywQg+ox5w8wq1aJuTA5kKACG/fs6QdcxnLnbaeleA+IFfnJnRvrg9Hp0+WsZ3OVuxh14iqp8xSF96ouX/5V7L2XTa+AmivPcaTRVZudCweD+eCW8mkxKhcrWKIhJaMypPo"
    "08rmriRGOJBC7U7Vcx3mXtXj8AC8GM0EJQR7ncfPuewiO3U/OpvDPSj7mg5LG8peZ0verFXXtZW0HDhQwo+vfuPDN5/k0gnPI039TEQt7S7pq4Sf48qNmdw8t71UfsjKb7xinbJBWebbtV8yju4iAKlx"
    "3c7XCz9iMiaxpmOwAeJ7zzoKD5bJe2dGZdvMI59rc0lcHcpCWjb9DLmzrKTHlk/sq+ALBMB0scVBZcikx+dYrgu+6p2q3kID21T10Lx++5pKUyfctXXUmF3RxETYDvbCk5ZwFrWp4003CSyddkoiHV/h"
    "ZDGpOsx8NwZbf5t+PHSpFn3aGVQAcTD7+ujuszGoZwVQ1uGL7iPLtOZaJ64MX8n9UJAal5g43FyyF6Y4+dpnz7kZfGeHwzXiqc4lk67eQN5XMtXhYx5zY1MG7XchfbbnztaLPjkzBSjem3oRsv7m+UE7"
    "2EQdyRUrGMBax9VZfqsvYtAgSGjNnadH7jiwBmbPhIOM/wFrso1nuTqtjU0jMrpelvqXwpbhL1m2sqgm46i7UxTBc/93h1v5147NDTEvDYI7LI394Ukhl8zPv/DBNgs38rvGQbDFpNuqaK1lkqTDLpjy"
    "dBqENsNVthSJ9djfI0GixAxrNC77UHuI/tPTfkdrGttxxRYNgJyf83H7RJde5dmSXWXCrJvuImT3yDHf3R1jrYP/7Mba+fT4bsR7mTcNJ+A0wHOtH21mOFsw4x4cDwpzM+PSpx2JTgMdVSdyGX5ZPIOS"
    "LsKvzBbkxI6MsxUVe0Y95MrJIV08XxK11k96D6wZ3Oq/1SsM+6tffb8uGCjXQCrWY5vrZKHisbzuyrjUCTZibsLlEjDfkOnQ1k4e9uwqkG5ecZfO8uE2hlt6QA4P83H1Rw3XgK6BXJfEzsOf//UsRwu8"
    "hSz0eFnP4wEQSkutCLU5f/DAmmuyOoN00gvgXkHKi9ek2eb4yf3bnuGlBCZKCaZehBIY3f+SObyc2ockPc+/de6OW76Lwx4I8F6vBH36UmdD8nRneIyYUXluFc6lD+vDfs6FhfUqZ/rr+noP+vDK3Ul9"
    "RiavVYDNg8ye74fMLor14hmdpgUDn+hFI+enAS31xXIhgzRzWfK7MmW/r7OeiDy2p3KN+n5fFwKYsEhLkDN4F0rKP9G0Z3J7dKpFaF89CXKxtqu3JucqC9+u+o/JKplmmivGHJmVXjB6zlKZWuatjXvU"
    "SHqnxgsXthoIPpB91H72lMbdKsOsfukmtmH6N0bILMEe9VgmqLDTr7ixKFyjL4Y49uA6d6GOsYCltuUdl6Y9vdu+k8TN8tPkteIqKF8sUHODUge/k+2Pg+/1iDSMVlF7/5vHjnKdHediocGDK6F8M/Gq"
    "0idFUBck3cm+fLrGwk3u78a9+SIYRbgl5cOMXU8HsyPxY7+Ik5SzrTyy+kbQkLvMfLNeVDimkFSgbvN+kWo5kgYG/Y5+nfj9JWOoXIV7ymUfrftDB99N4mY9+BQY2y7iLxJB1y/r5CXthvCAeNPcKsrM"
    "tbZnEnOdDSPtkcOmgVW9YxFkJ7dC37SsYjx87fqFv9ytUYe/VLFN6wIHesXdnfbqiByOWpxxk4lLs07Kay3iSjzccFJn55Ileahf7mjNxPIp2Jdpi5tr/PB6EaCfL48gcW+E7/obUr9+/299sVyft/q6"
    "SLfllX9Xt5Q6Ni8tbaVejgAx+U6jtufRhO1EkpW5Ye6DZIg7GIh92H0jQlsnnZknYPaAErrvZY/XPJc9EKpvfc/mXvV6DXc1+JJinQGKndZJptv4rX5Xi633rTR1MHA6fqquV14A8Oh74SjTaPHrdXQE"
    "aiasdL5TBIoB3mF0aSJEMN1qZB6578nt5q+vhurFNRQzTPXoc3068esBk55CpQY3RIDINvYfjw53vgQYEn4Lj5gmFmX54uDdDyLfFQncYRFgxkTqZbnVyNMW0TTW+7xpnfpp06tKppMY0X08ZIcmSCNY"
    "ovZWByneXck+aSaF/qiSpj6dyKHuqKI5B6PKXi7i6F/KRWz2RjguXzqRoVY4cyk5p+Xp6t3MZ9V9/l7nRHCyKNIXtFjE7BvXXLoLMHOqPmCvf0/TiGc8873eBiSumqkHlifnujkk007+ELOaOrymdbjt"
    "U4XY1fdqXbf+Dm48/+OOBMYh2f2DsoVh2i2zHyyxjcoXypHVdaPY6PCLeKwuohbi17dsilduy/+b1VLcD53G2VSY6pz2ktk5Vdbry4UYq3yjNT96Pvs7E+4iBJxZkRbDLR7pZLVqTFKXH/OEubdLef6H"
    "m70Q/NZiilUJHkiBXX8nEMBL2telD2G67knyOH+otHBJLgfI/WdNPxYiuCmlszhE9j5lJKOCttMefUm7r6m5+UrIwzoo/r3OiTqPC59lAH+5Bs0ZsHiKvq8+1DKNV4eYOcuujdTqUk8KafSZDADrgDI3"
    "imcG0H26Kd39/VInIlOecupkvpA5LSAQ3Cjzh+qd3LXsf9AB6ym9NEScbru3SOZgPlpm+7t5WkfUipw6Med7dWSp12fUll1EES+IEyqdCRHB8oxsskt05q2rfnfYiSHH3TY/RR6JqD0zyXN9X4xL0hhu"
    "tDwZlkGPze/n4YwFRZgRvZvEPtQVYJzqQCydLrdl14usK1qtNwV7pIx8NS0o507+kqqdG01EcNOzONl46QYTFkptlOYea0wyQkhdGndPqkvZBdeX9Neq+7Ahpcrycgbc2e4bL12g0v+WOupwM8NNmNDq"
    "aXm67f8A1rn+7g=="
)

def _uncensor_fold(t):
    """Confident-only uncensoring for identity comparison: censored forms
    fold to their plain word ("B*tch", "B\uFF0Atch" and "Bitch" all normalize
    to the same stem) so the on-disk skip check keeps matching after the
    one-time cleanup renames a file. Ambiguous fragments are left as they
    are — the fold must stay deterministic, so no user input can change
    matching between runs."""
    return uncensor_title(t)[0]


# --- scyt_match rewiring (clean_core pattern) ---------------------------------
# F1 extracted the 24 matcher defs + 31 consts from the region above into
# scyt_match.py verbatim. When the module is present, every name it defines
# replaces the in-file copy (identical code), so the GUI's clean-cats
# checkboxes and the router share ONE module state (_CLEAN_CATS,
# _WORDS_CACHE, _CURATED_RX, ...). The in-file defs stay as the fallback
# when the import failed. The module refs scyt_match imports itself (os,
# re, sys, ...) are skipped — the .pyw has its own. recheck_localized_titles
# stays in-file (it was never extracted).
if _sm is not None:
    _SM_SKIP = {"os", "re", "sys", "base64", "zlib", "unicodedata", "_cc"}
    for _n in dir(_sm):
        if _n.startswith("__") or _n in _SM_SKIP:
            continue
        globals()[_n] = getattr(_sm, _n)


def _file_title(path):
    """Title tag of an audio file, falling back to its filename stem."""
    try:
        import mutagen
        e = mutagen.File(path, easy=True)
        if e is not None and e.tags is not None:
            t = (e.get("title") or [None])[0]
            if t and str(t).strip():
                return str(t)
    except Exception:                                          # noqa: BLE001
        pass
    return os.path.splitext(os.path.basename(path))[0]


def _preview_track_row(title, cleaned):
    """The review-window entry for one would-download track: what cleaning
    would do to its title — free-dl markers first, then censored words
    repaired on the already-cleaned title (the same order run() applies, so
    the prediction matches the real pass). Asks are flagged, never predicted
    as changes: the "which word?" popup settles those at download time."""
    final = cleaned if cleaned != title else title
    try:
        uc_new, uc_asks = uncensor_title(final)
    except Exception:                                          # noqa: BLE001
        uc_new, uc_asks = final, []
    return {"title": title, "cleaned": cleaned, "rename": cleaned != title,
            "uc": uc_new if uc_new != final else None,
            "asks": bool(uc_asks)}


def _title_diff_segments(before, after):
    """Split a title into (text, kind) runs for a fixer-style before → after
    view: "eq" unchanged, "del" removed from the old title, "ins" added to the
    new one.  Pure function — the caller styles the runs.  Character-level
    diff so a single repaired letter stays readable instead of swapping whole
    words."""
    sm = difflib.SequenceMatcher(None, before, after, autojunk=False)
    bseg, aseg = [], []
    for tag, a1, a2, b1, b2 in sm.get_opcodes():
        if tag == "equal":
            bseg.append((before[a1:a2], "eq"))
            aseg.append((after[b1:b2], "eq"))
        elif tag == "delete":
            bseg.append((before[a1:a2], "del"))
        elif tag == "insert":
            aseg.append((after[b1:b2], "ins"))
        else:                                     # replace
            bseg.append((before[a1:a2], "del"))
            aseg.append((after[b1:b2], "ins"))
    return bseg, aseg


def _wrap_lines(text, font, width_px):
    """Approximate how many visual lines `text` needs when word-wrapped at
    width_px with `font` — the greedy wrap a Text widget performs.  Used only
    as a fallback when a widget cannot be measured yet (bbox returns None)."""
    if width_px <= 0:
        return max(1, len(text) // 78 + 1)
    lines, cur = 1, ""
    for word in text.split(" "):
        trial = f"{cur} {word}" if cur else word
        if font.measure(trial) <= width_px:
            cur = trial
            continue
        lines += 1
        cur = word
        word_w = font.measure(word)
        if word_w > width_px:
            lines += int(word_w / width_px)
    return lines


def _scan_uncensor_file(path, folder):
    """Dry-run one audio file: the plan entry, or None when its title tag is
    clean, missing or unreadable. Mirrors collect_freedl_plan's entry shape —
    action is "rename", "delete" (a byte-identical clean copy exists),
    "tagfix" (clean name taken) or "ask" (only ambiguous fragments, resolved
    in the chooser popup) — plus an "asks" list per entry. Nothing is
    modified. Shared by the folder-wide scan and the worker's end-of-run
    pass over the files this run downloaded."""
    try:
        import mutagen
        f = mutagen.File(path)
        e = mutagen.File(path, easy=True)
        if f is None or e is None or f.tags is None or e.tags is None:
            return None
        old = (e.get("title") or [None])[0]
        if not old:
            return None
        new, asks = uncensor_title(old)
        title_changed = new != old
        if not title_changed and not asks:
            return None
        name = os.path.basename(path)
        action = "ask"
        if title_changed:
            ext = os.path.splitext(name)[1]
            safe = re.sub(r'[<>:"/\\|?*\x00-\x1f]', "", new).strip().rstrip(".")
            target = os.path.join(os.path.dirname(path), safe + ext) if safe else None
            if target and os.path.exists(target) and target != path:
                try:
                    same = os.path.getsize(target) == os.path.getsize(path)
                except OSError:
                    same = False
                action = "delete" if same else "tagfix"
            elif safe:
                action = "rename"
            else:
                action = "tagfix"   # restored title unusable as filename
        for a in asks:
            a["title"] = old
            a["path"] = path
        return {"path": path, "folder": folder, "old": old,
                "new": new if title_changed else None,
                "action": action, "asks": asks}
    except Exception:                                          # noqa: BLE001
        return None


def apply_uncensor_plan(entries):
    """Execute a censor plan (entries from _scan_uncensor_file): retag/rename files and drop
    byte-identical duplicates (same rule as the free-dl cleaner). "ask"
    entries change nothing here — the ambiguity chooser handles them. Every
    entry gets a "final_path" stamp (None when deleted) so the chooser can
    retag files this pass renamed. Returns counts."""
    c = {"renamed": 0, "tagged": 0, "deleted": 0, "errors": 0}
    for ent in entries:
        path = ent["path"]
        ent["final_path"] = None
        try:
            if ent["action"] == "delete":
                os.remove(path)
                c["deleted"] += 1
                continue
            if ent["action"] == "ask":
                ent["final_path"] = path
                continue
            import mutagen
            f = mutagen.File(path)
            if f is None or f.tags is None:
                c["errors"] += 1
                continue
            new = ent.get("new")
            if new:
                tn = type(f).__name__
                if tn == "MP3":
                    import mutagen.id3 as i3
                    f["TIT2"] = i3.TIT2(encoding=3, text=new)
                elif tn == "MP4":
                    f["\u00a9nam"] = new
                else:
                    f["title"] = new
                f.save()
            if ent["action"] == "rename" and new:
                ext = os.path.splitext(path)[1]
                safe = re.sub(r'[<>:"/\\|?*\x00-\x1f]', "", new).strip().rstrip(".")
                target = os.path.join(os.path.dirname(path), safe + ext)
                if safe and target != path and not os.path.exists(target):
                    os.rename(path, target)
                    ent["final_path"] = target
                    c["renamed"] += 1
                    continue
                if os.path.exists(target) and target != path:
                    # Appeared between scan and apply — same rule as the
                    # free-dl cleaner: drop byte-identical duplicates.
                    try:
                        if os.path.getsize(target) == os.path.getsize(path):
                            os.remove(path)
                            c["deleted"] += 1
                            continue
                    except OSError:
                        pass
            ent["final_path"] = path
            c["tagged"] += 1
        except Exception:                                      # noqa: BLE001
            c["errors"] += 1
    return c


def clean_freedl_names(paths):
    """Rename files a download run just created whose title tag carries
    free-dl markers: retag the cleaned title and rename the file to match
    (filename skipped on collision). Only the files in `paths` are ever
    modified — a pre-existing file is compared against at most, never
    touched. Returns (renamed_count, live_paths): live_paths is the input
    minus the files this pass deleted, with renamed files swapped for their
    new names, so later passes in the same run keep operating on real files
    instead of silently skipping renamed tracks."""
    try:
        import mutagen
    except ImportError:
        return 0, list(paths)
    n = 0
    live = []
    for path in paths:
        ext = os.path.splitext(path)[1].lower()
        if ext not in AUDIO_EXTS:
            live.append(path)
            continue
        try:
            f = mutagen.File(path)
            e = mutagen.File(path, easy=True)
            if f is None or f.tags is None or e is None or e.tags is None:
                live.append(path)
                continue
            cur = (e.get("title") or [None])[0]
            if not cur:
                live.append(path)
                continue
            new = clean_freedl_title(cur)
            if new == cur:
                live.append(path)
                continue
            tn = type(f).__name__
            if tn == "MP3":
                import mutagen.id3 as i3
                f["TIT2"] = i3.TIT2(encoding=3, text=new)
            elif tn == "MP4":
                f["©nam"] = new
            else:
                f["title"] = new
            f.save()
            safe = re.sub(r'[<>:"/\\|?*\x00-\x1f]', "", new).strip().rstrip(".")
            target = os.path.join(os.path.dirname(path), safe + ext)
            if os.path.exists(target) and target != path:
                # Clean title already on disk: this fresh download is a
                # duplicate of the kept file — drop it when byte-identical,
                # otherwise keep it (tag fixed, name kept) untouched. Only
                # the fresh file is ever deleted; the kept one stays.
                try:
                    if os.path.getsize(target) == os.path.getsize(path):
                        os.remove(path)
                        continue            # dropped — no longer a live file
                except OSError:
                    pass
                live.append(path)
                continue
            if not safe:
                live.append(path)
                continue                                    # tag fixed, name kept
            os.rename(path, target)
            n += 1
        except Exception:                                  # noqa: BLE001
            live.append(path)      # the file is on disk under its old name
    return n, list(dict.fromkeys(live))   # deduped: one scan per real file


def retag_rename(path: str, new_title: str) -> bool:
    """Set one audio file's title tag and rename the file to match.
    Returns True when the rename happened (tag-only on collision)."""
    try:
        import mutagen
        f = mutagen.File(path)
        if f is None or f.tags is None:
            return False
        tn = type(f).__name__
        if tn == "MP3":
            import mutagen.id3 as i3
            f["TIT2"] = i3.TIT2(encoding=3, text=new_title)
        elif tn == "MP4":
            f["©nam"] = new_title
        else:
            f["title"] = new_title
        f.save()
    except Exception:                                          # noqa: BLE001
        return False
    try:
        ext = os.path.splitext(path)[1]
        safe = re.sub(r'[<>:"/\\|?*\x00-\x1f]', "", new_title).strip().rstrip(".")
        target = os.path.join(os.path.dirname(path), safe + ext)
        if os.path.exists(target) and target != path:
            # Identical file already on disk: drop the duplicate instead of
            # leaving a junk-named twin; different bytes → keep as-is (tagged).
            try:
                if os.path.getsize(target) == os.path.getsize(path):
                    os.remove(path)
            except OSError:
                pass
            return False
        if not safe:
            return False
        os.rename(path, target)
    except OSError:
        return False      # locked or renamed away between scan and apply
    return True


# --------------------------------------------------------------------------- #
#  free-dl folder cleaner: scan + preview + apply. The cleaner may ONLY touch
#  the app's own playlist folders — never any other folder on the PC.
# --------------------------------------------------------------------------- #
def playlist_folders(cfg, title_cache=None):
    """The folders the app's playlist downloads write to — the only folders
    the free-dl cleaner may scan. Mirrors the resolution in App.start()
    (name sanitising, " (2)" collision suffix, absolute/relative folder
    override), deduped, in playlist order. Blank playlist names resolve the
    way the downloader resolves them — to the set's SoundCloud title — taken
    from the entry's persisted "sc_title" or the live title cache (url ->
    title); without either, the generic name stands."""
    base = cfg.get("folder") or ""
    out, used_names = [], set()
    for p in cfg.get("playlists") or []:
        raw = p.get("name") or ""
        if not raw.strip():
            raw = (p.get("sc_title")
                   or (title_cache or {}).get(p.get("url") or "", "")
                   or "")
        base_name = App.safe_folder_name(raw)
        name, n = base_name, 2
        while name.casefold() in used_names:
            name, n = f"{base_name} ({n})", n + 1
        used_names.add(name.casefold())
        pf = (p.get("folder") or "").strip()
        if not pf:
            sub = os.path.join(base, name)
        elif os.path.isabs(pf):
            sub = pf
        else:
            sub = os.path.join(base, pf)
        if sub not in out:
            out.append(sub)
    return out


def collect_freedl_plan(folders, album=False, censor=False):
    """Dry-run scan: every file the cleaner would change in `folders`.

    Entry: {"path", "folder", "old", "new", "action", "album_drop", "asks"} —
    action is "rename" (retag + rename), "delete" (a byte-identical clean
    copy already exists), "tagfix" (title fixed, name kept), "ask" (only
    ambiguous censor fragments, resolved in the chooser popup) or "tags"
    (album-junk cleanup only, when album=True). When `censor` is on, each
    free-dl-cleaned title also goes through uncensor_title, so confident
    censor repairs ride along and ambiguous ones land in "asks". Already-
    clean files are not listed. Nothing is modified."""
    try:
        import mutagen
    except ImportError:
        return []
    plan = []
    for folder in folders:
        if not os.path.isdir(folder):
            continue
        for root, _dirs, files in os.walk(folder):
            for name in files:
                path = os.path.join(root, name)
                if os.path.splitext(name)[1].lower() not in AUDIO_EXTS:
                    continue
                try:
                    f = mutagen.File(path)
                    e = mutagen.File(path, easy=True)
                    if f is None or e is None or f.tags is None or e.tags is None:
                        continue
                    old = (e.get("title") or [None])[0]
                    base = clean_freedl_title(old) if old else None
                    asks = []
                    if censor and base:
                        new, asks = uncensor_title(base)
                    else:
                        new = base
                    album_drop = ([k for k in f.keys()
                                   if k.lower() in DROP_KEYS
                                   or k.lower().startswith(DROP_PREFIXES)]
                                  if album else [])
                    title_changed = bool(new) and new != old
                    for a in asks:
                        a["title"] = old
                        a["path"] = path
                    if not title_changed and not album_drop and not asks:
                        continue
                    action = "tags"
                    if title_changed:
                        ext = os.path.splitext(name)[1]
                        safe = re.sub(r'[<>:"/\\|?*\x00-\x1f]', "", new).strip().rstrip(".")
                        target = os.path.join(root, safe + ext) if safe else None
                        if target and os.path.exists(target) and target != path:
                            try:
                                same = os.path.getsize(target) == os.path.getsize(path)
                            except OSError:
                                same = False
                            action = "delete" if same else "tagfix"
                        elif safe:
                            action = "rename"
                        else:
                            action = "tagfix"       # cleaned title unusable as filename
                    elif asks and not album_drop:
                        action = "ask"
                    plan.append({"path": path, "folder": folder, "old": old,
                                 "new": new if title_changed else None,
                                 "action": action, "album_drop": album_drop,
                                 "asks": asks})
                except Exception:                              # noqa: BLE001
                    continue
    return plan


def apply_freedl_plan(entries, delete_dupes=True):
    """Execute a collect_freedl_plan() result. delete_dupes=False keeps
    byte-identical duplicates (only their tags get fixed). Returns counts."""
    c = {"renamed": 0, "deleted": 0, "tagfixed": 0, "album_cleaned": 0, "errors": 0}
    for ent in entries:
        path = ent["path"]
        ent["final_path"] = None
        try:
            if ent["action"] == "delete" and delete_dupes:
                os.remove(path)
                c["deleted"] += 1
                continue
            renamed = False
            if ent.get("new") or ent.get("album_drop"):
                import mutagen
                f = mutagen.File(path)
                if f is None or f.tags is None:
                    c["errors"] += 1
                    continue
                if ent.get("new"):
                    tn = type(f).__name__
                    if tn == "MP3":
                        import mutagen.id3 as i3
                        f["TIT2"] = i3.TIT2(encoding=3, text=ent["new"])
                    elif tn == "MP4":
                        f["©nam"] = ent["new"]
                    else:
                        f["title"] = ent["new"]
                dropped = False
                for k in ent.get("album_drop") or []:
                    if k in f:
                        del f[k]
                        dropped = True
                f.save()
                if dropped:
                    c["album_cleaned"] += 1
            if ent["action"] == "rename" and ent.get("new"):
                ext = os.path.splitext(path)[1]
                safe = re.sub(r'[<>:"/\\|?*\x00-\x1f]', "", ent["new"]).strip().rstrip(".")
                target = os.path.join(os.path.dirname(path), safe + ext)
                if safe and target != path and not os.path.exists(target):
                    os.rename(path, target)
                    renamed = True
                    ent["final_path"] = target
                    c["renamed"] += 1
                elif os.path.exists(target) and target != path:
                    # Appeared between scan and apply — same rule as the
                    # post-download cleaner: drop byte-identical duplicates.
                    try:
                        if delete_dupes and os.path.getsize(target) == os.path.getsize(path):
                            os.remove(path)
                            c["deleted"] += 1
                            continue
                    except OSError:
                        pass
            if ent.get("final_path") is None:
                ent["final_path"] = path
            if ent.get("new") and not renamed:
                # title tag fixed but the file was kept (tagfix / duplicate
                # that the user chose not to delete)
                c["tagfixed"] += 1
        except Exception:                                      # noqa: BLE001
            c["errors"] += 1
    return c


# --------------------------------------------------------------------------- #
#  startup auto-update (yt-dlp via pip, ffmpeg via BtbN builds)
# --------------------------------------------------------------------------- #
LOCAL_FFMPEG_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "ffmpeg")


def _ver_key(v):
    """Numeric sort key for version strings like '2025.06.30' or 'n8.0'."""
    return tuple(int(p) for p in re.findall(r"\d+", v or ""))


def _ffmpeg_version_of(exe):
    """First-line version token of an ffmpeg binary, '' when unprobeable."""
    try:
        r = subprocess.run([exe, "-version"], capture_output=True, text=True,
                           timeout=15,
                           creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        first = (r.stdout or "").splitlines()[0] if r.stdout else ""
        m = re.search(r"version (\S+)", first)
        return m.group(1) if m else ""
    except Exception:                                          # noqa: BLE001
        return ""


def _is_dev_ffmpeg(v):
    """True for git/nightly/date/master builds: those the user manages
    themselves, so the auto-updater must never replace them. BtbN release
    builds are numbered like 'n9.1-54-g…-20261217' — the -g<hash> suffix is
    normal build provenance, not a dev marker; master builds use 'N-<num>'."""
    v = v or ""
    if re.match(r"n\d", v, re.IGNORECASE):
        return False          # BtbN release numbering, e.g. n9.1-…
    return bool(re.search(r"(-git|nightly|master|N-\d+|\d{4}-\d{2}-\d{2})", v))


def check_update_ytdlp(log):
    """Compare the installed yt-dlp against PyPI; upgrade in the background
    when a newer release exists. The running process keeps its loaded copy —
    the new version applies on the next launch. Always logs the outcome."""
    import urllib.request
    try:
        import yt_dlp.version
        cur = yt_dlp.version.__version__
    except Exception:                                          # noqa: BLE001
        log("yt-dlp update check failed — yt-dlp is not importable.")
        return
    try:
        req = urllib.request.Request("https://pypi.org/pypi/yt-dlp/json",
                                     headers={"User-Agent": "Mozilla/5.0"})
        with urllib.request.urlopen(req, timeout=8) as r:
            latest = json.load(r)["info"]["version"]
    except Exception:                                          # noqa: BLE001
        log("yt-dlp update check failed — PyPI unreachable (offline?).")
        return
    if not latest:
        log("yt-dlp update check failed — PyPI returned no version info.")
        return
    if _ver_key(latest) <= _ver_key(cur):
        log(f"yt-dlp {cur} — up to date.")
        return
    log(f"Updating yt-dlp {cur} → {latest}…")
    try:
        r = subprocess.run([sys.executable, "-m", "pip", "install", "--upgrade", "yt-dlp",
                            "--quiet", "--disable-pip-version-check"],
                           timeout=300, capture_output=True,
                           creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        log(f"yt-dlp updated to {latest} — applies on next launch (this session "
            f"keeps the loaded copy)."
            if r.returncode == 0 else f"yt-dlp update failed (exit {r.returncode}).")
    except Exception as exc:                                    # noqa: BLE001
        log(f"yt-dlp update failed: {exc}")


def check_update_ffmpeg(log, current_exe):
    """Keep an app-managed ffmpeg\\ folder current: when the running binary is a
    plain release build and BtbN offers a newer stable, download it into the app
    folder (the next launch prefers it). Dev/git builds are user-managed and
    left alone. Always logs the outcome."""
    cur = _ffmpeg_version_of(current_exe) if current_exe else ""
    if not cur:
        log("ffmpeg update check skipped — no ffmpeg binary found.")
        return
    if _is_dev_ffmpeg(cur):
        log(f"ffmpeg {cur} — dev/git build, managed by you: left as is.")
        return
    try:
        import urllib.request
        req = urllib.request.Request(
            "https://api.github.com/repos/BtbN/FFmpeg-Builds/releases/latest",
            headers={"User-Agent": "Mozilla/5.0"})
        with urllib.request.urlopen(req, timeout=8) as r:
            rel = json.load(r)
    except Exception:                                          # noqa: BLE001
        log("ffmpeg update check failed — GitHub unreachable (offline?).")
        return
    tag = rel.get("tag_name") or ""
    # BtbN's /releases/latest is a rolling "Auto-Build <date>" release that
    # bundles every current build. Pick the newest *stable* win64-gpl asset by
    # (line version, build number) from its name. Two namings occur:
    #   ffmpeg-n9.1-69-g8cae55430e-win64-gpl-9.1.zip   (current: -<n>-g<hash>)
    #   ffmpeg-n9.1-latest-win64-gpl-9.1.zip           (older: -latest-)
    # Master zips (ffmpeg-N-131092-…-win64-gpl.zip — no line version after
    # the n, no -<version> suffix) never match the pattern below.
    cands = []
    for a in rel.get("assets", []):
        m = re.search(r"ffmpeg-n(\d+(?:\.\d+)*)(?:-(\d+)-g[0-9a-f]+|-latest)?"
                      r"-win64-gpl-(\d+(?:\.\d+)*)\.zip$", a["name"])
        if m:
            ver = m.group(1) + (f"-{m.group(2)}" if m.group(2) else "")
            cands.append((_ver_key(m.group(1)), int(m.group(2) or 0), ver, a))
    if not cands and re.match(r"n?\d", tag):        # older versioned-release layout
        asset = next((a for a in rel.get("assets", [])
                      if a["name"].endswith("win64-gpl.zip")), None)
        if asset:
            cands = [(_ver_key(tag), 0, tag.lstrip("n"), asset)]
    if not cands:
        log("ffmpeg update check failed — no usable BtbN release asset found.")
        return
    cands.sort(key=lambda c: (c[0], c[1]))
    key, commits, ver, asset = cands[-1]
    # The installed build carries the same lineage: n9.1-54-gc04ebf51dc-20261217
    # is line 9.1, build 54. Compare (line, build), not just the line: BtbN
    # ships several builds per line and 9.1-69 is newer than 9.1-54. Builds
    # without a number (plain "8.0.1") count as build 0.
    cm = re.match(r"n?(\d+(?:\.\d+)*)(?:-(\d+)-g[0-9a-f]+)?", cur, re.IGNORECASE)
    cur_key = _ver_key(cm.group(1)) if cm else _ver_key(cur)
    cur_build = int(cm.group(2)) if cm and cm.group(2) else 0
    if (key, commits) <= (cur_key, cur_build):
        log(f"ffmpeg {cur} — up to date.")
        return
    log(f"Updating ffmpeg {cur} → {ver}…")
    import tempfile
    import zipfile
    tmp = tempfile.mkdtemp(prefix="ffupd_")

    def _fetch_to(url, dest):
        # urlretrieve has no timeout: a stalled connection would hang the
        # updater (and its log line) forever. 60s is generous for a zip.
        req = urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"})
        with urllib.request.urlopen(req, timeout=60) as r, open(dest, "wb") as f:
            shutil.copyfileobj(r, f)

    try:
        zip_path = os.path.join(tmp, "ffmpeg.zip")
        _fetch_to(asset["browser_download_url"], zip_path)
        # Verify the zip against the checksums.sha256 BtbN publishes with every
        # release before unpacking it: catches truncated downloads and closes
        # the (small) supply-chain gap of installing an unverified binary.
        import hashlib
        expected = ""
        sum_asset = next((a for a in rel.get("assets", [])
                          if a["name"].lower() == "checksums.sha256"), None)
        if sum_asset:
            try:
                cs_path = os.path.join(tmp, "checksums.sha256")
                _fetch_to(sum_asset["browser_download_url"], cs_path)
                with open(cs_path, encoding="utf-8") as f:
                    for line in f:
                        parts = line.split()
                        if len(parts) >= 2 and parts[1].lstrip("*") == asset["name"]:
                            expected = parts[0].lower()
                            break
            except Exception:                                      # noqa: BLE001
                expected = ""
        if expected:
            h = hashlib.sha256()
            with open(zip_path, "rb") as f:
                for chunk in iter(lambda: f.read(1 << 20), b""):
                    h.update(chunk)
            if h.hexdigest() != expected:
                log("ffmpeg update FAILED checksum verification — download is "
                    "corrupt or was tampered with; keeping the old binary.")
                return
        else:
            log("Note: no published checksum for this asset — installing unverified.")
        with zipfile.ZipFile(zip_path) as z:
            for n in z.namelist():
                for exe in ("bin/ffmpeg.exe", "bin/ffprobe.exe"):
                    if n.endswith(exe):
                        os.makedirs(LOCAL_FFMPEG_DIR, exist_ok=True)
                        out = os.path.join(LOCAL_FFMPEG_DIR, os.path.basename(n))
                        with z.open(n) as src, open(out, "wb") as dst:
                            shutil.copyfileobj(src, dst)
        ok = all(_ffmpeg_version_of(os.path.join(LOCAL_FFMPEG_DIR, e))
                 for e in ("ffmpeg.exe", "ffprobe.exe"))
        if ok:
            log(f"ffmpeg updated to {ver} — applies on next launch (folder: ffmpeg\\).")
        else:
            log("ffmpeg update failed verification — keeping the old binary.")
    except Exception as exc:                                    # noqa: BLE001
        log(f"ffmpeg update failed: {exc}")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# --------------------------------------------------------------------------- #
#  per-playlist download memory (yt-dlp archive + on-disk seeding)
#  Each playlist's archive is "archive.txt" inside its own music folder — it
#  travels with the music, survives renames, and can never be shared between
#  folders. The old central "archives\" folder beside the app was merged into
#  those per-folder files and is no longer read or written.
# --------------------------------------------------------------------------- #
# The SoundCloud worker and the YouTube retry worker read/append/rewrite the
# same archive files concurrently; serialize every file operation so a
# read-modify-write (drop_archive_line) can't clobber the other thread's
# append or load a half-written file.
_ARCHIVE_LOCK = threading.Lock()


def load_archive_ids(path):
    """Read a yt-dlp download archive. Lines look like '<extractor> <id>'."""
    ids = set()
    try:
        with _ARCHIVE_LOCK, open(path, encoding="utf-8") as fh:
            for line in fh:
                line = line.strip()
                if line:
                    ids.add(line)
    except OSError:
        pass
    return ids


def archive_id_for(entry):
    """The archive line yt-dlp would write for this playlist entry."""
    ext = (entry.get("extractor_key") or entry.get("ie_key") or "").lower()
    if not ext:
        url = entry.get("url") or ""
        if "soundcloud.com" in url:
            ext = "soundcloud"
        elif "youtube.com" in url or "youtu.be" in url:
            ext = "youtube"
    vid = entry.get("id")
    return f"{ext} {vid}" if ext and vid else None


def drop_archive_line(path, line):
    """Remove one '<extractor> <id>' line from a yt-dlp archive file so a
    track whose file was deleted can be downloaded again on the next run."""
    with _ARCHIVE_LOCK:
        try:
            with open(path, encoding="utf-8") as fh:
                lines = fh.read().splitlines()
        except OSError:
            return False
        kept = [ln for ln in lines if ln.strip() != line.strip()]
        if len(kept) == len(lines):
            return False
        try:
            # Write to a temp file and swap: a kill mid-write leaves the old
            # archive intact instead of an empty/half-written one.
            tmp = path + ".tmp"
            with open(tmp, "w", encoding="utf-8") as fh:
                fh.write("\n".join(kept))
                if kept:
                    fh.write("\n")
            os.replace(tmp, path)
            return True
        except OSError:
            try:
                os.remove(tmp)
            except OSError:
                pass
            return False


def append_archive(path, line):
    """Record a finished download in a playlist archive file."""
    try:
        with _ARCHIVE_LOCK, open(path, "a", encoding="utf-8") as fh:
            fh.write(line + "\n")
    except OSError:
        pass


def _norm_stem(t):
    """Filename-stem key for the on-disk skip check. Folds accents and
    lookalikes exactly like _identity_tokens does (NFKD, strip combining
    marks, casefold, hand-mapped ø/æ/đ/ł/þ/ę/…) before keeping alphanumerics
    only, so the same song stored under a differently-styled title still
    matches its file ("NIMERO – Härtere" ≡ "NIMERO - Hartere",
    "KØTZ" ≡ "KOTZ", "B＊tch" ≡ "Bitch") instead of being downloaded twice.
    Confident censored words are restored first (the uncensor engine's
    fast, deterministic path), so a file renamed by the one-time cleanup
    still matches its still-censored playlist entry."""
    t = _uncensor_fold(t or "")
    t = unicodedata.normalize("NFKD", t)
    t = "".join(c for c in t if not unicodedata.combining(c))
    t = t.casefold().translate(_IDENTITY_TRANSLATE)
    return "".join(c for c in t if c.isalnum())


def _norm_words(t):
    """Word tokens of a title/filename, folded exactly like _norm_stem but
    KEEPING word boundaries — the near-match tier compares whole words, so a
    one-letter title difference ("Summer Dream" vs "Summer Dreams") still
    finds its file instead of downloading a second copy (2026-12-20)."""
    t = _uncensor_fold(t or "")
    t = unicodedata.normalize("NFKD", t)
    t = "".join(c for c in t if not unicodedata.combining(c))
    t = t.casefold().translate(_IDENTITY_TRANSLATE)
    return [w for w in re.split(r"[^a-z0-9]+", t) if w]


def folder_stems(folder):
    """Normalized stems of the audio files already in a folder."""
    stems = {}
    try:
        names = os.listdir(folder)
    except OSError:
        return stems
    for name in names:
        if os.path.splitext(name)[1].lower() in AUDIO_EXTS:
            stems[_norm_stem(os.path.splitext(name)[0])] = name
    return stems


def _core_title(t):
    """Title with parenthesised/bracketed suffix groups removed — the part
    stable between a SoundCloud upload name and a Beatport match name
    ("Härtere (Club Edit)" ≡ "Härtere (SoundCloud Upload)"), so the redo
    scan still finds the old file under a differently-styled match."""
    t = re.sub(r"[(\[][^)\]]*[)\]]", " ", t or "")
    return t.strip(" -–_—")


def _redo_find_existing(folder, pairs):
    """Redo-as-FLAC scan: the first audio file in `folder` whose folded stem
    contains both the artist and the core title of any (artist, title) pair.
    Returns (path, ext) or None. Fuzzy by design: _norm_stem folds accents,
    ø/æ and punctuation; bracketed mix suffixes are dropped by _core_title;
    the _replaced\\ subfolder is never scanned (listdir of the folder top
    only — subfolders and non-audio names fail the extension check). Files
    <=64 bytes are treated as empty placeholders."""
    try:
        names = sorted(os.listdir(folder))
    except OSError:
        return None
    for f in names:
        stem, ext = os.path.splitext(f)
        if ext.lower() not in REDO_EXTS:
            continue
        fp = os.path.join(folder, f)
        if not os.path.isfile(fp):
            continue
        try:
            if os.path.getsize(fp) <= 64:
                continue
        except OSError:
            continue
        fs = _norm_stem(stem)
        if not fs:
            continue
        for artist, title in pairs:
            a = _norm_stem(artist)
            t = _norm_stem(_core_title(title))
            if a and t and a in fs and t in fs:
                return (fp, ext.lower())
    return None


def _redo_engine_hit(folder, artist, title, mix=""):
    r"""Second-stage redo scan: the engines' own skip heuristic, mirrored.

    pro_engine.pro_download_track skips on stem containment (first 30
    chars each, >64 bytes); beatport_engine skips on the exact
    build_filename target, which that containment covers. Both are
    broader than _redo_find_existing's folded-core-title match. 2.2.71
    narrowed the PRO skip to same-format hits only, but this scan stays
    broad on purpose: under redo ANY same-stem file is a replacement
    candidate — a hit the folded scan misses still gets found here and
    moved to _replaced\ instead of lingering as a duplicate (and force
    bypasses the engine scan either way). The stems are built exactly
    like the worker's meta translation (artist split on commas and
    rejoined; mix suffix appended like track_title). Returns (path, ext)
    like _redo_find_existing, or None."""
    t = (title or "").strip()
    mx = (mix or "").strip()
    if mx and mx.lower() not in t.lower():
        t = "%s (%s)" % (t, mx)
    try:
        from beatport_engine import safe_name
    except Exception:                                     # engine missing
        def safe_name(s, limit=180):
            s = re.sub(r'[\\/:*?"<>|\r\n\t]+', " ", str(s or ""))
            s = re.sub(r"\s+", " ", s).strip(" .")
            return s[:limit] or "untitled"
    parts = [a.strip() for a in re.split(r"\s*,\s*", artist or "")
             if a.strip()]
    a_stem = safe_name(", ".join(parts))[:30].lower()
    t_stem = safe_name(t)[:30].lower()
    if not (a_stem and t_stem):
        return None
    try:
        names = sorted(os.listdir(folder))
    except OSError:
        return None
    for f in names:
        fp = os.path.join(folder, f)
        fl = f.lower()
        if not (a_stem in fl and t_stem in fl):
            continue
        if not os.path.isfile(fp):
            continue
        try:
            if os.path.getsize(fp) <= 64:
                continue
        except OSError:
            continue
        return (fp, os.path.splitext(f)[1].lower())
    return None


# Quality rank for the redo ladder (2.2.72): the row brings FLAC (BP-FLAC
# rows) or AAC 256 (the rest); a file already on disk at the row's own
# quality or better is left alone, a lower one is replaced (the old file
# moves to _replaced\). Ties at the top: a lossless file is never swapped
# for another lossless format either. Unknown extensions (the
# engine-mirror scan can return anything) rank below everything.
_REDO_RANK = {".flac": 3, ".wav": 3, ".aiff": 3, ".aif": 3, ".alac": 3,
              ".m4a": 2,
              ".mp3": 1, ".aac": 1, ".ogg": 1, ".opus": 1, ".wma": 1,
              ".mp4": 1}


def _redo_keeps_existing(old_ext, want_flac):
    """True when the file the redo scans found sits at the row's quality
    or better and should be left alone. FLAC rows outrank AAC/m4a and the
    lossy formats; AAC rows outrank the lossy formats only — a FLAC on
    disk is never swapped down for an AAC row, and a same-quality file is
    never replaced. Covers every REDO_EXTS member; anything else ranks
    lowest and replaces."""
    row_rank = 3 if want_flac else 2
    return _REDO_RANK.get((old_ext or "").lower(), 0) >= row_rank


def _find_ffprobe():
    """Path to an ffprobe binary for duration probing — the app-managed
    ffmpeg folder first (the startup updater keeps it current), then PATH.
    "" when neither exists; callers then skip duration checks rather than
    guess."""
    local = os.path.join(LOCAL_FFMPEG_DIR, "ffprobe.exe")
    if os.path.isfile(local):
        return local
    for d in os.environ.get("PATH", "").split(os.pathsep):
        p = os.path.join(d.strip().strip('"'), "ffprobe.exe")
        if os.path.isfile(p):
            return p
    return ""


def _audio_duration(path):
    """Seconds of audio in one file, measured with ffprobe; None when
    unprobeable (no ffprobe, unreadable file, exotic container). Lets the
    on-disk skip check tell two recordings of one song apart by length."""
    exe = _find_ffprobe()
    if not exe:
        return None
    try:
        r = subprocess.run([exe, "-v", "error",
                            "-show_entries", "format=duration",
                            "-of", "default=noprint_wrappers=1:nokey=1",
                            path],
                           capture_output=True, text=True, timeout=15,
                           creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        return float((r.stdout or "").strip())
    except (OSError, ValueError, subprocess.TimeoutExpired):
        return None


def _tok_same(a, b):
    """True when two word tokens are the same word modulo a small suffix
    variant: identical, or one is the other plus 1-2 trailing letters
    ("dream"/"dreams", "love"/"loves", "schranz"/"schranze"). The prefix rule
    needs both tokens to be at least 4 letters so short words stay strict
    ("of" is never "off") and caps the gap at 2 letters so a genuinely
    different word can't sneak in ("hard" is not "hardcore")."""
    if a == b:
        return True
    if min(len(a), len(b)) < 4:
        return False
    s, lng = (a, b) if len(a) <= len(b) else (b, a)
    return lng.startswith(s) and len(lng) - len(s) <= 2


def _near_tokens(wtk, stoks):
    """True when every word of the title appears in the filename's words
    (one-to-one, small suffix variants allowed) — the title is fully present,
    the filename only adds artist prefixes / edit suffixes."""
    used = set()
    for w in wtk:
        hit = False
        for i, g in enumerate(stoks):
            if i in used:
                continue
            if _tok_same(w, g):
                used.add(i)
                hit = True
                break
        if not hit:
            return False
    return True


def _disk_match(stems, entry, folder="", dur_tol=10.0):
    """(kind, filename) of the best on-disk match for one entry — kind is
    "exact", "contained", "near", or "" when nothing in the folder matches.

    Three tiers of evidence, strongest first:

    * exact — a filename stem equals the title (raw or free-dl cleaned, with
      or without a " by Artist" tail). Always counts.
    * contained — the filename merely CONTAINS the title, e.g. "12polizei"
      inside "fraw12polizei". Weaker: the file may be a DIFFERENT edit of the
      song (a 150 s kick edit vs the 122 s original shares the name) or an
      unrelated upload that happens to hold the title's words ("techno" is
      contained in six files, none of them the track). When the entry also
      carries the SoundCloud duration (entry["dur"], seconds — from api-v2)
      and folder is given, containment matches are confirmed with ffprobe:
      only a file within dur_tol seconds of the track's length counts.
    * near — the filename differs from the title by a small word variant only
      (a plural "s", a two-letter suffix): every title word is present in the
      filename's words, the title stem is long enough to be specific (>= 12
      chars, >= 2 words), and — like containment — the duration must agree
      when both are known. This catches the 2026-12-20 duplicate: the
      playlist's "Summer Dream Of Love" and the other downloader's file
      "Summer Dreams Of Love" differ by one letter, so exact+containment both
      missed it and the track downloaded a second time. It runs both ways:
      a filename whose words are a SUBSET of the title's counts too —
      SoundCloud renames re-uploads (2026-12-20: the playlist's "Nachtigaller,
      Njasti - Nie Mehr Zurück [TG41]" vs the other downloader's older
      "Nachtigaller - Nie Mehr Zuruck [TG41]"), so the old file's words all
      sit inside the new title and the forward direction misses it.

    Exact matches always count. Containment and near matches keep the old
    name-only behaviour when the duration is unknown or no folder is given —
    the near tier is the only one that NEEDS the duration, since its evidence
    is weaker than an exact stem match. A fourth, narrow case: "Artist -
    Title" filenames whose tail equals the title exactly (a one-word title
    like "Papi" clears no other tier) also count, behind the same duration
    gate as containment. The tail may also equal the title's CORE — the title
    with its parenthesised/bracketed edit name stripped ("Poltergeist (Extended
    Mix)" vs a re-upload named "… - Poltergeist.mp3", 2026-12-20) — behind the
    same duration gate, so a differently edited recording still downloads."""
    title = entry.get("title") or ""
    if not title:
        return "", ""
    base = clean_freedl_title(title)
    stripped = re.sub(r"(?i)\s+by\s+[^\s].*$", "", base).strip()
    wanted = {_norm_stem(t) for t in (title, base, stripped) if t}
    # Core stems: the title with parenthesised/bracketed edit names removed
    # ("Poltergeist (Extended Mix)" -> "poltergeist"). The "Artist - Title"
    # tail tier below also accepts these, so a YouTube re-upload saved under
    # the video title ("Anderex, Toxic Machinery - Poltergeist.mp3") is still
    # recognised as the playlist's "Poltergeist (Extended Mix)" (2026-12-20:
    # SC download failed one day -> YT fallback saved the video-title file;
    # SC succeeded the next day and no tier matched, so the track downloaded
    # a second time). The duration gate still blocks genuinely different
    # edits (radio edit vs extended mix keep downloading).
    core_wanted = set()
    for t in (title, base, stripped):
        c = _norm_stem(re.sub(r"[(\[][^)\]]*[)\]]", " ", t or ""))
        if c and c not in core_wanted:
            core_wanted.add(c)
    # Word-level view of the title for the near tier: enough words and enough
    # letters to be specific, so one-word titles ("TECHNO") never match by
    # token overlap alone.
    near_wanted = []
    for t in (title, base, stripped):
        wtk = tuple(_norm_words(t)) if t else ()
        if (len(wtk) >= 2 and len("".join(wtk)) >= 12
                and wtk not in near_wanted):
            near_wanted.append(wtk)
    want_dur = entry.get("dur")
    near_ok = bool(want_dur is not None and folder and near_wanted)
    for s in stems:
        # Exact stem match: the file IS this track under its own name.
        if any(s == w for w in wanted):
            return "exact", stems[s]
        # Containment match: weaker — confirm by duration when known, so a
        # same-named but differently-edited recording doesn't suppress the
        # download (2026-12-20: "GOT YOU A BASS" was skipped because a
        # 909FURY kick EDIT of it sat in the folder, 28 s longer than the
        # track; "TECHNO" matched six unrelated files holding the word).
        contained = False
        for w in wanted:
            short, lng = (w, s) if len(w) <= len(s) else (s, w)
            if len(short) >= 6 and short in lng:
                contained = True
                break
        if contained:
            if want_dur is not None and folder:
                got = _audio_duration(os.path.join(folder, stems[s]))
                if got is None or abs(got - want_dur) <= dur_tol:
                    return "contained", stems[s]
                continue        # a different recording — not "already there"
            return "contained", stems[s]
        # Near match: filename = title + small word variants + artist/edit
        # extras. Same duration gate as containment (a different edit of a
        # near-identical title still downloads).
        if near_ok:
            # Tokenize the raw filename WITHOUT the extension (same source as
            # the tail tier below): word boundaries must survive, and ".mp3"
            # must never become a bogus required word token in the
            # reverse-subset direction.  (The stems[] KEY won't work: it is
            # _norm_stem's separator-free join, one giant token.)
            stoks = _norm_words(os.path.splitext(stems[s])[0])
            hit = any(_near_tokens(wtk, stoks) for wtk in near_wanted)
            if not hit and len(stoks) >= 2 and len("".join(stoks)) >= 12:
                # Reverse subset: the filename's words are a subset of the
                # title's (title drift — see the near-tier docstring). Same
                # specificity floor as the title side, same duration gate.
                hit = any(_near_tokens(stoks, wtk) for wtk in near_wanted)
            if hit:
                got = _audio_duration(os.path.join(folder, stems[s]))
                if got is None or abs(got - want_dur) <= dur_tol:
                    return "near", stems[s]
        # "Artist - Title" filenames (the app's own template, and the usual
        # other-downloader convention): the part after the last " - " is the
        # title itself. A one-word title ("Papi") never clears the >= 6-char
        # containment floor or the >= 2-word near tier, so "Papi" inside
        # "Novah, Ceres - Papi.mp3" used to slip through and get downloaded
        # a second time (2026-12-20). The tail must equal the title exactly
        # and passes the same duration gate as containment — a differently
        # edited recording ("Poltergeist" 24 s apart) still downloads.
        raw = os.path.splitext(stems[s])[0]
        if " - " in raw:
            tail = _norm_stem(raw.rsplit(" - ", 1)[1])
            if tail and (tail in wanted or tail in core_wanted):
                if want_dur is not None and folder:
                    got = _audio_duration(os.path.join(folder, stems[s]))
                    if got is None or abs(got - want_dur) <= dur_tol:
                        return "contained", stems[s]
                else:
                    return "contained", stems[s]
    return "", ""


def already_on_disk(stems, entry, folder="", dur_tol=10.0):
    """True when a file matching this entry's title exists in the destination
    folder — used to seed archive knowledge for tracks downloaded before
    archives existed, or renamed since. See _disk_match for the three match
    tiers (exact / contained / near) and their duration gates."""
    return _disk_match(stems, entry, folder, dur_tol)[0] != ""

# --------------------------------------------------------------------------- #
#  GUI
# --------------------------------------------------------------------------- #
def apply_saved_window(root, win):
    """Restore the last window position/size from config when it is still sane
    (stale values after a monitor change must not lose the window off-screen)."""
    if not isinstance(win, dict):
        return False
    try:
        x, y = int(win["x"]), int(win["y"])
        w, h = int(win["w"]), int(win["h"])
    except (KeyError, TypeError, ValueError):
        return False
    sw, sh = root.winfo_screenwidth(), root.winfo_screenheight()
    if w < 200 or h < 150 or w > sw * 2 or h > sh * 2:
        return False
    if not (-sw * 2 <= x <= sw * 2 and -sh * 2 <= y <= sh * 2):
        return False
    root.geometry(f"{w}x{h}+{x}+{y}")
    return True


def dark_titlebar(root, color=BG):
    """Paint the native Windows title bar in the app's dark scheme via the DWM
    API, so the white default strip matches the window. Silent no-op on other
    platforms or on Windows builds without these DWM attributes."""
    if sys.platform != "win32":
        return False
    try:
        import ctypes
        hwnd = ctypes.windll.user32.GetParent(root.winfo_id())
        if not hwnd:
            return False
        dwm = ctypes.windll.dwmapi
        one = ctypes.c_int(1)
        # Dark mode for the title bar + caption buttons (DWMWA_USE_IMMERSIVE_
        # DARK_MODE; attribute 19 on early Win10 builds, 20 from 20H1 on).
        for attr in (20, 19):
            if dwm.DwmSetWindowAttribute(hwnd, attr, ctypes.byref(one), 4) == 0:
                break
        # Exact app background for the caption strip (DWMWA_CAPTION_COLOR,
        # Win11 / Win10 20H2+). COLORREF is 0x00BBGGRR — swap R and B.
        r, g, b = (int(color.lstrip("#")[i:i + 2], 16) for i in (0, 2, 4))
        cap = ctypes.c_uint((b << 16) | (g << 8) | r)
        dwm.DwmSetWindowAttribute(hwnd, 35, ctypes.byref(cap), 4)
        return True
    except Exception:                                          # noqa: BLE001
        return False


class HudBar(tk.Canvas):
    """Progress bar with the download status painted on top of it.

    Canvas-drawn, same approach as the custom log scrollbar: a grey fill
    over a dark trough, with the status text centred over both — near-white
    with a dark drop-shadow while active, dim when idle — so it stays
    readable no matter where the fill edge sweeps underneath. Mimics the
    ttk.Progressbar value API (`bar["value"] = pct` keeps working) and adds
    set_text() for the overlay label.
    """

    TROUGH = "#2a2d35"      # dark groove behind the fill
    FILL = "#4d5361"        # grey fill — same family as the scrollbar thumb
    SHADOW = "#111318"      # drop shadow under the text
    HEIGHT = 20

    def __init__(self, master, **kw):
        super().__init__(master, height=self.HEIGHT, bg=self.TROUGH,
                         highlightthickness=0, bd=0, **kw)
        self._value = 0.0
        self._text = "Ready"
        self._dim = True
        self._font = tkfont.Font(family="Segoe UI", size=9)
        self.bind("<Configure>", lambda _e: self._redraw())

    # --- value API (keeps the old bar["value"] = pct call sites working) --- #
    def __setitem__(self, key, value):
        if key == "value":
            self.set_value(value)
        else:
            self.configure({key: value})

    def set_value(self, pct):
        try:
            v = float(pct)
        except (TypeError, ValueError):
            v = 0.0
        self._value = max(0.0, min(100.0, v))
        self._redraw()

    def set_text(self, text, dim=False):
        self._text = text or ""
        self._dim = bool(dim)
        self._redraw()

    # --- painting --- #
    def _fit(self, text, max_w):
        """Shorten text with an ellipsis until it fits in max_w pixels."""
        if not text or self._font.measure(text) <= max_w:
            return text
        while text and self._font.measure(text + "…") > max_w:
            text = text[:-1]
        return text + "…"

    def _redraw(self):
        w, h = self.winfo_width(), self.winfo_height()
        if w <= 2 or h <= 2:          # not mapped yet — <Configure> retries
            return
        self.delete("all")
        self.create_rectangle(0.5, 0.5, w - 0.5, h - 0.5,
                              outline=CARD_BORDER, width=1)
        pad = 2
        fw = int((w - 2 * pad) * self._value / 100.0)
        if fw > 0:
            self.create_rectangle(pad, pad, pad + fw, h - pad,
                                  fill=self.FILL, outline="")
        txt = self._fit(self._text, w - 18)
        if txt:
            cx, cy = w / 2.0, h / 2.0
            if not self._dim:
                # shadow copy first, then the bright text on top of it
                self.create_text(cx + 1, cy + 1, text=txt, fill=self.SHADOW,
                                 font=self._font, anchor="center")
            self.create_text(cx, cy, text=txt, font=self._font, anchor="center",
                             fill=FG_DIM if self._dim else FG)


# ------------------------------------------------------------ scrollbar ---
# 2.2.37: the modern overlay scrollbar - one class for every bar in the GUI
# (plan table x+y, both scan-preview scrollframes, the uncensor dialog, the
# log). Overlay: the canvas is a child of the scrolled widget and place()s
# over its edge, so the bar reserves no gutter and clicks pass through to
# the widget underneath. Always visible (2.2.38): placed once at
# construction, no auto-hide, no fade - the old show/hide cycle died with
# the pointer leaving. Capsule thumb: three rects, same fill, no outline -
# 6px across at rest, 8px under the pointer, min span 18px so it stays
# grabbable. Fixed dark RGB tuples (never the system palette, which is
# what made native scrollbars light-themed on dark cards). Press = grab:
# on the thumb it takes the offset under the cursor and drags relative;
# on the track it pages one viewport, then drags relative from there.
# Proven by _probe/sbmodern_probe.py states S1-S6 and _probe/
# sbalways_probe.py (2.2.38).
SB_TRACK = 10            # bar thickness in px, both axes
SB_BASE = (37, 39, 46)   # default track base: the app's CARD
SB_BG = (27, 29, 35)     # track base for BG dialogs (#1b1d23)
SB_TRACK_ON = (30, 32, 38)       # #1e2026 lit track
SB_THUMB = (86, 92, 104)
SB_THUMB_HOVER = (122, 130, 146)


def _hx(c):
    return "#%02x%02x%02x" % c


class _ModernBar:
    """Always-visible overlay scrollbar. place() over the scrolled widget's
    edge once at construction and stays there (2.2.38: the auto-hide cycle
    died - no fade, no unplace, no idle timer). `base` is the RGB tuple the
    canvas starts in behind the first paint - the background behind the
    widget's edge."""

    def __init__(self, parent, view, axis="y", base=SB_BASE):
        self.view = view
        self.horiz = axis == "x"
        self.base = base
        self.hover = False
        self._grab = None   # frac offset cursor->thumb-top while dragging
        self.placed = False
        # 2.3.7: y-track top inset (px) - the plan table's heading owns
        # the top strip, so its bar starts BELOW the heading row, not at
        # the tree's top edge. 0 = the classic full-height track.
        self.inset_top = 0
        self._inset_bound = False
        sb = tk.Canvas(parent, bg=_hx(base), highlightthickness=0, bd=0,
                       cursor="arrow")
        self.sb = sb
        self.items = [sb.create_rectangle(0, 0, 0, 0),
                      sb.create_rectangle(0, 0, 0, 0),
                      sb.create_rectangle(0, 0, 0, 0)]
        sb.bind("<Configure>", lambda e: self.sync())
        sb.bind("<Enter>", self._enter)
        sb.bind("<Leave>", self._leave)
        sb.bind("<Button-1>", self._press)
        sb.bind("<B1-Motion>", self._motion)
        sb.bind("<ButtonRelease-1>", self._release)
        sb.bind("<MouseWheel>", self._wheel, add="+")
        self._place()
        self._paint()

    # ---- geometry ----------------------------------------------------
    def _span(self):
        if self.horiz:
            span = max(self.sb.winfo_width(), 1)
        else:
            span = max(self.sb.winfo_height(), 1)
        first, last = self.view()
        a = first * span
        b = max(last * span, a + 18)
        return a, b

    def _thumb(self):
        a, b = self._span()
        th = 8 if self.hover else 6
        o = (SB_TRACK - th) / 2.0
        if self.horiz:
            return [(a, o, a + th, o + th), (a + th / 2, o, b - th / 2, o + th),
                    (b - th, o, b, o + th)]
        return [(o, a, o + th, a + th), (o, a + th / 2, o + th, b - th / 2),
                (o, b - th, o + th, b)]

    def sync(self, first=None, last=None):
        """scrollcommand sink: the args are ignored (view() is already the
        current truth after any moveto), so a bar.sync can be wired straight
        into a widget's scrollcommand."""
        if not self.placed:
            return
        for item, box in zip(self.items, self._thumb()):
            self.sb.coords(item, *box)

    def _paint(self):
        self.sb.configure(bg=_hx(SB_TRACK_ON))
        fill = _hx(SB_THUMB_HOVER if self.hover else SB_THUMB)
        for item in self.items:
            self.sb.itemconfigure(item, fill=fill, outline=fill)
        self.sync()

    # ---- placement ----------------------------------------------------
    def _place(self):
        if self.horiz:
            self.sb.place(relx=0, rely=1.0, anchor="sw", relwidth=1.0,
                          height=SB_TRACK)
        else:
            self.sb.place(relx=1.0, rely=0.0, anchor="ne", width=SB_TRACK,
                          relheight=1.0)
        self.placed = True

    def _reposition(self):
        """2.3.7: absolute placement for the inset y-track - the relative
        place() cannot express "full height minus N px at the top", and
        the parent's own Configure re-runs this on every resize.

        place_forget first: the original _place() set relx/rely/relheight
        and a stale rel* option outranks the absolute ones - place_info
        kept relheight=1 next to height=211, so the canvas measured the
        FULL tree height (447) and _span() laid the thumb out against the
        wrong span. Forget + place in one Tcl sequence re-maps the canvas
        without an intermediate paint. A geometry key keeps repeat
        Configures (same size/inset) from churning the placement."""
        if self.horiz:
            return
        p = self.sb.master
        try:
            w, h = p.winfo_width(), p.winfo_height()
        except tk.TclError:
            return
        if w < 2 or h < 2:
            return
        ins = min(int(getattr(self, "inset_top", 0) or 0),
                  max(h - 18, 0))
        key = (w, h, ins)
        if key == getattr(self, "_repos_key", None):
            return
        self._repos_key = key
        self.sb.place_forget()
        self.sb.place(x=w - SB_TRACK, y=ins, width=SB_TRACK,
                      height=max(h - ins, 18))

    def set_inset_top(self, px):
        """2.3.7: inset the y-track's top by px (the heading height).
        No-op when unchanged; the first inset arms the parent-Configure
        reposition (add="+" - the treeview keeps its own bindings)."""
        px = max(int(px or 0), 0)
        if px == self.inset_top:
            return
        self.inset_top = px
        if self.horiz:
            return
        if px and not self._inset_bound:
            self._inset_bound = True
            try:
                self.sb.master.bind("<Configure>",
                                    lambda e: self._reposition(),
                                    add="+")
            except tk.TclError:
                pass
        self._reposition()

    # ---- events -------------------------------------------------------
    def _enter(self, e):
        self.hover = True
        self._paint()

    def _leave(self, e):
        self.hover = False
        self._paint()

    def _press(self, e):
        """2.2.38: a press no longer teleports the thumb under the cursor.
        On the thumb it grabs it with the offset under the cursor preserved
        (relative drag, Chrome/Firefox style); on the track it pages one
        viewport toward the click and the drag that follows stays relative
        to the new position."""
        self.hover = True
        pos = (e.x if self.horiz else e.y)
        span = (max(self.sb.winfo_width(), 1) if self.horiz
                else max(self.sb.winfo_height(), 1))
        frac = pos / float(span)
        first, last = self.view()
        page = max(last - first, 0.01)
        a, b = self._span()
        if a - 3 <= pos <= b + 3:
            self._grab = frac - first
        else:
            target = first - page if pos < a else first + page
            target = min(max(target, 0.0), 1.0 - page)
            self.view("moveto", target)
            self._grab = frac - self.view()[0]
        self.sync()
        self._paint()

    def _motion(self, e):
        if self._grab is None:
            return
        pos = (e.x if self.horiz else e.y)
        span = (max(self.sb.winfo_width(), 1) if self.horiz
                else max(self.sb.winfo_height(), 1))
        frac = pos / float(span)
        first, last = self.view()
        page = max(last - first, 0.01)
        self.view("moveto", min(max(frac - self._grab, 0.0), 1.0 - page))
        self.sync()

    def _release(self, e):
        self._grab = None

    def _wheel(self, e):
        delta = getattr(e, "delta", 0)
        if not delta:
            return "break"
        first, last = self.view()
        span = max(last - first, 0.01)
        step = -span * (delta / 120.0) * 0.25
        self.view("moveto", min(max(first + step, 0.0), 1.0))
        self.sync()
        return "break"


class App:
    def __init__(self, root: tk.Tk):
        self.root = root
        self.q: queue.Queue = queue.Queue()
        self.cancel = threading.Event()
        self.pause = threading.Event()
        self.failed_urls = []
        self.worker = None
        self._clean_win = None          # free-dl cleaner preview dialog
        self._clean_chooser = None      # free-dl cleaner folder chooser
        self._clean_busy = False
        self._clean_applying = False  # a Clean run is mid-flight
        self._clean_rows = []         # last preview's rows (opt-out carry-over)
        self._clean_album = False
        self._clean_folders = []
        self._clean_plan = []
        self._unc_ask_win = None         # ambiguity chooser popup
        self.cfg = self.load_cfg()
        self.ffmpeg = self.find_ffmpeg()

        root.title(APP_TITLE)
        # 2.2.61: single-instance guard - before the first map, so a
        # doomed second instance never flashes on screen. See the method.
        self._single_instance_guard(root)
        try:  # custom taskbar icon (paired with the AppUserModelID set in main)
            root.iconbitmap(os.path.join(
                os.path.dirname(os.path.abspath(__file__)), "icon.ico"))
        except Exception:
            pass
        root.geometry("810x640")
        apply_saved_window(root, self.cfg.get("window"))
        # Remember where the window was dragged / resized to, so the next
        # launch opens there. Debounced: <Configure> fires often while moving.
        self._win_save_job = None
        root.bind("<Configure>", self._on_configure, add="+")
        root.minsize(680, 520)
        root.configure(bg=BG)
        # The dark native title bar is applied in main() right after the
        # window is mapped (deiconify + wait_visibility), so the first thing
        # the user ever sees is already the final look — no light-titlebar
        # beat, no empty-window beat. Some DWM attributes reset before the
        # first show, hence "after the window is mapped", not here.

        # Tk swallows exceptions raised inside button callbacks, and pythonw
        # has no console for them: a crash makes the button look dead (the
        # Preview bug of 2026-12-19 died exactly that way). Surface any crash
        # as a log line plus a popup instead of silence.
        def _tk_crash(exc, val, tb):
            # 2.3.15: reentrancy guard. showerror runs a NESTED event
            # loop; a pending timer callback that throws again re-enters
            # this handler from INSIDE the dialog machinery, and every
            # re-entry stacks another dialog (probe 2026-12-31: 11 nested
            # dialogs from ONE escaping TypeError - the 30 s dedup below
            # misses them because each re-entry reports a different
            # exception object). A crash during a crash is logged only.
            if getattr(self, "_tk_crash_in", False):
                try:
                    self.log_line("Internal error — action stopped:\n"
                                  + "".join(traceback.format_exception(
                                      exc, val, tb)), "err")
                except Exception:                                      # noqa: BLE001
                    pass
                return
            self._tk_crash_in = True
            try:
                text = "".join(traceback.format_exception(exc, val, tb))
                try:
                    self.log_line("Internal error — action stopped:\n" + text, "err")
                except Exception:
                    pass
                # 2.3.12: the popup is for button-callback crashes (the Preview
                # bug of 2026-12-19 died silently without it) - but from a timer
                # callback it is a pileup machine: showerror runs a nested event
                # loop, the re-armed timer keeps firing, every re-throw stacks
                # another dialog (probe 2026-12-30: 7 stacked dialogs from one
                # escaping TclError). Same error text within 30 s: log, don't pop.
                now = time.monotonic()
                last = getattr(self, "_tk_crash_last", None)
                if last and last[0] == text and now - last[1] < 30.0:
                    return
                self._tk_crash_last = (text, now)
                messagebox.showerror(APP_TITLE, f"Internal error — the action stopped:\n{exc}")
            finally:
                self._tk_crash_in = False

        root.report_callback_exception = _tk_crash
        style = ttk.Style(root)
        try:
            style.theme_use("clam")
        except tk.TclError:
            pass
        style.configure(".", background=BG, foreground=FG, bordercolor=CARD_BORDER,
                        lightcolor=CARD_BORDER, darkcolor=CARD_BORDER)
        style.configure("TLabel", background=BG, foreground=FG)
        style.configure("TCheckbutton", background=BG, foreground=FG, focuscolor=BG,
                        indicatorbackground="#31343d", indicatorforeground=ACCENT,
                        selectcolor=ACCENT)
        # Zero-padding variant for the playlist opt-in checkboxes: same colours,
        # tighter box so the narrow Download column hugs the indicator.
        style.configure("PL.TCheckbutton", background=BG, foreground=FG,
                        focuscolor=BG, indicatorbackground="#31343d",
                        indicatorforeground=ACCENT, selectcolor=ACCENT,
                        padding=(0, 0))
        # 2.2.15: the same checkbox/label on the merged button row, whose fill
        # is CARD — identical except the label patch follows the card, not BG.
        # 2.2.19: padding=(0,1,0,0) — the theme hands TCheckbutton a stray 1.5p
        # vertical padding, so the switch's box was 22px while the label stays
        # 19px; both centre in the 33px row but the boxes' centres land half a
        # pixel apart and the text rounds 1px up, so "Rekordbox Sync" sat a
        # pixel above "Playlist folder:". Zeroing the stray padding made it
        # worse (18px, even parity); 1px top padding puts the box on 19px like
        # the label — pixel-measured: both text tops on the same row now.
        style.configure("Row.TCheckbutton", background=CARD, foreground=FG, focuscolor=CARD,
                        indicatorbackground="#31343d", indicatorforeground=ACCENT,
                        selectcolor=ACCENT, padding=(0, 1, 0, 0))
        style.configure("Row.TLabel", background=CARD, foreground=FG)

        def _cb_map(bg):
            return {
                "indicatorbackground": [("pressed", "#26282e"), ("active", "#3d414c"),
                                        ("disabled", "#26282e"), ("alternate", "#31343d"),
                                        ("alternate", "selected", "#31343d")],
                "indicatorforeground": [("disabled", "#6b6e77")],
                "foreground": [("disabled", "#6b6e77")],
                # Tk 9.0 paints a light "alternate" background on hover; keep it dark
                "background": [("active", bg), ("pressed", bg), ("alternate", bg),
                               ("focus", bg), ("selected", bg)],
            }

        style.map("TCheckbutton", **_cb_map(BG))
        style.map("Row.TCheckbutton", **_cb_map(CARD))
        style.configure("TFrame", background=BG)
        style.configure("Card.TFrame", background=CARD)
        style.configure("TButton", background="#31343d", foreground=FG, bordercolor=CARD_BORDER,
                        padding=6, focuscolor=BG)
        style.map("TButton", background=[("active", "#3d414c"), ("disabled", "#26282e")],
                  foreground=[("disabled", "#6b6e77")])
        style.configure("Accent.TButton", background=ACCENT, foreground="#ffffff",
                        bordercolor=ACCENT, font=("Segoe UI", 11, "bold"), padding=6)
        style.map("Accent.TButton", background=[("active", "#6a91ff"), ("disabled", "#33406b")])
        style.configure("TEntry", fieldbackground=CARD, foreground=FG, bordercolor=CARD_BORDER,
                        insertcolor=FG, lightcolor=CARD_BORDER, darkcolor=CARD_BORDER)
        # Ghost variant: dimmed text for the placeholder preview shown inside an
        # empty Playlist-name field (what a blank name will resolve to).
        style.configure("Ghost.TEntry", fieldbackground=CARD, foreground=FG_GHOST,
                        bordercolor=CARD_BORDER, insertcolor=FG_GHOST,
                        lightcolor=CARD_BORDER, darkcolor=CARD_BORDER)
        # Dim variant: an unticked ("opted out") playlist row greys its fields
        # so a skipped row is obvious at a glance.
        style.configure("Dim.TEntry", fieldbackground=CARD, foreground="#6b6e77",
                        bordercolor=CARD_BORDER, insertcolor="#6b6e77",
                        lightcolor=CARD_BORDER, darkcolor=CARD_BORDER)
        style.configure("TSpinbox", fieldbackground=CARD, background="#31343d", foreground=FG,
                        bordercolor=CARD_BORDER, arrowcolor=FG, insertcolor=FG,
                        lightcolor=CARD_BORDER, darkcolor=CARD_BORDER)
        style.configure("TCombobox", fieldbackground=CARD, background="#31343d", foreground=FG,
                        arrowcolor=FG, bordercolor=CARD_BORDER, selectbackground=ACCENT)
        style.map("TCombobox", fieldbackground=[("readonly", CARD)], foreground=[("readonly", FG)])
        root.option_add("*TCombobox*Listbox.background", CARD)
        root.option_add("*TCombobox*Listbox.foreground", FG)
        root.option_add("*TCombobox*Listbox.selectBackground", ACCENT)
        root.option_add("*TCombobox*Listbox.selectForeground", "#ffffff")
        # Router section (F4): radio indicators in the same dark palette as
        # the checkbuttons, and a dark Treeview for the plan-preview table.
        style.configure("TRadiobutton", background=BG, foreground=FG, focuscolor=BG,
                        indicatorbackground="#31343d", indicatorforeground=ACCENT,
                        selectcolor=ACCENT)
        style.map("TRadiobutton",
                  indicatorbackground=[("pressed", "#26282e"), ("active", "#3d414c"),
                                       ("disabled", "#26282e"), ("alternate", "#31343d"),
                                       ("alternate", "selected", "#31343d")],
                  indicatorforeground=[("disabled", "#6b6e77")],
                  foreground=[("disabled", "#6b6e77")],
                  background=[("active", BG), ("pressed", BG), ("alternate", BG),
                              ("focus", BG), ("selected", BG)])
        # 2.3.4: v8 parity chrome. td text keeps the body fg (#e8e9ec); the
        # platform colour lives in the FROM badge and the chip cluster, not
        # in a whole-row tag. rowheight 35 = the mockup's 8px td padding
        # around a 13px/1.45 line. Headings: 10.5px uppercase ghost bold.
        # Selection: tr.sel td #2b3a52 - the overlay row labels carry the
        # same bg so the highlight shows through the cells.
        style.configure("Treeview", background=CARD, fieldbackground=CARD,
                        foreground=FG, bordercolor=CARD_BORDER, rowheight=35)
        style.configure("Treeview.Heading", background="#31343d",
                        foreground=FG_GHOST, bordercolor=CARD_BORDER,
                        relief="flat", font=("Segoe UI", 8, "bold"))
        # clam paints an unmapped heading's active state with the theme
        # element's default white: every hover over a column heading flashed
        # the whole column white. The heading had a configure but no map
        # (only Treeview rows had one). Pin active/pressed to the
        # configured background. Harness: _probe/heading_probe.py.
        style.map("Treeview.Heading",
                  background=[("active", "#31343d"), ("pressed", "#31343d")])
        style.map("Treeview", background=[("selected", "#2b3a52")],
                  foreground=[("selected", FG)])
        self._build_ui()
        self._drain_queue()
        root.protocol("WM_DELETE_WINDOW", self.on_close)
        # Background version checks (yt-dlp + ffmpeg): quiet unless something
        # actually updates or fails; runs once, after the window is up.
        threading.Thread(target=self._startup_updates, daemon=True).start()

    # ---------- config persistence ---------- #
    def load_cfg(self):
        cfg = {
            "folder": DEFAULT_FOLDER, "format": "mp3", "quality": "best",
            "embed_meta": True, "embed_cover": True,
            "cookies": None, "cookie_file": "", "urls": "", "playlists": [], "clean_freedl": True,
            # 2.2.13: a new user keeps embed tags, cover art and the playlist
            # archive skip on; DRM retry, the pause and the rate-limit retry
            # became opt-ins. Saved configs keep their stored values.
            "yt_retry": False, "skip_seen": True, "window": None,
            "opt_panel": "",
            "throttle": False, "rl_retry": False,
            "throttle_min": THROTTLE_MIN, "throttle_max": THROTTLE_MAX,
            "rekordbox_sync": {"auto_apply": False, "parent_folder": ""},
            # Beatport router policy (F4): source-mode radio, lane pref,
            # weak-match confirm, overflow, subfolder placement, matcher
            # tolerance/throttle, and the local quota fallback counter.
            # bp_overflow is the rev-4.1 opt-in step list ([] default —
            # nothing checked); legacy preset strings migrate in the
            # validation block below.
            "source_mode": "auto", "bp_lane": "auto", "auto_weak": False,
            "bp_only": False, "bp_overflow": [], "bp_subfolder": True,
            "bp_redo_flac": False,
            "bp_duration_tol": 10.0, "bp_throttle": 0.5,
            "bp_quota": {"flac": 0, "aac": 0, "day": ""},
        }
        saved = {}
        try:
            with open(CONFIG_FILE, encoding="utf-8") as fh:
                saved = json.load(fh)
            if not isinstance(saved, dict):
                # Valid JSON but not an object (hand-edited, truncated, wrong
                # file): fall back to defaults — a list/str/int here would
                # crash the startup below (`k in saved`, `saved.get`).
                saved = {}
            for k in cfg:
                if k in saved:
                    cfg[k] = saved[k]
        except (OSError, ValueError):
            pass
        if not isinstance(cfg["playlists"], list):
            cfg["playlists"] = []
        # migrate the old single-playlist fields (playlist_url / playlist_name)
        if not cfg["playlists"]:
            old_url = str(saved.get("playlist_url", "") or "").strip()
            old_name = str(saved.get("playlist_name", "") or "").strip()
            if old_url or old_name:
                cfg["playlists"] = [{"url": old_url, "name": old_name}]
        cfg["playlists"] = [{"url": str(p.get("url", "") or ""),
                             "name": str(p.get("name", "") or ""),
                             "folder": str(p.get("folder", "") or ""),
                             "on": bool(p.get("on", True)),
                             "sc_title": str(p.get("sc_title", "") or "")}
                            for p in cfg["playlists"] if isinstance(p, dict)]
        if cfg["format"] not in FORMATS.values():
            cfg["format"] = "mp3"
        rs_cfg = saved.get("rekordbox_sync")
        if not isinstance(rs_cfg, dict):
            rs_cfg = {}
        # Single switch since 2026-12-20 (the old "enabled" gate checkbox was
        # removed): only auto_apply is read now, so an old preview-only save
        # (enabled on, auto_apply off) simply comes up off, and an old write
        # save comes up on. The stale "enabled" key in the file is ignored.
        cfg["rekordbox_sync"] = {
            "auto_apply": bool(rs_cfg.get("auto_apply", False)),
            "parent_folder": str(rs_cfg.get("parent_folder") or ""),
        }
        # per-rule cleaning toggles (the shared cleaning core's categories).
        # Migrated from the old single "clean_freedl" boolean: that toggle
        # gated free-dl / credit / PREMIERE stripping together, so all three
        # follow its value. The censor repair ran in separate flows and stays
        # on. Everything else defaults off (fold stays off by user choice).
        cats = dict(_DEFAULT_CATS)
        saved_cats = saved.get("clean_cats")
        if isinstance(saved_cats, dict):
            for k in cats:
                if k in saved_cats:
                    cats[k] = bool(saved_cats[k])
        elif "clean_freedl" in saved:
            on = bool(saved.get("clean_freedl", True))
            for k in ("freedl", "premiere", "credit"):
                cats[k] = on
        cfg["clean_cats"] = cats
        if cfg["folder"] and not os.path.isdir(cfg["folder"]):
            cfg["folder"] = DEFAULT_FOLDER
        try:
            cfg["throttle_min"] = max(0.1, min(30.0, float(cfg["throttle_min"])))
            cfg["throttle_max"] = max(0.1, min(30.0, float(cfg["throttle_max"])))
        except (TypeError, ValueError):
            cfg["throttle_min"], cfg["throttle_max"] = THROTTLE_MIN, THROTTLE_MAX
        if cfg["throttle_min"] > cfg["throttle_max"]:
            cfg["throttle_min"], cfg["throttle_max"] = cfg["throttle_max"], cfg["throttle_min"]
        # --- Beatport router policy validation (F4) ---
        if cfg["source_mode"] not in ("auto", "bp_first", "sc_only", "bp_only"):
            cfg["source_mode"] = "auto"
        if cfg["bp_lane"] not in ("auto", "pro", "stream"):
            cfg["bp_lane"] = "auto"
        cfg["auto_weak"] = bool(cfg["auto_weak"])
        cfg["bp_only"] = bool(cfg["bp_only"])
        # The radio and the checkbox are one switch viewed two ways: keep
        # them consistent in both directions after a hand-edited load.
        if cfg["source_mode"] == "bp_only":
            cfg["bp_only"] = True
        elif cfg["bp_only"]:
            cfg["source_mode"] = "bp_only"
        # 2.2.52: the source pair - coerce, and keep at least one source
        # (a hand-edited both-false file loads as Beatport; the GUI's
        # _src_click already enforces this at click time).
        if "src_bp" in cfg or "src_sc" in cfg:
            cfg["src_bp"] = bool(cfg.get("src_bp"))
            cfg["src_sc"] = bool(cfg.get("src_sc"))
            if not cfg["src_bp"] and not cfg["src_sc"]:
                cfg["src_bp"] = True
        # rev-4.1 migration: the four rev-3 preset strings become step
        # lists (flac/wait → [], aac → ["aac"], sc → ["sc"]); lists pass
        # through with unknown members dropped; garbage → [] (nothing
        # checked). Mirrors source_router.normalize_steps.
        _ov = cfg["bp_overflow"]
        if isinstance(_ov, str):
            _ov = {"flac": [], "aac": ["aac"], "sc": ["sc"],
                   "wait": []}.get(_ov, [])
        if isinstance(_ov, list):
            _ov = [s for s in ("aac", "sc") if s in _ov]
        else:
            _ov = []
        cfg["bp_overflow"] = _ov
        cfg["bp_subfolder"] = bool(cfg["bp_subfolder"])
        cfg["bp_redo_flac"] = bool(cfg.get("bp_redo_flac", False))
        try:
            cfg["bp_duration_tol"] = max(0.0, min(120.0, float(cfg["bp_duration_tol"])))
        except (TypeError, ValueError):
            cfg["bp_duration_tol"] = 10.0
        try:
            cfg["bp_throttle"] = max(0.0, min(30.0, float(cfg["bp_throttle"])))
        except (TypeError, ValueError):
            cfg["bp_throttle"] = 0.5
        # Local quota fallback (lane-1 demo meter when the site meter is
        # unreachable). Day-rolled on load: a new calendar day resets both.
        q = cfg["bp_quota"]
        if not isinstance(q, dict):
            q = {}
        try:
            flac_used = max(0, int(q.get("flac", 0)))
            aac_used = max(0, int(q.get("aac", 0)))
        except (TypeError, ValueError):
            flac_used, aac_used = 0, 0
        if str(q.get("day", "")) != time.strftime("%Y-%m-%d"):
            flac_used, aac_used = 0, 0
        cfg["bp_quota"] = {"flac": flac_used, "aac": aac_used,
                           "day": time.strftime("%Y-%m-%d")}
        return cfg

    def save_cfg(self):
        tmp = CONFIG_FILE + ".tmp"
        try:
            with open(tmp, "w", encoding="utf-8") as fh:
                json.dump(self.cfg, fh, indent=2)
            # Atomic swap: a kill or crash mid-write can never truncate the
            # real config — the last good version stays intact either way.
            os.replace(tmp, CONFIG_FILE)
        except Exception:                                          # noqa: BLE001
            try:
                os.remove(tmp)
            except OSError:
                pass

    def _on_configure(self, _event):
        if self._win_save_job is not None:
            self.root.after_cancel(self._win_save_job)
        self._win_save_job = self.root.after(1000, self._save_window)

    def _win_origin(self):
        """Outer-frame origin of the window on screen. winfo_rootx/rooty
        report the CLIENT area (the DWM frame's title bar and borders sit
        inside them), while geometry("+x+y") places the OUTER frame - so
        saving the client origin slid the window 8/31 px down-right on
        every single restart. GetWindowRect on the frame hwnd answers in
        the same space geometry() works in; other platforms keep Tk's."""
        x, y = self.root.winfo_rootx(), self.root.winfo_rooty()
        if sys.platform == "win32":
            try:
                import ctypes

                hwnd = ctypes.windll.user32.GetParent(self.root.winfo_id())
                if not hwnd:
                    hwnd = ctypes.windll.user32.GetAncestor(
                        self.root.winfo_id(), 2)
                # The module-level _win32_rect owns the one canonical
                # GetWindowRect prototype.  Re-declaring argtypes here with
                # a local _RECT class silently clobbered that prototype for
                # every other caller (3.15: "expected LP__RECT instead of
                # LP__RECT" - same class name, different identity).
                if hwnd:
                    left, top, _rr, _bb = _win32_rect(int(hwnd))
                    x, y = left, top
            except Exception:                                       # noqa: BLE001
                pass
        return x, y

    def _save_window(self):
        self._win_save_job = None
        x, y = self._win_origin()
        self.cfg["window"] = {"x": x, "y": y,
                              "w": self.root.winfo_width(),
                              "h": self.root.winfo_height()}
        self.save_cfg()

    def _enforce_action_row_floor(self):
        """Safety net for the action-row width floor (2026-12-20): after the
        first map, re-measure the row and lift the window if it is narrower
        than the eight buttons need, then re-apply minsize. Covers a saved
        size from an older build that minsize alone can never lift."""
        row = getattr(self, "_actions_row", None)
        if row is None:
            return
        kids = row.winfo_children()
        if not kids:
            return
        min_w = (sum(w.winfo_reqwidth() for w in kids)
                 + 8 * len(kids) + 2 * self._actions_padx + 8)
        if self.root.winfo_width() < min_w:
            _x, _y = self._win_origin()
            self.root.geometry(f"{min_w}x{max(self.root.winfo_height(), 520)}"
                               f"+{_x}+{_y}")
        self.root.minsize(min_w, 520)

    def _enforce_plan_floor(self):
        """2.2.61: with a plan on screen the stack - three cards, the table,
        the compare strip, the xbar, the action row, the status bar and the
        log's minimum - needs more height than a short saved window has,
        and pack silently clipped the strip and the bar away at the root's
        bottom edge (the window looked like it pushed its own GUI up inside
        itself). Lift to the height where clipping begins: requested height
        minus the log card's slack - the log is the only expand sink and may
        shrink to ~60 px before anything else gets cut. Lift-only; width and
        position untouched; clamped to the screen."""
        if not self.plan_frame.winfo_manager():
            return
        try:
            req = self.root.winfo_reqheight()
            log_req = self.log.master.winfo_reqheight()
        except Exception:                                    # noqa: BLE001
            return
        floor = req - max(0, log_req - 60)
        sh = self.root.winfo_screenheight()
        floor = min(floor, max(520, sh - 60))
        if floor > self.root.winfo_height():
            _x, _y = self._win_origin()
            self.root.geometry(f"{self.root.winfo_width()}x{floor}"
                               f"+{_x}+{_y}")

    def _single_instance_guard(self, root):
        """2.2.61: single-instance guard, called from __init__ right after
        the title is set and before the window's first map. A second launch
        used to map a second window an arbitrary offset off the first - the
        back window's xbar, strip and status bar peeked out below the front
        one's bottom edge (the "two horizontal scrollbars" of 2026-12-29,
        plus the doubled status text and the strip that looked pushed up
        inside the GUI). A relaunch parent (version-watch) destroys itself
        right after Popen, so a found window gets up to 1.5 s to disappear;
        one that survives is a real second instance: raise it and exit
        before this process maps anything. 2.3.1: probes set
        BPDL_PROBE_NO_GUARD - a probe building its own App next to the
        user's live instance used to get reaped here (silent
        SystemExit 0, empty stderr, no faulthandler dump)."""
        if os.environ.get("BPDL_PROBE_NO_GUARD"):
            return
        user32 = ctypes.windll.user32
        kernel32 = ctypes.windll.kernel32
        my_pid = kernel32.GetCurrentProcessId()
        HWND = ctypes.c_void_p
        # 64-bit safe: a bare int would truncate to c_int without these.
        for fn, args in ((user32.IsWindowVisible, [HWND]),
                         (user32.GetWindowTextLengthW, [HWND]),
                         (user32.GetWindowTextW, [HWND, ctypes.c_void_p,
                                                  ctypes.c_int]),
                         (user32.GetWindowThreadProcessId,
                          [HWND, ctypes.POINTER(ctypes.c_ulong)]),
                         (user32.SetForegroundWindow, [HWND]),
                         (user32.IsIconic, [HWND]),
                         (user32.ShowWindow, [HWND, ctypes.c_int])):
            fn.argtypes = args
        prefix = APP_TITLE.split("  v")[0]

        def _others():
            found = []

            @ctypes.WINFUNCTYPE(ctypes.c_bool, HWND, HWND)
            def _cb(hwnd, _l):
                if not user32.IsWindowVisible(hwnd):
                    return True
                n = user32.GetWindowTextLengthW(hwnd)
                if n <= 0:
                    return True
                buf = ctypes.create_unicode_buffer(n + 1)
                user32.GetWindowTextW(hwnd, buf, n + 1)
                if buf.value.startswith(prefix):
                    pid = ctypes.c_ulong()
                    user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
                    if pid.value != my_pid:
                        found.append(hwnd)
                return True

            user32.EnumWindows(_cb, 0)
            return found

        hwnd = None
        deadline = time.time() + 1.5
        while True:
            others = _others()
            if not others:
                break                       # only this process (yet)
            hwnd = others[0]
            if time.time() >= deadline:
                break                       # persistent - it stays
            time.sleep(0.1)                 # maybe a relaunch parent dying
        if hwnd is None:
            return
        try:
            if user32.IsIconic(hwnd):
                user32.ShowWindow(hwnd, 9)          # SW_RESTORE
            fg = user32.GetForegroundWindow()
            fg_tid = user32.GetWindowThreadProcessId(fg, None)
            tgt_tid = user32.GetWindowThreadProcessId(hwnd, None)
            my_tid = kernel32.GetCurrentThreadId()
            if fg_tid and fg_tid != my_tid:
                user32.AttachThreadInput(my_tid, fg_tid, True)
            if tgt_tid and tgt_tid != my_tid:
                user32.AttachThreadInput(my_tid, tgt_tid, True)
            user32.SetForegroundWindow(hwnd)
            if tgt_tid and tgt_tid != my_tid:
                user32.AttachThreadInput(my_tid, tgt_tid, False)
            if fg_tid and fg_tid != my_tid:
                user32.AttachThreadInput(my_tid, fg_tid, False)
        except Exception:                                    # noqa: BLE001
            pass
        root.destroy()
        sys.exit(0)

    def pick_cookie_file(self):
        p = filedialog.askopenfilename(parent=self.root, title="Choose YouTube cookies file",
                                       filetypes=[("Cookies file", "*.txt"), ("All files", "*.*")])
        if p:
            self.cookie_file_var.set(p)

    def _zen_profile_dir(self):
        """Locate Zen's profile root: the folder whose Profiles/*/ (or that
        itself) holds cookies.sqlite. A manually picked root (cfg["zen_profile"])
        wins; otherwise the known install roots are probed. None if absent."""
        saved = str(self.cfg.get("zen_profile") or "").strip()
        roots = ([saved] if saved else []) + list(ZEN_PROFILE_CANDIDATES)
        for root in roots:
            if not root or not os.path.isdir(root):
                continue
            if (os.path.isfile(os.path.join(root, "cookies.sqlite"))
                    or glob.glob(os.path.join(root, "*", "cookies.sqlite"))
                    or glob.glob(os.path.join(root, "Profiles", "*", "cookies.sqlite"))):
                return root
        return None

    def _resolve_zen_for_run(self, cancel_msg):
        """Resolve (or remember) Zen's profile root before spawning a worker:
        build_options reads cfg["zen_profile"] verbatim and raises when the
        cookies dropdown says "zen" but nothing is resolved yet. start() did
        this but start_preview() did not, so Preview died on a RuntimeError
        that pythonw swallowed — the button just looked dead. Returns True
        when the run may proceed."""
        if self.cfg.get("cookies") != "zen":
            return True
        zdir = self._zen_profile_dir()
        if zdir and zdir != self.cfg.get("zen_profile"):
            self.cfg["zen_profile"] = zdir
            self.save_cfg()
        if not zdir:
            zdir = filedialog.askdirectory(
                title="Zen Browser profile root (the folder containing Profiles/)")
            if zdir:
                self.cfg["zen_profile"] = zdir
                self.save_cfg()
            else:
                messagebox.showinfo(APP_TITLE, f"No Zen profile folder chosen — {cancel_msg}")
                return False
        return True

    def test_cookies(self):
        """Probe the configured cookies against an age-gated YouTube video."""
        ck_file = self.cookie_file_var.get().strip()
        browser = COOKIES.get(self.cookies_var.get())
        has_file = bool(ck_file) and os.path.isfile(ck_file)
        if not browser and not has_file:
            self.log_line("Nothing to test — pick a browser or add a cookie file first.", "err")
            return
        spec = (browser,)
        source = f"browser {browser}"
        if browser == "zen" and not has_file:
            zdir = self._zen_profile_dir()
            if zdir is None:
                zdir = filedialog.askdirectory(
                    title="Zen Browser profile root (the folder containing Profiles/)")
                if zdir:
                    self.cfg["zen_profile"] = zdir
                    self.save_cfg()
            if not zdir:
                self.log_line("No Zen profile folder chosen — test aborted.", "err")
                return
            spec = ("firefox", zdir)
            source = f"browser Zen ({zdir})"
        probe = ({"cookiefile": ck_file} if has_file
                 else {"cookiesfrombrowser": spec})
        # Mirror the real download path — same client fallback chain and same
        # JS solver — so a passing test really means downloads pass the age
        # gate too.
        probe["extractor_args"] = {"youtube": {"player_client": [
            "tv_embedded", "web", "tv", "mweb"]}}
        probe["remote_components"] = ["ejs:npm"]
        if has_file:
            source = f"file {ck_file}"
        self.log_line(f"Testing cookies ({source}) against an age-gated YouTube video…")

        def work():
            import yt_dlp
            try:
                with yt_dlp.YoutubeDL({"quiet": True, "no_warnings": True, **probe}) as ydl:
                    # process=False verifies authentication only. Format selection
                    # would fail on videos whose streams YouTube withholds, which
                    # says nothing about whether the cookies were accepted.
                    info = ydl.extract_info(COOKIE_TEST_URL, download=False, process=False)
                self.q.put(("log", f"Cookies OK — age gate passed: “{info.get('title')}”."))
            except Exception as exc:                              # noqa: BLE001
                s = str(exc)
                if "Sign in to confirm your age" in s:
                    if has_file:
                        # File parsed fine; YouTube rejected the session inside it.
                        self.q.put(("error", "Cookies did not pass the age gate — the file was "
                                             "read correctly, but YouTube rejected the session "
                                             "inside it. Export from the Chrome profile that is "
                                             "logged into YouTube (check the avatar top-right), "
                                             "or try a browser session that passes."))
                    else:
                        self.q.put(("error", "Cookies did not pass the age gate — log into YouTube in "
                                             "that browser, then test again."))
                elif "DPAPI" in s:
                    self.q.put(("error", "Chrome/Edge on Windows lock their cookies with app-bound "
                                         "encryption yt-dlp cannot decrypt (yt-dlp issue #10927). "
                                         "Export a cookies.txt from Chrome instead (e.g. with the "
                                         "\"Get cookies.txt LOCALLY\" extension) and add it under "
                                         "Cookie file."))
                elif "unavailable" in s.lower() or "private" in s.lower():
                    self.q.put(("log", "Cookie test video is unavailable — could not verify cookies."))
                else:
                    self.q.put(("error", f"Cookie test failed: {exc}"))

        threading.Thread(target=work, daemon=True).start()

    def find_ffmpeg(self):
        # The app-managed ffmpeg\ folder (written by the startup updater)
        # competes with PATH: pick whichever binary reports the newer version,
        # so a later manual upgrade still wins when it is ahead.
        local = os.path.join(LOCAL_FFMPEG_DIR, "ffmpeg.exe")
        # Scan EVERY ffmpeg.exe on PATH, not just the first hit: two builds can
        # coexist (e.g. a BtbN release in C:\ffmpeg\bin plus a winget master
        # build), and first-hit is only PATH order. Dev/master builds are
        # user-managed and their N-number can't be compared against release
        # numbers (N-120858 would out-rank any n9.1 numerically), so they are
        # a last resort — used only when no release-lineage build exists.
        seen, releases, dev = set(), [], []
        for d in os.environ.get("PATH", "").split(os.pathsep):
            d = d.strip().strip('"')
            if not d:
                continue
            for name in ("ffmpeg.exe", "ffmpeg"):
                p = os.path.join(d, name)
                if not os.path.isfile(p):
                    continue
                k = os.path.normcase(p)
                if k in seen:
                    continue
                seen.add(k)
                v = _ffmpeg_version_of(p)
                if v and not _is_dev_ffmpeg(v):
                    releases.append((_ver_key(v), p, v))
                else:
                    dev.append((p, v))
        best = max(releases) if releases else None    # (ver_key, path, version)
        if os.path.isfile(local):
            lv = _ffmpeg_version_of(local)
            if best and _ver_key(best[2]) > _ver_key(lv):
                return best[1]
            return local
        if best:
            return best[1]
        if dev:
            return dev[0][0]
        return os.environ.get("FFMPEG_LOCATION") or ""

    # ---------- ui ---------- #
    def _build_ui(self):
        pad = {"padx": 12, "pady": 8}
        head = ttk.Frame(self.root)
        head.pack(fill="x", **pad)
        ttk.Label(head, text="Song tracks — one per line",
                  font=("Segoe UI", 10, "bold")).pack(anchor="w")

        self.urls = tk.Text(head, height=4, font=("Consolas", 10), wrap="word",
                            bg=CARD, fg=FG, insertbackground=FG,
                            highlightthickness=1, highlightbackground=CARD_BORDER,
                            highlightcolor=ACCENT, selectbackground=ACCENT,
                            insertborderwidth=0, relief="flat", padx=6, pady=4)
        self.urls.pack(fill="x", pady=(6, 0))
        self.urls.insert("1.0", self.cfg.get("urls", "") or "")
        self.urls.bind("<Control-Return>", lambda e: (self.start(), "break")[1])
        # 2.2.85: any edit to the track box after a plan is routed makes
        # the plan stale (see _on_tracks_changed).
        self.urls.bind("<KeyRelease>", lambda e: self._on_tracks_changed())

        self.pl_frame = ttk.Frame(head)
        self.pl_frame.pack(fill="x", pady=(8, 0))
        self.pl_frame.columnconfigure(0, minsize=30)
        self.pl_frame.columnconfigure(1, weight=1)
        self.pl_frame.columnconfigure(2, minsize=180)
        self.pl_frame.columnconfigure(3, minsize=44)
        # "Use" header over the checkbox column (added 2026-12-21): short
        # enough to fit the 30px minsize, so the column doesn't widen, and
        # each row's checkbox carries a hover tip with the one-line meaning.
        ttk.Label(self.pl_frame, text="Use").grid(row=0, column=0, sticky="w")
        ttk.Label(self.pl_frame, text="Playlist URL").grid(row=0, column=1, sticky="w", padx=(8, 0))
        ttk.Label(self.pl_frame, text="Playlist name").grid(row=0, column=2, sticky="w", padx=(8, 0))
        self.pl_rows = []        # [url_var, name_var, folder_var] per playlist
        self.pl_row_widgets = [] # widgets per row, for re-layout
        self.pl_ph = []          # per row: {"title": str, "ghost": bool} — ghost
                                 # placeholder state for the blank-name preview
        self.pl_on = []          # per row: BooleanVar — ticked = included in
                                 # Download/Preview (per-playlist opt in/out)
        self._pl_title_cache = {}    # url -> resolved set title ("" = failed)
        self._pl_inflight = set()    # urls whose title is resolving right now
        self._pl_url_debounce = None
        for p in self.cfg["playlists"]:
            self._add_playlist_row(p["url"], p["name"], p.get("folder", ""),
                                   p.get("on", True))
        if not self.pl_rows:
            self._add_playlist_row()
        self._regrid_playlists()
        # Add-button row, merged 2026-12-20: the explanation sits beside the
        # button as plain dim text — the bordered note panel that held it was
        # removed again, the extra box and background read as clutter. Two
        # sentences, the second under the first; re-wraps with the window.
        btnrow = ttk.Frame(head); btnrow.pack(fill="x", pady=(8, 0))
        self.pl_add_btn = ttk.Button(btnrow, text="+  Add playlist",
                                     command=self._add_playlist_row)
        self.pl_add_btn.pack(side="left", anchor="n")
        hint = ttk.Label(btnrow,
                         text="Each playlist downloads in full, into its own folder named after it.\n"
                              "Leave the playlist name blank to use the set's own SoundCloud title.",
                         foreground=FG_DIM, font=("Segoe UI", 9), justify="left")
        hint.pack(side="left", fill="x", expand=True, padx=(12, 0))
        # Wrap to what's left of the row beside the button; without this a
        # narrow window clips the sentences at the right edge.
        def _wrap_hint(_e):
            hint.configure(wraplength=max(240, btnrow.winfo_width()
                                          - self.pl_add_btn.winfo_width() - 24))
        btnrow.bind("<Configure>", _wrap_hint, add="+")

        card = ttk.Frame(self.root, style="Card.TFrame", padding=10)
        card.pack(fill="x", **pad)

        # 2.2.47: V1 of the collapse preview - the whole settings card hides
        # behind one disclosure bar. The bar carries summary chips (format +
        # bitrate, cookie source, save-to folder) so the collapsed state
        # still answers what the block asks, and the triangle matches the
        # two accordion buttons below it. Open/closed lives in the config
        # (settings_open); _apply_settings_open is the single authority for
        # the body's pack order.
        self._set_open = bool(self.cfg.get("settings_open", True))
        self._set_bar = tk.Frame(card, bg=CARD, cursor="hand2")
        self._set_bar.pack(fill="x", pady=(0, 6))
        self._set_tri = tk.Label(self._set_bar, bg=CARD, fg=FG_DIM,
                                 font=("Segoe UI", 10),
                                 text="▾" if self._set_open else "▸")
        self._set_tri.pack(side="left", padx=(2, 8))
        self._set_ttl = tk.Label(self._set_bar, bg=CARD, fg=FG,
                                 font=("Segoe UI", 10, "bold"), text="Settings")
        self._set_ttl.pack(side="left")
        self._set_chips = tk.Frame(self._set_bar, bg=CARD)
        self._set_chips.pack(side="right")
        for _w in (self._set_bar, self._set_tri, self._set_ttl):
            _w.bind("<Button-1>", self._toggle_settings)

        # Top row, merged 2026-12-20: Save to (+ Browse) on the left, then
        # Output format and MP3 bitrate — was two rows before. The folder
        # entry's column carries weight 1, so a narrow window shrinks that
        # entry first instead of cutting the format controls off.
        # 2026-12-27: "Subfolder per playlist" moved here from the router
        # card's row 2 — it modifies what the Save-to field means for
        # playlist input, so the toggle belongs next to the folder.
        # 2.2.5: the entry stretches with the window (sticky ew — weight 1
        # alone never filled the column) and the format combo sheds its
        # 34-char width for short keys.
        row1 = ttk.Frame(card); row1.pack(fill="x")
        ttk.Label(row1, text="Save to").grid(row=0, column=0, sticky="w")
        self.folder_var = tk.StringVar(value=self.cfg["folder"])
        ttk.Entry(row1, textvariable=self.folder_var, width=38).grid(
            row=0, column=1, sticky="ew", padx=8)
        ttk.Button(row1, text="Browse…", command=self.pick_folder).grid(row=0, column=2, sticky="w", padx=(0, 14))
        self.var_subfolder = tk.BooleanVar(
            value=bool(self.cfg.get("bp_subfolder", True)))
        self.chk_subfolder = ttk.Checkbutton(
            row1, text="Subfolder per playlist", variable=self.var_subfolder,
            command=self._save_policy)
        self.chk_subfolder.grid(row=0, column=3, sticky="w", padx=(0, 14))
        self._bind_tip(self.chk_subfolder,
            "Subfolder per playlist\n"
            "On (default): every playlist gets its own subfolder under the "
            "save-to folder, with its own archive.txt. Off: all playlists "
            "share the main folder and one archive.\n\n"
            "Example — Save to C:\\Music, two playlists checked: "
            "On: C:\\Music\\Hard Techno Pack\\ + C:\\Music\\Throwback Pack\\ "
            "each with their own archive.txt. Off: everything lands in "
            "C:\\Music directly; one archive.txt covers every playlist.")
        ttk.Label(row1, text="Output format").grid(row=0, column=4, sticky="w")
        self.fmt_var = tk.StringVar(
            value=_FMT_KEY.get(self.cfg["format"], "MP3"))
        fmt_box = ttk.Combobox(row1, textvariable=self.fmt_var, width=12, state="readonly",
                               values=list(FORMATS.keys()))
        fmt_box.grid(row=0, column=5, sticky="w", padx=8)
        self._bind_tip(fmt_box,
            "Output format\n"
            "MP3: best quality, re-encoded — the bitrate box applies.\n"
            "M4A: original codec, no re-encode. Opus: best for streaming.\n"
            "FLAC: lossless where available. Original: the source's own\n"
            "audio, no conversion. Video MP4 + audio: keeps the picture.")
        ttk.Label(row1, text="MP3 bitrate").grid(row=0, column=6, sticky="w")
        self.quality_var = tk.StringVar(value=str(self.cfg["quality"]))
        self.quality_box = ttk.Combobox(row1, textvariable=self.quality_var, width=6, state="readonly",
                                        values=QUALITIES)
        self.quality_box.grid(row=0, column=7, sticky="w", padx=(4, 0))
        self.fmt_var.trace_add("write", lambda *_: self._sync_quality_state())
        row1.columnconfigure(1, weight=1)

        # Both cookie sources on ONE row: browser dropdown, then cookie-file
        # field; the file entry stretches and the buttons stay pinned right.
        ck = ttk.Frame(card); ck.pack(fill="x", pady=(8, 0))
        ck.columnconfigure(1, minsize=150)
        ck.columnconfigure(3, weight=1)
        ttk.Label(ck, text="Login cookies").grid(row=0, column=0, sticky="w")
        # Default fallback: a hand-edited/corrupt config with an unknown cookie
        # value used to raise StopIteration here — the app died before showing.
        cookie_label = next((k for k, v in COOKIES.items() if v == self.cfg["cookies"]),
                             "No browser cookies")
        self.cookies_var = tk.StringVar(value=cookie_label)
        # 2.2.47: the disclosure bar's chips follow the four vars live.
        for _v in (self.folder_var, self.fmt_var, self.quality_var,
                   self.cookies_var):
            _v.trace_add("write", lambda *_: self._settings_summary())
        # 2.2.6: width 16 clipped the longest label ("No browser cookies"
        # is 18 chars) — same disease as the row-1 format combo; 20 fits it
        # whole. The file entry gains the row-1 width so a long path shows
        # without the buttons crowding the right edge. Nothing moves.
        ttk.Combobox(ck, textvariable=self.cookies_var, width=20, state="readonly",
                     values=list(COOKIES.keys())).grid(row=0, column=1, sticky="w", padx=8)
        ttk.Label(ck, text="Cookie file").grid(row=0, column=2, sticky="e", padx=(16, 0))
        self.cookie_file_var = tk.StringVar(value=str(self.cfg.get("cookie_file") or ""))
        ttk.Entry(ck, textvariable=self.cookie_file_var, width=38).grid(row=0, column=3, sticky="ew", padx=8)
        ttk.Button(ck, text="Browse…", command=self.pick_cookie_file).grid(row=0, column=4, sticky="e")
        ttk.Button(ck, text="Test cookies", command=self.test_cookies).grid(row=0, column=5, sticky="e", padx=(8, 0))

        # 2.2.13: both option blocks collapse behind one row of two
        # accordion buttons; each button carries a live "n of m on" count so
        # the state stays visible while closed. Opening one panel closes the
        # other, so the card never grows taller than one block.
        # 2.2.14: the button row sits directly on the card (tk.Frame in CARD;
        # a plain ttk.Frame would paint the TFrame BG and show as a strip).
        obtns = tk.Frame(card, bg=CARD); obtns.pack(fill="x", pady=(8, 0))
        self._btn_clean = ttk.Button(obtns, text="Title cleaning",
                                     command=lambda: self._toggle_opt_panel("clean"))
        self._btn_clean.pack(side="left")
        self._btn_dl = ttk.Button(obtns, text="Download options",
                                  command=lambda: self._toggle_opt_panel("dl"))
        self._btn_dl.pack(side="left", padx=(8, 0))
        # 2.2.14: the open panel sits in a sunken box — BG fill inside a 1px
        # border — so it reads as a recess carved into the card, not a flat
        # patch. tk.Frame + highlight* keeps it theme-proof; the ttk panels
        # inside paint BG too (TFrame/TCheckbutton/TLabel styles), so every
        # widget inside matches the host fill exactly.
        self._opt_host = tk.Frame(card, bg=BG, highlightbackground=CARD_BORDER,
                                  highlightthickness=1, padx=10, pady=8)
        self._opt_panels = {"clean": ttk.Frame(self._opt_host),
                            "dl": ttk.Frame(self._opt_host)}
        self._opt_open = None
        row3 = self._opt_panels["dl"]
        ttk.Label(row3, text="Download options — tags, retries and pause:",
                  foreground=FG_DIM, font=("Segoe UI", 9)).grid(
            row=0, column=0, columnspan=2, sticky="w", pady=(0, 4))
        self.meta_var = tk.BooleanVar(value=bool(self.cfg["embed_meta"]))
        self.cover_var = tk.BooleanVar(value=bool(self.cfg["embed_cover"]))
        self.yt_retry_var = tk.BooleanVar(value=bool(self.cfg.get("yt_retry", True)))
        self.skip_var = tk.BooleanVar(value=bool(self.cfg.get("skip_seen", True)))
        self.throttle_var = tk.BooleanVar(value=bool(self.cfg.get("throttle", True)))
        self.rl_retry_var = tk.BooleanVar(value=bool(self.cfg.get("rl_retry", True)))
        # Fixed two-column grid, two options per row: narrow windows wrap the
        # options into extra rows on their own, so nothing is ever cut off.
        cb_specs = [
            ("Embed tags", self.meta_var,
             "Embed tags\n"
             "Writes the track's info — title, artist, album and any other tags "
             "the source provides — into the MP3 itself, so the file carries its "
             "own metadata in players and DJ software."),
            ("Embed cover art", self.cover_var,
             "Embed cover art\n"
             "Downloads the track's artwork and embeds it into the file as cover "
             "art, so it shows in players, in rekordbox and on screen. When "
             "off: files stay without artwork."),
            ("Retry DRM-blocked tracks on YouTube", self.yt_retry_var,
             "Retry DRM-blocked tracks on YouTube\n"
             "When a SoundCloud track is DRM-protected or otherwise unavailable, "
             "instead of failing the track the downloader searches YouTube for "
             "the same track and downloads that version instead. YouTube junk "
             "like “(Official Video)” is stripped from the name.\n\n"
             "Example — “FUCK THE SPEAKERZ UP (Vieze Asbak Remix)”: "
             "SoundCloud answers 403 DRM → the YouTube search finds the "
             "158 s upload → downloaded as an mp3 instead of failing."),
            ("Skip tracks already downloaded for a playlist", self.skip_var,
             "Skip tracks already downloaded for a playlist\n"
             "Each playlist folder keeps an archive.txt of everything "
             "downloaded into it. When on: re-running a playlist skips the "
             "tracks already in its archive, so only new ones are fetched. "
             "When off: every run downloads the whole playlist again.\n\n"
             "Example — re-run the same playlist a week later, 5 new tracks "
             "added: On → 5 downloads; the 139 archived tracks are skipped. "
             "Off → all 144 download again."),
            ("Random pause between SoundCloud tracks", self.throttle_var,
             "Random pause between SoundCloud tracks\n"
             "Inserts a random pause (the Pause range below, default "
             "1.0–1.5 seconds) between consecutive tracks instead of firing "
             "them back-to-back — a big playlist then loads at a human pace and "
             "is less likely to trigger rate limits. When off: no pause."),
            ("Retry rate-limited downloads (SoundCloud + YouTube)",
             self.rl_retry_var,
             "Retry rate-limited downloads (SoundCloud + YouTube)\n"
             "When the server answers with a rate-limit error (“too many "
             "requests”), the track is retried automatically up to 4 times "
             "instead of failing. When off: one attempt only, and a "
             "rate-limited track is logged as failed."),
        ]
        for i, (text, var, tip) in enumerate(cb_specs):
            cb = ttk.Checkbutton(row3, text=text, variable=var,
                                 command=self._sync_dl_count)
            cb.grid(row=1 + i // 2, column=i % 2, sticky="w",
                    padx=(0 if i % 2 == 0 else 28, 0),
                    pady=(0 if i < 2 else 4, 0))
            self._bind_tip(cb, tip)
        # Configurable pause range, greyed out while the throttle is off.
        self.thr_min_var = tk.DoubleVar(value=float(self.cfg.get("throttle_min", THROTTLE_MIN)))
        self.thr_max_var = tk.DoubleVar(value=float(self.cfg.get("throttle_max", THROTTLE_MAX)))
        thr = ttk.Frame(row3)
        # Indented directly under the "Random pause" checkbox it belongs to.
        thr.grid(row=4, column=0, sticky="w", padx=(20, 0), pady=(4, 0))
        ttk.Label(thr, text="Pause range:").pack(side="left")
        sp1 = ttk.Spinbox(thr, from_=0.1, to=30.0, increment=0.1, width=5,
                          textvariable=self.thr_min_var)
        sp1.pack(side="left", padx=(6, 2))
        ttk.Label(thr, text="–").pack(side="left")
        sp2 = ttk.Spinbox(thr, from_=0.1, to=30.0, increment=0.1, width=5,
                          textvariable=self.thr_max_var)
        sp2.pack(side="left", padx=(2, 0))
        ttk.Label(thr, text="seconds", foreground=FG_DIM, font=("Segoe UI", 9)).pack(side="left", padx=(6, 0))
        self._thr_spins = (sp1, sp2)
        self._sync_throttle_state()

        # --- title cleaning rules (the shared cleaning core) ---
        # One toggle per cleaning category, in the collapse panel under the
        # "Title cleaning" button. 2.2.13: a new user starts with every rule
        # off — names exactly as downloaded; saved configs keep their stored
        # clean_cats. The toggles shape FUTURE downloads AND the
        # "Clean free-dl" button, which re-cleans files you already have.
        tc = self._opt_panels["clean"]
        clean_title = ttk.Label(tc, text="Title cleaning — what gets stripped or repaired in titles:",
                                foreground=FG_DIM, font=("Segoe UI", 9))
        clean_title.grid(row=0, column=0, columnspan=3, sticky="w", pady=(0, 4))
        _cats_cfg = self.cfg.get("clean_cats") or _DEFAULT_CATS
        self.cat_vars = {k: tk.BooleanVar(value=bool(_cats_cfg.get(k, dflt)))
                         for k, dflt in _DEFAULT_CATS.items()}
        _set_clean_cats(_cats_cfg)          # module rule dict matches the GUI
        _cat_specs = [
            ("freedl", "Strip free-dl promo tags",
             "Strip free-dl promo tags\n"
             "After each download, removes free-download promo markers from "
             "the title tag and renames the file to match. Strips exactly:\n"
             "• bracketed promos — [FREE DL], {FREE DOWNLOAD}, *CLICK BUY FOR "
             "FREE DOWNLOAD* (whole bracket gone; if something real remains "
             "inside, the bracket stays: [FREE DL 06] → [06])\n"
             "• bare promos with a separator — “# FREE DOWNLOAD”, “I FREE DL”, "
             "“~ free dl” (the separator goes too)\n"
             "• wordings: limited (edition) free download / free wav dl / "
             "d-load, free dl / d/l / download / dload, click buy (for)\n"
             "• trailing REUPLOAD tags\n"
             "Never touches a bare “(Limited)” with no promo word."),
            ("premiere", "Strip leading PREMIERE tag",
             "Strip leading PREMIERE tag\n"
             "Removes a leading PREMIERE label tag — “PREMIERE - ”, "
             "“Premiere: ”, “[PREMIERE] ”, †PREMIERE†, “PREMIERE III ”. A "
             "title merely starting with the word “Premiere” (e.g. “Premier "
             "Dance …”) is never touched."),
            ("credit", "Strip source credits",
             "Strip source credits\n"
             "Removes a leading upload-source credit — “fullclip - ” at the "
             "start of a title. Only the leading credit is stripped; the rest "
             "of the name is untouched."),
            ("censor", "Repair censored words",
             "Repair censored words\n"
             "Restores confidently-censored words in title tags: B*tch → "
             "Bitch, f-k → Fuck, s*ck → Suck, F*tze → Fotze, D**gen → Drogen, "
             "$uicideboy$ → Suicideboys, FE!N → FEIN, L4ZARUS → LAZARUS. "
             "Slurs are never restored, and words with more than one possible "
             "answer are left for you to choose in a popup. “Clean free-dl” "
             "uses these same rules to repair files you already downloaded."),
            ("buymark", "Strip buy/thanks spam",
             "Strip buy/thanks spam\n"
             "Removes buy-marketing and thanks spam — *Downloadbar*, ' IN BUY', "
             "'( = BUY)', '[BUY = ]', '{BUY TO DL}', '!!! THANKS FOR 500K "
             "PLAYS !!!'. A bare “(Buy)” is never touched. Off by default — "
             "the downloader did not do this before."),
            ("official", "Strip Official/Video junk",
             "Strip Official/Video junk\n"
             "Removes official-media junk — (Official Video), | Official "
             "Visualizer, - Official Audio, [HQ], Music Video, Lyric Video, "
             "Remastered (bar, bracket and dash forms). Off by default."),
            ("promoout", "Strip OUT NOW promo",
             "Strip OUT NOW promo\n"
             "Removes release/link promo tails — (OUT NOW), [OUT ON SPOTIFY "
             "ETC!], '... OUT NOW EVERYWHERE', AVAILABLE / STREAM tails and "
             "discord.gg links. Off by default."),
            ("mangled", "Fix mangled glyphs",
             "Fix mangled glyphs\n"
             "Repairs mangled text — Ҳ+combining-overlay pairs, lone ᒼ and "
             "fullwidth commas become plain text. Stylization (hearts, stars, "
             "CJK, Cyrillic) is never touched. Off by default."),
            ("fold", "Normalise Unicode names",
             "Normalise Unicode names\n"
             "Folds Unicode to plain ASCII — diacritics (German äöüß/ẞ kept), "
             "fullwidth→ASCII, zero-width removed, smart quotes, Ø/Å/Ł→O/A/L, "
             "en/em-dash→'-'. This rewrites accented and fullwidth "
             "characters, so it is left off to keep names exactly as "
             "downloaded. Turn on only if you want folding."),
        ]
        # Three across, fixed (2026-12-20): the old fixed 2-column grid left
        # the right half of the card empty on every row. 3 / 3 / 2 fills the
        # card nicely at the usual window width; no width-adaptive re-grid.
        clean_title.grid(columnspan=3)
        for i, (key, text, tip) in enumerate(_cat_specs):
            cb = ttk.Checkbutton(tc, text=text, variable=self.cat_vars[key],
                                 command=self._sync_clean_cats)
            self._bind_tip(cb, tip)
            r, c = divmod(i, 3)
            cb.grid(row=1 + r, column=c, sticky="w",
                    padx=(28 if c else 0, 0),
                    pady=(0 if r == 0 else 4, 0))
        # 2.2.14: the panel left open across restarts stays open.
        _op = str(self.cfg.get("opt_panel") or "")
        if _op in self._opt_panels:
            self._toggle_opt_panel(_op)
        self._sync_opt_buttons()      # buttons carry the live counts

        # --- rekordbox sync (opt-in, off by default) ---
        # 2.2.15: squeezed onto the accordion-button row — one row instead of
        # two. 2.2.16: the switch reads "Rekordbox Sync" (the full sentence
        # lives in the hover card), and Browse… packs to the right edge so the
        # expanding entry can never push it off a narrow window.
        # Single switch since 2026-12-20: the old "Add downloads to rekordbox
        # library" gate checkbox is gone — on means write after each download,
        # off means the feature does not exist. Explanations live in the hover
        # card, not printed on screen, to keep this card calm.
        rb_cfg = self.cfg.get("rekordbox_sync") or {}
        self.rb_apply_var = tk.BooleanVar(value=bool(rb_cfg.get("auto_apply")))
        self.rb_folder_var = tk.StringVar(value=str(rb_cfg.get("parent_folder") or ""))
        cb = ttk.Checkbutton(obtns, text="Rekordbox Sync",
                             variable=self.rb_apply_var, command=self._save_rb_sync,
                             style="Row.TCheckbutton")
        cb.pack(side="left", padx=(14, 0))
        self._bind_tip(cb, self._rb_tip_text)
        lb = ttk.Label(obtns, text="Playlist folder:", style="Row.TLabel")
        lb.pack(side="left", padx=(14, 0))
        # Browse… picks an existing top-level folder from the rekordbox DB
        # instead of typing the name (read-only SELECT, see _rb_browse_folders).
        # Right-packed before the entry: it claims the row edge first, so the
        # entry's expand can never push it off-screen. padx keeps a breath on
        # both sides — 2.2.16 packed it bare and the entry touched its edge.
        bt = ttk.Button(obtns, text="Browse…", width=8,
                        command=self._rb_browse_folders)
        bt.pack(side="right", padx=6)
        en = ttk.Entry(obtns, textvariable=self.rb_folder_var, width=18)
        en.pack(side="left", padx=(6, 0), fill="x", expand=True)
        tip_folder = (
            "Playlist folder\n"
            "Leave blank: playlists go into the main playlist list and are "
            "sorted in by name — “Hard Techno v2” lands directly after "
            "“Hard Techno v1”. Type a folder name to keep them together "
            "instead (it is created if it does not exist), or use Browse… "
            "to pick one that already exists in rekordbox.")
        self._bind_tip(lb, tip_folder)
        self._bind_tip(en, tip_folder)
        self.rb_folder_var.trace_add("write", lambda *_: self._save_rb_sync())

        # 2.2.47: the disclosure bar's body = the three rows above; apply
        # the stored open/closed state once, after everything is built.
        self._set_body = [row1, ck, obtns]
        self._settings_summary()
        self._apply_settings_open()

        # ---------- Beatport router (F4) ----------
        # Policy card between the playlist row and the ffmpeg warning; the
        # plan-preview Treeview lives in its own frame packed on demand
        # (between the actions row and the HUD bar).
        self._build_router_section(pad)

        if not self.ffmpeg:
            warn = ttk.Label(self.root, text="⚠ ffmpeg not found — MP3/Opus/FLAC conversion and cover art will fail. "
                                             "Install ffmpeg (winget install Gyan.FFmpeg) or set FFMPEG_LOCATION.",
                             foreground=WARN)
            warn.pack(fill="x", padx=14)

        actions = ttk.Frame(self.root); actions.pack(fill="x", **pad)
        self._actions_row = actions; self._actions_padx = pad["padx"]
        # Even spacing, fixed positions (2026-12-20): every button packs left
        # with the same 4 px each side, so gaps are a uniform 8 px and stay
        # exactly where they are when the window widens — leftover space
        # collects at the right end instead of stretching the gaps (the old
        # grid mixed 8 px and 16 px gaps between buttons).
        self.start_btn = ttk.Button(actions, text="Download", style="Accent.TButton", command=self.start)
        self.start_btn.pack(side="left", padx=4)
        # Plan rides right of Download (2.2.29): the fetch follows the
        # plan it fetches. 2.3.1: Preview merged into Plan - the dry run
        # chains onto the routed plan and the review opens by itself, so
        # the second button is gone. Pack order is the only thing that
        # moved — gaps stay the uniform 8 px.
        self.plan_btn = ttk.Button(actions, text="Plan", command=self.start_plan)
        self.plan_btn.pack(side="left", padx=4)
        if _sr is None:
            self.plan_btn.configure(state="disabled")
            self._bind_tip(self.plan_btn,
                "Plan\nSource/router modules not found next to the app — put "
                "source_router.py, bp_match.py, beatport_engine.py and "
                "pro_engine.py beside beatport-downloader.pyw to enable "
                "Beatport routing.")
        else:
            self._bind_tip(self.plan_btn,
                "Plan\nRoutes the checked playlists (and pasted URLs) through "
                "the Beatport router: per track it searches Beatport (PRO demo "
                "lane or your streaming lane), gates the match by "
                "title/artist/duration, and fills the preview table — Beatport "
                "FLAC where it matches, SoundCloud otherwise, with quota "
                "accounting and pending weak matches you accept or reject by "
                "right-click. Nothing downloads until the Download button "
                "fetches the plan.\n\n"
                "2.3.1: Preview merged in — once the table fills, the dry "
                "run (what Download would do) chains straight onto it and "
                "the review opens by itself; Cancel skips it.\n\n"
                "Example — a 144-track playlist: the table fills with "
                "10 Beatport FLAC + 25 Beatport AAC + 109 SoundCloud "
                "(≈ 9 min of routing). Press Download to fetch — "
                "until then nothing is touched.")
        self.cancel_btn = ttk.Button(actions, text="Cancel", command=self.cancel.set, state="disabled")
        self.cancel_btn.pack(side="left", padx=4)
        self.pause_btn = ttk.Button(actions, text="Pause", command=self.toggle_pause, state="disabled")
        self.pause_btn.pack(side="left", padx=4)
        self.retry_btn = ttk.Button(actions, text="Retry failed", command=self.retry_failed,
                                    state="disabled")
        self.retry_btn.pack(side="left", padx=4)
        self.clean_btn = ttk.Button(actions, text="Clean free-dl", command=self.clean_freedl)
        self.clean_btn.pack(side="left", padx=4)
        self._bind_tip(self.clean_btn,
            "Clean free-dl\n"
            "One-time cleanup for files you already downloaded. You choose a "
            "folder (your playlist folders or any other), it scans for free-dl "
            "promo markers — and, if the censor toggle is on, censored words — "
            "shows a preview of every planned change, and only on confirm "
            "applies them: markers come out of the title tags, files are "
            "renamed to match, and ambiguous censored words wait in a chooser "
            "popup. The window also offers to strip junk album tags. Nothing "
            "is touched before you confirm.\n\n"
            "Example — “Artist - Track [FREE DL].mp3” becomes "
            "“Artist - Track.mp3”: the promo tag leaves the title tag, "
            "and the file is renamed to match.")
        ttk.Button(actions, text="Open folder", command=self.open_folder).pack(side="left", padx=4)
        ttk.Button(actions, text="Clear log", command=self.clear_log).pack(side="left", padx=4)
        # The window refuses to go narrower than this row needs: the eight
        # buttons stay on one line at any size (the old flat 680 min clipped
        # the right end of the row on narrow windows).
        # Measured from the buttons' own reqwidths: the frame's
        # winfo_reqwidth() reports a 1 px placeholder until the window is
        # laid out, which silently disabled the floor the first time (the
        # window stayed free to shrink to ~33 px). Sum of children + their
        # pack padding + card padding + a little slack.
        min_w = (sum(w.winfo_reqwidth() for w in actions.winfo_children())
                 + 8 * len(actions.winfo_children()) + 2 * pad["padx"] + 8)
        self.root.minsize(min_w, 520)
        # minsize only blocks *further* shrinking — a size saved by an older
        # build (before this floor existed) would still open narrow and stay
        # there. Clamp the launch size too, so it never opens clipped.
        _win = self.cfg.get("window")
        if isinstance(_win, dict):
            try:
                _w, _h = int(_win["w"]), int(_win["h"])
                _x, _y = int(_win.get("x", 0)), int(_win.get("y", 0))
            except (KeyError, TypeError, ValueError):
                _w = _h = 0
            if 0 < _w < min_w:
                self.root.geometry(f"{min_w}x{max(_h, 520)}+{_x}+{_y}")
        # Post-map safety net: re-measure once the row is really laid out and
        # lift the window again if it somehow ended up narrower than the floor.
        self.root.after(250, self._enforce_action_row_floor)
        # 2.2.20: initial source-aware paint — the action buttons exist
        # now (the router section was built earlier in _build_ui, before
        # them, so its own build-time hook had nothing to paint yet).
        self._source_btn_paint()
        # Progress bar with the download status painted on top of it (canvas
        # drawn, grey palette) — replaces the old blue bar plus the separate
        # right-side status label.
        self.bar = HudBar(self.root)
        self.bar.pack(fill="x", padx=14)
        self.bar.set_text("Ready", dim=True)

        logcard = ttk.Frame(self.root, style="Card.TFrame", padding=8)
        logcard.pack(fill="both", expand=True, **pad)
        self.log = tk.Text(logcard, height=14, font=("Consolas", 9), bg=CARD, fg=FG,
                            insertbackground=FG, selectbackground=ACCENT,
                            selectforeground="#ffffff", relief="flat",
                            padx=6, pady=4, state="disabled", wrap="word",
                            cursor="arrow")  # read-only log: no I-beam "type here" hint
        # Custom scrollbar: the native Tk scrollbar widgets on Windows draw
        # light arrows/trough from the system palette no matter which colors
        # are set, so the bar is painted here with fixed dark colors instead.
        # 2.2.37: the _ModernBar overlay recipe - floats over the log's right
        # edge, auto-hides, supports drag / click-jump / hover / wheel-flash.
        self._log_bar, _log_sync = self._add_dark_scrollbar(
            self.log, self.log.yview)
        self.log.pack(side="left", fill="both", expand=True)
        self.log.configure(yscrollcommand=_log_sync)

        def _log_wheel(e):
            # A mouse wheel reports ~120 per notch; a precision touchpad
            # reports small, non-multiple deltas. Floor-dividing those by
            # 120 truncates to zero, so a light touch-scroll did nothing.
            # Any nonzero delta scrolls: direction from the sign, deltas
            # below one notch get a full minimum step instead of a dead 0.
            delta = getattr(e, "delta", 0)
            if not delta:
                return
            if abs(delta) >= 120:
                steps = -(delta // 120) * 3
            else:
                steps = -3 if delta > 0 else 3
            self.log.yview_scroll(steps, "units")
        self.log.bind("<MouseWheel>", _log_wheel, add="+")
        # A tag's foreground wins over the widget's selectforeground in Tk,
        # so each tag carries its own selection pair (white on the accent
        # blue) — otherwise marking an info line renders as a solid blue
        # block with the text swallowed by the highlight.
        for tag, colour in (("ok", OK), ("err", WARN), ("info", ACCENT),
                            ("skip", SKIP), ("dl", OK)):
            self.log.tag_configure(tag, foreground=colour,
                                   selectbackground=ACCENT,
                                   selectforeground="#ffffff")
        self._sync_quality_state()
        # 2.2.18: the new-version watch starts here; see _version_watch.
        self.root.after(self._VW_MS, self._version_watch)

    # ------------------------------------------------- new-version watch --
    # 2.2.18: the file on disk IS the new version the moment a release
    # lands — same workspace, same path — but the open window keeps the old
    # code in memory until it closes. A tick compares the on-disk
    # __version__ with the one frozen at import (RUNNING_VERSION); when they
    # differ and no download or plan is going, the app relaunches itself so
    # the open window is the new version. A busy window logs once and retries
    # on the next tick, so a release landing mid-download restarts the moment
    # the task ends. (2026-12-28 user order: after every new version, check
    # for a current task — download or plan — and restart when idle.)

    _VW_MS = 20000

    def _disk_version(self):
        try:
            with open(os.path.abspath(__file__), encoding="utf-8") as fh:
                m = re.search(r'^__version__ = "([^"]+)"', fh.read(), re.M)
            return m.group(1) if m else None
        except OSError:
            return None

    def _task_busy(self):
        return bool((self.worker and self.worker.is_alive()) or self._plan_running)

    def _version_watch(self):
        dv = self._disk_version()
        if dv and dv != RUNNING_VERSION:
            if not self._task_busy():
                self.log_line("On disk is %s, running %s — idle, relaunching "
                              "so the window is the new version."
                              % (dv, RUNNING_VERSION), "info")
                try:
                    # CREATE_NO_WINDOW: when the running window is console
                    # Python (python.exe), sys.executable spawns console
                    # Python too and the child would own a terminal window
                    # of its own — a cmd in the user's face.
                    subprocess.Popen([sys.executable, os.path.abspath(__file__)],
                                     creationflags=getattr(subprocess,
                                                           "CREATE_NO_WINDOW", 0))
                except OSError:
                    pass
                else:
                    self.root.destroy()
                    return
            elif not getattr(self, "_vw_logged", False):
                self._vw_logged = True
                self.log_line("On disk is %s, running %s — a task is going; "
                              "relaunching when it ends."
                              % (dv, RUNNING_VERSION), "info")
        self.root.after(self._VW_MS, self._version_watch)
    # The fusion surface: policy widgets, plan extraction + preview table,
    # confirm→queue split, and the single Beatport download worker. All of
    # it degrades gracefully — without source_router.py next to the app the
    # section renders disabled and Plan stays off; the SC/YT flow never
    # touches any of it.

    def _build_router_section(self, pad):
        """Policy card + plan-preview table. Rev-3 card: the two top source
        radios (Beatport/SoundCloud — the old auto/bp_first/sc_only/bp_only
        set folded into them), lane + the two overflow opt-in
        checkboxes (rev-4.1: the four rev-3 presets became two independent
        opt-ins — nothing checked is the default state),
        the three toggles (weak / skip no-match / redo as FLAC), PRO demo
        signup, quota meter with its window timer, plan summary (the
        subfolder toggle lives on the Save-to row of the top card since
        2026-12-27). Picking SoundCloud swaps the Beatport rows for a short
        info strip (_router_rows_sync). The Treeview lives in its own
        frame, packed between the actions row and the HUD bar when a plan
        exists (pack(after=...) — a plain pack would append after the log
        card)."""
        cfg = self.cfg
        self._router_ok = _sr is not None
        # 2.2.52: the source pair (var_src_bp/var_src_sc above) - the
        # router's source_mode is derived from it (_policy_source_mode:
        # Beatport → auto, bp_only when "Skip no match" is on; SoundCloud
        # alone → sc_only; both → auto with the SC fallback on).
        # rev-4.1 opt-in checkboxes (load_cfg already migrated cfg to
        # lists; the str guard covers a hand-edited file read before the
        # validation block ran). 2.2.52: moved above the source pair -
        # the migration reads "sc" out of here too.
        _ov = cfg.get("bp_overflow", [])
        if isinstance(_ov, str):
            _ov = {"flac": [], "aac": ["aac"], "sc": ["sc"],
                   "wait": []}.get(_ov, [])
        if not isinstance(_ov, list):
            _ov = []
        _sm = cfg.get("source_mode", "auto")
        # 2.2.52: the two source radios become two independent checkboxes -
        # Beatport and/or SoundCloud. Both checked = today's Beatport + SC
        # opt-in (BP searches every track, misses take SC); Beatport only =
        # misses skip; SoundCloud only = the sc strip. The saved src_bp/
        # src_sc pair wins when present; old cfg maps back through
        # source_mode + the old SC opt-in step (auto/bp_first/bp_only →
        # Beatport checked, plus SC checked when "sc" was an overflow step;
        # sc_only → SoundCloud alone).
        if "src_bp" in cfg or "src_sc" in cfg:
            _sbp = bool(cfg.get("src_bp"))
            _ssc = bool(cfg.get("src_sc"))
        else:
            _ssc = (_sm == "sc_only") or ("sc" in _ov)
            _sbp = _sm != "sc_only"
        if not _sbp and not _ssc:
            _sbp = True
        self.var_src_bp = tk.BooleanVar(value=_sbp)
        self.var_src_sc = tk.BooleanVar(value=_ssc)
        self.var_lane = tk.StringVar(value=cfg.get("bp_lane", "auto"))
        self.var_ov_aac = tk.BooleanVar(value="aac" in _ov)
        # 2.2.52: var_ov_sc dies with the opt-in checkbox - the "sc" step
        # rides the source pair now (_src_sc_fallback feeds _ov_steps).
        self.var_auto_weak = tk.BooleanVar(value=bool(cfg.get("auto_weak", False)))
        self.var_weak_edit_sc = tk.BooleanVar(
            value=bool(cfg.get("weak_edit_sc", True)))
        self.var_skip_none = tk.BooleanVar(
            value=bool(_sm == "bp_only" or cfg.get("bp_only")))
        self.var_redo = tk.BooleanVar(value=bool(cfg.get("bp_redo_flac", False)))
        # var_subfolder moved to the Save-to row (top card, _build_ui)
        # 2026-12-27 — that row builds before this method runs.
        self._bp_cache = {}              # search cache, per GUI session
        self._plan_doc = None            # last plan payload
        self._plan_conf = []             # per-row weak-confirm state
        self._plan_cmp_idx = None        # row the compare strip shows (2.2.12)
        self._tracks_dirty = False       # 2.2.85: tracks edited mid-plan
        self._plan_fetched = False       # a plan fetch was launched (2.2.7)
        self._quota_view = None          # last site-meter snapshot
        self._plan_running = False
        self._entitle_shown = False
        self._redo_replaced = {}         # folder → [old paths moved to _replaced\]

        rcard = ttk.Frame(self.root, style="Card.TFrame", padding=(10, 6))
        rcard.pack(fill="x", **pad)

        # Row 1 — header, the two source checkboxes, quota label (+ window
        # timer). 2.2.52: the radios become independent checkboxes -
        # Beatport and/or SoundCloud, both selectable; _policy_source_mode
        # derives the config value from the pair + "Skip no match".
        # 2.2.56: row 1 carried the plain TFrame/TLabel/TCheckbutton styles,
        # all bg=BG - on a Card.TFrame card that painted a near-black stripe
        # under the source row (the body rows had been on Row.T* styles since
        # the disclosure-bar round, row 1 never got the memo). Row 1 joins
        # them: card frame, card labels, card checkboxes.
        r1 = ttk.Frame(rcard, style="Card.TFrame"); r1.pack(fill="x")
        self._router_r1 = r1
        ttk.Label(r1, text="Playlist download source:",
                  font=("Segoe UI", 10, "bold"),
                  style="Row.TLabel").pack(side="left")
        for var, txt, tip in (
                (self.var_src_bp, "Beatport",
                 "Beatport\nBeatport is searched for every track — the F4 "
                 "router. Checked with SoundCloud, tracks Beatport doesn't "
                 "have take the SoundCloud path (the old SoundCloud opt-in); "
                 "checked alone, misses and overflow skip. What happens "
                 "after the FLAC quota is set right below."),
                (self.var_src_sc, "SoundCloud",
                 "SoundCloud\nChecked with Beatport: the fallback — tracks "
                 "Beatport doesn't have take SoundCloud, and overflow past "
                 "the caps (AAC first when checked) as well. Checked alone: "
                 "SoundCloud only, no Beatport — skip Beatport entirely (the "
                 "pre-F4 behaviour): no Beatport searches, no quota, best "
                 "available format.")):
            cb = ttk.Checkbutton(r1, text=txt, variable=var, style="Row.TCheckbutton",
                                 command=lambda v=var: self._src_click(v))
            cb.pack(side="left")
            if self._router_ok:
                self._bind_tip(cb, tip)
        self.lbl_quota = ttk.Label(r1, text="", foreground=FG_GHOST,
                                   style="Row.TLabel")
        self.lbl_quota.pack(side="right")
        self._bind_tip(self.lbl_quota,
            "Quota window timer\n"
            "Time until the Beatport quota window resets. The countdown "
            "restarts when the app opens; the quota counters roll with it.")
        self._quota_timer_job = self.root.after(30000, self._quota_timer_tick)
        self._refresh_quota_label()

        # 2.2.50: the plan chip cluster. 2.3.3: the cluster moved off this
        # row entirely - the plan chips and the review's verdict pills all
        # paint into the table header's right-side frame (_phdr_pills),
        # beside Accept/Reject all weak; row 1 keeps the source radios and
        # the quota label. _plan_chip_args is the paint's only input, set
        # by the render and cleared when the plan is consumed or cleared.
        self._plan_chip_args = None

        # 2.2.50: D3-a disclosure bar between row 1 and the body - tri +
        # title left, the run's chips right, chevron on the right edge.
        # Open/closed lives in the config (router_open); the bar is a
        # sibling of the rows, so _apply_router_body packs the body around
        # it and _router_rows_sync defers to it for the body rows.
        self._router_open = bool(self.cfg.get("router_open", True))
        self._router_bar = tk.Frame(rcard, bg=CARD, cursor="hand2")
        self._router_bar.pack(fill="x", pady=(6, 0))
        self._router_tri = tk.Label(self._router_bar, bg=CARD, fg=FG_DIM,
                                    font=("Segoe UI", 10),
                                    text="▾" if self._router_open else "▸")
        self._router_tri.pack(side="left", padx=(2, 8))
        self._router_ttl = tk.Label(self._router_bar, bg=CARD, fg=FG,
                                    font=("Segoe UI", 10, "bold"),
                                    text="Plan, lanes & boxes")
        self._router_ttl.pack(side="left")
        self._router_chev = tk.Label(self._router_bar, bg=CARD, fg=FG_DIM,
                                     font=("Segoe UI", 10),
                                     text="▾" if self._router_open else "▸")
        self._router_chev.pack(side="right", padx=(8, 2))
        self._router_chips = tk.Frame(self._router_bar, bg=CARD)
        self._router_chips.pack(side="right")
        for _w in (self._router_bar, self._router_tri, self._router_ttl,
                   self._router_chev):
            _w.bind("<Button-1>", self._toggle_router)
        self.var_lane.trace_add("write", lambda *_: self._router_bar_summary())
        self.var_redo.trace_add("write", lambda *_: self._router_bar_summary())
        self._plan_sum_cache = None
        self._plan_lanes_cache = None
        self._plan_quota_cache = None
        # Paint the bar's chips once at build - the traces fire only on
        # writes and the plan render has not happened yet, so without
        # this the bar would ship chip-less until the first plan.
        self._router_bar_summary()

        # Row 2 — lane + the two overflow opt-in checkboxes (the static
        # "After the 10 FLACs:" label died 2.2.28 — preview §2/2D: its
        # claim was false in two of three lane states; its words live in
        # the hint's PRO sentences where the lane makes them true)
        # (rev-4.1: the four rev-3 presets became two independent opt-ins —
        # nothing checked is the default state; the dynamic hint label moved
        # to its own caption row 2026-12-27, then back to this row's right
        # edge 2.2.25 when the caption row dissolved). The weak-match toggle
        # moved down to row 3 with the other two (the subfolder toggle moved
        # to the Save-to row 2026-12-27 — placement, not routing; the
        # var/cfg wiring is unchanged).
        r2 = ttk.Frame(rcard); r2.pack(fill="x", pady=(4, 0))
        self._router_r2 = r2
        # Lane radios (variant B, 2026-12-27): the three pins are back —
        # bp_lane in the config, --lane on the headless CLI — with the
        # companion doc's tooltips (song counts, no lane jargon). What auto
        # resolves to right now rides the PRO row's right edge as a ghost
        # label left of the sign-in button (_lane_paint; 2.2.25 — it used
        # to sit on the dissolved caption row): the diagnostic the
        # stream-pin bought, without the pin.
        ttk.Label(r2, text="Lane:").pack(side="left")
        for val, txt, tip in (
                ("auto", "Auto",
                 "Auto\n"
                 "Picks for you — My Streaming when a token cache exists, "
                 "PRO demo otherwise. The best lane this machine has, "
                 "re-checked every run.\n\n"
                 "Example: token set → a 144-track playlist = 144 FLACs "
                 "tonight. Token gone → 10 FLACs today, the rest per the "
                 "overflow checkboxes."),
                ("stream", "My Streaming",
                 "My Streaming\n"
                 "Unlimited FLACs — your own Beatport subscription, no "
                 "daily cap. Needs the token cache beatport_engine.py "
                 "--login USER PASS creates.\n\n"
                 "Example: 144-track playlist → all 144 as FLAC tonight, "
                 "no meter to watch."),
                ("pro", "PRO demo",
                 "PRO demo\n"
                 "10 FLACs + 50 AAC per 24 h — the beatport-downloader.com "
                 "demo account. No Beatport subscription needed; the site "
                 "meters it and the window resets at local midnight.\n\n"
                 "Example: 144-track playlist → 10 FLACs today, the other "
                 "134 per the overflow checkboxes — or skipped, "
                 "back tomorrow.")):
            rb = ttk.Radiobutton(r2, text=txt, value=val,
                                 variable=self.var_lane,
                                 command=self._save_policy)
            rb.pack(side="left")
            self._bind_tip(rb, tip)
        # 2.2.52: the two opt-in checkboxes leave this row - "Beatport AAC
        # 256" moves down to the toggle row (with "Beatport redo"), the
        # SoundCloud opt-in dies into the source pair (both checked = the
        # old opt-in). The hint keeps riding the right edge.
        # Dynamic hint (2.2.25: rides r2's right edge — the old caption row
        # dissolved when the lane ghost moved to the PRO row) — swaps text
        # with the checked state (preview §2); wraplength 230 keeps it
        # inside the cavity the checkboxes leave on the 860 px floor card.
        self._ov_hint = ttk.Label(r2, text="", foreground=FG_GHOST,
                                  wraplength=230)
        self._ov_hint.pack(side="right")
        self._bind_tip(self._ov_hint,
            "What the checked state means right now\n"
            "The hint states the route in one sentence per state; this "
            "tip keeps the mechanism.\n"
            "The hint asks the effective lane first — the radio pin wins, "
            "auto delegates to the token cache: with My Streaming every "
            "matched track downloads as FLAC with no quota, so the "
            "overflow chain never runs for them — the boxes only "
            "decide Beatport's misses (SoundCloud source box checked → SC, "
            "unchecked → skip; AAC idles, it only exists past the cap). "
            "Without a token the PRO demo meters 10 FLACs per window: "
            "nothing checked is strict end to end — a refused FLAC never "
            "downgrades to MP3/AAC, tracks Beatport doesn't have are "
            "skipped. Skipped rows are not archived; they return on your "
            "next run, and the countdown shows when the allowance resets.\n\n"
            "Example: no token, 144 tracks, nothing opted in → 10 FLACs "
            "today, 134 skipped — back tomorrow (and the next 10, and the "
            "next 10 …). With a token → all 144 as FLAC.")

        # Row 3 — the policy toggles + (2.2.52) the AAC overflow box that
        # moved down from the lane row.
        r3 = ttk.Frame(rcard); r3.pack(fill="x", pady=(2, 0))
        self._router_r3 = r3
        # 2.2.54: the two weak-match boxes trade places - Edit mismatch →
        # SC leads the row, Auto confirm weak follows.
        self.chk_weak_edit_sc = ttk.Checkbutton(
            r3, text="Edit mismatch → SC", variable=self.var_weak_edit_sc,
            command=self._save_policy)
        self.chk_weak_edit_sc.pack(side="left")
        self._bind_tip(self.chk_weak_edit_sc,
            "Edit mismatch → SC\n"
            "A WEAK Beatport match whose best row names a DIFFERENT edit "
            "than the SoundCloud title (SC '[Jathew Edit]' vs BP 'Alex "
            "Dreamz Remix') is a different recording, not a close variant. "
            "On (default): the row takes the SoundCloud path instead of "
            "being proposed — no quota spent, the right edit downloads. "
            "Off: it waits as a WEAK preview-confirm like any other weak.\n\n"
            "Example — '4 Raws [Jathew Edit]': On → SC row, the Jathew "
            "edit downloads; Off → WEAK row asking you to confirm BP's "
            "Alex Dreamz Remix instead.")
        self.chk_auto_weak = ttk.Checkbutton(
            r3, text="Auto confirm weak", variable=self.var_auto_weak,
            command=self._save_policy)
        self.chk_auto_weak.pack(side="left", padx=(14, 0))
        self._bind_tip(self.chk_auto_weak,
            "Auto confirm weak matches\n"
            "Off (default): a WEAK Beatport match is proposed in the plan "
            "table and arrives accepted — right-click a row to opt it out "
            "(it falls back to SoundCloud), right-click it again to opt it "
            "back in. On: WEAK matches are consumed immediately, no preview "
            "confirm.\n\n"
            "Example — track 07 matches an 88% Beatport upload: "
            "Off → the row shows WEAK and is accepted; right-click "
            "opts it out and SoundCloud takes over. "
            "On → the same match downloads straight away.")
        # 2.2.52: the AAC overflow box, a row down from the lane row.
        # 2.2.53: it takes the third slot - "Skip no match", the box that
        # qualifies the SoundCloud source, trades places with it and
        # rides the right edge instead.
        self.chk_ov_aac = ttk.Checkbutton(
            r3, text="Beatport AAC 256", variable=self.var_ov_aac,
            command=self._save_policy)
        self.chk_ov_aac.pack(side="left", padx=(14, 0))
        self._bind_tip(self.chk_ov_aac,
            "Beatport AAC 256\n"
            "10 FLACs per 24 h, then the remainder continues as Beatport "
            "AAC 256 — served by your beatport-downloader.com PRO demo "
            "account (BeatportDownloaderPRO), with its own 50/day "
            "allowance; not a Beatport subscription feature. It resolves "
            "before SoundCloud: a matched track takes AAC while its "
            "allowance lasts. Once the AAC allowance is also full, the "
            "track takes SoundCloud (when the SoundCloud source box is "
            "checked) or is skipped. Tracks Beatport doesn't have are "
            "skipped unless the SoundCloud source box is checked.\n\n"
            "Example: daily FLAC quota 10, playlist needs 25: "
            "10 FLACs today, the other 15 as AAC 256 (the PRO demo "
            "account's allowance) — and if the AAC allowance runs out "
            "too, they take SoundCloud, if checked.")
        self.chk_redo = ttk.Checkbutton(
            r3, text="Beatport redo", variable=self.var_redo,
            command=self._save_policy)
        self.chk_redo.pack(side="left", padx=(14, 0))
        self._bind_tip(self.chk_redo,
            "Beatport redo\n"
            "For the next run: playlists are re-planned even though their "
            "files already exist, and the run ignores its own memory — the "
            "archive lines and the on-disk skip checks step aside.\n\n"
            "Checked, every Beatport row is checked against the folder and "
            "upgraded when the row's file is better: FLAC or AAC 256 over "
            "mp3, FLAC over m4a — the old file moves to _replaced\\. A file "
            "already at the row's quality or better is left alone (a FLAC "
            "is never swapped for AAC), and a track with no file downloads "
            "fresh.\n\n"
            "Unchecked, nothing is replaced: the new download lands next to "
            "the existing files, and a row skips only when its own format "
            "is already on disk.\n\n"
            "SoundCloud-routed tracks re-download instead of skipping as "
            "'already recorded' — a copied folder runs clean. Only the FLAC "
            "upgrades touch the daily quota.")
        self.chk_skip_none = ttk.Checkbutton(
            r3, text="Skip no match", variable=self.var_skip_none,
            command=self._save_policy)
        self.chk_skip_none.pack(side="left", padx=(14, 0))
        self._bind_tip(self.chk_skip_none,
            "Skip no match\n"
            "Only matters when the SoundCloud source box is checked "
            "(alongside Beatport): on → a track Beatport doesn't have is "
            "skipped and the run stays pure Beatport; off → it takes the "
            "SoundCloud path. With the SoundCloud box unchecked it's inert "
            "— misses skip regardless, so the box greys out checked. "
            "(Rev 3 greyed it under the FLAC only preset; rev 4 keyed the "
            "greying to the SoundCloud opt-in.)")
        self.lbl_skip_tag = ttk.Label(r3, text="(implied — SoundCloud off)",
                                      foreground=FG_GHOST)

        # Row 3 (alt) — SoundCloud info strip, packed in place of the
        # Beatport rows when SoundCloud is the only source box checked.
        self._sc_strip = ttk.Frame(rcard)
        ttk.Label(self._sc_strip, justify="left", foreground=FG_GHOST,
                  text="SoundCloud only — no Beatport searches, no quota, "
                       "best available format. Lane, the opt-ins, the toggles "
                       "and the quota label (with its timer) are Beatport "
                       "machinery, so they hide; the YouTube retry and "
                       "cleaning options below still apply.").pack(anchor="w")

        # Entitlement hint (packed only when a plan flags one).
        self.lbl_entitle = ttk.Label(rcard, text="", foreground=WARN)

        # Row 3b — the PRO row: two ways into the Beatport lane, one row.
        # Left: the free demo sign-up — one button, not a label + button
        # (2.2.26: "PRO demo sign-up" merges the label's name with the
        # button's action; their two tips become one). It opens the in-app
        # browser; the status label carries the pointer and every verdict.
        # Right edge: "Sign in with Beatport…" — the
        # subscription twin (2.2.24: moved off r2, where it crowded the
        # opt-ins; the row now reads demo-sign-up … sign-in, matching the
        # two worlds it explains). Between them, left of the button: the
        # lane ghost (2.2.25 — it used to ride the dissolved caption row),
        # the diagnostic parked next to the button that flips it. The
        # email field is gone: the signup window collects the email itself
        # and the scripted fallback generates one. _router_rows_sync hides
        # this row with the other Beatport machinery on SoundCloud; the
        # missing-router disable loop greys the whole row, sign-in
        # included.
        r3b = ttk.Frame(rcard); r3b.pack(fill="x", pady=(4, 0))
        self._router_r3b = r3b
        self.signup_btn = ttk.Button(r3b, text="PRO demo sign-up",
                                     command=self._bp_signup)
        self.signup_btn.pack(side="left")
        # wraplength (2026-12-27): a bare packed label at the row's end ran
        # straight off the window. 300 px wraps inside the row (the 2.2.24
        # pointer runs ~3 lines); statuses replace it and the card grows a
        # line only when a verdict actually needs it.
        self.lbl_signup = ttk.Label(
            r3b, text="No Beatport subscription? Sign up free — the demo "
                      "lane meters 10 FLACs + 50 AAC per 24 h.",
            foreground=FG_GHOST, wraplength=300, justify="left")
        self.lbl_signup.pack(side="left", padx=(10, 0))
        # Sign in with Beatport (2026-12-27): the GUI-side twin of
        # `beatport_engine.py --login USER PASS`. Rides this row's right
        # edge from 2.2.24 (variant B's radio row leaves room again).
        # Two-field Toplevel dialog (this file has no simpledialog
        # precedent), worker thread, result back over the queue as
        # ("lane", msg). The password touches the disk zero times: it
        # lives in memory for the duration of login(); only the token
        # bundle lands in the token file.
        self.btn_signin = ttk.Button(r3b, text="Sign in with Beatport…",
                                     command=self._bp_signin)
        self.btn_signin.pack(side="right")
        # Lane ghost (2.2.25): packed side="right" after the button, so it
        # parks in the gap left of it — the cavity measures ~219 px on the
        # 860 px floor card, hence the 210 px pre-break in _lane_paint.
        self.lbl_lane_ghost = ttk.Label(r3b, text="",
                                        foreground=FG_GHOST, wraplength=210)
        self.lbl_lane_ghost.pack(side="right")
        self._lane_paint()
        self._bind_tip(self.signup_btn,
            "PRO demo sign-up\n"
            "10 FLACs + 50 AAC per 24 h — the beatport-downloader.com demo "
            "account (BeatportDownloaderPRO). No Beatport subscription "
            "needed: the site meters your runs and the window resets at "
            "local midnight.\n\n"
            "Press it — an in-app browser opens on the site's "
            "create-account form: add a password, tick the Turnstile "
            "checkbox, press Sign up there (you pick the email and "
            "password on the site). The app captures the session and the "
            "auto-granted license key from the window — no inbox email "
            "needed; the quota label then shows the site's real meter.\n\n"
            "Example: quota 10 FLACs, playlist needs 25 → 10 FLACs today, "
            "the other 15 per the overflow opt-ins — or "
            "skipped, back tomorrow.\n\n"
            "Right edge of this row: “Sign in with Beatport…” — the "
            "subscription twin. Lane: Auto picks the demo lane until you "
            "sign in with a Beatport account.\n\n"
            "Without pywebview it degrades to a scripted email-only POST "
            "with a generated address; if that answers “Turnstile "
            "required”, the site's signup wants a captcha the script can't "
            "answer — sign up once in a real browser, or reuse the browser "
            "session via the CLI (pro_engine.py --import-session TOK "
            "--cookie VAL, or --cf-token).")
        self._bind_tip(self.btn_signin,
            "Sign in with Beatport\n"
            "The other world on this row: you have a Beatport subscription "
            "(Pro / Download tier). Sign in with your Beatport account and "
            "the lane streams unlimited FLACs from your subscription — no "
            "demo quota, no signup window.\n\n"
            "Two-field dialog (username + password); the password touches "
            "disk zero times — only the token bundle lands in the token "
            "file.\n\n"
            "Example: subscription active → sign in here → Lane: Auto "
            "resolves to My Streaming → a 144-track playlist = 144 FLACs, "
            "no meter to watch.\n\n"
            "No subscription? Press Sign up on this row's left for the "
            "free demo lane.")

        # 2.2.51: the collapse body - 2.2.50's opening plan row is gone
        # (row 1's chip cluster and the bar's chips carry the same counts);
        # the Beatport rows open the body, the SoundCloud strip takes
        # slot-1 when sc is picked.
        self._router_body = [r2, r3, r3b, self._sc_strip]

        # Disabled state when the router modules are missing.
        if not self._router_ok:
            for w in (r1, r2, r3, r3b):
                for c in w.winfo_children():
                    try:
                        c.configure(state="disabled")
                    except tk.TclError:
                        pass
            ttk.Label(rcard, text="source_router.py not found next to the app — "
                                  "Beatport routing disabled.",
                      foreground=WARN).pack(fill="x", pady=(4, 0))

        # Beatport/SoundCloud row layout (initial sync; every policy
        # change re-syncs through _save_policy → _router_rows_sync).
        self._router_rows_sync()

        # Plan-preview table (packed on demand between actions and HUD).
        self.plan_frame = ttk.Frame(self.root, style="Card.TFrame", padding=(8, 6))
        # Compare strip (2.2.12): header row carries the bulk weak buttons,
        # the SC-vs-BP panel fills the space under the table. Pack order is
        # what matters: header top, strip bottom, table left, bar right.
        # 2.3.4: v8's chip cluster row sits ABOVE the header row - tracks,
        # platform counts, weak, no match, skip, the review verdicts,
        # duplicates and as-is counts, left-aligned on the card, with the
        # header row (hint + bulk weak buttons) below it.
        chips = ttk.Frame(self.plan_frame)
        chips.pack(side="top", fill="x", pady=(0, 4))
        self._plan_chips = chips    # 2.3.4: the align math subtracts it
        phdr = ttk.Frame(self.plan_frame)
        phdr.pack(side="top", fill="x", pady=(0, 4))
        ttk.Label(phdr, text="Click a row to compare both uploads · "
                  "right-click to opt it out · hover a row for the full "
                  "match reasons",
                  foreground=FG_GHOST, font=("Segoe UI", 8)).pack(side="left")
        ttk.Button(phdr, text="Reject all weak",
                   command=self._plan_weak_bulk_reject).pack(side="right")
        ttk.Button(phdr, text="Accept all weak",
                   command=self._plan_weak_bulk_accept).pack(side="right",
                                                             padx=(0, 6))
        # 2.3.2 put the verdict pills on the header row; 2.3.4 moves the
        # whole cluster back up to v8's own chip row (the _phdr_pills name
        # stays - the paint code and the align math key off it).
        self._phdr_pills = ttk.Frame(chips)
        self._phdr_pills.pack(side="left")
        # 2.3.4: v8's .chips row carries a border-bottom hairline.
        tk.Frame(chips, bg="#2e323c", height=1).pack(side="bottom",
                                                     fill="x")
        # 2.2.62: the strip lives in a canvas wrapper: a frame's reqheight
        # ignores -height (and this Tk's pack has no propagate), a canvas's
        # is exactly its configured height - so the wrapper pins the pack
        # and a taller card can no longer reflow the table, trim the x bar
        # (transiently) or push the HUD bar down per selection.
        # 2.2.63: 236 -> 178. The pin only has to cover the tallest card
        # (measured 164); 236 left a ~72px dead shadow band under the
        # cards. 178 keeps 14px of head-room and the pin stays constant.
        self._cmp_wrap = tk.Canvas(self.plan_frame, height=178, bg=CARD,
                                   highlightthickness=0, bd=0)
        self._cmp_wrap.pack(side="bottom", fill="x")
        self.plan_cmp = tk.Frame(self._cmp_wrap, bg=CARD, padx=2, pady=2)
        self._cmp_win = self._cmp_wrap.create_window((0, 0),
                                                     window=self.plan_cmp,
                                                     anchor="nw")
        self._cmp_wrap.bind("<Configure>",
                            lambda e: self._cmp_wrap.itemconfigure(
                                self._cmp_win, width=e.width))
        # 2.2.62: the item's height follows the frame's reqheight (set at
        # the end of each build) - binding pc's own Configure back into the
        # item would be self-referential: the item decides pc's height, so
        # the loop freezes at whatever it was first.
        # 2.2.44: 10px strip under the table - the x bar's home. Packed
        # after cmp so it stacks above it; the bar is a child of the strip,
        # not of the table, so the overlay can no longer eat the last row's
        # bottom edge. The log Text below is the pack's expand sink and
        # absorbs the strip; the table keeps its 12 rows (probe-measured).
        xbar_pad = tk.Frame(self.plan_frame, bg=CARD, height=SB_TRACK)
        # 2.2.62: after= the canvas wrapper - plan_cmp is a canvas window
        # item now, not a packed sibling, and after= demands a packed one.
        xbar_pad.pack(side="bottom", fill="x", after=self._cmp_wrap)
        # 2.3.10: reqheight ignores -height, so the pad collapsed to ~0px
        # and the x bar's canvas (a child of the pad, placed at rely=1.0)
        # floated over its neighbours - every reflow moved it, and the
        # dark panel beneath showed through (video F9/F10 - the strip
        # vanished and came back with a "dark shadow"). pack_propagate
        # False pins the pad to its requested 10px slot from the start.
        xbar_pad.pack_propagate(False)
        self._xbar_pad = xbar_pad      # 2.2.62: align math reads its height
        # 2.2.62: any relayout of the strip re-triggers the bar's paint.
        xbar_pad.bind("<Configure>",
                      lambda e: self._xbar.sync()
                      if getattr(self, "_xbar", None) else None)
        self._cmp_f_head = tkfont.Font(family="Segoe UI", size=8, weight="bold")
        self._cmp_f_title = tkfont.Font(family="Segoe UI", size=10, weight="bold")
        self._cmp_f_body = tkfont.Font(family="Segoe UI", size=9)
        # 2.3.0 v8: the FROM badge column and the one-per-row
        # track-before/arrow/track-after pair replace the old Track +
        # "Beatport match" columns. _fit_plan_columns still fits every
        # width to the longest cell after each render, so these are only
        # starting values.
        cols = ("idx", "frm", "before", "arr", "after", "sdur", "bdur",
                "fmt", "quota", "why")
        # 2.3.4: the mockup's th carries text-transform:uppercase - Tk has
        # no text-transform, so the strings carry it.
        heads = {"idx": "#", "frm": "FROM", "before": "TRACK BEFORE",
                 "arr": "", "after": "TRACK AFTER",
                 "sdur": "SC DUR", "bdur": "BP DUR", "fmt": "FORMAT",
                 "quota": "QUOTA", "why": "WHY"}
        self.plan_tv = ttk.Treeview(self.plan_frame, columns=cols,
                                    show="headings", height=12, selectmode="browse")
        self._plan_cols, self._plan_heads = cols, heads
        for c, w, anc in (
                ("idx", 36, "w"), ("frm", 40, "center"),
                ("before", 200, "w"), ("arr", 24, "center"),
                ("after", 200, "w"), ("sdur", 52, "e"),
                ("bdur", 52, "e"), ("fmt", 52, "w"),
                ("quota", 74, "e"), ("why", 260, "w")):
            self.plan_tv.heading(c, text=heads[c])
            self.plan_tv.column(c, width=w, anchor=anc)
        tvsb, tv_sync = self._add_dark_scrollbar(self.plan_tv,
                                                 self.plan_tv.yview)
        self._plan_tv_sb = tvsb   # 2.3.4: overlay sync lifts it above ov
        # 2.3.4: the ybar's scroll callback is also the cell overlay's
        # scroll hook - Tk fires yscrollcommand on every yview change
        # (bar drag, wheel moveto, programmatic), so the overlay
        # re-places from the fresh bbox map on every one. 2.3.7: the
        # sync is debounced (one per scroll burst, 50 ms) - a drag used
        # to queue an after_idle sync per pixel step and the mid-burst
        # syncs read half-realized bbox maps (the scroll flip).
        def _tv_yscroll(*a):
            tv_sync(*a)
            # 2.3.13: same-event tracking - the overlay re-places from
            # the shifted anchor in THIS event, not 50 ms after the
            # burst (the scroll smear); the debounce stays as settle.
            self._plan_ov_track()
            self._plan_ov_sync_scheduled()
        self.plan_tv.configure(yscrollcommand=_tv_yscroll)
        # horizontal scrollbar: content-fitted columns can overflow a narrow
        # window, and without it the right-hand columns are unreachable.
        # 2.2.44: parented to the strip under the table, not to the table.
        xsb, x_sync = self._add_dark_scrollbar(xbar_pad,
                                               self.plan_tv.xview, axis="x")
        self._xbar = xsb          # 2.2.62: re-sync after every strip rebuild
        # 2.3.4: xview shifts the columns under the overlay - re-place.
        def _tv_xscroll(*a):
            x_sync(*a)
            self._plan_ov_sync_scheduled()
        self.plan_tv.configure(xscrollcommand=_tv_xscroll)
        # 2.2.62: the tree's height comes from its own -height (a row count,
        # set by _align_plan_rows) instead of the pack's leftover, so the
        # sub-row remainder stays as dark card gap above the x bar.
        self._plan_phdr = phdr         # 2.2.62: align math reads its height
        # 2.2.62: fill="x" (not "both") plus the treeview's own -height (a
        # row count): the packed height becomes exactly heading + n rows, so
        # the sub-row slack - which Tk repaints as a duplicated last row
        # when the view is clamped at the bottom - disappears. _align_plan_rows
        # sets -height from the cavity; the leftover stays dark card gap.
        self.plan_tv.pack(side="left", fill="x", expand=True)
        # 2.3.3: the frame's Configure re-fits the columns as well as the
        # row count - the why column's stretch flip (fit vs overflow) has
        # to re-decide when the window resizes, or Tk's clamp leaves the
        # xbar inert after a shrink. The fit runs through
        # _plan_refit_pass: Tk clamps the pinned columns to a 20px floor
        # after the binding fires, so one fit does not stick.
        self.plan_frame.bind("<Configure>",
                             lambda e: self._align_plan_rows())
        # 2.3.3: the resize re-fit, debounced 250 ms on the tree's own
        # Configure (and on the root's, for resizes landing before the
        # tree is mapped). Tk clamps the pinned columns to a 20px floor
        # during its configure pass and can re-clamp from idle tasks, so
        # the re-fit waits for the resize cascade to settle, then runs the
        # 3-pass chain; the pass-0 sum check breaks the oscillation a
        # width write would otherwise start. An immediate tv-level binding
        # storm-ed instead: 360 column writes in one pump window.
        def _plan_refit_debounce(e):
            job = getattr(self, "_plan_refit_job", None)
            if job:
                self.plan_tv.after_cancel(job)

            def _settle():
                # align first: the cascade's last align can run while the
                # frame cavity is transiently tiny (probe: the table stuck
                # at one row after a shrink), so the settled pass re-counts
                # rows at the final height before re-fitting columns.
                self._align_plan_rows()
                self._plan_refit_pass()
                self._plan_overlay_sync()
            self._plan_refit_job = self.plan_tv.after(250, _settle)
        self.plan_tv.bind("<Configure>", _plan_refit_debounce, add="+")
        # 2.3.15: the sync's two cache invalidators on the same event -
        # the geometry cache and the column-width cache. A resize fires
        # Configure on the treeview (column drags included), so the
        # caches are only as stale as one event.
        self.plan_tv.bind("<Configure>", self._on_plan_tv_configure,
                          add="+")
        self.root.bind("<Configure>", _plan_refit_debounce, add="+")
        # 2.2.37: both bars place themselves; 2.2.44: the y bar overlays the
        # table's right edge, the x bar lives on the strip below the table;
        # wheel over the table flashes both, Shift+wheel scrolls sideways.
        # 2.2.46: the write-only self._plan_bars tuple that lived here is
        # gone - nothing ever read it back; both bars place themselves.

        def _plan_wheel(e):
            delta = getattr(e, "delta", 0)
            if not delta:
                return
            if e.state & 1:                       # Shift: sideways
                first, last = self.plan_tv.xview()
                span = max(last - first, 0.01)
                step = -span * (delta / 120.0) * 0.25
                self.plan_tv.xview_moveto(min(max(first + step, 0.0), 1.0))
            else:
                # ttk Treeview does not scroll on the wheel natively (probe
                # check: yview unchanged across a wheel event), so the manual
                # scroll below is load-bearing, not a fallback.
                first, last = self.plan_tv.yview()
                span = max(last - first, 0.01)
                step = -span * (delta / 120.0) * 0.25
                self.plan_tv.yview_moveto(min(max(first + step, 0.0), 1.0))
                # 2.3.13: yview_moveto does NOT fire yscrollcommand (probe:
                # 40 movetos, zero scroll events - the wheel path only ever
                # got the 30 ms settle arm below), so the same-event track
                # is called here too; the arm stays as the settle re-anchor.
                self._plan_ov_track()
            self.root.after(30, lambda: (xsb.sync(), tvsb.sync(),
                                         self._plan_ov_sync_scheduled()))
            # 2.3.13: break - without it the event also reaches the Treeview
            # class bind (tk::MouseWheel %W y %D -40.0), which scrolls an
            # EXTRA 40 px per notch (round-4 probe: one notch moved 5 rows
            # for a 2-row target; shift-wheel gained a stray vertical
            # scroll too). The manual scroll above is the only scroll the
            # plan table wants.
            return "break"
        self.plan_tv.bind("<MouseWheel>", _plan_wheel, add="+")
        self._fit_plan_columns()
        # 2.3.4 (v8 parity): the tags no longer paint the whole row -
        # the platform colour lives in the FROM badge (overlay-drawn)
        # and the chip cluster. Every tag carries the neutral body fg;
        # "weak" keeps its amber (the fate tint the quota cell echoes
        # in words as "· weak").
        for tag, colour in (("bpflac", FG), ("bpaac", FG),
                            ("sc", FG), ("yt", FG),
                            ("dim", FG), ("weak", "#e8c46a")):
            self.plan_tv.tag_configure(tag, foreground=colour)
        self.plan_tv.bind("<ButtonPress-3>", self._on_plan_rclick)
        self.plan_tv.bind("<<TreeviewSelect>>", self._on_plan_select)
        self._plan_pad = pad

    def _plan_refit_pass(self, n=0):
        """2.3.3: re-fit the columns after a resize. Tk clamps the pinned
        columns to a 20px floor during its own configure pass (probe: all
        nine crushed to 20 on a 1460->1210 shrink while why survived at
        1489) and can re-clamp from idle tasks, so the refit runs in three
        passes 40 ms apart - the last lands after Tk's final clamp. Pass 0
        skips when the widths already match the last refit's, which breaks
        the loop a width write would otherwise start: refit writes widths
        -> tree re-configures -> Tk re-clamps -> refit ..."""
        tv = self.plan_tv

        def _col_sum():
            # 2.3.12: guarded - a blipped column read (transient configure
            # state, a mid-flight refit) used to escape this callback into
            # _tk_crash and popup-stack (probe 2026-12-30). A failed read
            # skips the pass; the next Configure re-arms it.
            try:
                return sum(int(tv.column(c, "width")) for c in self._plan_cols)
            except (tk.TclError, ValueError):
                return -1

        cur = _col_sum()
        if cur < 0:
            return
        if n == 0 and cur == getattr(self, "_plan_refit_sum", -1):
            return
        self._fit_plan_columns()
        self._plan_refit_sum = _col_sum()
        if n < 2:
            tv.after(40, lambda: self._plan_refit_pass(n + 1))

    def _src_sc_only(self):
        """2.2.52: SoundCloud checked alone = the sc strip mode."""
        return bool(self.var_src_sc.get()) and not bool(self.var_src_bp.get())

    def _src_sc_fallback(self):
        """2.2.52: both checked = the old SoundCloud opt-in - misses and
        overflow past the caps (AAC first) take the SoundCloud path."""
        return bool(self.var_src_sc.get()) and bool(self.var_src_bp.get())

    def _src_click(self, var):
        """2.2.52: source-checkbox command. The pair needs at least one
        source, so unchecking the only checked box switches to the other
        (radio-like) instead of leaving zero sources; then save + resync."""
        other = self.var_src_sc if var is self.var_src_bp else self.var_src_bp
        if not var.get() and not other.get():
            other.set(True)
        self._save_policy()

    def _policy_source_mode(self):
        """The router's source_mode behind the two source checkboxes:
        Beatport → auto (bp_only when "Skip no match" is on), SoundCloud
        alone → sc_only; both → auto (the SC fallback rides bp_overflow).
        bp_first was a legacy alias — identical routing, no longer in the
        UI; old configs load through it unchanged."""
        if self._src_sc_only():
            return "sc_only"
        return "bp_only" if self.var_skip_none.get() else "auto"

    def _router_rows_sync(self):
        """Pack/unpack the Beatport rows (quota label, r2, r3, signup) vs
        the SoundCloud info strip — picking a source re-renders rows 2/3 of
        the same card. Deterministic repack: pack order follows the pack()
        call order, so forget-and-repack in one pass keeps the row sequence
        exact (a plain pack would append at the card's end). A missing
        SoundCloud source box greys "Skip no match" out checked — the
        router skips no-match rows regardless of this checkbox then
        (rev-4.1; rev 3 keyed it to the FLAC only preset)."""
        if not hasattr(self, "_router_r1"):
            return
        sc = self._src_sc_only()
        for w in (self.lbl_quota, self._router_r2,
                  self._router_r3, self._router_r3b, self._sc_strip,
                  self.lbl_entitle):
            w.pack_forget()
        if not sc:
            self.lbl_quota.pack(side="right")
        # 2.2.50: the body rows pack through the disclosure bar's single
        # authority now, so a source switch cannot resurrect a collapsed
        # body or leave a row out of sequence.
        self._apply_router_body(sc)
        if self._entitle_shown:
            self.lbl_entitle.pack(fill="x", pady=(4, 0))
        sc_off = (not sc) and not self._src_sc_fallback()
        self.chk_skip_none.configure(
            state=("disabled" if sc_off else "normal"))
        if sc_off:
            self.lbl_skip_tag.pack(side="left", padx=(4, 0),
                                   after=self.chk_skip_none)
        else:
            self.lbl_skip_tag.pack_forget()
        if hasattr(self, "_ov_hint"):
            self._ov_hint.configure(text=self._ov_hint_text())
        self._lane_paint()

    def _save_policy(self):
        """Router-widget command handler: keep cfg current on every change
        (the section has no other save trigger) and re-sync the row layout
        (Beatport rows vs the SoundCloud strip, implied-skip tag)."""
        if not hasattr(self, "var_src_bp"):
            return
        mode = self._policy_source_mode()
        self.cfg.update({
            "source_mode": mode,
            "src_bp": bool(self.var_src_bp.get()),
            "src_sc": bool(self.var_src_sc.get()),
            "bp_lane": self.var_lane.get(),
            "auto_weak": bool(self.var_auto_weak.get()),
            "weak_edit_sc": bool(self.var_weak_edit_sc.get()),
            "bp_only": mode == "bp_only",
            "bp_overflow": self._ov_steps(),
            "bp_redo_flac": bool(self.var_redo.get()),
            "bp_subfolder": bool(self.var_subfolder.get()),
        })
        self.save_cfg()
        self._router_rows_sync()
        self._source_btn_paint()

    def _source_btn_paint(self):
        """2.2.20: the accent follows the playlist source. Beatport routes
        through Plan — a Download without a plan would bypass the router and
        grab the SoundCloud side as-is — so with no plan pending the Download
        button greys out and Plan turns blue; a pending plan re-blues
        Download (it fetches the plan). SoundCloud downloads direct, so
        Download turns blue again and Plan greys out. Missing router modules
        behave like SoundCloud (Plan is dead anyway). While a plan is being
        routed neither button is touched — "Planning…" owns them until
        plan_done/plan_err repaints."""
        if self._plan_running:
            return
        bp = self.var_src_bp.get() and self._router_ok
        plan_first = bp and not self._plan_doc
        self.start_btn.configure(
            style="TButton" if plan_first else "Accent.TButton",
            state="disabled" if plan_first else "normal")
        self.plan_btn.configure(
            style="Accent.TButton" if plan_first else "TButton",
            state="normal" if bp else "disabled")

    def _ov_steps(self):
        """rev-4.1 opt-in checkboxes → the router's step list (fixed
        aac → sc order; the router re-sorts anyway). 2.2.52: the "sc"
        step rides the source pair - both boxes checked = the old
        SoundCloud opt-in."""
        steps = []
        if self.var_ov_aac.get():
            steps.append("aac")
        if self._src_sc_fallback():
            steps.append("sc")
        return steps

    def _ov_hint_text(self):
        """Live hint for the opt-in row — one plain sentence per state:
        the hint states the ROUTE, the hint-tooltip keeps the mechanism.
        2.2.28 (preview §3, 1B+2D): the static "After the 10 FLACs:" row
        label dies — its claim was false in two of three lane states —
        and the cap words live inside the PRO sentences where the lane
        makes them true (user's wording: "After the 10 FLACs", not the
        draft's "Past the")."""
        if self._lane_effective() == "stream":
            return ("Every track as FLAC — no meter. The boxes only catch "
                    "Beatport's misses.")
        aac = self.var_ov_aac.get()
        sc = self._src_sc_fallback()
        if aac and sc:
            return ("After the 10 FLACs: AAC (50/day), then SoundCloud, "
                    "then skip.")
        if aac:
            return ("After the 10 FLACs: AAC 256 continues (its 50/day), "
                    "then skip.")
        if sc:
            return ("After the 10 FLACs: SoundCloud takes the rest (AAC "
                    "first when checked).")
        return ("After the 10 FLACs: nothing checked — the rest skips and "
                "returns tomorrow.")

    def _router_policy(self):
        """Widget state → router policy dict (§5.1 keys). The quota day-rolls
        here too, not just at config load: a session left open across midnight
        must not plan (or re-route a retry) against yesterday's counts — F5's
        retry-next-day semantics live in this rollover."""
        q = self.cfg.get("bp_quota") or {}
        today = time.strftime("%Y-%m-%d")
        if str(q.get("day", "")) != today:
            q = {"flac": 0, "aac": 0, "day": today}
            self.cfg["bp_quota"] = q
            self.save_cfg()
        mode = self._policy_source_mode()
        return {
            "source_mode": mode,
            "bp_lane": self.var_lane.get(),
            "auto_weak": bool(self.var_auto_weak.get()),
            "weak_edit_sc": bool(self.var_weak_edit_sc.get()),
            "bp_only": mode == "bp_only",
            "bp_overflow": self._ov_steps(),
            "subfolder": "playlist" if self.var_subfolder.get() else "flat",
            "duration_tol": float(self.cfg.get("bp_duration_tol", 10.0)),
            "bp_throttle": float(self.cfg.get("bp_throttle", 0.5)),
            "quota_used": {"flac": int(q.get("flac", 0)),
                           "aac": int(q.get("aac", 0))},
        }

    def _router_policy_cfg(self):
        """Tk-free router policy (B10): the same keys as _router_policy but
        from cfg — _save_policy mirrors every widget change into cfg, so cfg
        is always current. Worker-thread callers (_plan_worker, _retry_worker)
        must not touch var_*.get(): a Tk var read from a non-main thread needs
        a pumping mainloop (B7's lesson, generalized — _retry_worker died with
        'main thread is not in main loop' on its first var read and degraded
        every live retry to verbatim replay)."""
        q = self.cfg.get("bp_quota") or {}
        today = time.strftime("%Y-%m-%d")
        if str(q.get("day", "")) != today:
            q = {"flac": 0, "aac": 0, "day": today}
            self.cfg["bp_quota"] = q
            self.save_cfg()
        src = self.cfg.get("source_mode", "auto")
        return {
            "source_mode": src,
            "bp_lane": self.cfg.get("bp_lane", "auto"),
            "auto_weak": bool(self.cfg.get("auto_weak", False)),
            "weak_edit_sc": bool(self.cfg.get("weak_edit_sc", True)),
            "bp_only": src == "bp_only",
            "bp_overflow": self.cfg.get("bp_overflow", []),
            "subfolder": ("playlist"
                          if self.cfg.get("bp_subfolder", True) else "flat"),
            "duration_tol": float(self.cfg.get("bp_duration_tol", 10.0)),
            "bp_throttle": float(self.cfg.get("bp_throttle", 0.5)),
            "quota_used": {"flac": int(q.get("flac", 0)),
                           "aac": int(q.get("aac", 0))},
        }

    def _router_clients(self, log=None, lane=None):
        """Lane clients for planning and downloading. Token bundle choice
        follows the engine's _link_token_path precedence: LINK first, web
        as fallback. 2.2.39: the old web-first order picked the web bundle
        whenever both files existed, and the web OAuth app's `app:docs`
        scope answers 403 "You do not have permission" on /download/ and
        /stream/ (live cross-test 2026-12-28: web 403 on all four quality
        tiers + stream, the LINK `app:locker` bundle 200 on every one) —
        12/12 tracks of a run failed that way. A LINK-token-only setup
        still works (web absent -> link), web-only still works.
        `lane` is a plain-string override for worker-thread callers —
        var_lane.get() from a non-main thread needs a pumping mainloop
        ("main thread is not in main loop"), so the plan/confirm/retry
        paths hand the policy snapshot's lane in instead (B7)."""
        if _bm is None:
            return None
        if lane is None:
            lane = self.var_lane.get()
        tok = os.path.join(_DL_DIR, "beatport-tokens.json")
        link = os.path.join(_DL_DIR, "beatport-tokens-link.json")
        if os.path.isfile(link):
            token_path = link       # LINK first: app:locker can stream+download
        elif os.path.isfile(tok):
            token_path = tok        # web fallback (app:docs scope only plans)
        else:
            token_path = tok        # neither: resolve_lanes reports no lanes
        return _bm.resolve_lanes(lane_pref=lane, log=log,
                                 token_path=token_path)

    def _lane_stream_resolved(self):
        """True when auto resolves to My Streaming right now — the token
        cache is present. File checks only, mirroring _router_clients'
        tok→link precedence; no network probe."""
        return (os.path.isfile(os.path.join(_DL_DIR, "beatport-tokens.json"))
                or os.path.isfile(
                    os.path.join(_DL_DIR, "beatport-tokens-link.json")))

    def _lane_effective(self):
        """The lane in effect right now: the radio pin wins, auto delegates
        to the token cache. One answer for the whole card — the hint and
        the ghost both ask this (2.2.26: the hint used to ask the token
        cache only, so with a token it claimed My Streaming under every
        radio, PRO demo pin included)."""
        lane = self.var_lane.get() if hasattr(self, "var_lane") else "auto"
        if lane == "stream":
            return "stream"
        if lane == "pro":
            return "pro"
        return "stream" if self._lane_stream_resolved() else "pro"

    def _lane_status(self):
        """Ghost-label report: ONE string per EFFECTIVE lane (2.2.30 —
        the old pair said the same thing in two voices: "lane: …
        (pinned)" under a pin, "resolves to: … (token cache found)"
        under auto). The radio shows the pin and the Auto tip shows the
        resolution rule, so the reasons were noise: pinned My Streaming
        and auto My Streaming now read identically. The PRO parenthetical
        is lane info (the quota), not resolution info, so it stays."""
        if self._lane_effective() == "stream":
            return "lane: My Streaming"
        return "lane: PRO demo (10 FLACs + 50 AAC per 24 h)"

    def _fit_px(self, text, max_px):
        """Pre-break `text` into lines that measure under max_px in
        TkDefaultFont units (rendered px ≈ units × 0.76, measured round-6),
        so wraplength never has to split a word mid-glyph at the row edge."""
        fnt = getattr(self, "_fit_font", None)
        if fnt is None:
            fnt = self._fit_font = tkfont.Font(root=self.root)
        return _fit_lines(text, fnt.measure, max_px)

    def _lane_paint(self):
        """Repaint the PRO-row ghost (left of the sign-in button, 2.2.25).
        Called at build, on policy/source change (_router_rows_sync), after
        verify/quota (_refresh_quota_label), and on the sign-in worker's
        queue result."""
        if not hasattr(self, "lbl_lane_ghost"):
            return
        text = self._lane_status()
        msg = getattr(self, "_lane_msg", "")
        if msg:
            text += "  " + msg
        self.lbl_lane_ghost.configure(text=self._fit_px(text, 210))

    def _bp_signin(self):
        """Sign in with Beatport: two-field dialog (username + password
        with a show/hide toggle), then engine login() on a worker thread.
        A Toplevel because this file has no simpledialog precedent; the
        caption strip goes dark via dark_titlebar() like every other
        window in the app. Password lifetime: memory only, until
        login() returns the token bundle."""
        if _bpe is None:
            self._lane_msg = "beatport_engine.py not found next to the GUI"
            self._lane_paint()
            return
        dlg = tk.Toplevel(self.root)
        dlg.title("Sign in with Beatport")
        dlg.resizable(False, False)
        # The Toplevel's own background is Tk's light default — every gap
        # between the (dark, themed) widgets showed it. The other popups
        # paint their window bg=BG; this one does the same.
        dlg.configure(bg=BG)
        ttk.Label(dlg, text="Beatport username:").grid(
            row=0, column=0, sticky="w", padx=18, pady=(14, 3))
        eu = ttk.Entry(dlg, width=36)
        eu.grid(row=1, column=0, padx=18, sticky="ew")
        ttk.Label(dlg, text="Password:").grid(
            row=2, column=0, sticky="w", padx=18, pady=(12, 3))
        ep = ttk.Entry(dlg, width=36, show="•")
        ep.grid(row=3, column=0, padx=(18, 0), sticky="ew")
        var_show = tk.BooleanVar(value=False)

        def _toggle():
            ep.configure(show="" if var_show.get() else "•")

        ttk.Checkbutton(dlg, text="Show password", variable=var_show,
                        command=_toggle).grid(row=3, column=1,
                                              sticky="w", padx=(10, 18))

        # Verdict line (2026-12-27): Sign in used to destroy the dialog on
        # click and bury the answer ("✓ signed in as …" / "sign-in failed:
        # …") in the lane row far away. The Test button keeps the dialog
        # open and answers in place — the login attempt is auth-only, no
        # download is involved either way.
        var_verdict = tk.StringVar(value="")
        lbl_verdict = ttk.Label(dlg, textvariable=var_verdict,
                                foreground=FG_DIM, wraplength=330,
                                justify="left")
        lbl_verdict.grid(row=4, column=0, columnspan=2, sticky="w",
                         padx=18, pady=(12, 0))

        def ok(_e=None):
            user, pw = eu.get().strip(), ep.get()
            if not user or not pw:
                return
            dlg.destroy()
            self.btn_signin.configure(state="disabled")
            self._lane_msg = "Signing in…"
            self._lane_paint()
            threading.Thread(target=self._bp_signin_w, args=(user, pw),
                             daemon=True).start()

        def test():
            user, pw = eu.get().strip(), ep.get()
            if not user or not pw:
                var_verdict.set("Enter a username and password first.")
                lbl_verdict.configure(foreground=WARN)
                return
            btn_signin.configure(state="disabled")
            btn_test.configure(state="disabled")
            var_verdict.set("Checking the login — nothing downloads…")
            lbl_verdict.configure(foreground=FG_DIM)

            def verdict(msg):
                # Rides the same ("lane", …) queue message the Sign in path
                # uses: success starts with ✓, anything else is the reason.
                self._signin_verdict_cb = None
                var_verdict.set(msg)
                lbl_verdict.configure(
                    foreground=OK if msg.startswith("✓") else WARN)
                btn_signin.configure(state="normal")
                btn_test.configure(state="normal")

            self._signin_verdict_cb = verdict
            threading.Thread(target=self._bp_signin_w, args=(user, pw),
                             daemon=True).start()

        btns = ttk.Frame(dlg)
        btns.grid(row=5, column=0, columnspan=2, pady=(14, 14))
        btn_signin = ttk.Button(btns, text="Sign in", command=ok)
        btn_signin.pack(side="left", padx=(0, 8))
        btn_test = ttk.Button(btns, text="Test", command=test)
        btn_test.pack(side="left", padx=(0, 8))
        ttk.Button(btns, text="Cancel", command=dlg.destroy).pack(side="left")
        self._bind_tip(btn_test,
                       "Test login\nTries the Beatport login without "
                       "downloading anything: the verdict appears in this "
                       "dialog. On success the token is saved and the lane "
                       "switches to My Streaming; on failure the reason "
                       "shows here — fix the password and try again.")
        dlg.bind("<Return>", ok)
        dlg.bind("<Escape>", lambda _e: dlg.destroy())
        # Any close path (Cancel, Escape, the window's ×) must drop the
        # verdict callback, or the queue would deliver into a dead dialog.
        dlg.bind("<Destroy>",
                 lambda _e: setattr(self, "_signin_verdict_cb", None))
        dlg.transient(self.root)
        dlg.grab_set()
        eu.focus_set()
        # Open over the GUI, centred on it. The other popups inherit the
        # owner's centre from the window manager, but a cascade can drop a
        # new top-level off to the side; this one asks for its spot (the
        # tooltip's winfo_rootx trick, dialog-sized). Clamped so a small
        # monitor can't push it off-screen.
        dlg.update_idletasks()
        dw, dh = dlg.winfo_width(), dlg.winfo_height()
        px, py = self.root.winfo_rootx(), self.root.winfo_rooty()
        pw, ph = self.root.winfo_width(), self.root.winfo_height()
        sw, sh = dlg.winfo_screenwidth(), dlg.winfo_screenheight()
        x = min(max(px + (pw - dw) // 2, 8), sw - dw - 8)
        y = min(max(py + (ph - dh) // 2, 8), sh - dh - 8)
        dlg.geometry(f"+{x}+{y}")
        # Dark caption strip like the main GUI — a bare Toplevel ships with
        # Windows' white default. The hwnd only exists once the window is
        # mapped, so one retry after the map settles (same trick as the
        # clean-free-dl window).
        dark_titlebar(dlg)
        dlg.after(200, lambda: dark_titlebar(dlg))

    def _bp_signin_w(self, user, pw):
        """Worker: engine login() (cookie jar -> authorize -> exchange ->
        token bundle saved to beatport-tokens.json, the file the router
        already prefers). Result rides the queue as ("lane", msg)."""
        try:
            bundle = _bpe.login(user, pw,
                                log=lambda m: self.q.put(("log", m))) or {}
            name = bundle.get("username") or user
            self.q.put(("lane", "✓ signed in as %s" % name))
        except Exception as exc:
            self.q.put(("lane", "sign-in failed: %s: %s"
                        % (type(exc).__name__, exc)))

    def start_plan(self):
        """Plan button: extract + route the checked playlists (and pasted
        URLs) into the preview table. Nothing downloads."""
        if not self._router_ok:
            return
        if (self.worker and self.worker.is_alive()) or self._plan_running:
            messagebox.showinfo(APP_TITLE,
                                "A download, preview or plan is already running.")
            return
        try:
            urls = self.read_cfg()
        except OSError as exc:
            messagebox.showerror(APP_TITLE,
                                 f"Cannot use the download folder:\n{exc}")
            return
        with_url = [p for p in self.cfg["playlists"] if p["url"]]
        playlists = [p for p in with_url if p.get("on", True)]
        if not urls and not playlists:
            if with_url:
                messagebox.showwarning(
                    APP_TITLE, "Every playlist is unticked — tick one to "
                               "include it in the plan, or paste a song URL.")
            else:
                messagebox.showwarning(APP_TITLE,
                                       "Paste at least one song URL or a "
                                       "playlist URL to plan.")
            return
        # Zen cookies need a resolved profile root before the worker spawns
        # (build_options reads cfg["zen_profile"] verbatim and raises on an
        # empty one): the same guard Download and Preview already carry —
        # Plan was the one button that skipped it, so a Zen session that had
        # never downloaded died here with a RuntimeError in the log.
        if not self._resolve_zen_for_run("plan not started"):
            return
        self._plan_running = True
        self.plan_btn.configure(state="disabled", text="Planning…")
        self.bar.set_text("Planning…")
        self.bar["value"] = 0
        threading.Thread(target=self._plan_worker, args=(urls, playlists),
                         daemon=True).start()

    def _plan_worker(self, urls, playlists):
        """Extract per-entry data + run the router — all network (SC api-v2
        for titles/durations, BP search for matches), worker thread only.
        Emits plan_done / plan_err on the queue."""
        try:
            policy = self._router_policy_cfg()

            def log(m):
                self.q.put(("log", m))

            entries = []
            used_names = set()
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
            for u in urls:
                sub = self.cfg["folder"]
                arch = (os.path.join(sub, "archive.txt")
                        if self.cfg.get("skip_seen", True) else None)
                n = 0
                for e in self._extract_plan_entries(u):
                    n += 1
                    entries.append(self._plan_entry_for(e, sub, arch, n))
            if not entries:
                self.q.put(("plan_err",
                            "nothing to plan — no entries extracted"))
                return
            log("Planning %d entr(ies) — %s, lane %s, overflow %s, weak %s…" % (
                len(entries), policy["source_mode"], policy["bp_lane"],
                "+".join(policy["bp_overflow"]) or "none",
                "auto-confirm" if policy["auto_weak"] else "preview"))
            clients = self._router_clients(log=log,
                                           lane=policy["bp_lane"])
            if _bm is not None and not (clients or {}).get("stream") \
                    and not (clients or {}).get("pro"):
                log("No Beatport lane available — no token bundle beside the "
                    "app and no PRO session. Sign up for the PRO demo below, "
                    "or everything routes to SoundCloud.")
            # Persistent cache (2.2.8): the file ADDS older searches to
            # the session dict (in-memory wins on collision), the plan
            # runs with a parallel search pre-fill (workers=3), and the
            # merged cache is written back so a restart doesn't re-pay
            # for a playlist planned minutes ago.
            bp_cache_load(self._bp_cache)
            rows, meta = _sr.plan_rows(entries, policy, clients=clients,
                                       cache=self._bp_cache, log=log,
                                       workers=3)
            # 2.3.10: plan_done goes out BEFORE the cache write-back -
            # the save re-reads the cache file and re-dumps it (~0.6s
            # measured on the 22 MB file) and used to gate the whole
            # reveal on the worker's behalf: the rows are final at
            # plan_rows' return, the cache is a restart optimisation,
            # not a plan input. The save still runs here, right after;
            # only the queue order swapped.
            self.q.put(("plan_done", {"rows": rows, "meta": meta,
                                      "policy": policy,
                                      "generated": time.strftime("%Y-%m-%dT%H:%M:%S")}))
            bp_cache_save(self._bp_cache)
            self._plan_entitlement(clients)
        except Exception as exc:                              # noqa: BLE001
            self.q.put(("plan_err", "%s: %s" % (type(exc).__name__, exc)))

    def _extract_plan_entries(self, url):
        """Flat-extract one URL (track or playlist) into the Downloader's
        entry shape — the same _entries_for the download path uses."""
        import yt_dlp
        d = Downloader(self.q.put, self.cancel, self.pause)
        opts = build_options(self.cfg, self.ffmpeg)
        opts["extract_flat"] = "in_playlist"
        with yt_dlp.YoutubeDL(opts) as ydl:
            return d._entries_for(ydl, url)

    def _plan_entry_for(self, e, sub, arch, idx):
        """Router entry for one flat-extracted entry — shared with the
        --plan CLI passthrough (router_entry_for, module level)."""
        return router_entry_for(e, sub, arch, idx)

    def _playlist_folder_name(self, p, used_names):
        """Folder name + path for one playlist spec, with the blank-name
        resolution and duplicate-name uniquification that _collect_jobs and
        the router plan must agree on. Returns (name, subpath)."""
        raw_name = (p["name"] or "").strip()
        from_sc = not raw_name
        if raw_name:
            base = self.safe_folder_name(raw_name)
        else:
            # Blank name: use the set's own title from SoundCloud (oEmbed,
            # author tail stripped; URL slug as fallback) so it lands in a
            # folder named after the playlist instead of a generic
            # "Playlist". Reuse the title already resolved for the ghost
            # preview so the folder matches what was shown.
            sc_title = ""
            if self._pl_title_cache.get(p["url"]):
                sc_title = self._pl_title_cache[p["url"]]
            else:
                sc_title = sc_set_title(p["url"])
                if sc_title:
                    self._pl_title_cache[p["url"]] = sc_title
            base = self.safe_folder_name(sc_title)
        name, n = base, 2
        while name.casefold() in used_names:
            name, n = f"{base} ({n})", n + 1
        used_names.add(name.casefold())
        # Log the FINAL folder name (post-uniquification), both branches:
        # the named one confirms what was typed, the blank one says where
        # the name came from (2.2.43, "shortest" scheme).
        if not from_sc:
            self.log_line(f"Folder name set: “{name}”.", "info")
        elif sc_title:
            self.log_line(f"Folder name from SoundCloud: “{name}”.", "info")
        else:
            self.log_line(f"Folder name unresolvable — using “{name}”.",
                          "info")
        pf = (p.get("folder") or "").strip()
        if not pf:
            sub = os.path.join(self.cfg["folder"], name)
        elif os.path.isabs(pf):
            sub = pf
        else:
            sub = os.path.join(self.cfg["folder"], pf)
        return name, sub

    def _fit_plan_columns(self):
        """Size every column to its content: width = the longest cell in the
        column (heading included) plus padding. Fullscreen then shows exactly
        the data instead of the stretch columns eating the spare width; the
        spare goes under Why (the one stretchable column) so the table runs
        edge to edge, and the xscrollbar covers narrow windows."""
        tv = self.plan_tv
        try:
            fdesc = ttk.Style().lookup("Treeview", "font")
            if isinstance(fdesc, str):
                fnt = tkfont.nametofont(fdesc)
            else:
                fnt = tkfont.Font(font=fdesc)
        except tk.TclError:
            fnt = tkfont.nametofont("TkDefaultFont")
        pad = 30
        vals = [[] for _ in self._plan_cols]
        for iid in tv.get_children():
            for k, v in enumerate(tv.item(iid, "values")):
                if k < len(vals):
                    vals[k].append(str(v))
        # 2.3.4: the overlay draws every cell, so the image widths
        # (_plan_ov_w) - not the stale item values - size the columns.
        ovw = getattr(self, "_plan_ov_w", None) or {}
        for k, c in enumerate(self._plan_cols):
            w = fnt.measure(self._plan_heads[c]) + pad
            if c in ovw:
                w = max(w, int(ovw[c]) + 20)
            else:
                for v in vals[k]:
                    w = max(w, fnt.measure(v) + pad)
            # 2.3.3: minwidth is the crush floor. Tk's treeview re-clamps
            # every pinned column to a 20px floor on each internal
            # configure - including the one the width write itself
            # triggers - so a width-only write oscillates: refit writes
            # 2218, Tk crushes to 9x20+why, refit writes again, forever
            # (probe: 360 column writes in one pump window, not one of
            # them a 20 - Tk writes the 20s in C). minwidth=content parks
            # the crush on the content hug instead: the columns survive,
            # the sum stays, the scrollregion overflows, the xbar lives.
            tv.column(c, width=w, minwidth=w)
        # 2.3.3: the stretch column is Tk's x-scroll killer. When the
        # content sum overflows a narrow window, Tk shrinks the one
        # stretchable column to fit instead of overflowing: the
        # scrollregion stays the viewport, xview() reads (0, 1), the xbar
        # goes inert and Why collapses to a sliver (probe: sum 2218 vs
        # viewport 1460, xview pinned at (0, 1); after a narrow resize the
        # sum itself had been clamped down to 1206). So Why stretches only
        # when everything fits - the spare-width fill that keeps a wide
        # window edge to edge; overflow means every column pinned at its
        # content hug and the xbar alive. Re-evaluated on resize via the
        # debounced Configure refit.
        sum_w = sum(int(tv.column(c, "width")) for c in self._plan_cols)
        vw = tv.winfo_width()
        tv.column("why", stretch=bool(vw > 1 and sum_w <= vw))
        # 2.3.4: re-place the overlay after the widths settle. A sync
        # that ran while the columns still carried pre-fit (stretched)
        # widths left the why label with a 420px image spanning a final
        # 240px column - the label frame does not clip its children, so
        # the text painted past the table edge and over the ybar thumb
        # (probe v8 right-edge audit). Every fit now ends with a sync.
        self._plan_overlay_sync()

    def _render_plan(self, payload):
        """Treeview + summary line from a plan payload. BP rows default
        to accepted; the right-click toggle (2.2.77: the double-click
        shortcut is gone). Re-called after every toggle (the
        rows are few — a full re-render beats surgical cell edits), so the
        confirm-state init only fires for a NEW payload — a toggle re-render
        must preserve the user's choices."""
        fresh = (self._plan_doc is not payload
                 or len(self._plan_conf) != len(payload.get("rows") or []))
        self._plan_doc = payload
        rows = payload["rows"]
        meta = payload.get("meta") or {}
        if fresh:
            # 2.2.69: any row with a Beatport match is decidable (weak or
            # strong), so BP rows default accepted like pending weak ones.
            self._plan_conf = [True if (
                r.get("pending_confirm")
                or (r.get("source") or "").startswith("BP")) else False
                for r in rows]
        self.plan_tv.delete(*self.plan_tv.get_children())
        self._plan_ov_rows = {}      # 2.3.4: fresh overlay specs
        self._plan_ov_w = {}

        def _fmtd(s):
            try:
                s = int(round(float(s)))
            except (TypeError, ValueError):
                return ""
            return "%d:%02d" % (s // 60, s % 60)

        # 2.3.0: one folder-stem pass per render, shared by every row's
        # duplicate probe. Plan rows carry no folder of their own, so the
        # folder comes from the entry's sub when it has one, else the cfg.
        # The platform/weak counters follow the RESOLVED FROM badge (a
        # rejected BP row delivers via SC and counts as SC), so the chip
        # bar and the table can never disagree.
        stems = {}
        dup_n = 0
        bp_n = sc_n = yt_n = weak_n = 0
        for r in rows:
            sub = (r.get("entry") or {}).get("sub") \
                or self.cfg.get("folder") or ""
            if sub and sub not in stems:
                try:
                    stems[sub] = folder_stems(sub)
                except Exception:                              # noqa: BLE001
                    stems[sub] = {}

        for i, r in enumerate(rows):
            ent = r.get("entry") or {}
            src = r.get("source") or "?"
            pending = bool(r.get("pending_confirm"))
            if not self._plan_conf[i] and src.startswith("BP"):
                src = "SC"          # 2.2.69: rejected match → SC fallback
            cv = r.get("chosen_variant") or {}
            # 2.3.0 v8: FROM is the delivering platform - BP* keeps its
            # badge, SC keeps SC, and a pasted YouTube URL (SC source with
            # a Youtube extractor) reads YT.
            if src.startswith("BP"):
                frm = "BP"
                tag = "bpflac" if src == "BP-FLAC" else "bpaac"
            elif (ent.get("extractor_key") or "") == "Youtube":
                frm, tag = "YT", "yt"
            else:
                frm, tag = "SC", "sc"
            if frm == "BP":
                bp_n += 1
            elif frm == "YT":
                yt_n += 1
            else:
                sc_n += 1
            weak = r.get("tier") == "WEAK" and src.startswith("BP")
            if weak:
                weak_n += 1
            # 2.3.7 (v8): the pair title - TRACK BEFORE/AFTER shows the
            # platform that DELIVERS the row: a BP row's pair is the
            # Beatport title (its name + mix name, the same composition
            # the compare strip's BP card uses), an SC/YT row's is the
            # upload's own. "Same platform, else any": a BP row whose
            # variant carries no title falls back to the upload's.
            pair_raw = ent.get("title") or ""
            if frm == "BP" and cv.get("title"):
                pair_raw = "%s%s" % (cv.get("title"),
                                     " — %s" % cv.get("mix_name")
                                     if cv.get("mix_name") else "")
            # fate tokens on the AFTER cell: what the delivery changes
            bits = []
            if weak:
                bits.append("weak" if self._plan_conf[i] else "weak → SC")
            try:
                _nc, asks = uncensor_title(ent.get("title") or "")
            except Exception:                                  # noqa: BLE001
                asks = []
            if asks:
                bits.append("? asks")
            # 2.3.1: the folded preview verdict refines the fate tokens -
            # the preview's asks beats the static uncensor guess, and a
            # cleanable row says so on the after cell; the Why column
            # carries the verdict's note.
            rev_note = ""
            kind = ""
            rev = getattr(self, "_plan_rev", None)
            if rev:
                hit = rev.get((ent.get("title") or "").strip().casefold())
                if hit:
                    kind, rev_note, _t0, _tick = hit
                    bits = [b for b in bits if b != "? asks"]
                    if kind == "clean":
                        bits.append("cleaned")
                    elif kind == "asks":
                        bits.append("? asks")
            # 2.3.4: a rev-asks row whose tokens live in the folded
            # preview's tracks carries them there - the static uncensor
            # guess came up empty for this row, so pull the asks for
            # the overlay's dotted underline.
            if not asks and any(b == "? asks" for b in bits):
                for t in getattr(self, "_plan_rev_tracks", None) or []:
                    if (t.get("title") or "").strip().casefold() == (
                            ent.get("title") or "").strip().casefold():
                        _a = t.get("asks")
                        if isinstance(_a, (list, tuple)):
                            asks = list(_a)
                        break
            is_dup = self._plan_dup(stems, ent)
            if is_dup:
                bits.append("duplicate")
                dup_n += 1
            after = _disp_clean(pair_raw) or r.get("query") or "?"
            # 2.3.4 (v8): the fate title - the ask parenthetical (the
            # popup settles it) or, on a clean verdict, the trimmed
            # trailing parenthetical come off the after cell; the
            # before cell keeps the raw title and carries the mark -
            # dotted amber for the ask, salmon strike for the cut.
            _after_t = after
            _fc = _after_t.casefold()
            if asks:
                for _a in asks:
                    _tok = (_a if isinstance(_a, str)
                            else str(_a.get("token") or "")).casefold()
                    if not _tok:
                        continue
                    _at = _fc.find(_tok)
                    if _at < 0:
                        continue
                    _lo = _fc.rfind("(", 0, _at)
                    _hi = _fc.find(")", _at)
                    if _lo >= 0 and _hi > _lo:
                        _after_t = (_after_t[:_lo]
                                    + _after_t[_hi + 1:]).strip()
                    break
            elif kind == "clean":
                _s = _after_t.rstrip()
                if _s.endswith(")"):
                    _lo = _s.rfind("(")
                    if _lo > 0 and _s[:_lo].strip():
                        _after_t = _s[:_lo].rstrip()
            if bits:
                after += "  ·  " + "  ·  ".join(bits)
            qc = r.get("quota_cost") or {}
            if src.startswith("BP"):
                qcost = ("F" if qc.get("flac")
                         else ("A" if qc.get("aac") else ""))
                # 2.3.4 (v8): the quota column speaks in words - "credit
                # full"/"credit aac", not the F/A letter; a weak row that
                # was accepted says so next to the credit.
                quota_txt = ("credit full" if qc.get("flac")
                             else "credit aac")
                if weak and self._plan_conf[i]:
                    quota_txt += " · weak"
            else:
                # 2.3.0: the quota column speaks in words - SC rows spend
                # nothing, a rejected BP row falls back to SC's FLAC slot.
                qcost = "as-is" if self._plan_conf[i] else "F → SC"
                quota_txt = qcost
            fmt = {"flac": "FLAC", "aac": "AAC",
                   "best": "MP3"}.get(r.get("format"), r.get("format") or "")
            tags = (tag,)
            if pending and r.get("tier") == "WEAK":
                tags = (tag, "weak")
            bdur_v = (_fmtd(cv.get("duration"))
                      if src.startswith("BP") else "—")
            self.plan_tv.insert("", "end", iid=str(i), values=(
                ent.get("idx") or i + 1,
                frm,
                pair_raw or "?",
                "→",
                after,
                _fmtd(ent.get("duration")),
                bdur_v,
                fmt, qcost,
                ((r.get("reason") or "") + "  ·  " + rev_note
                 if rev_note else (r.get("reason") or ""))), tags=tags)
            # 2.3.4 (v8): the overlay cell specs - the images are built
            # at render-tail time (after fit, so the column widths are
            # final); _plan_ov_w carries the image widths back to fit.
            _why_t = ((r.get("reason") or "") + "  ·  " + rev_note
                      if rev_note else (r.get("reason") or ""))
            # 2.3.9: epoch stamp. _plan_overlay_sync re-inks a row's
            # cells when the epoch moved: a re-render replaces the row's
            # spec dict, and the old sel-only re-ink test left the labels
            # parked on the previous render's images - before/after pairs
            # from two different renders (one render's clean head beside
            # the other's raw tail) and stale text cells.
            self._ov_ep = getattr(self, "_ov_ep", 0) + 1
            self._plan_ov_rows[str(i)] = {
                "ov_ep": self._ov_ep,
                "n": ent.get("idx") or i + 1,
                "frm": frm,
                "before_raw": pair_raw or "?",
                "before_clean": _after_t,
                "asks": list(asks or []),
                "after_title": _after_t,
                "after_chip": ("ask" if "? asks" in bits else
                               ("dup" if "duplicate" in bits else "")),
                "sdur": _fmtd(ent.get("duration")),
                "bdur": bdur_v,
                "fmt": fmt,
                "quota": quota_txt,
                "why": _why_t,
            }

        # summary line
        try:
            s = _sr._summarize(rows)[0]
        except Exception:                                      # noqa: BLE001
            s = {}
        q_after = meta.get("quota_used") or {}
        lanes = meta.get("lanes") or {}
        # 2.2.51: the plan row is gone - row 1's chip cluster and the
        # bar's lanes/quota chips follow the same summary it printed.
        self._plan_sum_cache = dict(s) if s else {}
        self._plan_lanes_cache = lanes
        self._plan_quota_cache = q_after
        # 2.3.0: chip args carry the platform counts (BP/SC/YT/weak) and
        # the duplicate count the per-row loop resolved.
        self._plan_chip_args = (len(rows), s,
                                (bp_n, sc_n, yt_n, weak_n), dup_n)
        self._plan_chips_paint()
        self._router_bar_summary()
        if fresh:
            self._plan_cmp_idx = None
        # 2.3.10: the video's whole F2-F7 sequence (empty frame, then
        # plain rows, then the overlay visuals, then the buttons) was
        # one stage per paint - the tree mapped on the pack while the
        # overlay build, the column fit and the cover preload were still
        # queued behind it. All three measure from the cell images and
        # the spec dicts; none of them needs the tree mapped - so they
        # run BEFORE the pack now, and the first paint already carries
        # the rows, the overlay and the buttons. Unconditional, as
        # before: a toggle re-render rebuilds the overlay specs too.
        try:
            self._plan_overlay_build()   # 2.3.4: cell images + ov widths
            self._fit_plan_columns()
            # 2.3.13: the preload's 8-thread pool + per-cover after_idle
            # applies used to land inside the first paint's window (the
            # table materialized over seconds while 281 covers warmed -
            # frames 20:35:29-34). Covers are only needed when the strip
            # opens, and a cold key spawns its own fetch (2.2.60); the
            # warm-ahead waits one beat off the critical path.
            self.root.after(150, self._cmp_preload)
            # 2.3.14: the idle prebuild starts one beat after the first
            # paint (the chain self-continues at after(40) per chunk;
            # see _plan_ov_prebuild).
            self.root.after(300, self._plan_ov_prebuild)
        except Exception:                                        # noqa: BLE001
            pass
        if getattr(self, "_plan_review_frame", None) is not None:
            self.start_btn.configure(state="normal")
        if not self.plan_frame.winfo_manager():
            # 2.2.57: NOT an expand sink - the log card below is. Both
            # packed expand=True made Tk split the free space 50/50, so
            # every strip re-render or new log line moved plan_frame's
            # allocation and the tree's pixel height jumped. Sole sink:
            # the table keeps its rows while the log absorbs the strip.
            # 2.3.10: after=self.bar, not after=self._actions_row - the
            # frame packs ABOVE the HUD bar now. Packed after the row it
            # pushed the bar down (video F3 - "the progress bar moved to
            # the bottom"), and on tall plans the cavity math (minus the
            # bar's height) let the tree eat the bar's slot until the
            # bar + log card were pushed past the root's bottom edge
            # (F8 - the bar "just disappears"). Above the table the bar
            # sits INSIDE pf.winfo_y(): the cavity math accounts for it
            # and the strip at plan_frame's bottom stops riding out.
            self.plan_frame.pack(fill="both", expand=False,
                                 after=self.bar, **self._plan_pad)
        self.bar.pack(fill="x", padx=14, before=self.plan_frame)
        # 2.2.86: a plan landing while the review is up (Plan stays enabled
        # while a review is open) supersedes it - restore the table stack
        # the builder forgot, or the fresh rows land in a hidden treeview
        # under the review pane. The restore also flips propagate back on,
        # so a frame frozen at review height re-sizes to the table.
        # 2.3.10: runs after the pack now - it re-packs the table stack,
        # so a pre-pack restore could not move the table.
        if getattr(self, "_plan_review_frame", None) is not None:
            self._plan_review_restore()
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
        self.root.update_idletasks()
        self._render_plan_compare()
        # 2.2.61: deferred - the table's own reqheight only refreshes once
        # the freshly inserted rows are laid out, and a synchronous read
        # there sees an empty table and undershot the floor.
        self.root.after_idle(self._enforce_plan_floor)
        self.root.after(150, self._enforce_plan_floor)
        # 2.2.62: same deferral for the row-aligned table height.
        self.root.after_idle(self._align_plan_rows)
        self.root.after(150, self._align_plan_rows)

    def _plan_dup(self, stems, ent):
        """2.3.0: does this row's track already sit in its destination
        folder? One _disk_match per row: exact stem matches answer from
        the name list alone; containment/near/tail candidates probe the
        file's duration through ffprobe. entry["dur"] (the router's
        "duration") feeds that gate, so a same-named different edit still
        downloads - the 2.2.63 rule the SC-retry path already used."""
        sub = ent.get("sub") or self.cfg.get("folder") or ""
        if not sub:
            return False
        e2 = dict(ent, dur=ent.get("duration"))
        try:
            kind, _fn = _disk_match(stems.get(sub) or {}, e2,
                                    folder=sub, dur_tol=10.0)
        except Exception:                                      # noqa: BLE001
            return False
        return kind != ""

    def _plan_bar_ready(self):
        """2.3.1: the bar's ready line after the merged plan+review flow -
        "Ready — N tracks planned (BP x · SC y · YT z) · clean c · a asks ·
        duplicate d — press Download". The platform/duplicate counts come
        from the chip args the render resolved; the clean/ask tally from
        the review's pill counts (reset on every plan)."""
        args = getattr(self, "_plan_chip_args", None)
        if not args or not args[0]:
            return "Plan ready — press Download"
        n = args[0]
        plat = args[2] if len(args) > 2 else (0, 0, 0)
        dup_n = args[3] if len(args) > 3 else 0
        bp_n, sc_n, yt_n = plat[0], plat[1], plat[2]
        clean_n, ask_n, _asis_n = getattr(
            self, "_plan_review_counts", (0, 0, 0))
        txt = "Ready — %d tracks planned (BP %d · SC %d · YT %d)" % (
            n, bp_n, sc_n, yt_n)
        tail = []
        if clean_n:
            tail.append("clean %d" % clean_n)
        if ask_n:
            tail.append("%d ask" % ask_n)
        if dup_n:
            tail.append("%d duplicate" % dup_n)
        if tail:
            txt += " · " + " · ".join(tail)
        return txt + " — press Download"

    # ---------- folded preview review (2.3.1) ---------- #
    def _plan_rev_classify(self, tracks):
        """2.3.1: classify preview tracks the way the old review pane's
        rows did - clean (free-dl markers / censored word repaired),
        asks (ambiguous word, the popup settles it at download), as-is -
        with _no_clean_titles honoured, deduped by title. Returns
        (rev, n_clean, n_ask, n_asis); rev maps title.casefold() to
        (kind, note, original title, tickable)."""
        excluded = {e.casefold()
                    for e in (getattr(self, "_no_clean_titles", set()) or ())}
        rev, n_c, n_a, n_s = {}, 0, 0, 0
        for t in tracks:
            title = (t.get("title") or t.get("url") or "?").strip()
            key = title.casefold()
            if not title or key in rev:
                continue
            can_clean = bool(t.get("rename") or t.get("uc"))
            asks = bool(t.get("asks"))
            tickable = can_clean or asks
            if can_clean and key not in excluded:
                kind = "clean"
                n_c += 1
                note = " · ".join(lab for lab, on in (
                    ("free-dl markers removed", t.get("rename")),
                    ("censored word repaired", t.get("uc"))) if on)
            elif asks and key not in excluded:
                kind = "asks"
                n_a += 1
                note = ("ambiguous word — the “which word?” popup asks at "
                        "download; “leave as is” keeps it")
            else:
                kind = "asis"
                n_s += 1
                note = ("" if tickable else
                        "no promo tags or censored words — downloads "
                        "exactly as-is")
            rev[key] = (kind, note, title, tickable)
        return rev, n_c, n_a, n_s

    def _plan_fold_preview(self, tracks):
        """2.3.1: the preview review folds into the table instead of
        taking it over (merge mockup v8). Same classification as the old
        pane, but the verdict lands in the table's after cells and Why
        notes, the chip bar's clean/ask pills and the bar's ready line -
        no pane, nothing to go stale: the state is title-keyed, so rows
        edited mid-preview simply keep or lose their decoration."""
        self._plan_rev_tracks = list(tracks)
        rev, n_c, n_a, n_s = self._plan_rev_classify(tracks)
        self._plan_rev = rev
        self._plan_review_counts = (n_c, n_a, n_s)
        if self._plan_doc:
            self._render_plan(self._plan_doc)
        self.bar.set_text(self._plan_bar_ready())
        self.log_line("Preview finished — %d clean · %d ask · %d as-is — "
                      "press Download to fetch." % (n_c, n_a, n_s), "ok")

    def _plan_rev_toggle(self, title):
        """2.3.1: the review pane's per-row tick, moved to the strip -
        opt a title out of (or back into) every cleaning pass. Toggling
        re-classifies and re-renders table, chips and bar together."""
        exc = set(getattr(self, "_no_clean_titles", set()) or ())
        if title in exc:
            exc.discard(title)
        else:
            exc.add(title)
        self._no_clean_titles = exc
        rev, n_c, n_a, n_s = self._plan_rev_classify(
            getattr(self, "_plan_rev_tracks", None) or [])
        self._plan_rev = rev
        self._plan_review_counts = (n_c, n_a, n_s)
        if self._plan_doc:
            self._render_plan(self._plan_doc)
        self.bar.set_text(self._plan_bar_ready())
        self.log_line("%s — %s." % (
            title, "downloads as-is (cleaning opted out)" if title in exc
            else "will be cleaned at download"), "info")

    def _align_plan_rows(self):
        """2.2.62: set the treeview's -height (a row count) so the packed
        height is heading + whole rows. With the view clamped at the bottom
        Tk repeats the last row's band into the sub-row slack - the
        duplicate "where do we go" row - and the tree is the expand sink,
        so its height always landed mid-row. The leftover stays as dark
        card gap above the x bar."""
        try:
            tv = self.plan_tv
            if not tv.winfo_viewable():
                return
            rh = 0
            head = 27
            ids = tv.get_children()
            if ids:
                b0 = tv.bbox(ids[0])
                if b0 and b0[1] > 0:
                    head = b0[1]
            if len(ids) >= 2:
                b0, b1 = tv.bbox(ids[0]), tv.bbox(ids[1])
                if b0 and b1 and b1[1] > b0[1]:
                    rh = b1[1] - b0[1]
            if rh <= 0:
                rh = 35          # 2.3.4: v8 row pitch; 22 was the old floor
            pf = self.plan_frame
            # 2.2.63: the pin's height is measured, not hardcoded - align
            # used to subtract a literal 236; after the pin shrank to 178
            # that undercounted the cavity and the table collapsed to 3
            # rows.
            _chips_h = (self._plan_chips.winfo_height()
                        if getattr(self, "_plan_chips", None) else 0)
            avail = (pf.winfo_height()
                     - _chips_h
                     - self._plan_phdr.winfo_height() - 4
                     - self._xbar_pad.winfo_height()
                     - self._cmp_wrap.winfo_height() - 12)
            # 2.3.3: plan_frame is content-sized (expand=False, the log
            # card below is the sink), so the frame-height avail above is
            # circular with the row count it feeds: a transient cascade
            # align reading a tiny frame height wrote height=1 and the
            # frame locked there - every later re-count confirmed the lock
            # (probe: table stuck at one row after a shrink, settle
            # align included). The true cavity is root-relative, and a
            # settled resize re-counts rows from stable root geometry
            # instead of re-affirming the lock.
            try:
                # 2.3.10: the cavity is computed in TREE space and caps
                # avail BOTH ways (2.3.3 only raised it, and raised with
                # a frame-space figure: root height minus the log's
                # content-driven reqheight - ~2350px with 147 log lines,
                # so it almost never fired, and when it did it
                # over-allocated by the frame's fixed parts). The tree
                # then over-took the window, plan_frame took its full
                # request and the pack squeezed whatever packed after
                # it - the log card (video F3: "the log is not displayed
                # anymore"), or with the bar packed below the frame in
                # 2.3.9 the bar too (F8: "just disappears"). The log
                # card scrolls (dark scrollbar), so it keeps a fixed
                # 120px slice and the tree takes the rest. cav <= 0
                # (window below the frame can't hold the fixed parts)
                # falls back to the frame-derived avail - the status quo.
                _others = (_chips_h
                           + self._plan_phdr.winfo_height() + 4
                           + self._xbar_pad.winfo_height()
                           + self._cmp_wrap.winfo_height() + 12)
                cav = (self.root.winfo_height() - pf.winfo_y()
                       - 120 - _others)
                if cav > 0:
                    avail = cav
            except (tk.TclError, AttributeError):                   # noqa: BLE001
                pass
            rows = (avail - head) // rh
            # 2.3.3: cap at the item count - with the root-relative
            # cavity above, a tall window grows the tree past the last
            # row and the dead bands below the final item read as empty
            # table (probe: five tracks in a nine-row tree). An empty
            # table stays guarded by the rows < 1 return.
            rows = min(rows, len(ids))
            if rows < 1:
                return
            if int(tv.cget("height")) != rows:
                tv.configure(height=rows)
                # 2.3.10: the sync below reads a stale tv_h (Tcl caches
                # the tree's realized geometry until the next event), so
                # a late-added row stayed plain until some later event
                # re-synced it (video F9/F11 - row 13). after_idle
                # re-syncs once the geometry has settled.
                self.root.after_idle(self._plan_overlay_sync)
            self._plan_overlay_sync()
        except Exception:                                          # noqa: BLE001
            pass

    def _on_tracks_changed(self):
        """2.2.85: the track box and the playlist ticks ARE the plan's
        input. Once a plan is pending - or the review is up - any edit to
        either makes the plan stale: drop the document, put the table away
        and repaint, so Plan lights up blue again and Download cannot fetch
        a plan routed from different tracks. A restart used to be the only
        way out of the stale state. While a route or download is running
        the flag waits: plan_done/preview_done apply it at the end."""
        if not (self._plan_doc
                or getattr(self, "_plan_review_frame", None)):
            return
        self._tracks_dirty = True
        busy = (self._plan_running
                or (self.worker and self.worker.is_alive()))
        if not busy:
            self._tracks_dirty = False      # applied now; nothing waiting
            self._plan_stale_apply()

    def _plan_stale_apply(self):
        """2.2.85: hide the stale plan window - the review frame first (its
        pack owns the whole frame), then the table's rows, the document and
        the chip caches - and repaint the buttons so Plan turns blue again."""
        if getattr(self, "_plan_review_frame", None) is not None:
            self._plan_review_restore()
        tv = self.plan_tv
        for iid in tv.get_children():
            tv.delete(iid)
        self.plan_frame.pack_forget()   # the whole plan window goes away;
                                        # _render_plan repacks it next time
        self._plan_doc = None
        self._plan_conf = []
        self._plan_cmp_idx = None
        self._plan_sum_cache = None
        self._plan_lanes_cache = None
        self._plan_quota_cache = None
        self._plan_chip_args = None
        self._plan_ov_rows = {}         # 2.3.4: overlay cells go away
        self._plan_ov_w = {}
        self._plan_chips_paint()
        self._router_bar_summary()
        self._source_btn_paint()
        self.bar.set_text("Tracks changed - the plan was cleared; "
                          "press Plan again")
        self._align_plan_rows()

    def _plan_set_conf(self, i, accept):
        """2.2.69: the one write path for a row's accept/reject decision -
        right-click and the bulk buttons all stay consistent (2.2.77:
        double-click gone); full re-render like every toggle before it."""
        if not self._plan_doc or not (0 <= i < len(self._plan_doc["rows"])):
            return
        if self._plan_conf[i] == accept:
            return
        self._plan_conf[i] = accept
        self._render_plan(self._plan_doc)
        self.log_line("Row %d: %s." % (i + 1, "accepted — Beatport"
                                       if accept else
                                       "rejected — SoundCloud fallback"),
                      "info")

    # ------------------------------------------------------------------
    # 2.3.4 (v8 parity): the cell overlay.
    #
    # The mockup's table is a grid of cells with their own treatments -
    # a platform badge in FROM, a struck-through (cut) tail and a
    # dotted-underlined (ask) span in the title, a fate chip beside the
    # cleaned title, a right-aligned quota, a wrapped grey WHY. Tk's
    # Treeview has no per-cell image or fg (row tags only), so the
    # overlay - a plain tk.Frame placed over the rows area - draws each
    # cell as a label (a PIL image wherever spans or badges are needed)
    # placed from tv.bbox(). 1px frames paint the heading border and the
    # row separators. The overlay is click-through: it re-generates the
    # tree's events on the treeview with widget-relative coordinates,
    # and the right-click handler prefers the row it hit-tested.
    # ------------------------------------------------------------------

    _OV_TTF = {"reg": r"C:\Windows\Fonts\segoeui.ttf",
               "bold": r"C:\Windows\Fonts\segoeuib.ttf",
               "mono": r"C:\Windows\Fonts\consola.ttf"}
    # 2.3.4: the FROM badge hues - the mockup's --bp/--sc/--yt pairs.
    _OV_PTAG = {"BP": ("#253a26", "#7ec97e"),
                "SC": ("#3a2417", "#ff8a4d"),
                "YT": ("#3a2020", "#ff6b62")}

    def _ov_font(self, key, size):
        """2.3.4: a truetype at px size; PIL's default face when the
        font file is missing - a table never dies over a glyph face."""
        from PIL import ImageFont
        try:
            return ImageFont.truetype(self._OV_TTF[key], size)
        except (OSError, IOError):
            try:
                return ImageFont.load_default(size=size)
            except TypeError:
                return ImageFont.load_default()

    def _ov_photo(self, img, w=None):
        """2.3.4: PIL Image -> Tk photo image. tkinter stringifies a
        bare PIL Image ("image ... does not exist"); the returned photo
        must stay referenced or the collector deletes it from under the
        label - pass the widget to park it there."""
        from PIL import ImageTk
        ph = ImageTk.PhotoImage(img)
        if w is not None:
            w._ov_ph = ph
        return ph

    def _plan_ov_items_get(self):
        """2.3.15: the item list, cached. The sync, the track shift and
        _ov_geom each used to burn a get_children round-trip per event
        (~0.1 ms each); the list only changes when the plan re-renders,
        and _plan_overlay_build clears the cache at the start of every
        render era."""
        items = getattr(self, "_plan_ov_items", None)
        if items is not None:
            return items
        try:
            items = self.plan_tv.get_children("")
        except tk.TclError:
            return ()
        self._plan_ov_items = items
        return items

    def _plan_ov_tv_wh_get(self):
        """2.3.15: (width, height) of the treeview, cached; the
        <Configure> binding above refreshes it (the cache attribute is
        _plan_ov_tv_wh - the _get suffix keeps the method and the
        attribute apart; the first name clash made the attribute
        clobber the method, probe round 5). Four winfo round-trips
        per sync became zero."""
        wh = getattr(self, "_plan_ov_tv_wh", None)
        if wh is not None:
            return wh
        try:
            wh = (self.plan_tv.winfo_width(),
                  self.plan_tv.winfo_height())
        except (tk.TclError, ValueError):
            wh = (1, 1)
        self._plan_ov_tv_wh = wh
        return wh

    def _on_plan_tv_configure(self, e):
        """2.3.15: cache invalidator - geometry from the event itself,
        column widths re-read on the next sync (dirty flag)."""
        self._plan_ov_tv_wh = (e.width, e.height)
        self._plan_ov_cw_dirty = True

    def _ov_geom(self):
        """2.3.4: (rows_top, head_h, tv_h) - the overlay's origin. 2.3.7:
        the origin anchors on the first REALIZED row, not items[0] -
        mid-scroll items[0] reports an empty bbox and the whole overlay
        used to hide for a tick (the scroll flip: the pills vanished,
        then reappeared on the next sync). Row pitch is uniform, so the
        anchor is the first realized row's box shifted back to row 0;
        with nothing realized at all the last known origin is reused.
        The origin is self-consistent - sync subtracts it from every row
        bbox and adds it back as the frame's y - so the shift cancels."""
        tv = self.plan_tv
        items = self._plan_ov_items_get()
        if not items:
            return None
        b = self._ov_first_bbox(items)
        if not b:
            last = getattr(self, "_plan_ov_geom_last", None)
            if last is None:
                return None
            # 2.3.12: the fallback pair is a STALE era - flag it so the
            # sync defers instead of solving a window from the wrong
            # scroll era (the sliver-frame latch, mech probe T2).
            self._plan_ov_anchor_fresh = False
            return (last[0], last[1], self._plan_ov_tv_wh_get()[1])
        # 2.3.8: stash the anchor - the sync's row arithmetic reads it
        # (every row's box = anchor + pos*pitch; no per-row bbox).
        self._plan_ov_anchor = b
        self._plan_ov_anchor_fresh = True
        g = (b[1], max(14, b[1]), self._plan_ov_tv_wh_get()[1])
        self._plan_ov_geom_last = g
        return g

    def _ov_first_bbox(self, items):
        """2.3.7: the bbox of a REALIZED row, shifted back to row 0's
        position (the pitch is uniform) - the anchor _ov_geom and the
        sync's row arithmetic both read. 2.3.8: probes around the row
        the yview fraction predicts instead of walking from items[0] -
        mid-scroll on a long plan the walk cost hundreds of bbox
        round-trips per sync (measured: 152k calls / 78 ms at 400 rows,
        the scroll lag). Any realized row anchors: the shift-back is
        exact for a uniform pitch. Empty when nothing realized."""
        tv = self.plan_tv
        n = len(items)
        try:
            guess = int(tv.yview()[0] * n)
        except (tk.TclError, ValueError, IndexError):
            guess = 0
        if guess < 0:
            guess = 0
        if guess > n - 1:
            guess = n - 1
        for d in range(n):
            for k in (guess - d, guess + d):
                if 0 <= k < n:
                    try:
                        b = tv.bbox(items[k])
                    except tk.TclError:
                        b = ()
                    # 2.3.12: a zero-height bbox is a degenerate
                    # realized row - its shift-back pitch would be the
                    # `or 20` fallback, mis-anchoring every band; skip
                    # it and keep the spiral going.
                    if b and b[3]:
                        return (b[0], b[1] - k * b[3], b[2], b[3])
        return ()

    def _ov_badge(self, frm, sel):
        """2.3.4: the FROM badge (mockup .gut .ptag): the platform's
        letters in 9px Consolas on the platform tint. The sel bg only
        matters for the cache key - the badge never covers a cell bg."""
        from PIL import Image, ImageDraw
        bg, fg = self._OV_PTAG.get(frm, ("#31343d", "#aeb3bd"))
        font = self._ov_font("mono", 12)
        bb = font.getbbox(frm)
        tw, th = bb[2] - bb[0], bb[3] - bb[1]
        pw, ph = tw + 14, 17
        img = Image.new("RGB", (pw, ph), bg)
        d = ImageDraw.Draw(img)
        d.rounded_rectangle([0, 0, pw - 1, ph - 1], radius=3, fill=bg)
        d.text(((pw - tw) // 2 - bb[0], (ph - th) // 2 - bb[1]), frm,
               font=font, fill=fg)
        return img

    def _ov_before(self, spec, sel):
        """2.3.4: the raw title cell with the v8 span treatments. Cut
        (mockup .cut): the rejected BP title the plan cleaned - the tail
        after the longest common prefix with the cleaned text. 2.3.9:
        the cut renders as RED TEXT only - the user's rule, no crossing
        out anymore, the red alone shows what gets cleansed; the 2px
        strike line went away with it. Ask (mockup .ask): an ask token
        from the row's asks, widened to its enclosing (...) group,
        dotted-underlined amber (an ask is not a cleanse, it keeps its
        underline)."""
        from PIL import Image, ImageDraw
        bg = "#2b3a52" if sel else "#1a1c21"
        raw = spec.get("before_raw") or ""
        clean = spec.get("before_clean") or raw
        font = self._ov_font("reg", 17)
        bold = self._ov_font("bold", 17)
        rc, clc = raw.casefold(), clean.casefold()
        asks_spans = []
        for a in spec.get("asks") or []:
            if isinstance(a, str):
                tok = a
            elif isinstance(a, dict):
                tok = str(a.get("token") or "")
            else:
                continue
            tok = tok.casefold()
            if not tok:
                continue
            at = rc.find(tok)
            if at < 0:
                continue
            # widen to the enclosing ( ... ) group - v8 underlines the
            # whole "(extended mix)" paren, not the bare token.
            lo = rc.rfind("(", 0, at)
            hi = rc.find(")", at)
            if lo >= 0 and hi > lo:
                asks_spans.append((lo, hi + 1, "#e8c46a", "ask",
                                   "#c99a3f"))
            else:
                asks_spans.append((at, at + len(tok), "#e8c46a", "ask",
                                  "#c99a3f"))
        spans = list(asks_spans)
        # 2.3.7: minimal-diff strike. The longest common prefix AND the
        # longest common suffix frame the changed window; only the window
        # strikes (v8 rule, confirmed on the preview: a dropped head
        # strikes the head, a changed word strikes the word, a dropped
        # tail strikes the tail, untouched parts stay plain). The old
        # rule struck from the first divergence to the END of the raw
        # title, which crossed out whole titles whenever the change sat
        # near the front. Window edges widen to whole words so "GO$PEL"
        # strikes as one word, never "$PEL".
        p = 0
        while p < len(rc) and p < len(clc) and rc[p] == clc[p]:
            p += 1
        suf = 0
        while (suf < len(rc) - p and suf < len(clc) - p
               and rc[len(rc) - 1 - suf] == clc[len(clc) - 1 - suf]):
            suf += 1
        if p < len(rc):
            a, b = p, len(rc) - suf
            while a < b and rc[a] == " ":
                a += 1
            while a < b and rc[b - 1] == " ":
                b -= 1
            if a > 0 and rc[a - 1] != " ":       # whole-word widening
                while a > 0 and rc[a - 1] != " ":
                    a -= 1
            if b < len(rc) and rc[b] != " ":
                while b < len(rc) and rc[b] != " ":
                    b += 1
            if (a < b and not any(sa < b and a < sb
                                  for sa, sb, _f, _k, _u in asks_spans)):
                # an ask span over the same range wins: an ask row keeps
                # its title intact and the underline tells the story
                # (v8 row 1); the strike is for rows the plan really
                # changed (v8 row 2).
                spans.append((a, b, "#e5766b", "cut", None))
        spans.sort()
        kept = []
        for sp in spans:                      # drop overlaps, keep first
            if not kept or sp[0] >= kept[-1][1]:
                kept.append(sp)
        spans = kept
        # paint the pieces between span boundaries
        bounds = sorted({0, len(raw)} | {b for sp in spans for b in sp[:2]})
        pieces = []
        for j in range(len(bounds) - 1):
            a, b = bounds[j], bounds[j + 1]
            if b <= a:
                continue
            kind, fg, ul = "plain", "#e8e9ec", None
            for sa, sb, sfg, sk, sul in spans:
                if sa <= a and b <= sb:
                    kind, fg, ul = sk, sfg, sul
            pieces.append((raw[a:b], kind, fg, ul))
        pw = int(sum((bold if k == "ask" else font).getlength(seg)
                     for seg, k, _fg, _ul in pieces))
        img = Image.new("RGB", (max(pw, 8) + 2, 22), bg)
        d = ImageDraw.Draw(img)
        x = 0
        for seg, kind, fg, ul in pieces:
            f = bold if kind == "ask" else font
            d.text((x, 2), seg, font=f, fill=fg)
            # 2.3.9: the cut's strike line is gone - red text only.
            # The ask underline stays (ul is None on cuts).
            if ul is not None:
                d.line([x, 19, x + f.getlength(seg) - 1, 19], fill=ul,
                       width=1)
            x += f.getlength(seg)
        return img

    def _ov_after(self, spec, sel):
        """2.3.4: the cleaned title + its fate chip (mockup .chip
        .asks/.dup - a chip label in the mockup too, not a table
        column)."""
        from PIL import Image, ImageDraw
        bg = "#2b3a52" if sel else "#1a1c21"
        font = self._ov_font("reg", 17)
        cfont = self._ov_font("bold", 12)
        title = spec.get("after_title") or ""
        chip = spec.get("after_chip") or ""
        ctxt = {"ask": "? asks", "dup": "duplicate"}.get(chip, "")
        cbg, cfg = {"ask": ("#3c3830", "#e8c46a"),
                    "dup": ("#55393d", "#ffb4ae")}.get(chip, (None, None))
        cw = 0
        if ctxt:
            bb = cfont.getbbox(ctxt)
            cw = (bb[2] - bb[0]) + 14 + 6
        img = Image.new("RGB", (int(max(font.getlength(title), 8)) + cw + 2,
                                22), bg)
        d = ImageDraw.Draw(img)
        d.text((0, 2), title, font=font, fill="#e8e9ec")
        if ctxt:
            bb = cfont.getbbox(ctxt)
            tw, th = bb[2] - bb[0], bb[3] - bb[1]
            cx = img.width - (tw + 14)
            d.rounded_rectangle([cx, 3, img.width - 1, 19], radius=3,
                                fill=cbg)
            d.text((cx + 7 - bb[0], 3 + (16 - th) // 2 - bb[1]), ctxt,
                   font=cfont, fill=cfg)
        return img

    def _ov_why_img(self, spec, sel, avail):
        """2.3.4: the WHY cell - mockup 11.5px #a6abb6 wrapped to the
        column. Returns (img, w_px); img None when the cell is empty
        (the plain tree text shows through)."""
        from PIL import Image, ImageDraw
        txt = (spec.get("why") or "").strip()
        avail = max(int(avail), 40)
        if not txt:
            return None, 0
        font = self._ov_font("reg", 15)
        words = txt.split(" ")
        lines, cur = [], ""
        for wd in words:
            t = (cur + " " + wd).strip()
            if font.getlength(t) <= avail or not cur:
                cur = t
            else:
                lines.append(cur)
                cur = wd
        if cur:
            lines.append(cur)
        if len(lines) > 2:
            # 2.3.4 (v8): WHY wraps to two lines max - the mockup's
            # lede - and the cut says so with an ellipsis instead of
            # bleeding under the next row's cell.
            lines = lines[:2]
            f2 = lines[1]
            while f2 and font.getlength(f2 + "…") > avail:
                f2 = f2[:-1].rstrip()
            lines[1] = (f2 + "…") if f2 else "…"
        bg = "#2b3a52" if sel else "#1a1c21"
        lh = 17
        if len(lines) == 1:
            img = Image.new("RGB", (int(max(font.getlength(lines[0]), 8)),
                                    18), bg)
            ImageDraw.Draw(img).text((0, 1), lines[0], font=font,
                                     fill="#a6abb6")
            return img, font.getlength(lines[0])
        img = Image.new("RGB", (avail, lh * len(lines) + 2), bg)
        d = ImageDraw.Draw(img)
        for j, ln in enumerate(lines):
            d.text((0, j * lh), ln, font=font, fill="#a6abb6")
        return img, max(font.getlength(ln) for ln in lines)

    def _plan_overlay_build(self):
        """2.3.4: measure the cell widths the column fit needs. Called
        from _render_plan before the fit; the placement itself happens
        in _plan_overlay_sync (it needs the final column widths).
        2.3.8: the labels are built LAZILY - sync creates a row's
        widgets the first time the row is placed
        (_plan_ov_labels_make); this pass only measures widths, with
        the cell images content-cached (_ov_img_get). 400 rows used to
        cost 5200 widget creations + 1200 PIL renders per render
        (~2.2 s - the right-click toggle freeze); a warm re-render now
        measures in ~10 ms and the first sync builds the ~13 visible
        rows."""
        rows = getattr(self, "_plan_ov_rows", None) or {}
        tv = self.plan_tv
        ov = getattr(self, "_plan_ov_frame", None)
        if ov is not None:
            for w in ov.winfo_children():
                w.destroy()
        else:
            ov = tk.Frame(tv, bg="#1a1c21", bd=0, highlightthickness=0)
            self._plan_ov_frame = ov
        # 2.3.15: the clip canvas. A placed child of a Frame is NOT
        # clipped - a band below the overlay's bottom edge would paint
        # over the panel under the tree, and never-forget keeps the
        # off-window bands placed. A tk.Canvas DOES clip placed
        # children (pixel-verified), so the bands become its children.
        # ov stays the Frame: place/lower/cw keep working on it - a
        # Canvas's own raise/lower subcommands are item ops that
        # shadow the window stacking commands. relwidth/relheight make
        # the canvas follow ov's size for free (placed once, never
        # again).
        ovc = tk.Canvas(ov, bg="#1a1c21", bd=0, highlightthickness=0,
                        takefocus=0)
        ovc.place(x=0, y=0, relwidth=1, relheight=1)
        self._plan_ov_canvas = ovc
        self._plan_ov_lbls = {}
        self._plan_ov_cache = {}
        self._plan_ov_bg = {}
        self._plan_ov_hit = ""
        # 2.3.12: the cw cache + the defer budget (see _plan_overlay_sync).
        self._plan_ov_cw_last = {}
        self._plan_ov_retry = 0
        # 2.3.15: a new render era - the item list and the column-width
        # cache both die here (the fit re-configures every column).
        self._plan_ov_items = None
        self._plan_ov_cw_dirty = True
        if not rows:
            return
        try:
            fdesc = ttk.Style().lookup("Treeview", "font")
            body = (tkfont.nametofont(fdesc) if isinstance(fdesc, str)
                    else tkfont.Font(font=fdesc))
        except tk.TclError:
            body = tkfont.nametofont("TkDefaultFont")
        gnum = tkfont.Font(family="Segoe UI", size=8)
        self._plan_ov_fonts = (body, gnum)
        wmap = {"idx": 0, "frm": 0, "before": 0, "arr": 26, "after": 0,
                "sdur": 0, "bdur": 0, "fmt": 0, "quota": 0, "why": 220}
        for iid in rows:
            spec = rows[iid]
            # 2.3.8: the fit widths - content-cached cell images, no
            # widgets (the labels are built lazily by sync)
            wmap["idx"] = max(wmap["idx"],
                              gnum.measure(str(spec["n"])) + 20)
            wmap["frm"] = max(wmap["frm"],
                              self._ov_img_get("frm", spec, False).width
                              + 20)
            wmap["before"] = max(wmap["before"],
                                 self._ov_img_get("before", spec,
                                                  False).width + 20)
            wmap["after"] = max(wmap["after"],
                                self._ov_img_get("after", spec,
                                                 False).width + 20)
            for c in ("sdur", "bdur", "fmt"):
                wmap[c] = max(wmap[c], body.measure(spec[c]) + 20)
            wmap["quota"] = max(wmap["quota"],
                                gnum.measure(spec["quota"]) + 20)
        # 2.3.7: the heading separator is gone (v8 preview: the heading
        # and the first row share the table's top, no line between) -
        # it used to run far-left to far-right under #/FROM/TRACK BEFORE.
        self._plan_ov_w = wmap


    def _ov_img_get(self, kind, spec, sel):
        """2.3.8: the row's cell image from the content cache - badge
        (platform letters; sel-independent, the badge never covers a
        cell bg), before (raw title + span treatments) and after
        (cleaned title + chip). The key is the content the painter
        reads, so a warm re-render (right-click toggle) reuses every
        image instead of repainting 1200 of them; the cache is exact -
        same content, same image."""
        cache = getattr(self, "_plan_ov_imgcache", None)
        if cache is None:
            cache = self._plan_ov_imgcache = {}
        if len(cache) > 8000:
            cache.clear()
        if kind == "frm":
            key = ("b", spec.get("frm"), False)
            if key not in cache:
                cache[key] = self._ov_badge(spec.get("frm"), False)
            return cache[key]
        if kind == "before":
            asks = spec.get("asks") or []
            toks = tuple((a if isinstance(a, str)
                          else str(a.get("token") or ""))
                         if isinstance(a, (str, dict)) else ""
                         for a in asks)
            key = ("bf", spec.get("before_raw") or "",
                   spec.get("before_clean") or "", toks, bool(sel))
            if key not in cache:
                cache[key] = self._ov_before(spec, bool(sel))
            return cache[key]
        key = ("af", spec.get("after_title") or "",
               spec.get("after_chip") or "", bool(sel))
        if key not in cache:
            cache[key] = self._ov_after(spec, bool(sel))
        return cache[key]

    def _plan_ov_labels_make(self, iid, spec, cw=None, rw=0, rh=0):
        """2.3.8: build one row's overlay widgets - called by sync the
        first time the row is placed (lazy build; see
        _plan_overlay_build). 2.3.12: the row is a CONTAINER - the band
        is a tk.Frame and every cell is its child at band-relative
        coords, so a scroll sync places ONE band per row and the cells
        ride it. The 12 widgets + 3 parked photos cost ~1 ms; a 400-row
        plan only ever builds the rows that were actually on screen
        (plus whatever a scroll visited)."""
        ov = getattr(self, "_plan_ov_frame", None)
        ovc = getattr(self, "_plan_ov_canvas", None) or ov
        fonts = getattr(self, "_plan_ov_fonts", None)
        if ov is None or not fonts:
            return {}
        body, gnum = fonts
        if cw is None:
            cw = getattr(self, "_plan_ov_w", None) or {}
        labels = {}
        # 2.3.4/2.3.12: the full-row band - first child of the clip
        # canvas (tk stacking follows creation order, so it stacks
        # behind every cell), bg flipped with the selection, placed by
        # sync at the row box; the cells are its children. 2.3.15: the
        # canvas clips it when it leaves the window - bands are never
        # forgotten, so a steady scroll places/forgot nothing.
        band = tk.Frame(ovc, bg="#1a1c21", bd=0, highlightthickness=0)
        self._bind_overlay_events(band)
        labels["band"] = band

        def _lbl(**kw):
            kw.setdefault("bg", "#1a1c21")
            kw.setdefault("bd", 0)
            kw.setdefault("highlightthickness", 0)
            l = tk.Label(band, **kw)
            self._bind_overlay_events(l)
            return l

        labels["idx"] = _lbl(text=str(spec["n"]), font=gnum,
                             fg=FG_GHOST)
        img = self._ov_img_get("frm", spec, False)
        labels["frm"] = _lbl()
        labels["frm"].configure(
            image=self._ov_photo(img, labels["frm"]))
        labels["frm"]._ov_img = img
        labels["frm"]._ov_sel = False
        img = self._ov_img_get("before", spec, False)
        labels["before"] = _lbl()
        labels["before"].configure(
            image=self._ov_photo(img, labels["before"]))
        labels["before"]._ov_img = img
        labels["before"]._ov_sel = False
        labels["arr"] = _lbl(text="→",
                             font=("Segoe UI", 11, "bold"),
                             fg="#85aaff")
        img = self._ov_img_get("after", spec, False)
        labels["after"] = _lbl()
        labels["after"].configure(
            image=self._ov_photo(img, labels["after"]))
        labels["after"]._ov_img = img
        labels["after"]._ov_sel = False
        for c in ("sdur", "bdur", "fmt"):
            labels[c] = _lbl(text=spec[c], font=body, fg="#e8e9ec")
        labels["quota"] = _lbl(text=spec["quota"], font=gnum,
                               fg="#c9ccd4")
        # 2.3.9: stamp the text cells with the spec epoch so the sync's
        # re-ink test knows they already carry this render's values.
        for _c in ("idx", "sdur", "bdur", "fmt", "quota"):
            if _c in labels:
                labels[_c]._ov_ep = spec.get("ov_ep")
        labels["why"] = _lbl()
        sep = tk.Frame(band, bg="#262931", height=1)
        self._bind_overlay_events(sep)
        labels["_sep"] = sep
        self._plan_ov_lbls[iid] = labels
        # 2.3.12: initial cell placement (band-relative); sync re-places
        # cells only when the column/band width signature changes.
        rh = rh or 35
        self._ov_cells_place(labels, iid, spec, cw, rw, rh, False,
                             "#1a1c21")
        labels["_cw_sig"] = tuple(cw.get(c, 0) for c in self._plan_cols)
        labels["_rw"] = rw
        return labels

    def _ov_cells_place(self, labels, iid, spec, cw, rw, rh, is_sel, bg):
        """2.3.12: place one row's cells inside its band frame at
        band-relative coords (x accumulates from 0; the band itself
        sits at the row's rx). Called once when the row is built and
        again when the column widths or the band width change - a
        scroll sync never re-places cells, they ride the band. The
        why-image stays content-cached on (iid, avail, bg) exactly as
        the old flat loop had it."""
        x = 0
        for col in self._plan_cols:
            l = labels.get(col)
            if l is None:
                continue
            w = cw.get(col, 0)
            if col == "idx":
                l.place(x=x + 10, y=max((rh - 13) // 2, 0))
            elif col == "frm":
                l.place(x=x + 10, y=max((rh - 17) // 2, 0))
            elif col == "arr":
                # 2.3.7: the glyph centers on the ROW. place()'s
                # anchor marks the widget's anchor POINT at (x, y),
                # so anchor="center" at (x+w/2, rh/2) centers it on
                # the row box (band-relative).
                l.place(x=x + w / 2.0, y=rh / 2.0, width=w,
                        height=rh, anchor="center")
            elif col in ("sdur", "bdur", "fmt"):
                l.place(x=x + 10, y=max((rh - 15) // 2, 0))
            elif col == "quota":
                l.place(x=x + w - 10, y=max((rh - 13) // 2, 0),
                        anchor="e")
            elif col in ("before", "after"):
                ih = l._ov_img.height
                l.place(x=x + 10, y=max((rh - ih) // 2, 0))
            elif col == "why":
                avail = w - 20
                key = (iid, avail, bg)
                if key not in self._plan_ov_cache:
                    img, _iw = self._ov_why_img(spec, is_sel, avail)
                    self._plan_ov_cache[key] = img
                img = self._plan_ov_cache[key]
                if img is not None:
                    # 2.3.8: reuse the parked photo - the old path
                    # built a fresh PhotoImage per row per sync even
                    # on a cache hit (Tk blit + GC churn).
                    if getattr(l, "_ov_ph_img", None) is not img:
                        l.configure(image=self._ov_photo(img, l))
                        l._ov_ph_img = img
                    l.place(x=x + 10, y=max((rh - img.height) // 2, 0))
                else:
                    l.place_forget()
            x += w + 1
        sep = labels.get("_sep")
        if sep is not None:
            sep.place(x=0, y=rh - 1, width=rw or max(x - 1, 1), height=1)

    def _ov_defer(self):
        """2.3.12: a sync that could not solve a trustworthy window
        (stale anchor, degenerate solve, no column widths) defers
        instead of painting wrong: retry after Tk re-realizes, bounded
        to 3 per scroll burst (_plan_ov_sync_scheduled resets the
        budget) so a permanently degenerate tree (zero height) stops
        retrying instead of looping. Tree text shows until a sync
        succeeds - the fallback layer, never a latch."""
        n = getattr(self, "_plan_ov_retry", 0) + 1
        self._plan_ov_retry = n
        if n <= 3:
            try:
                self.root.after(120, self._plan_ov_sync_scheduled)
            except (tk.TclError, ValueError):
                pass

    def _bind_overlay_events(self, w):
        """2.3.4: the overlay is click-through. Tk bindtags don't carry
        a parent frame's bindings to child labels, so every overlay
        widget binds the tree's event set and re-generates it on the
        treeview with widget-relative coordinates - the right-click
        handler hit-tests the row from y, the select handler needs no
        coordinates at all."""
        tv = self.plan_tv

        def _xy(e):
            return (e.x_root - tv.winfo_rootx(),
                    e.y_root - tv.winfo_rooty())

        def _hit(e):
            _x, y = _xy(e)
            iid = ""
            # 2.3.8: the row under y straight from the anchor arithmetic
            # (one get_children call); the realized-row walk stays as
            # the fallback for the no-anchor edges.
            b0 = getattr(self, "_plan_ov_anchor", None)
            if b0 and b0[3]:
                try:
                    its = tv.get_children("")
                    pos = int((y - b0[1]) // b0[3])
                    if 0 <= pos < len(its):
                        iid = its[pos]
                except (tk.TclError, ValueError, IndexError):
                    iid = ""
            if not iid:
                try:
                    for i2 in tv.get_children(""):
                        b2 = tv.bbox(i2)
                        if b2 and b2[1] <= y < b2[1] + b2[3]:
                            iid = i2
                            break
                except tk.TclError:
                    pass
            self._plan_ov_hit = iid

        def _press(e):
            _hit(e)
            x, y = _xy(e)
            seq = ("<Button-3>" if getattr(e, "num", 1) == 3
                   else "<Button-1>")
            try:
                tv.event_generate(seq, x=x, y=y)
            except tk.TclError:
                pass

        def _release(e):
            x, y = _xy(e)
            seq = ("<Button-3>" if getattr(e, "num", 1) == 3
                   else "<Button-1>")
            try:
                tv.event_generate(seq, x=x, y=y)
            except tk.TclError:
                pass

        def _double(e):
            x, y = _xy(e)
            try:
                tv.event_generate("<Double-Button-1>", x=x, y=y)
            except tk.TclError:
                pass

        def _motion(e):
            x, y = _xy(e)
            try:
                tv.event_generate("<Motion>", x=x, y=y)
            except tk.TclError:
                pass

        def _b1motion(e):
            x, y = _xy(e)
            try:
                tv.event_generate("<B1-Motion>", x=x, y=y)
            except tk.TclError:
                pass

        def _enter(e):
            x, y = _xy(e)
            try:
                tv.event_generate("<Enter>", x=x, y=y)
            except tk.TclError:
                pass

        def _leave(e):
            x, y = _xy(e)
            try:
                tv.event_generate("<Leave>", x=x, y=y)
            except tk.TclError:
                pass

        def _wheel(e):
            x, y = _xy(e)
            try:
                tv.event_generate("<MouseWheel>", x=x, y=y,
                                  delta=e.delta)
            except tk.TclError:
                pass

        w.bind("<ButtonPress>", _press, add="+")
        w.bind("<ButtonRelease>", _release, add="+")
        w.bind("<Double-ButtonPress>", _double, add="+")
        w.bind("<Motion>", _motion, add="+")
        w.bind("<B1-Motion>", _b1motion, add="+")
        w.bind("<Enter>", _enter, add="+")
        w.bind("<Leave>", _leave, add="+")
        w.bind("<MouseWheel>", _wheel, add="+")

    def _plan_ov_track(self):
        """2.3.13: same-event overlay tracking. The scroll commands
        used to only re-arm the 50 ms burst timer - the tree scrolled
        natively per event while the overlay stayed parked on its
        last-solved geometry, so a fast burst painted the tree's text
        at the new y under the overlay's images at the old y (the
        scroll smear: doubled rows, detached chips, doubled headers -
        frame-by-frame captures 20:35:46-54). The pitch is uniform and
        the anchor is row 0's virtual box, so a scroll shifts row 0
        linearly: the anchor's y is re-solved with one multiply and the
        window re-places from it - no bbox probe, which is exactly what
        the burst debounce waits for (mid-burst bbox maps are
        half-realized, 2.3.7). The 50 ms settle sync still re-anchors
        via bbox after the burst; anything the cache cannot answer
        (hidden overlay, stale anchor, moved row set) falls through to
        it untouched."""
        tv = self.plan_tv
        ov = getattr(self, "_plan_ov_frame", None)
        t = getattr(self, "_plan_ov_track_state", None)
        if not t or ov is None or not ov.winfo_manager():
            return
        if not getattr(self, "_plan_ov_anchor_fresh", False):
            return                      # stale era - settle sync re-solves
        head_y0, pitch, p_solve, n = t
        try:
            n_now = len(self._plan_ov_items_get())
            yv0 = float(tv.yview()[0])
        except (tk.TclError, IndexError, ValueError):
            return
        if n_now != n:
            return                      # row set moved - settle re-anchors
        p_now = int(yv0 * n)
        if p_now == p_solve or p_now < 0:
            return
        b0 = getattr(self, "_plan_ov_anchor", None)
        if not b0 or not b0[3]:
            return
        head_now = head_y0 + (p_solve - p_now) * pitch
        try:
            tv_h = self._plan_ov_tv_wh_get()[1]
        except (tk.TclError, ValueError):
            return
        self._plan_ov_anchor = (b0[0], head_now, b0[2], b0[3])
        self._plan_ov_track_g = (head_now, max(14, head_now), tv_h)
        # 2.3.15: hand the yview fraction to the sync - it used to read
        # it twice more (sb inset + track state), one round-trip each.
        self._plan_ov_yv0 = yv0
        # state tracks the shifted anchor immediately: if this sync
        # defers, the next shift still solves from where the anchor
        # actually is (no double shift); a commit rewrites it anyway.
        self._plan_ov_track_state = (head_now, pitch, p_now, n)
        self._plan_overlay_sync()

    def _plan_ov_sync_scheduled(self):
        """2.3.7: one overlay sync per scroll burst, 50 ms after the last
        y/x scroll event - a bar drag used to queue an after_idle sync
        per pixel step, and the mid-burst syncs read half-realized bbox
        maps (rows Tk had not re-realized yet)."""
        job = getattr(self, "_plan_ov_sync_job", None)
        if job:
            try:
                self.root.after_cancel(job)
            except (tk.TclError, ValueError):
                pass
        # 2.3.12: a fresh defer budget per scroll burst.
        self._plan_ov_retry = 0
        self._plan_ov_sync_job = self.root.after(50, self._plan_ov_sync_run)

    def _plan_ov_sync_run(self):
        self._plan_ov_sync_job = None
        self._plan_ov_heal = False     # fresh heal budget per burst
        self._plan_overlay_sync()
        # self-heal: the overlay hid itself while rows exist (a scroll
        # frame with no realized bbox) - retry once after Tk re-realizes.
        ov = getattr(self, "_plan_ov_frame", None)
        if (ov is not None and getattr(self, "_plan_ov_rows", None)
                and not ov.winfo_manager()
                and not getattr(self, "_plan_ov_heal", False)):
            self._plan_ov_heal = True
            self.root.after(90, self._plan_ov_heal_run)

    def _plan_ov_heal_run(self):
        self._plan_ov_heal = False
        ov = getattr(self, "_plan_ov_frame", None)
        if (ov is not None and getattr(self, "_plan_ov_rows", None)
                and not ov.winfo_manager()):
            self._plan_overlay_sync()

    def _plan_ov_prebuild(self, budget=12):
        """2.3.14: idle prebuild - the lazy build's per-row cost (~1 ms:
        14 widgets + up to 3 PIL paints + 12 cell places) used to land
        on the SCROLL path: a fast burst into new rows built them
        mid-flight, one hitch per row. Widgets now build at idle in
        chunks (budget rows per after() tick - a wheel burst in flight
        only delays the next chunk, never competes with it). A row whose
        build throws skips here; the sync's per-row isolation retries
        it at placement (T3), same as the lazy path.

        2.3.15: prebuild PLACES the band too, once the overlay is
        mapped. Band coords are pos*pitch - scroll-invariant (the frame
        origin carries the scroll, one ov.place per event) - so an idle-
        time place is always correct and the scroll path keeps ZERO
        placing work even for first-visit rows."""
        ov = getattr(self, "_plan_ov_frame", None)
        rows = getattr(self, "_plan_ov_rows", None) or {}
        if ov is None or not rows:
            return
        items = self._plan_ov_items_get()
        if not items:
            return
        # 2.3.15: the cw cache, same gate as the sync - a dirty read
        # re-walks the columns once, clean ticks cost nothing.
        cw = dict(getattr(self, "_plan_ov_cw_last", None) or {})
        if getattr(self, "_plan_ov_cw_dirty", True) or not any(cw.values()):
            try:
                cw = {}
                for c in self._plan_cols:
                    cw[c] = int(self.plan_tv.column(c, "width"))
                self._plan_ov_cw_last = cw
                self._plan_ov_cw_dirty = False
            except (tk.TclError, ValueError):
                cw = dict(getattr(self, "_plan_ov_cw_last", None) or {})
        b0 = getattr(self, "_plan_ov_anchor", None)
        rw = b0[2] if (b0 and b0[2]) else 0
        rh = b0[3] if (b0 and b0[3]) else 35
        # 2.3.15: place-on-build - only when the overlay is actually
        # placed (a render before the first sync has no origin yet;
        # the sync places those rows).
        can_place = bool(rw and rh and b0 and ov.winfo_manager())
        built = 0
        for pos, iid in enumerate(items):
            if iid in self._plan_ov_lbls:
                continue
            spec = rows.get(iid)
            if spec is None:
                continue
            try:
                labels = self._plan_ov_labels_make(iid, spec, cw, rw, rh)
            except Exception:                                  # noqa: BLE001
                continue
            if can_place and labels:
                band = labels.get("band")
                if band is not None:
                    pl = (b0[0], pos * rh, rw, rh)
                    if labels.get("_ov_pl") != pl:
                        band.place(x=pl[0], y=pl[1],
                                   width=pl[2], height=pl[3])
                        labels["_ov_pl"] = pl
            built += 1
            if built >= budget:
                break
        if built >= budget:
            try:
                self.root.after(40, lambda: self._plan_ov_prebuild(budget))
            except (tk.TclError, RuntimeError, ValueError):
                pass

    def _plan_overlay_sync(self):
        """2.3.12: the sync core, rewritten around the four failure
        classes the v2312c mechanism probe confirmed (T1-T4). The 2.3.x
        sync was one straight-line loop: any throw aborted it mid-
        window - bands placed-but-untracked survived every later diff
        (the stranded ghosts), or a half-solved window latched until a
        real re-anchor (the sliver frame that covered the tree's top
        strip and left the rest as raw tree text), and a failed
        column-width read stacked every cell at x=14 (the mixed-
        content pileup). The redo:

        - per-row isolation: one try per row - a bad row skips, the
          window commits (T3);
        - never-forget bands (2.3.15): every built row's band stays
          placed at pos*pitch inside the clip canvas for the whole era;
          off-window rows are hidden by the canvas clip, so the sync
          places only first-visit rows and forgets nothing (the old
          shown-set diff cost ~0.45 ms per place_forget);
        - cw gate: a failed width read falls back to the last good
          widths; no widths at all defers (T1);
        - anchor freshness: _ov_geom's probe-or-forget flags the stale
          geom_last era; the sync defers instead of solving from the
          wrong era (T2);
        - solve validation: degenerate pitch / window / coverage defer
          (bounded, 3 per burst) instead of latching;
        - container rows: a row's cells are children of its band frame
          at band-relative coords, placed once at build - a scroll sync
          places ONE band per row and the cells ride it (the
          responsiveness v2.3.11 had right but botched). Cells are
          re-placed only when the column or band width signature
          changes."""
        tv = self.plan_tv
        ov = getattr(self, "_plan_ov_frame", None)
        rows = getattr(self, "_plan_ov_rows", None) or {}
        if ov is None:
            return
        items = self._plan_ov_items_get()
        if not items or not rows:
            ov.place_forget()
            return
        # 2.3.15: consume the track's yview handoff FIRST - a defer
        # below must not leave a stale fraction behind for the next
        # sync to consume.
        yv0 = getattr(self, "_plan_ov_yv0", None)
        self._plan_ov_yv0 = None
        # 2.3.13: a track sync's geometry - the anchor's y shifted by
        # the scroll delta in the same event (no bbox probe; the probe
        # is what the burst debounce waits for). Consumed once; the
        # settle sync re-anchors via bbox.
        tg = getattr(self, "_plan_ov_track_g", None)
        self._plan_ov_track_g = None
        g = tg if tg is not None else self._ov_geom()
        if not g or not getattr(self, "_plan_ov_anchor_fresh", True):
            # 2.3.12: no geometry, or a STALE-era anchor (the probe
            # found nothing realized) - defer instead of solving a
            # window from the wrong era. The last placed frame stays
            # (tree text shows under/around it, never a latch).
            self._ov_defer()
            return
        head_y, head_h, tv_h = g
        ovw = max(self._plan_ov_tv_wh_get()[0], 10)
        ov.place(x=0, y=head_y, width=ovw,
                 height=max(tv_h - head_y, 1))
        # 2.3.7: LOWER the overlay instead of lifting it. The bar canvas
        # is the other child of the treeview and the canvas command
        # shadows BOTH the raise and the lower subcommands (lift()/
        # tkraise()/tk.call(w,"raise") on a Canvas are all tag_raise -
        # item ops), so the canvas can never raise itself above a lifted
        # overlay; dropping the overlay to the bottom of the sibling
        # stack puts the canvas on top instead. Children still paint
        # above their widget's own content, so the labels stay over the
        # rows either way.
        ov.lower()
        sel = set()
        try:
            sel = set(tv.selection())
        except tk.TclError:
            pass
        # 2.3.7: the ybar track starts BELOW the heading - the heading
        # owns the top strip, the bar used to start at the tree's very
        # top edge. The overlay origin drifts with the scroll (it is
        # head_h - scroll_px), so the inset remembers the last unscrolled
        # measurement. 2.3.15: the yview fraction is read ONCE per sync
        # (the track hands it over); it feeds both the inset gate and
        # the track state - two round-trips became one.
        if yv0 is None:
            try:
                yv0 = float(tv.yview()[0])
            except (tk.TclError, IndexError, ValueError):
                yv0 = -1.0
        sb = getattr(self, "_plan_tv_sb", None)
        if sb is not None:
            if yv0 == 0.0:
                self._plan_ov_head_true = head_y
            sb.set_inset_top(getattr(self, "_plan_ov_head_true", head_y))
        # 2.3.12: the cw gate - a column-width read that raises falls
        # back to the last good widths (0 stacked every cell at x=14,
        # the T1 pileup); no widths at all (no read, no cache) defers.
        # 2.3.15: the read itself only happens when dirty (a <Configure>
        # - resize or column drag - or the first sync of an era). A
        # steady scroll walks the 15 columns zero times; the cached
        # widths are exact until something re-configures the tree.
        cw = dict(getattr(self, "_plan_ov_cw_last", None) or {})
        if getattr(self, "_plan_ov_cw_dirty", True) or not any(cw.values()):
            cw = {}
            cw_ok = True
            for c in self._plan_cols:
                try:
                    cw[c] = int(tv.column(c, "width"))
                except (tk.TclError, ValueError):
                    cw_ok = False
                    cw[c] = getattr(self, "_plan_ov_cw_last", {}).get(c, 0)
            if cw_ok:
                self._plan_ov_cw_last = cw
                self._plan_ov_cw_dirty = False
            elif not any(cw.values()):
                self._ov_defer()
                return
        # 2.3.8: arithmetic row geometry. _ov_geom stashed the anchor
        # (a realized row's box); the pitch is uniform, so every row's
        # box is anchor + pos*pitch - no per-row tv.bbox and no
        # per-unrealized-row anchor walk (measured O(N^2): 400 rows
        # mid-scroll = 78k bbox round-trips / 43 ms per sync, the wheel
        # burst stutter). Only the on-screen range is placed/re-inked;
        # off-window bands stay placed and the clip canvas hides them.
        b0 = getattr(self, "_plan_ov_anchor", None)
        if not b0 or not b0[3]:
            self._ov_defer()
            return
        pitch = int(b0[3])
        top0 = b0[1]
        rx, rw = b0[0], b0[2]
        n = len(items)
        if pitch <= 0:
            self._ov_defer()
            return
        lo = max(0, (0 - top0 - pitch) // pitch)   # floor, one row of slack
        hi = min(n, (tv_h - top0) // pitch + 2)    # one row of slack
        # 2.3.12: solve validation - the window must be non-empty and
        # its bottom must reach the tree's bottom (a sliver solve is a
        # stale/degenerate geometry: defer, don't latch - T2).
        if hi <= lo or top0 + hi * pitch < tv_h - pitch:
            self._ov_defer()
            return
        rh = pitch
        bgmap = getattr(self, "_plan_ov_bg", None)
        if bgmap is None:
            bgmap = self._plan_ov_bg = {}
        cw_sig = tuple(cw.get(c, 0) for c in self._plan_cols)
        for pos in range(lo, hi):
            iid = items[pos]
            spec = rows.get(iid)
            if spec is None:
                continue
            ry = top0 + pos * pitch - head_y
            # 2.3.7: the frame origin drifts with the scroll - head_y is
            # row 0's virtual window y, so mid-scroll the visible band
            # in frame coords is [-head_y, -head_y + tv_h]. The window
            # solve lands on this band already; the test stays as the
            # safety net. A culled row needs no forget - the clip
            # canvas hides it (2.3.15).
            if ry + rh < -head_y or ry > -head_y + tv_h:
                continue
            labels = self._plan_ov_lbls.get(iid)
            if labels is None:
                # 2.3.8: lazy build - the row's widgets are created the
                # first time it is placed (see _plan_overlay_build).
                # 2.3.12: a throwing build skips the ROW (T3) - the
                # registration is the last line of the build, so a throw
                # leaves nothing half-registered and the next sync
                # retries.
                try:
                    labels = self._plan_ov_labels_make(iid, spec, cw,
                                                       rw, rh)
                except Exception:
                    # 2.3.12: per-row isolation - a throwing build
                    # skips the ROW, not the window; the next sync
                    # retries it (nothing half-registers: the build's
                    # registration is its last line).
                    continue
                if not labels:
                    continue
            try:
                is_sel = iid in sel
                bg = "#2b3a52" if is_sel else "#1a1c21"
                # 2.3.8: the bg flip only when it changed - a steady
                # scroll no longer re-configures ~8 widgets per row.
                if bgmap.get(iid) != bg:
                    labels["idx"].configure(
                        fg="#c9ccd4" if is_sel else FG_GHOST)
                    band0 = labels.get("band")
                    if band0 is not None:
                        band0.configure(bg=bg)
                    for l in (labels["idx"], labels["arr"], labels["sdur"],
                              labels["bdur"], labels["fmt"], labels["quota"],
                              labels["why"]):
                        l.configure(bg=bg)
                    bgmap[iid] = bg
                band = labels.get("band")
                if band is not None:
                    # 2.3.15: the band's coords are pos*pitch - the
                    # frame origin carries the scroll, so within one
                    # geometry era a placed band NEVER moves. Skip the
                    # place when the signature is unchanged: a steady
                    # scroll places zero bands. Nothing forgets a band
                    # any more (the clip canvas hides the off-window
                    # ones), so the signature persists for the era and
                    # a returning row does not re-place either.
                    pl = (rx, ry, rw, rh)
                    if labels.get("_ov_pl") != pl:
                        band.place(x=rx, y=ry, width=rw, height=rh)
                        labels["_ov_pl"] = pl
                ep = spec.get("ov_ep")
                # 2.3.9: text cells follow the spec too - a re-render
                # that replaced this row's dict re-configures them.
                if any(getattr(labels[c], "_ov_ep", None) != ep
                       for c in ("idx", "sdur", "bdur", "fmt", "quota")):
                    for c in ("idx", "sdur", "bdur", "fmt", "quota"):
                        labels[c].configure(text=str(spec.get(c) or ""))
                        labels[c]._ov_ep = ep
                for c in ("frm", "before", "after"):
                    l = labels[c]
                    if (getattr(l, "_ov_sel", None) != is_sel
                            or getattr(l, "_ov_ep", None) != ep):
                        # 2.3.8: content-cached - the sel variant of a
                        # row selected once stays cached for the session.
                        # 2.3.9: re-ink on spec change as well.
                        img = self._ov_img_get(c, spec, is_sel)
                        l.configure(image=self._ov_photo(img, l))
                        l._ov_sel = is_sel
                        l._ov_ep = ep
                        l._ov_img = img
                # 2.3.12: cells ride the band; they are re-placed only
                # when the column widths or the band width changed.
                if (labels.get("_cw_sig") != cw_sig
                        or labels.get("_rw") != rw):
                    self._ov_cells_place(labels, iid, spec, cw, rw, rh,
                                         is_sel, bg)
                    labels["_cw_sig"] = cw_sig
                    labels["_rw"] = rw
            except Exception:
                # 2.3.12: per-row isolation. A row that throws AFTER
                # its band landed is still tracked (no stranding) and
                # the next sync retries it. Broad catch on purpose:
                # the failure classes are Tk-level, but the re-ink
                # path also runs the painter (PIL) work.
                continue
        # 2.3.15: NO forget diff any more - the clip canvas hides the
        # off-window bands (they stay placed at pos*pitch, clipped).
        # The diff's band.place_forget was the sweep's whole cost:
        # ~0.45 ms per call (a raw-Tk bench puts place_forget at
        # 0.31-0.44 ms even for bare frames), and a one-direction
        # sweep forgets ~1.8 bands per sync while oscillation barely
        # does - the climb from 1.4 to 2.8 ms over a 30-event burst.
        self._plan_ov_retry = 0
        # 2.3.13: the track cache - row 0's virtual y, the pitch, the
        # first visible row and the row count at this solve.
        # _plan_ov_track shifts row 0 linearly from these on every
        # scroll event; a row-count change or a stale anchor
        # invalidates them (the settle sync rewrites on every commit).
        _tp = int(yv0 * n) if yv0 is not None and yv0 >= 0.0 else 0
        self._plan_ov_track_state = (head_y, pitch, _tp, n)

    def _on_plan_rclick(self, event):
        """2.2.70: right-click a plan row toggles its Beatport decision -
        opt out to SoundCloud, or back in; no menu. The row is selected
        first so the compare strip follows; SC-only rows (no BP match, not
        pending) have nothing to decide and stay put."""
        if not self._plan_doc:
            return
        # 2.3.4: the overlay labels forward their clicks, so prefer the
        # row the overlay hit-tested over a bare identify_row.
        iid = (getattr(self, "_plan_ov_hit", None)
               or self.plan_tv.identify_row(event.y))
        if not iid:
            return
        try:
            i = int(iid)
        except ValueError:
            return
        rows = self._plan_doc["rows"]
        if not (0 <= i < len(rows)):
            return
        if self.plan_tv.selection() != (iid,):
            self.plan_tv.selection_set(iid)
        r = rows[i]
        if not (r.get("pending_confirm")
                or (r.get("source") or "").startswith("BP")):
            return
        self._plan_set_conf(i, not self._plan_conf[i])
        # 2.3.13: the toggle's full re-render (2.2.69) deletes the rows
        # and the selection dies with them - the probe's B2 caught it
        # (A/B vs v2.3.12: pre-existing since the re-render design, the
        # keep-last strip only masked it in the UI). Restore the ring.
        if self.plan_tv.selection() != (iid,):
            self.plan_tv.selection_set(iid)

    # ---------- compare strip + bulk weak (2.2.12) ----------

    def _on_plan_select(self, _event):
        """Row click feeds the compare strip; the last row stays shown
        across re-renders so a toggle doesn't wipe the comparison."""
        sel = self.plan_tv.selection()
        idx = None
        if sel:
            try:
                idx = int(sel[0])
            except ValueError:
                idx = None
        self._cmp_healed = False        # 2.2.59: fresh heal budget per click
        self._render_plan_compare(idx)
        self._plan_overlay_sync()       # 2.3.4: selection band + labels

    def _plan_weak_bulk_reject(self):
        self._plan_weak_bulk(False)

    def _plan_weak_bulk_accept(self):
        self._plan_weak_bulk(True)

    def _plan_weak_bulk(self, accept):
        """Flip every pending-WEAK row at once; the per-row right-click
        toggle stays the fine-grained one."""
        if not self._plan_doc:
            return
        n = 0
        for i, r in enumerate(self._plan_doc["rows"]):
            if r.get("pending_confirm") and self._plan_conf[i] != accept:
                self._plan_conf[i] = accept
                n += 1
        self._render_plan(self._plan_doc)
        self.log_line("Bulk: %d weak row%s %s." % (
            n, "" if n == 1 else "s",
            "accepted — Beatport" if accept else "rejected — SoundCloud"),
            "info")

    _CMP_TIER_COL = {"WEAK": "#e8c46a", "STRONG": "#7ec97e",
                     "EXACT": "#7ab3e8"}
    # 2.3.0: the platform chip hues match the FROM badges - BP green,
    # SC orange, YT red - so the chip bar reads like the table.
    # 2.3.4: the v8 hues - fg takes the mockup's badge text colours,
    # flat is the --ghost pill pair, and the cut chip joins the set.
    _CMP_CHIP_BG = {"good": "#2a3737", "bad": "#3c3830", "flat": "#2d3037",
                    "cut": "#55393d",
                    "bp": "#253a26", "sc": "#3a2417", "yt": "#3a2020"}
    _CMP_CHIP_FG = {"good": "#7ec97e", "bad": "#e8c46a", "flat": "#aeb3bd",
                    "cut": "#ffb4ae",
                    # 2.3.0: platform chips carry the badge hue on the
                    # background; 2.3.4: the text takes the mockup's
                    # badge fg too (--bp-fg/--sc-fg/--yt-fg).
                    "bp": "#7ec97e", "sc": "#ff8a4d", "yt": "#ff6b62"}

    # ---------- compare-strip covers (2.2.41) ----------

    _COVER_PX = 72
    _COVER_TRIES = 3                 # 2.2.59: retry budget per cover key
    _COVER_RETRY_MS = 2500           # 2.2.59: transient-miss retry delay
    _COVER_STALE_S = 30.0            # 2.2.59: in-flight older than this =
    #                                 # dead worker, re-spawn allowed

    # 2.2.59: the old in-flight sentinel was None - the same value a
    # finished miss stores - so one transient fetch failure (timeout, SSL
    # reset, API hiccup) cached None and every later render read
    # "not b" -> thumb-less forever until restart. Distinct sentinels now:
    # None = permanent no-art, _CMP_RETRY = try again, _CMP_INFLIGHT = busy.
    _CMP_INFLIGHT = object()
    _CMP_RETRY = object()

    def _cover_cache(self):
        if not hasattr(self, "_covers"):
            self._covers = {}
            self._cover_imgs = []
            self._cover_tries = {}
            self._cover_ts = {}
            self._cover_blanks = {}       # 2.2.60: placeholder pixmaps
            self._cmp_cover_slots = {}    # 2.2.60: key -> slot Label
            self._cmp_cover_mem = {}      # 2.2.63: key -> built PhotoImage,
            # kept across rebuilds: a re-clicked row reuses the exact
            # pixmap instead of re-cropping (and GCing the old one under
            # the live Label), so the strip never shows a half-resolved
            # cover frame on a known key.
            self._cmp_cover_pils = {}     # 2.3.14: key -> worker-decoded
            # PIL Image, popped into a PhotoImage on the main thread.
            # (Plural - the singular name is the _cmp_cover_pil METHOD;
            # an instance attribute would shadow it and every worker's
            # decode call would hit a dict instead.)
        return self._covers

    def _cmp_cover_pil(self, b):
        """2.3.14: the cover decode minus the Tk step - open, RGB,
        LANCZOS fit to _COVER_PX. Pure CPU, so it runs on pool threads
        (see _cmp_preload's worker); the PhotoImage conversion stays
        main-thread in _cmp_cover_photo."""
        try:
            import io
            from PIL import Image, ImageOps
            im = Image.open(io.BytesIO(b)).convert("RGB")
            return ImageOps.fit(im, (self._COVER_PX, self._COVER_PX),
                                Image.LANCZOS)
        except Exception:                                      # noqa: BLE001
            return None

    def _cmp_cover_photo(self, b, key=None):
        """2.2.60: 72px center-crop PhotoImage for cached cover bytes, or
        None when PIL cannot read them (the slot then stays a placeholder).
        2.3.14: prefers the worker-thread decode stashed under `key`
        (popped - the PIL Image is freed once converted); the inline
        decode remains for a cold key converted before its worker
        landed."""
        im = None
        if key is not None:
            cp = getattr(self, "_cmp_cover_pils", None)
            if cp is not None:
                im = cp.pop(key, None)
        if im is None and b:
            im = self._cmp_cover_pil(b)
        if im is None:
            return None
        try:
            from PIL import ImageTk
            ph = ImageTk.PhotoImage(im)
            self._cover_imgs.append(ph)
            return ph
        except Exception:                                      # noqa: BLE001
            return None

    def _cmp_blank(self, kind):
        """2.2.60: the fixed-size slot pixmap - "q" carries a ghost "?"
        while a fetch owns the key, "e" is the plain reserved square. Both
        are built once and reused: a Label sized by its image keeps the
        strip the SAME HEIGHT with and without art, so a cover landing is
        a pixel swap inside one Label, never a relayout jump."""
        b = self._cover_blanks.get(kind)
        if b is None:
            try:
                from PIL import Image, ImageDraw, ImageFont, ImageTk
                im = Image.new("RGB", (self._COVER_PX, self._COVER_PX),
                               BG)
                if kind == "q":
                    d = ImageDraw.Draw(im)
                    try:
                        fnt = ImageFont.load_default(size=28)
                    except TypeError:
                        fnt = ImageFont.load_default()
                    d.text((self._COVER_PX // 2, self._COVER_PX // 2), "?",
                           fill=FG_GHOST, anchor="mm", font=fnt)
                b = ImageTk.PhotoImage(im)
                self._cover_blanks[kind] = b
            except Exception:                                  # noqa: BLE001
                # No PIL: a bare PhotoImage square still reserves the
                # geometry; the "?" hint is the first thing to go.
                b = tk.PhotoImage(width=self._COVER_PX,
                                  height=self._COVER_PX)
                self._cover_blanks[kind] = b
        return b

    def _cmp_cover_fetch(self, key):
        """Bytes for one compare-strip cover, fetched once per key:
        ("sc", id) via the api-v2 artwork_url square, ("bp", tid) via the
        track detail's release.image square poster - the track's own image
        field is only the 1500x250 waveform banner, so release.image leads
        and the banner is the fallback. None = no art on that side; a raise
        = transient failure (2.2.59: the worker turns it into a retry, the
        old broad except swallowed it into a permanent miss)."""
        kind, ident = key
        if kind == "sc":
            if not ident:
                return None
            url = sc_track_artwork(ident)
            if not url:
                return None
            import urllib.request
            req = urllib.request.Request(
                url, headers={"User-Agent": "Mozilla/5.0"})
            with urllib.request.urlopen(req, timeout=20) as r:
                return r.read()
        if kind == "bp" and _bpe is not None:
            if not ident:
                return None
            tp = (_bpe.LINK_TOKEN_FILE
                  if os.path.isfile(_bpe.LINK_TOKEN_FILE)
                  else _bpe.TOKEN_FILE)
            cli = _bpe.BeatportClient(token_path=tp)
            det = cli.api_get("/catalog/tracks/%s/" % ident)
            d = det.get("data", det)
            return (cli.image_bytes((d.get("release") or {}).get("image"))
                    or cli.image_bytes(d.get("image")))
        return None

    def _post_after(self, delay, fn):
        """2.3.4: after() from a worker thread. Tk's command registry
        raises "main thread is not in main loop" when the main thread is
        outside mainloop at registration time (the probe harness pumps
        with update(); a real run never sees it). Retry briefly so the
        post lands once the loop resumes instead of killing the worker -
        the cover preload threads died on exactly this race and took the
        probe run with them (probe: RuntimeError at root.after, worker
        frame, stderr)."""
        for _ in range(150):
            try:
                return self.root.after(delay, fn)
            except RuntimeError:
                time.sleep(0.02)
        return None

    def _spawn_cover_fetch(self, key):
        """2.2.59: one background fetch per in-flight sentinel. 2.2.60: the
        landing goes through _cmp_cover_apply, which swaps pixels inside
        the slot Label instead of rebuilding the strip, so a cold click
        swaps a "?" square for art without a blink; a transient miss
        re-applies after _COVER_RETRY_MS so the retry budget fires."""
        cache = self._cover_cache()

        def worker():
            try:
                got = self._cmp_cover_fetch(key)
            except Exception:                                  # noqa: BLE001
                got = self._CMP_RETRY
            cache[key] = got
            delay = (self._COVER_RETRY_MS
                     if got is self._CMP_RETRY else 0)
            self._post_after(delay, self._cmp_cover_apply)
        threading.Thread(target=worker, daemon=True).start()

    def _cmp_cover_apply(self):
        """2.2.60: covers landed - walk the live slot Labels and swap each
        one's pixmap in place (photo for bytes, plain square for a
        permanent miss, retry-and-respawn for a transient miss). No strip
        rebuild, so nothing blinks and nothing jumps; slots whose key is
        still in flight are left alone."""
        cache = self._cover_cache()
        slots = self._cmp_cover_slots
        for key in list(slots):
            lab = slots[key]
            try:
                if not lab.winfo_exists():
                    del slots[key]
                    continue
            except Exception:                                  # noqa: BLE001
                del slots[key]
                continue
            b = cache.get(key)
            if b is self._CMP_RETRY:
                if self._cover_tries.get(key, 0) < self._COVER_TRIES:
                    self._cover_tries[key] = \
                        self._cover_tries.get(key, 0) + 1
                    cache[key] = self._CMP_INFLIGHT
                    self._cover_ts[key] = time.monotonic()
                    self._spawn_cover_fetch(key)
                    continue
                lab.configure(image=self._cmp_blank("e"))
                del slots[key]
                continue
            if b is self._CMP_INFLIGHT or b == "?":
                continue                      # still out / cold again
            if not b:
                lab.configure(image=self._cmp_blank("e"))
                del slots[key]
                continue
            ph = self._cmp_cover_photo(b, key)
            if ph is None:
                continue
            lab.configure(image=ph)
            del slots[key]

    _COVER_POOL = 16                # 2.2.60: preload concurrency cap
    # 2.2.63: 4 -> 8. A row clicked mid-warm used to show its "?" ghost
    # until its fetch landed; a wider pool finishes the warm burst fast
    # enough that by the time the user clicks, the art is bytes.
    # 2.3.14: 8 -> 16 - the fetches are network-bound and the decodes
    # moved to these threads anyway (2.3.14), so the pool is the whole
    # warm burst's engine; 16 concurrent requests is nothing.

    def _cmp_preload(self):
        """2.2.60: after a plan render, warm every row's cover keys through
        a capped thread pool - SC for all rows, BP only where a match has
        an id - skipping keys the cache already owns (bytes or permanent
        miss) and keys whose in-flight marker is younger than the stale
        window. Keys are marked in-flight FIRST so a click during the burst
        reuses the fetch instead of dueling it; by the time a row is
        clicked its art is usually already bytes, so the first frame of
        the strip is the finished frame. ~2 requests per row per plan
        (SC api-v2 + CDN image, BP detail + image), once per track per
        session."""
        cache = self._cover_cache()
        rows = (self._plan_doc or {}).get("rows") or []
        todo = []
        for r in rows:
            ent = r.get("entry") or {}
            cv = r.get("chosen_variant") or {}
            for key in (("sc", ent.get("id")), ("bp", cv.get("id"))):
                if key[0] == "bp" and not key[1]:
                    continue              # NONE row: no match, no art
                if key[0] == "sc" and (ent.get("extractor_key") or "") \
                        == "Youtube":
                    continue              # 2.3.0: video id, not SC track id
                b = cache.get(key, "?")
                if b is self._CMP_INFLIGHT:
                    if time.monotonic() - self._cover_ts.get(key, 0.0) \
                            < self._COVER_STALE_S:
                        continue
                elif b != "?" and b is not self._CMP_RETRY:
                    continue              # bytes or permanent miss: done
                cache[key] = self._CMP_INFLIGHT
                self._cover_ts[key] = time.monotonic()
                todo.append(key)
        if not todo:
            return
        self.log_line("Cover preload: %d cover%s started."
                      % (len(todo), "" if len(todo) == 1 else "s"), "info")
        q = queue.Queue()
        for k in todo:
            q.put(k)

        def worker():
            while True:
                try:
                    k = q.get_nowait()
                except queue.Empty:
                    return
                try:
                    got = self._cmp_cover_fetch(k)
                except Exception:                              # noqa: BLE001
                    got = self._CMP_RETRY
                if isinstance(got, (bytes, bytearray)):
                    # 2.3.14: the decode (open + RGB + LANCZOS fit) is
                    # pure CPU - it runs HERE, on the pool thread; the
                    # main thread only does the ImageTk conversion (a
                    # Tk object, must be main-thread) when the slot
                    # lands. A warm burst used to drag every cover's
                    # full-size decode through the event loop.
                    im = self._cmp_cover_pil(got)
                    if im is not None:
                        cp = getattr(self, "_cmp_cover_pils", None)
                        if cp is not None:
                            if len(cp) > 600:
                                for k0 in list(cp)[:100]:
                                    del cp[k0]
                            cp[k] = im
                cache[k] = got
                self._post_after(0, self._cmp_cover_apply)

        for _ in range(min(self._COVER_POOL, len(todo))):
            threading.Thread(target=worker, daemon=True).start()

    def _cmp_cover_thumb(self, parent, key):
        """Fixed _COVER_PX cover slot inside `parent`, ALWAYS a Label:
        cached bytes render the photo; a key a fetch owns renders the ghost
        "?" square and registers in _cmp_cover_slots so _cmp_cover_apply
        can swap it in place; a permanent miss renders the plain square.
        Image-sized Labels keep the strip the same height either way, so
        art landing is a pixel swap - no jump, no blink, no loading frame
        (2.2.60). A cold key still spawns its fetch here; the preload pool
        warms every row's keys before the first click ever looks."""
        cache = self._cover_cache()
        slots = self._cmp_cover_slots
        b = cache.get(key, "?")
        if b is self._CMP_INFLIGHT:
            if time.monotonic() - self._cover_ts.get(key, 0.0) \
                    < self._COVER_STALE_S:
                # genuinely in flight: reserve the slot, no dupe fetch
                lab = tk.Label(parent, bg=BG, bd=0,
                               image=self._cmp_blank("q"))
                slots[key] = lab
                return lab
            b = "?"                      # dead worker: fall through
        if b == "?":
            cache[key] = self._CMP_INFLIGHT
            self._cover_ts[key] = time.monotonic()
            self._spawn_cover_fetch(key)
            b = self._CMP_INFLIGHT
        if b is self._CMP_RETRY:
            if self._cover_tries.get(key, 0) < self._COVER_TRIES:
                self._cover_tries[key] = self._cover_tries.get(key, 0) + 1
                cache[key] = self._CMP_INFLIGHT
                self._cover_ts[key] = time.monotonic()
                self._spawn_cover_fetch(key)
                b = self._CMP_INFLIGHT
            else:
                b = None                 # budget spent: plain square
        if b is self._CMP_INFLIGHT:
            # cold-spawned or retry-respawned: reserve the "?" slot; the
            # worker's landing swaps this Label in place (2.2.60)
            lab = tk.Label(parent, bg=BG, bd=0,
                           image=self._cmp_blank("q"))
            slots[key] = lab
            return lab
        if b is None:
            return tk.Label(parent, bg=BG, bd=0,
                            image=self._cmp_blank("e"))
        # 2.2.63: reuse the pixmap this key already owns when present -
        # a re-clicked row shows the finished art on its first frame
        ph = self._cmp_cover_mem.get(key)
        if ph is None:
            ph = self._cmp_cover_photo(b, key)
        if ph is None:
            return tk.Label(parent, bg=BG, bd=0,
                            image=self._cmp_blank("e"))
        self._cmp_cover_mem[key] = ph
        return tk.Label(parent, bg=BG, bd=0, image=ph)

    def _render_plan_compare(self, idx=None):
        """SC-vs-BP compare strip under the plan table: the two uploads side
        by side with Open buttons, the verdict (tier · rank · Δdur) and the
        reason's signal chips between them. Listen, then right-click the
        row to opt it out.

        2.2.59: the build is wrapped - the app runs under pythonw, so a
        throw inside a Tk callback (the worker's after(0) render included)
        had no console and left a half-built strip that nothing re-rendered;
        now it logs, retries once, and a structural verify pass 180ms after
        each render heals any incomplete strip once per selection."""
        if idx is not None:
            self._plan_cmp_idx = idx
        idx = self._plan_cmp_idx
        try:
            self._cmp_build(idx)
        except Exception as exc:                              # noqa: BLE001
            for w in self.plan_cmp.winfo_children():
                w.destroy()
            self._cover_imgs = []
            again = not getattr(self, "_cmp_exc_tried", False)
            self.log_line("Compare strip: render error (%s)%s."
                          % (type(exc).__name__,
                             " - rebuilding once." if again
                             else " - see log."), "err")
            if again:
                self._cmp_exc_tried = True
                self.root.after(250, self._render_plan_compare)
            else:
                tk.Label(self.plan_cmp, bg=CARD, fg=FG_GHOST,
                         font=self._cmp_f_body, anchor="w",
                         text="Compare strip: render error (%s) - see log."
                              % type(exc).__name__).pack(side="left",
                                                         padx=6, pady=6)
        else:
            self._cmp_exc_tried = False
        if idx is not None and not getattr(self, "_cmp_pass_pending", False):
            self._cmp_pass_pending = True
            self.root.after(180, self._cmp_verify_pass)

    def _cmp_strip_ok(self):
        """2.2.59: both panel headers and both Open buttons present, or the
        last render died mid-build / never ran. 2.3.0: the single-card
        modes (sc/yt delivery rows) build ONE header and ONE button, so
        the floor follows the selected row's mode - otherwise the verify
        pass would heal a complete single-card strip on every click."""
        heads = btns = 0
        for w in self.plan_cmp.winfo_children():
            for c in w.winfo_children():
                try:
                    if c.winfo_class() == "Label":
                        if (c.cget("text") or "") in ("SOUNDCLOUD",
                                                      "YOUTUBE",
                                                      "BEATPORT"):
                            heads += 1
                    elif c.winfo_class() == "TButton":
                        btns += 1
                except Exception:                             # noqa: BLE001
                    pass
        if getattr(self, "_cmp_mode", "bp") != "bp":
            return heads >= 1 and btns >= 1
        return heads >= 2 and btns >= 2

    def _cmp_verify_pass(self):
        """2.2.59: 180ms after a select render, confirm the strip really
        built; one heal re-render per selection, never a loop."""
        self._cmp_pass_pending = False
        if self._plan_cmp_idx is None or getattr(self, "_cmp_healed", False):
            return
        if self._cmp_strip_ok():
            return
        self._cmp_healed = True
        self.log_line("Compare strip: incomplete render - rebuilding once.",
                      "info")
        self._render_plan_compare(self._plan_cmp_idx)

    def _cmp_build(self, idx):
        for w in self.plan_cmp.winfo_children():
            w.destroy()
        self._cover_imgs = []
        self._cmp_cover_slots = {}     # 2.2.60: slots belong to this build
        rows = (self._plan_doc or {}).get("rows") or []
        if idx is None or not (0 <= idx < len(rows)):
            # 2.3.10: mode-aware (video F9 - "it could also be soundcloud
            # against youtube match now"): the strip is no longer always
            # the SC-vs-BP two-card compare - a delivery-only row renders
            # its SC or YouTube card plus the delivery panel, so the hint
            # names both when the plan carries a YouTube row.
            # 2.3.10: extractor_key lives on the row's ENTRY - the same
            # place _render_plan_compare's yt_row reads it below (the
            # row itself never carries it; a row-level read always came
            # back empty and the hint never branched - probe caught it).
            _has_yt = any(
                ((r.get("entry") or {}).get("extractor_key") or "")
                == "Youtube" for r in rows)
            _hint = ("Compare strip: click a row above - a Beatport match "
                     "lines the SoundCloud upload up against it; a "
                     "delivery-only row shows its YouTube source."
                     if _has_yt else
                     "Compare strip: click a row above to line the "
                     "SoundCloud upload up against its Beatport match.")
            tk.Label(self.plan_cmp, bg=CARD, fg=FG_GHOST,
                     font=self._cmp_f_body, anchor="w", justify="left",
                     text=_hint
                     ).pack(side="left", padx=6, pady=6)
            return
        r = rows[idx]
        ent = r.get("entry") or {}
        cv = r.get("chosen_variant") or {}
        pending = bool(r.get("pending_confirm"))
        # 2.2.69: any row with a BP match carries a decision, weak or strong
        accepted = (self._plan_conf[idx] if (
            pending or (r.get("source") or "").startswith("BP")) else None)
        # 2.2.83: canonical artist order for the two cards - the first
        # multi-name credit line (Beatport side first) sets the order
        # both sides render in
        sc_art_disp, bp_art_disp = _cmp_artist_lines(
            ent.get("artist"), cv.get("artist"))
        # 2.3.0 v8: three strip modes. A row with a decided BP match keeps
        # the two-card compare; a delivery-only row renders ONE card plus
        # the delivery panel - SC as-is, or a pasted YouTube URL (stream
        # only, no phantom BP card beside it).
        yt_row = (ent.get("extractor_key") or "") == "Youtube"
        mode = "bp" if accepted is not None else ("yt" if yt_row else "sc")
        self._cmp_mode = mode       # 2.3.0: the verify pass reads this

        def panel(side, head_txt, anch="w"):
            f = tk.Frame(self.plan_cmp, bg=BG, padx=10, pady=8)
            f.pack(side=side, fill="y", padx=6)
            tk.Label(f, bg=BG, fg=FG_GHOST, font=self._cmp_f_head,
                     anchor=anch, text=head_txt).pack(fill="x")
            return f

        def line(f, txt, fg, bold=False, anch="w", just="left"):
            tk.Label(f, text=txt, bg=BG, fg=fg, anchor=anch, justify=just,
                     wraplength=300,
                     font=self._cmp_f_title if bold else self._cmp_f_body
                     ).pack(fill="x")

        lf = panel("left", "YOUTUBE" if mode == "yt" else "SOUNDCLOUD")
        side = tk.Frame(lf, bg=BG)
        side.pack(fill="x")
        # 2.3.0: a pasted YouTube row's id is a video id, not an SC track
        # id - the ("yt", ...) key has no fetch branch, so it settles to
        # the plain square instead of a wrong-id SC lookup.
        cover_key = (("sc", ent.get("id"))
                     if "soundcloud.com" in (ent.get("url") or "")
                     else ("yt", ent.get("id")))
        th = self._cmp_cover_thumb(side, cover_key)
        if th is not None:
            th.pack(side="left", anchor="n", padx=(0, 8))
        tx = tk.Frame(side, bg=BG)
        tx.pack(side="left", fill="both", expand=True)
        # 2.2.63: display-level clean on the title the card shows
        line(tx, _disp_clean(ent.get("title")) or "?", FG, bold=True)
        # 2.2.74: the credit, not the account - author only when SC
        # carries no credit line at all. 2.2.83: rendered in the
        # canonical order both cards share (the Beatport side leads
        # when the two disagree)
        line(tx, sc_art_disp or ent.get("author") or "", FG_DIM)
        # 2.2.83: the author/year meta line in the Beatport card's
        # slot - the uploader is display-only, never a tag. 2.3.0: the
        # year coerces to str - an int year crashed the join (the BP
        # card's meta_bits did the same below).
        sc_year = ent.get("sc_year")
        line(tx, " · ".join([x for x in (ent.get("author"),
                                         str(sc_year) if sc_year else None)
                             if x]) or "—", FG_DIM)
        line(tx, "duration %s" % plan_fmt_dur(ent.get("duration")), FG_DIM)
        ttk.Button(lf, text="Open on YouTube" if mode == "yt"
                   else "Open on SoundCloud",
                   command=(lambda i=idx: self._open_plan_yt(i))
                   if mode == "yt" else
                   (lambda i=idx: self._open_plan_sc(i))
                   ).pack(anchor="w", pady=(6, 0))
        if mode == "bp":
            # 2.3.0: the Beatport card exists only when the row has a
            # decided BP match - delivery-only rows (sc/yt modes) render
            # the single card plus the delivery panel, nothing else.
            rf = panel("right", "BEATPORT", anch="e")
            side = tk.Frame(rf, bg=BG)
            side.pack(fill="x")
            # 2.2.63: mirror - the Beatport card faces the SoundCloud one,
            # cover on the right. 2.2.64: the mirror is complete - header,
            # text column and button anchor right so the whole card flips,
            # not just the cover.
            th = self._cmp_cover_thumb(side, ("bp", cv.get("id")))
            if th is not None:
                th.pack(side="right", anchor="n", padx=(8, 0))
            tx = tk.Frame(side, bg=BG)
            tx.pack(side="left", fill="both", expand=True)
            # 2.2.63: the title part goes through the clean core; the mix
            # name is part of the match's own name and stays verbatim
            line(tx, "%s%s" % (
                _disp_clean(cv.get("title")) or "?",
                " — %s" % cv.get("mix_name")
                if cv.get("mix_name") else ""), FG, bold=True,
                anch="e", just="right")
            line(tx, bp_art_disp or "", FG_DIM, anch="e", just="right")
            # 2.2.62: no ISRC - a bare catalogue string read as a random token
            # next to label/year/BPM, never as metadata. 2.3.0: the year
            # coerces to str - an int year crashed the join.
            cv_year = cv.get("year")
            meta_bits = [x for x in (cv.get("label"),
                                     str(cv_year) if cv_year else None,
                                     ("%s BPM" % cv.get("bpm"))
                                     if cv.get("bpm") else None) if x]
            line(tx, " · ".join(meta_bits) or "—", FG_DIM,
                 anch="e", just="right")
            line(tx, "duration %s" % plan_fmt_dur(cv.get("duration")), FG_DIM,
                 anch="e", just="right")
            ttk.Button(rf, text="Open on Beatport",
                       command=lambda i=idx: self._open_plan_bp(i)
                       ).pack(anchor="e", pady=(6, 0))

        mid = tk.Frame(self.plan_cmp, bg=CARD, padx=10, pady=8)
        mid.pack(side="left", fill="both", expand=True)
        if mode == "bp":
            gates = r.get("gates") or {}
            score = gates.get("score")
            if isinstance(score, float):
                score = ("%.3f" % score).rstrip("0").rstrip(".")
            if score is None:
                m = re.search(r"rank ([\d.]+)", r.get("reason") or "")
                score = m.group(1) if m else "?"
            ddur = None
            m = re.search(r"Δdur\| ([\d.]+)s", r.get("reason") or "")
            if m:
                ddur = m.group(1) + " s"
            elif ent.get("duration") and cv.get("duration"):
                ddur = "%.1f s" % abs(cv["duration"] - ent["duration"])
            tk.Label(mid, bg=CARD,
                     fg=self._CMP_TIER_COL.get(r.get("tier"), FG_DIM),
                     font=self._cmp_f_title, anchor="center",
                     justify="center",
                     text="%s · rank %s · duration gap %s" % (
                         r.get("tier") or "?", score, ddur or "?")
                     ).pack(fill="x")
        else:
            # 2.3.0: the delivery-only verdict - no rank, no gap, nothing
            # to compare against; the row's own fate is the whole story.
            verdict = ("stream only — YouTube delivers the audio"
                       if mode == "yt"
                       else "delivered as-is from the SoundCloud upload")
            tk.Label(mid, bg=CARD, fg=FG_DIM,
                     font=self._cmp_f_title, anchor="center",
                     justify="center", text=verdict).pack(fill="x")
        if accepted is not None:
            kind = "weak " if pending else ""
            state = ("%saccepted — Beatport" if accepted
                     else "%srejected — SoundCloud fallback") % kind
        elif mode == "yt":
            state = "YT · %s" % (r.get("format") or "best")
        else:
            state = "%s · %s" % (r.get("source") or "?", r.get("format") or "?")
        tk.Label(mid, bg=CARD, fg=FG_DIM, font=self._cmp_f_body,
                 anchor="center", wraplength=300, justify="center",
                 text=state).pack(fill="x")
        # 2.3.1: the folded review's per-row opt-out lives here - the
        # strip is the per-track detail surface now that the review pane
        # is gone. Only tickable rows (clean or ask) get the toggle.
        rev = (getattr(self, "_plan_rev", None) or {}).get(
            (ent.get("title") or "").strip().casefold())
        if rev and rev[3]:
            title0 = rev[2]
            on = title0 not in (getattr(self, "_no_clean_titles", set())
                                or ())
            ttk.Button(mid, text="✓ clean" if on else "— as-is",
                       command=lambda t=title0: self._plan_rev_toggle(t)
                       ).pack(anchor="center", pady=(6, 0))
            tk.Label(mid, bg=CARD, fg=FG_GHOST, font=self._cmp_f_body,
                     text="what Download does with this title — click to "
                          "switch").pack(anchor="center")
        chiprow = tk.Frame(mid, bg=CARD)
        chiprow.pack(fill="x", pady=(6, 0))
        chips = []
        for seg in (r.get("reason") or "").split(";")[:8]:
            seg = seg.strip()
            if not seg or any(k in seg for k in ("rank", "Δdur",
                                                 "plan-preview")):
                continue
            low = seg.lower()
            if ("full" in low or "same recording" in low
                    or low.startswith("duration ok")
                    or low.startswith("duration near")):
                kind = "good"
            elif (low.startswith("duration off")
                  or low.startswith("credit unknown")
                  or "mismatch" in low or "different" in low):
                kind = "bad"
            else:
                kind = "flat"
            chip = tk.Label(chiprow, bg=self._CMP_CHIP_BG[kind],
                            fg=self._CMP_CHIP_FG[kind], font=self._cmp_f_body,
                            padx=6, pady=1, text=seg)
            tip = self._chip_tip(seg)
            if tip:
                self._bind_tip(chip, tip)
            chips.append(chip)

        def _relayout(_ev=None, chips=chips, box=chiprow, midf=mid):
            """2.2.48: chips wrap instead of clipping at the panel edge.
            Rows of chips packed top-to-bottom inside chiprow, split
            whenever the next chip would cross the middle panel's width;
            re-runs on resize so a narrowed window re-wraps, never cuts.
            2.2.67: rows pack without fill="x" so each shrinks to its chips
            and pack's center anchor centres it in the full-width chiprow
            (2.2.65's changelog claimed this; the diff never landed it)."""
            # 2.2.49: re-rendering the strip destroys the old chiprow, but
            # Configure events queued on it can fire afterwards; the
            # closure's widgets are gone by then and the callback TclErrors
            # into the app's error dialog. Bail out on dead widgets.
            if not box.winfo_exists() or not midf.winfo_exists():
                return
            chips = [c for c in chips if c.winfo_exists()]
            if not chips:
                return
            budget = midf.winfo_width() - 22
            if budget < 120:
                budget = 342          # unmapped mid: the preview's clip width
            for w in box.winfo_children():
                if w.winfo_class() == "Frame":   # rows only, never the chips:
                    w.destroy()                  # chips stay chiprow children
            row = None
            rows = []
            used = 0
            for chip in chips:
                wdt = chip.winfo_reqwidth() + 4
                if row is None or used + wdt > budget:
                    row = tk.Frame(box, bg=CARD)
                    row.pack(side="top")
                    if rows:
                        row.pack_configure(pady=(4, 0))
                    rows.append(row)
                    used = 0
                chip.pack_forget()
                chip.pack(in_=row, side="left", padx=(0, 4))
                used += wdt
            # rows are created after the chips, so they stack above them:
            # lift every chip back on top or the row frames paint over it
            for chip in chips:
                chip.lift()
        _relayout()
        chiprow.bind("<Configure>", _relayout)
        # 2.2.62: the strip relayout can move the x bar's home; repaint the
        # thumb once the new geometry is in place. The canvas item follows
        # the built frame's reqheight, not pc's (loop-prone) Configure.
        def _size_cmp():
            try:
                self._cmp_wrap.itemconfigure(
                    self._cmp_win,
                    width=self._cmp_wrap.winfo_width(),
                    height=self.plan_cmp.winfo_reqheight())
            except Exception:                                      # noqa: BLE001
                pass
        self.root.after_idle(_size_cmp)
        # 2.2.63: one early tick as well - the rebuild frame can present at
        # the previous card's item height for a frame or two before the idle
        # pass lands; 120ms closes that window without waiting for the
        # 400/1500 cover ticks.
        self.root.after(120, _size_cmp)
        # 2.2.62: covers resolve on threads, so the card reqheight can jump
        # after the idle pass; re-follow it at two later ticks as well.
        self.root.after(400, _size_cmp)
        self.root.after(1500, _size_cmp)
        # 2.2.68: size the item NOW, in the same idle phase as the build.
        # plan_cmp is a canvas window, so its allocated size comes from the
        # item rect and the pack pass never reruns on its own after a
        # rebuild: pc's cached reqheight is still the pre-build sliver, the
        # after_idle _size_cmp read that (5px), forced the window to it and
        # the fresh cards clipped to a button-less frame for ~120ms until
        # the 120ms tick corrected the rect - the click transient. One
        # geometry pass here makes reqheight truthful before _size_cmp
        # reads it, so the first paint after a click is the full strip.
        try:
            self.plan_cmp.update_idletasks()
            _size_cmp()
            self.plan_cmp.update_idletasks()
        except Exception:                                      # noqa: BLE001
            pass
        # 2.2.62: the cards arrive asynchronously (covers), so the build-time
        # size above sees an empty frame; re-follow the reqheight on every
        # Configure. Req-based, not e.height: the item decides pc's allocated
        # height, and reqheight only moves when children change - idempotent.
        self.plan_cmp.bind("<Configure>",
                           lambda e: self._cmp_wrap.itemconfigure(
                               self._cmp_win,
                               height=self.plan_cmp.winfo_reqheight()))
        if getattr(self, "_xbar", None) is not None:
            self.root.after_idle(self._xbar.sync)

    def _open_plan_sc(self, i):
        """Open the SoundCloud upload: a human URL as-is; an api-v2 URL
        resolves to its permalink via the public API first (the compare
        strip's rows carry api URLs); last resort a title+artist search."""
        import urllib.parse
        import webbrowser
        rows = (self._plan_doc or {}).get("rows") or []
        if not (0 <= i < len(rows)):
            return
        ent = rows[i].get("entry") or {}
        url = ent.get("url") or ""
        m = re.search(r"api-v2\.soundcloud\.com/tracks/(\d+)", url)
        tid = m.group(1) if m else (
            str(ent.get("id")) if ent.get("id") not in (None, "") else None)

        def do():
            target = url if (url and not m) else None
            if target is None and tid:
                try:
                    target = sc_permalink(tid)
                except Exception:                              # noqa: BLE001
                    target = None
            if target is None:
                target = ("https://soundcloud.com/search?q="
                          + urllib.parse.quote(
                              "%s - %s" % (ent.get("author") or "",
                                           ent.get("title") or "")))
            webbrowser.open(target)
        threading.Thread(target=do, daemon=True).start()

    def _open_plan_bp(self, i):
        """Open the Beatport match: canonical /track/<slug>/<id> shape,
        slug built from title + mix name. 2.2.45: a row with no match
        opens Beatport's search with the song title pre-typed instead of
        doing nothing - the SC title as-is when it already reads
        "artist - track", else "author - title"."""
        import urllib.parse
        import webbrowser
        rows = (self._plan_doc or {}).get("rows") or []
        if not (0 <= i < len(rows)):
            return
        cv = rows[i].get("chosen_variant") or {}
        vid = cv.get("id")
        if not vid:
            ent = rows[i].get("entry") or {}
            title = (ent.get("title") or "").strip()
            author = (ent.get("author") or "").strip()
            q = title if (" - " in title or not author) else \
                "%s - %s" % (author, title)
            if not q.strip(" -"):
                return
            webbrowser.open("https://www.beatport.com/search?q="
                            + urllib.parse.quote(q))
            return
        webbrowser.open("https://beatport.com/track/%s/%s" % (
            bp_track_slug("%s %s" % (cv.get("title") or "",
                                     cv.get("mix_name") or "")), vid))

    def _open_plan_yt(self, i):
        """2.3.0: open the row's YouTube side - a watch URL as-is, else a
        title+author search on YouTube. The strip's YT card uses this in
        place of the SC open when the entry is a pasted YouTube URL."""
        import urllib.parse
        import webbrowser
        rows = (self._plan_doc or {}).get("rows") or []
        if not (0 <= i < len(rows)):
            return
        ent = rows[i].get("entry") or {}
        url = ent.get("url") or ""
        if "youtube.com/" in url or "youtu.be/" in url:
            webbrowser.open(url)
            return
        q = (ent.get("title") or "").strip()
        author = (ent.get("author") or "").strip()
        if not q:
            q = author
        if not q:
            return
        webbrowser.open("https://www.youtube.com/results?search_query="
                        + urllib.parse.quote(q))

    def _confirm_plan(self):
        """Split the confirmed plan into SC jobs (the existing Downloader
        path) and Beatport jobs (the single BP worker). SKIP/WAIT rows
        download nothing; rejected weak rows fall back to SC."""
        doc = self._plan_doc
        if not doc:
            return
        rows = doc["rows"]
        # Lane snapshot for the BP worker (it re-resolves clients on its own
        # thread; var_lane.get() there needs a pumping mainloop — B7).
        lane0 = (doc.get("policy") or {}).get("bp_lane")
        sc_by_pl = {}          # (sub, arch) → [sc urls], insertion-ordered
        bp_jobs = {}           # (sub, arch) → {"rows": [...], folder, arch}
        n_sc = n_bp = n_skip = n_wait = 0
        wait_days = set()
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
        if n_sc == 0 and n_bp == 0:
            messagebox.showinfo(
                APP_TITLE, "Nothing to download in this plan "
                           f"({n_skip} skipped, {n_wait} waiting).")
            return
        # SC jobs reuse the exact download options the normal path builds.
        jobs = []
        for key, sc_urls in sc_by_pl.items():
            sub, arch = key
            popts = build_options(self.cfg, self.ffmpeg)
            popts["outtmpl"] = os.path.join(sub, FILENAME_TEMPLATE)
            if arch:
                popts["archive_path"] = arch
            jobs.append((sc_urls, popts))
        bp_list = [bp_jobs[k] for k in bp_jobs]
        # Local quota bookkeeping: plan_rows already counted the confirmed
        # rows into meta["quota_used"]; accepted pending rows add theirs.
        meta = doc.get("meta") or {}
        q = dict(meta.get("quota_used") or {"flac": 0, "aac": 0})
        q["day"] = time.strftime("%Y-%m-%d")
        for i, r in enumerate(rows):
            if r.get("pending_confirm") and self._plan_conf[i] \
                    and (r.get("source") or "").startswith("BP"):
                qc = r.get("quota_cost") or {}
                q["flac"] = int(q.get("flac", 0)) + int(qc.get("flac", 0))
                q["aac"] = int(q.get("aac", 0)) + int(qc.get("aac", 0))
        self.cfg["bp_quota"] = q
        self.save_cfg()
        self._refresh_quota_label()
        self.failed_urls = []
        self.retry_btn.configure(state="disabled", text="Retry failed")
        self.log_line("Plan confirmed: %d Beatport + %d SoundCloud%s%s." % (
            n_bp, n_sc,
            f", {n_skip} skipped" if n_skip else "",
            f", {n_wait} waiting (day {sorted(wait_days)})" if n_wait else ""),
            "info")
        # A fetch that completes consumes the plan (finished handler); a
        # cancel or error keeps it, so Download can resume the fetch — the
        # archive/on-disk skips make the resume cheap.
        self._plan_fetched = True
        self._launch(jobs, bp_jobs=bp_list)

    def _bp_worker(self, bp_jobs):
        """Beatport phase: download the confirmed rows. ONE thread for both
        lanes — the engines share a global throttle with no lock, so two
        workers would race it. Planned tid, prefer_extended=False (the plan
        already chose the variant), and the planned row synthesised into the
        engine's meta shape for lane-2 naming. Returns the failure list that
        merges into the run's failed rows."""
        failures = []
        # 2.2.76: this phase's own writes, tidied at the end of the method —
        # the SC run's tidy pass (Downloader.run) finished before _bp_worker
        # started (see _worker: d.run() first, then the BP phase), so every
        # store-served file used to land after tidy and keep its baked tags.
        written = []
        rows_total = sum(len(j["rows"]) for j in bp_jobs)
        done_n = 0
        clients = self._router_clients(
            log=lambda m: self.q.put(("log", m)),
            lane=bp_jobs[0].get("lane") if bp_jobs else None) or {}
        self.q.put(("log", "Beatport phase: %d track(s) — lanes: stream=%s "
                           "pro=%s" % (
                               rows_total,
                               "yes" if clients.get("stream") is not None else "no",
                               "yes" if clients.get("pro") is not None else "no")))
        halt = False
        for job in bp_jobs:
            if halt:
                break
            folder = job.get("folder") or self.cfg["folder"]
            try:
                os.makedirs(folder, exist_ok=True)
            except OSError as exc:
                self.q.put(("log", "BP folder error: %s" % exc))
            for r in job["rows"]:
                if self.cancel.is_set():
                    break
                done_n += 1
                ent = r.get("entry") or {}
                cv = r.get("chosen_variant") or {}
                tid = cv.get("id") or ""
                lane = r.get("lane") or "auto"
                want_flac = r.get("source") == "BP-FLAC"
                title = cv.get("title") or ent.get("title") or "?"
                fail_item = {"url": ent.get("url"), "opts": None, "bp": True,
                             "rows": [r], "folder": folder,
                             "arch": job.get("arch")}

                # Rev-3 per-row flags: strict pins the planned chain to FLAC
                # (a refusal raises instead of downgrading — the router sets
                # it on BP/WAIT rows under the FLAC only preset), redo is
                # the global cfg toggle that upgrades existing files.
                strict = bool(r.get("strict"))
                redo = bool(self.cfg.get("bp_redo_flac"))
                force = False
                old_hit = None
                if redo:
                    # Match against BOTH names — the old file carries either
                    # the SoundCloud entry spelling or the Beatport match
                    # spelling (fuzzy stems, any audio extension).
                    old_hit = _redo_find_existing(folder, [
                        (cv.get("artist") or "", cv.get("title") or ""),
                        (ent.get("artist") or "", ent.get("title") or "")])
                    if not old_hit:
                        # Engine-mirror second stage (2.2.6): raw safe_name
                        # stem containment — broader than the folded scan
                        # above. Since 2.2.71 the engine only skips on
                        # same-format hits, but a file the folded scan
                        # misses is still a replacement candidate: catching
                        # it here moves it to _replaced\ instead of leaving
                        # it beside the new file.
                        old_hit = _redo_engine_hit(
                            folder,
                            cv.get("artist") or ent.get("artist") or "",
                            cv.get("title") or ent.get("title") or "",
                            cv.get("mix_name") or "")
                    if old_hit and _redo_keeps_existing(old_hit[1], want_flac):
                        # Quality ladder (2.2.72): the row brings FLAC or
                        # AAC 256; a file already at that quality or better
                        # stays — a FLAC is never swapped for an AAC row.
                        self.q.put(("log", "BP [%d/%d] %s — already %s on "
                                           "disk, left alone." % (
                                               done_n, rows_total, title[:60],
                                               old_hit[1].lstrip(".").upper())))
                        continue
                    if old_hit:
                        force = True
                        self.q.put(("log", "BP [%d/%d] %s — redo: %s on disk, "
                                           "re-downloading as %s." % (
                                               done_n, rows_total, title[:60],
                                               os.path.basename(old_hit[0]),
                                               "FLAC" if want_flac
                                               else "AAC 256")))
                    elif folder_stems(folder):
                        # The folder holds files but none matched this
                        # track — note it so the fresh download isn't a
                        # silent second copy (§5 honest limit).
                        self.q.put(("log", "BP [%d/%d] %s — no existing file "
                                           "matched; downloaded fresh." % (
                                               done_n, rows_total, title[:60])))

                def _h_log(m):
                    self.q.put(("log", m))

                def _h_prog(*a, _t=title, _n=done_n):
                    done = a[0] if a else 0
                    total = a[1] if len(a) > 1 else 0
                    self.q.put(("progress", {
                        "title": "BP %d/%d %s" % (_n, rows_total, _t),
                        "done": done, "total": total}))

                hooks = {"log": _h_log, "progress": _h_prog}
                # build_filename reads meta["name"] + meta["artists"]
                # (list of dicts) — the canonical search row has "title" +
                # an "artist" string, so translate once here.
                meta = {"name": cv.get("title") or "",
                        "artists": [{"name": a.strip()} for a in
                                    re.split(r"\s*,\s*", cv.get("artist") or "")
                                    if a.strip()],
                        "mix_name": cv.get("mix_name") or "", "slug": ""}
                # 2.2.83: the stream lane used to tag from the four
                # keys above - no cover, no label/genre/key/bpm/year.
                # cv now carries the match row's extras (bp_match
                # 2.2.83); feed them through in the engine-meta shapes
                # _tagging reads - key must be a dict or tagging dies
                # on .get, and the year arrives as publish_date.
                if cv.get("artwork_url"):
                    meta["image"] = cv["artwork_url"]
                if cv.get("year"):
                    meta["publish_date"] = str(cv["year"])
                if cv.get("label"):
                    meta["release"] = {"label": {"name": cv["label"]},
                                       "name": cv.get("album") or ""}
                if cv.get("genre"):
                    meta["genre"] = {"name": cv["genre"]}
                if cv.get("key"):
                    meta["key"] = {"name": cv["key"], "camelot": cv["key"]}
                if cv.get("bpm"):
                    meta["bpm"] = cv["bpm"]
                if cv.get("isrc"):
                    meta["isrc"] = cv["isrc"]
                try:
                    if not tid:
                        raise ValueError("no track id on the planned row")
                    use_pro = lane == "pro" or (
                        lane != "stream" and clients.get("pro") is not None
                        and clients.get("stream") is None)
                    if use_pro:
                        if _pe is None or clients.get("pro") is None:
                            raise ValueError("PRO lane wanted but no session/engine")
                        # pro_download_track wants a search-shaped track dict
                        # (id/title/artist/mix_name → meta_from_track_dict),
                        # NOT the engine-meta shape the stream lane uses (B8).
                        res = _pe.pro_download_track(
                            clients["pro"],
                            {"id": str(tid), "title": cv.get("title") or "",
                             "artist": cv.get("artist") or "",
                             "mix_name": cv.get("mix_name") or ""},
                            folder,
                            fmt="FLAC" if want_flac else "AAC_256",
                            hooks=hooks, strict=strict, force=force)
                    else:
                        if _bpe is None or clients.get("stream") is None:
                            raise ValueError("stream lane wanted but no token/engine")
                        res = _bpe.download_track(
                            clients["stream"], str(tid), folder,
                            quality="lossless" if want_flac else "high",
                            meta=meta, hooks=hooks, prefer_extended=False,
                            force=force)
                except Exception as exc:                          # noqa: BLE001
                    kind = type(exc).__name__
                    is_quota = (isinstance(exc, getattr(_pe, "ProQuotaError", ()))
                                if _pe is not None else False)
                    if is_quota:
                        self.q.put(("log", "PRO quota exceeded (%s) — the rest "
                                           "of this Beatport batch stops; "
                                           "re-plan after the 24 h window or "
                                           "switch the FLAC overflow."
                                    % str(exc)[:160]))
                        failures.append(fail_item)
                        halt = True
                        break
                    self.q.put(("log", "BP failed [%d/%d] %s — %s: %s" % (
                        done_n, rows_total, title[:60], kind, str(exc)[:200])))
                    failures.append(fail_item)
                    continue
                if res.get("skipped"):
                    self.q.put(("log", "BP [%d/%d] %s — already on disk, "
                                       "skipped." % (done_n, rows_total,
                                                     title[:60])))
                    continue
                if res.get("path"):
                    written.append(res["path"])
                if job.get("arch") and ent.get("id"):
                    append_archive(job["arch"], "soundcloud %s" % ent["id"])
                # Redo: the upgraded old file moves into _replaced\ inside
                # the playlist folder — kept, never deleted, so every swap
                # is recoverable (§5). The sync glob is non-recursive, so
                # the subfolder is never re-synced; the post-sync prune
                # removes its rekordbox membership. Old paths accumulate in
                # _redo_replaced (keyed by folder) for the sync step.
                if old_hit and res.get("path"):
                    try:
                        rep = os.path.join(folder, "_replaced")
                        os.makedirs(rep, exist_ok=True)
                        dst = os.path.join(rep, os.path.basename(old_hit[0]))
                        if os.path.exists(dst):
                            stem_, ext_ = os.path.splitext(dst)
                            dst = "%s_%d%s" % (stem_, int(time.time()), ext_)
                        shutil.move(old_hit[0], dst)
                        self._redo_replaced.setdefault(folder, []).append(
                            old_hit[0])
                        self.q.put(("log", "Redo: %s → _replaced\\%s" % (
                            os.path.basename(old_hit[0]),
                            os.path.basename(dst))))
                    except OSError as exc:
                        self.q.put(("log", "Redo move failed (%s: %s) — old "
                                           "file kept in place." % (
                                               type(exc).__name__, exc)))
                served = (res.get("quality_served")
                          or res.get("format_served") or "?")
                self.q.put(("log", "BP [%d/%d] %s — %s → %s" % (
                    done_n, rows_total, title[:60], served,
                    os.path.basename(res.get("path") or "?"))))
        # 2.2.76: tidy this phase's writes now — run()'s tidy pass already
        # finished before the BP phase started, so on a BP-only plan (a solo
        # paste: 0 SoundCloud rows) it tidied nothing that existed yet, and
        # on mixed runs the BP rows landed after it and kept the store bake.
        # A file is written by exactly one phase, so the two passes never
        # overlap; a cancelled run still gets its landed files cleaned.
        if written:
            try:
                n_bp_tidy = tidy_tags(written)
            except Exception:                              # noqa: BLE001
                n_bp_tidy = 0
            if n_bp_tidy:
                self.q.put(("log", "Cleaned %d Beatport file(s): removed "
                                   "playlist-creator, source-URL and store-baked "
                                   "tags." % n_bp_tidy))
            try:
                n_bp_af = fix_artist_tags(written)
            except Exception:                              # noqa: BLE001
                n_bp_af = 0
            if n_bp_af:
                self.q.put(("log", "Corrected the artist credit on %d Beatport "
                                   "file(s) from the filename's artist list."
                                   % n_bp_af))
        return failures

    def _plan_entitlement(self, clients):
        """Lane-2 entitlement hint: every streaming tier unavailable → the
        account has no active STREAM subscription. Say so once; the plan
        still works (lane 1 or SC takes over)."""
        if not clients or clients.get("stream") is None:
            return
        try:
            sq = clients["stream"].streaming_quality() or {}
        except Exception:                                      # noqa: BLE001
            return

        def _avail(t):
            v = sq.get(t)
            if isinstance(v, dict):
                return bool(v.get("available"))
            return bool(v)

        if not any(_avail(t) for t in ("medium", "high", "lossless")):
            self.q.put(("entitle",
                        "⚠ Beatport streaming lane: no entitlement — all tiers "
                        "unavailable (subscription expired or not started). "
                        "Lane-2 downloads will 403; use the PRO demo or SC."))

    def _bp_signup(self):
        """PRO demo sign-up row: with pywebview present this opens the
        in-app browser on the site's create-account form and the user signs
        up himself — the window collects the email (2.2.24: the row's email
        field is gone). Without pywebview it degrades to the scripted
        email-only demo checkout with a generated address."""
        if _pe is None:
            self.lbl_signup.configure(text="pro_engine.py not found.",
                                      foreground=WARN)
            return
        self.signup_btn.configure(state="disabled")
        try:                                  # option C: in-app window first
            import signup_window as _sw
        except ImportError:
            _sw = None
        if _sw is not None and _sw.webview is not None:
            self.lbl_signup.configure(
                text="In-app window open — type email + password; the "
                     "app captures the session.",
                foreground=FG_GHOST)
            threading.Thread(target=self._bp_signup_window,
                             args=(None,), daemon=True).start()
            return
        email = "bp-demo-%d@gmail.com" % int(time.time())
        self.lbl_signup.configure(text=f"Signing up {email}…",
                                  foreground=FG_GHOST)
        threading.Thread(target=self._bp_signup_w, args=(email,),
                         daemon=True).start()

    def _bp_signup_window(self, email):
        """Option C: the window runs in its own process — pywebview's
        start() must own a main thread and the GUI's main thread is
        tkinter's mainloop — so signup_host.py is spawned and this
        method polls its result file for the verdict. A child that died
        before writing is an honest error (the dep probe in _bp_signup
        is the scripted fallback's gate); a window closed without a
        harvest gets the browser-sign-up verdict copy (option A's
        escape)."""
        here = os.path.dirname(os.path.abspath(__file__))
        host = os.path.join(here, "signup_host.py")
        # pid-unique: a concurrently running host (a manual test run, or
        # an earlier spawn) can no longer land its verdict in this poll
        # window and get saved as this sign-up's session.
        result = os.path.join(here, "bp-signup-result-%d.json" % os.getpid())
        if os.path.exists(result):
            try:
                os.remove(result)
            except OSError:
                pass
        cmd = [sys.executable, host, "--url",
               (_pe.PRO_BASE or "https://beatport-downloader.com") + "/",
               "--result", result, "--ttl", "600"]
        if email:
            cmd += ["--email", email]
        flags = subprocess.CREATE_NO_WINDOW if sys.platform == "win32" else 0
        try:
            proc = subprocess.Popen(cmd, cwd=here, creationflags=flags)
        except OSError as exc:
            self.q.put(("signup_status",
                        "Sign-up window failed to spawn: %s: %s"
                        % (type(exc).__name__, str(exc)[:120])))
            return
        deadline = time.time() + 660                # ttl 600 + close margin
        data = None
        while time.time() < deadline:
            if os.path.exists(result):
                try:
                    with open(result, encoding="utf-8") as f:
                        data = json.load(f)
                    break
                except (OSError, ValueError):
                    pass                            # mid-write; look again
            if proc.poll() is not None:
                break                               # child gone, file never came
            time.sleep(1.5)
        if data is None:
            self.q.put(("signup_status",
                        "Sign-up window died before writing a verdict\n"
                        "(exit %s) — the steps are in bp-signup-host-%d.log.\n"
                        "Try again, or sign up in a real browser."
                        % (proc.poll(), proc.pid)))
            return
        tok = data.get("tok") or ""
        cookie = data.get("cookie") or ""
        if not tok and not cookie:
            self.q.put(("signup_status",
                        "In-app window closed without a session — the steps\n"
                        "it took are in bp-signup-host-%d.log. Try again,\n"
                        "or sign up once in a real browser." % proc.pid))
            return
        who = email or data.get("em") or ""
        try:
            client = _pe.ProClient(token=tok, cookie=cookie,
                                   log=lambda m: self.q.put(("log", m)))
            extra = {}
            if data.get("lk"):
                extra["license_key"] = data["lk"]
            try:
                client.save_session(email=who or None, **extra)
            except Exception:                                  # noqa: BLE001
                # A bad harvested cookie must not lose a won session: the
                # Bearer alone authenticates (measured live), so a
                # cookie-less rebuild is the fallback, not a failure.
                client = _pe.ProClient(token=tok,
                                       log=lambda m: self.q.put(("log", m)))
                client.save_session(email=who or None, **extra)
            lk = data.get("lk") or ""
            if not lk:
                # The demo license auto-grants at register; me() carries
                # it as licenses[0].public_id — capture it here too, for
                # accounts registered before the harvest read it.
                try:
                    me = client.me() or {}
                    lics = (me.get("account") or {}).get("licenses") or []
                    lk = (lics[0].get("public_id") or "") if lics else ""
                except Exception:                              # noqa: BLE001
                    pass
            if lk:
                client.save_session(email=who or None, license_key=lk)
                self.q.put(("signup_status",
                            "✓ Signed up in-app — session + license key\n"
                            "captured; the quota label shows the real meter."))
            else:
                self.q.put(("signup_status",
                            "✓ Signed up in-app — session saved; the quota\n"
                            "label shows the site's real meter."))
        except Exception as exc:                              # noqa: BLE001
            self.q.put(("signup_status",
                        "In-app session save failed: %s: %s"
                        % (type(exc).__name__, str(exc)[:120])))

    def _bp_signup_w(self, email):
        try:
            client = _pe.ProClient(log=lambda m: self.q.put(("log", m)))
            obj = client.demo_signup(email) or {}
            key = obj.get("license_key") or ""
            client.save_session(email=email, license_key=key)
            if key:
                self.q.put(("signup_status",
                            f"Signed up — session + license key saved for "
                            f"{email}."))
            else:
                self.q.put(("signup_status", "Signup returned: %s"
                            % str(obj.get("message") or obj)[:160]))
        except Exception as exc:                              # noqa: BLE001
            kind = type(exc).__name__
            if kind == "ProTurnstileError":
                # explicit breaks: the label only gets the row's leftover
                # (pack allocates the remainder, wraplength is just a cap)
                # and auto-wrap splits words mid-glyph, so the lines are
                # pre-broken to ~310 px of TkDefaultFont-12 — under the
                # ~330 px budget — and wraplength never kicks in.
                # User-facing copy: browser sign-up, or reuse the browser
                # session via the CLI routes (--import-session / --cf-token)
                # that live in Sign up's tooltip, not shouting from the row.
                self.q.put(("signup_status",
                            "Turnstile required — the site's signup asks for\n"
                            "a captcha the scripted POST can't answer. Sign up\n"
                            "once in a real browser, or reuse the browser\n"
                            "session via the CLI (--import-session / --cf-token)."))
            else:
                self.q.put(("signup_status",
                            f"Signup failed: {kind}: {exc}"))

    def _refresh_quota_label(self, view=None):
        """Quota meter: the site's rolling-24 h meter when a verify/me()
        snapshot exists, the local day count otherwise. Both counter
        variants carry the window countdown ("· resets in Xh Ym") — it is
        derived from the clock on every paint, never from saved state, so
        restarts and midnight crossings need no bookkeeping (§6). The
        "not signed in" variant has no counters → no countdown."""
        fg = FG_GHOST
        if view is not None:
            self._quota_view = view
            view = view or {}
            fl = view.get("flac_used_today")
            fll = view.get("flac_daily_limit") or "?"
            dt = view.get("used_today")
            dl = view.get("daily_limit") or "?"
            if view.get("authenticated"):
                base = "PRO demo: %s/%s FLAC · %s/%s downloads (site meter, " \
                       "24 h)" % (fl, fll, dt, dl)
                fg = FG
                timed = True
            else:
                base = "PRO: not signed in"
                timed = False
        else:
            q = self.cfg.get("bp_quota") or {}
            base = "Local count: %s FLAC · %s AAC today" % (
                q.get("flac", 0), q.get("aac", 0))
            timed = True
        self._quota_base = base
        self._quota_fg = fg
        self._quota_timed = timed
        self._quota_paint()
        self._lane_paint()   # signed-in state may have changed (verify/quota)

    def _quota_paint(self):
        """Render the quota label: base text + the window countdown."""
        base = getattr(self, "_quota_base", "")
        text = base
        if base and getattr(self, "_quota_timed", False):
            text = base + " · resets in %s" % self._quota_countdown()
        try:
            self.lbl_quota.configure(
                foreground=getattr(self, "_quota_fg", FG_GHOST), text=text)
        except tk.TclError:
            pass
        # 2.2.50: the quota label's width feeds the row-1 chip cavity -
        # re-split the cluster whenever its text changes.
        self._plan_chips_repaint()

    def _quota_countdown(self):
        """Human time until the next local midnight — the quota window
        rolls with the day (the local counter resets on load/plan when the
        calendar day changes, and the site's endpoint carries no reset
        timestamp, so midnight is the boundary — §6). mktime with day+1
        normalises through DST."""
        lt = time.localtime()
        secs = int(time.mktime((lt.tm_year, lt.tm_mon, lt.tm_mday + 1,
                                0, 0, 0, 0, 0, -1)) - time.time())
        if secs <= 0:
            return "window open"
        h, rem = divmod(secs, 3600)
        m = rem // 60
        if h:
            return "%dh %dm" % (h, m)
        return "%dm" % m if m else "<1m"

    def _quota_timer_tick(self):
        """30 s repaint of the countdown (the label shows "· resets in …"
        on both counter variants; under SoundCloud the whole label hides)."""
        try:
            self._quota_paint()
        except tk.TclError:
            return
        self._quota_timer_job = self.root.after(30000, self._quota_timer_tick)

    def _sync_quality_state(self):
        self.quality_var.set(self.quality_var.get() or "best")
        # The bitrate only feeds the MP3 encoder (build_options ignores it
        # for every other format) — grey the combo out so it can't mislead.
        fmt = FORMATS.get(self.fmt_var.get(), "mp3")
        self.quality_box.configure(state="normal" if fmt == "mp3" else "disabled")

    def _sync_throttle_state(self):
        on = bool(self.throttle_var.get())
        for sp in self._thr_spins:
            sp.configure(state="normal" if on else "disabled")

    # ---------- option collapse panels (2.2.13) ---------- #
    def _opt_count(self, kind):
        """(on, total) for one collapse panel's checkboxes."""
        if kind == "clean":
            vs = list(self.cat_vars.values())
        else:
            vs = [self.meta_var, self.cover_var, self.yt_retry_var,
                  self.skip_var, self.throttle_var, self.rl_retry_var]
        return sum(1 for v in vs if v.get()), len(vs)

    def _sync_opt_buttons(self):
        """Button name = arrow + label + live count, e.g.
        "▾ Title cleaning · 4 of 9 on" while open, "▸ …" while closed."""
        for kind, btn in (("clean", self._btn_clean), ("dl", self._btn_dl)):
            n, tot = self._opt_count(kind)
            btn.configure(text="%s %s · %d of %d on" % (
                "▾" if self._opt_open == kind else "▸",
                "Title cleaning" if kind == "clean" else "Download options",
                n, tot))

    def _sync_dl_count(self):
        """Any download-option toggle: refresh the count and the greyed
        pause-range spinboxes (the pause row only makes sense on)."""
        self._sync_throttle_state()
        self._sync_opt_buttons()

    def _settings_summary(self):
        """2.2.47: the disclosure bar's chips - the three values the
        settings block answers, readable while the block is collapsed."""
        for w in self._set_chips.winfo_children():
            w.destroy()
        bits = [("%s · %s" % (self.fmt_var.get(), self.quality_var.get()),
                 "good"),
                ("cookies: %s" % self.cookies_var.get(), "flat"),
                (self.folder_var.get() or "—", "flat")]
        for text, kind in bits:
            tk.Label(self._set_chips, bg=self._CMP_CHIP_BG[kind],
                     fg=self._CMP_CHIP_FG[kind], font=("Segoe UI", 8),
                     padx=6, pady=1, text=text).pack(side="left", padx=(6, 0))

    def _apply_settings_open(self):
        """2.2.47: pack/unpack the settings body (three rows + the accordion
        host) around the disclosure bar; called at build and from the
        toggle, so the pack order is always the same."""
        for w in self._set_body:
            w.pack_forget()
        self._opt_host.pack_forget()
        if self._opt_open:
            self._opt_panels[self._opt_open].pack_forget()
        if self._set_open:
            self._set_body[0].pack(fill="x")
            self._set_body[1].pack(fill="x", pady=(8, 0))
            self._set_body[2].pack(fill="x", pady=(8, 0))
            if self._opt_open:
                self._opt_host.pack(fill="x", pady=(8, 0))
                self._opt_panels[self._opt_open].pack(fill="x")
        self._set_tri.configure(text="▾" if self._set_open else "▸")

    def _toggle_settings(self, _e=None):
        """2.2.47: the bar hides/shows the whole settings card."""
        self._set_open = not self._set_open
        self.cfg["settings_open"] = self._set_open
        self.save_cfg()
        self._apply_settings_open()

    def _plan_chips_paint(self):
        """2.2.50: the plan chip cluster; 2.3.3: it lives on the table
        header's right side - the plan counts plus the folded review's
        verdict pills, packed beside Accept/Reject all weak, the row a
        reviewer actually works on. FLAC keeps the amber (the weak tail
        is the number that costs quota attention); the SC chip is the
        SoundCloud-lane count, the SC→YT fallback stays on the expanded
        plan line. The narrow-cavity split between a row-1 host and an
        under host died with the move - the phdr row's hint label is the
        flex sink now."""
        # 2.3.0: reentrancy guard - a queued <Configure> can be delivered
        # inside a nested repaint (the probe caught it live: the nested
        # pass packed its chips into the host the outer paint had emptied
        # but not yet repacked - 12 chips on one row). The nested pass
        # adds nothing the outer one doesn't; skip it.
        if getattr(self, "_plan_chips_painting", False):
            return
        self._plan_chips_painting = True
        try:
            host = self._phdr_pills
            for w in host.winfo_children():
                w.destroy()
            args = getattr(self, "_plan_chip_args", None)
            if not args or not args[0]:
                return
            n, s = args[0], args[1]
            plat = args[2] if len(args) > 2 else (0, 0, 0)
            dup_n = args[3] if len(args) > 3 else 0
            s = s or {}
            # 2.3.0: the chip bar reads like the table - platform counts
            # (coloured like the FROM badges, resolved per row by the
            # render), then the attention chips.
            bp_n, sc_n, yt_n = plat[0], plat[1], plat[2]
            weak_n = (plat[3] if len(plat) > 3 else
                      s.get("weak_pending", 0) + s.get("bp_flac_pending", 0)
                      + s.get("bp_aac_pending", 0))
            bits = [("%d tracks" % n, "flat")]
            if bp_n:
                bits.append(("BP %d" % bp_n, "bp"))
            if sc_n > 0:
                bits.append(("SC %d" % sc_n, "sc"))
            if yt_n:
                bits.append(("YT %d" % yt_n, "yt"))
            if weak_n:
                bits.append(("= %d weak" % weak_n, "bad"))
            # 2.3.4: no match and skip are always there (v8 shows both
            # even at zero - they are the plan's lane census); wait only
            # when it is nonzero.
            bits.append(("no match %d" % s.get("no_match", 0), "flat"))
            bits.append(("skip %d" % s.get("skipped", 0), "flat"))
            if s.get("wait", 0):
                bits.append(("wait %d" % s.get("wait", 0), "flat"))
            # 2.3.4: the folded review's verdict pills join the same
            # cluster behind a hairline sep - one row, the reviewer's
            # tally line. A fresh plan (rev cleared at plan_done) shows
            # none.
            rc = getattr(self, "_plan_review_counts", None)
            pills = []
            if rc and getattr(self, "_plan_rev", None):
                if rc[0]:
                    pills.append(("\u2713 %d clean" % rc[0], "good"))
                if rc[1]:
                    pills.append(("? %d ask" % rc[1], "bad"))
                if dup_n:
                    pills.append(("%d duplicate" % dup_n, "cut"))
                if rc[2]:
                    pills.append(("%d as-is" % rc[2], "flat"))
            for text, kind in bits:
                tk.Label(host, bg=self._CMP_CHIP_BG[kind],
                         fg=self._CMP_CHIP_FG[kind],
                         font=("Segoe UI", 8, "bold"),
                         padx=7, pady=2, text=text).pack(side="left",
                                                         padx=(0, 6))
            if pills:
                tk.Frame(host, bg="#2e323c", width=1, height=16).pack(
                    side="left", padx=4, pady=3)
                for text, kind in pills:
                    tk.Label(host, bg=self._CMP_CHIP_BG[kind],
                             fg=self._CMP_CHIP_FG[kind],
                             font=("Segoe UI", 8, "bold"),
                             padx=7, pady=2, text=text).pack(
                        side="left", padx=(0, 6))
        finally:
            self._plan_chips_painting = False

    def _plan_chips_repaint(self):
        """2.2.50: repaint the chip cluster (quota text change, resize);
        2.3.3: the phdr-row host - there is no split to redo any more."""
        if getattr(self, "_phdr_pills", None):
            self._plan_chips_paint()

    def _router_bar_summary(self):
        """2.2.50: the disclosure bar's chips - what the run will use:
        the lane pin, the redo toggle, the two lane checks and the quota
        after the plan's FLAC fetches. The last two only exist once a
        plan does."""
        chips = self._router_chips
        for w in chips.winfo_children():
            w.destroy()
        bits = [({"auto": "Auto", "stream": "My Streaming",
                  "pro": "PRO demo"}.get(self.var_lane.get(),
                                         self.var_lane.get()), "flat")]
        if self.var_redo.get():
            bits.append(("redo FLAC", "flat"))
        s = getattr(self, "_plan_sum_cache", None)
        if s:
            lanes = getattr(self, "_plan_lanes_cache", None) or {}
            bits.append(("lanes %s%s" % (
                "✓" if lanes.get("stream") else "—",
                "✓" if lanes.get("pro") else "—"), "flat"))
            q = getattr(self, "_plan_quota_cache", None) or {}
            bits.append(("quota %s/%s" % (q.get("flac", "?"),
                                          q.get("aac", "?")), "flat"))
        for text, kind in bits:
            tk.Label(chips, bg=self._CMP_CHIP_BG[kind],
                     fg=self._CMP_CHIP_FG[kind], font=("Segoe UI", 8),
                     padx=6, pady=1, text=text).pack(side="left", padx=(6, 0))

    def _apply_router_body(self, sc):
        """2.2.50: pack/unpack the router body around the disclosure bar
        - the single authority for the body rows' pack order, so neither
        a source switch nor the toggle can leave a row out of sequence
        (a plain pack would append at the card's end). 2.2.51: no plan
        row - the strip opens the sc body, the lane row the bp one."""
        for w in self._router_body:
            w.pack_forget()
        if self._router_open:
            if sc:
                self._sc_strip.pack(fill="x", pady=(4, 0))
            else:
                self._router_r2.pack(fill="x", pady=(4, 0))
                self._router_r3.pack(fill="x", pady=(2, 0))
                self._router_r3b.pack(fill="x", pady=(4, 0))
        txt = "▾" if self._router_open else "▸"
        self._router_tri.configure(text=txt)
        self._router_chev.configure(text=txt)

    def _toggle_router(self, _e=None):
        """2.2.50: the bar hides/shows everything under it - the lane
        row, the policy toggles and the PRO row (2.2.51: the plan row
        left with the chips)."""
        self._router_open = not self._router_open
        self.cfg["router_open"] = self._router_open
        self.save_cfg()
        self._apply_router_body(self._src_sc_only())

    def _toggle_opt_panel(self, kind):
        """Accordion: pressing the open panel's button closes it, pressing
        the other one swaps. The host frame packs/unpacks as a whole so a
        closed pair leaves no gap between the button row and what follows.
        2.2.14: the open panel is remembered across restarts (opt_panel)."""
        self._opt_open = None if self._opt_open == kind else kind
        self._opt_host.pack_forget()
        if self._opt_open:
            for fr in self._opt_panels.values():
                fr.pack_forget()
            self._opt_panels[self._opt_open].pack(fill="x")
            self._opt_host.pack(fill="x", pady=(8, 0))
        self.cfg["opt_panel"] = self._opt_open or ""
        self.save_cfg()
        self._sync_opt_buttons()

    def _thr_val(self, var, default):
        try:
            v = float(var.get())
        except (tk.TclError, ValueError, TypeError):
            return default
        return max(0.1, min(30.0, v))

    def _log_tag_for(self, text):
        """Colour-code an info line by content: downloads green, skips
        amber, failures red — everything else stays blue. Order matters:
        a line that starts with "Skipped" is a skip even when its reason
        mentions "failed" (e.g. "Skipped (title lookup failed — already
        in archive)"), and "No confident YouTube match … skipped" is a
        failure, not a skip."""
        low = text.lower()
        if low.startswith("preview finished:"):
            return "ok"
        if (low.startswith("skipped") or low.startswith("would skip")
                or "already on disk" in low
                or "skipping the youtube retry" in low
                or low.startswith("cancelled")):
            return "skip"
        if ("failed" in low or "no confident" in low or "unusable" in low
                or "error" in low):
            return "err"
        if ("download finished" in low or "trying youtube" in low
                or "re-downloading" in low or "retried on youtube" in low
                or low.startswith("would download")
                or low.startswith("would re-download")):
            return "dl"
        return "info"

    def log_line(self, text, tag="info"):
        if tag == "info":
            tag = self._log_tag_for(text)
        # Follow new lines only while the user is already at the bottom;
        # scrolling up to read old lines must not be yanked back down.
        at_bottom = self.log.yview()[1] >= 0.98
        self.log.configure(state="normal")
        self.log.insert("end", text + "\n", tag)
        if at_bottom:
            self.log.see("end")
            self._log_bar.sync()
        self.log.configure(state="disabled")
        self._persist_log(text, tag)

    def _persist_log(self, text, tag="info"):
        """Mirror every GUI log line into download-log.txt next to the config,
        so errors and runs can still be inspected after the window is gone.
        Capped: past LOG_MAX_BYTES the file rotates to download-log.txt.1.
        A logging failure must never take the GUI down."""
        try:
            import time
            if os.path.exists(LOG_FILE) and os.path.getsize(LOG_FILE) > LOG_MAX_BYTES:
                os.replace(LOG_FILE, LOG_FILE + ".1")
            label = "ERROR: " if tag == "err" else ""
            with open(LOG_FILE, "a", encoding="utf-8") as f:
                f.write(f"[{time.strftime('%Y-%m-%d %H:%M:%S')}] {label}{text}\n")
        except Exception:                                          # noqa: BLE001
            pass

    # --- custom dark scrollbar helpers -----------------------------------
    @staticmethod
    def _add_dark_scrollbar(widget, view, axis="y", base=SB_BASE):
        """Overlay auto-hide dark scrollbar for any widget with a yview/xview
        (Treeview, Text, Canvas) - the 2.2.37 _ModernBar recipe. The canvas
        is a child of `widget` and place()s over its edge, so the bar
        reserves no gutter: off = unplaced, clicks pass through to the widget
        underneath. Fades in over 3 ticks on hover / wheel / drag, out after
        ~0.9s idle. Returns (bar, sync): pass `sync` as the widget's
        scrollcommand - no pack needed any more. `base` is the RGB tuple the
        track fades from (the background behind the widget's edge)."""
        bar = _ModernBar(widget, view, axis, base=base)
        return bar, bar.sync

    def _add_dark_scrollframe(self, parent):
        """Scrollable canvas+frame list with the _ModernBar overlay scrollbar
        — the scan preview dialogs use it for their per-song checkbox rows,
        which run to hundreds of entries. Returns (outer, inner, wheel): pack
        rows into `inner` and bind `wheel` on every row widget (mouse events
        over a child widget don't reach the canvas otherwise). The bar floats
        over the canvas's right edge and auto-hides (2.2.37)."""
        outer = tk.Frame(parent, bg=BG)
        canvas = tk.Canvas(outer, bg="#111318", highlightthickness=0, bd=0,
                           height=240)
        inner = tk.Frame(canvas, bg="#111318")
        win_id = canvas.create_window((0, 0), window=inner, anchor="nw")

        bar, bar_sync = self._add_dark_scrollbar(canvas, canvas.yview,
                                                 base=(17, 19, 24))
        canvas.configure(yscrollcommand=bar_sync)

        def wheel(event):
            delta = getattr(event, "delta", 0)
            if not delta:
                return "break"
            first, last = canvas.yview()
            span = max(last - first, 0.01)
            step = -span * (delta / 120.0) * 0.25     # quarter screen per notch
            canvas.yview("moveto", min(max(first + step, 0.0), 1.0))
            return "break"

        def inner_cfg(_event):
            canvas.configure(scrollregion=canvas.bbox("all"))

        inner.bind("<Configure>", inner_cfg)
        canvas.bind("<Configure>",
                    lambda e: canvas.itemconfigure(win_id, width=e.width))
        canvas.bind("<MouseWheel>", wheel, add="+")
        inner.bind("<MouseWheel>", wheel, add="+")

        canvas.pack(side="left", fill="both", expand=True)
        return outer, inner, wheel

    def _plan_row(self, parent, color, title, details, wheel, on_change,
                  checked=True):
        """One tick-by-default checkbox row for a scan preview — unticking it
        opts that single song out of the run. `checked=False` starts unticked
        and greyed — the preview review uses it to carry earlier opt-outs
        over. Returns (BooleanVar, checkbutton, widgets); `on_change` fires
        after every tick/untick so the dialog can refresh its count."""
        var = tk.BooleanVar(value=checked)
        row = tk.Frame(parent, bg="#111318")
        row.pack(fill="x", pady=(0, 1))
        chk = tk.Checkbutton(row, text=title, variable=var, bg="#111318",
                             fg=color if checked else "#6a7080",
                             activebackground="#111318",
                             activeforeground=FG, selectcolor=CARD, anchor="w",
                             wraplength=560, justify="left")
        chk.pack(anchor="w")
        widgets = [chk]
        for d in details:
            lbl = tk.Label(row, text="       " + d, bg="#111318", fg=FG_DIM,
                           anchor="w", wraplength=540, justify="left")
            lbl.pack(anchor="w")
            widgets.append(lbl)
        for w in widgets:
            w.bind("<MouseWheel>", wheel, add="+")

        def toggle():
            chk.configure(fg=color if var.get() else "#6a7080")
            on_change()

        chk.configure(command=toggle)
        return var, chk, widgets

    def clear_log(self):
        self.log.configure(state="normal"); self.log.delete("1.0", "end"); self.log.configure(state="disabled")

    def pick_folder(self):
        folder = filedialog.askdirectory(initialdir=self.folder_var.get() or DEFAULT_FOLDER,
                                        title="Choose download folder")
        if folder:
            self.folder_var.set(os.path.normpath(folder))

    def open_folder(self):
        folder = self.folder_var.get().strip()
        if folder and os.path.isdir(folder):
            os.startfile(folder)  # noqa: S606 - Windows only
        else:
            messagebox.showinfo(APP_TITLE, "That folder does not exist yet.")

    # ---------- free-dl folder cleaner ---------- #
    def clean_freedl(self):
        """Ask which folder(s) to clean, scan them and show a preview dialog —
        nothing is touched until the user confirms. Only the folder(s) chosen
        in the chooser are ever scanned or modified."""
        if self.worker and self.worker.is_alive():
            messagebox.showinfo(APP_TITLE, "A download is already running.")
            return
        chooser = self._clean_chooser
        if chooser is not None:
            try:
                if chooser.winfo_exists():
                    chooser.lift()
                    chooser.focus_force()
                    return
            except tk.TclError:
                pass
        self._clean_choose_target()

    @staticmethod
    def _centre_over(parent_x, parent_y, parent_w, parent_h, win_w, win_h):
        """Top-left screen coordinate that centres a win_w x win_h window over
        a parent window of parent_w x parent_h sitting at (parent_x, parent_y)."""
        return (parent_x + max(0, parent_w - win_w) // 2,
                parent_y + max(0, parent_h - win_h) // 2)

    def _stick_over_root(self, win):
        """Keep a cleaner Toplevel glued over the main window: topmost in
        z-order, centred on it, and following it wherever the main window is
        dragged or resized — including across monitors.

        Placement and movement go through the Win32 API (`_win32_move`) because
        Tk's own geometry setter misplaces windows on monitors with NEGATIVE
        screen coordinates (a second monitor left of the primary).  The true
        top-level HWNDs are resolved with `_win32_root_hwnd` (moving the raw
        `winfo_id()` handle misplaces the window), and a small constant frame
        offset — we ask SetWindowPos for (x, y) and the window lands at
        (x + ox, y + oy) — is measured once and compensated, so the popup sits
        exactly centred and never drifts while the main window is dragged.  A
        light poll backs up the <Configure> handler so the popup keeps following
        even when move events are coalesced while a window crosses monitors."""
        win.attributes("-topmost", True)
        root = self.root
        root_hwnd = _win32_root_hwnd(root)

        def win_hwnd_now():
            """Resolve the popup's true top-level handle on demand.  A freshly
            created Toplevel is a 1x1 placeholder until the event loop maps it,
            and only then does GetAncestor return the real frame window — so the
            handle must be re-read before every move.  Caching the first value
            can lock onto the placeholder and leave the popup stranded on the
            wrong monitor (the handle silently changes once the window maps)."""
            try:
                if not win.winfo_exists():
                    return None
                return _win32_root_hwnd(win)
            except tk.TclError:
                return None

        state = {"last": None, "job": None, "funcid": None, "off": (0, 0),
                 "placed": False}

        def centre_target():
            dw = win.winfo_width() or win.winfo_reqwidth()
            dh = win.winfo_height() or win.winfo_reqheight()
            rl, rt, rr, rb = _win32_rect(root_hwnd)
            return self._centre_over(rl, rt, rr - rl, rb - rt, dw, dh)

        def place_centred():
            if not win.winfo_exists():
                return
            wh = win_hwnd_now()
            if wh is None:
                return
            x, y = centre_target()
            ox, oy = state["off"]
            _win32_move(wh, x - ox, y - oy)
            if win.winfo_ismapped():
                if not state["placed"]:
                    state["placed"] = True   # really on screen now; stop retrying
                    dark_titlebar(win)       # dark caption strip, like the main GUI

        def sync():
            if not win.winfo_exists():
                return
            if _win32_is_iconic(root_hwnd):
                state["last"] = None          # minimised: re-centre on restore
                return
            cur = _win32_rect(root_hwnd)
            if state["last"] is None or not state["placed"]:
                place_centred()               # first placement (or still unmapped)
            else:
                pl, pt, pr, pb = state["last"]
                cl, ct, cr, cb = cur
                dx, dy = cl - pl, ct - pt
                if dx or dy:
                    wh = win_hwnd_now()       # follow by the same delta
                    if wh is None:
                        return
                    d = _win32_rect(wh)
                    ox, oy = state["off"]
                    _win32_move(wh, d[0] + dx - ox, d[1] + dy - oy)
                elif (cr - cl, cb - ct) != (pr - pl, pb - pt):
                    place_centred()               # resized: re-centre
            state["last"] = cur

        def poll():
            if not win.winfo_exists():
                return
            sync()
            state["job"] = root.after(80, poll)

        def on_root_configure(_event):
            sync()

        def on_win_destroy(_event):
            if state["job"] is not None:
                try:
                    root.after_cancel(state["job"])
                except (tk.TclError, ValueError):
                    pass
                state["job"] = None
            if state["funcid"] is not None:
                try:
                    root.unbind("<Configure>", state["funcid"])
                except tk.TclError:
                    pass
                state["funcid"] = None

        root.update_idletasks()
        win.update_idletasks()
        # Measure this popup's frame offset once, then place it exactly.  We ask
        # SetWindowPos for the centred target and read back where it landed; the
        # difference is the constant frame offset we compensate for everywhere.
        # While the popup is still unmapped its handle is a placeholder, so the
        # probe is skipped and poll() finishes placement once it is really up.
        if win.winfo_ismapped():
            x, y = centre_target()
            wh0 = win_hwnd_now()
            if wh0 is not None:
                _win32_move(wh0, x, y)
                g = _win32_rect(wh0)
                ox, oy = g[0] - x, g[1] - y
                if abs(ox) <= 200 and abs(oy) <= 200:   # frame offset is always small
                    state["off"] = (ox, oy)
        place_centred()                         # lands exactly once mapped
        self._post_after(60, place_centred)   # once mapped, the real size is known
        state["last"] = _win32_rect(root_hwnd)
        state["funcid"] = root.bind("<Configure>", on_root_configure, add=True)
        win.bind("<Destroy>", on_win_destroy, add=True)
        poll()
        # Bring a freshly-created topmost window to front so it paints right
        # away instead of briefly showing as an empty frame.
        win.lift()
        try:
            win.focus_force()
        except tk.TclError:
            pass
        # DWM can drop caption attributes around the first show (the main
        # window re-asserts the same way); re-assert twice after mapping.
        for _d in (150, 400):
            win.after(_d, lambda w=win: dark_titlebar(w))

    def _clean_choose_target(self):
        """Chooser dialog: 'My playlist folders' (the app's own download
        folders) or 'A folder I choose…' (native folder picker). The selection
        becomes the ONLY scope for the scan and the apply."""
        chosen = {"custom": ""}
        var = tk.StringVar(value="playlist")

        win = tk.Toplevel(self.root)
        win.title("Clean free-dl — choose folder")
        win.configure(bg=BG)
        win.transient(self.root)
        win.resizable(False, False)
        win.protocol("WM_DELETE_WINDOW", win.destroy)
        self._clean_chooser = win
        win.bind("<Destroy>", lambda _e: setattr(self, "_clean_chooser", None), add=True)

        tk.Label(win, text="Scan and clean which folder?", bg=BG, fg=FG,
                 anchor="w").pack(fill="x", padx=14, pady=(12, 8))

        tk.Radiobutton(win, text="My playlist folders", variable=var, value="playlist",
                       bg=BG, fg=FG_DIM, activebackground=BG, activeforeground=FG,
                       selectcolor=CARD, anchor="w").pack(fill="x", padx=14)
        pl_names = ", ".join((os.path.basename(f.rstrip("\\/")) or f)
                             for f in playlist_folders(self.cfg, self._pl_title_cache)) or "(none configured)"
        tk.Label(win, text=pl_names, bg=BG, fg=FG_DIM, anchor="w", justify="left",
                 wraplength=400).pack(fill="x", padx=(36, 14), pady=(0, 8))

        tk.Radiobutton(win, text="A folder I choose…", variable=var, value="custom",
                       bg=BG, fg=FG_DIM, activebackground=BG, activeforeground=FG,
                       selectcolor=CARD, anchor="w").pack(fill="x", padx=14)
        path_lbl = tk.Label(win, text="(no folder picked yet)", bg=BG, fg=FG_DIM,
                            anchor="w", justify="left", wraplength=400)
        path_lbl.pack(fill="x", padx=(36, 14), pady=(0, 6))

        def browse():
            initial = (self.cfg.get("folder") or "").strip()
            if not os.path.isdir(initial):
                initial = None
            folder = filedialog.askdirectory(parent=win, title="Choose folder to clean",
                                             initialdir=initial)
            if folder:
                chosen["custom"] = os.path.normpath(folder)
                path_lbl.configure(text=chosen["custom"], fg=FG)
                var.set("custom")

        ttk.Button(win, text="Browse…", command=browse).pack(
            anchor="w", padx=(36, 14), pady=(0, 12))

        btns = tk.Frame(win, bg=BG)
        btns.pack(fill="x", padx=14, pady=(0, 12))

        def scan():
            if var.get() == "playlist":
                targets = [f for f in playlist_folders(self.cfg, self._pl_title_cache)
                           if os.path.isdir(f)]
                if not targets:
                    messagebox.showinfo(APP_TITLE,
                                        "No playlist folders exist yet — nothing to clean.",
                                        parent=win)
                    return
            else:
                folder = chosen["custom"]
                if not folder or not os.path.isdir(folder):
                    messagebox.showinfo(APP_TITLE, "Pick a folder first (Browse…).", parent=win)
                    return
                targets = [folder]
            win.destroy()
            self._clean_folders = targets
            self._clean_album = False
            self._clean_censor = bool(self.cat_vars["censor"].get())
            self._clean_busy = True
            self.clean_btn.configure(state="disabled", text="Scanning…")
            self.log_line(f"Chosen folder(s) to clean: {', '.join(targets)}", "info")
            threading.Thread(target=self._clean_scan, daemon=True).start()

        def guarded_scan():
            # pythonw has no stderr: an exception inside scan() would otherwise
            # kill the click silently — the chooser would just vanish and the
            # scan would never start. Log it and hand the button back instead.
            try:
                scan()
            except Exception as exc:                          # noqa: BLE001
                self.clean_btn.configure(state="normal", text="Clean free-dl")
                self.log_line(f"clean scan could not start: {exc}", "err")

        ttk.Button(btns, text="Scan", style="Accent.TButton",
                   command=guarded_scan).pack(side="right")
        ttk.Button(btns, text="Cancel", command=win.destroy).pack(side="right", padx=(0, 8))

        self._stick_over_root(win)

    def _clean_scan(self):
        try:
            plan = collect_freedl_plan(self._clean_folders, album=self._clean_album,
                                       censor=getattr(self, "_clean_censor", False))
        except Exception as exc:                              # noqa: BLE001
            self.q.put(("clean_err", str(exc)))
            return
        self.q.put(("clean_plan", plan))

    def _clean_show_plan(self, plan):
        """Build/refresh the preview dialog for a scan result."""
        self._clean_busy = False
        self._clean_plan = plan
        # Carry unticked opt-outs over from the previous preview (an album-
        # checkbox rescan rebuilds every row ticked-by-default; a song the
        # user deliberately left alone would silently come back). Keyed by
        # path — entries that vanished from the new plan simply drop out.
        opt_outs = {ent["path"] for v, ent, _c in getattr(self, "_clean_rows", [])
                    if not v.get()}
        if self._clean_win:
            try:
                self._clean_win.destroy()
            except tk.TclError:
                pass
            self._clean_win = None
        if not plan:
            what = "junk album tags" if self._clean_album else "free-dl markers"
            self.log_line(f"No {what} found — everything is already clean.", "skip")
            self.clean_btn.configure(state="normal", text="Clean free-dl")
            return
        names = ", ".join((os.path.basename(f.rstrip("\\/")) or f) for f in self._clean_folders)
        self.log_line(f"Scanned {len(self._clean_folders)} folder(s): {names}", "info")

        win = self._clean_win = tk.Toplevel(self.root)
        win.title("Clean free-dl markers")
        win.configure(bg=BG)
        win.transient(self.root)
        win.protocol("WM_DELETE_WINDOW", self._clean_close_plan)

        tk.Label(win, text="Only these folders are scanned — nothing else on your PC is touched:",
                 bg=BG, fg=FG_DIM, anchor="w", justify="left").pack(fill="x", padx=14, pady=(12, 4))
        for f in self._clean_folders:
            tk.Label(win, text=f, bg=BG, fg=FG, anchor="w").pack(fill="x", padx=24)

        listrow = tk.Frame(win, bg=BG)
        listrow.pack(fill="both", expand=True, padx=14, pady=(10, 4))
        # per-song opt-out: one checkbox row per planned change, all ticked —
        # untick a song to leave it alone; only ticked entries get applied.
        outer, inner, wheel = self._add_dark_scrollframe(listrow)
        outer.pack(fill="both", expand=True)
        rows = []   # (BooleanVar, ent, chk)
        colors = {"rename": OK, "delete": WARN, "tagfix": ACCENT, "tags": ACCENT,
                  "ask": "#e5c07b"}
        for ent in plan:
            name = os.path.basename(ent["path"])
            ext = os.path.splitext(name)[1]
            action = ent["action"]
            if action == "rename":
                details = [f"->  {ent['new']}{ext}"]
            elif action == "delete":
                details = ["(a byte-identical clean copy already exists)"]
            elif action == "tagfix":
                details = ["(clean name already on disk - title tag fixed, name kept)"]
            elif action == "ask":
                details = []
            else:
                details = [f"(removes: {', '.join(ent['album_drop'])})"]
            for a in ent.get("asks") or []:
                details.append(f"{a['token']} could be: {', '.join(a['candidates'])}"
                               f" — you'll choose")
            var, chk, _w = self._plan_row(
                inner, colors.get(action, FG), f"{action.upper()}   {name}",
                details, wheel, on_change=lambda: refresh_counts(),
                checked=ent["path"] not in opt_outs)
            rows.append((var, ent, chk))
        self._clean_rows = rows

        def refresh_counts():
            n = sum(1 for v, _e, _c in rows if v.get())
            apply_btn.configure(text=f"Clean {n} file(s)",
                                state="normal" if n else "disabled")
            n_del = sum(1 for v, e, _c in rows
                        if v.get() and e["action"] == "delete")
            if dupes_chk is not None:
                dupes_chk.configure(
                    text=f"Delete {n_del} byte-identical duplicate file(s)",
                    state="normal" if n_del else "disabled")
            n_ask = sum(1 for v, e, _c in rows if v.get() and e.get("asks"))
            if n_ask:
                asks_lbl.configure(
                    text=f"{n_ask} file(s) have censored words — you'll pick "
                         f"the right one in a popup after cleaning")
                asks_lbl.pack(anchor="w", pady=(2, 0))
            else:
                asks_lbl.pack_forget()

        opts = tk.Frame(win, bg=BG)
        opts.pack(fill="x", padx=14, pady=(2, 8))
        self._clean_dupes_var = tk.BooleanVar(value=True)
        n_del_total = sum(1 for e in plan if e["action"] == "delete")
        dupes_chk = None
        if n_del_total:
            dupes_chk = tk.Checkbutton(
                opts, text=f"Delete {n_del_total} byte-identical duplicate file(s)",
                variable=self._clean_dupes_var, bg=BG, fg=FG_DIM,
                activebackground=BG, activeforeground=FG,
                selectcolor=CARD)
            dupes_chk.pack(anchor="w")
        self._clean_album_var = tk.BooleanVar(value=self._clean_album)

        def toggle_album():
            if self._clean_applying:
                return   # a Clean run is mid-flight: rescanning now would
                         # destroy the live preview and orphan the run
            self._clean_album = bool(self._clean_album_var.get())
            self._clean_busy = True
            threading.Thread(target=self._clean_scan, daemon=True).start()

        album_chk = tk.Checkbutton(opts,
                                   text="Also remove playlist-creator / source-URL / playlist-title album tags",
                                   variable=self._clean_album_var, command=toggle_album,
                                   bg=BG, fg=FG_DIM, activebackground=BG, activeforeground=FG,
                                   selectcolor=CARD)
        album_chk.pack(anchor="w")
        self._clean_album_chk = album_chk
        asks_lbl = tk.Label(opts, text="", bg=BG, fg="#e5c07b", anchor="w")

        btns = tk.Frame(win, bg=BG)
        btns.pack(fill="x", padx=14, pady=(4, 12))

        def do_clean():
            entries = [e for v, e, _c in rows if v.get()]
            if not entries:
                return
            for b in btns.winfo_children():
                b.configure(state="disabled")
            self._clean_applying = True
            album_chk.configure(state="disabled")   # no album rescan mid-apply
            dupes = bool(self._clean_dupes_var.get())
            def run():
                counts = apply_freedl_plan(entries, delete_dupes=dupes)
                asks = [e for e in entries if e.get("asks") and e.get("final_path")]
                self.q.put(("clean_done", (counts, asks)))
            threading.Thread(target=run, daemon=True).start()

        apply_btn = ttk.Button(btns, text="Clean 0 file(s)", style="Accent.TButton",
                               command=do_clean)
        apply_btn.pack(side="right")
        ttk.Button(btns, text="Cancel", command=self._clean_close_plan).pack(
            side="right", padx=(0, 8))
        refresh_counts()

        self._stick_over_root(win)

    def _clean_close_plan(self):
        """Close the preview dialog via Cancel / window-X and hand the main
        button back. Without this the button stayed disabled on "Scanning…"
        forever when the preview was dismissed (v1.17.21 bug). While a Clean
        run is mid-flight the button stays disabled; _clean_report re-enables
        it when the run finishes."""
        if self._clean_win:
            try:
                self._clean_win.destroy()
            except tk.TclError:
                pass
            self._clean_win = None
        if not self._clean_applying:
            self.clean_btn.configure(state="normal", text="Clean free-dl")

    def _clean_report(self, payload):
        self._clean_applying = False
        if self._clean_win:
            try:
                self._clean_win.destroy()
            except tk.TclError:
                pass
            self._clean_win = None
        self.clean_btn.configure(state="normal", text="Clean free-dl")
        counts, asks = payload
        if counts["renamed"]:
            self.log_line(f"Renamed {counts['renamed']} file(s): free-dl markers removed "
                          f"from title and filename.", "ok")
        if counts["deleted"]:
            self.log_line(f"Deleted {counts['deleted']} duplicate file(s): a byte-identical "
                          f"clean copy was kept.", "ok")
        if counts["tagfixed"]:
            self.log_line(f"Fixed title tags on {counts['tagfixed']} file(s) (names kept - "
                          f"clean name already on disk).", "ok")
        if counts["album_cleaned"]:
            self.log_line("Removed playlist-creator / source-URL / playlist-title tags "
                          f"from {counts['album_cleaned']} file(s).", "ok")
        if counts["errors"]:
            self.log_line(f"{counts['errors']} file(s) hit errors and were left untouched.", "err")
        if not any(counts.values()) and not asks:
            self.log_line("Nothing to clean - all files were already fine.", "skip")
        self.log_line("free-dl clean finished.", "info")
        if asks:
            n_words = sum(len(e.get("asks") or []) for e in asks)
            self.log_line(f"{len(asks)} file(s) have a censored word that could be more "
                          f"than one word — choose the right one in the popup "
                          f"({n_words} word{'' if n_words == 1 else 's'}):", "info")
            self._rb_asks_open = getattr(self, "_rb_asks_open", 0) + 1
            self._unc_ask_show(asks)

    # ---------- ambiguity chooser ---------- #

    def _unc_ask_show(self, entries):
        """Popup for censored fragments with several possible words: one radio
        row per file+token (leave unchanged / each candidate), frequency-
        ordered. Nothing is applied until Confirm — then retag_rename writes
        the chosen word into tag + filename. Slurs never reach this popup."""
        if self._unc_ask_win:
            # A second popup replacing this one means the first was abandoned
            # (words left as downloaded). Count it settled so a held sync can go.
            self._rb_asks_open = max(0, getattr(self, "_rb_asks_open", 0) - 1)
            try:
                self._unc_ask_win.destroy()
            except tk.TclError:
                pass
            self._unc_ask_win = None
        win = self._unc_ask_win = tk.Toplevel(self.root)
        win.title("Uncensor — which word?")
        win.configure(bg=BG)
        win.transient(self.root)

        def on_x():
            self._unc_ask_close(entries, win, applied=None)
        win.protocol("WM_DELETE_WINDOW", on_x)

        tk.Label(win, text="These censored words could be more than one word.\n"
                           "Pick the right one per file — or leave them as they are.",
                 bg=BG, fg=FG_DIM, anchor="w", justify="left").pack(fill="x", padx=14, pady=(12, 6))

        outer = tk.Frame(win, bg=BG)
        outer.pack(fill="both", expand=True, padx=14)
        canvas = tk.Canvas(outer, bg=BG, highlightthickness=0, height=300)
        # 2.2.37: the native ttk scrollbar drew light system arrows on the
        # dark dialog; the _ModernBar overlay replaces it (base = BG).
        vsb, vsync = self._add_dark_scrollbar(canvas, canvas.yview, base=SB_BG)
        canvas.configure(yscrollcommand=vsync)
        canvas.pack(side="left", fill="both", expand=True)
        frame = tk.Frame(canvas, bg=BG)
        win_id = canvas.create_window((0, 0), window=frame, anchor="nw")

        def _on_frame_cfg(_e):
            canvas.configure(scrollregion=canvas.bbox("all"))
        frame.bind("<Configure>", _on_frame_cfg)
        canvas.bind("<Configure>",
                    lambda e: canvas.itemconfigure(win_id, width=e.width))

        def _wheel(_e):
            canvas.yview_scroll(int(-_e.delta / 120), "units")

        wheels = [canvas, frame]

        rows = []          # (StringVar, entry, token)
        for ent in entries:
            seen = set()
            path = ent.get("final_path") or ent["path"]
            name = os.path.basename(path)
            hdr = tk.Label(frame, text=name, bg=BG, fg=FG, anchor="w",
                           font=("Segoe UI", 9, "bold"))
            hdr.pack(fill="x", pady=(8, 2))
            wheels.append(hdr)
            for a in ent["asks"]:
                if a["token"] in seen:
                    continue
                seen.add(a["token"])
                var = tk.StringVar(value="leave")
                rows.append((var, ent, a["token"]))
                lbl = tk.Label(frame, text=f"  {a['token']} in “{a['title']}”",
                               bg=BG, fg=FG_DIM, anchor="w")
                lbl.pack(fill="x")
                opts_row = tk.Frame(frame, bg=BG)
                opts_row.pack(fill="x", padx=(16, 0), pady=(0, 2))
                wheels.extend([lbl, opts_row])
                rb = tk.Radiobutton(opts_row, text="leave as is", variable=var, value="leave",
                                    bg=BG, fg=FG_DIM, activebackground=BG, activeforeground=FG,
                                    selectcolor=CARD, anchor="w")
                rb.pack(side="left")
                wheels.append(rb)
                for cand in a["candidates"]:
                    rb = tk.Radiobutton(opts_row, text=cand, variable=var, value=cand,
                                        bg=BG, fg=FG_DIM, activebackground=BG,
                                        activeforeground=FG, selectcolor=CARD, anchor="w")
                    rb.pack(side="left", padx=(10, 0))
                    wheels.append(rb)

        for w in wheels:
            w.bind("<MouseWheel>", _wheel)

        def confirm():
            order = []
            by_entry = {}
            for var, ent, token in rows:
                choice = var.get()
                if choice == "leave":
                    continue
                key = id(ent)
                if key not in by_entry:
                    by_entry[key] = [ent, []]
                    order.append(key)
                by_entry[key][1].append((token, choice))
            applied = 0
            for key in order:
                ent, picks = by_entry[key]
                # Base on the already-applied title when this entry also
                # carried confident fixes, so those are never reverted.
                base = ent.get("new") or ent["old"]
                resolved = base
                for token, choice in picks:
                    resolved = resolved.replace(token, _match_case(token, choice))
                path = ent.get("final_path") or ent["path"]
                if resolved != base and retag_rename(path, resolved):
                    applied += 1
                    self.log_line(f"Uncensored: “{ent['old']}” ⇒ “{resolved}”", "ok")
            self._unc_ask_close(entries, win, applied=applied)

        btns = tk.Frame(win, bg=BG)
        btns.pack(fill="x", padx=14, pady=(6, 12))
        ttk.Button(btns, text="Apply choices", style="Accent.TButton",
                   command=confirm).pack(side="right")
        ttk.Button(btns, text="Leave all",
                   command=lambda: self._unc_ask_close(entries, win, applied=None)).pack(
            side="right", padx=(0, 8))

        self._stick_over_root(win)

    def _unc_ask_close(self, entries, win, applied=None):
        try:
            win.destroy()
        except tk.TclError:
            pass
        if self._unc_ask_win is win:
            self._unc_ask_win = None
        self._rb_asks_open = max(0, getattr(self, "_rb_asks_open", 0) - 1)
        if applied is None:
            self.log_line(f"Left {len(entries)} title(s) unchanged.", "skip")
        else:
            self.log_line(f"Word choice finished: {applied} title(s) resolved.", "ok")
        self._maybe_run_deferred_sync()

    def _maybe_run_deferred_sync(self):
        """Resume the rekordbox sync that was held while “which word?” popups
        were open. Fires only once every popup is settled, so no file is ever
        renamed after rekordbox has already indexed it. Runs on its own thread
        so the database work never blocks the GUI."""
        if getattr(self, "_rb_pending_sync", None) and getattr(self, "_rb_asks_open", 0) <= 0:
            jobs = self._rb_pending_sync
            self._rb_pending_sync = None
            threading.Thread(target=self._rekordbox_sync_after_download,
                             args=(jobs,), daemon=True).start()

    # ---------- collect settings ---------- #
    @staticmethod
    def safe_folder_name(name):
        cleaned = re.sub(r'[<>:"/\\|?*]', "", name).strip(" .")
        return cleaned or "Playlist"

    # ---------- dynamic playlist rows ---------- #
    def _add_playlist_row(self, url="", name="", folder="", on=True):
        self.pl_rows.append([tk.StringVar(value=url), tk.StringVar(value=name),
                             tk.StringVar(value=folder)])
        self.pl_ph.append({"title": "", "ghost": False})
        self.pl_on.append(tk.BooleanVar(value=bool(on)))
        self._regrid_playlists()
        self._schedule_title_resolutions()

    def _remove_playlist_row(self, idx):
        if len(self.pl_rows) <= 1:
            # keep one box always visible: clear it instead of removing
            url_var, name_var, folder_var = self.pl_rows[0]
            url_var.set("")
            name_var.set("")
            folder_var.set("")
            self.pl_ph[0] = {"title": "", "ghost": False}
            self.pl_on[0].set(True)
        else:
            del self.pl_rows[idx]
            del self.pl_ph[idx]
            del self.pl_on[idx]
        self._regrid_playlists()
        self._schedule_title_resolutions()
        self._on_tracks_changed()

    def collect_playlists(self):
        out = []
        for i, (u, n, f) in enumerate(self.pl_rows):
            # A visible ghost placeholder is not a real name — keep it blank.
            ghost = self.pl_ph[i]["ghost"] if i < len(self.pl_ph) else False
            name = "" if ghost else n.get().strip()
            on = bool(self.pl_on[i].get()) if i < len(self.pl_on) else True
            url = u.get().strip()
            out.append({"url": url, "name": name,
                        "folder": f.get().strip(), "on": on,
                        # Persist the resolved set title for blank names so
                        # the cleaner's folder resolution survives restarts
                        # (playlist_folders reads it back as "sc_title").
                        "sc_title": self._pl_title_cache.get(url, "")})
        return out

    def _regrid_playlists(self):
        for widgets in self.pl_row_widgets:
            for w in widgets:
                w.destroy()
        self.pl_row_widgets = []
        for i, (url_var, name_var, folder_var) in enumerate(self.pl_rows):
            r = i + 1
            cb = ttk.Checkbutton(self.pl_frame, style="PL.TCheckbutton",
                                 variable=self.pl_on[i],
                                 command=lambda i=i: self._pl_on_toggled(i))
            cb.grid(row=r, column=0, pady=(6, 0))
            self._bind_tip(cb, "Use\nTicked playlists download when you press "
                               "Download — unticked ones are skipped.")
            u = ttk.Entry(self.pl_frame, textvariable=url_var)
            u.grid(row=r, column=1, sticky="we", padx=(8, 0), pady=(6, 0))
            n = ttk.Entry(self.pl_frame, textvariable=name_var)
            n.grid(row=r, column=2, padx=(8, 0), pady=(6, 0), sticky="we")
            # Blank-name ghost placeholder: while the field is empty and
            # untouched, show (dimmed) what the set title resolves to.
            n.bind("<FocusIn>", lambda e, i=i: self._pl_name_focus_in(i))
            n.bind("<FocusOut>", lambda e, i=i: self._pl_name_focus_out(i))
            n.bind("<KeyRelease>", lambda e, i=i: self._pl_name_typed(i))
            u.bind("<KeyRelease>", lambda e: self._pl_url_typed())
            u.bind("<FocusOut>", lambda e: self._pl_url_typed())
            b = ttk.Button(self.pl_frame, text="✕", width=3,
                           command=lambda i=i: self._remove_playlist_row(i))
            b.grid(row=r, column=3, padx=(6, 0), pady=(6, 0))
            self.pl_row_widgets.append([u, n, cb, b])
            # Fresh widgets carry the default style: re-apply ghost/dim right
            # away so a re-grid can't turn a ghost placeholder into real white
            # text (the "techno-schranz-v3 shown white" bug).
            n.configure(style=self._pl_row_style(i))
            u.configure(style=self._pl_url_style(i))
        # The Add button lives in its own row frame beside the note panel
        # (merged 2026-12-20), so it no longer takes a grid slot in pl_frame —
        # and can't stretch the checkbox column either way.
        self._refresh_all_ghosts()

    # ---------- blank-name ghost placeholder ---------- #
    # When the Playlist-name field is left empty, the set's resolved SoundCloud
    # title is shown inside it as dimmed "ghost" text, so you can see what folder
    # a blank name will use. Focusing or typing in the field replaces it, and
    # collect_playlists treats a visible ghost as no name at all (blank).

    def _pl_name_is_blank(self, i):
        """True when row i has no real user-typed playlist name — the field is
        empty or currently showing the ghost placeholder."""
        if i >= len(self.pl_rows):
            return True
        return self.pl_ph[i]["ghost"] or not self.pl_rows[i][1].get().strip()

    def _pl_name_entry(self, i):
        """The ttk.Entry of row i's Playlist-name field, or None."""
        try:
            return self.pl_row_widgets[i][1]
        except (IndexError, AttributeError):
            return None

    def _pl_row_style(self, i):
        """Name-entry style for row i: ghost > dim (unticked row) > normal."""
        if self.pl_ph[i]["ghost"]:
            return "Ghost.TEntry"
        if not self.pl_on[i].get():
            return "Dim.TEntry"
        return "TEntry"

    def _pl_url_style(self, i):
        """URL-entry style for row i (dimmed when the row is opted out)."""
        return "Dim.TEntry" if not self.pl_on[i].get() else "TEntry"

    def _pl_on_toggled(self, i):
        # Tick/untick re-dims the row's fields so "skipped" is visible at a glance.
        try:
            n = self.pl_row_widgets[i][1]
            u = self.pl_row_widgets[i][0]
        except (IndexError, AttributeError):
            return
        n.configure(style=self._pl_row_style(i))
        u.configure(style=self._pl_url_style(i))
        # 2.2.85: ticking a playlist in or out changes the plan's
        # membership - same staleness rule as the track box.
        self._on_tracks_changed()

    def _set_ghost(self, i, title, force=False):
        """Show `title` as dimmed placeholder text in row i's empty name field.
        Idempotent: re-applying it (after a re-grid, or when the resolved title
        refines the instant slug placeholder) refreshes text + style again. The
        ghost flag alone must never leave a freshly re-gridded widget unstyled,
        which used to render the placeholder as real white text."""
        e = self._pl_name_entry(i)
        if e is None or not title:
            return
        if not self._pl_name_is_blank(i):
            return
        # Never drop a ghost into a field the user is actively typing in — it
        # reappears when they click/tab away.
        if not force:
            try:
                if self.root.focus_get() is e:
                    return
            except Exception:
                pass
        self.pl_ph[i]["ghost"] = True
        self.pl_ph[i]["title"] = title
        self.pl_rows[i][1].set(title)
        e.configure(style="Ghost.TEntry")

    def _clear_ghost(self, i):
        """Remove the ghost from row i; blank the field only if it still holds
        the ghost text (never wipe something the user typed over it)."""
        if not self.pl_ph[i]["ghost"]:
            return
        self.pl_ph[i]["ghost"] = False
        cur = self.pl_rows[i][1].get()
        if cur == self.pl_ph[i].get("title") or not cur.strip():
            self.pl_rows[i][1].set("")
        e = self._pl_name_entry(i)
        if e is not None:
            e.configure(style=self._pl_row_style(i))

    def _refresh_all_ghosts(self):
        for i, (u, n, f) in enumerate(self.pl_rows):
            # Slug fallback so a /sets/ URL's instant placeholder also survives
            # a re-grid while its oEmbed title is still in flight.
            title = (self._pl_title_cache.get(u.get().strip(), "")
                     or sc_set_slug(u.get().strip()))
            if title and self._pl_name_is_blank(i):
                self._set_ghost(i, title)
            else:
                self._clear_ghost(i)

    def _pl_name_focus_in(self, i):
        # Clicking into the field shows a clean, empty entry (not the ghost).
        self._clear_ghost(i)

    def _pl_name_focus_out(self, i):
        # Leaving an empty field restores the ghost, if the title is known.
        # force=True: the field is losing focus by definition, so the "user is
        # typing in it" guard must not swallow the restore here.
        if self._pl_name_is_blank(i):
            url = self.pl_rows[i][0].get().strip()
            title = self._pl_title_cache.get(url, "") or sc_set_slug(url)
            if title:
                self._set_ghost(i, title, force=True)

    def _pl_name_typed(self, i):
        # FocusIn clears the ghost before any keystroke in the normal flow, so
        # this is only a safety net for a ghost still up while typing.
        if self.pl_ph[i]["ghost"]:
            self._clear_ghost(i)

    def _pl_url_typed(self):
        # 2.2.85: a playlist URL entering or leaving the box changes the
        # plan's membership - same staleness rule as the track box.
        self._on_tracks_changed()
        # Debounce: resolve set titles shortly after the user stops typing or
        # leaves the URL field.
        if self._pl_url_debounce is not None:
            self.root.after_cancel(self._pl_url_debounce)
        self._pl_url_debounce = self.root.after(500, self._schedule_title_resolutions)

    def _schedule_title_resolutions(self):
        self._pl_url_debounce = None
        for i, (u, n, f) in enumerate(self.pl_rows):
            url = u.get().strip()
            if not url or not self._pl_name_is_blank(i):
                continue
            # Instant placeholder: for /sets/ URLs the slug is the resolver's
            # own fallback title, so show it right away instead of leaving the
            # field blank while oEmbed is in flight (it can take seconds — or
            # never arrive). The resolved title refines it when it lands.
            if not self._pl_title_cache.get(url):
                slug = sc_set_slug(url)
                if slug:
                    self._set_ghost(i, slug)
            if self._pl_title_cache.get(url) or url in self._pl_inflight:
                continue
            self._pl_inflight.add(url)
            threading.Thread(target=self._resolve_title_worker,
                             args=(url,), daemon=True).start()

    def _resolve_title_worker(self, url):
        title = sc_set_title(url)          # never raises
        self.q.put(("pl_title", (url, title)))

    def _on_pl_title(self, url, title):
        self._pl_inflight.discard(url)
        # Only cache real titles: caching "" would make every later trigger
        # skip the row forever, leaving its placeholder blank with no retry.
        if title:
            self._pl_title_cache[url] = title
        # Fill the ghost in every blank-name row pointing at this URL.
        for i, (u, n, f) in enumerate(self.pl_rows):
            if title and u.get().strip() == url and self._pl_name_is_blank(i):
                self._set_ghost(i, title)

    def _sync_clean_cats(self):
        """Push the GUI cleaning toggles into the module-level rule dict the
        download worker reads, keep self.cfg current, and persist at once —
        exactly like the rekordbox toggles — so ticking a box and then closing
        without pressing Download is still remembered on the next startup."""
        for k, var in self.cat_vars.items():
            _CLEAN_CATS[k] = bool(var.get())
        self.cfg["clean_cats"] = {k: bool(v.get()) for k, v in self.cat_vars.items()}
        self.save_cfg()
        self._sync_opt_buttons()      # keep the collapse button's count live

    def _sync_all_settings_into_cfg(self):
        """Copy every widget-backed option into self.cfg so a save captures the
        current on-screen state. Mirrors read_cfg's update block but skips the
        folder-creation side effect, and is wrapped so a stray value can never
        block the window from closing. Lets on_close persist settings that were
        changed without ever pressing Download."""
        try:
            fmt_key = self.fmt_var.get()
            fmt = FORMATS[fmt_key] if fmt_key in FORMATS else "mp3"
            folder = self.folder_var.get().strip() or DEFAULT_FOLDER
            tmin = self._thr_val(self.thr_min_var, THROTTLE_MIN)
            tmax = self._thr_val(self.thr_max_var, THROTTLE_MAX)
            if tmin > tmax:
                tmin, tmax = tmax, tmin
            self.cfg.update({
                "format": fmt,
                "quality": self.quality_var.get() or "best",
                "folder": folder,
                "embed_meta": bool(self.meta_var.get()),
                "embed_cover": bool(self.cover_var.get()),
                "clean_cats": {k: bool(v.get()) for k, v in self.cat_vars.items()},
                "yt_retry": bool(self.yt_retry_var.get()),
                "skip_seen": bool(self.skip_var.get()),
                "throttle": bool(self.throttle_var.get()),
                "rl_retry": bool(self.rl_retry_var.get()),
                "throttle_min": tmin, "throttle_max": tmax,
                "cookies": COOKIES.get(self.cookies_var.get()),
                "cookie_file": self.cookie_file_var.get().strip(),
                "urls": self.urls.get("1.0", "end").strip(),
                "playlists": self.collect_playlists(),
            })
        except Exception:                                              # noqa: BLE001
            pass

    def read_cfg(self):
        fmt_key = self.fmt_var.get()
        fmt = FORMATS[fmt_key] if fmt_key in FORMATS else "mp3"
        folder = self.folder_var.get().strip() or DEFAULT_FOLDER
        os.makedirs(folder, exist_ok=True)
        tmin = self._thr_val(self.thr_min_var, THROTTLE_MIN)
        tmax = self._thr_val(self.thr_max_var, THROTTLE_MAX)
        if tmin > tmax:
            tmin, tmax = tmax, tmin
            self.thr_min_var.set(tmin)
            self.thr_max_var.set(tmax)
        self.cfg.update({
            "format": fmt,
            "quality": self.quality_var.get() or "best",
            "folder": folder,
            "embed_meta": bool(self.meta_var.get()),
            "embed_cover": bool(self.cover_var.get()),
            "clean_cats": {k: bool(v.get()) for k, v in self.cat_vars.items()},
            "yt_retry": bool(self.yt_retry_var.get()),
            "skip_seen": bool(self.skip_var.get()),
            "throttle": bool(self.throttle_var.get()),
            "rl_retry": bool(self.rl_retry_var.get()),
            "throttle_min": tmin, "throttle_max": tmax,
            "cookies": COOKIES.get(self.cookies_var.get()),
            "cookie_file": self.cookie_file_var.get().strip(),
            "urls": self.urls.get("1.0", "end").strip(),
            "playlists": self.collect_playlists(),
            # Router policy (F4): the widget vars are the live source;
            # _save_policy mirrors every change into cfg as well.
            "source_mode": self._policy_source_mode(),
            "bp_lane": self.var_lane.get(),
            "auto_weak": bool(self.var_auto_weak.get()),
            "weak_edit_sc": bool(self.var_weak_edit_sc.get()),
            "bp_only": self._policy_source_mode() == "bp_only",
            "bp_overflow": self._ov_steps(),
            "bp_redo_flac": bool(self.var_redo.get()),
            "bp_subfolder": bool(self.var_subfolder.get()),
        })
        _set_clean_cats(self.cfg["clean_cats"])    # module dict matches toggles
        self.save_cfg()
        urls = [u for u in self.cfg["urls"].replace("\r", "\n").split("\n") if u.strip()]
        return [u.strip() for u in urls]

    # ---------- start / stop ---------- #
    def start(self):
        if self.worker and self.worker.is_alive():
            messagebox.showinfo(APP_TITLE, "A download is already running.")
            return
        # 2.2.85: a stale plan (tracks edited while routing ran) must not
        # be fetched - the usual path already cleared it on the edit.
        if getattr(self, "_tracks_dirty", False) and self._plan_doc:
            messagebox.showinfo(
                APP_TITLE, "Tracks changed since this plan was routed — "
                           "press Plan again.")
            return
        # One button, two jobs (2.2.7): with a plan pending this very
        # button fetches the plan (the card's old "Download plan" button
        # is gone); with no plan it is the classic day-one direct
        # download. A plan still being routed blocks with a word rather
        # than racing the planning thread.
        if self._plan_running:
            messagebox.showinfo(
                APP_TITLE, "A plan is being routed — wait for it to "
                           "finish; Download fetches it afterwards.")
            return
        if self._plan_doc:
            self.log_line("Plan pending — Download is fetching the plan.",
                          "info")
            self._confirm_plan()
            return
        try:
            urls = self.read_cfg()
        except OSError as exc:
            # A bad folder path (dead drive letter, illegal characters) used to
            # raise inside this Tk callback, where pythonw swallows the
            # traceback and the Download button just looks dead. Surface it.
            messagebox.showerror(APP_TITLE, f"Cannot use the download folder:\n{exc}")
            self.log_line(f"Folder error: {exc}", "err")
            return
        with_url = [p for p in self.cfg["playlists"] if p["url"]]
        playlists = [p for p in with_url if p.get("on", True)]
        if not urls and not playlists:
            if with_url:
                messagebox.showwarning(
                    APP_TITLE, "Every playlist is unticked — tick one to include "
                               "it in the download, or paste a song URL.")
            else:
                messagebox.showwarning(APP_TITLE,
                                       "Paste at least one song URL or a playlist URL.")
            return
        fmt = self.cfg["format"]
        # mp4 needs ffmpeg too: bestvideo+bestaudio only lands as one file
        # through ffmpeg's merge step.
        if fmt in ("mp3", "opus", "flac", "mp4") and not self.ffmpeg:
            messagebox.showerror(APP_TITLE, "ffmpeg is required for MP3/Opus/FLAC "
                                            "conversion and MP4 stream merging.")
            return

        if not self._resolve_zen_for_run("download not started"):
            return
        jobs, err = self._collect_jobs(urls, playlists)
        if err:
            return
        self.failed_urls = []
        self.retry_btn.configure(state="disabled", text="Retry failed")
        self._launch(jobs)

    def start_preview(self):
        """Dry run: the exact checks Download makes — per track, archive and
        on-disk match — but nothing is fetched, renamed or archived. Shows
        what WOULD download and what would be skipped before committing."""
        if self.worker and self.worker.is_alive():
            messagebox.showinfo(APP_TITLE, "A download or preview is already running.")
            return
        # 2.2.85: same staleness rule as Download - a stale plan must not
        # be previewed (or left pending behind a fresh review) without a
        # word; Plan re-routes first.
        if getattr(self, "_tracks_dirty", False) and self._plan_doc:
            messagebox.showinfo(
                APP_TITLE, "Tracks changed since this plan was routed — "
                           "press Plan again before Preview.")
            return
        try:
            urls = self.read_cfg()
        except OSError as exc:
            messagebox.showerror(APP_TITLE, f"Cannot use the download folder:\n{exc}")
            self.log_line(f"Folder error: {exc}", "err")
            return
        with_url = [p for p in self.cfg["playlists"] if p["url"]]
        playlists = [p for p in with_url if p.get("on", True)]
        if not urls and not playlists:
            if with_url:
                messagebox.showwarning(
                    APP_TITLE, "Every playlist is unticked — tick one to include "
                               "it in the preview, or paste a song URL.")
            else:
                messagebox.showwarning(APP_TITLE,
                                       "Paste at least one song URL or a playlist URL.")
            return
        if not self._resolve_zen_for_run("preview not started"):
            return
        # No ffmpeg gate: a preview never converts or merges anything.
        # create_dirs=False: a preview must not create folders either — a
        # missing folder simply means "nothing on disk" for the checks.
        jobs, err = self._collect_jobs(urls, playlists, create_dirs=False)
        if err:
            return
        self._launch_preview(jobs)

    def _collect_jobs(self, urls, playlists, create_dirs=True):
        """Build the (urls, opts) job list from the current config — the same
        options a real download would use, so Preview and Download agree
        track for track. Returns (jobs, None) on success or (None, error);
        playlist folders are created only when create_dirs is set."""
        jobs = []
        if urls:
            jobs.append((urls, build_options(self.cfg, self.ffmpeg)))
        if playlists:
            used_names = set()
            for p in playlists:
                # Blank/duplicate-name resolution + uniquification lives in
                # _playlist_folder_name — the router plan uses the same helper
                # so plan and download always agree on folder and archive.
                name, sub = self._playlist_folder_name(p, used_names)
                if not self.cfg.get("bp_subfolder", True):
                    # Flat mode (router policy): every playlist shares the
                    # main folder and its single archive.txt.
                    sub = self.cfg["folder"]
                if create_dirs:
                    try:
                        os.makedirs(sub, exist_ok=True)
                    except OSError as exc:
                        messagebox.showerror(APP_TITLE, f"Cannot create the playlist folder:\n{sub}\n{exc}")
                        self.log_line(f"Playlist folder error: {exc}", "err")
                        return None, exc
                popts = build_options(self.cfg, self.ffmpeg)
                popts["outtmpl"] = os.path.join(sub, FILENAME_TEMPLATE)
                if self.cfg.get("skip_seen", True):
                    # The archive lives inside the playlist's own music folder:
                    # one archive.txt per folder, holding that folder's whole
                    # download history (the old tool's per-folder archives were
                    # merged into these on 2026-12-18). It travels with the
                    # music, survives playlist renames, and two playlists can
                    # never share one archive file by name collision again.
                    popts["archive_path"] = os.path.join(sub, "archive.txt")
                jobs.append(([p["url"]], popts))
                self.log_line(f"Playlist “{os.path.basename(sub)}” will be saved in: {sub}", "info")
        return jobs, None

    def _preview_worker(self, jobs):
        d = Downloader(self.q.put, self.cancel, None)
        # Per-song opt-outs from the last preview review suppress their
        # cleaning arrows here too, so the log matches what Download does.
        d.no_clean_titles = set(getattr(self, "_no_clean_titles", set()))
        result = "done"
        tracks = []
        for urls, opts in jobs:
            res = d.preview(urls, opts) or {}
            tracks.extend(res.get("tracks", []))
            if self.cancel.is_set():
                result = "cancelled"
                break
        self.q.put(("preview_done", (result, tracks)))

    def _launch_preview(self, jobs):
        self.cancel.clear()
        self.bar["value"] = 0
        self.start_btn.configure(state="disabled")
        self.clean_btn.configure(state="disabled")
        self.cancel_btn.configure(state="normal")
        self.pause_btn.configure(state="disabled")
        self.bar.set_text("Previewing — nothing is downloaded…")
        self.log_line("PREVIEW (dry run): checking what a Download would do — "
                      "nothing will be fetched, renamed or archived.", "ok")
        self.worker = threading.Thread(target=self._preview_worker,
                                       args=(jobs,), daemon=True)
        self.worker.start()

    # ---------- per-song no-clean opt-out (preview review) ---------- #
    def _plan_review(self, tracks):
        """2.2.84: the preview review lives inside the plan window - the
        table, its x bar and the compare strip step aside while it is open
        and come back on Done. Green "✓ clean" rows show the exact before →
        after — the struck-through red is exactly what gets removed, and the
        arrow shows the result. Amber "? asks" rows have an ambiguous word
        the "which word?" popup settles at download. Grey "as-is" rows have
        no promo tags or censored words, so they download exactly as they
        are — nothing is missing. Untick a row to opt that song out of every
        cleaning pass; the choice is saved for the next Download and
        Preview."""
        # Shared dark language, matching the fixer's preview rows.
        ROW_BG = "#111318"
        DEL_FG, DEL_BG = "#ffb4ae", "#55393d"
        INS_FG, INS_BG = "#8fe0b6", "#2e453f"
        AMBER, GRAY, NOTE = "#e3b341", "#6b6e77", "#8b8e97"
        CHIP_ON = {"clean": ("✓ clean", OK, "#2a3737"),
                   "asks": ("? asks", AMBER, "#3c3830")}
        CHIP_OFF = ("as-is", "#aeb3bd", "#2d3037")

        # a review left open (re-preview while one is up) restores first
        self._plan_review_restore()

        # Freeze the plan frame at its current height so the review fills
        # the whole frame instead of collapsing it to the review's natural
        # height (which left a dead band under the pane). 2.2.86: pack
        # first, freeze second - a review opened before any plan (Preview
        # first) found the frame never packed, winfo_height() read 1, and
        # the freeze nailed the frame to a 1 px sliver: the review hid
        # inside it, and every plan table rendered afterwards packed into
        # the same sliver.
        if not self.plan_frame.winfo_manager():
            # 2.3.10: after=self.bar - the render pack's anchor moved
            # with it (plan_frame packs above the HUD bar now).
            self.plan_frame.pack(fill="both", expand=False,
                                 after=self.bar, **self._plan_pad)
            self.plan_frame.update_idletasks()
        self._plan_review_h = self.plan_frame.winfo_height()

        self.start_btn.configure(state="disabled")

        base_font = tkfont.Font(family="Segoe UI", size=10)
        del_font = tkfont.Font(family="Segoe UI", size=10, overstrike=True)
        chip_font = tkfont.Font(family="Segoe UI", size=9, weight="bold")
        note_font = tkfont.Font(family="Segoe UI", size=9)

        rv = self._plan_review_frame = tk.Frame(self.plan_frame, bg=CARD)
        # Variant 4: the table, its x bar and the compare strip step aside;
        # the review takes the whole plan frame until Done.
        self.plan_frame.pack_propagate(False)
        self.plan_frame.configure(height=self._plan_review_h)
        self.plan_tv.pack_forget()
        self._xbar_pad.pack_forget()
        self._cmp_wrap.pack_forget()
        rv.pack(side="top", fill="both", expand=True)

        head = tk.Frame(rv, bg=CARD)
        head.pack(fill="x", padx=(2, 2), pady=(2, 4))
        ttk.Label(head,
                  text="Preview review — songs to clean · Done brings the "
                       "table and cards back",
                  foreground=FG_GHOST).pack(side="left")
        done_btn = ttk.Button(head, text="Done", style="Accent.TButton",
                              command=self._plan_review_done)
        done_btn.pack(side="right")
        pill_clean = tk.Label(head, text="✓ 0 will be cleaned", bg="#2a3737",
                              fg=OK, font=chip_font, padx=10, pady=2)
        pill_asks = tk.Label(head, text="? 0 ask at download", bg="#3c3830",
                             fg=AMBER, font=chip_font, padx=10, pady=2)
        pill_asis = tk.Label(head, text="— 0 as-is", bg="#2d3037",
                             fg="#aeb3bd", font=chip_font, padx=10, pady=2)
        for p in (pill_asis, pill_asks, pill_clean):
            p.pack(side="right", padx=(0, 6))

        body = tk.Frame(rv, bg=BG)
        body.pack(fill="both", expand=True, padx=(2, 2), pady=(0, 4))
        outer, inner, wheel = self._add_dark_scrollframe(body)
        outer.pack(fill="both", expand=True)

        rows = []                      # (BooleanVar, title) - tickable rows
        self._plan_review_toggles = []  # per-row chip repaint callables
        tick_kinds = []                # (BooleanVar, chip_kind) - for the pills
        text_infos = []                # (Text widget, rendered string) to size
        n_asis_fixed = 0               # rows with nothing to clean (not tickable)
        excluded = getattr(self, "_no_clean_titles", set())
        seen = set()                   # same title twice = one row, one opt-out

        for t in tracks:
            title = t.get("title") or t.get("url") or "?"
            if title in seen:
                continue
            seen.add(title)
            final = t.get("uc") or t.get("cleaned") or title
            can_clean = bool(t.get("rename") or t.get("uc"))
            asks = bool(t.get("asks"))
            tickable = can_clean or asks

            row = tk.Frame(inner, bg=ROW_BG)
            row.pack(fill="x", pady=(0, 2))

            # left control: a checkbox when tickable, a dash when not
            if tickable:
                var = tk.BooleanVar(value=title not in excluded)
                chk = tk.Checkbutton(row, variable=var, bg=ROW_BG, fg=FG,
                                     activebackground=ROW_BG,
                                     activeforeground=FG, selectcolor=CARD,
                                     bd=0, highlightthickness=0)
                chk.pack(side="left", anchor="n", padx=(6, 0), pady=(5, 0))
                rows.append((var, title))
            else:
                var = None
                n_asis_fixed += 1
                tk.Label(row, text="—", bg=ROW_BG, fg=GRAY, font=base_font,
                         width=2).pack(side="left", padx=(6, 0), pady=(4, 0))

            # status chip - what will happen *right now*. An opted-out
            # (unticked) row already shows "as-is", so nothing promises a
            # change that won't be applied until the row is ticked again.
            if can_clean:
                chip_kind = "clean"
            elif asks:
                chip_kind = "asks"
            else:
                chip_kind = None
            if tickable and (title not in excluded):
                chip_txt, chip_fg, chip_bg = CHIP_ON[chip_kind]
            else:
                chip_txt, chip_fg, chip_bg = CHIP_OFF
            chip = tk.Label(row, text=chip_txt, bg=chip_bg, fg=chip_fg,
                            font=chip_font, width=9, anchor="center",
                            padx=6, pady=1)
            chip.pack(side="left", padx=(8, 8), pady=(3, 0))
            if tickable:
                tick_kinds.append((var, chip_kind))

            # body: the title itself, plus a one-line reason
            body_r = tk.Frame(row, bg=ROW_BG)
            body_r.pack(side="left", fill="x", expand=True, padx=(0, 10))

            if can_clean:
                # before -> after, styled like the fixer's diff cells.
                bseg, aseg = _title_diff_segments(title, final)
                txt = tk.Text(body_r, bg=ROW_BG, wrap="word", relief="flat",
                              bd=0, highlightthickness=0, height=1,
                              font=base_font, cursor="arrow", padx=0, pady=0,
                              spacing1=0, spacing2=0, spacing3=0)
                txt.pack(anchor="w", fill="x")
                txt.tag_configure("eq", foreground=FG)
                txt.tag_configure("arr", foreground=ACCENT)
                txt.tag_configure("del", foreground=DEL_FG, background=DEL_BG,
                                  font=del_font)
                txt.tag_configure("ins", foreground=INS_FG, background=INS_BG)
                for s, kind in bseg:
                    txt.insert("end", s, kind)
                txt.insert("end", "  →  ", "arr")
                for s, kind in aseg:
                    txt.insert("end", s, kind)
                # read-only preview: no caret, no typing, still scrollable
                txt.bind("<Button-1>", lambda e: "break")
                txt.bind("<Key>", lambda e: "break")
                txt.bind("<MouseWheel>", wheel, add="+")
                rendered = ("".join(s for s, _k in bseg) + "  →  "
                            + "".join(s for s, _k in aseg))
                text_infos.append((txt, rendered))
                note_txt = " · ".join(
                    lab for lab, on in (
                        ("free-dl markers removed", t.get("rename")),
                        ("censored word repaired", t.get("uc"))) if on)
            else:
                lbl = tk.Label(body_r, text=title, bg=ROW_BG,
                               fg=FG if asks else FG_DIM, anchor="w",
                               justify="left", wraplength=940, font=base_font)
                lbl.pack(anchor="w", fill="x")
                lbl.bind("<MouseWheel>", wheel, add="+")
                if asks:
                    note_txt = ("ambiguous word — the “which word?” popup asks "
                                "at download; “leave as is” keeps it")
                else:
                    note_txt = ("no promo tags or censored words — downloads "
                                "exactly as-is")
            note = tk.Label(body_r, text=note_txt, bg=ROW_BG, fg=NOTE,
                            anchor="w", justify="left", wraplength=940,
                            font=note_font)
            note.pack(anchor="w", fill="x", pady=(1, 0))
            note.bind("<MouseWheel>", wheel, add="+")

            # opt-out: unticking repaints the chip back to "as-is"
            if tickable:
                def make_toggle(v=var, c=chip, kind=chip_kind):
                    def toggle():
                        if v.get():
                            ct, cf, cb = CHIP_ON[kind]
                        else:
                            ct, cf, cb = CHIP_OFF
                        c.configure(text=ct, fg=cf, bg=cb)
                        refresh_counts()
                        refresh_pills()
                    self._plan_review_toggles.append(toggle)
                    return toggle
                chk.configure(command=make_toggle())

        self._plan_review_rows = rows

        # summary pills - always present, recounted live as rows are ticked
        def refresh_pills():
            n_c = sum(1 for v, k in tick_kinds if v.get() and k == "clean")
            n_a = sum(1 for v, k in tick_kinds if v.get() and k == "asks")
            n_s = n_asis_fixed + sum(1 for v, _k in tick_kinds if not v.get())
            pill_clean.configure(text=f"✓ {n_c} will be cleaned")
            pill_asks.configure(text=f"? {n_a} ask at download")
            pill_asis.configure(text=f"— {n_s} as-is")
            # 2.3.1: the bar's ready line quotes the same tally after Done.
            self._plan_review_counts = (n_c, n_a, n_s)

        def refresh_counts():
            n = sum(1 for v, _t in rows if v.get())
            done_btn.configure(text=f"Done — clean the {n} ticked song(s)")

        # size each rich-text row to its real wrapped height
        for txt, _r in text_infos:
            txt.configure(height=12)
        for _ in range(4):
            rv.update_idletasks()
        ls = base_font.metrics("linespace")
        for txt, rendered in text_infos:
            n = None
            try:
                bbox = txt.bbox("end-1c")
                if bbox:
                    n = max(1, -(-int(bbox[1] + bbox[3]) // ls))
            except tk.TclError:
                n = None
            if not n:
                w = txt.winfo_width()
                if w <= 1:
                    w = 900
                n = _wrap_lines(rendered, base_font, w * 0.97)
            txt.configure(height=n)
        rv.update_idletasks()
        refresh_counts()
        refresh_pills()

    def _plan_review_restore(self):
        """2.2.84: drop the review frame and repack the table stack in the
        builder's order - strip bottom, x bar after it, table left - then
        re-align the rows."""
        rv = getattr(self, "_plan_review_frame", None)
        if rv is not None:
            try:
                rv.destroy()
            except tk.TclError:
                pass
            self._plan_review_frame = None
        self.plan_frame.pack_propagate(True)
        self._cmp_wrap.pack(side="bottom", fill="x")
        self._xbar_pad.pack(side="bottom", fill="x", after=self._cmp_wrap)
        self.plan_tv.pack(side="left", fill="x", expand=True)
        self._align_plan_rows()

    def _plan_review_done(self):
        """2.2.84: Done saves the ticks exactly like the old popup's close:
        unticked titles join the opt-out set that Download and Preview
        honour until the next review, then the table stack comes back."""
        excluded = {title for var, title in
                    getattr(self, "_plan_review_rows", []) if not var.get()}
        self._no_clean_titles = excluded
        self._plan_review_rows = []
        if excluded:
            shown = ", ".join(sorted(excluded)[:4])
            more = f" +{len(excluded) - 4} more" if len(excluded) > 4 else ""
            self.log_line(f"Opted out — {len(excluded)} song(s) will download WITHOUT "
                          f"any cleaning: {shown}{more}.", "info")
        else:
            self.log_line("All ticked songs will be cleaned — no opt-outs saved.", "info")
        self._plan_review_restore()
        self.start_btn.configure(state="normal")
        self._source_btn_paint()
        # 2.3.1: the bar carries the merged plan+review summary.
        self.bar.set_text(self._plan_bar_ready())

    def _worker(self, jobs, bp_jobs=None):
        d = Downloader(self.q.put, self.cancel, self.pause)
        # Songs unticked in the preview review skip every cleaning pass.
        d.no_clean_titles = set(getattr(self, "_no_clean_titles", set()))
        result = "done"
        for urls, opts in jobs:
            result = d.run(urls, opts)
            if result != "done":
                break
        bp_failed = []
        if bp_jobs and result != "cancelled":
            # Beatport phase: one thread for both lanes (the engines share a
            # global throttle with no lock), SC failures stay retryable
            # alongside the Beatport ones.
            bp_failed = self._bp_worker(bp_jobs)
        if result == "done":
            rb_on = bool((self.cfg.get("rekordbox_sync") or {}).get("auto_apply"))
            if rb_on and getattr(d, "_asks_emitted", 0):
                # Ambiguous censored words are still pending in the "which
                # word?" popups. Hold the sync so nothing renames a file after
                # rekordbox has indexed it; _unc_ask_close resumes it.
                self._rb_pending_sync = list(jobs)
                self.q.put(("log", "Rekordbox sync paused — settle the “which word?” popup(s) first; it continues automatically."))
            else:
                self._rekordbox_sync_after_download(jobs)
        self.q.put(("failed", list(d.failed) + bp_failed))
        self.q.put(("finished", result))

    def _rb_close_ask(self, jobs):
        """Dark themed yes/no popup for the rekordbox-close prompt — the same
        look as the other popups (dark body, centred over the main window,
        dark caption strip via _stick_over_root) instead of the native white
        messagebox, which cannot be themed."""
        win = tk.Toplevel(self.root)
        win.title("Close rekordbox?")
        win.configure(bg=BG)
        win.transient(self.root)
        win.resizable(False, False)

        def skip():
            win.destroy()
            self.log_line("rekordbox sync skipped — rekordbox was left open.",
                          "skip")

        win.protocol("WM_DELETE_WINDOW", skip)   # X behaves like No

        tk.Label(win, text="rekordbox is still running.", bg=BG, fg=FG,
                 anchor="w", font=("Segoe UI", 10, "bold")).pack(
                     fill="x", padx=16, pady=(14, 4))
        tk.Label(win, text="Close it now so the playlists can sync?\n"
                           "(No = skip the rekordbox sync for this run.)",
                 bg=BG, fg=FG_DIM, anchor="w", justify="left").pack(
                     fill="x", padx=16)

        def yes():
            win.destroy()
            self.log_line("Closing rekordbox so the playlists can sync…", "info")
            threading.Thread(target=self._close_rekordbox_and_sync,
                             args=(jobs,), daemon=True).start()

        btns = tk.Frame(win, bg=BG)
        btns.pack(anchor="e", padx=16, pady=(14, 12))
        ttk.Button(btns, text="Yes", style="Accent.TButton",
                   command=yes).pack(side="left")
        ttk.Button(btns, text="No", command=skip).pack(side="left", padx=(8, 0))

        # Same placement + dark caption as every other popup.
        self._stick_over_root(win)
        win.lift()
        try:
            win.focus_force()
        except tk.TclError:
            pass

    def _close_rekordbox_and_sync(self, jobs):
        """Background side of the close prompt: shut rekordbox down off the UI
        thread (a slow shutdown would otherwise freeze the window for seconds),
        then retry the sync once on the same thread."""
        try:
            import rekordbox_sync
        except Exception as exc:                                        # noqa: BLE001
            self.q.put(("error", f"rekordbox sync: module unavailable ({exc})"))
            return
        if rekordbox_sync.close_rekordbox(lambda m: self.q.put(("log", m))):
            self._rekordbox_sync_after_download(jobs, True)
        else:
            self.q.put(("log", "rekordbox sync skipped — rekordbox could not "
                               "be closed."))

    def _rekordbox_sync_after_download(self, jobs, _reask=False):
        """Opt-in rekordbox sync (OFF by default via config key
        rekordbox_sync.auto_apply). Never breaks the download: every failure
        is logged and swallowed. The module itself enforces the hard gates
        (rekordbox closed, fresh backup, transaction, rollback on failure).
        Before asking, a read-only snapshot check (missing_from_playlist)
        settles whether there is anything to sync at all — when every track
        is already in the playlist the prompt is skipped entirely and
        rekordbox stays open. When rekordbox.exe is still running and the
        check says something is missing, the question goes to the main
        thread via the queue; _reask marks the single retry after the user
        chose to close it, so the prompt can never loop."""
        cfg_sync = self.cfg.get("rekordbox_sync") or {}
        if not cfg_sync.get("auto_apply"):
            return
        try:
            import rekordbox_sync
        except Exception as exc:
            self.q.put(("error", f"rekordbox sync: module unavailable ({exc})"))
            return
        # Per-job (playlist name, folder, files) plan — shared by both
        # branches. The glob is non-recursive on purpose: every AUDIO_EXT
        # at the folder top only, so a redo _replaced\ subfolder is never
        # re-synced (§5).
        plan = []
        for urls, opts in jobs:
            folder = os.path.dirname(str(opts.get("outtmpl", "")))
            name = os.path.basename(folder)
            if not name or not os.path.isdir(folder):
                continue
            files = []
            for ext in sorted(AUDIO_EXTS):
                files.extend(glob.glob(os.path.join(folder, "*" + ext)))
            files = sorted(set(files))
            if files:
                plan.append((name, folder, files))
        running = rekordbox_sync.rekordbox_processes()
        if running and "rekordbox.exe" in running:
            if _reask:
                self.q.put(("error", "rekordbox sync: rekordbox.exe is still "
                                     "running — sync skipped."))
                return
            if not plan:
                self.q.put(("log", "rekordbox sync: no audio files to sync — "
                                   "rekordbox stays open."))
                return
            # Read-only pre-check on a snapshot copy: when every track is
            # already in its playlist there is nothing to write, so the close
            # prompt (and the close itself) is skipped entirely. Any unknown
            # or missing result falls back to asking — the safe direction is
            # never to skip when unsure.
            parent = cfg_sync.get("parent_folder", "")
            all_present = True
            for name, _folder, files in plan:
                miss = rekordbox_sync.missing_from_playlist(
                    files, playlist_name=name, parent_folder=parent,
                    log=lambda m: self.q.put(("log", m)))
                if miss is None or miss:
                    all_present = False
                    break
            if all_present:
                for name, _folder, _files in plan:
                    self.q.put(("log", f"rekordbox: every track is already in "
                                       f"playlist “{name}” — nothing to sync; "
                                       f"rekordbox stays open."))
                return
            self.q.put(("rb_close_ask", jobs))
            return
        for name, folder, files in plan:
            self.q.put(("log", f"rekordbox sync: planning for playlist “{name}” "
                               f"({len(files)} file(s))…"))
            try:
                rekordbox_sync.sync(
                    files, playlist_name=name,
                    parent_folder=cfg_sync.get("parent_folder", ""),
                    apply=bool(cfg_sync.get("auto_apply")),
                    log=lambda m: self.q.put(("log", m)))
            except Exception as exc:
                self.q.put(("error", f"rekordbox sync failed for “{name}”: {exc}"))
        # Redo cleanup (§5): folders whose old files the worker moved into
        # _replaced\ still carry rekordbox membership on the pre-move
        # paths. prune_replaced unassigns them (content row deleted when no
        # other playlist references it) with the module's own gates and
        # backup. The pending paths are popped per folder, so each
        # folder's cleanup runs exactly once.
        for name, folder, _files in plan:
            olds = self._redo_replaced.pop(folder, None)
            if not olds:
                continue
            try:
                rep = rekordbox_sync.prune_replaced(
                    olds, playlist_name=name,
                    apply=bool(cfg_sync.get("auto_apply")),
                    log=lambda m: self.q.put(("log", m)))
            except Exception as exc:
                self.q.put(("error", f"rekordbox prune failed for “{name}”: {exc}"))
                continue
            if rep.get("ok"):
                n = len(rep.get("removed") or [])
                self.q.put(("log", "rekordbox prune “%s”: %s old entr%s "
                                   "unassigned (%s)" % (
                                       name, n,
                                       "" if n == 1 else "ies",
                                       "applied" if rep.get("applied")
                                       else "dry-run")))
            else:
                self.q.put(("error", "rekordbox prune “%s” incomplete — see "
                                     "the log above (%d path(s) were never "
                                     "in the library)" % (
                                         name, len(rep.get("missing") or []))))

    def _save_rb_sync(self):
        d = self.cfg.setdefault("rekordbox_sync", {})
        d["auto_apply"] = bool(self.rb_apply_var.get())
        d["parent_folder"] = self.rb_folder_var.get().strip()
        self.save_cfg()

    def _rb_browse_folders(self):
        """Pick an existing top-level rekordbox playlist folder instead of
        typing its name. Read-only: one SELECT of folder names from the live
        master.db (Attribute=1, ParentID='root'); nothing is written, so it
        is safe even while rekordbox is open."""
        try:
            import rekordbox_sync as rbs
        except Exception as exc:
            messagebox.showerror("Rekordbox sync",
                                 f"rekordbox sync module unavailable ({exc}).")
            return
        if not os.path.exists(rbs.LIVE_DB):
            messagebox.showerror("Rekordbox sync",
                                 "rekordbox database not found — is rekordbox "
                                 "installed on this machine?")
            return
        con = None
        err = None
        names = []
        try:
            con = rbs.open_db(rbs.LIVE_DB, rbs.load_password())
            names = [r[0] for r in con.execute(
                "SELECT Name FROM djmdPlaylist WHERE Attribute=1 "
                "AND ParentID='root' ORDER BY Name COLLATE NOCASE").fetchall()]
        except Exception as exc:
            err = str(exc)
        finally:
            if con is not None:
                try:
                    con.close()
                except Exception:
                    pass
        if err:
            messagebox.showerror(
                "Rekordbox sync",
                f"Could not read rekordbox's playlist folders ({err}).\n"
                "You can still type the folder name.")
            return
        if not names:
            messagebox.showinfo(
                "Rekordbox sync",
                "No top-level playlist folders exist in rekordbox yet.\n"
                "Type a name — the folder is created on the next sync.")
            return
        cur = self.rb_folder_var.get().strip()
        # Same popup logic as the other dialogs (e.g. _clean_choose_target):
        # dark bg, transient, no size-only geometry — that is what sent the
        # window to the screen corner — and let the contents size the window.
        win = tk.Toplevel(self.root)
        win.title("Playlist folder")
        win.configure(bg=BG)
        win.transient(self.root)
        win.resizable(False, False)
        win.protocol("WM_DELETE_WINDOW", win.destroy)
        tk.Label(win, text="Existing playlist folders in rekordbox:",
                 bg=BG, fg=FG_DIM, anchor="w").pack(fill="x", padx=14, pady=(12, 6))
        # tk.Listbox has no -activebackground/-activeforeground (those belong
        # to Button/Checkbutton); passing them raised TclError, which left
        # this half-built dialog stranded in the screen corner.
        lbx = tk.Listbox(win, height=8, width=30, exportselection=False,
                         bg=CARD, fg=FG, relief="flat", borderwidth=0,
                         highlightthickness=1, highlightbackground=CARD_BORDER,
                         highlightcolor=ACCENT, selectbackground=ACCENT,
                         selectforeground="#ffffff")
        lbx.pack(fill="x", padx=14)
        for n in names:
            lbx.insert("end", n)
        sel = names.index(cur) if cur in names else 0
        lbx.selection_set(sel)
        lbx.see(sel)

        def use(_e=None):
            s = lbx.curselection()
            if s:
                # the rb_folder_var trace saves the config automatically
                self.rb_folder_var.set(names[s[0]])
            win.destroy()

        ttk.Button(win, text="Use folder", command=use).pack(pady=(10, 12))
        lbx.bind("<Double-Button-1>", use)
        lbx.bind("<Return>", use)
        lbx.focus_set()
        # Same placement + dark caption as the other popups: centred over the
        # main window, follows it, title bar painted in the app scheme.
        self._stick_over_root(win)



    def _rb_tip_text(self):
        return (
            "Rekordbox Sync\n"
            "When on: the playlist is added to your rekordbox library "
            "right after the download — only while rekordbox is closed, and "
            "only after a fresh backup of the library is made. Any problem "
            "rolls back automatically. When off: downloads never touch "
            "rekordbox at all.")

    # ------------------------------------------------------------ hover tips --
    # Lifted from Rekordbox Library Fixer (fixer_app.py _bind_clean_tip /
    # _clean_tip_*): hover card appears after 350 ms, a re-hover within 3 s of
    # the last hide shows at once, hides on mouse-leave or click. Purely
    # informational; same dark look as the fixer's card.
    _TIP_FONT = ("Segoe UI", -12)   # px size: float pt sizes fail on this Tk

    # Hover explanations for the compare strip's verdict chips: the chips
    # are bp_match.gate's reason segments ("credit full; same recording;
    # remix not_asked; ..."), so the prefix picks the text; an unknown
    # token simply carries no tip.
    _CHIP_TIPS = (
        ("credit full", "Credit gate: the SoundCloud publisher credit line "
         "(the real artists) appears in full in the Beatport candidate's "
         "title or channel - not just half its tokens. partial = half the "
         "tokens sit in it, unknown = the credit names nothing on the "
         "candidate."),
        ("credit partial", "Credit gate: only part of the SoundCloud credit "
         "line appears in the Beatport candidate - half or more of its "
         "tokens sit in the title or channel, but not the whole credit."),
        ("credit unknown", "Credit gate: neither the candidate's title nor "
         "its channel names the SoundCloud credit line - the artists could "
         "not be confirmed on the Beatport side."),
        ("same recording", "Identity gate: the normalised titles of the "
         "SoundCloud upload and the Beatport candidate match exactly - the "
         "same recording, not merely a similar title."),
        ("title not identical", "Identity gate: the normalised titles "
         "differ - a close variant, not a proven same-recording match."),
        ("remix edit mismatch", "Remix gate: the SoundCloud title names one "
         "edit and the Beatport row names a different one - a different "
         "recording, not a close variant; the names ride along in the "
         "reason text."),
        ("remix not_asked", "Remix gate: the SoundCloud side asks for no "
         "edit or remix, so there is nothing to mismatch - the Beatport "
         "candidate may carry a version (e.g. Extended Mix) without "
         "conflict."),
        ("remix same", "Remix gate: both sides name the same edit or remix "
         "family."),
        ("remix bare", "Remix gate: the SoundCloud side asks for an edit or "
         "remix, but the Beatport candidate carries a bare title - nothing "
         "to compare against."),
        ("remix conflict", "Remix gate: the two sides name DIFFERENT edits "
         "or remixes - a different recording, not a close variant."),
        ("duration ok", "Duration gate: the Beatport and SoundCloud lengths "
         "are within 10 s - the right edit."),
        ("duration near", "Duration gate: the lengths differ by up to 45 s "
         "- a plausible variant, but not proven identical."),
        ("duration off", "Duration gate: the lengths differ beyond 45 s - "
         "teaser, liveset or wrong edit; the exact gap is the Δdur number "
         "in the line above."),
        ("duration unknown", "Duration gate: one side carries no duration, "
         "so the lengths cannot be compared."),
        ("year ok", "Year gate: the release years named on the SoundCloud "
         "title also sit on the Beatport candidate."),
        ("year mismatch", "Year gate: the release years differ between the "
         "two sides - this caps the tier at WEAK."),
        ("year unknown", "Year gate: no release year on one side, so the "
         "years cannot be compared."),
        ("isrc match", "ISRC gate: both sides expose the same ISRC - the "
         "same catalogue recording."),
        ("isrc diff", "ISRC gate: both sides expose ISRCs and they differ - "
         "different catalogue records."),
        ("isrc unknown", "ISRC gate: at least one side exposes no ISRC, so "
         "the recordings cannot be matched by catalogue number."),
    )

    def _chip_tip(self, seg):
        low = seg.lower()
        for pre, txt in self._CHIP_TIPS:
            if low.startswith(pre):
                return txt
        return None

    def _bind_tip(self, widget, text):
        widget.bind("<Enter>",
                    lambda e, w=widget, t=text: self._tip_schedule(w, t), add="+")
        widget.bind("<Leave>", lambda e: self._tip_hide(), add="+")
        widget.bind("<Button-1>", lambda e: self._tip_hide(), add="+")

    def _tip_schedule(self, widget, text):
        if callable(text):
            text = text()          # live text: evaluated at hover time
        self._tip_cancel()
        if time.time() - getattr(self, "_tip_last_hide", 0.0) < 3.0:
            self._tip_show(widget, text)
        else:
            self._tip_job = self.root.after(350, lambda: self._tip_show(widget, text))

    def _tip_cancel(self):
        job = getattr(self, "_tip_job", None)
        if job is not None:
            self.root.after_cancel(job)
            self._tip_job = None

    def _tip_hide(self):
        self._tip_cancel()
        win = getattr(self, "_tip_win", None)
        if win is not None:
            win.destroy()
            self._tip_win = None
            self._tip_last_hide = time.time()

    def _tip_show(self, widget, text):
        self._tip_cancel()
        if getattr(self, "_tip_win", None) is not None:
            return
        tip = tk.Toplevel(self.root)
        tip.overrideredirect(True)
        # stay above other apps' windows (same reason as the fixer)
        tip.attributes("-topmost", True)
        tip.configure(bg="#25272e", highlightthickness=1,
                      highlightbackground="#4a4d57", highlightcolor="#4a4d57")
        # Size the bubble to its content. The old fixed width=80 chars left
        # a short tip floating in a wide empty box, and a one-line tip had
        # no "\n" to partition on, so its whole text landed in the bold
        # title branch with two blank lines under it (the tall, half-empty
        # bubble over the PRO demo row).
        PADX, PADY, CAP = 13, 11, 520
        ft_title = tkfont.Font(family="Segoe UI", size=-13, weight="bold")
        ft_body = tkfont.Font(family="Segoe UI", size=-12)

        def _wrap(par, font):
            out, cur = [], ""
            for w in par.split():
                t = (cur + " " + w).strip()
                if not cur or font.measure(t) <= CAP:
                    cur = t
                else:
                    out.append(cur)
                    cur = w
            if cur:                      # not "" — an empty paragraph wraps
                out.append(cur)          # to nothing, not to one blank line
            return out

        title, sep, body = text.partition("\n")
        if not sep:
            title, body = "", text          # one line: body, not a title
        lines = [(ft_title, ln) for ln in _wrap(title, ft_title)]
        if lines:
            lines.append((ft_body, ""))     # the blank line after the title
        lines += [(ft_body, ln) for ln in _wrap(body, ft_body)]
        if not lines:
            lines = [(ft_body, "")]          # empty text: one blank line
        txt = tk.Text(tip, width=1, height=1, wrap="word", relief="flat",
                      borderwidth=0, highlightthickness=0, cursor="arrow",
                      bg="#25272e", fg="#c9ccd4", padx=PADX, pady=PADY,
                      spacing1=0, spacing3=1)
        txt.pack(fill="both", expand=True)
        txt.tag_configure("t", foreground="#e8e9ec",
                          font=("Segoe UI", -13, "bold"))
        txt.tag_configure("b", foreground="#c9ccd4", font=self._TIP_FONT)
        for font, ln in lines:
            txt.insert("end", ln + "\n", "t" if font is ft_title else "b")
        px = max(font.measure(ln) for font, ln in lines) + 2 * PADX + 2
        py = (sum(font.metrics("linespace") for font, ln in lines)
              + len(lines) + 2 * PADY + 2)
        x = widget.winfo_rootx()
        y = widget.winfo_rooty() + widget.winfo_height() + 6
        sw = self.root.winfo_screenwidth()
        sh = self.root.winfo_screenheight()
        if x + px > sw - 8:
            x = max(8, sw - 8 - px)
        if y + py > sh - 8:
            y = widget.winfo_rooty() - py - 6        # flip above the widget
            if y < 8:
                y = max(8, sh - 8 - py)
        tip.wm_geometry("%dx%d+%d+%d" % (px, py, x, y))
        tip.lift()
        self._tip_win = tip

    def _launch(self, jobs, bp_jobs=None):
        self.cancel.clear()
        self.pause.clear()
        self.bar["value"] = 0
        self.start_btn.configure(state="disabled")
        self.clean_btn.configure(state="disabled")
        self.cancel_btn.configure(state="normal")
        self.pause_btn.configure(state="normal", text="Pause")
        self.bar.set_text("Downloading…")
        self.log_line(f"Saving to: {self.cfg['folder']}   format: {self.cfg['format']}", "info")
        self.worker = threading.Thread(target=self._worker,
                                       args=(jobs, bp_jobs), daemon=True)
        self.worker.start()

    def retry_failed(self):
        """Re-run the tracks that failed in the last run. F5 (idea #6): the
        failed subset is re-routed through the router FIRST — the quota may
        have reset overnight, WAIT rows can now commit, and SC failures get a
        fresh Beatport-first look (cached searches keep the BP side cheap) —
        degrading to verbatim replay (same rows/opts) when re-planning itself
        fails. Beatport failures carry their planned rows instead of ydl
        opts, so they re-enter the Beatport worker, not the SC one."""
        if self.worker and self.worker.is_alive():
            messagebox.showinfo(APP_TITLE, "A download is already running.")
            return
        if not self.failed_urls:
            return
        fmt = self.cfg["format"]
        if fmt in ("mp3", "opus", "flac", "mp4") and not self.ffmpeg:
            messagebox.showerror(APP_TITLE, "ffmpeg is required for MP3/Opus/FLAC "
                                            "conversion and MP4 stream merging.")
            return
        bp_items = [i for i in self.failed_urls if i.get("bp")]
        sc_items = [i for i in self.failed_urls if not i.get("bp")]
        n_bp = sum(len(i.get("rows") or []) for i in bp_items)
        self.failed_urls = []
        self.retry_btn.configure(state="disabled", text="Retry failed")
        self.bar.set_text("Re-routing…")
        self.log_line("Retrying %d SoundCloud + %d Beatport failed track(s) — "
                      "re-routing through the router…" % (len(sc_items), n_bp),
                      "info")
        threading.Thread(target=self._retry_worker, args=(bp_items, sc_items),
                         daemon=True).start()

    def _retry_worker(self, bp_items, sc_items):
        """Re-route the failed subset through the router (F5) and post
        retry_done for the main thread to launch. Pending-WEAK rows are
        auto-accepted — the retry IS the confirm moment (idea #6: SC-failed /
        weak items retry Beatport-first once the quota resets). Any re-plan
        failure degrades to verbatim replay, so a retry is never worse than
        the old replay. Tk-safe: workers only touch queue/cfg/files."""
        policy = {}
        try:
            policy = self._router_policy_cfg()

            def log(m):
                self.q.put(("log", m))

            # Entries: BP failures keep their planned rows (the router entry
            # rides on each row); SC failures re-extract flat from the URL.
            entries, seen = [], set()
            for item in bp_items:
                for r in item.get("rows") or []:
                    ent = r.get("entry") or {}
                    u = ent.get("url")
                    if u and u not in seen:
                        seen.add(u)
                        entries.append(ent)
            for item in sc_items:
                u = item.get("url")
                if not u or u in seen:
                    continue
                opts = item.get("opts") or {}
                sub = os.path.dirname(opts.get("outtmpl") or "") \
                    or self.cfg["folder"]
                arch = opts.get("archive_path")
                for e in self._extract_plan_entries(u):
                    ent = self._plan_entry_for(e, sub, arch, len(entries) + 1)
                    eu = ent.get("url")
                    if eu and eu not in seen:
                        seen.add(eu)
                        entries.append(ent)
            if not entries:
                raise ValueError("no entries recovered from the failed set")
            log("Re-routing %d failed track(s) through the router — %s, lane "
                "%s, quota flac=%d aac=%d used…" % (
                    len(entries), policy["source_mode"], policy["bp_lane"],
                    policy["quota_used"]["flac"], policy["quota_used"]["aac"]))
            clients = self._router_clients(log=log, lane=policy["bp_lane"])
            rows, meta = _sr.plan_rows(entries, policy, clients=clients,
                                       cache=self._bp_cache, log=log,
                                       workers=3)
            # Split exactly like _confirm_plan, minus the _plan_conf gate:
            # every pending-WEAK row arrives pre-accepted.
            sc_by_key = {}          # (sub, arch) → [sc urls], insertion-ordered
            bp_jobs = {}            # (sub, arch) → {"rows": [...], folder, arch}
            n_sc = n_bp = n_skip = n_wait = 0
            wait_days = set()
            for r in rows:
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
                if src.startswith("BP"):
                    key = (sub, arch)
                    job = bp_jobs.setdefault(key, {"rows": [], "folder": sub,
                                                   "arch": arch,
                                                   "lane": policy["bp_lane"]})
                    job["rows"].append(r)
                    if r.get("pending_confirm"):
                        log("Retry: pending-WEAK row %s accepted — Beatport."
                            % (ent.get("title") or ent.get("url") or "?"))
                    n_bp += 1
                    continue
                url = ent.get("url")
                if not url:
                    continue
                sc_by_key.setdefault((sub, arch), []).append(url)
                n_sc += 1
            # Local quota bookkeeping (same rule as _confirm_plan): the plan
            # counted the committed rows; accepted pendings add theirs.
            q = dict(meta.get("quota_used") or {"flac": 0, "aac": 0})
            q["day"] = time.strftime("%Y-%m-%d")
            for r in rows:
                if r.get("pending_confirm") \
                        and (r.get("source") or "").startswith("BP"):
                    qc = r.get("quota_cost") or {}
                    q["flac"] = int(q.get("flac", 0)) + int(qc.get("flac", 0))
                    q["aac"] = int(q.get("aac", 0)) + int(qc.get("aac", 0))
            self.cfg["bp_quota"] = q
            self.save_cfg()
            jobs = []
            for (sub, arch), sc_urls in sc_by_key.items():
                popts = build_options(self.cfg, self.ffmpeg)
                popts["outtmpl"] = os.path.join(sub, FILENAME_TEMPLATE)
                if arch:
                    popts["archive_path"] = arch
                jobs.append((sc_urls, popts))
            summary = ("Retry re-routed: %d Beatport + %d SoundCloud"
                       % (n_bp, n_sc)
                       + (", %d skipped" % n_skip if n_skip else "")
                       + (", %d waiting (day %s)" % (n_wait, sorted(wait_days))
                          if n_wait else ""))
            self.q.put(("retry_done", (jobs, list(bp_jobs.values()) or None,
                                       summary)))
        except Exception as exc:                              # noqa: BLE001
            # Re-planning itself failed (network, extraction) — degrade to the
            # old verbatim replay so a retry is never worse than before.
            self.q.put(("log", "Re-route failed (%s: %s) — replaying the "
                               "failed set verbatim." % (type(exc).__name__,
                                                         exc)))
            jobs = []
            bp_jobs = []
            for item in bp_items:
                bp_jobs.append({"rows": item.get("rows") or [],
                                "folder": item.get("folder") or self.cfg["folder"],
                                "arch": item.get("arch"),
                                # B11: the verbatim BP job needs its lane or
                                # _bp_worker falls back to var_lane.get() on
                                # the worker thread (B7 all over again).
                                "lane": (policy or {}).get("bp_lane")
                                        or "auto"})
            for item in sc_items:
                # B11: a captured SC failure can carry opts=None — rebuild the
                # options instead of handing None to the SC worker.
                opts = item.get("opts") or {}
                sub = os.path.dirname(opts.get("outtmpl") or "") \
                    or self.cfg["folder"]
                arch = opts.get("archive_path") or item.get("arch")
                popts = build_options(self.cfg, self.ffmpeg)
                popts["outtmpl"] = os.path.join(sub, FILENAME_TEMPLATE)
                if arch:
                    popts["archive_path"] = arch
                jobs.append(([item["url"]], popts))
            self.q.put(("retry_done", (jobs, bp_jobs or None,
                                       "Replay (verbatim fallback).")))

    def toggle_pause(self):
        if self.pause.is_set():
            self.pause.clear()
            self.pause_btn.configure(text="Pause")
            self.bar.set_text("Downloading…")
            self.log_line("Resumed.", "info")
        else:
            self.pause.set()
            self.pause_btn.configure(text="Resume")
            self.log_line("Pausing after the current track — the queue holds until Resume.", "info")

    def _startup_updates(self):
        """One-time background version check at launch: reports up-to-date /
        updated / failed for both tools — no "checking…" preamble line."""
        def log(msg):
            self.q.put(("log", msg))
        check_update_ytdlp(log)
        check_update_ffmpeg(log, self.ffmpeg)
        # Some YouTube extractions need Node.js for signature solving, and the
        # downloader runs with quiet=True, so yt-dlp's own warning about a
        # missing runtime never reaches the log. Surface it once at startup —
        # silently when Node is present, one line when it is not.
        if not shutil.which("node"):
            log("Warning: Node.js was not found on PATH — some YouTube videos "
                "may fail to resolve. Installing Node.js (nodejs.org) fixes this.")

    def _notify_done(self, toast_text):
        """Completion alert: system sound, taskbar flash (on the Tk thread) and
        a best-effort Windows toast. Never blocks or raises into the GUI."""
        import winsound

        def sound():
            try:
                winsound.MessageBeep()
            except Exception:                                      # noqa: BLE001
                pass

        def flash():
            try:
                import ctypes
                class _FW(ctypes.Structure):
                    _fields_ = [("cbSize", ctypes.c_uint), ("hwnd", ctypes.c_void_p),
                                ("dwFlags", ctypes.c_uint), ("uCount", ctypes.c_uint),
                                ("dwTimeout", ctypes.c_uint)]
                # FLASHW_ALL | FLASHW_TIMERNOFG: keep flashing until the window
                # is actually brought to the foreground.
                # Flash the FRAME window, not the Tk client HWND: the client
                # has no caption, and the taskbar button follows the frame.
                hwnd = self.root.winfo_id()
                frame = ctypes.windll.user32.GetParent(hwnd)
                if frame:
                    hwnd = frame
                fi = _FW(ctypes.sizeof(_FW), hwnd, 3 | 12, 0, 0)
                ctypes.windll.user32.FlashWindowEx(ctypes.byref(fi))
            except Exception:                                      # noqa: BLE001
                pass

        def toast():
            try:
                import subprocess as sp
                ps = (
                    "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications,"
                    " ContentType=WindowsRuntime] | Out-Null;"
                    "[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument,"
                    " ContentType=WindowsRuntime] | Out-Null;"
                    "$x=[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument,"
                    " ContentType=WindowsRuntime]::New();"
                    "$x.LoadXml('<toast><visual><binding template=\"ToastGeneric\"><text>"
                    + toast_text +
                    "</text><text>Beatport / SoundCloud / YouTube Downloader</text></binding></visual></toast>');"
                    "$t=[Windows.UI.Notifications.ToastNotification, Windows.UI.Notifications,"
                    " ContentType=WindowsRuntime]::New($x);"
                    "[Windows.UI.Notifications.ToastNotificationManager]"
                    "::CreateToastNotifier('Strata.BeatportSoundCloudYouTubeDownloader').Show($t)")
                # CREATE_NO_WINDOW: pythonw has no console, so without this
                # flag Windows allocates a fresh console window for
                # powershell.exe — it flashes visibly and steals focus for a
                # split second, before -WindowStyle Hidden can hide it.
                sp.run(["powershell", "-NoProfile", "-NonInteractive", "-WindowStyle", "-Hidden",
                        "-Command", ps], timeout=20, capture_output=True,
                       creationflags=getattr(sp, "CREATE_NO_WINDOW", 0))
            except Exception:                                      # noqa: BLE001
                pass

        threading.Thread(target=sound, daemon=True).start()
        threading.Thread(target=toast, daemon=True).start()
        self.root.after(0, flash)

    # ---------- queue draining on the main thread ---------- #
    def _drain_queue(self):
        try:
            while True:
                kind, payload = self.q.get_nowait()
                if kind == "log":
                    self.log_line(payload, "info")
                elif kind == "error":
                    self.log_line(payload, "err")
                    self.bar.set_text("Error — see log")
                elif kind == "progress":
                    title = payload["title"]
                    done, total = payload["done"], payload["total"]
                    if total:
                        pct = min(done * 100.0 / total, 99.5)
                        self.bar["value"] = pct
                        speed = payload.get("speed")
                        speed_txt = f"{speed/1_048_576:.2f} MB/s" if speed else "—"
                        self.bar.set_text(f"{title[:48]}  {pct:5.1f}%  {speed_txt}  eta {payload.get('eta') or '?'}s")
                    else:
                        self.bar.set_text(f"{title[:60]}  {done/1_048_576:.1f} MB")
                elif kind == "failed":
                    self.failed_urls = payload
                    if payload:
                        self.retry_btn.configure(
                            state="normal", text=f"Retry failed ({len(payload)})")
                        self.log_line(f"{len(payload)} track(s) failed — “Retry failed” "
                                      f"re-routes them through the router "
                                      f"(quota may have reset).", "info")
                elif kind == "retry_done":
                    jobs, bp_jobs, summary = payload
                    self._refresh_quota_label()
                    if jobs or bp_jobs:
                        self.log_line(summary + " — launching.", "info")
                        self._launch(jobs, bp_jobs=bp_jobs)
                    else:
                        self.log_line(summary + " — nothing left to download.",
                                      "info")
                elif kind == "clean_plan":
                    self._clean_show_plan(payload)
                elif kind == "clean_err":
                    self._clean_busy = False
                    self.clean_btn.configure(state="normal", text="Clean free-dl")
                    self.log_line(f"free-dl scan failed: {payload}", "err")
                elif kind == "clean_done":
                    self._clean_report(payload)
                elif kind == "unc_asks":
                    self._rb_asks_open = getattr(self, "_rb_asks_open", 0) + 1
                    self._unc_ask_show(payload)
                elif kind == "preview_done":
                    self.bar["value"] = 0
                    self.start_btn.configure(state="normal")
                    self.clean_btn.configure(state="normal")
                    self.cancel_btn.configure(state="disabled")
                    self.pause_btn.configure(state="disabled")
                    self._source_btn_paint()
                    result, tracks = payload
                    if result == "done":
                        if not tracks and self._plan_doc:
                            # 2.3.1: nothing to review - the bar carries
                            # the planned summary instead.
                            self.bar.set_text(self._plan_bar_ready())
                        else:
                            self.bar.set_text("Preview finished — nothing downloaded")
                        if tracks:
                            # 2.3.1: the review folds into the table -
                            # verdicts land in the after cells, the chip
                            # pills and the bar; the per-row opt-out lives
                            # on the strip. Title-keyed state means tracks
                            # edited mid-preview degrade per row instead of
                            # staling a whole pane.
                            self._plan_fold_preview(tracks)
                    else:
                        self.bar.set_text("Preview cancelled")
                elif kind == "pl_title":
                    # Background set-title resolution for the blank-name ghost.
                    url, title = payload
                    self._on_pl_title(url, title)
                elif kind == "rb_close_ask":
                    # Worker found rekordbox.exe running: the question is asked
                    # here (main thread), never from the worker.
                    self._rb_close_ask(payload)
                elif kind == "plan_done":
                    self._plan_running = False
                    self.plan_btn.configure(state="normal", text="Plan")
                    self.bar["value"] = 0
                    self.bar.set_text("Plan ready — checking what Download "
                                      "would do…")
                    self._plan_review_counts = (0, 0, 0)  # 2.3.1: fresh tally
                    self._plan_rev = None               # 2.3.2: fresh fold
                    self._render_plan(payload)
                    # 2.3.13: the first paint's align can read a
                    # transiently tiny cavity (the table stuck at two
                    # dark bands, frames 20:35:32); one align at idle
                    # re-counts at the settled geometry. Idempotent -
                    # the Configure/refit cascade re-runs it anyway.
                    self.root.after_idle(self._align_plan_rows)
                    self._source_btn_paint()
                    # 2.2.85: tracks edited mid-route -> the plan just
                    # built is stale; drop it instead of serving it.
                    dropped = False
                    if getattr(self, "_tracks_dirty", False):
                        self._tracks_dirty = False
                        if not (self.worker and self.worker.is_alive()):
                            self._plan_stale_apply()
                            dropped = True
                    # 2.3.1: Preview merged into Plan - the dry run chains
                    # onto the routed plan (start_preview's own staleness,
                    # playlist and folder guards all still apply) and the
                    # review opens by itself when it lands. A dropped plan
                    # does not chain. Cancel during the dry run escapes:
                    # the table and Download stay.
                    if not dropped and self._plan_doc:
                        self.start_preview()
                elif kind == "plan_err":
                    self._plan_running = False
                    self.plan_btn.configure(state="normal", text="Plan")
                    self.bar["value"] = 0
                    self.bar.set_text("Plan failed — see log")
                    self.log_line(f"Plan failed: {payload}", "err")
                    self._source_btn_paint()
                elif kind == "entitle":
                    # Streaming lane has no entitlement — warn in the log
                    # (the plan itself is still valid: lane 1 or SC covers).
                    self.log_line(payload, "err")
                elif kind == "signup_status":
                    ok = "✓" in payload
                    self.lbl_signup.configure(
                        foreground=FG if ok else WARN,
                        text=self._fit_px(payload, 330))
                    self.signup_btn.configure(state="normal")
                elif kind == "lane":
                    self._lane_msg = payload
                    self.btn_signin.configure(state="normal")
                    self._lane_paint()
                    # Test-button verdict (sign-in dialog): while the
                    # dialog is open in test mode it mirrors this message.
                    cb = getattr(self, "_signin_verdict_cb", None)
                    if cb is not None:
                        cb(payload)
                elif kind == "quota":
                    self._refresh_quota_label(payload)
                elif kind == "finished":
                    self.bar["value"] = 100 if payload == "done" else 0
                    self.start_btn.configure(state="normal")
                    self.clean_btn.configure(state="normal")
                    self.cancel_btn.configure(state="disabled")
                    self.pause_btn.configure(state="disabled")
                    if payload == "done":
                        self.bar.set_text("Done")
                        self.log_line("All downloads finished.", "ok")
                        self._notify_done("All downloads finished.")
                        # A plan fetch that ran to completion is consumed:
                        # Download returns to its classic day-one job. A
                        # cancel or error keeps the plan, so the next
                        # Download resumes the fetch instead.
                        if self._plan_fetched:
                            self._plan_fetched = False
                            self._plan_doc = None
                            self._plan_conf = []
                            self._source_btn_paint()
                            # 2.2.50: the plan is consumed - the chip
                            # cluster and the bar's plan-dependent chips
                            # go back to their pre-plan state.
                            self._plan_sum_cache = None
                            self._plan_lanes_cache = None
                            self._plan_quota_cache = None
                            self._plan_chip_args = None
                            self._plan_chips_paint()
                            self._router_bar_summary()
                    elif payload == "cancelled":
                        self.bar.set_text("Cancelled")
                    else:
                        self.bar.set_text("Finished with errors")
                        self._notify_done("Finished with errors — see the log.")
                    # A run that parked its rekordbox sync while "which word?"
                    # popups were open (_rb_pending_sync) can find them already
                    # settled — the user closed them before the worker set the
                    # flag, so _unc_ask_close never fired the resume. Re-check
                    # here; the sync module's own gates still apply.
                    self._maybe_run_deferred_sync()
        except queue.Empty:
            pass
        self.root.after(120, self._drain_queue)

    def on_close(self):
        # Closing mid-download used to destroy the window instantly, orphaning
        # the in-flight file (yt-dlp resumes its .part next run, so mostly
        # benign — but an accidental × should not kill a running download
        # without a word). Ask first; a confirmed close still leaves the
        # partial file for the next run to resume.
        if self.worker and self.worker.is_alive():
            if not messagebox.askyesno(
                    APP_TITLE,
                    "A download is still running.\n\n"
                    "Closing now leaves the current file partially downloaded "
                    "(yt-dlp will resume it on the next run).\n\nClose anyway?"):
                return
        self.cancel.set()
        # persist EVERY widget-backed option even if Download was never pressed
        # (clean_cats now also saves on each toggle, but this is the safety net
        # for format/quality/folder/retry/throttle etc. changed since last run)
        self._sync_all_settings_into_cfg()
        if self._win_save_job is not None:
            self.root.after_cancel(self._win_save_job)
        self._save_window()
        self.save_cfg()
        self.root.destroy()


# --------------------------------------------------------------------------- #
#  headless mode (--url) for quick checks / scripting
# --------------------------------------------------------------------------- #
def router_entry_for(e, sub, arch, idx):
    """Router entry for one flat-extracted entry: title + duration +
    author/artist from api-v2 (sc_entry_meta carries the publisher_metadata
    credit line — the real act; the oEmbed fallback carries no artist).
    DRM/unresolvable entries resolve once more through sc_track_meta, which
    fills whatever the first pass missed. sc_track_meta also stashes the
    publisher_metadata isrc in _SC_PM; 2.2.74 carries it onto the entry so
    the gate's isrc chip reads diff/match instead of unknown. Unresolvable
    titles route as SC rows (the router's no-title path). `sub`/`arch` ride
    along so the confirm split knows where each row lands. Shared by the GUI
    plan worker and the --plan CLI passthrough."""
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
            # DRM flat entries carry no title: resolve via the credit
            # line (sc_track_meta works for DRM tracks).
            try:
                t2, a2, dur2, ar2 = sc_track_meta(url)
            except Exception:                                # noqa: BLE001
                t2, a2, dur2, ar2 = None, "", None, ""
            if t2:
                ent["title"] = t2
            if dur2 and not ent["duration"]:
                ent["duration"] = dur2
            if a2:
                ent["author"] = a2
            if ar2:
                ent["artist"] = ar2
        pm = _SC_PM.get(url)
        if pm and pm.get("isrc"):
            ent["isrc"] = pm["isrc"]
        if pm and pm.get("year"):
            # 2.2.83: the upload year rides with the entry - the
            # compare card's SC author/year line reads it
            ent["sc_year"] = pm["year"]
        if not ent["id"] and pm and pm.get("id"):
            # 2.2.75: the resolved id rides with the entry - the compare
            # strip's cover slot keys on ("sc", id) and a DRM paste's
            # synthetic entry is born id-less (yt-dlp refuses the track
            # before any info dict exists), which left the SC card's
            # cover a permanent miss while set rows showed art fine.
            ent["id"] = str(pm["id"])
    return ent


def run_plan_cli(a, cfg):
    """--plan passthrough: extract the given URLs (tracks or playlists),
    resolve SC titles/durations, run the router, write the plan document to
    a.out. No Tk, no downloads — the same cascade the GUI's Plan button
    runs, minus the preview table (house rule: the whole cascade must be
    testable without launching the GUI)."""
    if _sr is None:
        print("--plan needs source_router.py next to the app.")
        return "error"
    import yt_dlp
    cancel = threading.Event()
    d = Downloader(lambda m: print(m[0], m[1]), cancel, None)
    entries = []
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
        if not flat:
            print(f"--url {u}: nothing extracted.")
    if not entries:
        print("--plan: no entries extracted from the given URLs.")
        return "error"
    policy = {"source_mode": a.source_mode, "bp_lane": a.lane,
              "auto_weak": a.auto_weak,
              "bp_only": a.bp_only or a.source_mode == "bp_only",
              "bp_overflow": a.overflow, "subfolder": a.subfolder,
              "duration_tol": a.dur_tol, "bp_throttle": a.throttle,
              "quota_used": {"flac": a.quota_flac_used,
                             "aac": a.quota_aac_used}}
    tok = os.path.join(_DL_DIR, "beatport-tokens.json")
    link = os.path.join(_DL_DIR, "beatport-tokens-link.json")
    token_path = link if os.path.isfile(link) else tok   # LINK first (2.2.39)
    clients = (_bm.resolve_lanes(lane_pref=a.lane, log=print,
                                 token_path=token_path)
               if _bm is not None else None)
    if not (clients or {}).get("stream") and not (clients or {}).get("pro"):
        print("No Beatport lane available — everything routes to SoundCloud.")
    rows, meta = _sr.plan_rows(entries, policy, clients=clients,
                               cache={}, log=lambda m: print(m))
    try:
        counts = dict(_sr._summarize(rows)[0])
    except Exception:                                          # noqa: BLE001
        counts = {}
    doc = {"generated": time.strftime("%Y-%m-%dT%H:%M:%S"),
           "policy": policy, "lanes": meta.get("lanes"),
           "summary": counts, "rows": rows}
    with open(a.out, "w", encoding="utf-8") as fh:
        json.dump(doc, fh, indent=1, ensure_ascii=False, default=str)
    print("--plan: %d rows → %s" % (len(rows), a.out))
    print("summary: %s" % json.dumps(counts, ensure_ascii=False))
    return "done"


def run_cli(argv):
    import argparse
    p = argparse.ArgumentParser(description="Headless mode of the downloader GUI")
    p.add_argument("--url", action="append", required=True)
    p.add_argument("--folder", default=DEFAULT_FOLDER)
    p.add_argument("--format", default="mp3", choices=["mp3", "m4a", "opus", "flac", "keep", "mp4"])
    p.add_argument("--quality", default="best")
    p.add_argument("--no-meta", action="store_true")
    p.add_argument("--no-cover", action="store_true")
    # Router passthrough (F4): the whole plan cascade without Tk.
    p.add_argument("--plan", action="store_true",
                   help="extract + route the URLs and write the plan to "
                        "--out instead of downloading")
    p.add_argument("--out", default="bp-plan.json",
                   help="plan document path for --plan (default bp-plan.json)")
    p.add_argument("--source-mode", default="auto",
                   choices=["auto", "bp_first", "sc_only", "bp_only"])
    p.add_argument("--lane", default="auto", choices=["auto", "pro", "stream"])
    p.add_argument("--overflow", default="aac", choices=["aac", "sc", "wait"])
    p.add_argument("--auto-weak", "--auto", dest="auto_weak", action="store_true",
                   help="consume WEAK matches without a preview confirm")
    p.add_argument("--bp-only", action="store_true",
                   help="Beatport-only: no match → SKIP (no SC fallback)")
    p.add_argument("--dur-tol", type=float, default=10.0)
    p.add_argument("--throttle", type=float, default=0.5)
    p.add_argument("--subfolder", default="playlist",
                   choices=["playlist", "flat"],
                   help="per-URL subfolder in the plan document (playlist) "
                        "or one shared folder (flat)")
    p.add_argument("--quota-flac-used", type=int, default=0)
    p.add_argument("--quota-aac-used", type=int, default=0)
    a = p.parse_args(argv)
    try:
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    except (AttributeError, OSError):
        pass
    cfg = {"folder": a.folder, "format": a.format, "quality": a.quality,
           "embed_meta": not a.no_meta, "embed_cover": not a.no_cover, "cookies": None}
    os.makedirs(cfg["folder"], exist_ok=True)
    if a.plan:
        return run_plan_cli(a, cfg)
    cancel = threading.Event()
    d = Downloader(lambda m: print(m[0], m[1]), cancel)
    return d.run(a.url, build_options(cfg, shutil.which("ffmpeg") or ""))


def main():
    args = sys.argv[1:]
    if args:
        code = 0 if run_cli(args) in ("done", "cancelled") else 1
        sys.exit(code)
    # Own taskbar identity so this window doesn't share the generic pythonw.exe
    # group/button with other Python apps (e.g. the Rekordbox Library Fixer).
    try:
        ctypes.windll.shell32.SetCurrentProcessExplicitAppUserModelID(
            "Strata.BeatportSoundCloudYouTubeDownloader")
    except Exception:
        pass
    # 2.2.21: a console-Python launch must not put a terminal window in the
    # user's face. Double-clicking the .pyw runs pythonw (no console at
    # all); a `python beatport-downloader.pyw` start — or an agent/relaunch
    # chain that inherited console Python — would otherwise own a console
    # window for the app's whole life. Detect the attached console and
    # re-exec under pythonw.exe once; the child has none, so the hop
    # cannot loop. CLI runs (argv above) keep their console: that one the
    # user asked for.
    try:
        if sys.platform == "win32" and ctypes.windll.kernel32.GetConsoleWindow():
            _pw = os.path.join(os.path.dirname(sys.executable), "pythonw.exe")
            if (os.path.exists(_pw)
                    and os.path.abspath(_pw) != os.path.abspath(sys.executable)):
                subprocess.Popen([_pw, os.path.abspath(__file__)],
                                 creationflags=getattr(subprocess,
                                                       "CREATE_NO_WINDOW", 0))
                sys.exit(0)
    except Exception:
        pass
    try:
        import yt_dlp  # noqa: F401
    except ImportError:
        root = tk.Tk()
        root.withdraw()
        if messagebox.askyesno(APP_TITLE,
                               "yt-dlp is not installed for this Python:\n"
                               f"{sys.executable}\n\nInstall it now?"):
            import subprocess
            r = subprocess.call([sys.executable, "-m", "pip", "install", "-U",
                                 "yt-dlp", "mutagen"],
                                creationflags=getattr(subprocess,
                                                      "CREATE_NO_WINDOW", 0))
            root.destroy()
            if r == 0:
                messagebox.showinfo(APP_TITLE, "yt-dlp installed. Starting the app…")
                App(tk.Tk()).root.mainloop()
            else:
                # A failed install used to exit in silence — the Yes click
                # looked dead. Say why nothing happened and how to fix it.
                messagebox.showerror(
                    APP_TITLE,
                    "yt-dlp installation failed (pip exit code "
                    f"{r}).\n\nInstall it manually and start the app again:\n"
                    f'"{sys.executable}" -m pip install -U yt-dlp mutagen')
            return
        root.destroy()
        return
    root = tk.Tk()
    # tk.Tk() maps an empty white window immediately, and App() then builds
    # the whole dark UI synchronously — so without hiding it first, every
    # launch flashes a blank white window for the build duration.
    root.withdraw()
    App(root)
    root.deiconify()
    # Block until the window is truly mapped, then paint the dark title bar:
    # the window appears exactly once, already fully finished.
    root.wait_visibility()
    dark_titlebar(root)
    root.mainloop()


if __name__ == "__main__":
    main()
