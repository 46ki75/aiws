# /// script
# requires-python = ">=3.14"
# dependencies = ["boto3==1.45.5"]
# ///
"""Publish or roll back SIWC, testing the exact numbered version before cutover."""

import argparse
import base64
import hashlib
import json
import os
import re
from pathlib import Path

from aws_accounts import ACCOUNTS


def version(value):
    if not re.fullmatch(r"[1-9][0-9]*", value):
        raise ValueError("Expected a numbered Lambda version")
    return value


def publish(client, function, package):
    code = package.read_bytes()
    digest = base64.b64encode(hashlib.sha256(code).digest()).decode()
    current = client.get_function_configuration(FunctionName=function)
    result = client.update_function_code(
        FunctionName=function,
        ZipFile=code,
        RevisionId=current["RevisionId"],
        Publish=True,
    )
    if result["CodeSha256"] != digest:
        raise RuntimeError("Lambda returned a different code digest")
    candidate = version(result["Version"])
    client.get_waiter("function_updated").wait(FunctionName=function)
    return candidate


def smoke_test(client, function, candidate):
    # Omit the validated key ID and use an invalid body so even an auth regression
    # cannot send a smoke test to the upstream inference service.
    event = {
        "path": "/siwc/api-key/v1/responses",
        "httpMethod": "POST",
        "requestContext": {"httpMethod": "POST"},
        "headers": {"content-type": "application/json"},
        "body": "[]",
    }
    response = client.invoke_with_response_stream(
        FunctionName=function, Qualifier="blue", Payload=json.dumps(event).encode()
    )
    if response["ExecutedVersion"] != candidate:
        raise RuntimeError("Blue did not invoke the candidate version")
    data = bytearray()
    complete = False
    for event in response["EventStream"]:
        if "InvokeComplete" in event:
            if event["InvokeComplete"].get("ErrorCode"):
                raise RuntimeError("Lambda reported a streaming invocation failure")
            complete = True
        else:
            data.extend(event["PayloadChunk"]["Payload"])
            if len(data) > 16384:
                raise RuntimeError("Unexpected smoke test response size")
    metadata, delimiter, body = data.partition(b"\0" * 8)
    if not (
        complete
        and delimiter
        and json.loads(metadata)["statusCode"] == 401
        and json.loads(body)["error"]["type"] == "authentication_error"
    ):
        raise RuntimeError("Expected the proxy to reject unauthenticated requests")


def release(client, function, *, package=None, rollback=None):
    if (package is None) == (rollback is None):
        raise ValueError("Specify either a package or a rollback version")
    # GetAlias accepts a qualified FunctionName for alias-scoped IAM reads.
    # UpdateAlias requires the unqualified function and a separate Name.
    green = client.get_alias(FunctionName=f"{function}:green", Name="green")
    blue = client.get_alias(FunctionName=f"{function}:blue", Name="blue")
    for alias in (green, blue):
        if alias.get("RoutingConfig", {}).get("AdditionalVersionWeights"):
            raise RuntimeError("Refusing to change a weighted alias")
    previous = version(green["FunctionVersion"])
    candidate = (
        version(rollback)
        if rollback is not None
        else publish(client, function, package)
    )
    if rollback is not None and int(candidate) >= int(previous):
        raise ValueError("Rollback requires an earlier published version")

    def move(alias):
        client.update_alias(
            FunctionName=function,
            Name=alias["Name"],
            FunctionVersion=candidate,
            RevisionId=alias["RevisionId"],
        )

    move(blue)
    smoke_test(client, function, candidate)
    # Record the rollback target before the conditional write, even if its reply is lost.
    message = f"{function}: previous green version **{previous}**, tested blue version **{candidate}**"
    print(message, flush=True)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(summary).open("a") as output:
            print(message, file=output)
    move(green)
    print(f"Green now serves version {candidate}")


def main(session, argv=None):
    functions = {f"aiws-{env}-siwc": account for env, account in ACCOUNTS.items()}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("function", choices=functions)
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--package", type=Path)
    target.add_argument("--rollback")
    args = parser.parse_args(argv)
    expected = functions[args.function]
    if session.client("sts").get_caller_identity()["Account"] != expected:
        raise SystemExit(f"Select AWS account {expected} for {args.function}")
    release(
        session.client("lambda"),
        args.function,
        package=args.package,
        rollback=args.rollback,
    )


if __name__ == "__main__":
    import boto3

    main(boto3.Session(region_name="ap-northeast-1"))
