# Move the existing proxy resources to Terraform

**Do not deploy [template.yaml](template.yaml) directly over a stack that owns
`ProxyDomain`.** The old stack would delete the live domain and certificate.
Run this handoff once per environment, starting with dev. Pause other deployments.
No DNS changes or new Terraform states are needed.

## 1. Retain and detach

From the repository root, use Bash, AWS CLI v2, `jq`, and the administrator
profile for the [target account](DEPLOY.md). Review [migrate.sh](migrate.sh)
first. It performs **two stack updates**: it sets [retention policies](https://docs.aws.amazon.com/AWSCloudFormation/latest/TemplateReference/aws-attribute-deletionpolicy.html)
on the deployed template, verifies them in AWS, then removes the application
resources from the stack without deleting them.
The existing SIWC boundary stays attached and becomes the shared boundary.

```sh
environment=dev  # dev, stg, or prod
export AWS_REGION=ap-northeast-1 AWS_PROFILE="46ki75-aiws-$environment"
aws sts get-caller-identity --query Account --output text
bash bootstrap/migrate.sh "$environment"
```

Save the printed temporary directory. Stop on any error. Before detachment,
you can rerun the script. After detachment, **do not redeploy the old template**:
it would try to recreate retained resources. If interrupted, recover the generated
`imports.tf` from the temporary directory as `migration.tf` in the matching root.

## 2. Import and review

Set `public_endpoint_enabled = false` in the [selected root](../terraform/environments/)
before planning the migration. For new application resources, also check the
[first-deployment prerequisites](../terraform/modules/siwc-lambda/DEPLOY.md#first-deployment).
Select the [Terraform role](DEPLOY.md#run-terraform-locally) and verify its account
and ARN before proceeding.

```sh
root="terraform/environments/$environment"
export AWS_PROFILE="46ki75-aiws-$environment-terraform"
aws sts get-caller-identity --query Arn --output text
terraform -chdir="$root" init -lockfile=readonly
terraform -chdir="$root" plan
```

Expect **five imports in dev, two elsewhere**. Stop on any replacement, deletion,
new certificate, new domain, or change to an existing regional logging ARN.
Dev adds the boundary to its logging role in place. The other roots also plan
application resources if not already provisioned. The new ACM validation waiter does not
issue another certificate. Check [outbound federation](../terraform/modules/account-baseline/DEPLOY.md#check-the-account)
before enabling account-wide issuance.

After review, run `terraform -chdir="$root" apply`. Only after success, set `work`
to the printed directory, remove the temporary import file, and verify the alias:

```sh
cmp "$work/imports.tf" "$root/migration.tf" && rm "$root/migration.tf"
terraform -chdir="$root" output -json proxy_domain | jq -e --slurpfile old "$work/domain.json" '
  .name == $old[0].domainName and .regional_domain_name == $old[0].regionalDomainName and
  .regional_zone_id == $old[0].regionalHostedZoneId'
terraform -chdir="$root" plan
```

Expect `true` and no pending changes. Keep the existing alias and validation CNAME.
