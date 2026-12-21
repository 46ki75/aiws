# Outbound identity federation

Terraform manages the account's [IAM outbound identity federation](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_providers_outbound_getting_started.html)
issuer and `aiws-<environment>-jwt` role in dev, staging, and production.
The [bootstrap stack](../../../bootstrap/DEPLOY.md#guardrails) supplies the shared
permissions boundary. Terraform derives the audience from the [proxy domain](domain.tf).

## Check the account

**Enabling issuance affects the entire account.** Review existing grants of
`sts:GetWebIdentityToken` first: those principals can also request tokens once
the issuer is enabled. The Terraform role can enable and read the setting, but
cannot disable it or request tokens directly.

From the repository root, use the matching Terraform role and verify the account
against the [environment table](../../../bootstrap/DEPLOY.md):

```sh
environment=dev  # dev, stg, or prod
root="terraform/environments/$environment"
account_id=$(aws sts get-caller-identity --query Account --output text)
printf '%s\n' "$account_id"
aws iam get-outbound-web-identity-federation-info --region ap-northeast-1
```

- `FeatureDisabled`: expect Terraform to create the issuer.
- `JwtVendingEnabled: true`: leave an issuer already in state alone. If Terraform
  plans to create it, confirm no other stack manages it, then import and replan:

  ```sh
  terraform -chdir="$root" import \
    'module.account_baseline.aws_iam_outbound_web_identity_federation.account[0]' "$account_id"
  terraform -chdir="$root" plan
  ```

- For other errors, stop and check the caller and bootstrap permissions.

Review and apply the plan. The issuer is protected by `prevent_destroy`.
These outputs contain the issuer URL (`iss`), role ARN (`sub`), and HTTPS
proxy origin (`aud`), never a JWT:

```sh
terraform -chdir="$root" output -raw outbound_oidc_issuer
terraform -chdir="$root" output jwt_role
```

## Request a proxy JWT

The [JWT role](jwt.tf) trusts the same account's `AdministratorAccess` SSO
roles, not Terraform or GitHub Actions. IAM checks [`aws:PrincipalArn`](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_policies_condition-keys.html#condition-keys-principalarn)
against the IAM role behind the `assumed-role/AWSReservedSSO_AdministratorAccess_*`
session. Use your SSO profile as the source and `jwt_role.arn` as the target.
For example, in `~/.aws/config`:

```ini
[profile aiws-dev-jwt]
source_profile = <your-dev-sso-profile>
role_arn = arn:aws:iam::741297776677:role/aiws-dev-jwt
region = ap-northeast-1
```

Sign in to the source SSO profile. From the repository root, pass the **JWT
role profile** to the [POSIX shell](../../../scripts/issue_jwt.sh) or
[PowerShell](../../../scripts/issue_jwt.ps1) script. Both use AWS CLI v2 to
verify the caller's account and role, select the matching dev, stg, or prod
proxy audience, and request a five-minute RS256 JWT from regional STS.

Capture the raw token (no `Bearer` prefix) in a private shell with tracing and
transcription disabled. Do not run the command uncaptured or save it to a file.

```sh
jwt=$(sh scripts/issue_jwt.sh aiws-dev-jwt)
```

```powershell
$jwt = ./scripts/issue_jwt.ps1 aiws-dev-jwt
```

Use `unset jwt` or `Remove-Variable jwt` after use. For Pi, see the
[JWT provider example](../siwc-lambda/DEPLOY.md#jwt).

The [token subject](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_providers_outbound_token_claims.html)
is the IAM role ARN, not the SSO user or session ARN. Each environment's
[proxy](../siwc-lambda/DEPLOY.md#client-authentication) accepts only its own
issuer, audience, and role ARN. Issuance alone does not expose an endpoint.
