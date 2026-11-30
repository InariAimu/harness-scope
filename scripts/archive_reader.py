"""Read v10 logical records with Python SQLite, including verified cold slots."""
import ctypes
import ctypes.util
from functools import lru_cache
import hashlib
import json
from pathlib import Path
import shutil
import struct


@lru_cache(maxsize=1)
def _decoder():
    try:
        from compression.zstd import decompress
        return decompress
    except ImportError:
        try:
            from zstandard import ZstdDecompressor
            return ZstdDecompressor().decompress
        except ImportError:
            pass
    name = ctypes.util.find_library("zstd")
    if not name and shutil.which("git"):
        # Git for Windows distributes libzstd alongside its MinGW libraries.
        for parent in Path(shutil.which("git")).resolve().parents:
            candidate = parent / "mingw64/bin/libzstd.dll"
            if candidate.is_file():
                name = str(candidate)
                break
    if not name:
        raise RuntimeError("Reading cold records requires Python 3.14, zstandard or libzstd")
    lib = ctypes.CDLL(name)
    lib.ZSTD_getFrameContentSize.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
    lib.ZSTD_getFrameContentSize.restype = ctypes.c_ulonglong
    lib.ZSTD_decompress.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_size_t]
    lib.ZSTD_decompress.restype = ctypes.c_size_t

    def decode(frame):
        size = lib.ZSTD_getFrameContentSize(frame, len(frame))
        if size > 0x7fffffff:
            raise ValueError("Invalid archive size")
        buf = ctypes.create_string_buffer(size)
        if lib.ZSTD_decompress(buf, size, frame, len(frame)) != size:
            raise ValueError("Invalid compressed frame")
        return buf.raw
    return decode


def observation_text(payload):
    return payload if isinstance(payload, str) else _decoder()(payload).decode()


def register(connection):
    @lru_cache(maxsize=16)
    def unpack(frame, digest, size, count):
        raw = _decoder()(frame)
        if len(raw) != size or hashlib.sha256(raw).digest() != digest or not 1 <= count <= 256:
            raise ValueError("Archive checksum or count mismatch")
        pos = 0
        rows = []
        for _ in range(count):
            length, = struct.unpack_from("<I", raw, pos)
            pos += 4
            rows.append(raw[pos:pos + length])
            pos += length
        if pos != size:
            raise ValueError("Archive framing mismatch")
        return rows

    def payload(frame, digest, size, count, slot, device, record, revision):
        if not 0 <= slot < count:
            raise ValueError("Invalid archive slot")
        raw = unpack(frame, digest, size, count)[slot]
        identity = json.loads(raw)
        if (identity["deviceId"], identity["id"], identity["revision"]) != (device, record, revision):
            raise ValueError("Archive identity mismatch")
        return raw.decode()

    connection.create_function("archive_payload", 8, payload, deterministic=True)
    connection.create_function("observation_text", 1, observation_text, deterministic=True)
