#!/usr/bin/env bash
# One-time handoff from the bootstrap template at efa67d2. Never applies Terraform.
set -euo pipefail

case ${1:-} in
  dev|stg|prod) environment=$1 ;;
  *) echo 'Usage: bash bootstrap/migrate.sh dev|stg|prod' >&2; exit 1 ;;
esac
export AWS_REGION=ap-northeast-1 AWS_PAGER=''
stack="aiws-$environment-bootstrap"
root="terraform/environments/$environment"
work=$(mktemp -d)
printf 'Migration files: %s\n' "$work"

get_template() {
  aws cloudformation get-template --stack-name "$stack" --template-stage Original --output json | jq -erj .TemplateBody
}
deploy() {
  aws cloudformation deploy --stack-name "$stack" --template-file "$1" \
    --capabilities CAPABILITY_NAMED_IAM --tags Project=aiws Environment="$environment" \
    --parameter-overrides GitHubOidcProvider="$github" "${@:2}"
}
add_import() {
  printf 'import {\n  to = %s\n  id = "%s"\n}\n' "$1" "$2" >> "$work/imports.tf"
}

# Fail closed on an unexpected stack or local file, before either stack update.
test -f bootstrap/template.yaml && test -d "$root" || exit 1
if [[ -e "$root/migration.tf" ]]; then
  echo "Review the existing $root/migration.tf before continuing." >&2
  exit 1
fi
get_template > "$work/old.yaml"
aws cloudformation describe-stacks --stack-name "$stack" --output json > "$work/stack.json"
params=$(jq -ce '.Stacks[0].Parameters | map({key:.ParameterKey,value:.ParameterValue}) | from_entries' "$work/stack.json")
test "$(jq -er .Environment <<< "$params")" = "$environment"
github=$(jq -er .GitHubOidcProvider <<< "$params")
logging=$(jq -er .ApiGatewayLogsRole <<< "$params")
account=$(aws sts get-caller-identity --query Account --output text)
aws cloudformation list-stack-resources --stack-name "$stack" --output json |
  jq '.StackResourceSummaries | map({key:.LogicalResourceId,value:.PhysicalResourceId}) | from_entries' > "$work/ids.json"
domain=$(jq -er .ProxyDomain "$work/ids.json")
certificate=$(jq -er .ProxyCertificate "$work/ids.json")
aws apigateway get-domain-name --domain-name "$domain" --output json > "$work/domain.json"
jq -e --arg cert "$certificate" '.regionalCertificateArn == $cert and .domainNameStatus == "AVAILABLE"' "$work/domain.json" > /dev/null
add_import module.account_baseline.aws_acm_certificate.proxy "$certificate"
add_import module.account_baseline.aws_api_gateway_domain_name.proxy "$domain"
if [[ $environment == dev ]]; then
  test "$logging" = create
  role=$(jq -er .ApiGatewayCloudWatchRole "$work/ids.json")
  test "$role" = aiws-dev-apigateway-logs
  test "$(aws apigateway get-account --query cloudwatchRoleArn --output text)" = "arn:aws:iam::$account:role/$role"
  add_import module.proxy_api.aws_iam_role.logs "$role"
  add_import module.proxy_api.aws_iam_role_policy_attachment.logs "$role/arn:aws:iam::aws:policy/service-role/AmazonAPIGatewayPushToCloudWatchLogs"
  add_import module.proxy_api.aws_api_gateway_account.logging "$account"
else
  test "$logging" = unmanaged
fi

# Normalize the four policies so an interrupted retention step can be rerun.
awk '/^  [A-Za-z0-9]+:$/ {move = 0}
  /^  (ProxyCertificate|ProxyDomain|ApiGatewayAccount|ApiGatewayCloudWatchRole):$/ {
    move = 1; n++; print; print "    DeletionPolicy: Retain"; print "    UpdateReplacePolicy: Retain"; next
  }
  move && /^    (DeletionPolicy|UpdateReplacePolicy):/ {next}
  {print}
  END {if (n != 4) exit 1}' "$work/old.yaml" > "$work/retain.yaml"
if ! cmp -s "$work/old.yaml" "$work/retain.yaml"; then
  # Only the legacy template has an Environment parameter.
  deploy "$work/retain.yaml" Environment="$environment" ApiGatewayLogsRole="$logging"
fi

# Never remove resources unless the deployed template actually protects them.
get_template | cmp "$work/retain.yaml" -
deploy bootstrap/template.yaml
cp "$work/imports.tf" "$root/migration.tf"
printf 'Ready to plan: %s/migration.tf (see bootstrap/MIGRATE.md)\n' "$root"
