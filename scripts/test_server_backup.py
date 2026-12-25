"""Linux deployment checks for verified and reversible SQLite snapshots."""
from contextlib import closing
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "server" / "deploy"))
import backup


@unittest.skipUnless(os.name == "posix" and shutil.which("zstd"), "Linux zstd CLI required")
class BackupTests(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.root = Path(root.name)
        self.source = self.root / "server.db"
        self.history = self.root / "history"
        self.history.mkdir()
        with closing(sqlite3.connect(self.source)) as db:
            db.executescript("PRAGMA journal_mode=WAL; CREATE TABLE meta(key,value);"
                             "INSERT INTO meta VALUES('server_instance_id','test');")

    def test_reads_committed_wal_and_rejects_damage_and_overwrite(self):
        with closing(sqlite3.connect(self.source)) as writer:
            writer.execute("INSERT INTO meta VALUES('fresh','yes')")
            writer.commit()
            backup.backup(self.source, self.history)
        archive, = backup.snapshots(self.history)
        restored = self.root / "restored.db"
        backup.restore(archive, restored)
        with closing(sqlite3.connect(restored)) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM meta").fetchone(), (2,))
        with self.assertRaises(FileExistsError):
            backup.restore(archive, restored)
        archive.write_bytes(archive.read_bytes()[:-7])
        with self.assertRaises(subprocess.CalledProcessError):
            backup.restore(archive, self.root / "damaged.db")
        self.assertFalse((self.root / "damaged.db").exists())

    def test_rotation_only_after_success_and_lossless_legacy_conversion(self):
        for i in range(14):
            shutil.copyfile(self.source, self.history / f"scope-20250101T000000{i:06}Z.sqlite")
        unrelated = self.history / "scope-manual.sqlite"
        unrelated.write_bytes(b"manual")
        with patch.object(backup, "run_zstd", side_effect=OSError("disk full")):
            with self.assertRaises(OSError):
                backup.backup(self.source, self.history)
        self.assertEqual(len(backup.snapshots(self.history)), 14)
        backup.backup(self.source, self.history)
        self.assertEqual(len(backup.snapshots(self.history)), 14)
        backup.convert(self.history)
        files = backup.snapshots(self.history)
        self.assertEqual(len(files), 14)
        self.assertTrue(all(f.suffix == ".zst" for f in files))
        restored = self.root / "old.db"
        backup.restore(files[-1], restored)
        self.assertEqual(restored.read_bytes(), self.source.read_bytes())
        self.assertEqual(unrelated.read_bytes(), b"manual")

    def test_resume_requires_an_exact_match_and_a_standalone_snapshot(self):
        old = self.history / "scope-20250101T000000000000Z.sqlite"
        shutil.copyfile(self.source, old)
        packed = old.with_suffix(".sqlite.zst")
        with closing(sqlite3.connect(self.source)) as db:
            db.execute("INSERT INTO meta VALUES('different','snapshot')")
            db.commit()
        # A valid but different database must never displace the old copy.
        backup.run_zstd(self.source, packed)
        with self.assertRaisesRegex(ValueError, "round-trip mismatch"):
            backup.convert(self.history)
        self.assertTrue(old.exists())
        packed.rename(self.root / "different.zst")
        backup.run_zstd(old, packed)
        wal = old.with_name(old.name + "-wal")
        wal.write_bytes(b"nonempty")
        with self.assertRaisesRegex(ValueError, "Uncheckpointed"):
            backup.convert(self.history)
        self.assertTrue(old.exists())
        wal.rename(self.root / "unrelated-wal")
        backup.convert(self.history)
        self.assertFalse(old.exists())
        self.assertTrue(packed.exists())
