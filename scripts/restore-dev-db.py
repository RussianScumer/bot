#!/usr/bin/env python3
"""Restore the dev SQLite database from a production snapshot.

Usage:
    python3 scripts/restore-dev-db.py /path/to/snapshot.db
    DB_FILE=/path/to/snapshot.db python3 scripts/restore-dev-db.py
    DEV_DB=/path/to/other.db python3 scripts/restore-dev-db.py snapshot.db

The destination is the repo-root bot.db (the repo root is the parent of this
script's directory), or the explicit DEV_DB path. The ambient DATABASE_URL is
deliberately ignored: the production .env may point it at a real database.

The source is opened read-only and copied with SQLite's backup API into a
private temp file next to the destination. That copy is checked with
PRAGMA integrity_check and moved into place with os.replace. The previous
destination is kept beside it as <dest>.<YYYYMMDD-HHMMSS>.bak.

Refused cases: source aliasing the destination, symlinked destination, another
process holding the destination open (checked via /proc/*/fd, or lsof), SQLite
sidecars (-wal/-shm/-journal) next to the destination, and any failure while
copying or checking the snapshot. In every failure case the destination is
left untouched and the temp file is removed.
"""

import argparse
import fcntl
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.parse

SIDECARS = ("-wal", "-shm", "-journal")


class RestoreError(Exception):
    pass


def die(message, code=1):
    print(f"restore-dev-db: {message}", file=sys.stderr)
    raise SystemExit(code)


def repo_root():
    return os.path.dirname(os.path.dirname(os.path.realpath(__file__)))


def file_signature(path):
    st = os.stat(path)
    return (st.st_size, st.st_mtime_ns, st.st_ino)


def processes_using(path):
    """Return (pids, warning) for processes with an open fd on `path`."""
    try:
        identity = os.stat(path)
    except FileNotFoundError:
        return [], None
    if os.path.isdir("/proc"):
        pids = set()
        me = os.getpid()
        for name in os.listdir("/proc"):
            if not name.isdigit() or int(name) == me:
                continue
            fd_dir = f"/proc/{name}/fd"
            try:
                fds = os.listdir(fd_dir)
            except OSError:
                continue
            for fd in fds:
                try:
                    opened = os.stat(os.path.join(fd_dir, fd))
                    if os.path.samestat(opened, identity):
                        pids.add(int(name))
                        break
                except OSError:
                    continue
        return sorted(pids), None
    lsof = shutil.which("lsof")
    if lsof:
        try:
            out = subprocess.run(
                [lsof, "-t", "--", path], capture_output=True, text=True
            ).stdout
        except OSError:
            return [], "active-user detection unavailable: lsof failed"
        return sorted({int(pid) for pid in out.split() if pid.isdigit()}), None
    return [], "active-user detection unavailable: no /proc and no lsof"


def sqlite_uri(path):
    # file:...?mode=ro, with the path percent-encoded so spaces and URI
    # metacharacters (?, #, %) in file names stay literal.
    return "file:" + urllib.parse.quote(path, safe="/:") + "?mode=ro"


def restore(source, destination, dir_fd):
    dest_dir = os.path.dirname(destination) or "."
    source_sig = file_signature(source)
    if source_sig[0] == 0:
        raise RestoreError("source database is empty")

    tmp_fd, tmp = tempfile.mkstemp(
        prefix=f".{os.path.basename(destination)}.restore-",
        suffix=".tmp",
        dir=dest_dir,
    )
    os.close(tmp_fd)  # mkstemp created it 0600
    tmp_exists = True

    try:
        src = sqlite3.connect(sqlite_uri(source), uri=True)
        try:
            src.execute("PRAGMA busy_timeout=10000")
            dst = sqlite3.connect(tmp)
            try:
                src.backup(dst)
                try:
                    check = dst.execute("PRAGMA integrity_check").fetchone()
                except sqlite3.Error as exc:
                    raise RestoreError(
                        f"snapshot is not a usable SQLite database: {exc}"
                    ) from exc
            finally:
                dst.close()
        finally:
            src.close()

        if check != ("ok",):
            raise RestoreError(f"integrity check failed on the restored copy: {check!r}")
        if file_signature(source) != source_sig:
            raise RestoreError("source database changed while it was being read")

        # Make sure the restored pages are on disk before the atomic rename.
        with open(tmp, "rb") as handle:
            os.fsync(handle.fileno())

        ensure_idle(destination)
        backup = None
        if os.path.exists(destination):
            stamp = time.strftime("%Y%m%d-%H%M%S")
            backup = f"{destination}.{stamp}.bak"
            serial = 0
            while os.path.lexists(backup):
                serial += 1
                backup = f"{destination}.{stamp}.{serial}.bak"
            fd = os.open(backup, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            try:
                with os.fdopen(fd, "wb") as saved, open(destination, "rb") as old:
                    shutil.copyfileobj(old, saved)
                    saved.flush()
                    os.fsync(saved.fileno())
            except OSError:
                os.unlink(backup)
                raise

        os.replace(tmp, destination)
        tmp_exists = False
        try:
            os.fsync(dir_fd)
        except OSError:
            pass

        message = f"restored {destination} from {source} (integrity_check: ok)"
        if backup:
            message += f"; previous database kept as {backup}"
        print(f"restore-dev-db: {message}")
    finally:
        if tmp_exists:
            try:
                os.remove(tmp)
            except OSError:
                pass


def ensure_idle(destination):
    present = [destination + suffix for suffix in SIDECARS if os.path.lexists(destination + suffix)]
    if present:
        raise RestoreError(
            "SQLite sidecar(s) present: " + ", ".join(present)
            + "; stop the dev stack and let SQLite close cleanly"
        )
    pids, warning = processes_using(destination)
    if pids:
        raise RestoreError(
            "dev database is open by process(es) " + ", ".join(map(str, pids))
            + "; stop the dev stack first"
        )
    if warning:
        print(f"restore-dev-db: warning: {warning}", file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(
        description="Restore the repo dev SQLite database from a production snapshot."
    )
    parser.add_argument(
        "source",
        nargs="?",
        help="snapshot database to restore (or set DB_FILE); opened read-only",
    )
    args = parser.parse_args()

    source = args.source if args.source is not None else os.environ.get("DB_FILE")
    if source is None or source == "":
        die("no source database given: pass a path or set DB_FILE", 2)
    source = os.path.abspath(os.path.expanduser(source))

    dev_db = os.environ.get("DEV_DB")
    if dev_db:
        destination = os.path.abspath(os.path.expanduser(dev_db))
    else:
        destination = os.path.join(repo_root(), "bot.db")

    if not os.path.exists(source):
        die(f"source database does not exist: {source}")
    if os.path.isdir(source):
        die(f"source is a directory, not a database file: {source}")
    if not os.path.isfile(source):
        die(f"source is not a regular file: {source}")
    if not os.access(source, os.R_OK):
        die(f"source is not readable: {source}")

    if os.path.islink(destination):
        die(
            f"destination is a symlink: {destination}; refusing to replace through it"
        )
    if os.path.exists(destination) and not os.path.isfile(destination):
        die(f"destination is not a regular file: {destination}")
    dest_dir = os.path.dirname(destination) or "."
    if not os.path.isdir(dest_dir):
        die(f"destination directory does not exist: {dest_dir}")

    source_real = os.path.realpath(source)
    destination_real = os.path.realpath(destination)
    if source_real == destination_real:
        die(f"source and destination are the same file: {source}")
    if os.path.exists(destination):
        src_stat = os.stat(source)
        dst_stat = os.stat(destination)
        if (src_stat.st_dev, src_stat.st_ino) == (dst_stat.st_dev, dst_stat.st_ino):
            die("source and destination are hard links to the same file")

    try:
        dir_fd = os.open(dest_dir, os.O_RDONLY)
        try:
            fcntl.flock(dir_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            restore(source, destination, dir_fd)
        finally:
            os.close(dir_fd)
    except BlockingIOError:
        die("another restore is running in the destination directory")
    except (RestoreError, sqlite3.Error, OSError) as exc:
        die(f"restore failed, destination left untouched: {exc}")


if __name__ == "__main__":
    main()
