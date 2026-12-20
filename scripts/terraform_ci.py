"""Review resource actions and apply only a matching plan after approval."""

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
    if plan["errored"] or not plan["complete"]:
        raise SystemExit("Terraform did not produce a complete plan.")
    changes = sorted(plan.get("resource_changes", []), key=lambda item: item["address"])
    lines = []
    for item in changes:
        actions = item["change"]["actions"]
        if actions == ["no-op"]:
            continue
        line = f"{','.join(actions)} {item['address']}"
        print(line)
        lines.append(f"    {line}")
        if any(action in ("delete", "forget") for action in actions):
            raise SystemExit("Review destructive or state-removal changes locally.")
        if item.get("mode") != "data":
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
    if not plan["applyable"]:
        return None, "No changes. Skipping apply."

    # Compare the changes, not runner-specific metadata or the plan timestamp.
    outputs = plan.get("output_changes", {})
    payload = [environment, commit, changes, outputs]
    digest = hashlib.sha256(json.dumps(payload, sort_keys=True).encode()).hexdigest()
    output_count = sum(c["actions"] != ["no-op"] for c in outputs.values())
    summary = "\n".join(
        [
            f"Resource actions: {len(lines)} · Output changes: {output_count} · Values omitted.\n",
            *lines,
            f"\nReview before approving `aiws-{environment}` to apply.",
        ]
    )
    return digest, summary


def run(environment, commit, reviewed_digest=None):
    if environment not in ("stg", "prod"):
        raise SystemExit("Expected stg or prod")
    if reviewed_digest is not None and not re.fullmatch(
        r"[0-9a-f]{64}", reviewed_digest
    ):
        raise SystemExit("Missing or invalid plan digest from the plan job.")
    root = f"terraform/environments/{environment}"
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "review.tfplan"
        terraform(root, "init", "-input=false", "-lockfile=readonly")
        terraform(root, "plan", "-input=false", "-lock-timeout=2m", f"-out={path}")
        plan = json.loads(terraform(root, "show", "-json", str(path)))
        digest, summary = review(environment, commit, plan)
        if reviewed_digest is None:
            with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a") as output:
                print(f"### Terraform plan: {environment} at `{commit}`\n", file=output)
                print(summary, file=output)
            with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
                if digest is None:
                    print("changes=false", file=output)
                else:
                    print(f"changes=true\ndigest={digest}", file=output)
            return
        if reviewed_digest != digest:
            raise SystemExit("The plan, target, or commit changed. Start a new run.")
        terraform(root, "apply", "-input=false", "-lock-timeout=2m", str(path))
        print(f"Applied the reviewed {environment} plan.")


if __name__ == "__main__":
    run(os.environ["TARGET"], os.environ["GITHUB_SHA"], os.getenv("REVIEWED_DIGEST"))
