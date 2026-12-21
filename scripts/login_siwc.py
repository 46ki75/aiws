"""Sign in to ChatGPT and atomically replace the selected Lambda's upstream grant."""

import argparse
import json
import os
import re
import subprocess
import time
import uuid

from aws_accounts import ACCOUNTS

AWS = ["aws", "--region", "ap-northeast-1", "--no-cli-pager"]


def query(*args, expression):
    raw = subprocess.check_output(
        [*AWS, *args, "--query", expression, "--output", "json"]
    )
    try:
        return json.loads(raw)
    except ValueError:
        raise SystemExit("Could not verify the SIWC credential destination") from None


def destination(environment):
    expected = ACCOUNTS[environment]
    account = subprocess.check_output(
        [*AWS, "sts", "get-caller-identity", "--query", "Account", "--output", "text"]
    )
    if account.strip() != expected.encode():
        raise SystemExit(
            f"Select credentials for the {environment} AWS account ({expected})"
        )
    # A Terraform apply changes $LATEST, not the version serving requests. Only
    # select $LATEST for first provisioning, when there is no live alias yet.
    function = f"aiws-{environment}-siwc"
    aliases = query(
        "lambda",
        "list-aliases",
        "--function-name",
        function,
        expression="Aliases[].Name",
    )
    config = query(
        "lambda",
        "get-function-configuration",
        "--function-name",
        function,
        "--qualifier",
        "green" if "green" in aliases else "$LATEST",
        expression="{table:Environment.Variables.AIWS_SIWC_OAUTH_TABLE,prefix:Environment.Variables.AIWS_SIWC_PARAMETER_PREFIX}",
    )
    table = config["table"]
    if table is None and config["prefix"] == function:
        return None
    if table != f"aiws-{environment}-oauth":
        raise SystemExit(
            "Unexpected SIWC credential destination; check the deployed configuration"
        )
    return table


def revision(table):
    # Read only the revision, never either token. If a refresh or another login
    # wins during browser sign-in, don't overwrite that newer grant.
    item = query(
        "dynamodb",
        "get-item",
        "--table-name",
        table,
        "--consistent-read",
        "--key",
        '{"id":{"S":"active"}}',
        "--projection-expression",
        "revision",
        expression="{revision:Item.revision.S}",
    )
    return item["revision"]


def token(credentials, name):
    value = credentials.get(name)
    if not isinstance(value, str) or not re.fullmatch(r"[!-~]+", value):
        raise SystemExit(f"Missing or invalid {name.replace('_', ' ')}")
    return value


def register(table, prior, credentials, access, *, issued_at=None):
    client = credentials.get("client_id")
    if (
        not isinstance(client, str)
        or not re.fullmatch(r"[A-Za-z0-9_-]{1,200}", client)
        or client == "dynamic_agent_client"
    ):
        raise SystemExit("Expected the issued OAuth client ID")
    lifetime = credentials.get("expires_in")
    kind = credentials.get("token_type")
    if (
        type(lifetime) is not int
        or not 0 < lifetime <= 2**32
        or not isinstance(kind, str)
        or kind.lower() != "bearer"
    ):
        raise SystemExit("Missing or invalid access token lifetime or type")
    expires = (int(time.time()) if issued_at is None else issued_at) + lifetime
    item = {
        "id": {"S": "active"},
        "revision": {"S": str(uuid.uuid4())},
        "client_id": {"S": client},
        "refresh_token": {"S": token(credentials, "refresh_token")},
        "access_token": {"S": access},
        "refresh_at": {"N": str(expires - min(60, max(1, lifetime // 10)))},
        "expires_at": {"N": str(expires)},
    }
    condition = ["--condition-expression", "attribute_not_exists(id)"]
    if prior is not None:
        condition = [
            "--condition-expression",
            "revision = :prior",
            "--expression-attribute-values",
            json.dumps({":prior": {"S": prior}}),
        ]
    # AWS CLI v2 rejects --cli-input-json on a pipe. Send only --item via stdin.
    result = subprocess.run(
        [
            *AWS,
            "dynamodb",
            "put-item",
            "--table-name",
            table,
            "--item",
            "file:///dev/stdin",
            *condition,
        ],
        input=json.dumps(item).encode(),
        capture_output=True,
        check=False,
    )
    if result.returncode:
        raise SystemExit(
            f"Could not confirm login to {table}; check for concurrent rotation or missing access"
        )
    print(
        f"Updated {table}. Warm instances recheck credentials within 60 seconds of active use."
    )


def login(environment="dev"):
    if not os.environ.get("AIWS_SIWC_HOST_ID"):
        raise SystemExit("Set AIWS_SIWC_HOST_ID to this host's stable UUIDv4")
    table = destination(environment)
    prior = revision(table) if table is not None else None
    # Capture only stdout: the browser prompt and fallback URL go to stderr.
    raw = subprocess.check_output(
        ["cargo", "run", "--locked", "--quiet", "-p", "aiws-siwc", "--", "login"]
    )
    issued_at = int(time.time())
    try:
        credentials = json.loads(raw)
    except ValueError:
        raise SystemExit("Invalid sign-in response") from None
    if not isinstance(credentials, dict):
        raise SystemExit("Invalid sign-in response")
    scope = credentials.get("scope")
    if not isinstance(scope, str) or "chatgpt.tokens.use.direct" not in scope.split():
        raise SystemExit("ChatGPT plan usage was not granted")
    access = token(credentials, "access_token")
    # Browser consent can take minutes. Recheck the account and serving store,
    # but keep the original revision for the conditional write.
    if destination(environment) != table:
        raise SystemExit("SIWC credential destination changed; restart sign-in")
    if table is not None:
        register(table, prior, credentials, access, issued_at=issued_at)
        return

    # Legacy alias only: never copy a DynamoDB grant or its refresh token to SSM.
    parameter = f"aiws-{environment}-siwc-access-token"
    result = subprocess.run(
        [
            *AWS,
            "ssm",
            "put-parameter",
            "--name",
            parameter,
            "--type",
            "SecureString",
            "--value",
            "file:///dev/stdin",
            "--overwrite",
        ],
        input=access.encode(),
        capture_output=True,
        check=False,
    )
    if result.returncode:
        raise SystemExit(f"Could not write {parameter}; check ssm:PutParameter access")
    print(
        f"Updated {parameter}. Legacy Lambda instances may retain the previous token."
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("environment", choices=ACCOUNTS, nargs="?", default="dev")
    try:
        login(parser.parse_args().environment)
    except FileNotFoundError as error:
        raise SystemExit(f"Command not found: {error.filename}") from None
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode) from None
