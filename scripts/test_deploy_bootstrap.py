import json
import os
import unittest
from unittest.mock import patch

from aws_accounts import ACCOUNTS
from deploy_bootstrap import deploy


class BootstrapTest(unittest.TestCase):
    def setUp(self):
        self.enterContext(
            patch.dict(os.environ, environment="dev", AWS_PROFILE="other")
        )
        self.read = self.enterContext(patch("deploy_bootstrap.subprocess.check_output"))
        self.confirm = self.enterContext(patch("builtins.input", return_value="y"))
        self.run = self.enterContext(patch("deploy_bootstrap.subprocess.run"))

    def test_caller_account_alone_selects_stack_and_tags(self):
        for env, account in ACCOUNTS.items():
            with self.subTest(env=env):
                self.read.reset_mock()
                self.run.reset_mock()
                self.read.side_effect = [
                    json.dumps(account),
                    b'[["ApplicationRoleBoundaryArn"]]',
                ]
                deploy("selected", "create")
                self.run.assert_called_once()
                args = self.run.call_args.args[0]
                for command in [*(c.args[0] for c in self.read.call_args_list), args]:
                    self.assertEqual(
                        command[command.index("--profile") + 1], "selected"
                    )
                    self.assertEqual(
                        command[command.index("--region") + 1], "ap-northeast-1"
                    )
                stack = f"aiws-{env}-bootstrap"
                self.assertIn(account, self.confirm.call_args.args[0])
                self.assertIn(stack, self.confirm.call_args.args[0])
                self.assertEqual(args[args.index("--stack-name") + 1], stack)
                self.assertIn(f"Environment={env}", args)
                self.assertEqual(
                    args[args.index("--parameter-overrides") + 1 :],
                    ["GitHubOidcProvider=create"],
                )

    def test_unknown_account_stops_before_cloudformation(self):
        self.read.return_value = b'"000000000000"'
        with self.assertRaisesRegex(SystemExit, "account"):
            deploy("selected", "create")
        self.read.assert_called_once()
        self.confirm.assert_not_called()
        self.run.assert_not_called()

    def test_existing_domain_requires_retention_first(self):
        self.read.side_effect = [b'"211307046118"', b'[["ProxyDomainName"]]']
        with self.assertRaisesRegex(SystemExit, "MIGRATE"):
            deploy("selected", "create")
        self.confirm.assert_not_called()
        self.run.assert_not_called()

    def test_new_stack_needs_confirmation(self):
        self.read.side_effect = [b'"211307046118"', b"[]"]
        self.confirm.return_value = ""
        with self.assertRaisesRegex(SystemExit, "Cancelled"):
            deploy("selected", "disabled")
        self.confirm.assert_called_once()
        self.run.assert_not_called()
