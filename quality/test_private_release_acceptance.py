"""An update file may be visible before the daemon commits its signed receipt."""
from contextlib import nullcontext
import base64
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch

import private_release_acceptance as drill


class VerifiedStage(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        data = self.root / "data"
        data.mkdir()
        self.staged = data / ("update.exe" if os.name == "nt" else "update.bin")
        self.staged.write_bytes(b"fixture")
        self.db = sqlite3.connect(data / "office.db", isolation_level=None)
        self.addCleanup(self.db.close)
        self.db.execute("pragma journal_mode=wal")
        self.db.execute("create table kv(k text primary key, v text)")
        self.db.execute("insert into kv values('man','false')")
        self.env = {"APOLLO_OFFICE_UPDATE_DIR": str(self.root),
                    "APOLLO_OFFICE_UPDATE_PUBKEY": "a" * 64}
        sha = drill.checksum(self.staged)
        self.manifest = {"v": "0.10.16", "source_commit": "b" * 40,
                         "format": "apollo-office.private/v1", "repository": "croquete1/ApolloOffice",
                         "files": {drill.ASSET: sha, drill.OTHER: "c" * 64},
                         "sizes": {drill.ASSET: 7, drill.OTHER: 8}}
        raw = json.dumps(self.manifest).encode()
        (self.root / "latest.json").write_bytes(raw)
        (self.root / "latest.json.sig").write_bytes(b"fixture-signature")
        channel = f"dir:{self.root}\n{'a' * 64}"
        self.receipt = {"ready": "0.10.16", "latest": "0.10.16", "sha": sha,
                        "latest_manifest_sha256": hashlib.sha256(raw).hexdigest(),
                        "manifest_body": base64.b64encode(raw).decode(),
                        "manifest_sig": "fixture-signature",
                        "channel": hashlib.sha256(channel.encode()).hexdigest()}

    def store(self, receipt):
        self.db.execute("insert or replace into kv values('upd',?)", (json.dumps(receipt),))

    def test_automatic_update_waits_for_commit_before_reading_the_visible_stage(self):
        class Observed(Exception):
            pass

        def wait(predicate, label, timeout=40):
            if label == "initial startup":
                return
            self.assertEqual(timeout, 100)
            self.assertFalse(predicate())
            self.store({"latest": self.receipt["latest"]})
            self.db.execute("begin immediate")
            self.store(self.receipt)
            self.assertFalse(predicate())
            checked.assert_not_called()
            self.db.commit()
            self.assertTrue(predicate())

        def stop(port, cookie, operation, status):
            self.assertEqual((operation, status), ("apply", 409))
            checked.assert_called_once_with(self.staged)
            raise Observed

        with (patch.object(drill, "service", return_value=nullcontext()),
              patch.object(drill, "login", return_value="test"),
              patch.object(drill, "wait_until", side_effect=wait),
              patch.object(drill, "update", side_effect=stop),
              patch.object(drill, "checksum", wraps=drill.checksum) as checked,
              self.assertRaises(Observed)):
            drill.apply(None, self.root, self.env, 0, self.manifest, True)

    def test_receipt_requires_the_exact_signed_pair_channel_and_executable(self):
        proof = drill.stage_proof(self.env, self.manifest)
        self.assertEqual(proof, self.receipt)
        for field in proof:
            with self.subTest(field=field), patch.object(drill, "checksum") as checked:
                self.store({**self.receipt, field: "another"})
                with self.assertRaisesRegex(ValueError, "wrong staged receipt"):
                    drill.confirmed_stage(self.db, self.staged, proof)
                checked.assert_not_called()
        self.store(self.receipt)
        self.assertTrue(drill.confirmed_stage(self.db, self.staged, proof))
        self.staged.write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "stage checksum mismatch"):
            drill.confirmed_stage(self.db, self.staged, proof)

    def test_loss_of_the_receipt_during_read_is_fatal(self):
        proof = drill.stage_proof(self.env, self.manifest)
        self.store(self.receipt)

        def lost(_path):
            self.db.execute("delete from kv where k='upd'")
            return self.receipt["sha"]

        with patch.object(drill, "checksum", side_effect=lost), self.assertRaisesRegex(ValueError, "receipt lost"):
            drill.confirmed_stage(self.db, self.staged, proof)

    def test_invalid_receipt_or_unreadable_file_never_becomes_a_retry(self):
        self.db.execute("insert into kv values('upd',?)", ('{"ready":"a","ready":"b"}',))
        with self.assertRaisesRegex(ValueError, "duplicate JSON"):
            drill.confirmed_stage(self.db, self.staged, self.receipt)
        self.store(self.receipt)
        with patch.object(drill, "checksum", side_effect=PermissionError), self.assertRaises(PermissionError):
            drill.confirmed_stage(self.db, self.staged, self.receipt)

    def test_changed_manifest_and_excess_signature_bytes_stop_before_launch(self):
        changed = dict(self.manifest, sizes={drill.ASSET: 8, drill.OTHER: 9})
        with self.assertRaisesRegex(ValueError, "package changed"):
            drill.stage_proof(self.env, changed)
        (self.root / "latest.json.sig").write_bytes(b"a" * 4097)
        with self.assertRaisesRegex(ValueError, "metadata size"):
            drill.stage_proof(self.env, self.manifest)

    def test_manual_update_rechecks_the_replacement_after_corruption(self):
        class Applied(Exception):
            pass

        def update(_port, _cookie, operation, status=200):
            calls.append((operation, status))
            if operation == "check":
                self.staged.write_bytes(b"fixture")
                if len(calls) == 4 and missing:
                    self.db.execute("delete from kv where k='upd'")
                return {"ok": True}
            if status == 200:
                raise Applied

        for missing in (True, False):
            with self.subTest(missing=missing):
                calls = []
                self.store(self.receipt)
                with (patch.object(drill, "service", return_value=nullcontext()),
                      patch.object(drill, "wait_until"),
                      patch.object(drill, "login", return_value="test"),
                      patch.object(drill, "request", return_value=(200, None, None)),
                      patch.object(drill, "update", side_effect=update)):
                    if missing:
                        with self.assertRaisesRegex(ValueError, "unconfirmed replacement"):
                            drill.apply(None, self.root, self.env, 0, self.manifest, False)
                    else:
                        with self.assertRaises(Applied):
                            drill.apply(None, self.root, self.env, 0, self.manifest, False)
                expected = [("check", 200), ("apply", 409), ("apply", 409), ("check", 200)]
                if not missing:
                    expected.append(("apply", 200))
                self.assertEqual(calls, expected)
