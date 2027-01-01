"""Tests for the one-off migration script. stdlib `unittest` only:

    python3 -I -m unittest scripts/legacy/tests/test_migrate_crypto_v2.py

or

    python3 scripts/legacy/tests/test_migrate_crypto_v2.py

Covers the three contracts the Manager relies on (KEK derivation, wrapped-key
format, ciphertext format) in both directions — script → Manager through
`crates/manager/tests/fixtures/legacy_migration_fixture.json` (the Rust
test opens it), Manager → script through `rust_vectors.json` (produced by
the Manager, unwrapped here) — plus a full run on a synthetic legacy
database, the rollback on a wrong secret, and the refusal on an SM4 key.
"""

from __future__ import annotations

import base64
import contextlib
import hashlib
import hmac
import importlib.util
import io
import json
import os
import sqlite3
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SCRIPT = HERE.parent / "migrate-crypto-v2.py"

spec = importlib.util.spec_from_file_location("migrate_crypto_v2", SCRIPT)
m = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(m)

JWT = "test-secret-0123456789-abcdefghijklmnop"
MASTER = "m" * 64

SCHEMA = """
CREATE TABLE pipelines (id TEXT PRIMARY KEY, name TEXT NOT NULL, trigger_type TEXT NOT NULL DEFAULT 'manual', runner_labels TEXT NOT NULL DEFAULT '[]', input_defs TEXT NOT NULL DEFAULT '[]', is_active INTEGER NOT NULL DEFAULT 1, team_id TEXT NOT NULL DEFAULT '');
CREATE TABLE secrets (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, value TEXT NOT NULL DEFAULT '', owner_group TEXT NOT NULL DEFAULT '', team_shared INTEGER NOT NULL DEFAULT 0, kind TEXT NOT NULL DEFAULT 'generic', updated_at TEXT NOT NULL DEFAULT (datetime('now')), team_id TEXT NOT NULL DEFAULT '');
CREATE TABLE hosts (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, host TEXT NOT NULL, port INTEGER NOT NULL DEFAULT 22, username TEXT NOT NULL, credential_type TEXT NOT NULL DEFAULT 'vault', credential_data TEXT NOT NULL DEFAULT '', credential_passphrase TEXT NOT NULL DEFAULT '', labels TEXT NOT NULL DEFAULT '[]', created_at TEXT NOT NULL DEFAULT (datetime('now')), updated_at TEXT NOT NULL DEFAULT (datetime('now')));
CREATE TABLE jobs (id TEXT PRIMARY KEY, pipeline_id TEXT NOT NULL REFERENCES pipelines(id), status TEXT NOT NULL DEFAULT 'queued', trigger_params TEXT);
CREATE TABLE github_connections (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, api_base_url TEXT NOT NULL DEFAULT 'https://api.github.com', token_ciphertext TEXT NOT NULL);
CREATE TABLE pipeline_git_hooks (id TEXT PRIMARY KEY, pipeline_id TEXT NOT NULL, label TEXT NOT NULL DEFAULT '', provider TEXT NOT NULL, hook_key TEXT NOT NULL UNIQUE, secret_ciphertext TEXT NOT NULL);
CREATE TABLE environments (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, slug TEXT NOT NULL UNIQUE, description TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL DEFAULT (datetime('now')), updated_at TEXT NOT NULL DEFAULT (datetime('now')));
CREATE TABLE environment_secret_overrides (environment_id TEXT NOT NULL REFERENCES environments(id) ON DELETE CASCADE, secret_id TEXT NOT NULL REFERENCES secrets(id) ON DELETE CASCADE, value TEXT NOT NULL, updated_at TEXT NOT NULL DEFAULT (datetime('now')), PRIMARY KEY (environment_id, secret_id));
CREATE TABLE oidc_settings (id INTEGER PRIMARY KEY CHECK (id = 1), enabled INTEGER NOT NULL DEFAULT 0, issuer TEXT NOT NULL DEFAULT '', client_id TEXT NOT NULL DEFAULT '', client_secret_ciphertext TEXT NOT NULL DEFAULT '', redirect_uri_override TEXT, scopes_json TEXT NOT NULL DEFAULT '[]', auto_provision INTEGER NOT NULL DEFAULT 1, updated_by TEXT NOT NULL DEFAULT '', updated_at TEXT NOT NULL DEFAULT (datetime('now')));
CREATE TABLE github_repos (id TEXT PRIMARY KEY, connection_id TEXT NOT NULL REFERENCES github_connections(id) ON DELETE CASCADE, owner TEXT NOT NULL, repo TEXT NOT NULL);
CREATE TABLE secret_github_binds (id TEXT PRIMARY KEY, secret_id TEXT NOT NULL REFERENCES secrets(id) ON DELETE CASCADE, repo_id TEXT NOT NULL REFERENCES github_repos(id) ON DELETE CASCADE, override_value TEXT, last_status TEXT NOT NULL DEFAULT 'pending', last_op TEXT NOT NULL DEFAULT 'push', last_error TEXT NOT NULL DEFAULT '', UNIQUE(secret_id, repo_id));
INSERT INTO pipelines (id, name, team_id) VALUES ('p1', 'legacy', 'team-1');
INSERT INTO github_repos (id, connection_id, owner, repo) VALUES ('r1', 'g1', 'acme', 'app');
INSERT INTO environments (id, name, slug) VALUES ('e1', 'prod', 'prod');
"""

# The plaintexts every surface gets — the test reads them back after the run.
VALUES = {
    ("secrets", "INSERT INTO secrets (id, name, value, team_id) VALUES ('s1','LEGACY_ONE',?, 'team-1')"): "legacy-secret-value",
    ("hosts", "INSERT INTO hosts (id, name, host, username, credential_data, credential_passphrase) VALUES ('h1','h1','10.0.0.9','root',?,?)"): None,  # two values
    ("github_connections", "INSERT INTO github_connections (id, name, token_ciphertext) VALUES ('g1','gh',?)"): "ghp_old",
    ("secret_github_binds", "INSERT INTO secret_github_binds (id, secret_id, repo_id, override_value) VALUES ('b1','s1','r1',?)"): "override",
    ("environment_secret_overrides", "INSERT INTO environment_secret_overrides (environment_id, secret_id, value) VALUES ('e1','s1',?)"): "env-override",
    ("oidc_settings", "INSERT INTO oidc_settings (id, enabled, issuer, client_id, client_secret_ciphertext) VALUES (1,1,'https://idp','cid',?)"): "oidc-secret",
    ("pipeline_git_hooks", "INSERT INTO pipeline_git_hooks (id, pipeline_id, provider, hook_key, secret_ciphertext) VALUES ('hk1','p1','github','k1',?)"): "hook-secret",
}


# (table, column, WHERE) → plaintext to read back after the conversion.
EXPECT = {
    ("secrets", "value", "id='s1'"): "legacy-secret-value",
    ("hosts", "credential_data", "id='h1'"): "-----KEY-----",
    ("hosts", "credential_passphrase", "id='h1'"): "pp",
    ("github_connections", "token_ciphertext", "id='g1'"): "ghp_old",
    ("secret_github_binds", "override_value", "id='b1'"): "override",
    ("environment_secret_overrides", "value", "environment_id='e1'"): "env-override",
    ("oidc_settings", "client_secret_ciphertext", "id=1"): "oidc-secret",
    ("pipeline_git_hooks", "secret_ciphertext", "id='hk1'"): "hook-secret",
}


def legacy_blob(plaintext: str, secret: str = JWT) -> str:
    nonce = os.urandom(12)
    body = m.AESGCM(m.legacy_key(secret)).encrypt(nonce, plaintext.encode("utf-8"), None)
    return base64.b64encode(nonce + body).decode()


def build_legacy_db(path: str, secret: str = JWT) -> None:
    conn = sqlite3.connect(path)
    conn.executescript(SCHEMA)
    for (table, sql), plaintext in VALUES.items():
        if table == "hosts":
            conn.execute(sql, (legacy_blob("-----KEY-----", secret), legacy_blob("pp", secret)))
        else:
            conn.execute(sql, (legacy_blob(plaintext, secret),))
    params = json.dumps({"PLAIN": "x", "MASKED": m.LEGACY_TRIGGER_PREFIX + legacy_blob("masked", secret),
                         "nested": {"inner": m.LEGACY_TRIGGER_PREFIX + legacy_blob("inner", secret)}})
    conn.execute("INSERT INTO jobs (id, pipeline_id, status, trigger_params) VALUES ('j1','p1','success',?)", (params,))
    conn.commit()
    conn.close()


def run(*argv: str, env: dict | None = None) -> tuple[int, str]:
    out = io.StringIO()
    with mock.patch.dict(os.environ, env or {}, clear=True), \
         mock.patch.object(sys, "argv", ["migrate-crypto-v2.py", *argv]), \
         contextlib.redirect_stdout(out):
        code = m.main()
    return code, out.getvalue()


class Contracts(unittest.TestCase):
    def test_kek_matches_the_manager_derivation_for_both_sources(self):
        # Mirrors `Algorithm::Aes256Gcm.kdf(secret, b"buz-kek-v1")`: pinned on
        # the Rust side by the fixture test; here against a hand-rolled HMAC.
        for secret in (JWT, MASTER):
            self.assertEqual(m.kek(JWT, secret if secret == MASTER else None),
                             hmac.new(secret.encode(), b"buz-kek-v1", hashlib.sha256).digest())
        self.assertEqual(m.kek(JWT, None), m.kek(JWT, None))

    def test_manager_vectors_unwrap_and_open(self):
        """Manager → script: keys and values the Manager produced open here."""
        vec = json.loads((HERE / "rust_vectors.json").read_text())
        dek = m.unwrap(vec["WRAPPED"], m.kek(vec["jwt_secret"], None))
        self.assertEqual(len(dek), 32)
        m.CURRENT_KEY_ID = vec["SEALED"].split(":")[3]
        self.assertEqual(m.open_v2(dek, vec["SEALED"]), "rust-sealed-payload")
        dek = m.unwrap(vec["WRAPPED_MASTER"], m.kek(vec["jwt_secret"], vec["master_key"]))
        m.CURRENT_KEY_ID = vec["SEALED_MASTER"].split(":")[3]
        self.assertEqual(m.open_v2(dek, vec["SEALED_MASTER"]), "rust-sealed-with-master")

    def test_committed_fixture_is_self_consistent(self):
        """Script → Manager: the committed fixture still decrypts with the
        current script (so the Rust test never opens a stale artifact)."""
        fixture = json.loads((REPO / "crates/manager/tests/fixtures/legacy_migration_fixture.json").read_text())
        for case in ("fallback_kek", "master_key_kek"):
            item = fixture[case]
            dek = m.unwrap(item["key_row"]["wrapped_key"], bytes.fromhex(item["kek_hex"]))
            m.CURRENT_KEY_ID = item["key_row"]["id"]
            for sample in item["samples"]:
                self.assertEqual(m.open_v2(dek, sample["ciphertext"]), sample["plaintext"])
        self.assertEqual(m.kek(JWT, None).hex(), fixture["fallback_kek"]["kek_hex"])
        self.assertEqual(m.kek(JWT, MASTER).hex(), fixture["master_key_kek"]["kek_hex"])


class EndToEnd(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.db_path = os.path.join(self.tmp.name, "buz.db")
        build_legacy_db(self.db_path)
        self.env = {"BUZ_JWT_SECRET": JWT}

    def tearDown(self):
        self.tmp.cleanup()

    def count_legacy(self) -> int:
        db = m.open_sqlite(self.db_path)
        try:
            return sum(n for _, n in m.inventory(db))
        finally:
            db.conn.close()

    def test_plan_writes_nothing(self):
        code, out = run("--db", self.db_path, env=self.env)
        self.assertEqual(code, 0)
        self.assertIn("9 pre-envelope value(s)", out)
        self.assertIn("nothing written", out)
        self.assertEqual(self.count_legacy(), 9)
        self.assertFalse(any(name.startswith("buz.db.pre-crypto-migrate") for name in os.listdir(self.tmp.name)))

    def test_apply_converts_every_surface_and_creates_the_key(self):
        code, out = run("--db", self.db_path, "--apply", env=self.env)
        self.assertEqual(code, 0, out)
        self.assertIn("converted 9 value(s)", out)
        self.assertIn("every stored value is now buzenc:v2", out)
        self.assertEqual(self.count_legacy(), 0)
        # exactly one snapshot beside the database
        snapshots = [n for n in os.listdir(self.tmp.name) if n.startswith("buz.db.pre-crypto-migrate")]
        self.assertEqual(len(snapshots), 1)

        db = m.open_sqlite(self.db_path)
        try:
            rows = db.fetchall("SELECT id, algorithm, wrapped_key, status, created_by FROM crypto_keys")
            self.assertEqual(len(rows), 1)
            key_id, algorithm, wrapped, status, created_by = rows[0]
            self.assertEqual((algorithm, status, created_by), ("aes-256-gcm", "active", "migration-script"))
            self.assertTrue(key_id.startswith("dk_") and len(key_id) == 19)
            dek = m.unwrap(wrapped, m.kek(JWT, None))
            m.CURRENT_KEY_ID = key_id
            def open_(stored: str) -> str:
                return m.open_v2(dek, stored)

            for (table, column, where), plaintext in EXPECT.items():
                stored = db.fetchone(f"SELECT {column} FROM {table} WHERE {where}")[0]
                self.assertTrue(stored.startswith(m.V2_PREFIX), f"{table}.{column} not converted")
                self.assertEqual(open_(stored), plaintext)
            params = json.loads(db.fetchone("SELECT trigger_params FROM jobs")[0])
            self.assertEqual(params["PLAIN"], "x")
            self.assertEqual(open_(params["MASKED"]), "masked")
            self.assertEqual(open_(params["nested"]["inner"]), "inner")
        finally:
            db.conn.close()

        # A second run is a no-op and mints no second key.
        code, out = run("--db", self.db_path, "--apply", env=self.env)
        self.assertEqual(code, 0)
        self.assertIn("converted 0 value(s)", out)
        db = m.open_sqlite(self.db_path)
        try:
            self.assertEqual(db.fetchone("SELECT COUNT(*) FROM crypto_keys")[0], 1)
        finally:
            db.conn.close()

    def test_master_key_wraps_the_new_data_key(self):
        code, _ = run("--db", self.db_path, "--apply", env={**self.env, "BUZ_MASTER_KEY": MASTER})
        self.assertEqual(code, 0)
        db = m.open_sqlite(self.db_path)
        try:
            wrapped = db.fetchone("SELECT wrapped_key FROM crypto_keys")[0]
        finally:
            db.conn.close()
        # Opens under the master-key KEK, not under the jwt fallback.
        self.assertEqual(len(m.unwrap(wrapped, m.kek(JWT, MASTER))), 32)
        with self.assertRaises(m.InvalidTag):
            m.unwrap(wrapped, m.kek(JWT, None))

    def test_wrong_secret_rolls_back_and_leaves_no_key(self):
        code, out = run("--db", self.db_path, "--apply", env={"BUZ_JWT_SECRET": "wrong-secret"})
        self.assertEqual(code, 1)
        self.assertIn("rolled back, nothing written", out)
        self.assertIn("does not match this database", out)
        self.assertEqual(self.count_legacy(), 9)
        db = m.open_sqlite(self.db_path)
        try:
            # the table exists (DDL is not transactional in sqlite's
            # autocommit sense here) but holds no key
            self.assertEqual(db.fetchone("SELECT COUNT(*) FROM crypto_keys")[0], 0)
        finally:
            db.conn.close()

    def test_refuses_an_sm4_active_key(self):
        # A database whose Manager already switched to SM4: the script ships
        # AES only and must say so instead of writing an AES key beside it.
        db = m.open_sqlite(self.db_path)
        db.execute(m.CREATE_CRYPTO_KEYS)
        db.execute(
            "INSERT INTO crypto_keys (id, algorithm, wrapped_key, status, created_at) "
            "VALUES ('dk_x','sm4-gcm','buzenc:v2:sm4-gcm:kek:AAAA','active','2027-01-01 00:00:00')"
        )
        db.commit()
        db.conn.close()
        with self.assertRaises(SystemExit) as ctx:
            run("--db", self.db_path, "--apply", env=self.env)
        self.assertIn("only writes AES-256-GCM", str(ctx.exception))
        # Nothing was converted.
        self.assertEqual(self.count_legacy(), 9)

    def test_missing_secret_is_refused(self):
        with self.assertRaises(SystemExit) as ctx:
            run("--db", self.db_path, env={})
        self.assertIn("BUZ_JWT_SECRET", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
