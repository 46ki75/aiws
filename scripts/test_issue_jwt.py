import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from aws_accounts import ACCOUNTS

SCRIPTS = Path(__file__).resolve().parent
SHELLS = {
    "sh": ["sh", SCRIPTS / "issue_jwt.sh"],
    "pwsh": [
        "pwsh",
        "-NoProfile",
        "-NonInteractive",
        "-File",
        SCRIPTS / "issue_jwt.ps1",
    ],
}
PROFILE = "custom jwt profile"
TOKEN = "synthetic.header.signature"


@unittest.skipUnless(os.name == "posix", "uses a local executable AWS CLI stub")
class IssueJwtTest(unittest.TestCase):
    def setUp(self):
        self.work = Path(self.enterContext(tempfile.TemporaryDirectory()))
        aws = self.work / "aws"
        aws.write_text("""#!/usr/bin/env python3
import json, os, sys
with open("calls", "a") as calls:
    print(json.dumps(sys.argv[1:]), file=calls)
operation = sys.argv[2]
print(os.environ["CALLER" if operation == "get-caller-identity" else "RESULT"])
if operation == os.environ["FAIL"]:
    sys.exit(1)
""")
        aws.chmod(0o700)

    def run_script(self, shell, caller, *, result=TOKEN, fail=""):
        if not shutil.which(shell):
            self.skipTest(f"{shell} unavailable")
        calls = self.work / "calls"
        calls.write_text("")
        proc = subprocess.run(
            [*SHELLS[shell], PROFILE],
            cwd=self.work,
            env={
                "PATH": f"{self.work}:{os.environ['PATH']}",
                "HOME": str(self.work),
                "CALLER": caller,
                "RESULT": result,
                "FAIL": fail,
            },
            text=True,
            capture_output=True,
            check=False,
            timeout=15,
        )
        return proc, [json.loads(line) for line in calls.read_text().splitlines()]

    def test_verified_role_selects_its_own_audience(self):
        for shell in SHELLS:
            for env, account in ACCOUNTS.items():
                with self.subTest(shell=shell, env=env):
                    arn = f"arn:aws:sts::{account}:assumed-role/aiws-{env}-jwt/user"
                    proc, calls = self.run_script(shell, arn)
                    self.assertEqual(proc.returncode, 0, proc.stderr)
                    self.assertEqual(proc.stdout, TOKEN + "\n")
                    self.assertNotIn(TOKEN, proc.stderr)
                    identity, issue = calls
                    self.assertEqual(identity[:2], ["sts", "get-caller-identity"])
                    self.assertEqual(issue[:2], ["sts", "get-web-identity-token"])
                    for args, query in [(identity, "Arn"), (issue, "WebIdentityToken")]:
                        for key, value in {
                            "--profile": PROFILE,
                            "--region": "ap-northeast-1",
                            "--query": query,
                            "--output": "text",
                        }.items():
                            self.assertEqual(args[args.index(key) + 1], value)
                        self.assertIn("--no-cli-pager", args)
                    domain = (
                        "aiws.ikuma.cloud"
                        if env == "prod"
                        else f"{env}-aiws.ikuma.cloud"
                    )
                    for key, value in {
                        "--audience": f"https://{domain}",
                        "--signing-algorithm": "RS256",
                        "--duration-seconds": "300",
                    }.items():
                        self.assertEqual(issue[issue.index(key) + 1], value)

    def test_wrong_account_role_or_failed_identity_never_requests_a_token(self):
        prefix = f"arn:aws:sts::{ACCOUNTS['dev']}:assumed-role/aiws-"
        for shell in SHELLS:
            for role, fail in [
                ("prod-jwt", ""),
                ("dev-terraform", ""),
                ("dev-jwt", "get-caller-identity"),
            ]:
                with self.subTest(shell=shell, role=role):
                    proc, calls = self.run_script(
                        shell, f"{prefix}{role}/user", fail=fail
                    )
                    self.assertNotEqual(proc.returncode, 0)
                    self.assertEqual(proc.stdout, "")
                    self.assertEqual(len(calls), 1)
                    self.assertEqual(calls[0][:2], ["sts", "get-caller-identity"])

    def test_failed_or_missing_token_never_reaches_stdout(self):
        caller = f"arn:aws:sts::{ACCOUNTS['dev']}:assumed-role/aiws-dev-jwt/user"
        for shell in SHELLS:
            for result, fail in [(TOKEN, "get-web-identity-token"), ("None", "")]:
                with self.subTest(shell=shell, fail=fail):
                    proc, calls = self.run_script(
                        shell, caller, result=result, fail=fail
                    )
                    self.assertEqual(len(calls), 2)
                    self.assertNotEqual(proc.returncode, 0)
                    self.assertEqual(proc.stdout, "")
                    self.assertNotIn(TOKEN, proc.stderr)
