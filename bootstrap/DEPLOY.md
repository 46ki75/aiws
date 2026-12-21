# Bootstrap Terraform state and access

**Already have a `ProxyDomain` in CloudFormation?** Follow the [one-time
migration](MIGRATE.md) instead of deploying this template directly. Otherwise
CloudFormation will delete the live domain and certificate.

Deploy [template.yaml](template.yaml) manually once per account in `ap-northeast-1`.
It owns the state bucket, Terraform execution role, IAM guardrails, and optional
GitHub OIDC provider. Use the existing Terraform root for routine changes.

| Environment | AWS account    | Terraform root                          | Proxy domain           |
| ----------- | -------------- | --------------------------------------- | ---------------------- |
| dev         | `741297776677` | [dev](../terraform/environments/dev/)   | `dev-aiws.ikuma.cloud` |
| stg         | `211307046118` | [stg](../terraform/environments/stg/)   | `stg-aiws.ikuma.cloud` |
| prod        | `722285836028` | [prod](../terraform/environments/prod/) | `aiws.ikuma.cloud`     |

CloudFormation, the Terraform backend, and the AWS provider check the account.
If dev still runs the two-credential Lambda, [upgrade it before updating the
boundary](../terraform/modules/siwc-lambda/DEPLOY.md#upgrade-from-two-client-credentials).

## Deploy bootstrap

From the repository root, use AWS CLI v2 and `mise install python`. Pass the
administrator profile and [GitHub access mode](#optional-github-actions-access).
For example, to enable GitHub Actions in staging when no provider exists:

```sh
mise run --silent bootstrap:deploy 46ki75-aiws-stg create
```

The task calls STS with that profile, derives the stack name and tags from the
account, and asks for confirmation. Verify the account ID above and the stack
name `aiws-<environment>-bootstrap`. The template checks the name and derives
the environment from `AWS::AccountId`. **Do not pass an `Environment` parameter**,
even when updating an older stack. Keep using `create` while the stack owns the
provider, including on subsequent updates.

To inspect the staging outputs:

```sh
aws cloudformation describe-stacks --profile 46ki75-aiws-stg --region ap-northeast-1 \
  --stack-name aiws-stg-bootstrap --query 'Stacks[0].Outputs' --output yaml
```

Compare `BackendConfig` with `backend.tf` in the matching root. Use the default
workspace. [Allow 15 minutes for versioning to propagate](https://docs.aws.amazon.com/AmazonS3/latest/userguide/manage-versioning-examples.html)
before the first write to a new bucket.

## Run Terraform locally

Each stack exports the `aiws-<environment>-terraform` role as `TerraformDeployRoleArn`.
It trusts the same account's [IAM Identity Center roles](https://docs.aws.amazon.com/singlesignon/latest/userguide/referencingpermissionsets.html)
matching `arn:aws:iam::<account>:role/aws-reserved/sso.amazonaws.com/ap-northeast-1/AWSReservedSSO_AdministratorAccess_*`
even when GitHub access is disabled. Assuming the role limits the Terraform
session, not the source identity.

For example, add a profile to `~/.aws/config` using the existing SSO profile:

```ini
[profile 46ki75-aiws-dev-terraform]
source_profile = 46ki75-aiws-dev
role_arn = arn:aws:iam::741297776677:role/aiws-dev-terraform
region = ap-northeast-1
```

Sign in to the source profile. Select the role for both the S3 backend and AWS
provider. Environment credentials can override the profile, so verify the ARN:

```sh
export AWS_PROFILE=46ki75-aiws-dev-terraform
aws sts get-caller-identity --query Arn --output text
```

Continue only if the ARN starts with
`arn:aws:sts::741297776677:assumed-role/aiws-dev-terraform/`.
For a first deployment, arrange [DNS validation](#proxy-domains) and check the
[regional logging role](#api-gateway-logging). Terraform does not need a Rust toolchain
or an application package.
Use the corresponding account, profile, and root for staging or production.

```sh
terraform -chdir=terraform/environments/dev init -lockfile=readonly
terraform -chdir=terraform/environments/dev plan
```

If the plan proposes creating an outbound issuer, [check the account setting](../terraform/modules/account-baseline/DEPLOY.md#check-the-account)
before applying. Review and apply the expected changes, then plan again to
confirm no changes. To validate all three roots offline from the backend,
review [mise.toml](../mise.toml), run `mise trust` if needed, then run
`mise install terraform` and `mise run --silent terraform:validate`.

## Proxy domains

Terraform manages each [Regional domain and certificate](../terraform/modules/account-baseline/domain.tf).
The public `ikuma.cloud` hosted zone remains in a separate account.

1. For a new certificate, have the zone owner publish the [DNS validation CNAME](https://docs.aws.amazon.com/acm/latest/userguide/dns-validation.html)
   shown by ACM in `ap-northeast-1` **while Terraform waits for issuance**.
   Keep it for automatic renewal.
2. After applying, run `terraform output proxy_domain` in the matching root.
   Have the zone owner create an A alias for `name` with
   `regional_domain_name` and `regional_zone_id` as the target, and target
   health evaluation off. Verify existing records rather than overwriting them.

Provisioning a domain does not expose a stage. Each Terraform root controls its
[custom domain mapping](../terraform/modules/siwc-lambda/DEPLOY.md#enable-the-endpoint)
with `public_endpoint_enabled`. The default `execute-api` endpoint stays disabled.

## API Gateway logging

Each [proxy API](../terraform/modules/proxy-api/logging.tf) manages the
[CloudWatch Logs role](https://docs.aws.amazon.com/apigateway/latest/developerguide/set-up-logging.html)
shared by **all REST APIs in the account and Region**. Before the first apply:

```sh
aws apigateway get-account --region ap-northeast-1 --query cloudwatchRoleArn --output text
```

Expect `None` for a new installation. If the old stack owns the role, use the
[migration](MIGRATE.md). Otherwise stop and coordinate with the existing role's
owner; do not overwrite a regional setting managed elsewhere.

## Guardrails

The Terraform role can provision the SIWC function and manage its configuration,
concurrency, tags and API Gateway permissions on `green`. It has no direct grant
for code updates, publishing versions, writing aliases, invoking or deleting the
function. The [release role](../terraform/modules/siwc-lambda/release.tf) cannot
create or configure the function.

Still treat Terraform as privileged. It manages state, application roles and their
trust, storage, logs, domains, APIs, keys and selected account settings. IAM cannot
restrict `CreateFunction` to particular ZIP bytes. The Terraform workflow checks the
inert placeholder against the plan before first creation. Protect workflow and
infrastructure changes accordingly. Terraform cannot update the bootstrap stack,
edit its own policies or remove the [permissions boundary](https://docs.aws.amazon.com/IAM/latest/UserGuide/access_policies_boundaries.html).

Terraform attaches `ApplicationRoleBoundaryArn` to application roles. Its
physical name remains `aiws-<environment>-siwc-boundary` to preserve existing
attachments. The boundary separates execution, release, gateway logging and JWT
permissions by role ARN. Only execution roles can be passed to Lambda, and only
the logging role to API Gateway. Review trust policies separately: the boundary
does not control who can assume a role.

For [SIWC OAuth migration](../terraform/modules/siwc-lambda/DEPLOY.md#migrate-from-an-ssm-access-token),
update this stack before applying the Lambda configuration. `RotateUpstreamGrant`
limits the execution role to `GetItem` and `UpdateItem` on the `active` key of
this account's OAuth table. The Terraform role manages table configuration, not
DynamoDB items. An administrator [seeds the grant](../terraform/modules/siwc-lambda/DEPLOY.md#sign-in-with-chatgpt)
outside Terraform and the release workflow.

## Optional GitHub Actions access

Choose `disabled`, `create` for a new provider, or `existing` to reuse the
account's `https://token.actions.githubusercontent.com` provider with audience
`sts.amazonaws.com`. Restrict deployment branches and require approval for
production in the [GitHub environment](https://docs.github.com/en/actions/how-tos/secure-your-work/security-harden-deployments/oidc-in-aws).

The [OIDC trust conditions](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_policies_iam-condition-keys.html#condition-keys-wif)
require the `Terraform` workflow in `46ki75/aiws` on `refs/heads/main`, with
`id-token: write` and the `sts.amazonaws.com` audience. **Protect `main` before
enabling planning.** The workflow name is not a unique file identifier, and
state can contain API keys.

- In staging and production, the plan job uses the branch subject without a GitHub
  environment. Its `aiws-<environment>-terraform-plan` role shares Terraform's
  resource scopes, but its permissions boundary permits only refresh reads, reading
  state and managing the S3 lock file. It cannot write state or change infrastructure.
- Only the job using the matching `aiws-<environment>` environment can assume
  `TerraformDeployRoleArn` with the same infrastructure permissions as local Terraform.

The `Release SIWC` workflow uses a [separate release role](../terraform/modules/siwc-lambda/DEPLOY.md).
Each root grants GitHub release access when `GitHubOidcProvider` is `create` or
`existing`. After changing it to `disabled`, apply Terraform locally to remove
GitHub release trust too. Dev keeps its SSO-only [local release role](../terraform/modules/siwc-lambda/DEPLOY.md#local-working-tree-dev-only).

## Terraform on GitHub Actions (stg and prod)

Start with `stg`. Require reviewers for the matching `aiws-stg` or `aiws-prod`
environment and restrict deployment to `main`. [Deploy bootstrap](#deploy-bootstrap)
with GitHub access enabled. **Upgrading from the two-run workflow?** Update the
stack once per account to create the plan role, preserving the existing OIDC mode.
Check [first-deployment prerequisites](../terraform/modules/siwc-lambda/DEPLOY.md#first-deployment),
including account-wide federation and regional logging, before approval.

1. Run [Terraform](../.github/workflows/terraform.yml) on `main` and select the
   environment. The plan runs immediately. No changes means no approval or apply.
2. Review the target, commit and resource actions in the plan job summary. Public
   logs omit attribute values, output values and Terraform diagnostics. Inspect a
   [local plan](#run-terraform-locally) for details. Handle deletions, replacements
   and state removal locally after review.
3. Approve the matching environment **in the same run** to apply, or reject it to
   stop. The apply job replans the same commit and checks the resource and output
   changes against the plan job's digest before applying its own saved plan.
   No plan or state is uploaded. If the changes differ or an apply partially
   succeeds, start a fresh run and review the new plan.
4. [Release SIWC](../terraform/modules/siwc-lambda/DEPLOY.md#deploy-or-roll-back)
   and verify `green` before enabling the domain mapping.

Both workflows share a concurrency group per environment to serialize changes.
Only Release SIWC builds or downloads the application. Use local Terraform for dev.

## Updates and deletion

**Upgrading from the shared Terraform and SIWC build:** update bootstrap in
**each** account before using the new workflows. Keep the existing OIDC mode.
This replaces `lambda:*` on the Terraform role and lets the release role create
aliases. Then [hand off existing aliases](../terraform/modules/siwc-lambda/DEPLOY.md#upgrade-existing-functions).

Redeploy bootstrap only to change state infrastructure, trust, or permissions
outside the current guardrails. Use administrator credentials, not the Terraform
role. New trust conditions govern new sessions only.

Before deleting the stack, remove dependent roles and retire Terraform-managed
resources. Coordinate DNS removal with the zone owner. Deleting a successful
stack retains the bucket, its HTTPS policy, and any provider it created. If you
disable and later re-enable GitHub access, reuse the retained provider with `existing`.
