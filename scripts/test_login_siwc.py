import io
import json
import os
import subprocess
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest.mock import patch

from login_siwc import login


class LoginTest(unittest.TestCase):
    def setUp(self):
        self.enterContext(
            patch.dict(
                os.environ, AIWS_SIWC_HOST_ID="550e8400-e29b-41d4-a716-446655440000"
            )
        )
        self.output = io.StringIO()
        self.enterContext(redirect_stdout(self.output))
        self.enterContext(redirect_stderr(self.output))
        self.read = self.enterContext(patch("login_siwc.subprocess.check_output"))
        self.write = self.enterContext(patch("login_siwc.subprocess.run"))
        self.write.return_value.returncode = 0
        self.credentials = {
            "scope": "openid chatgpt.tokens.use.direct offline_access",
            "access_token": "synthetic-access",
            "refresh_token": "synthetic-refresh",
            "id_token": "synthetic-id",
        }
        self.read.side_effect = [
            b"741297776677\n",
            json.dumps(self.credentials).encode(),
        ]

    def test_writes_only_the_access_token_via_stdin(self):
        login()
        self.assertIn("get-caller-identity", self.read.call_args_list[0].args[0])
        self.assertIn("login", self.read.call_args_list[1].args[0])
        self.write.assert_called_once()
        args = self.write.call_args.args[0]
        self.assertIn("put-parameter", args)
        self.assertIn("--overwrite", args)
        for flag, value in {
            "--region": "ap-northeast-1",
            "--name": "aiws-dev-siwc-access-token",
            "--type": "SecureString",
            "--value": "file:///dev/stdin",
        }.items():
            self.assertEqual(args[args.index(flag) + 1], value)
        self.assertEqual(self.write.call_args.kwargs["input"], b"synthetic-access")
        self.assertNotIn("synthetic-", str(args) + self.output.getvalue())

    def test_target_account_and_parameter_must_match(self):
        for target, account in [("stg", b"211307046118"), ("prod", b"722285836028")]:
            with self.subTest(target=target):
                self.write.reset_mock()
                self.read.side_effect = [b"741297776677"]
                with self.assertRaisesRegex(SystemExit, target):
                    login(target)
                self.write.assert_not_called()

                self.read.side_effect = [account, json.dumps(self.credentials).encode()]
                login(target)
                self.write.assert_called_once()
                args = self.write.call_args.args[0]
                self.assertEqual(
                    args[args.index("--name") + 1], f"aiws-{target}-siwc-access-token"
                )

    def test_no_host_id_stops_before_aws(self):
        del os.environ["AIWS_SIWC_HOST_ID"]
        with self.assertRaisesRegex(SystemExit, "AIWS_SIWC_HOST_ID"):
            login()
        self.read.assert_not_called()
        self.write.assert_not_called()

    def test_wrong_account_stops_before_browser_login(self):
        self.read.side_effect = [b"722285836028\n"]
        with self.assertRaisesRegex(SystemExit, "741297776677"):
            login()
        self.read.assert_called_once()
        self.write.assert_not_called()

    def test_failed_sign_in_never_overwrites_the_parameter(self):
        self.read.side_effect = [
            b"741297776677",
            subprocess.CalledProcessError(1, "cargo"),
        ]
        with self.assertRaises(subprocess.CalledProcessError):
            login()
        self.write.assert_not_called()

    def test_invalid_credentials_are_not_stored_or_printed(self):
        invalid = [None, "", " ", "Bearer synthetic-access", "synthetic-access\n"]
        for raw in [
            b"synthetic-invalid-json",
            b"null",
            json.dumps({"access_token": "synthetic-access"}),
            json.dumps(self.credentials | {"scope": "chatgpt.tokens.use.direct.extra"}),
            *(json.dumps(self.credentials | {"access_token": v}) for v in invalid),
        ]:
            with self.subTest(raw=raw), self.assertRaises(SystemExit) as error:
                self.read.side_effect = [b"741297776677", raw]
                login()
            self.assertNotIn(
                "synthetic-", str(error.exception) + self.output.getvalue()
            )
        self.write.assert_not_called()

    def test_failed_ssm_write_is_not_reported_as_success(self):
        self.write.return_value.returncode = 1
        self.write.return_value.stderr = b"synthetic-access"
        with self.assertRaisesRegex(SystemExit, "PutParameter") as error:
            login()
        self.assertNotIn("synthetic-", str(error.exception) + self.output.getvalue())
