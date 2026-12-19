# Bootstrap the proxy domain, Terraform state, and access

Deploy [template.yaml](template.yaml) once per account in `ap-northeast-1`.
CloudFormation rejects an environment/account mismatch before creating or
updating resources. Each Terraform root restricts both the S3 backend and the
AWS provider to the same account.

| Environment | AWS account    | Terraform root                          | Proxy domain           |
| ----------- | -------------- | --------------------------------------- | ---------------------- |
| dev         | `741297776677` | [dev](../terraform/environments/dev/)   | `dev-aiws.ikuma.cloud` |
| stg         | `211307046118` | [stg](../terraform/environments/stg/)   | `stg-aiws.ikuma.cloud` |
| prod        | `722285836028` | [prod](../terraform/environments/prod/) | `aiws.ikuma.cloud`     |

If dev already runs the two-credential Lambda, [upgrade it before updating
the permissions boundary](../terraform/modules/siwc-lambda/DEPLOY.md#upgrade-from-two-client-credentials).

Run from the repository root with bootstrap credentials that can manage the
stack, S3 bucket, and IAM resources in the selected account. For dev, check
the [regional logging role](#api-gateway-logging) before deploying. Creating
it also requires permission to update the API Gateway account and pass the
role to API Gateway.

Every stack provisions its environment's [proxy domain](#proxy-domains).
Arrange DNS access before the first deployment or an update that adds the
certificate. CloudFormation waits for DNS validation before it can finish.

```sh
environment=dev  # dev, stg, or prod

aws sts get-caller-identity --query Account --output text
aws cloudformation deploy \
  --stack-name "aiws-$environment-bootstrap" \
  --template-file bootstrap/template.yaml \
  --capabilities CAPABILITY_NAMED_IAM \
  --tags Project=aiws Environment="$environment" \
  --parameter-overrides Environment="$environment"

aws cloudformation describe-stacks --stack-name "aiws-$environment-bootstrap" \
  --query 'Stacks[0].Outputs' --output yaml
```

Compare `BackendConfig` with `backend.tf` in the matching Terraform root.
Use the default workspace.
[Allow 15 minutes for versioning to propagate](https://docs.aws.amazon.com/AWSCloudFormation/latest/TemplateReference/aws-resource-s3-bucket.html#cfn-s3-bucket-versioningconfiguration)
before the first write.

To validate all three roots without connecting to S3, review [mise.toml](../mise.toml),
run `mise trust` if needed, then run `mise install terraform` and
`mise run --silent terraform:validate`.

## API Gateway logging

Dev needs a [CloudWatch Logs role](https://docs.aws.amazon.com/apigateway/latest/developerguide/set-up-logging.html)
shared by **all REST APIs in the account and Region**. Check with bootstrap
credentials, not the Terraform role:

```sh
aws apigateway get-account --region ap-northeast-1 --query cloudwatchRoleArn --output text
```

- If the command succeeds and returns `None`, append `ApiGatewayLogsRole=create`
  to `--parameter-overrides` above. This creates `aiws-dev-apigateway-logs` and
  registers it with API Gateway. Keep `create` while this stack manages it.
- If a role is already configured outside this stack, leave `ApiGatewayLogsRole`
  at its default `unmanaged` and verify that the role can write to
  `/aws/apigateway/aiws-dev-proxy`. Do not overwrite an existing regional role.

The stack retains a logging role it created on deletion because API Gateway
[keeps the account setting](https://docs.aws.amazon.com/AWSCloudFormation/latest/TemplateReference/aws-resource-apigateway-account.html).

## Proxy domains

Bootstrap credentials must be able to request an ACM certificate, create
[a Regional custom domain](https://docs.aws.amazon.com/apigateway/latest/developerguide/apigateway-regional-api-custom-domain-create.html)
and, if needed, create API Gateway's service-linked role. The stack does not
need access to the public `ikuma.cloud` zone.

1. **While the stack is deploying**, open the pending certificate in ACM in
   `ap-northeast-1` in the selected account. Have the zone owner publish the
   [DNS validation CNAME](https://docs.aws.amazon.com/acm/latest/userguide/dns-validation.html)
   exactly as shown. Keep the record for automatic renewal.
2. After deployment, retrieve the proposed Route 53 A alias with the bootstrap
   credentials. Check the hostname against the table above.

   ```sh
   change=$(aws cloudformation describe-stacks --stack-name "aiws-$environment-bootstrap" \
     --query "Stacks[0].Outputs[?OutputKey=='ProxyDomainAliasChange'].OutputValue | [0]" --output text)
   printf '%s\n' "$change"
   ```

3. With the zone owner's credentials, set `zone_id` to the **public ikuma.cloud
   hosted zone ID**, not the alias target's hosted zone ID. Create the record:

   ```sh
   aws route53 change-resource-record-sets --hosted-zone-id "$zone_id" --change-batch "$change"
   ```

   The batch uses `CREATE`, not `UPSERT`. If a record exists, verify its target
   instead of overwriting it.

Bootstrap does not route requests to a stage. Only dev has a proxy API. Its
Terraform role can manage base path mappings on the stack's domain, not DNS or
certificates. Apply Terraform to map the domain when [enabling the dev endpoint](../terraform/modules/siwc-lambda/DEPLOY.md#enable-the-dev-endpoint).
Staging and production remain unmapped until they have APIs.

## Run Terraform locally

**Update the dev bootstrap stack first.** Terraform requires the stack's
`ProxyDomainName` output even when the endpoint is disabled. For a new dev
installation, also follow
[First deployment](../terraform/modules/siwc-lambda/DEPLOY.md#first-deployment).

Each stack creates `aiws-<environment>-terraform` and exports its ARN as
`TerraformDeployRoleArn`. Local access works even when GitHub OIDC is disabled.
The local trust statement allows [IAM Identity Center roles](https://docs.aws.amazon.com/singlesignon/latest/userguide/referencingpermissionsets.html)
matching `arn:aws:iam::<account>:role/aws-reserved/sso.amazonaws.com/ap-northeast-1/AWSReservedSSO_AdministratorAccess_*`
in the same account. Assuming the role limits the Terraform session, not the
source identity.

For example, add or update a profile in `~/.aws/config` using your existing SSO
profile and the shared role ARN:

```ini
[profile aiws-dev-terraform]
source_profile = <your-dev-sso-profile>
role_arn = arn:aws:iam::741297776677:role/aiws-dev-terraform
region = ap-northeast-1
```

Sign in to the source profile. In a separate shell, select the role for both
Terraform's S3 backend and AWS provider. Environment credentials can override
the selected profile, so check the caller ARN:

```sh
export AWS_PROFILE=aiws-dev-terraform
aws sts get-caller-identity --query Arn --output text
```

Continue only if the ARN starts with
`arn:aws:sts::741297776677:assumed-role/aiws-dev-terraform/`:

```sh
terraform -chdir=terraform/environments/dev init -lockfile=readonly
terraform -chdir=terraform/environments/dev plan
```

If the plan proposes creating an outbound issuer, [check the account setting](#dev-outbound-identity-federation)
before applying. Review and apply the expected changes, then plan again to
confirm no changes.

The role has state and lock access, read access to this stack, and management
access to the SSM sharing setting, application storage, Lambda functions and log
groups, and all REST APIs, API keys and usage plans in the Region. Treat it as
trusted with application data and secrets: it can read gateway keys and change
Lambda code. It can manage only the two SIWC roles and pass only the execution
role to Lambda. It cannot update the bootstrap stack, change its own permissions,
or remove the SIWC [permissions boundary](https://docs.aws.amazon.com/IAM/latest/UserGuide/access_policies_boundaries.html).

## Dev outbound identity federation

Only dev opts into [IAM outbound identity federation](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_providers_outbound_getting_started.html).
This account-wide setting lets principals that already have `sts:GetWebIdentityToken`
request signed JWTs. The dev Terraform role can enable and read the setting,
but cannot disable it or request tokens. This is independent of GitHub OIDC.

Before the first apply, check with the updated dev Terraform role:

```sh
aws iam get-outbound-web-identity-federation-info --region ap-northeast-1
```

- `FeatureDisabled`: proceed with the reviewed plan to create the issuer.
- `JwtVendingEnabled: true`: if Terraform plans to create the issuer, check
  that no other stack manages it. To adopt it, import by account ID and replan:

  ```sh
  terraform -chdir=terraform/environments/dev import \
    'module.account_baseline.aws_iam_outbound_web_identity_federation.account[0]' 741297776677
  terraform -chdir=terraform/environments/dev plan
  ```

- For other errors, stop and check the caller and bootstrap permissions.

After applying, `terraform -chdir=terraform/environments/dev output -raw outbound_oidc_issuer`
returns the account's public issuer URL, not a JWT. The baseline protects the
issuer with `prevent_destroy`. Enabling issuance does not authorize clients or
create `/siwc/jwt` routes. Keep using the [Pi API-key configuration](../terraform/modules/siwc-lambda/DEPLOY.md#configure-pi)
until API Gateway trusts the intended issuer, audience and IAM subject.

## Optional GitHub Actions access

Use `aiws-dev`, `aiws-stg`, or `aiws-prod` as the [GitHub environment](https://docs.github.com/en/actions/how-tos/secure-your-work/security-harden-deployments/oidc-in-aws).
For example, `Environment=prod` in CloudFormation requires `environment: aiws-prod`
in the workflow job. Restrict deployment branches and require approval for
production before enabling access.

Append `GitHubOidcProvider=create` to `--parameter-overrides` for a new provider
or `GitHubOidcProvider=existing` if the account already trusts
`https://token.actions.githubusercontent.com` with audience `sts.amazonaws.com`.
If omitted, GitHub access defaults to disabled on new stacks and stays
unchanged on updates.

GitHub receives the same infrastructure permissions as local Terraform, not
just state access. To assume `TerraformDeployRoleArn`, a job in `46ki75/aiws`
must use the matching environment, `id-token: write`, and audience
`sts.amazonaws.com`. The [OIDC trust conditions](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_policies_iam-condition-keys.html#condition-keys-wif)
require `refs/heads/main` and the workflow name `Terraform`. Protect `main` and
review changes to workflows; the name is not a unique file identifier.

The `Release SIWC` workflow uses a [separate release role](../terraform/modules/siwc-lambda/DEPLOY.md).
The dev root enables that role when `GitHubOidcProvider` is `create` or
`existing`. Setting it to `disabled` removes GitHub trust from the shared role;
apply Terraform to remove the release role as well.

## Updates and deletion

Use the bootstrap credentials, not the Terraform role, to redeploy the template
without changing `Environment`. Keep `create` while the stack manages the provider.
When upgrading a state-only GitHub role, let existing role sessions expire before
granting infrastructure access. New trust conditions govern new sessions only.

Before deleting the stack, disable any public endpoint and apply Terraform to
remove its domain mapping. Remove the DNS alias from `ikuma.cloud`.

Update the boundary before expanding SIWC role permissions. Before deleting the
stack or rolling back to a template without the boundary, remove the dependent
roles or use administrator credentials to roll back their Terraform configuration
first. Deleting a successful stack retains the bucket, its HTTPS policy, and any
provider it created.
If you disable and later re-enable GitHub access, reuse the retained provider
with `existing`.
