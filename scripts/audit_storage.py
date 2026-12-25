"""Fingerprint logical SQLite contents across v8 through v12 offline migrations."""
import argparse
import hashlib
import json
from pathlib import Path
import sqlite3

from archive_reader import observation_text, register

PHYSICAL = {
    "source_paths", "archive_chunks", "local_facts", "mirror_facts", "pending_usage",
    "timing_rows", "timing_names", "list_prices",
    "usage_rows", "usage_sessions", "usage_metadata", "server_facts",
}
DERIVED_COLUMNS = {"cache_write_1h", "reasoning", "list_price"}
# These flags describe storage maintenance, not application state.
MAINTENANCE_KEYS = ("archive_timezone", "storage_v9_compaction_pending", "usage_contexts_compaction_pending",
                    "storage_next_compaction_check")


def fingerprint(db, table, version):
    fields = [r[1] for r in db.execute(f'pragma table_info("{table}")')]
    if table == "usage_index":
        fields = [field for field in fields if field not in DERIVED_COLUMNS]
    if table == "server_records":
        fields = ["device_id", "id", "revision", "payload"]
    quoted = ",".join(f'"{field}"' for field in fields)
    sql = f'SELECT {quoted} FROM "{table}"'
    if table == "meta":
        sql += " WHERE key NOT IN (" + ",".join("?" for _ in MAINTENANCE_KEYS) + ")"
    if table == "server_changes" and version >= 12:
        sql = "SELECT c.seq,f.device_id,f.id FROM server_changes c JOIN server_facts f USING(rid)"
    if table in {"record_sources", "codex_event_sources"}:
        keys = "device_id,record_id" if table == "record_sources" else "event_id"
        source = "source_path" if version < 9 else "p.path"
        join = "" if version < 9 else " JOIN source_paths p ON s.path_id=p.id"
        sql = f"SELECT {keys},{source} FROM {table} s{join}"
    # Use logical keys for views too. Compare exact JSON strings for facts/outbox.
    keys = {
        "usage_index": "origin,device_id,id", "records": "device_id,id",
        "remote_records": "device_id,id", "record_timings": "device_id,id",
        "record_sources": "1,2,3", "codex_event_sources": "1,2",
        "server_records": "device_id,id",
    }
    pk = sorted((r[5], r[1]) for r in db.execute(f'pragma table_info("{table}")') if r[5])
    order = keys.get(table) or ",".join(f'"{col}"' for _, col in pk) or "1"
    digest = hashlib.sha256()
    count = 0
    for values in db.execute(sql + " ORDER BY " + order, MAINTENANCE_KEYS if table == "meta" else ()):
        row = list(values)
        if table in {"codex_source_cache", "usage_contexts", "provider_account_observations", "subscription_observations"}:
            i = fields.index("payload")
            row[i] = observation_text(row[i])
        if table == "record_timings":
            raw = row[2]
            try:
                row[2] = json.loads(raw)
            except ValueError:
                pass  # Unknown legacy timing is kept verbatim.
        for i, value in enumerate(row):
            if isinstance(value, bytes):
                row[i] = {"blob": value.hex()}
        digest.update(json.dumps(row, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode())
        digest.update(b"\n")
        count += 1
    return {"rows": count, "sha256": digest.hexdigest()}


def audit(path):
    db = sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True)
    register(db)
    try:
        db.execute("BEGIN")
        version, = db.execute("pragma user_version").fetchone()
        if version not in (8, 9, 10, 11, 12):
            raise ValueError(f"Unsupported schema {version}")
        if db.execute("pragma integrity_check").fetchall() != [("ok",)] or db.execute("pragma foreign_key_check").fetchone():
            raise ValueError("SQLite integrity or foreign keys failed")
        tables = {r[0] for r in db.execute("select name from sqlite_schema where type in ('table','view') and (name not like 'sqlite_%' or name='sqlite_sequence')")}
        hashes = {t: fingerprint(db, t, version) for t in sorted(tables - PHYSICAL)}
        result = {"schema": version, "pageSize": db.execute("pragma page_size").fetchone()[0],
                  "journal": db.execute("pragma journal_mode").fetchone()[0], "bytes": path.stat().st_size, "tables": hashes}
        if version >= 10:
            # These v10+ columns are omitted from cross-v8 logical digests.
            # Verify them too when both ends have them, even for cold facts.
            result["v10Fields"] = {t: fingerprint(db, t, version)
                                   for t in ("list_prices", "pending_usage")}
            digest = hashlib.sha256()
            for row in db.execute("SELECT origin,device_id,id,cache_write_1h,reasoning,list_price "
                                  "FROM usage_index ORDER BY origin,device_id,id"):
                digest.update(json.dumps(row).encode() + b"\n")
            result["v10Fields"]["projection"] = digest.hexdigest()
            result["coldRows"] = {t: db.execute(f"select count(*) from {t} where chunk_id is not null").fetchone()[0] for t in ("local_facts","mirror_facts")}
            result["chunks"] = db.execute("select count(*) from archive_chunks").fetchone()[0]
        if version >= 12:
            if db.execute("SELECT 1 FROM server_facts LEFT JOIN server_changes USING(rid) WHERE seq IS NULL LIMIT 1").fetchone():
                raise ValueError("Missing change sequence")
            if db.execute("SELECT 1 FROM server_records WHERE occurred_at IS NOT json_extract(payload,'$.occurredAt') LIMIT 1").fetchone():
                raise ValueError("Server time projection mismatch")
            result["coldRows"]["server_facts"] = db.execute("SELECT count(*) FROM server_facts WHERE chunk_id IS NOT NULL").fetchone()[0]
        return result
    finally:
        db.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database", type=Path)
    parser.add_argument("report", type=Path)
    parser.add_argument("--compare", type=Path)
    args = parser.parse_args()
    result = audit(args.database)
    if args.compare:
        baseline = json.loads(args.compare.read_text(encoding="utf-8"))
        original = baseline["tables"]
        differences = [t for t in sorted(original.keys() | result["tables"].keys()) if original.get(t) != result["tables"].get(t)]
        if differences:
            raise SystemExit(f"Logical data differs in {differences}")
        if "v10Fields" in baseline and baseline["v10Fields"] != result.get("v10Fields"):
            raise SystemExit("Price, projection or pending state differs")
        if result["schema"] not in (10, 11, 12) or (result["pageSize"], result["journal"]) != (16384, "wal"):
            raise SystemExit("Expected schema 10, 11 or 12 with 16 KiB pages in WAL mode")
    args.report.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(f'Schema {result["schema"]}, {len(result["tables"])} logical tables verified, {result["bytes"]:,} bytes')


if __name__ == "__main__":
    main()
