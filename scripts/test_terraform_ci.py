import base64
import hashlib
import io
import json
import os
import subprocess
import tempfile
import unittest
import zipfile
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from terraform_ci import run


class TerraformTest(unittest.TestCase):
    def setUp(self):
        self.output = self.enterContext(redirect_stdout(io.StringIO()))
        self.summary = (
            Path(self.enterContext(tempfile.TemporaryDirectory())) / "summary"
        )
        self.enterContext(patch.dict(os.environ, GITHUB_STEP_SUMMARY=str(self.summary)))
        self.command = self.enterContext(patch("terraform_ci.subprocess.run"))
        self.plan = {
            "timestamp": "first run",
            "resource_changes": [
                {
                    "address": 'module.proxy_api.aws_api_gateway_api_key.client["pi"]',
                    "type": "aws_api_gateway_api_key",
                    "change": {
                        "actions": ["create"],
                        "after": {"value": "synthetic-key"},
                    },
                }
            ],
        }
        self.command.side_effect = self.execute

    def execute(self, command, capture_output, check):
        self.assertTrue(capture_output)
        self.assertFalse(check)
        if command[2] == "plan":
            self.path = Path(command[-1].removeprefix("-out="))
            self.path.touch()
        if command[2] in ("show", "apply"):
            self.assertEqual(Path(command[-1]), self.path)
            self.assertTrue(self.path.exists())
        return subprocess.CompletedProcess(command, 0, json.dumps(self.plan).encode())

    def commands(self):
        return [call.args[0][2] for call in self.command.call_args_list]

    def preview(self):
        run("stg", "commit", "")
        self.assertEqual(self.commands(), ["init", "plan", "show"])
        self.assertFalse(self.path.exists())
        self.assertNotIn("synthetic-key", self.output.getvalue())
        return self.output.getvalue().split()[-1]

    def test_applies_only_the_replanned_file(self):
        digest = self.preview()
        self.plan["timestamp"] = "second run"
        run("stg", "commit", digest)
        self.assertEqual(self.commands()[-4:], ["init", "plan", "show", "apply"])
        for call in self.command.call_args_list:
            self.assertEqual(
                call.args[0][:2], ["terraform", "-chdir=terraform/environments/stg"]
            )
        self.assertFalse(self.path.exists())
        self.assertNotIn("synthetic-key", self.output.getvalue())

    def test_cannot_reuse_a_digest_for_another_target_commit_or_change(self):
        digest = self.preview()
        for target, commit in [("prod", "commit"), ("stg", "different")]:
            with self.assertRaisesRegex(SystemExit, "changed"):
                run(target, commit, digest)
        self.plan["resource_changes"][0]["change"]["after"]["value"] = "changed"
        with self.assertRaisesRegex(SystemExit, "changed"):
            run("stg", "commit", digest)
        self.assertNotIn("apply", self.commands())
        self.assertFalse(self.path.exists())

    def test_rejects_destructive_actions_and_existing_regional_logging(self):
        item = self.plan["resource_changes"][0]
        for actions in [["delete"], ["create", "delete"], ["forget"]]:
            item["change"]["actions"] = actions
            with self.assertRaisesRegex(SystemExit, "locally"):
                run("prod", "commit", "")
        item["type"] = "aws_api_gateway_account"
        item["change"]["actions"] = ["create"]
        with (
            patch("terraform_ci.subprocess.check_output", return_value=b"other-role"),
            self.assertRaisesRegex(SystemExit, "logging role"),
        ):
            run("prod", "commit", "")
        self.assertNotIn("apply", self.commands())

    def test_summary_contains_only_the_reviewed_target_commit_and_digest(self):
        digest = self.preview()
        summary = self.summary.read_text()
        self.assertIn(digest, summary)
        self.assertIn("apply_plan", summary)
        self.assertIn("stg", summary)
        self.assertIn("commit", summary)
        self.assertNotIn("synthetic-key", summary)

    def test_artifact_digest_rejected_before_planning(self):
        with self.assertRaisesRegex(SystemExit, "apply_plan"):
            run("prod", "commit", "sha256:" + "1" * 64)
        self.command.assert_not_called()

    def test_terraform_cannot_publish_or_promote_code(self):
        item = self.plan["resource_changes"][0]
        item["type"] = "aws_lambda_alias"
        with self.assertRaisesRegex(SystemExit, "release"):
            run("prod", "commit", "")
        item["type"] = "aws_lambda_function"
        for change in [
            {"actions": ["create"], "after": {"publish": True}},
            {"actions": ["create"], "after": {"publish": False, "filename": "app.zip"}},
            {
                "actions": ["update"],
                "before": {"filename": "existing.zip"},
                "after": {"publish": False, "filename": "app.zip"},
            },
        ]:
            item["change"] = change
            with (
                self.subTest(change=change),
                self.assertRaisesRegex(SystemExit, "release"),
            ):
                run("prod", "commit", "")
        self.assertNotIn("apply", self.commands())

    def test_only_the_planned_inert_zip_can_be_applied(self):
        item = self.plan["resource_changes"][0]
        item["type"] = "aws_lambda_function"
        filename = "./.terraform/siwc-placeholder.zip"
        package = self.summary.parent / "placeholder.zip"
        with zipfile.ZipFile(package, "w") as archive:
            archive.writestr("bootstrap", "#!/bin/sh\nexit 1\n")
        data = package.read_bytes()
        item["change"]["after"] = {
            "publish": False,
            "filename": filename,
            "source_code_hash": base64.b64encode(
                hashlib.sha256(data).digest()
            ).decode(),
        }
        with patch.object(Path, "read_bytes", return_value=data):
            digest = self.preview()
        with zipfile.ZipFile(package, "w") as archive:
            archive.writestr("bootstrap", "unexpected executable")
        other = package.read_bytes()
        with patch.object(Path, "read_bytes", return_value=other):
            with self.assertRaisesRegex(SystemExit, "placeholder"):
                run("stg", "commit", digest)
            item["change"]["after"]["source_code_hash"] = base64.b64encode(
                hashlib.sha256(other).digest()
            ).decode()
            with self.assertRaisesRegex(SystemExit, "placeholder"):
                run("stg", "commit", "")
        self.assertNotIn("apply", self.commands())

    def test_invalid_target_cannot_reach_terraform(self):
        with self.assertRaises(SystemExit):
            run("dev", "commit", "")
        self.command.assert_not_called()

    def test_diagnostics_stay_out_of_public_logs(self):
        self.command.side_effect = None
        self.command.return_value = subprocess.CompletedProcess(
            [], 1, b"secret", b"secret"
        )
        with self.assertRaisesRegex(SystemExit, "init failed") as error:
            run("prod", "commit", "")
        self.assertNotIn("secret", str(error.exception) + self.output.getvalue())
        self.assertEqual(self.commands(), ["init"])
