#!/bin/sh
# Capture stdout in a private shell: jwt=$(sh scripts/issue_jwt.sh aiws-dev-jwt)
set +x
set -eu

if [ "$#" -ne 1 ] || [ -z "$1" ] || [ "${1#-}" != "$1" ]; then
    echo 'Usage: sh scripts/issue_jwt.sh <jwt-role-profile>' >&2
    exit 2
fi

set -- --profile "$1" --region ap-northeast-1 --no-cli-pager --no-cli-auto-prompt --output text
caller=$(aws sts get-caller-identity "$@" --query Arn)
case $caller in
    arn:aws:sts::741297776677:assumed-role/aiws-dev-jwt/?*) audience=https://dev-aiws.ikuma.cloud ;;
    arn:aws:sts::211307046118:assumed-role/aiws-stg-jwt/?*) audience=https://stg-aiws.ikuma.cloud ;;
    arn:aws:sts::722285836028:assumed-role/aiws-prod-jwt/?*) audience=https://aiws.ikuma.cloud ;;
    *) echo 'Select the AIWS JWT role for the matching AWS account.' >&2; exit 1 ;;
esac

jwt=$(aws sts get-web-identity-token "$@" --audience "$audience" \
    --signing-algorithm RS256 --duration-seconds 300 --query WebIdentityToken)
# AWS CLI text output can be "None" for a missing field.
case $jwt in
    *[!A-Za-z0-9._-]*|*.*.*.*) ;;
    ?*.?*.?*) printf '%s\n' "$jwt"; exit 0 ;;
esac
echo 'STS did not return a compact JWT.' >&2
exit 1
