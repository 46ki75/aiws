"""Sign in with ChatGPT and replace the dev Lambda's access token in SSM."""

import json
import os
import re
import subprocess

AWS = ["aws", "--region", "ap-northeast-1", "--no-cli-pager"]
ACCOUNT = "741297776677"
PARAMETER = "aiws-dev-siwc-access-token"


def login():
    if not os.environ.get("AIWS_SIWC_HOST_ID"):
        raise SystemExit("Set AIWS_SIWC_HOST_ID to this host's stable UUIDv4")
    account = subprocess.check_output(
        [*AWS, "sts", "get-caller-identity", "--query", "Account", "--output", "text"]
    )
    if account.strip() != ACCOUNT.encode():
        raise SystemExit(f"Select credentials for the dev AWS account ({ACCOUNT})")

    # Capture only stdout: the browser prompt and fallback URL go to stderr.
    raw = subprocess.check_output(
        ["cargo", "run", "--locked", "--quiet", "-p", "aiws-siwc", "--", "login"]
    )
    try:
        credentials = json.loads(raw)
    except ValueError:
        raise SystemExit("Invalid sign-in response") from None
    if not isinstance(credentials, dict):
        raise SystemExit("Invalid sign-in response")
    scope = credentials.get("scope")
    if not isinstance(scope, str) or "chatgpt.tokens.use.direct" not in scope.split():
        raise SystemExit("ChatGPT plan usage was not granted")
    token = credentials.get("access_token")
    if not isinstance(token, str) or not re.fullmatch(r"[!-~]+", token):
        raise SystemExit("Missing or invalid ChatGPT access token")

    # Keep credentials out of process arguments, temporary files and error output.
    result = subprocess.run(
        [
            *AWS,
            "ssm",
            "put-parameter",
            "--name",
            PARAMETER,
            "--type",
            "SecureString",
            "--value",
            "file:///dev/stdin",
            "--overwrite",
        ],
        input=token.encode(),
        capture_output=True,
    )
    if result.returncode:
        raise SystemExit(f"Could not write {PARAMETER}; check ssm:PutParameter access")
    print(f"Updated {PARAMETER}. Warm Lambda instances retain the previous token.")


if __name__ == "__main__":
    try:
        login()
    except FileNotFoundError as error:
        raise SystemExit(f"Command not found: {error.filename}") from None
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode) from None
