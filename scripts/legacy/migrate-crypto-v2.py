#!/usr/bin/env python3
"""One-off: convert pre-envelope ciphertext to the `buzenc:v2:` format.

Builds before envelope encryption stored sensitive values as raw base64 of
`nonce ‖ ciphertext ‖ tag` under AES-256-GCM with key = SHA-256(jwt_secret)
(masking trigger inputs carried a `buzenc:v1:` prefix). The current Manager
does not load those values: they show up as "needs migration" in the
dashboard and are refused with a clear error wherever they are used. This
script converts them in place under a data key it creates (or reuses), so
the Manager can open every value again.

Scope: exactly the surfaces the Manager encrypts (keep in sync with
`crates/manager/src/crypto/status.rs::ENCRYPTED_COLUMNS`):

    secrets.value                               github_connections.token_ciphertext
    pipeline_git_hooks.secret_ciphertext        environment_secret_overrides.value
    hosts.credential_data                       hosts.credential_passphrase
    oidc_settings.client_secret_ciphertext      secret_github_binds.override_value
    jobs.trigger_params (sealed strings inside the JSON)

The data key it writes is AES-256-GCM — the default cipher — because this
script only ships AES. Switch to SM4-GCM (国密) afterwards on the dashboard's
Encryption settings page if you want it; the Manager does that rewrite itself.

Usage (STOP the Manager first):

    # plan only — counts, zero writes
    python3 migrate-crypto-v2.py --db /var/lib/buz/buz.db

    # convert
    BUZ_JWT_SECRET=... python3 migrate-crypto-v2.py --db /var/lib/buz/buz.db --apply

    # Postgres (backup is your job: pg_dump first)
    python3 migrate-crypto-v2.py --pg 'postgres://buz:buz@localhost/buz' --ack-backup --apply

Keys: `--jwt-secret` or BUZ_JWT_SECRET is the secret the OLD Manager ran with
(it derived the old key). `--master-key` or BUZ_MASTER_KEY is the new
`[crypto] master_key` when one is configured; without it the script uses the
same jwt_secret-derived key the Manager falls back to, so the Manager opens
the data key either way.

Dependencies: `pip install cryptography` (Postgres additionally needs
`psycopg[binary]`).
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import json
import os
import secrets
import sqlite3
import sys
import time
from typing import Any

try:
    from cryptography.exceptions import InvalidTag
    from cryptography.hazmat.primitives.ciphers.aead import AESGCM
except ImportError:  # pragma: no cover - operational guidance
    sys.exit("cryptography is required: pip install cryptography")

# ── the three contracts the Manager reads (crypto/aead.rs, crypto/format.rs) ──

KEK_INFO = b"buz-kek-v1"            # HMAC-SHA256(jwt_secret, info) → AES KEK (fallback)
WRAP_KEY_ID = "kek"                 # the key id in a wrapped key's header
V2_PREFIX = "buzenc:v2:"
LEGACY_TRIGGER_PREFIX = "buzenc:v1:"
NONCE_LEN = 12

# (table, column, row-key expression) — same order as the Rust list.
ENCRYPTED_COLUMNS = [
    ("secrets", "value", "id"),
    ("github_connections", "token_ciphertext", "id"),
    ("pipeline_git_hooks", "secret_ciphertext", "id"),
    ("environment_secret_overrides", "value", "environment_id || ':' || secret_id"),
    ("hosts", "credential_data", "id"),
    ("hosts", "credential_passphrase", "id"),
    ("oidc_settings", "client_secret_ciphertext", "CAST(id AS TEXT)"),
    ("secret_github_binds", "override_value", "id"),
]
TRIGGER_PARAMS = ("jobs", "trigger_params", "id")

CREATE_CRYPTO_KEYS = """
CREATE TABLE IF NOT EXISTS crypto_keys (
    id TEXT PRIMARY KEY,
    algorithm TEXT NOT NULL,
    wrapped_key TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active',
    created_by TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    retired_at TEXT
)
"""
CREATE_ONE_ACTIVE_INDEX = (
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_crypto_keys_one_active "
    "ON crypto_keys(status) WHERE status = 'active'"
)


def b64(raw: bytes) -> str:
    return base64.b64encode(raw).decode("ascii")


def unb64(text: str) -> bytes:
    return base64.b64decode(text)


# ── keys ───────────────────────────────────────────────────────────────────

def legacy_key(jwt_secret: str) -> bytes:
    """The pre-envelope key: SHA-256(jwt_secret)."""
    return hashlib.sha256(jwt_secret.encode("utf-8")).digest()


def kek(jwt_secret: str, master_key: str | None) -> bytes:
    """The key-encryption key: HMAC-SHA256(secret, 'buz-kek-v1') where the
    secret is master_key when configured, else jwt_secret (the fallback)."""
    secret = master_key if master_key is not None else jwt_secret
    return hmac.new(secret.encode("utf-8"), KEK_INFO, hashlib.sha256).digest()


def wrap(material: bytes, kek_key: bytes) -> str:
    nonce = os.urandom(NONCE_LEN)
    return V2_PREFIX + f"aes-256-gcm:{WRAP_KEY_ID}:" + b64(nonce + AESGCM(kek_key).encrypt(nonce, material, None))


def unwrap(wrapped: str, kek_key: bytes) -> bytes:
    assert wrapped.startswith(V2_PREFIX), "wrapped key is not in v2 format"
    algorithm, key_id, payload = wrapped[len(V2_PREFIX):].split(":", 2)
    if algorithm != "aes-256-gcm" or key_id != WRAP_KEY_ID:
        raise ValueError(f"unexpected wrapped key header {algorithm}/{key_id}")
    raw = unb64(payload)
    return AESGCM(kek_key).decrypt(raw[:NONCE_LEN], raw[NONCE_LEN:], None)


def seal_v2(dek: bytes, plaintext: str) -> str:
    nonce = os.urandom(NONCE_LEN)
    body = AESGCM(dek).encrypt(nonce, plaintext.encode("utf-8"), None)
    return V2_PREFIX + f"aes-256-gcm:{CURRENT_KEY_ID}:" + b64(nonce + body)


def open_v2(dek: bytes, stored: str) -> str:
    algorithm, key_id, payload = stored[len(V2_PREFIX):].split(":", 2)
    if algorithm != "aes-256-gcm" or key_id != CURRENT_KEY_ID:
        raise ValueError(f"unexpected ciphertext header {algorithm}/{key_id}")
    raw = unb64(payload)
    return AESGCM(dek).decrypt(raw[:NONCE_LEN], raw[NONCE_LEN:], None).decode("utf-8")


def legacy_open(stored: str, old_key: bytes) -> str:
    raw = unb64(stored)
    if len(raw) < NONCE_LEN + 16:
        raise ValueError("too short")
    return AESGCM(old_key).decrypt(raw[:NONCE_LEN], raw[NONCE_LEN:], None).decode("utf-8")


CURRENT_KEY_ID = ""  # set once the data key is chosen (see ensure_data_key)


# ── database access (SQLite and Postgres behind one small facade) ──────────

class Db:
    def __init__(self, conn: Any, dialect: str):
        self.conn = conn
        self.dialect = dialect

    def placeholder(self) -> str:
        return "?" if self.dialect == "sqlite" else "%s"

    def fetchall(self, sql: str, params: tuple = ()) -> list[tuple]:
        cur = self.conn.cursor()
        cur.execute(sql, params)
        return cur.fetchall()

    def fetchone(self, sql: str, params: tuple = ()) -> tuple | None:
        rows = self.fetchall(sql, params)
        return rows[0] if rows else None

    def execute(self, sql: str, params: tuple = ()) -> None:
        self.conn.cursor().execute(sql, params)

    def commit(self) -> None:
        self.conn.commit()

    def rollback(self) -> None:
        self.conn.rollback()


def open_sqlite(path: str) -> Db:
    if not os.path.exists(path):
        sys.exit(f"database not found: {path}")
    conn = sqlite3.connect(path)
    conn.execute("PRAGMA foreign_keys = ON")
    return Db(conn, "sqlite")


def open_postgres(dsn: str) -> Db:
    try:
        import psycopg
    except ImportError:  # pragma: no cover - operational guidance
        sys.exit("psycopg is required for Postgres: pip install 'psycopg[binary]'")
    return Db(psycopg.connect(dsn), "postgres")


# ── inventory ──────────────────────────────────────────────────────────────

def inventory(db: Db) -> list[tuple[str, int]]:
    counts = []
    for table, column, _ in ENCRYPTED_COLUMNS:
        n = db.fetchone(
            f"SELECT COUNT(*) FROM {table} WHERE {column} IS NOT NULL AND {column} != '' "
            f"AND {column} NOT LIKE '{V2_PREFIX}%'"
        )[0]
        if n:
            counts.append((f"{table}.{column}", n))
    jobs = db.fetchone(
        f"SELECT COUNT(*) FROM {TRIGGER_PARAMS[0]} WHERE {TRIGGER_PARAMS[1]} LIKE '%{LEGACY_TRIGGER_PREFIX}%'"
    )[0]
    if jobs:
        counts.append((f"{TRIGGER_PARAMS[0]}.{TRIGGER_PARAMS[1]}", jobs))
    return counts


def ensure_data_key(db: Db, kek_key: bytes, created_at: str) -> bytes:
    """Return the active AES data key's material, creating the first key on a
    database that has none. SM4 keys are refused: this script ships AES only."""
    global CURRENT_KEY_ID
    db.execute(CREATE_CRYPTO_KEYS)
    db.execute(CREATE_ONE_ACTIVE_INDEX)
    row = db.fetchone("SELECT id, algorithm, wrapped_key FROM crypto_keys WHERE status = 'active'")
    if row:
        key_id, algorithm, wrapped = row
        if algorithm != "aes-256-gcm":
            sys.exit(
                f"the active data key uses {algorithm}; this script only writes AES-256-GCM. "
                "Switch to AES-256-GCM on the Encryption settings page first."
            )
        CURRENT_KEY_ID = key_id
        return unwrap(wrapped, kek_key)
    CURRENT_KEY_ID = "dk_" + secrets.token_hex(8)
    material = secrets.token_bytes(32)
    db.execute(
        "INSERT INTO crypto_keys (id, algorithm, wrapped_key, status, created_by, created_at) "
        f"VALUES ({db.placeholder()}, 'aes-256-gcm', {db.placeholder()}, 'active', "
        f"'migration-script', {db.placeholder()})",
        (CURRENT_KEY_ID, wrap(material, kek_key), created_at),
    )
    return material


def walk(value: Any, convert) -> Any:
    if isinstance(value, dict):
        return {k: walk(v, convert) for k, v in value.items()}
    if isinstance(value, list):
        return [walk(v, convert) for v in value]
    if isinstance(value, str) and value.startswith(LEGACY_TRIGGER_PREFIX):
        return convert(value[len(LEGACY_TRIGGER_PREFIX):])
    return value


def convert(db: Db, old_key: bytes, dek: bytes) -> dict[str, int]:
    done: dict[str, int] = {}
    ph = db.placeholder()
    for table, column, key_expr in ENCRYPTED_COLUMNS:
        rows = db.fetchall(
            f"SELECT {key_expr}, {column} FROM {table} WHERE {column} IS NOT NULL AND {column} != '' "
            f"AND {column} NOT LIKE '{V2_PREFIX}%'"
        )
        for row_key, stored in rows:
            plaintext = legacy_open(stored, old_key)
            fresh = seal_v2(dek, plaintext)
            assert open_v2(dek, fresh) == plaintext
            db.execute(f"UPDATE {table} SET {column} = {ph} WHERE {key_expr} = {ph}", (fresh, row_key))
        if rows:
            done[f"{table}.{column}"] = len(rows)

    table, column, key_expr = TRIGGER_PARAMS
    rows = db.fetchall(
        f"SELECT {key_expr}, {column} FROM {table} WHERE {column} LIKE '%{LEGACY_TRIGGER_PREFIX}%'"
    )
    for row_key, stored in rows:
        document = json.loads(stored)

        def convert_one(blob: str, _dek: bytes = dek) -> str:
            plaintext = legacy_open(blob, old_key)
            fresh = seal_v2(_dek, plaintext)
            assert open_v2(_dek, fresh) == plaintext
            return fresh

        updated = json.dumps(walk(document, convert_one))
        # verify before writing: every sealed string must open under the new key
        walk(json.loads(updated), lambda s: open_v2(dek, s) if s.startswith(V2_PREFIX) else s)
        db.execute(f"UPDATE {table} SET {column} = {ph} WHERE {key_expr} = {ph}", (updated, row_key))
    if rows:
        done[f"{table}.{column}"] = len(rows)
    return done


def sqlite_backup(path: str) -> str:
    backup = f"{path}.pre-crypto-migrate-{time.strftime('%Y%m%dT%H%M%SZ', time.gmtime())}-{secrets.token_hex(2)}"
    dst = sqlite3.connect(backup)
    src = sqlite3.connect(path)
    with dst:
        src.backup(dst)
    dst.close()
    src.close()
    return backup


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--db", help="SQLite database file (stop the Manager first)")
    target.add_argument("--pg", help="Postgres DSN")
    parser.add_argument("--jwt-secret", default=os.environ.get("BUZ_JWT_SECRET"), help="the OLD Manager's jwt_secret (or BUZ_JWT_SECRET)")
    parser.add_argument("--master-key", default=os.environ.get("BUZ_MASTER_KEY"), help="[crypto] master_key when configured (or BUZ_MASTER_KEY)")
    parser.add_argument("--apply", action="store_true", help="convert; without it only the plan is printed")
    parser.add_argument("--ack-backup", action="store_true", help="Postgres only: confirm a pg_dump backup exists")
    args = parser.parse_args()

    if not args.jwt_secret:
        sys.exit("--jwt-secret or BUZ_JWT_SECRET is required (the old Manager's secret)")
    if args.pg and args.apply and not args.ack_backup:
        sys.exit("Postgres: pass --ack-backup after taking a pg_dump backup")

    db = open_postgres(args.pg) if args.pg else open_sqlite(args.db)
    try:
        counts = inventory(db)
        total = sum(n for _, n in counts)
        print(f"[plan] {total} pre-envelope value(s) found")
        for surface, n in counts:
            print(f"[plan]   {surface:<44} {n:>5}")
        if total == 0 and not args.apply:
            print("[plan] nothing to convert")
            return 0
        if not args.apply:
            print("[plan] nothing written — re-run with --apply to convert")
            return 0

        backup = sqlite_backup(args.db) if args.db else None
        if backup:
            print(f"[apply] snapshot: {backup}")

        created_at = time.strftime("%Y-%m-%d %H:%M:%S", time.gmtime())
        kek_key = kek(args.jwt_secret, args.master_key)
        dek = ensure_data_key(db, kek_key, created_at)
        done = convert(db, legacy_key(args.jwt_secret), dek)
        db.commit()

        remaining = inventory(db)
        print(f"[apply] converted {sum(done.values())} value(s) under data key {CURRENT_KEY_ID}:")
        for surface, n in done.items():
            print(f"[apply]   {surface:<44} {n:>5}")
        if remaining:
            print("[apply] WARNING: pre-envelope values remain:", remaining)
            return 2
        print("[apply] every stored value is now buzenc:v2 — start the Manager")
        return 0
    except Exception as error:  # noqa: BLE001 - one clear message beats a traceback here
        db.rollback()
        print(f"[apply] FAILED, rolled back, nothing written: {error!r}")
        if isinstance(error, InvalidTag):
            print("        the jwt_secret does not match this database's old key")
        return 1
    finally:
        db.conn.close()


if __name__ == "__main__":
    sys.exit(main())
