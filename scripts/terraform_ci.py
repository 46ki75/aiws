"""Plan on a protected runner; never publish raw plans, state, or gateway keys."""

import base64
import hashlib
import io
import json
import os
import re
import subprocess
import tempfile
import zipfile
from pathlib import Path


def terraform(root, command, *args):
    result = subprocess.run(
        ["terraform", f"-chdir={root}", command, *args],
        capture_output=True,
        check=False,
    )
    if result.returncode:
        raise SystemExit(
            f"Terraform {command} failed in {root}. Inspect the plan locally; "
            "Terraform diagnostics can contain credentials."
        )
    return result.stdout


def check_function(root, change):
    after = change["after"]
    if after.get("publish") is not False or after.get("layers"):
        raise SystemExit("Use a SIWC release for Lambda code and versions.")
    if change["actions"] == ["update"]:
        # These inputs trigger UpdateFunctionCode in the AWS provider.
        for key in (
            "filename",
            "source_code_hash",
            "code_sha256",
            "architectures",
            "image_uri",
            "s3_bucket",
            "s3_key",
            "s3_object_version",
            "source_kms_key_arn",
        ):
            if change["before"].get(key) != after.get(key) or change.get(
                "after_unknown", {}
            ).get(key):
                raise SystemExit("Use a SIWC release to change Lambda code.")
        return

    # The provider reads filename at apply time, not from the saved plan.
    filename = "./.terraform/siwc-placeholder.zip"
    if change["actions"] != ["create"] or after.get("filename") != filename:
        raise SystemExit("Use a SIWC release for application packages.")
    data = (root / filename).read_bytes()
    digest = base64.b64encode(hashlib.sha256(data).digest()).decode()
    if digest != after.get("source_code_hash"):
        raise SystemExit("The Lambda placeholder differs from the plan.")
    with zipfile.ZipFile(io.BytesIO(data)) as package:
        if (
            package.namelist() != ["bootstrap"]
            or package.read("bootstrap") != b"#!/bin/sh\nexit 1\n"
        ):
            raise SystemExit("Expected an inert Lambda placeholder.")


def review(environment, commit, plan):
    # Omit the plan timestamp and runner-specific metadata when comparing runs.
    changes = sorted(plan["resource_changes"], key=lambda item: item["address"])
    for item in changes:
        actions = item["change"]["actions"]
        if actions != ["no-op"]:
            print(f"{','.join(actions)} {item['address']}")
        if any(action in ("delete", "forget") for action in actions):
            raise SystemExit("Review destructive or state-removal changes locally.")
        if actions != ["no-op"] and item.get("mode") != "data":
            if item["type"] == "aws_lambda_alias":
                raise SystemExit("Only a SIWC release may manage Lambda aliases.")
            if item["type"] == "aws_lambda_function":
                check_function(
                    Path("terraform/environments") / environment, item["change"]
                )
        if item["type"] == "aws_api_gateway_account" and actions == ["create"]:
            role = subprocess.check_output(
                [
                    "aws",
                    "apigateway",
                    "get-account",
                    "--query",
                    "cloudwatchRoleArn",
                    "--output",
                    "text",
                ]
            )
            if role.strip() != b"None":
                raise SystemExit(
                    "The regional API Gateway logging role is already managed."
                )
    payload = [environment, commit, changes, plan.get("output_changes", {})]
    return hashlib.sha256(json.dumps(payload, sort_keys=True).encode()).hexdigest()


def run(environment, commit, apply_plan):
    if environment not in ("stg", "prod"):
        raise SystemExit("Expected stg or prod")
    if apply_plan and not re.fullmatch(r"[0-9a-f]{64}", apply_plan):
        raise SystemExit(
            "Use the 64-character apply_plan value from the Terraform plan summary."
        )
    root = f"terraform/environments/{environment}"
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "review.tfplan"
        terraform(root, "init", "-input=false", "-lockfile=readonly")
        terraform(root, "plan", "-input=false", "-lock-timeout=2m", f"-out={path}")
        plan = json.loads(terraform(root, "show", "-json", str(path)))
        digest = review(environment, commit, plan)
        print(f"{environment} at {commit} · plan digest: {digest}", flush=True)
        if not apply_plan:
            if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
                with Path(summary).open("a") as output:
                    print(
                        f"### Terraform plan: {environment} at `{commit}`", file=output
                    )
                    print(
                        f"\nReview the resource actions in the log, then copy `apply_plan`:\n\n```\n{digest}\n```",
                        file=output,
                    )
            return
        if apply_plan != digest:
            raise SystemExit("The plan, target, or commit changed. Review a new plan.")
        terraform(root, "apply", "-input=false", "-lock-timeout=2m", str(path))
        print(f"Applied the reviewed {environment} plan.")


if __name__ == "__main__":
    run(os.environ["TARGET"], os.environ["GITHUB_SHA"], os.environ["APPLY_PLAN"])
