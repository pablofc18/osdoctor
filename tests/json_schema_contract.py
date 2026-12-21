#!/usr/bin/env python3
"""Issue #61: validate schemas and generated selections against the real CLI."""

import copy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from jsonschema import Draft202012Validator

ROOT = Path(__file__).resolve().parents[1]
BINARY = Path(sys.argv.pop(1)).resolve()


def schema(name):
    with (ROOT / "schemas" / f"{name}-v1.schema.json").open() as source:
        value = json.load(source)
    Draft202012Validator.check_schema(value)
    return Draft202012Validator(value)


class JsonContract(unittest.TestCase):
    def run_cli(self, *args):
        env = os.environ.copy()
        env.update(HOME=self.home, XDG_CONFIG_HOME=self.home)
        env.pop("WAYBAR_CONFIG_DIR", None)
        return subprocess.run([BINARY, *args], env=env, capture_output=True, timeout=90)

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="osdoctor-json-contract-")
        self.addCleanup(self.temp.cleanup)
        self.home = self.temp.name
        self.report_schema = schema("report")
        self.list_schema = schema("checks")

    def check_report(self, output, registry, selected, explain=False, strict=False):
        self.assertIn(output.returncode, (0, 1, 2), output.stderr)
        report = json.loads(output.stdout)
        self.report_schema.validate(report)
        self.assertEqual(list(report)[:3], ["status", "summary", "groups"])
        self.assertEqual(list(report["summary"])[:4], ["ok", "warn", "fail", "skip"])
        expected_groups = list(dict.fromkeys(row["group"] for row in registry if row["id"] in selected))
        self.assertEqual([group["name"] for group in report["groups"]], expected_groups)
        known = {row["id"]: row["group"] for row in registry}
        counts = dict.fromkeys(("ok", "warn", "fail", "skip"), 0)
        actual = []
        for group in report["groups"]:
            self.assertEqual(list(group)[:2], ["name", "checks"])
            for row in group["checks"]:
                self.assertEqual(list(row)[:3], ["id", "status", "message"])
                self.assertIn(row["id"], known)
                self.assertEqual(known[row["id"]], group["name"])
                actual.append(row["id"])
                counts[row["status"]] += 1
                if "detail" in row:
                    self.assertTrue(row["detail"])
                if "explain" in row:
                    self.assertTrue(explain)
                    self.assertIn(row["status"], ("warn", "fail"))
                    self.assertTrue(row["explain"])
                if explain and row["status"] in ("warn", "fail"):
                    self.assertIn("explain", row)
        self.assertCountEqual(actual, selected)
        self.assertEqual(len(actual), len(set(actual)))
        for status, count in counts.items():
            self.assertEqual(report["summary"][status], count)
        severity = "fail" if counts["fail"] else "warn" if counts["warn"] else "ok"
        self.assertEqual(report["status"], severity)
        expected_exit = 2 if counts["fail"] or (strict and counts["warn"]) else 1 if counts["warn"] else 0
        self.assertEqual(output.returncode, expected_exit)
        return report

    def test_real_cli_contract(self):
        listing = self.run_cli("checks", "--json")
        self.assertEqual(listing.returncode, 0, listing.stderr)
        listed = json.loads(listing.stdout)
        self.list_schema.validate(listed)
        self.assertEqual(list(listed)[:1], ["checks"])
        registry = listed["checks"]
        self.assertTrue(registry)
        for item in registry:
            self.assertEqual(list(item)[:3], ["id", "group", "description"])
        ids = [row["id"] for row in registry]
        self.assertEqual(len(ids), len(set(ids)))

        for selected in (ids, ids[::2], ids[1::2]):
            args = ["scan", "--json", "--only", ",".join(reversed(selected))]
            self.check_report(self.run_cli(*args), registry, selected)
        report = self.check_report(self.run_cli("scan", "--json", "--explain"), registry, ids, explain=True)

        # Thresholds force each severity on the real root-disk-space check.
        config = Path(self.home) / "thresholds.toml"
        fs = os.statvfs("/")
        threshold = fs.f_bavail * fs.f_frsize // (1024 ** 3) + 2
        for status, warn, fail in (("ok", 0, 0), ("warn", threshold, 0), ("fail", threshold, threshold)):
            config.write_text(f"[thresholds]\ndisk_warn_gb = {warn}\ndisk_fail_gb = {fail}\n")
            args = ["scan", "--json", "--only", "root-disk-space,tmp-writable", "--config", str(config), "--explain"]
            for strict in (False, True):
                output = self.run_cli(*args, *(["--strict"] if strict else []))
                result = self.check_report(output, registry, ["root-disk-space", "tmp-writable"], explain=True, strict=strict)
                self.assertEqual(result["status"], status)

        off = Path(self.home) / "off.toml"
        off.write_text("[checks]\n" + "".join(f'{item} = \"off\"\n' for item in ids))
        empty = self.run_cli("scan", "--json", "--config", str(off))
        self.assertEqual(empty.returncode, 3)
        self.assertEqual(empty.stdout, b"")
        self.assertIn(b"no checks ran", empty.stderr)

        broken = copy.deepcopy(report)
        del broken["summary"]
        self.assertFalse(self.report_schema.is_valid(broken))
        broken = copy.deepcopy(listed)
        del broken["checks"][0]["id"]
        self.assertFalse(self.list_schema.is_valid(broken))


if __name__ == "__main__":
    unittest.main()
