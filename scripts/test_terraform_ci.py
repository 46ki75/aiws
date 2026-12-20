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
        self.job_output = self.summary.with_name("outputs")
        self.enterContext(
            patch.dict(
                os.environ,
                GITHUB_STEP_SUMMARY=str(self.summary),
                GITHUB_OUTPUT=str(self.job_output),
            )
        )
        self.command = self.enterContext(patch("terraform_ci.subprocess.run"))
        self.plan = {
            "timestamp": "first run",
            "applyable": True,
            "complete": True,
            "errored": False,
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
        run("stg", "commit")
        self.assertEqual(self.commands(), ["init", "plan", "show"])
        self.assertFalse(self.path.exists())
        self.assertNotIn("synthetic-key", self.output.getvalue())
        changes, digest = self.job_output.read_text().splitlines()
        self.assertEqual(changes, "changes=true")
        self.assertRegex(digest, r"^digest=[0-9a-f]{64}$")
        return digest.removeprefix("digest=")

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
                run("prod", "commit")
        item["type"] = "aws_api_gateway_account"
        item["change"]["actions"] = ["create"]
        with (
            patch("terraform_ci.subprocess.check_output", return_value=b"other-role"),
            self.assertRaisesRegex(SystemExit, "logging role"),
        ):
            run("prod", "commit")
        self.assertNotIn("apply", self.commands())
        self.assertFalse(self.job_output.exists())

    def test_review_shows_actions_not_values_or_manual_digests(self):
        digest = self.preview()
        summary = self.summary.read_text()
        self.assertIn("stg", summary)
        self.assertIn("commit", summary)
        self.assertIn(
            'create module.proxy_api.aws_api_gateway_api_key.client["pi"]', summary
        )
        self.assertNotIn("synthetic-key", summary)
        self.assertNotIn(digest, summary)
        self.assertNotIn("apply_plan", summary)

    def test_no_changes_skip_approval(self):
        self.plan["applyable"] = False
        self.plan["resource_changes"][0]["change"]["actions"] = ["no-op"]
        run("stg", "commit")
        self.assertEqual(self.job_output.read_text(), "changes=false\n")
        self.assertIn("No changes", self.summary.read_text())
        self.assertNotIn("apply", self.commands())

    def test_changes_disappearing_during_approval_stop_apply(self):
        digest = self.preview()
        self.plan["applyable"] = False
        with self.assertRaisesRegex(SystemExit, "changed"):
            run("stg", "commit", digest)
        self.assertNotIn("apply", self.commands())

    def test_output_only_changes_also_require_review_and_match(self):
        del self.plan["resource_changes"]
        change = {"actions": ["update"], "after": "sensitive-output"}
        self.plan["output_changes"] = {"proxy_api": change}
        digest = self.preview()
        self.assertIn("Output changes: 1", self.summary.read_text())
        self.assertNotIn("sensitive-output", self.summary.read_text())
        change["after"] = "changed"
        with self.assertRaisesRegex(SystemExit, "changed"):
            run("stg", "commit", digest)
        self.assertNotIn("apply", self.commands())

    def test_incomplete_or_errored_plan_never_requests_approval(self):
        for key, value in [("complete", False), ("errored", True)]:
            with patch.dict(self.plan, {key: value}), self.assertRaises(SystemExit):
                run("stg", "commit")
        self.assertFalse(self.job_output.exists())
        self.assertNotIn("apply", self.commands())

    def test_missing_or_malformed_apply_digest_fails_closed(self):
        for digest in ("", "sha256:" + "1" * 64, "x" * 64):
            with self.assertRaisesRegex(SystemExit, "digest"):
                run("prod", "commit", digest)
        self.command.assert_not_called()

    def test_terraform_cannot_publish_or_promote_code(self):
        item = self.plan["resource_changes"][0]
        item["type"] = "aws_lambda_alias"
        with self.assertRaisesRegex(SystemExit, "release"):
            run("prod", "commit")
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
                run("prod", "commit")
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
                run("stg", "commit")
        self.assertNotIn("apply", self.commands())

    def test_invalid_target_cannot_reach_terraform(self):
        with self.assertRaises(SystemExit):
            run("dev", "commit")
        self.command.assert_not_called()

    def test_diagnostics_stay_out_of_public_logs(self):
        self.command.side_effect = None
        self.command.return_value = subprocess.CompletedProcess(
            [], 1, b"secret", b"secret"
        )
        with self.assertRaisesRegex(SystemExit, "init failed") as error:
            run("prod", "commit")
        self.assertNotIn("secret", str(error.exception) + self.output.getvalue())
        self.assertEqual(self.commands(), ["init"])
