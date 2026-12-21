# Release SIWC

Terraform creates `aiws-<environment>-siwc` with an [inert placeholder](bootstrap)
on `$LATEST`. It never publishes versions or creates aliases. [Release SIWC](#deploy-or-roll-back)
publishes application code, tests `blue` and only then creates or updates `green`.
The [Regional REST API](../proxy-api/) invokes only `green`.
For a first deployment or migration, set `public_endpoint_enabled = false` in the
[selected root](../../environments/), then [enable access](#enable-the-endpoint)
after verifying `green`.

## Upgrade existing functions

Pause releases and [update bootstrap](../../../bootstrap/DEPLOY.md#updates-and-deletion)
first. Review the migration locally with the Terraform role. If Terraform manages
`blue` and `green`, expect two **forget** actions, not deletions. The `removed`
block preserves both targets. The CI workflow refuses state removal; apply that
one-time plan locally. Check that the function switches to `publish = false`
without code changes or replacement. Review the release role policy and, in dev,
its new SSO trust. Verify both alias versions are unchanged after the apply.

Future Terraform configuration updates affect `$LATEST`; a separate release
is required to publish versioned settings. Function deletion is blocked. Do not
use the Terraform role for [local releases](#local-working-tree-dev-only).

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
to `green` before applying the Terraform plan. Check that the [OpenAPI
definition](../proxy-api/siwc.tf) includes every intended route: the import
**overwrites** the REST API definition. The [migration](../proxy-api/migration.tf)
removes the old route resources from Terraform state without deleting them
separately. It keeps the previous deployment in AWS as an unmanaged rollback
snapshot. Record its ID before applying. The stage and usage-plan keys should
not be replaced.

## First deployment

[Bootstrap Terraform](../../../bootstrap/DEPLOY.md) in the target account.
Check [regional logging](../../../bootstrap/DEPLOY.md#api-gateway-logging),
[DNS validation](../../../bootstrap/DEPLOY.md#proxy-domains),
[account-wide JWT issuance](../account-baseline/DEPLOY.md#check-the-account) and
[regional concurrency](#enable-the-endpoint) before applying. Each root reserves
20 Lambda executions. For GitHub releases, enable GitHub OIDC in the stack so
Terraform can create the separate release role. Require approval in
`aiws-<environment>` and restrict deployments to `main`. Approval allows
running code with the Lambda execution role.

For `stg` and `prod`, use [Terraform on GitHub Actions](../../../bootstrap/DEPLOY.md#terraform-on-github-actions-stg-and-prod)
or run locally. For local deployment, select the matching [Terraform role](../../../bootstrap/DEPLOY.md#run-terraform-locally).
Verify the caller is `assumed-role/aiws-<environment>-terraform/` in the target account.

```sh
environment=dev  # dev, stg, or prod
root="terraform/environments/$environment"
export AWS_REGION=ap-northeast-1
aws sts get-caller-identity --query Arn --output text
mise install terraform
terraform -chdir="$root" init -lockfile=readonly
terraform -chdir="$root" plan
```

After reviewing the plan, run `terraform -chdir="$root" apply`.
Check `terraform -chdir="$root" output siwc_lambda` for `release_role_arn`.
`alias_arns` predicts names only; no aliases exist until a release.
[Sign in with ChatGPT](#sign-in-with-chatgpt), then [deploy](#deploy-or-roll-back)
and verify `green` before enabling the endpoint. Never pass the upstream token
to Terraform, GitHub Actions, or inference clients.

## Sign in with ChatGPT

For sign-in and local builds, run `mise install` and `rustup toolchain install --no-self-update`
from the repository root. Use AWS CLI v2 with target-account credentials that allow
`ssm:PutParameter`, not the Terraform role. Export `AIWS_SIWC_HOST_ID` in your shell profile. If this host
has no ID yet, run `python -m uuid` once and reuse the resulting UUIDv4.
The task does not load `.env`.

```sh
mise run --silent siwc:login stg  # dev, stg, or prod
```

The task checks the selected AWS account before opening your browser. Grant ChatGPT
plan access. The task writes only the access token to `aiws-<environment>-siwc-access-token`
as a `SecureString` in `ap-northeast-1` using the default `aws/ssm` key. It
replaces the previous value without changing gateway keys or Lambda versions.

Repeat the task when the access token expires. There is no automatic refresh.
Lambda loads the token at cold start; warm instances
keep their previous value. Rolling back a release does not roll back secrets.

## Client authentication

Both prefixes accept streaming POST requests at `/v1/responses`, `/v1/messages`
and `/v1/chat/completions`. Choose one credential per request:

| Prefix | Header | API Gateway check |
| --- | --- | --- |
| `/siwc/jwt` | `Authorization: Bearer <JWT>` | [Native REST JWT authorizer](https://docs.aws.amazon.com/apigateway/latest/developerguide/rest-api-jwt-authorizer.html): environment issuer, RS256, proxy origin as audience and exact `aiws-<environment>-jwt` role ARN as `sub` |
| `/siwc/api-key` | `X-API-Key: <gateway key>` | Active key on the stage's usage plan |

[Request a five-minute JWT](../account-baseline/DEPLOY.md#request-a-proxy-jwt)
with the target account's JWT role, not the Terraform role. JWT requests do not consume a
key's daily quota. On both prefixes, the stage throttles each method at 1 request
per second with a burst of 5, shared across clients.

Lambda requires the route's [authorizer subject](https://docs.aws.amazon.com/apigateway/latest/developerguide/rest-api-jwt-authorizer-claims.html)
or key ID in the REST request context and strips both credential headers and the
context before routing. Restrict direct Lambda invocation: a caller with invoke
permission can supply that context.

## Client keys and usage

Each [environment root](../../environments/) lists client names under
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
environment=stg  # dev, stg, or prod
api=$(terraform -chdir="terraform/environments/$environment" output -json proxy_api)
AIWS_API_KEY=$(aws apigateway get-api-key --region ap-northeast-1 \
  --api-key "$(jq -er .api_key_ids.pi <<<"$api")" --include-value --query value --output text)
export AIWS_API_KEY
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
`/aws/apigateway/aiws-<environment>-proxy` (seven-day retention):

```text
filter apiKeyId != "-"
| stats count(*) as requests by apiKeyId, resourcePath, status
| sort requests desc
```

The access log records key IDs, not key values, tokens, or bodies. Detailed
method metrics and execution logging stay off.

## Enable the endpoint

The following commands use the matching Terraform profile and root. Before
enabling public access, check the deployed methods and available concurrency:

```sh
environment=stg  # dev, stg, or prod
root="terraform/environments/$environment"
export AWS_REGION=ap-northeast-1
id=$(terraform -chdir="$root" output -json proxy_api | jq -er .rest_api_id)
deployment=$(aws apigateway get-stage --rest-api-id "$id" --stage-name "$environment" --query deploymentId --output text)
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
selected root and update the corresponding [mapping assertion](../../environments/dev/tests/siwc.tftest.hcl).
Review and apply the plan for staging first. Terraform checks for a numbered
`green` version before adding six invocation grants and the root domain mapping.
Verify authentication and streaming inference in staging before enabling production.
The default `execute-api` endpoint stays disabled.

With a [gateway key](#client-keys-and-usage) and [fresh JWT](../account-baseline/DEPLOY.md#request-a-proxy-jwt),
test with a JSON array to reach request validation without starting inference:

```sh
url=$(terraform -chdir="$root" output -json proxy_api | jq -er .invoke_url)
curl -i --json '[]' "$url/siwc/api-key/v1/responses"
printf 'X-API-Key: %s\n' "$AIWS_API_KEY" | curl -i -H @- --json '[]' "$url/siwc/api-key/v1/responses"
curl -i --json '[]' "$url/siwc/jwt/v1/responses"
curl -i -H 'Authorization: Bearer invalid' --json '[]' "$url/siwc/jwt/v1/responses"
printf 'Authorization: Bearer %s\n' "$jwt" | curl -i -H @- --json '[]' "$url/siwc/jwt/v1/responses"
unset jwt
```

Expect `403` without a key and `401` for a missing or malformed JWT. A signed
JWT with the wrong subject gets `403`. With the matching credential, expect
`422` for Responses and `400` for Chat Completions or Messages on either prefix.

To disable access, set the flag to `false` and update the mapping assertion.
This removes the grants and mapping without deleting the domain or certificate.
[Review and apply deletions locally](../../../bootstrap/DEPLOY.md#terraform-on-github-actions-stg-and-prod);
the GitHub workflow rejects them.

## Configure Pi

The [example models.json](../../../examples/pi/models.json) includes two dev providers.
Run from the repository root and select the provider explicitly so Pi doesn't
choose Amazon Bedrock when `AWS_PROFILE` is set. For staging or production,
change the selected provider's `baseUrl` to the [matching domain](../../../bootstrap/DEPLOY.md),
keep its path, and use credentials from that account.

### API key

[Export the Pi gateway key](#client-keys-and-usage) as `AIWS_API_KEY` (use
`environment=dev` for the example). Pi sends it as `X-API-Key` to
`/siwc/api-key/v1/messages` without a Bearer header.

```sh
PI_CODING_AGENT_DIR=examples/pi \
  pi --model aiws-dev-siwc-api-key/gpt-6.3-astra -p Hi
```

### JWT

[Request a fresh JWT](../account-baseline/DEPLOY.md#request-a-proxy-jwt) with
the proxy origin as its audience. Pass the raw token without the `Bearer` prefix:

```sh
AIWS_GATEWAY_KEY="$jwt" PI_CODING_AGENT_DIR=examples/pi \
  pi --model aiws-dev-siwc/gpt-6.3-astra -p Hi
unset jwt
```

The JWT provider sends `Authorization: Bearer …` to `/siwc/jwt/v1/messages`.
It sets `apiKey` to `unused` so Pi never sends the JWT as `X-API-Key`.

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

### Message threads

The Pi examples send the full conversation by default. To opt into server-side
history on `/v1/messages`, roll out one environment at a time, starting with dev:

1. [Update bootstrap](../../../bootstrap/DEPLOY.md#deploy-bootstrap) once, preserving
   the GitHub OIDC mode. This extends the permissions boundary only for the SIWC
   execution role.
2. Apply Terraform to grant access and set `AIWS_SIWC_HISTORY_TABLE` and
   `AIWS_SIWC_HISTORY_BUCKET` on `$LATEST`. This does not change the live aliases.
3. [Release SIWC](#deploy-or-roll-back) to publish the configuration and code together.
4. Set `compat.supportsMessageThreads` to `true` on the matching Pi provider.
   Verify two turns in one session before advancing to the next environment.
   Check that the DynamoDB row advances to a new `head_id` and records the
   previous one as `parent_id`. A reply alone is not proof: Pi can retry with
   the full transcript.

Only requests with the `message-threads-2026-08-12` beta and a `thread` field use
history. After a successful turn, Lambda stores the compressed conversation
(including system instructions, messages, images and tool data) in the private
[history bucket](../proxy-storage/history-bucket.tf). Each snapshot is limited to
8 MiB before and after compression. The bucket's one-day lifecycle rule also
covers superseded and abandoned snapshots; deletion is asynchronous.

[DynamoDB](../proxy-storage/main.tf) tracks the current single-use cursor. It
expires one hour after the last successful commit, independently of TTL cleanup.
Lambda reconstructs the full input for OpenAI; only the client upload shrinks.
A failed snapshot write does not discard a successful inference. Pi can replay
its transcript if a cursor is missing. With neither storage setting (older
configurations), Lambda returns `thread_unsupported_request` and Pi retries
statelessly. Configuring only one setting is a startup error.

Use a separate API key per client. For JWTs, the role `sub` is shared, so Lambda
uses the [Identity Center store and user IDs](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_providers_outbound_token_claims.html)
when API Gateway supplies both. Otherwise history is scoped to the token's `jti`:
a fresh token requires replay, so leave threads off when minting a new token per
request without a stable identity. If neither identity is available, only stateless
requests are supported.

## Deploy or roll back

### Local working tree (dev only)

Use the dedicated dev release role, **not** the Terraform role. Only dev allows
local SSO administrators to assume it. After applying the dev role changes, add
this profile to `~/.aws/config` using your existing SSO source profile:

```ini
[profile 46ki75-aiws-dev-release]
source_profile = 46ki75-aiws-dev
role_arn = arn:aws:iam::741297776677:role/aiws-dev-siwc-release
region = ap-northeast-1
```

Finish or cancel any pending dev release first: local runs do not share GitHub's
concurrency lock. From the repository root:

```sh
AWS_PROFILE=46ki75-aiws-dev-release mise run --silent siwc:deploy:dev:local
```

This builds the ARM64 ZIP from your working tree, including uncommitted changes.
It checks the AWS account, then [tests and promotes](#verify-the-release) the
package on `aiws-dev-siwc` in `ap-northeast-1`. It requires no commit, push,
GitHub approval, or Terraform apply. It does not [enable the endpoint](#enable-the-endpoint).

### GitHub Actions (dev, staging, and production)

Staging and production trust only the protected GitHub release workflow. The
[release role](release.tf) needs `lambda:CreateAlias` and `lambda:UpdateAlias`
on the SIWC function itself. Keep the domain mapping disabled until `green` is verified.

Merge the release changes into `main`, update your checkout, and sign in to
GitHub CLI with Actions write access:

```sh
mise install gh
mise run --silent siwc:deploy stg  # dev, stg, or prod
```

The task checks for uncommitted release files and verifies that `HEAD` matches
GitHub's `main`. It starts [Release SIWC](https://github.com/46ki75/aiws/actions/workflows/release-siwc.yml),
which builds the remote commit, not a local ZIP. Check the run's commit, approve
the matching `aiws-<environment>` job, and wait for `green` to be updated
before enabling the domain mapping. The task does not wait for the workflow
or apply Terraform. `siwc:deploy:dev` is shorthand for `siwc:deploy dev`;
both deploy GitHub's `main`, not your working tree.

In GitHub, run **Actions → Release SIWC → Run workflow** on `main`, select
`dev`, `stg` or `prod`, then choose the operation:

- **deploy** checks the Rust workspace, tests the release script and verifies its
  dependency lock before building the ZIP. Publishing requires approval.
  Run `mise run --silent siwc:check` to repeat these checks locally. Terraform
  checks stay in [CI](../../../.github/workflows/ci.yml), not the release build.
- **rollback** skips the build. Enter the previous green version number from the
  deployment summary in `rollback_version`. The first release has no rollback target.

### Verify the release

Local and GitHub releases create or move `blue` first and invoke it with a REST event
that lacks a gateway key ID. The test checks the executed version and a
streamed `401` authentication error. It bypasses API Gateway and does not
perform inference or verify the upstream token. If the test fails, `green` stays
unchanged or absent. Otherwise the [release script](../../../scripts/release_siwc.py)
records the previous `green` version, if any, then creates the alias or
[updates it conditionally](https://docs.aws.amazon.com/lambda/latest/api/API_UpdateAlias.html).
If the update result is unclear, check the live target before retrying:

```sh
environment=stg  # dev, stg, or prod
aws lambda get-alias --region ap-northeast-1 --function-name "aiws-$environment-siwc:green" \
  --name green --query FunctionVersion --output text
```
