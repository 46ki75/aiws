# Release SIWC in dev

Terraform creates `aiws-dev-siwc` and points `blue` and `green` at its first
published version. After that, [Release SIWC](../../../.github/workflows/release-siwc.yml)
controls code deployment and alias targets. `blue` is for testing; `green` is the
live target. The [Regional REST API](../proxy-api/) invokes only `green`.
Its public endpoint is disabled by default.

## Upgrade from two client credentials

Keep the endpoint disabled during migration. [Sign in with ChatGPT](#sign-in-with-chatgpt)
if needed, then [release](#deploy-or-roll-back) the new Lambda **before** updating
bootstrap and applying Terraform. Both IAM changes remove access to the old proxy
secret. Terraform does not update existing Lambda code. Verify that the deployed
stage requires a key on all three methods before enabling access.

Keep the old parameter for rollback. To roll back to a two-credential version,
first restore its SSM read permission in both the bootstrap boundary and the
execution role, and restore the client's Bearer header.

## First deployment

[Bootstrap Terraform](../../../bootstrap/DEPLOY.md) in account `741297776677`.
Before applying Terraform, [check the regional logging role](../../../bootstrap/DEPLOY.md#api-gateway-logging)
and arrange [DNS validation for `dev-aiws.ikuma.cloud`](../../../bootstrap/DEPLOY.md#proxy-domains).
Enable GitHub OIDC in the stack to create the separate release role on the next
Terraform apply. Protect the `aiws-dev` GitHub environment with required reviewers
and restrict deployments to `main`. Treat release approval as permission to run
code with the Lambda execution role.

Install the local tools from the repository root:

```sh
mise install
rustup toolchain install --no-self-update
```

[Sign in with ChatGPT](#sign-in-with-chatgpt) to set the upstream access token.
Never pass it to Terraform, GitHub Actions, or inference clients.

Dev uses shared concurrency while the quota request is pending. Select the
[shared Terraform role](../../../bootstrap/DEPLOY.md#run-terraform-locally) and
run these commands from the repository root. Verify that the ARN identifies
`assumed-role/aiws-dev-terraform/` in the dev account.

```sh
export AWS_REGION=ap-northeast-1
aws sts get-caller-identity --query Arn --output text
mise run --silent check
mise run --silent rust:build:lambda
terraform -chdir=terraform/environments/dev init -lockfile=readonly
terraform -chdir=terraform/environments/dev plan
```

After reviewing the plan, run `terraform -chdir=terraform/environments/dev apply`.
Check `terraform -chdir=terraform/environments/dev output siwc_lambda` for both
alias ARNs and a non-null `release_role_arn` before using GitHub Actions.

## Sign in with ChatGPT

Use AWS CLI v2 with dev credentials that allow `ssm:PutParameter`, not the
Terraform role. Export `AIWS_SIWC_HOST_ID` in your shell profile. If this host
has no ID yet, run `python -m uuid` once and reuse the resulting UUIDv4.
The task does not load `.env`.

```sh
mise run --silent siwc:login:dev
```

The task checks the dev account before opening your browser. Grant ChatGPT
plan access. The task writes only the access token to `aiws-dev-siwc-access-token`
as a `SecureString` in `ap-northeast-1` using the default `aws/ssm` key. It
replaces the previous value without changing gateway keys or Lambda versions.

Repeat the task when the access token expires. There is no automatic refresh or
conversation history yet. Lambda loads the token at cold start; warm instances
keep their previous value. Rolling back a release does not roll back secrets.

## Client keys and usage

The [dev root](../../environments/dev/main.tf) lists client names under
`usage_plan.clients`. Each gets a generated gateway key and a separate quota of
1,000 requests per day across all three routes. The stage also throttles each
method at 1 request per second with a burst of 5, shared across clients.
[These limits are best effort](https://docs.aws.amazon.com/apigateway/latest/developerguide/api-gateway-api-usage-plans.html),
not ceilings on simultaneous streams, inference tokens, or cost.

Send `X-API-Key: <gateway key>` on every `/siwc/api-key` request. No Bearer
token is required. API Gateway checks the key; Lambda requires its ID in the
REST request context and strips client credentials before routing. Restrict
direct Lambda invocation: an IAM caller with invoke permission can supply
that context. The `/siwc/jwt` routes are not configured.

**Anyone with a valid key can use all three routes.** [AWS advises against
using usage-plan keys alone for access control](https://docs.aws.amazon.com/apigateway/latest/developerguide/api-gateway-api-usage-plans.html#apigateway-usage-plans-best-practices).
The key ID check is not a second authorization layer.

After applying Terraform, retrieve the Pi key without printing it. Use a
private shell with tracing disabled. Terraform outputs key IDs, not values,
but the generated values are stored in state. **Do not share raw plans.**
AWS provider 6.75.0 can display the key when removing its usage plan association.

```sh
api=$(terraform -chdir=terraform/environments/dev output -json proxy_api)
AIWS_GATEWAY_KEY=$(aws apigateway get-api-key --region ap-northeast-1 \
  --api-key "$(jq -er .api_key_ids.pi <<<"$api")" --include-value --query value --output text)
export AIWS_GATEWAY_KEY
```

Use a separate key per client. To rotate one, add a new client name, apply,
switch clients after the new key propagates, then remove the old name and
apply again.

For daily used and remaining requests per key, open the API Gateway usage
plan report or run [`aws apigateway get-usage`](https://docs.aws.amazon.com/cli/latest/reference/apigateway/get-usage.html)
with the plan ID and a date range. For example, to check Pi today:

```sh
today=$(date -u +%F)
aws apigateway get-usage --region ap-northeast-1 \
  --usage-plan-id "$(jq -er .usage_plan_id <<<"$api")" \
  --key-id "$(jq -er .api_key_ids.pi <<<"$api")" \
  --start-date "$today" --end-date "$today" --query 'items.* | [0]'
```

For troubleshooting, run this CloudWatch Logs Insights query against
`/aws/apigateway/aiws-dev-proxy` (seven-day retention):

```text
filter apiKeyId != "-"
| stats count(*) as requests by apiKeyId, resourcePath, status
| sort requests desc
```

The access log records key IDs, not key values, tokens, or bodies. Detailed
method metrics and execution logging stay off.

## Enable the dev endpoint

Before enabling public access, check the available concurrency:

```sh
aws lambda get-account-settings --region ap-northeast-1 --query AccountLimit.UnreservedConcurrentExecutions
```

Once the result is at least 120, uncomment `reserved_concurrent_executions = 20`
in the dev root, then review and apply the plan. The limit covers both aliases
together. [Lambda requires 100 executions to remain unreserved](https://docs.aws.amazon.com/lambda/latest/dg/configuration-concurrency.html).

To accept public requests, set `public_endpoint_enabled = true` in the dev root,
then review and apply again. This enables the `execute-api` stage URL and maps
the domain root to the same stage. `invoke_url` returns `https://dev-aiws.ikuma.cloud`
without a `/dev` prefix. Setting the flag to `false` removes the mapping and
disables the stage URL without deleting the domain or certificate.

Test with a JSON array so a valid key reaches request validation without
starting inference:

```sh
url=$(terraform -chdir=terraform/environments/dev output -json proxy_api | jq -er .invoke_url)
curl -i --json '[]' "$url/siwc/api-key/v1/responses"
printf 'X-API-Key: %s\n' "$AIWS_GATEWAY_KEY" | curl -i -H @- --json '[]' "$url/siwc/api-key/v1/responses"
```

Expect `403` from API Gateway without a key, then `422` from the Responses
handler with a valid key. The same test with a valid key returns `400` on
`/siwc/api-key/v1/chat/completions` and `/siwc/api-key/v1/messages`.

## Configure Pi

Copy [the example models.json](../../../examples/pi/models.json) to
`~/.pi/agent/models.json`. If the file already exists, merge only the
`aiws-dev-siwc` entry into `providers`. Choose a model available to your
ChatGPT account.

Before sending credentials, verify that `baseUrl` matches the [enabled dev
`invoke_url`](#enable-the-dev-endpoint) followed by `/siwc/api-key`. Pi's
Anthropic Messages client appends `/v1/messages` itself.

Export [the gateway key](#client-keys-and-usage) as `AIWS_GATEWAY_KEY` in the
shell that launches Pi. The Messages client sends `apiKey` as `X-API-Key`.
If upgrading the example, replace the provider entry rather than keeping the
old `authHeader` and `headers` fields.

```sh
pi --list-models aiws-dev-siwc
pi --model aiws-dev-siwc/gpt-6.3-astra
```

## Deploy or roll back

Run **Actions → Release SIWC → Run workflow** on `main`:

- **deploy** builds and checks the selected commit, then publishes the ZIP.
- **rollback** skips the build. Enter the previous green version number from the
  deployment summary in `rollback_version`.

Both operations move `blue` first and invoke it directly with a REST event
that lacks a gateway key ID. The test checks the executed version and a
streamed `401` authentication error. It bypasses API Gateway and does not
perform inference or verify the upstream token. If the test fails, `green` stays
unchanged. Otherwise the workflow records the previous
version and [conditionally updates the alias](https://docs.aws.amazon.com/lambda/latest/api/API_UpdateAlias.html).
If the update result is unclear, check the live target before retrying:

```sh
aws lambda get-alias --region ap-northeast-1 --function-name aiws-dev-siwc \
  --name green --query FunctionVersion --output text
```
