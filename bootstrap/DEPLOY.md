# Bootstrap Terraform state

Deploy [template.yaml](template.yaml) once per account in `ap-northeast-1`.
CloudFormation rejects an environment/account mismatch before creating or
updating resources. Each Terraform root restricts both the S3 backend and the
AWS provider to the same account.

| Environment | AWS account | Terraform root |
| --- | --- | --- |
| dev | `741297776677` | [dev](../terraform/environments/dev/) |
| stg | `211307046118` | [stg](../terraform/environments/stg/) |
| prod | `722285836028` | [prod](../terraform/environments/prod/) |

Run from the repository root with credentials that can manage the stack, S3
bucket, and IAM resources in the selected account.

```sh
environment=dev  # dev, stg, or prod
stack_name="aiws-$environment-bootstrap"
export AWS_REGION=ap-northeast-1

aws sts get-caller-identity --query Account --output text
aws cloudformation deploy \
  --stack-name "$stack_name" \
  --template-file bootstrap/template.yaml \
  --capabilities CAPABILITY_NAMED_IAM \
  --tags Project=aiws Environment="$environment" \
  --parameter-overrides Environment="$environment"

aws cloudformation describe-stacks --stack-name "$stack_name" \
  --query 'Stacks[0].Outputs' --output yaml
```

Compare `BackendConfig` with `backend.tf` in the matching Terraform root.
Use the default workspace.
[Allow 15 minutes for versioning to propagate](https://docs.aws.amazon.com/AWSCloudFormation/latest/TemplateReference/aws-resource-s3-bucket.html#cfn-s3-bucket-versioningconfiguration)
before the first write.

To validate all three roots without connecting to S3, review [mise.toml](../mise.toml),
run `mise trust` if needed, then run `mise install terraform` and
`mise run --silent check`.

For local access, add the customer-managed policy identified by
`StateAccessPolicyArn` to the Terraform runner's IAM identity. This policy
covers state and locking only, not application resources.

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

Use `TerraformDeployRoleArn` in jobs with the matching environment and
`id-token: write`. The role trusts only `46ki75/aiws` and grants the same
state access as the local policy.

## Updates and deletion

Redeploy the template to the existing stack without changing `Environment`.
Keep `create` while the stack manages the provider. Deleting a successful
stack retains the bucket, its HTTPS policy, and any provider it created.
If you disable and later re-enable GitHub access, reuse the retained provider
with `existing`.
