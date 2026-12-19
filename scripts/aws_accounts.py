"""Resolve the AWS account for local sign-in and GitHub Actions."""

import argparse

ACCOUNTS = {"dev": "741297776677", "stg": "211307046118", "prod": "722285836028"}

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("environment", choices=ACCOUNTS)
    print(f"account={ACCOUNTS[parser.parse_args().environment]}")
