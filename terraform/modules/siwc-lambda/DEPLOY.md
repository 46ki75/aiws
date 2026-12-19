# Release SIWC in dev

Terraform creates `aiws-dev-siwc` and points `blue` and `green` at its first
published version. After that, [Release SIWC](../../../.github/workflows/release-siwc.yml)
controls code deployment and alias targets. `blue` is for testing; `green` is the
live target. The [Regional REST API](../proxy-api/) invokes only `green`.
The dev root maps the stage to `https://dev-aiws.ikuma.cloud` only. Set
`public_endpoint_enabled = false` in the [dev root](../../environments/dev/main.tf)
before a first deployment or migration, then [enable access](#enable-the-dev-endpoint)
after verification.

## Upgrade from two client credentials

Keep the endpoint disabled during migration. [Sign in with ChatGPT](#sign-in-with-chatgpt)
if needed, then [release](#deploy-or-roll-back) the new Lambda **before** updating
bootstrap and applying Terraform. Both IAM changes remove access to the old proxy
secret. Terraform does not update existing Lambda code.

Keep the old parameter for rollback. To roll back to a two-credential version,
first restore its SSM read permission in both the bootstrap boundary and the
execution role, and restore the client's Bearer header.

## Add JWT routes to an existing API

Keep public access disabled. [Release the dual-route Lambda](#deploy-or-roll-back)
to `green` before applying the dev Terraform plan. Check that the [OpenAPI
definition](../proxy-api/siwc.tf) includes every intended route: the import
**overwrites** the REST API definition. The [migration](../proxy-api/migration.tf)
removes the old route resources from Terraform state without deleting them
separately. It keeps the previous deployment in AWS as an unmanaged rollback
snapshot. Record its ID before applying. The stage and usage-plan keys should
not be replaced.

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

Dev reserves 20 Lambda executions. Before the first reservation, check the
[regional concurrency limit](#enable-the-dev-endpoint). Select the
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

## Client authentication

Both prefixes accept streaming POST requests at `/v1/responses`, `/v1/messages`
and `/v1/chat/completions`. Choose one credential per request:

| Prefix | Header | API Gateway check |
| --- | --- | --- |
| `/siwc/jwt` | `Authorization: Bearer <JWT>` | [Native REST JWT authorizer](https://docs.aws.amazon.com/apigateway/latest/developerguide/rest-api-jwt-authorizer.html): dev issuer, RS256, dev origin as audience and exact `aiws-dev-jwt` role ARN as `sub` |
| `/siwc/api-key` | `X-API-Key: <gateway key>` | Active key on the stage's usage plan |

[Request a five-minute JWT](../account-baseline/DEPLOY.md#request-a-proxy-jwt)
with the dev JWT role, not the Terraform role. JWT requests do not consume a
key's daily quota. On both prefixes, the stage throttles each method at 1 request
per second with a burst of 5, shared across clients.

Lambda requires the route's [authorizer subject](https://docs.aws.amazon.com/apigateway/latest/developerguide/rest-api-jwt-authorizer-claims.html)
or key ID in the REST request context and strips both credential headers and the
context before routing. Restrict direct Lambda invocation: a caller with invoke
permission can supply that context.

## Client keys and usage

The [dev root](../../environments/dev/main.tf) lists client names under
`usage_plan.clients`. Each gets a generated gateway key and a separate quota of
1,000 requests per day across the three API-key routes.
[These limits are best effort](https://docs.aws.amazon.com/apigateway/latest/developerguide/api-gateway-api-usage-plans.html),
not ceilings on simultaneous streams, inference tokens, or cost.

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

Before enabling public access, check the deployed methods and available concurrency:

```sh
export AWS_REGION=ap-northeast-1
id=$(terraform -chdir=terraform/environments/dev output -json proxy_api | jq -er .rest_api_id)
deployment=$(aws apigateway get-stage --rest-api-id "$id" --stage-name dev --query deploymentId --output text)
aws apigateway get-deployment --rest-api-id "$id" --deployment-id "$deployment" \
  --embed apisummary --query apiSummary --output json
aws lambda get-account-settings --query AccountLimit.UnreservedConcurrentExecutions
```

Expect three `/siwc/jwt` POST methods with `authorizationType: JWT` and no
key requirement, and three `/siwc/api-key` POST methods with `authorizationType: NONE`
and `apiKeyRequired: true`.

Before reserving 20 executions across both aliases, confirm at least 120
unreserved executions are available. [Lambda requires 100 executions to remain unreserved](https://docs.aws.amazon.com/lambda/latest/dg/configuration-concurrency.html).

Once `green` supports both routes, set `public_endpoint_enabled = true` in the
dev root, then review and apply the plan. The mapping serves the stage at
`https://dev-aiws.ikuma.cloud` without a `/dev` prefix. Setting the flag to
`false` removes the mapping without deleting the domain or certificate.
The default `execute-api` endpoint stays disabled in both cases.

With a [gateway key](#client-keys-and-usage) and [fresh JWT](../account-baseline/DEPLOY.md#request-a-proxy-jwt),
test with a JSON array to reach request validation without starting inference:

```sh
url=$(terraform -chdir=terraform/environments/dev output -json proxy_api | jq -er .invoke_url)
curl -i --json '[]' "$url/siwc/api-key/v1/responses"
printf 'X-API-Key: %s\n' "$AIWS_GATEWAY_KEY" | curl -i -H @- --json '[]' "$url/siwc/api-key/v1/responses"
curl -i --json '[]' "$url/siwc/jwt/v1/responses"
curl -i -H 'Authorization: Bearer invalid' --json '[]' "$url/siwc/jwt/v1/responses"
printf 'Authorization: Bearer %s\n' "$jwt" | curl -i -H @- --json '[]' "$url/siwc/jwt/v1/responses"
unset jwt
```

Expect `403` without a key and `401` for a missing or malformed JWT. A signed
JWT with the wrong subject gets `403`. With the matching credential, expect
`422` for Responses and `400` for Chat Completions or Messages on either prefix.

## Configure Pi

The [example models.json](../../../examples/pi/models.json) uses `/siwc/jwt`.
[Request a fresh JWT](../account-baseline/DEPLOY.md#request-a-proxy-jwt), then
run from the repository root with the raw token, not a usage-plan key:

```sh
AIWS_GATEWAY_KEY="$jwt" PI_CODING_AGENT_DIR=examples/pi pi -p Hi
unset jwt
```

Pi's Anthropic Messages client appends `/v1/messages` and sends `apiKey` as
`X-API-Key`. The example uses a placeholder there and sends the JWT only as
`Authorization: Bearer …`. For API-key access instead, change the prefix to
`/siwc/api-key`, remove `headers`, set `apiKey` to `$AIWS_GATEWAY_KEY`, and
[export the gateway key](#client-keys-and-usage).

For longer sessions, merge the `aiws-dev-siwc` provider into `~/.pi/agent/models.json`.
To get a fresh JWT per request, replace the following fields and use your
JWT profile name:

```json
{
  "baseUrl": "https://dev-aiws.ikuma.cloud/siwc/jwt",
  "apiKey": "unused",
  "headers": {
    "Authorization": "!aws sts get-web-identity-token --profile aiws-dev-jwt --region ap-northeast-1 --audience https://dev-aiws.ikuma.cloud --signing-algorithm RS256 --duration-seconds 300 --query \"join(' ', ['Bearer', WebIdentityToken])\" --output text"
  }
}
```

```sh
pi --list-models aiws-dev-siwc
pi --model aiws-dev-siwc/gpt-6.3-astra
```

## Deploy or roll back

To deploy from the repository root, merge the release changes into `main`,
update your checkout, and sign in to GitHub CLI with Actions write access:

```sh
mise install gh
mise run --silent siwc:deploy:dev
```

The task checks for uncommitted release files and verifies that `HEAD` matches
GitHub's `main`. It starts [Release SIWC](https://github.com/46ki75/aiws/actions/workflows/release-siwc.yml),
which builds the remote commit, not a local ZIP. Check the run's commit, approve
`aiws-dev` if required, and wait for `green` to be updated before applying
Terraform. The task does not wait for the workflow or apply Terraform.

To deploy or roll back from GitHub, run **Actions → Release SIWC → Run workflow** on `main`:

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
