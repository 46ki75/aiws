"""Sign in to ChatGPT and atomically replace the selected Lambda's upstream grant."""

import argparse
import json
import os
import re
import subprocess
import time
import uuid

from aws_accounts import ACCOUNTS
from release_siwc import version

AWS = ["aws", "--region", "ap-northeast-1", "--no-cli-pager"]


def query(*args, expression):
    raw = subprocess.check_output(
        [*AWS, *args, "--query", expression, "--output", "json"]
    )
    try:
        return json.loads(raw)
    except ValueError:
        raise SystemExit("Could not verify the SIWC credential destination") from None


def configuration(function, qualifier):
    return query(
        "lambda",
        "get-function-configuration",
        "--function-name",
        function,
        "--qualifier",
        qualifier,
        expression="{table:Environment.Variables.AIWS_SIWC_OAUTH_TABLE,prefix:Environment.Variables.AIWS_SIWC_PARAMETER_PREFIX}",
    )


def destination(environment, *, candidate, legacy_version):
    expected = ACCOUNTS[environment]
    account = subprocess.check_output(
        [*AWS, "sts", "get-caller-identity", "--query", "Account", "--output", "text"]
    )
    if account.strip() != expected.encode():
        raise SystemExit(
            f"Select credentials for the {environment} AWS account ({expected})"
        )
    function = f"aiws-{environment}-siwc"
    expected_table = f"aiws-{environment}-oauth"
    if legacy_version is not None:
        # Terraform retires the shared SSM permission and the $LATEST prefix
        # together. A published version alone cannot tell us it was retired.
        latest = configuration(function, "$LATEST")
        if latest != {"prefix": function, "table": expected_table}:
            raise SystemExit("Expected OAuth with legacy_ssm enabled on $LATEST")
        target = configuration(function, legacy_version)
        if target != {"prefix": function, "table": None}:
            raise SystemExit(
                "Expected an SSM-only rollback version for this environment"
            )
        return None

    # Target the next release only for first provisioning or explicit recovery.
    qualifier = "$LATEST"
    if not candidate and "green" in query(
        "lambda",
        "list-aliases",
        "--function-name",
        function,
        expression="Aliases[].Name",
    ):
        qualifier = "green"
    config = configuration(function, qualifier)
    table = config["table"]
    if not candidate and table is None and config["prefix"] == function:
        return None
    if table != expected_table:
        raise SystemExit(
            "Unexpected SIWC credential destination; check the deployed configuration"
        )
    return table


def grant_metadata(table):
    # Project the key too: an existing item without a revision needs a
    # different write condition from a missing item. Never read either token.
    item = query(
        "dynamodb",
        "get-item",
        "--table-name",
        table,
        "--consistent-read",
        "--key",
        '{"id":{"S":"active"}}',
        "--projection-expression",
        "id, revision",
        expression="{id:Item.id.S,revision:Item.revision}",
    )
    return item if item["id"] is not None else None


def token(credentials, name):
    value = credentials.get(name)
    if not isinstance(value, str) or not re.fullmatch(r"[!-~]+", value):
        raise SystemExit(f"Missing or invalid {name.replace('_', ' ')}")
    return value


def access_lifetime(credentials):
    lifetime = credentials.get("expires_in")
    kind = credentials.get("token_type")
    if (
        type(lifetime) is not int
        or not 0 < lifetime <= 2**32
        or not isinstance(kind, str)
        or kind.lower() != "bearer"
    ):
        raise SystemExit("Missing or invalid access token lifetime or type")
    return lifetime


def register(table, prior, credentials, access, *, issued_at=None):
    client = credentials.get("client_id")
    if (
        not isinstance(client, str)
        or not re.fullmatch(r"[A-Za-z0-9_-]{1,200}", client)
        or client == "dynamic_agent_client"
    ):
        raise SystemExit("Expected the issued OAuth client ID")
    lifetime = access_lifetime(credentials)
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
    if prior is None:
        condition = ["--condition-expression", "attribute_not_exists(id)"]
    elif prior["revision"] is None:
        condition = [
            "--condition-expression",
            "attribute_exists(id) AND attribute_not_exists(revision)",
        ]
    else:
        condition = [
            "--condition-expression",
            "revision = :prior",
            "--expression-attribute-values",
            json.dumps({":prior": prior["revision"]}),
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


def login(environment="dev", *, candidate=False, legacy_version=None):
    if legacy_version is not None:
        if candidate:
            raise SystemExit("Choose either --candidate or --legacy-version")
        try:
            version(legacy_version)
        except ValueError as error:
            raise SystemExit(str(error)) from None
    if not os.environ.get("AIWS_SIWC_HOST_ID"):
        raise SystemExit("Set AIWS_SIWC_HOST_ID to this host's stable UUIDv4")
    table = destination(environment, candidate=candidate, legacy_version=legacy_version)
    prior = grant_metadata(table) if table is not None else None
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
    # Browser consent can take minutes. Recheck the account and target store,
    # but keep the original revision for the conditional write.
    if (
        destination(environment, candidate=candidate, legacy_version=legacy_version)
        != table
    ):
        raise SystemExit("SIWC credential destination changed; restart sign-in")
    if table is not None:
        register(table, prior, credentials, access, issued_at=issued_at)
        return

    # Legacy versions only: never copy a DynamoDB grant or refresh token to SSM.
    expires = None
    if legacy_version is not None:
        expires = issued_at + access_lifetime(credentials)
        if expires <= time.time():
            raise SystemExit("Access token already expired; restart sign-in")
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
    if expires is not None:
        expiry = time.strftime("%Y-%m-%d %H:%M:%S UTC", time.gmtime(expires))
        print(f"Estimated access token expiry for version {legacy_version}: {expiry}.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("environment", choices=ACCOUNTS, nargs="?", default="dev")
    target = parser.add_mutually_exclusive_group()
    target.add_argument(
        "--candidate",
        action="store_true",
        help="Recover the OAuth table configured on $LATEST, never the legacy SSM parameter",
    )
    target.add_argument(
        "--legacy-version",
        metavar="N",
        help="Prepare a fresh SSM access token before rolling back to version N",
    )
    args = parser.parse_args()
    try:
        login(
            args.environment,
            candidate=args.candidate,
            legacy_version=args.legacy_version,
        )
    except FileNotFoundError as error:
        raise SystemExit(f"Command not found: {error.filename}") from None
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode) from None
