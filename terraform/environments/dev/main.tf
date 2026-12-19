module "account_baseline" {
  source = "../../modules/account-baseline"

  outbound_identity_federation = true
}

module "proxy_storage" {
  source = "../../modules/proxy-storage"

  environment      = "dev"
  oauth_capacity   = { read = 2, write = 2 }
  history_capacity = { read = 4, write = 4 }
}

data "aws_cloudformation_stack" "bootstrap" {
  name = "aiws-dev-bootstrap"
}

module "siwc_lambda" {
  source = "../../modules/siwc-lambda"

  environment              = "dev"
  bootstrap_zip            = "${path.root}/../../../target/lambda/aiws-siwc-lambda/bootstrap.zip"
  permissions_boundary_arn = data.aws_cloudformation_stack.bootstrap.outputs["SiwcRoleBoundaryArn"]
  github_releases          = data.aws_cloudformation_stack.bootstrap.parameters["GitHubOidcProvider"] != "disabled"

  # Enable once Tokyo has at least 120 unreserved executions.
  # reserved_concurrent_executions = 20
}

module "proxy_api" {
  source = "../../modules/proxy-api"

  environment             = "dev"
  siwc_green_arn          = module.siwc_lambda.alias_arns.green
  public_endpoint_enabled = false
  custom_domain_name      = data.aws_cloudformation_stack.bootstrap.outputs["ProxyDomainName"]
  throttling              = { rate = 1, burst = 5 }
  usage_plan              = { daily_quota = 1000, clients = ["pi"] }
}

output "outbound_oidc_issuer" {
  value = module.account_baseline.outbound_oidc_issuer
}

output "proxy_api" {
  value = module.proxy_api
}

output "proxy_storage" {
  value = module.proxy_storage
}

output "siwc_lambda" {
  value = module.siwc_lambda
}
