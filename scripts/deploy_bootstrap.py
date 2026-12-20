"""Deploy the bootstrap stack selected by the caller's AWS account."""

import argparse
import json
import subprocess

from aws_accounts import ACCOUNTS


def deploy(profile, github):
    aws = ["aws", "--profile", profile, "--region", "ap-northeast-1", "--no-cli-pager"]

    def query(service, operation, expression):
        args = [*aws, service, operation, "--query", expression, "--output", "json"]
        return json.loads(subprocess.check_output(args))

    account = query("sts", "get-caller-identity", "Account")
    environments = {number: name for name, number in ACCOUNTS.items()}
    if account not in environments:
        raise SystemExit(f"Unknown AWS account: {account}")
    environment = environments[account]
    stack = f"aiws-{environment}-bootstrap"

    # A direct update of the legacy stack would delete its domain and certificate.
    outputs = query(
        "cloudformation",
        "describe-stacks",
        f"map(&Outputs[].OutputKey, Stacks[?StackName=='{stack}'])",
    )
    if outputs and "ApplicationRoleBoundaryArn" not in (outputs[0] or []):
        raise SystemExit(f"Check {stack} before updating. See bootstrap/MIGRATE.md")

    prompt = f"Deploy {stack} in AWS account {account} (GitHub OIDC: {github})? [y/N] "
    if input(prompt).strip().lower() not in ("y", "yes"):
        raise SystemExit("Cancelled")
    subprocess.run(
        [
            *aws,
            "cloudformation",
            "deploy",
            "--stack-name",
            stack,
            "--template-file",
            "bootstrap/template.yaml",
            "--capabilities",
            "CAPABILITY_NAMED_IAM",
            "--tags",
            "Project=aiws",
            f"Environment={environment}",
            "--parameter-overrides",
            f"GitHubOidcProvider={github}",
        ],
        check=True,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile")
    parser.add_argument("github", choices=("create", "existing", "disabled"))
    args = parser.parse_args()
    try:
        deploy(args.profile, args.github)
    except EOFError:
        raise SystemExit("Cancelled") from None
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode) from None
