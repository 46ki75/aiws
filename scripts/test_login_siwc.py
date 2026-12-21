import io
import json
import os
import shutil
import subprocess
import unittest
from contextlib import redirect_stderr, redirect_stdout
from http.server import BaseHTTPRequestHandler, HTTPServer
from threading import Thread
from unittest.mock import patch

from login_siwc import AWS, login, register


@unittest.skipUnless(shutil.which("aws"), "requires AWS CLI v2")
class LoginCliTest(unittest.TestCase):
    def test_cli_transmits_the_conditional_write_from_a_pipe(self):
        # CLI input file handling differs between --item and --cli-input-json.
        requests = []

        class DynamoDB(BaseHTTPRequestHandler):
            def do_POST(self):
                requests.append(
                    json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                )
                self.send_response_only(200)
                self.end_headers()
                self.wfile.write(b"{}")

        env = {
            "PATH": os.environ["PATH"],
            "AWS_CONFIG_FILE": os.devnull,
            "AWS_SHARED_CREDENTIALS_FILE": os.devnull,
            "AWS_EC2_METADATA_DISABLED": "true",
            "AWS_MAX_ATTEMPTS": "1",
        }
        # Bound the HTTP read, not CLI startup on a busy runner. A one-shot
        # accept timeout can leave a listening socket with no request handler.
        server = self.enterContext(HTTPServer(("127.0.0.1", 0), DynamoDB))
        Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()
        self.addCleanup(server.shutdown)
        endpoint = f"http://127.0.0.1:{server.server_port}"
        self.enterContext(patch.dict(os.environ, env, clear=True))
        self.enterContext(
            patch(
                "login_siwc.AWS",
                [
                    *AWS,
                    "--no-sign-request",
                    "--endpoint-url",
                    endpoint,
                    "--cli-read-timeout",
                    "5",
                ],
            )
        )
        with redirect_stdout(io.StringIO()):
            register(
                "test-table",
                {"id": "active", "revision": {"S": "previous"}},
                {
                    "client_id": "test_client",
                    "refresh_token": "synthetic-refresh",
                    "token_type": "Bearer",
                    "expires_in": 600,
                },
                "synthetic-access",
            )
        (request,) = requests
        self.assertEqual(request["ConditionExpression"], "revision = :prior")
        self.assertEqual(request["Item"]["access_token"], {"S": "synthetic-access"})
        self.assertEqual(request["Item"]["refresh_token"], {"S": "synthetic-refresh"})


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
            "client_id": "oaiapp_test",
            "access_token": "synthetic-access",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "synthetic-refresh",
            "id_token": "synthetic-id",
        }
        self.legacy = [
            b"741297776677\n",
            b'["green"]',
            b'{"prefix":"aiws-dev-siwc","table":null}',
        ]
        self.dual = b'{"prefix":"aiws-dev-siwc","table":"aiws-dev-oauth"}'
        self.rollback = [self.legacy[0], self.dual, self.legacy[2]]
        self.rotating = [
            b"741297776677",
            b'["green"]',
            b'{"table":"aiws-dev-oauth"}',
            b'{"id":null,"revision":null}',
        ]
        self.read.side_effect = [
            *self.legacy,
            json.dumps(self.credentials).encode(),
            *self.legacy,
        ]

    def test_rotating_login_is_a_single_conditional_write_without_secret_arguments(
        self,
    ):
        self.read.side_effect = [
            b"741297776677",
            b'["green"]',
            b'{"table":"aiws-dev-oauth"}',
            b'{"id":"active","revision":{"S":"prior"}}',
            json.dumps(self.credentials).encode(),
            *self.rotating[:3],
        ]
        login()
        self.write.assert_called_once()
        args = self.write.call_args.args[0]
        self.assertIn("put-item", args)
        self.assertIn("file:///dev/stdin", args)
        self.assertEqual(args[args.index("--item") + 1], "file:///dev/stdin")
        self.assertEqual(args[args.index("--table-name") + 1], "aiws-dev-oauth")
        self.assertEqual(
            args[args.index("--condition-expression") + 1], "revision = :prior"
        )
        values = json.loads(args[args.index("--expression-attribute-values") + 1])
        self.assertEqual(values[":prior"], {"S": "prior"})
        item = json.loads(self.write.call_args.kwargs["input"])
        self.assertEqual(item["id"], {"S": "active"})
        self.assertNotEqual(item["revision"]["S"], "prior")
        for field in ("access_token", "client_id", "refresh_token"):
            self.assertEqual(item[field], {"S": self.credentials[field]})
        self.assertNotIn("id_token", item)
        self.assertNotIn("synthetic-", str(args) + self.output.getvalue())

    def test_legacy_alias_writes_only_the_access_token_via_stdin(self):
        login()
        self.assertIn("get-caller-identity", self.read.call_args_list[0].args[0])
        self.assertIn("green", self.read.call_args_list[2].args[0])
        self.assertIn("login", self.read.call_args_list[3].args[0])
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

    def test_prepare_legacy_rollback_writes_only_a_fresh_access_token(self):
        self.read.side_effect = [
            *self.rollback,
            json.dumps(self.credentials),
            *self.rollback,
        ]
        with patch("login_siwc.time.time", return_value=1_800_000_000):
            login(legacy_version="6")
        calls = [call.args[0] for call in self.read.call_args_list]
        self.assertEqual(
            [
                args[args.index("--qualifier") + 1]
                for args in calls
                if "--qualifier" in args
            ],
            ["$LATEST", "6", "$LATEST", "6"],
        )
        self.assertEqual(sum("get-caller-identity" in args for args in calls), 2)
        self.assertFalse(any("dynamodb" in args for args in calls))
        self.write.assert_called_once()
        args = self.write.call_args.args[0]
        self.assertIn("put-parameter", args)
        self.assertEqual(args[args.index("--name") + 1], "aiws-dev-siwc-access-token")
        self.assertEqual(args[args.index("--type") + 1], "SecureString")
        self.assertEqual(args[args.index("--value") + 1], "file:///dev/stdin")
        self.assertEqual(self.write.call_args.kwargs["input"], b"synthetic-access")
        self.assertIn("2027-01-15 09:00:00 UTC", self.output.getvalue())
        self.assertNotIn("synthetic-", str(args) + self.output.getvalue())

    def test_legacy_rollback_requires_a_numbered_ssm_only_version_and_enabled_ssm(self):
        account = self.legacy[0]
        for version, reads in [
            ("green", []),
            ("$LATEST", []),
            ("0", []),
            ("6", [b"722285836028"]),
            ("6", [account, b'{"prefix":null,"table":"aiws-dev-oauth"}']),
            ("6", [account, self.legacy[2]]),
            ("6", [account, self.dual, self.dual]),
            ("6", [account, self.dual, b'{"prefix":"aiws-prod-siwc","table":null}']),
        ]:
            with self.subTest(version=version, reads=reads):
                self.read.side_effect = reads
                with self.assertRaises(SystemExit):
                    login(legacy_version=version)
                self.write.assert_not_called()

    def test_legacy_rollback_rechecks_account_and_ssm_before_writing(self):
        for after in [
            [b"722285836028"],
            [self.legacy[0], b'{"prefix":null,"table":"aiws-dev-oauth"}'],
        ]:
            self.read.side_effect = [
                *self.rollback,
                json.dumps(self.credentials),
                *after,
            ]
            with self.assertRaises(SystemExit):
                login(legacy_version="6")
            self.write.assert_not_called()

    def test_legacy_rollback_rejects_unusable_or_expired_credentials(self):
        for change in [{"token_type": "MAC"}, {"expires_in": None}, {"expires_in": 1}]:
            self.read.side_effect = [
                *self.rollback,
                json.dumps(self.credentials | change),
                *self.rollback,
            ]
            with (
                patch("login_siwc.time.time", side_effect=[1000, 1002]),
                self.assertRaises(SystemExit),
            ):
                login(legacy_version="6")
            self.write.assert_not_called()

    def test_target_account_and_parameter_must_match(self):
        for target, account in [("stg", b"211307046118"), ("prod", b"722285836028")]:
            with self.subTest(target=target):
                self.write.reset_mock()
                self.read.side_effect = [b"741297776677"]
                with self.assertRaisesRegex(SystemExit, target):
                    login(target)
                self.write.assert_not_called()

                config = {"prefix": f"aiws-{target}-siwc", "table": None}
                destination = [account, b"[]", json.dumps(config).encode()]
                self.read.side_effect = [
                    *destination,
                    json.dumps(self.credentials).encode(),
                    *destination,
                ]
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
            *self.legacy,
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
                self.read.side_effect = [*self.legacy, raw]
                login()
            self.assertNotIn(
                "synthetic-", str(error.exception) + self.output.getvalue()
            )
        self.write.assert_not_called()

    def test_new_install_uses_latest_and_only_seeds_a_missing_grant(self):
        self.read.side_effect = [
            self.rotating[0],
            b"[]",
            *self.rotating[2:],
            json.dumps(self.credentials).encode(),
            *self.rotating[:3],
        ]
        login()
        self.assertIn("$LATEST", self.read.call_args_list[2].args[0])
        read = self.read.call_args_list[3].args[0]
        self.assertIn("--consistent-read", read)
        self.assertEqual(
            read[read.index("--projection-expression") + 1], "id, revision"
        )
        args = self.write.call_args.args[0]
        self.assertEqual(
            args[args.index("--condition-expression") + 1], "attribute_not_exists(id)"
        )
        item = json.loads(self.write.call_args.kwargs["input"])
        self.assertEqual(
            int(item["expires_at"]["N"]) - int(item["refresh_at"]["N"]), 60
        )

    def test_recovery_requires_an_existing_grant_that_is_still_unversioned(self):
        for candidate in (False, True):
            target = (
                [self.rotating[0], self.rotating[2]] if candidate else self.rotating[:3]
            )
            for conflict in (False, True):
                with self.subTest(candidate=candidate, conflict=conflict):
                    self.read.side_effect = [
                        *target,
                        b'{"id":"active","revision":null}',
                        json.dumps(self.credentials).encode(),
                        *target,
                    ]
                    self.write.reset_mock()
                    self.write.return_value.returncode = int(conflict)
                    if conflict:
                        with self.assertRaisesRegex(SystemExit, "concurrent rotation"):
                            login(candidate=candidate)
                    else:
                        login(candidate=candidate)
                    self.write.assert_called_once()
                    args = self.write.call_args.args[0]
                    self.assertEqual(
                        args[args.index("--condition-expression") + 1],
                        "attribute_exists(id) AND attribute_not_exists(revision)",
                    )
                    self.assertNotIn("--expression-attribute-values", args)

    def test_candidate_login_replaces_a_tombstone_even_if_green_uses_ssm(self):
        latest = [self.rotating[0], self.rotating[2]]
        self.read.side_effect = [
            *latest,
            b'{"id":"active","revision":{"S":"revoked"}}',
            json.dumps(self.credentials).encode(),
            *latest,
        ]
        login(candidate=True)
        configs = [
            call.args[0]
            for call in self.read.call_args_list
            if "get-function-configuration" in call.args[0]
        ]
        self.assertEqual(len(configs), 2)
        for args in configs:
            self.assertEqual(args[args.index("--qualifier") + 1], "$LATEST")
        self.write.assert_called_once()
        args = self.write.call_args.args[0]
        self.assertIn("put-item", args)
        self.assertEqual(args[args.index("--table-name") + 1], "aiws-dev-oauth")
        self.assertEqual(
            json.loads(args[args.index("--expression-attribute-values") + 1]),
            {":prior": {"S": "revoked"}},
        )

    def test_candidate_login_never_targets_ssm_or_another_table(self):
        for config in [self.legacy[2], b'{"table":"aiws-prod-oauth"}']:
            self.read.side_effect = [self.rotating[0], config]
            with self.assertRaisesRegex(SystemExit, "destination"):
                login(candidate=True)
            self.write.assert_not_called()

    def test_changed_destination_during_browser_login_stops_before_writing(self):
        for before, after in [
            (self.legacy, self.rotating[:3]),
            (self.rotating, self.legacy),
            (self.rotating, [b"722285836028"]),
        ]:
            with self.subTest(before=before, after=after):
                self.read.side_effect = [
                    *before,
                    json.dumps(self.credentials).encode(),
                    *after,
                ]
                with self.assertRaises(SystemExit):
                    login()
                self.write.assert_not_called()

    def test_wrong_destination_stops_before_browser_login(self):
        self.read.side_effect = [*self.rotating[:2], b'{"table":"aiws-prod-oauth"}']
        with self.assertRaisesRegex(SystemExit, "destination"):
            login()
        self.assertEqual(self.read.call_count, 3)
        self.write.assert_not_called()

    def test_invalid_rotating_credentials_never_overwrite_a_grant(self):
        for change in [
            {"client_id": "dynamic_agent_client"},
            {"client_id": "bad id"},
            {"refresh_token": ""},
            {"refresh_token": None},
            {"token_type": "MAC"},
            {"expires_in": True},
            {"expires_in": 0},
            {"expires_in": None},
            {"expires_in": "3600"},
        ]:
            with self.subTest(field=next(iter(change))):
                self.read.side_effect = [
                    *self.rotating,
                    json.dumps(self.credentials | change).encode(),
                    *self.rotating[:3],
                ]
                with self.assertRaises(SystemExit) as error:
                    login()
                self.assertNotIn(
                    "synthetic-", str(error.exception) + self.output.getvalue()
                )
                self.write.assert_not_called()

    def test_rejected_conditional_write_does_not_fall_back_to_ssm_or_leak_tokens(self):
        self.read.side_effect = [
            *self.rotating,
            json.dumps(self.credentials).encode(),
            *self.rotating[:3],
        ]
        self.write.return_value.returncode = 1
        self.write.return_value.stderr = b"synthetic-refresh"
        with self.assertRaisesRegex(SystemExit, "concurrent rotation") as error:
            login()
        self.write.assert_called_once()
        self.assertNotIn("synthetic-", str(error.exception) + self.output.getvalue())

    def test_failed_ssm_write_is_not_reported_as_success(self):
        self.write.return_value.returncode = 1
        self.write.return_value.stderr = b"synthetic-access"
        with self.assertRaisesRegex(SystemExit, "PutParameter") as error:
            login()
        self.assertNotIn("synthetic-", str(error.exception) + self.output.getvalue())
