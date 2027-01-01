r"""rekordbox_sync.py — opt-in, gated sync of downloaded tracks into rekordbox's library DB.

Why this exists: rekordbox has no watch-folder and no playlist import. Its library
lives in %APPDATA%\Pioneer\rekordbox\master.db (SQLCipher4). The key is stored
locally in the rekordboxAgent options file, so the DB can be opened and written
programmatically. This module does ONLY that, behind hard safety gates:

  1. refuse to write while rekordbox.exe is running
  2. automatic timestamped backup of master.db (+wal/shm) before any write
  3. dry-run mode (default) prints the exact plan, writes nothing
  4. all writes in one transaction; rollback on any error
  5. post-write verification: PRAGMA integrity_check + re-read counts

Read-only facts proven on 2026-12-20 (see probe_rb_db2.py / test_copy_write.py /
test_copy_content.py): key recovery, schema, numeric playlist IDs, ParentID='root',
timestamp format 'YYYY-MM-DD HH:MM:SS.mmm +00:00', usn=NULL.

CLI:
  python rekordbox_sync.py --playlist "test-v2" --files a.mp3 b.mp3        # dry run
  python rekordbox_sync.py --apply  --playlist "test-v2" --files a.mp3 ... # gated write
"""
from __future__ import annotations

import argparse
import base64
import datetime
import glob
import json
import os
import shutil
import sys
import tempfile
import uuid

APPDATA = os.environ.get("APPDATA", "")
RB_DIR = os.path.join(APPDATA, "Pioneer", "rekordbox")
LIVE_DB = os.path.join(RB_DIR, "master.db")
OPT_PATH = os.path.join(APPDATA, "Pioneer", "rekordboxAgent", "storage", "options.json")
DEFAULT_BACKUP_DIR = os.path.join(os.environ.get("USERPROFILE", ""), "Desktop",
                                  "Rekordbox backup")
MAGIC = b"ZOwUlUZYqe9Rdm6j"          # published constant, chrisle/rekordbox-connect


# ---------------------------------------------------------------- password ----
def load_password() -> str:
    """Recover the SQLCipher key from the local options file. Never printed."""
    from Crypto.Cipher import Blowfish
    with open(OPT_PATH, encoding="utf-8") as f:
        pairs = dict(json.load(f)["options"])
    blob = pairs["dp"]
    raw = base64.b64decode(blob + "=" * (-len(blob) % 4))
    return Blowfish.new(MAGIC, Blowfish.MODE_ECB).decrypt(raw).decode().strip()


# ------------------------------------------------------------------ gates ----
def rekordbox_processes():
    """Lowercased names of rekordbox-related processes currently running."""
    try:
        import psutil
    except ImportError:
        return None
    names = []
    for p in psutil.process_iter(["name"]):
        n = (p.info["name"] or "").lower()
        if "rekordbox" in n:
            names.append(n)
    return names


_AGENT_NOTE_SHOWN = False   # the cloud-agent note repeats per sync otherwise


def gate_apply_allowed(log):
    """Refuse live writes while rekordbox itself is running."""
    global _AGENT_NOTE_SHOWN
    names = rekordbox_processes()
    if names is None:
        log("rekordbox sync: psutil unavailable — cannot verify rekordbox is closed; "
            "refusing to be careless.")
        return False
    if any(n == "rekordbox.exe" for n in names):
        log("rekordbox sync: rekordbox.exe is RUNNING — refusing to write to master.db. "
            "Close rekordbox first.")
        return False
    agents = [n for n in names if n != "rekordbox.exe"]
    if agents and not _AGENT_NOTE_SHOWN:
        _AGENT_NOTE_SHOWN = True
        log(f"rekordbox sync: note — related process(es) still running: {', '.join(agents)} "
            "(cloud agent only; writes stay gated on rekordbox.exe).")
    return True


def close_rekordbox(log):
    """Terminate rekordbox.exe so live writes are safe (only rekordbox.exe
    gates the DB; cloud agents may stay open). Returns True when no
    rekordbox.exe process remains afterwards."""
    try:
        import psutil
    except ImportError:
        log("rekordbox close: psutil unavailable — close rekordbox manually.")
        return False

    def _running():
        return [p for p in psutil.process_iter(["name", "pid"])
                if (p.info["name"] or "").lower() == "rekordbox.exe"]

    targets = _running()
    if not targets:
        return True
    for p in targets:
        try:
            p.terminate()
        except psutil.Error:
            pass
    _, alive = psutil.wait_procs(targets, timeout=8)
    for p in alive:
        try:
            p.kill()
        except psutil.Error:
            pass
    psutil.wait_procs(alive, timeout=3)
    if _running():
        log("rekordbox close: rekordbox.exe did not exit — close it manually.")
        return False
    log("rekordbox close: rekordbox.exe closed.")
    return True


def backup_database(log, backup_dir=DEFAULT_BACKUP_DIR) -> str:
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    os.makedirs(backup_dir, exist_ok=True)
    dest = os.path.join(backup_dir, f"master.pre-sync-{stamp}.db")
    shutil.copy2(LIVE_DB, dest)
    for ext in ("-wal", "-shm"):
        src = LIVE_DB + ext
        if os.path.exists(src):
            shutil.copy2(src, dest + ext)
    kept, removed = prune_backups(backup_dir)
    log(f"rekordbox sync: backup written -> {dest} "
        f"(rotation: kept {kept} snapshot(s), removed {removed})")
    return dest


# Smart rotation so backups don't pile up forever: keep the N newest snapshots
# overall, plus the newest snapshot of each day for the last 30 days, plus the
# newest of each month for the last 12 months. Older extras get removed.
BACKUP_KEEP_RECENT = 10
BACKUP_KEEP_DAYS = 30
BACKUP_KEEP_MONTHS = 12


def prune_backups(backup_dir=DEFAULT_BACKUP_DIR,
                  keep_recent=BACKUP_KEEP_RECENT, keep_days=BACKUP_KEEP_DAYS,
                  keep_months=BACKUP_KEEP_MONTHS):
    """Remove old snapshots. Returns (kept, removed) so the caller can log
    one merged line instead of a separate rotation line."""
    import re
    pat = re.compile(r"^master\.pre-sync-(\d{8})-(\d{6})\.db$")
    all_snaps = []
    for fn in os.listdir(backup_dir):
        m = pat.match(fn)
        if m:
            dt = datetime.datetime.strptime(m.group(1) + m.group(2), "%Y%m%d%H%M%S")
            all_snaps.append((dt, os.path.join(backup_dir, fn)))
    if not all_snaps:
        return 0, 0
    all_snaps.sort(reverse=True)
    keep = {p for _, p in all_snaps[:keep_recent]}
    now = datetime.datetime.now()
    day_cut = now - datetime.timedelta(days=keep_days)
    month_cut = now - datetime.timedelta(days=31 * keep_months)
    per_day, per_month = {}, {}
    for dt, path in all_snaps:                      # newest first
        dkey, mkey = dt.date(), (dt.year, dt.month)
        if dkey not in per_day and dt >= day_cut:
            per_day[dkey] = path
        if mkey not in per_month and dt >= month_cut:
            per_month[mkey] = path
    keep.update(per_day.values())
    keep.update(per_month.values())
    removed = 0
    for dt, path in all_snaps:
        if path not in keep:
            for ext in ("", "-wal", "-shm"):
                p = path + ext
                if os.path.exists(p):
                    os.remove(p)
                    removed += 1
    return len(keep), removed


# ------------------------------------------------------------------- open ----
def open_db(path, password):
    import sqlcipher3
    con = sqlcipher3.connect(path)
    con.execute("PRAGMA cipher='sqlcipher'")
    con.execute("PRAGMA legacy=4")
    con.execute("PRAGMA key='%s'" % password.replace("'", "''"))
    return con


def snapshot_live_db(tmp_dir):
    """Copy master.db(+wal/shm) so dry-runs never touch the live file."""
    snap = os.path.join(tmp_dir, "master.db")
    for ext in ("", "-wal", "-shm"):
        src = LIVE_DB + ext
        if os.path.exists(src):
            shutil.copy2(src, snap + ext)
    return snap


def stamp_now():
    now = datetime.datetime.now(datetime.timezone.utc)
    return (now.strftime("%Y-%m-%d %H:%M:%S.") +
            "%03d" % (now.microsecond // 1000) + " +00:00")


def next_id(con, table):
    mx = con.execute(f"SELECT MAX(CAST(ID AS INTEGER)) FROM {table}").fetchone()[0] or 0
    return str(mx + 1)


# ------------------------------------------------------------------ rows -----
CONTENT_COLUMNS = [
    "ID", "FolderPath", "FileNameL", "FileNameS", "Title",
    "ArtistID", "AlbumID", "GenreID", "BPM", "Length",
    "TrackNo", "BitRate", "BitDepth", "Commnt", "FileType",
    "Rating", "ReleaseYear", "RemixerID", "LabelID", "OrgArtistID",
    "KeyID", "StockDate", "ColorID", "DJPlayCount", "ImagePath",
    "MasterDBID", "MasterSongID", "AnalysisDataPath", "SearchStr",
    "FileSize", "DiscNo", "ComposerID", "Subtitle", "SampleRate",
    "DisableQuantize", "Analysed", "ReleaseDate", "DateCreated",
    "ContentLink", "Tag", "ModifiedByRBM", "HotCueAutoLoad",
    "DeliveryControl", "DeliveryComment", "CueUpdated", "AnalysisUpdated",
    "TrackInfoUpdated", "Lyricist", "ISRC", "SamplerTrackInfo",
    "SamplerPlayOffset", "SamplerGain", "VideoAssociate", "LyricStatus",
    "ServiceID", "OrgFolderPath", "Reserved1", "Reserved2",
    "Reserved3", "Reserved4", "ExtInfo", "rb_file_id", "DeviceID",
    "rb_LocalFolderPath", "SrcID", "SrcTitle", "SrcArtistName",
    "SrcAlbumName", "SrcLength", "UUID", "rb_data_status",
    "rb_local_data_status", "rb_local_deleted", "rb_local_synced",
    "usn", "rb_local_usn", "created_at", "updated_at",
]


def file_length(path):
    try:
        from mutagen.mp3 import MP3
        return int(MP3(path).info.length)
    except Exception:
        return 0


def build_content_row(con, path, today):
    norm = path.replace("\\", "/")
    base = os.path.basename(path)
    ext = os.path.splitext(base)[1].lstrip(".").lower()
    ftype = con.execute(
        "SELECT FileType FROM djmdContent WHERE FolderPath LIKE ? COLLATE NOCASE LIMIT 1",
        ("%." + ext,)).fetchone()
    ftype = ftype[0] if ftype else 1
    size = os.path.getsize(path) if os.path.exists(path) else 0
    return {
        "ID": next_id(con, "djmdContent"),
        "FolderPath": norm, "FileNameL": base, "FileNameS": "",
        "Title": os.path.splitext(base)[0], "Subtitle": "",
        "ArtistID": None, "AlbumID": None, "GenreID": None,
        "BPM": 0, "Length": file_length(path) if os.path.exists(path) else 0,
        "TrackNo": 0, "BitRate": 0, "BitDepth": 0, "Commnt": "", "FileType": ftype,
        "Rating": 0, "ReleaseYear": 0, "RemixerID": None, "LabelID": None,
        "OrgArtistID": None, "KeyID": None, "StockDate": today, "ColorID": "0",
        "DJPlayCount": 0, "ImagePath": "", "MasterDBID": None, "MasterSongID": None,
        "AnalysisDataPath": None, "SearchStr": None, "FileSize": size, "DiscNo": 0,
        "ComposerID": None, "SampleRate": 0, "DisableQuantize": None, "Analysed": 0,
        "ReleaseDate": "", "DateCreated": today, "ContentLink": 0, "Tag": None,
        "ModifiedByRBM": "", "HotCueAutoLoad": "on", "DeliveryControl": "on",
        "DeliveryComment": "", "CueUpdated": None, "AnalysisUpdated": "0",
        "TrackInfoUpdated": "0", "Lyricist": "", "ISRC": "", "SamplerTrackInfo": 0,
        "SamplerPlayOffset": 0, "SamplerGain": 0.0, "VideoAssociate": "0",
        "LyricStatus": 0, "ServiceID": 0, "OrgFolderPath": "", "Reserved1": "",
        "Reserved2": None, "Reserved3": None, "Reserved4": None, "ExtInfo": "null",
        "rb_file_id": None, "DeviceID": None, "rb_LocalFolderPath": None,
        "SrcID": None, "SrcTitle": None, "SrcArtistName": None, "SrcAlbumName": None,
        "SrcLength": None, "UUID": str(uuid.uuid4()),
        "rb_data_status": 0, "rb_local_data_status": 0, "rb_local_deleted": 0,
        "rb_local_synced": 0, "usn": None, "rb_local_usn": 0,
        "created_at": stamp_now(), "updated_at": stamp_now(),
    }


def _alphabetical_seq(con, parent_id, name):
    """Seq value for a NEW row so it lands in alphabetical order among its
    siblings — the same thing rekordbox's UI does when you create a playlist
    (so 'Hard Techno v2' goes right after 'Hard Techno v1').

    Existing siblings keep their relative order; only those after the new
    item's slot shift down by one. Runs the shifts immediately (same
    transaction in apply mode, throwaway snapshot in dry-run mode).
    """
    key = name.casefold()
    sib = con.execute(
        "SELECT rowid, Seq, Name FROM djmdPlaylist WHERE ParentID=? ORDER BY Seq",
        (parent_id,)).fetchall()
    anchor = None                       # last sibling (Seq order) <= new name
    for s in sib:
        if s[2].casefold() <= key:
            anchor = s
    if anchor is None:                  # new name sorts first
        if not sib:
            return 1
        new_seq = sib[0][1]
        for s in sib:
            con.execute("UPDATE djmdPlaylist SET Seq=? WHERE rowid=?",
                        (s[1] + 1, s[0]))
        return new_seq
    new_seq = anchor[1] + 1
    for s in sib:
        if s[1] >= new_seq:
            con.execute("UPDATE djmdPlaylist SET Seq=? WHERE rowid=?",
                        (s[1] + 1, s[0]))
    return new_seq


def ensure_folder(con, name, log):
    """Return (folder_id, is_new, insert_tuple_or_None), creating when missing."""
    row = con.execute(
        "SELECT ID FROM djmdPlaylist WHERE Name=? COLLATE NOCASE AND Attribute=1",
        (name,)).fetchone()
    if row:
        return row[0], False, None
    fid = next_id(con, "djmdPlaylist")
    seq = _alphabetical_seq(con, "root", name)
    log(f"  [plan] create FOLDER {name!r} (id {fid}) under root "
        f"(alphabetical slot Seq {seq})")
    return fid, True, (fid, seq, name, "root")


def ensure_playlist(con, name, parent_id, log):
    """Return (playlist_id, is_new, insert_tuple_or_None), creating when missing."""
    row = con.execute(
        "SELECT ID FROM djmdPlaylist WHERE Name=? COLLATE NOCASE AND Attribute=0 "
        "AND ParentID=?", (name, parent_id)).fetchone()
    if row:
        return row[0], False, None
    pid = next_id(con, "djmdPlaylist")
    seq = _alphabetical_seq(con, parent_id, name)
    log(f"  [plan] create PLAYLIST {name!r} (id {pid}) under folder {parent_id} "
        f"(alphabetical slot Seq {seq})")
    return pid, True, (pid, seq, name, parent_id)


INSERT_FOLDER_SQL = (
    "INSERT INTO djmdPlaylist (ID, Seq, Name, ImagePath, Attribute, ParentID,"
    " SmartList, UUID, rb_data_status, rb_local_data_status,"
    " rb_local_deleted, rb_local_synced, usn, rb_local_usn,"
    " created_at, updated_at)"
    " VALUES (?,?,?,?,1,?,NULL,?, 0,0,0,0, NULL,0,?,?)")
INSERT_PLAYLIST_SQL = (
    "INSERT INTO djmdPlaylist (ID, Seq, Name, ImagePath, Attribute, ParentID,"
    " SmartList, UUID, rb_data_status, rb_local_data_status,"
    " rb_local_deleted, rb_local_synced, usn, rb_local_usn,"
    " created_at, updated_at)"
    " VALUES (?,?,?,?,0,?,NULL,?, 0,0,0,0, NULL,0,?,?)")


# ------------------------------------------------------------------- sync ----
def sync(files, playlist_name, parent_folder="Soundcloud Playlists",
         apply=False, log=None):
    """Plan (apply=False) or execute (apply=True) the sync. Returns a report dict."""
    log = log or (lambda s: print(s))
    report = {"created": [], "added_tracks": [], "assigned": [], "skipped": [],
              "applied": apply, "backup": None, "ok": False}
    if not os.path.exists(LIVE_DB):
        log(f"rekordbox sync: database not found at {LIVE_DB}")
        return report

    tmp = None
    try:
        password = load_password()
        if apply:
            if not gate_apply_allowed(log):
                return report
            report["backup"] = backup_database(log)
            target = LIVE_DB
        else:
            tmp = tempfile.mkdtemp(prefix="rb_sync_dry_")
            target = snapshot_live_db(tmp)
            log("rekordbox sync: DRY RUN on a snapshot copy — nothing will be written.")
        con = open_db(target, password)

        today = datetime.date.today().strftime("%Y-%m-%d")
        if parent_folder:
            folder_id, folder_new, folder_ins = ensure_folder(con, parent_folder, log)
        else:
            folder_id, folder_new, folder_ins = "root", False, None
        pl_id, pl_new, pl_ins = ensure_playlist(con, playlist_name, folder_id, log)

        # folder/playlist rows first (apply only), so members reference real parents
        if apply:
            s0 = stamp_now()
            if folder_ins:
                fid, seq, nm, root = folder_ins
                con.execute(INSERT_FOLDER_SQL,
                            (fid, seq, nm, None, root, str(uuid.uuid4()), s0, s0))
            if pl_ins:
                pid, seq, nm, parent = pl_ins
                con.execute(INSERT_PLAYLIST_SQL,
                            (pid, seq, nm, None, parent, str(uuid.uuid4()), s0, s0))

        # --- resolve content rows (insert missing, honest unanalyzed metadata) ---
        # No per-file "already in library" lines: only real changes (new
        # tracks, assignments, created folder/playlist) are logged; the
        # summary line at the end covers everything else.
        content_ids = []
        for path in files:
            norm = path.replace("\\", "/")
            row = con.execute(
                "SELECT ID FROM djmdContent WHERE FolderPath=? COLLATE NOCASE",
                (norm,)).fetchone()
            if row:
                cid = row[0]
            else:
                c = build_content_row(con, path, today)
                cid = c["ID"]
                if apply:
                    log(f"  [plan] INSERT new track: {os.path.basename(norm)} (id {cid})")
                else:
                    log(f"  [plan] INSERT new track: {os.path.basename(norm)}")
                report["added_tracks"].append(norm)
                if apply:
                    con.execute(
                        "INSERT INTO djmdContent (%s) VALUES (%s)" % (
                            ", ".join(CONTENT_COLUMNS),
                            ", ".join("?" for _ in CONTENT_COLUMNS)),
                        [c[col] for col in CONTENT_COLUMNS])
            content_ids.append((cid, norm))

        # --- assign to playlist (skip duplicates) ---
        base_no = con.execute(
            "SELECT COALESCE(MAX(TrackNo),0) FROM djmdSongPlaylist WHERE PlaylistID=?",
            (pl_id,)).fetchone()[0]
        seq_no = base_no
        for cid, norm in content_ids:
            dup = con.execute(
                "SELECT 1 FROM djmdSongPlaylist WHERE PlaylistID=? AND ContentID=?",
                (pl_id, cid)).fetchone()
            if dup:
                report["skipped"].append(norm)
                continue
            seq_no += 1
            log(f"  [plan] assign #{seq_no}: {os.path.basename(norm)}")
            report["assigned"].append(norm)
            if apply:
                s = stamp_now()
                con.execute(
                    "INSERT INTO djmdSongPlaylist (ID, PlaylistID, ContentID, TrackNo, UUID,"
                    " rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,"
                    " usn, rb_local_usn, created_at, updated_at)"
                    " VALUES (?,?,?,?,?, 0,0,0,0, NULL,0,?,?)",
                    (str(uuid.uuid4()), pl_id, cid, seq_no, str(uuid.uuid4()), s, s))

        if apply:
            if not (folder_ins or pl_ins or report["added_tracks"]
                    or report["assigned"]):
                # Nothing was written (no new folder/playlist/track and no
                # assignment): skip the no-op commit + integrity check and
                # say so in one line instead of a COMMIT line.
                log(f"rekordbox sync: nothing to do — all {len(files)} track(s) "
                    f"already in library and playlist.")
                report["ok"] = True
            else:
                con.commit()
                integ = con.execute("PRAGMA integrity_check").fetchone()[0]
                n = con.execute(
                    "SELECT COUNT(*) FROM djmdSongPlaylist WHERE PlaylistID=?",
                    (pl_id,)).fetchone()[0]
                log(f"rekordbox sync: COMMIT ok — integrity={integ}, "
                    f"{len(report['added_tracks'])} new track(s), "
                    f"{len(report['assigned'])} assigned; playlist now has "
                    f"{n} track(s).")
                report["ok"] = (integ == "ok")
                if pl_ins:
                    report["created"].append(playlist_name)
                if folder_ins:
                    report["created"].append(parent_folder)
        else:
            log(f"rekordbox sync: DRY RUN complete — {len(report['assigned'])} assign(s), "
                f"{len(report['added_tracks'])} new track(s), 0 writes.")
            report["ok"] = True
        con.close()
    except Exception as exc:
        log(f"rekordbox sync: ERROR {type(exc).__name__}: {exc}")
        report["ok"] = False
        raise
    finally:
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)
    return report


def delete_playlist(name, apply=False, log=None):
    """Remove a playlist (and tracks that exist ONLY in it). Gated like sync.

    Audio files on disk are never touched. Tracks still referenced by other
    playlists are unassigned but kept in the library.
    """
    log = log or (lambda s: print(s))
    report = {"deleted": [], "ok": False, "backup": None}
    if not os.path.exists(LIVE_DB):
        log(f"rekordbox sync: database not found at {LIVE_DB}")
        return report
    tmp = None
    try:
        password = load_password()
        if apply:
            if not gate_apply_allowed(log):
                return report
            report["backup"] = backup_database(log)
            target = LIVE_DB
        else:
            tmp = tempfile.mkdtemp(prefix="rb_sync_dry_")
            target = snapshot_live_db(tmp)
            log("rekordbox sync delete: DRY RUN on a snapshot copy — nothing written.")
        con = open_db(target, password)
        pls = con.execute(
            "SELECT ID, Name FROM djmdPlaylist WHERE Name=? COLLATE NOCASE AND Attribute=0",
            (name,)).fetchall()
        if not pls:
            log(f"rekordbox sync delete: no playlist named {name!r} found.")
            report["ok"] = True
        for pid, pname in pls:
            sps = [r[0] for r in con.execute(
                "SELECT ContentID FROM djmdSongPlaylist WHERE PlaylistID=?", (pid,))]
            log(f"  [plan] delete playlist {pname!r} (id {pid}) with {len(sps)} track(s)")
            for cid in sps:
                others = con.execute(
                    "SELECT 1 FROM djmdSongPlaylist WHERE ContentID=? AND PlaylistID<>? "
                    "LIMIT 1", (cid, pid)).fetchone()
                t = con.execute("SELECT Title FROM djmdContent WHERE ID=?",
                                (cid,)).fetchone()
                t = t[0] if t else "?"
                if others:
                    log(f"  [plan] unassign (kept in library, used elsewhere): {t}")
                else:
                    log(f"  [plan] delete track row (only used here): {t}")
                if apply:
                    con.execute("DELETE FROM djmdSongPlaylist WHERE PlaylistID=? "
                                "AND ContentID=?", (pid, cid))
                    if not others:
                        con.execute("DELETE FROM djmdContent WHERE ID=?", (cid,))
            if apply:
                con.execute("DELETE FROM djmdPlaylist WHERE ID=?", (pid,))
            report["deleted"].append(pname)
        if apply:
            con.commit()
            integ = con.execute("PRAGMA integrity_check").fetchone()[0]
            left = con.execute(
                "SELECT COUNT(*) FROM djmdPlaylist WHERE Name=? COLLATE NOCASE",
                (name,)).fetchone()[0]
            log(f"rekordbox sync delete: COMMIT ok — integrity={integ}, "
                f"remaining matches={left}.")
            report["ok"] = (integ == "ok" and left == 0)
        else:
            log("rekordbox sync delete: DRY RUN complete — nothing written.")
            report["ok"] = True
        con.close()
    except Exception as exc:
        log(f"rekordbox sync delete: ERROR {type(exc).__name__}: {exc}")
        report["ok"] = False
        raise
    finally:
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)
    return report


def prune_replaced(paths, playlist_name, apply=False, log=None):
    """Remove Redo-as-FLAC replacements from a playlist. Gated like sync.

    `paths` are the OLD files the worker moved into _replaced\\ — their
    database rows (if any) still point at the pre-move location. For each
    path: unassign it from `playlist_name`, then delete the content row when
    no other playlist references it (kept otherwise — exactly the
    delete_playlist rule). Files on disk are never touched; the moved file
    stays in _replaced\\ forever. Paths the library never saw (never synced,
    or already gone) are reported under "missing", not fatal.

    Returns a report dict.
    """
    log = log or (lambda s: print(s))
    report = {"removed": [], "content_deleted": [], "missing": [],
              "applied": apply, "backup": None, "ok": False}
    if not paths:
        report["ok"] = True
        return report
    if not os.path.exists(LIVE_DB):
        log(f"rekordbox sync prune: database not found at {LIVE_DB}")
        return report
    tmp = None
    try:
        password = load_password()
        if apply:
            if not gate_apply_allowed(log):
                return report
            report["backup"] = backup_database(log)
            target = LIVE_DB
        else:
            tmp = tempfile.mkdtemp(prefix="rb_sync_dry_")
            target = snapshot_live_db(tmp)
            log("rekordbox sync prune: DRY RUN on a snapshot copy — nothing written.")
        con = open_db(target, password)
        pls = con.execute(
            "SELECT ID, Name FROM djmdPlaylist WHERE Name=? COLLATE NOCASE AND Attribute=0",
            (playlist_name,)).fetchall()
        if not pls:
            log(f"rekordbox sync prune: no playlist named {playlist_name!r} found.")
            report["ok"] = True
        for pid, pname in pls:
            for path in paths:
                norm = path.replace("\\", "/")
                row = con.execute(
                    "SELECT ID FROM djmdContent WHERE FolderPath=? COLLATE NOCASE",
                    (norm,)).fetchone()
                if not row:
                    log(f"  [plan] prune: {os.path.basename(norm)} not in library "
                        f"(never synced) — nothing to do.")
                    report["missing"].append(norm)
                    continue
                cid = row[0]
                t = con.execute("SELECT Title FROM djmdContent WHERE ID=?",
                                (cid,)).fetchone()
                t = t[0] if t else "?"
                member = con.execute(
                    "SELECT 1 FROM djmdSongPlaylist WHERE PlaylistID=? AND ContentID=?",
                    (pid, cid)).fetchone()
                if not member:
                    log(f"  [plan] prune: {t} not in playlist {pname!r} — kept.")
                    report["missing"].append(norm)
                    continue
                others = con.execute(
                    "SELECT 1 FROM djmdSongPlaylist WHERE ContentID=? AND PlaylistID<>? "
                    "LIMIT 1", (cid, pid)).fetchone()
                log(f"  [plan] prune: unassign {t} from {pname!r}"
                    + (" (kept in library, used elsewhere)" if others
                       else " (only used here — content row deleted)"))
                if apply:
                    con.execute("DELETE FROM djmdSongPlaylist WHERE PlaylistID=? "
                                "AND ContentID=?", (pid, cid))
                    if not others:
                        con.execute("DELETE FROM djmdContent WHERE ID=?", (cid,))
                report["removed"].append(norm)
                if not others:
                    report["content_deleted"].append(norm)
        if apply:
            con.commit()
            integ = con.execute("PRAGMA integrity_check").fetchone()[0]
            log(f"rekordbox sync prune: COMMIT ok — integrity={integ}, "
                f"{len(report['removed'])} removed, {len(report['content_deleted'])} "
                f"content row(s) deleted.")
            report["ok"] = (integ == "ok")
        else:
            log("rekordbox sync prune: DRY RUN complete — nothing written.")
            report["ok"] = True
        con.close()
    except Exception as exc:
        log(f"rekordbox sync prune: ERROR {type(exc).__name__}: {exc}")
        report["ok"] = False
        raise
    finally:
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)
    return report


def missing_from_playlist(files, playlist_name, parent_folder="", log=None):
    """READ-ONLY: which of `files` are NOT yet assigned to `playlist_name`?

    Runs on a snapshot copy of master.db, so rekordbox may stay open — it
    never writes and only copies the live file. The downloader uses it to
    skip the "close rekordbox?" prompt entirely when every track is already
    in the playlist (nothing to write, nothing to gate).

    Returns the list of missing file paths (empty list = everything present),
    or None when the check itself could not run (no DB, no key, no sqlcipher,
    copy race) — callers must treat None as "unknown, fall back to asking".
    """
    log = log or (lambda s: print(s))
    if not os.path.exists(LIVE_DB):
        return None
    tmp = None
    try:
        password = load_password()
        tmp = tempfile.mkdtemp(prefix="rb_sync_check_")
        snap = snapshot_live_db(tmp)
        con = open_db(snap, password)
        # Resolve the same folder/playlist the sync would use.
        if parent_folder:
            row = con.execute(
                "SELECT ID FROM djmdPlaylist WHERE Name=? COLLATE NOCASE "
                "AND Attribute=1", (parent_folder,)).fetchone()
            if not row:
                con.close()
                return list(files)      # no folder → playlist can't exist
            parent_id = row[0]
        else:
            parent_id = "root"
        row = con.execute(
            "SELECT ID FROM djmdPlaylist WHERE Name=? COLLATE NOCASE "
            "AND Attribute=0 AND ParentID=?", (playlist_name, parent_id)).fetchone()
        if not row:
            con.close()
            return list(files)          # playlist missing → all missing
        pl_id = row[0]
        missing = []
        for path in files:
            norm = path.replace("\\", "/")
            c = con.execute(
                "SELECT ID FROM djmdContent WHERE FolderPath=? COLLATE NOCASE",
                (norm,)).fetchone()
            if not c:
                missing.append(path)
                continue
            d = con.execute(
                "SELECT 1 FROM djmdSongPlaylist WHERE PlaylistID=? AND ContentID=?",
                (pl_id, c[0])).fetchone()
            if not d:
                missing.append(path)
        con.close()
        return missing
    except Exception as exc:
        log(f"rekordbox sync: already-in-library check unavailable "
            f"({type(exc).__name__}: {exc}) — falling back to asking.")
        return None
    finally:
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)


# -------------------------------------------------------------------- CLI ----
def main(argv=None):
    ap = argparse.ArgumentParser(
        description="Gated rekordbox library sync (dry-run by default).")
    ap.add_argument("--playlist", help="rekordbox playlist name")
    ap.add_argument("--files", nargs="+", help="downloaded track files")
    ap.add_argument("--delete", metavar="NAME", help="delete a playlist (gated)")
    ap.add_argument("--apply", action="store_true", help="actually write (gated)")
    ap.add_argument("--parent", default="",
                    help="parent folder node name ('' = top level of the tree)")
    args = ap.parse_args(argv)
    if args.delete:
        rep = delete_playlist(args.delete, apply=args.apply)
        return 0 if rep["ok"] else 1
    if not args.playlist or not args.files:
        ap.error("--playlist and --files are required for a sync (or use --delete)")
    files = []
    for pat in args.files:
        files.extend(sorted(glob.glob(pat)) if any(ch in pat for ch in "*?") else [pat])
    rep = sync(files, args.playlist, parent_folder=args.parent, apply=args.apply)
    return 0 if rep["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())