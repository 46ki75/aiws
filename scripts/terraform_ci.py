"""Plan on a protected runner; never publish raw plans, state, or gateway keys."""

import hashlib
import json
import os
import subprocess
import tempfile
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


def review(environment, commit, plan):
    # Omit the plan timestamp and runner-specific metadata when comparing runs.
    changes = sorted(plan["resource_changes"], key=lambda item: item["address"])
    for item in changes:
        actions = item["change"]["actions"]
        if actions != ["no-op"]:
            print(f"{','.join(actions)} {item['address']}")
        if any(action in ("delete", "forget") for action in actions):
            raise SystemExit("Review destructive or state-removal changes locally.")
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
    root = f"terraform/environments/{environment}"
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "review.tfplan"
        terraform(root, "init", "-input=false", "-lockfile=readonly")
        terraform(root, "plan", "-input=false", "-lock-timeout=2m", f"-out={path}")
        plan = json.loads(terraform(root, "show", "-json", str(path)))
        digest = review(environment, commit, plan)
        print(f"{environment} at {commit} · plan digest: {digest}", flush=True)
        if not apply_plan:
            return
        if apply_plan != digest:
            raise SystemExit("The plan, target, or commit changed. Review a new plan.")
        terraform(root, "apply", "-input=false", "-lock-timeout=2m", str(path))
        print(f"Applied the reviewed {environment} plan.")


if __name__ == "__main__":
    run(os.environ["TARGET"], os.environ["GITHUB_SHA"], os.environ["APPLY_PLAN"])
