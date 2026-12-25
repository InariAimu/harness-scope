#!/usr/bin/env python3
"""Publish verified, lossless Zstandard snapshots of the sync database."""
import argparse
from contextlib import closing
from datetime import datetime, timezone
import hashlib
import os
from pathlib import Path
import re
import sqlite3
import subprocess
from tempfile import TemporaryDirectory

SOURCE = Path("/var/lib/harness-scope/server.db")
DIRECTORY = Path("/var/backups/harness-scope")
SNAPSHOT = re.compile(r"scope-\d{8}T\d{12}Z\.sqlite(?:\.zst)?")
KEEP = 14


def digest(path):
    with path.open("rb") as f:
        result = hashlib.sha256()
        for part in iter(lambda: f.read(1024 * 1024), b""):
            result.update(part)
        return result.digest()


def check(path):
    # Only closed standalone snapshots may be inspected without their WAL.
    for suffix in ("-wal", "-journal"):
        sidecar = Path(str(path) + suffix)
        if sidecar.exists() and sidecar.stat().st_size:
            raise ValueError(f"Uncheckpointed snapshot: {path.name}")
    with closing(sqlite3.connect(path.resolve().as_uri() + "?immutable=1", uri=True)) as db:
        if (db.execute("PRAGMA quick_check").fetchall() != [("ok",)]
                or db.execute("PRAGMA foreign_key_check").fetchone()
                or not db.execute("SELECT 1 FROM meta WHERE key='server_instance_id'").fetchone()):
            raise ValueError("Snapshot integrity check failed")


def run_zstd(source, output, decompress=False):
    args = ["-d"] if decompress else ["-3", "-T1", "--check"]
    with output.open("xb") as f:
        subprocess.run(["zstd", "-q", *args, "-c", "--", str(source)], stdout=f, check=True)
        f.flush()
        os.fsync(f.fileno())


def publish(source, target):
    # Atomic no-clobber publication on the same filesystem.
    os.link(source, target)
    fd = os.open(target.parent, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def compress(snapshot, work):
    check(snapshot)
    target = snapshot.with_name(snapshot.name + ".zst")
    candidate = work / "candidate.zst"
    restored = work / "restored.sqlite"
    if target.is_symlink():
        raise ValueError("Unexpected snapshot link")
    if not target.exists():
        run_zstd(snapshot, candidate)
    # Resume safely after an interruption between publication and legacy cleanup.
    run_zstd(candidate if candidate.exists() else target, restored, decompress=True)
    if digest(restored) != digest(snapshot):
        raise ValueError("Snapshot round-trip mismatch")
    check(restored)
    if candidate.exists():
        publish(candidate, target)
    return target


def snapshots(directory):
    return sorted((p for p in directory.iterdir()
                   if SNAPSHOT.fullmatch(p.name) and not p.is_symlink() and p.is_file()), reverse=True)


def backup(source, directory):
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S%fZ")
    with TemporaryDirectory(dir=directory) as tmp:
        work = Path(tmp)
        copy = work / f"scope-{stamp}.sqlite"
        with closing(sqlite3.connect(source.resolve().as_uri() + "?mode=ro", uri=True)) as src:
            with closing(sqlite3.connect(copy)) as dst:
                src.backup(dst, pages=256, sleep=0.1)
        packed = compress(copy, work)
        target = directory / packed.name
        publish(packed, target)
    # Rotate only after a new complete snapshot has been verified and persisted.
    history = snapshots(directory)
    dates = sorted({p.name.removesuffix(".zst") for p in history}, reverse=True)
    for old in history:
        if old.name.removesuffix(".zst") in dates[KEEP:] and old != target:
            old.unlink()
    print(f"Verified SQLite backup: {target.name} ({target.stat().st_size} bytes)")


def convert(directory):
    for old in snapshots(directory):
        if old.suffix != ".sqlite":
            continue
        with TemporaryDirectory(dir=directory) as tmp:
            packed = compress(old, Path(tmp))
            print(f"Verified {old.name}: {old.stat().st_size} -> {packed.stat().st_size}", flush=True)
            old.unlink()


def restore(archive, output):
    if any(Path(str(output) + suffix).exists() for suffix in ("", "-wal", "-shm", "-journal")):
        raise FileExistsError("Restore requires a new destination without SQLite sidecars")
    with TemporaryDirectory(dir=output.parent) as tmp:
        restored = Path(tmp) / "restore.sqlite"
        run_zstd(archive, restored, decompress=True)
        check(restored)
        publish(restored, output)


def main():
    import fcntl
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=SOURCE)
    parser.add_argument("--directory", type=Path, default=DIRECTORY)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--compress-existing", action="store_true")
    mode.add_argument("--restore", type=Path, nargs=2, metavar=("ARCHIVE", "NEW_DB"))
    args = parser.parse_args()
    os.umask(0o077)
    if args.restore:
        restore(*args.restore)
        return
    args.directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    lock = os.open(args.directory, os.O_RDONLY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if args.compress_existing:
            convert(args.directory)
        else:
            backup(args.source, args.directory)
    finally:
        os.close(lock)


if __name__ == "__main__":
    main()
