import base64
import hashlib
import io
import json
import os
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import Mock, call, patch

from release_siwc import main, release


class AliasNotFound(Exception):
    pass


class ReleaseTest(unittest.TestCase):
    def setUp(self):
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.package = directory / "bootstrap.zip"
        self.package.write_bytes(b"zip")
        self.summary = directory / "summary"
        self.enterContext(patch.dict(os.environ, GITHUB_STEP_SUMMARY=str(self.summary)))
        self.enterContext(redirect_stdout(io.StringIO()))
        self.client = Mock()
        self.client.exceptions.ResourceNotFoundException = AliasNotFound
        self.function_arn = "arn:aws:lambda:ap-northeast-1:741297776677:function:siwc"
        self.client.get_alias.side_effect = lambda Name, **_: {
            "AliasArn": f"{self.function_arn}:{Name}",
            "Name": Name,
            "FunctionVersion": "12",
            "RevisionId": f"{Name}-rev",
        }
        self.client.get_function_configuration.return_value = {
            "RevisionId": "function-rev"
        }
        self.client.update_function_code.return_value = {
            "Version": "13",
            "CodeSha256": base64.b64encode(hashlib.sha256(b"zip").digest()).decode(),
        }
        self.response = {
            "ExecutedVersion": "13",
            "EventStream": [
                {"PayloadChunk": {"Payload": b'{"statusCode":401}\0\0'}},
                {
                    "PayloadChunk": {
                        "Payload": b"\0" * 6
                        + b'{"error":{"type":"authentication_error"}}'
                    }
                },
                {"InvokeComplete": {}},
            ],
        }
        self.client.invoke_with_response_stream.return_value = self.response

    def test_dev_package_uses_the_verified_session(self):
        session = Mock()
        sts = Mock()
        sts.get_caller_identity.return_value = {
            "Account": "741297776677",
            "Arn": "arn:aws:sts::741297776677:assumed-role/aiws-dev-siwc-release/local",
        }
        session.client.side_effect = {"sts": sts, "lambda": self.client}.__getitem__
        main(session, ["aiws-dev-siwc", "--package", str(self.package)])
        self.assertEqual(
            self.client.update_function_code.call_args.kwargs["FunctionName"],
            "aiws-dev-siwc",
        )
        self.assertEqual(self.client.update_alias.call_args.kwargs["Name"], "green")

    def test_terraform_session_cannot_run_a_release(self):
        session = Mock()
        session.client.return_value.get_caller_identity.return_value = {
            "Account": "722285836028",
            "Arn": "arn:aws:sts::722285836028:assumed-role/aiws-prod-terraform/ci",
        }
        with self.assertRaisesRegex(SystemExit, "aiws-prod-siwc-release"):
            main(session, ["aiws-prod-siwc", "--package", str(self.package)])
        session.client.assert_called_once_with("sts")

    def test_wrong_account_stops_before_lambda(self):
        session = Mock()
        session.client.return_value.get_caller_identity.return_value = {
            "Account": "722285836028"
        }
        with self.assertRaisesRegex(SystemExit, "741297776677"):
            main(session, ["aiws-dev-siwc", "--package", str(self.package)])
        session.client.assert_called_once_with("sts")

    def test_deploy_checks_the_stream_before_moving_green(self):
        release(self.client, "siwc", package=self.package)
        self.client.update_function_code.assert_called_once_with(
            FunctionName="siwc", RevisionId="function-rev", ZipFile=b"zip", Publish=True
        )
        self.assertEqual(
            self.client.get_alias.call_args_list,
            [
                call(FunctionName=f"siwc:{color}", Name=color)
                for color in ("green", "blue")
            ],
        )
        self.assertEqual(
            self.client.update_alias.call_args_list,
            [
                call(
                    FunctionName="siwc",
                    Name=color,
                    FunctionVersion="13",
                    RevisionId=f"{color}-rev",
                )
                for color in ("blue", "green")
            ],
        )
        self.assertEqual(
            [c[0] for c in self.client.mock_calls[-3:]],
            ["update_alias", "invoke_with_response_stream", "update_alias"],
        )
        smoke = self.client.invoke_with_response_stream.call_args.kwargs
        self.assertEqual(smoke["Qualifier"], "blue")
        event = json.loads(smoke["Payload"])
        self.assertEqual(event["headers"], {"content-type": "application/json"})
        self.assertNotIn("identity", event["requestContext"])
        self.assertEqual(json.loads(event["body"]), [])
        self.assertIn("previous green version **12**", self.summary.read_text())

    def test_first_release_creates_green_only_after_testing_blue(self):
        self.client.get_alias.side_effect = AliasNotFound
        release(self.client, "siwc", package=self.package)
        self.assertEqual(
            self.client.create_alias.call_args_list,
            [
                call(FunctionName="siwc", Name=color, FunctionVersion="13")
                for color in ("blue", "green")
            ],
        )
        self.assertEqual(
            [c[0] for c in self.client.mock_calls[-3:]],
            ["create_alias", "invoke_with_response_stream", "create_alias"],
        )
        self.client.update_alias.assert_not_called()
        self.assertIn("no previous green version", self.summary.read_text())

    def test_first_release_never_overwrites_a_concurrent_green_creation(self):
        self.client.get_alias.side_effect = AliasNotFound
        self.client.create_alias.side_effect = [{}, RuntimeError("alias exists")]
        with self.assertRaisesRegex(RuntimeError, "alias exists"):
            release(self.client, "siwc", package=self.package)
        self.client.update_alias.assert_not_called()

    def test_failed_first_release_leaves_green_absent_and_can_retry(self):
        self.client.get_alias.side_effect = AliasNotFound
        self.client.invoke_with_response_stream.return_value = {"ExecutedVersion": "1"}
        with self.assertRaises(RuntimeError):
            release(self.client, "siwc", package=self.package)
        self.client.create_alias.assert_called_once_with(
            FunctionName="siwc", Name="blue", FunctionVersion="13"
        )
        self.client.get_alias.side_effect = [
            AliasNotFound(),
            {"Name": "blue", "RevisionId": "retry-rev", "FunctionVersion": "13"},
        ]
        self.client.invoke_with_response_stream.return_value = self.response
        release(self.client, "siwc", package=self.package)
        self.client.update_alias.assert_called_once_with(
            FunctionName="siwc",
            Name="blue",
            FunctionVersion="13",
            RevisionId="retry-rev",
        )
        self.client.create_alias.assert_called_with(
            FunctionName="siwc", Name="green", FunctionVersion="13"
        )

    def test_missing_green_cannot_be_rolled_back_or_inferred_from_read_errors(self):
        self.client.get_alias.side_effect = AliasNotFound
        with self.assertRaisesRegex(ValueError, "Rollback"):
            release(self.client, "siwc", rollback="1")
        self.client.get_alias.side_effect = PermissionError
        with self.assertRaises(PermissionError):
            release(self.client, "siwc", package=self.package)
        self.client.update_function_code.assert_not_called()
        self.client.create_alias.assert_not_called()
        self.client.update_alias.assert_not_called()

    def test_failed_smoke_never_promotes(self):
        events = self.response["EventStream"]
        for response in [
            {"ExecutedVersion": "12"},
            {"EventStream": events[:-1]},
            {"EventStream": [{"InvokeComplete": {"ErrorCode": "RuntimeError"}}]},
            {"EventStream": [{"PayloadChunk": {"Payload": b"{}"}}, events[-1]]},
            {
                "EventStream": [
                    {"PayloadChunk": {"Payload": b'{"statusCode":503}' + b"\0" * 8}},
                    events[-1],
                ]
            },
        ]:
            with self.subTest(response=response):
                self.client.reset_mock()
                self.client.invoke_with_response_stream.return_value = (
                    self.response | response
                )
                with self.assertRaises(RuntimeError):
                    release(self.client, "siwc", package=self.package)
                self.client.update_alias.assert_called_once()
                self.assertEqual(
                    self.client.update_alias.call_args.kwargs["Name"], "blue"
                )

    def test_weighted_traffic_is_not_overwritten(self):
        self.client.get_alias.side_effect = None
        self.client.get_alias.return_value = {
            "RoutingConfig": {"AdditionalVersionWeights": {"11": 0.1}}
        }
        with self.assertRaisesRegex(RuntimeError, "weighted alias"):
            release(self.client, "siwc", package=self.package)
        self.client.update_function_code.assert_not_called()
        self.client.update_alias.assert_not_called()

    def test_green_update_failure_keeps_the_rollback_target_and_is_not_retried(self):
        self.client.update_alias.side_effect = [{}, RuntimeError("revision mismatch")]
        with self.assertRaisesRegex(RuntimeError, "revision mismatch"):
            release(self.client, "siwc", package=self.package)
        self.assertEqual(self.client.update_alias.call_count, 2)
        self.assertIn("previous green version **12**", self.summary.read_text())

    def test_rollback_retests_the_requested_version_without_uploading(self):
        self.response["ExecutedVersion"] = "11"
        release(self.client, "siwc", rollback="11")
        self.client.update_function_code.assert_not_called()
        self.client.invoke_with_response_stream.assert_called_once()
        self.client.update_alias.assert_called_with(
            FunctionName="siwc",
            Name="green",
            FunctionVersion="11",
            RevisionId="green-rev",
        )

    def test_invalid_rollback_does_not_move_either_alias(self):
        for target in ["", "0", "$LATEST", "blue", "12", "13"]:
            with self.subTest(target=target), self.assertRaises(ValueError):
                release(self.client, "siwc", rollback=target)
        self.client.update_function_code.assert_not_called()
        self.client.update_alias.assert_not_called()

    def test_unexpected_artifact_or_unpublished_version_never_reaches_blue(self):
        for invalid in [{"CodeSha256": "unexpected"}, {"Version": "$LATEST"}]:
            with (
                self.subTest(invalid=invalid),
                patch.dict(self.client.update_function_code.return_value, invalid),
                self.assertRaises((RuntimeError, ValueError)),
            ):
                release(self.client, "siwc", package=self.package)
        self.client.update_alias.assert_not_called()
