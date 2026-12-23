module "account_baseline" {
  source = "../../modules/account-baseline"

  environment                  = "prod"
  outbound_identity_federation = true
}

module "proxy_storage" {
  source = "../../modules/proxy-storage"

  environment      = "prod"
  oauth_capacity   = { read = 2, write = 2 }
  history_capacity = { read = 4, write = 4 }
}

module "siwc_lambda" {
  source = "../../modules/siwc-lambda"

  environment                    = "prod"
  permissions_boundary_arn       = module.account_baseline.permissions_boundary_arn
  github_releases                = module.account_baseline.github_oidc_enabled
  legacy_ssm                     = true
  jwt_issuers                    = module.proxy_api.jwt_issuers
  oauth_table                    = module.proxy_storage.oauth_table
  history_table                  = module.proxy_storage.history_table
  history_bucket                 = module.proxy_storage.history_bucket
  reserved_concurrent_executions = 20
}

module "proxy_api" {
  source = "../../modules/proxy-api"

  environment              = "prod"
  siwc_green_arn           = module.siwc_lambda.alias_arns.green
  public_endpoint_enabled  = true
  custom_domain_name       = module.account_baseline.proxy_domain.name
  permissions_boundary_arn = module.account_baseline.permissions_boundary_arn
  throttling               = { rate = 1, burst = 5 }
  usage_plan               = { daily_quota = 1000, clients = ["pi"] }
  jwt = {
    issuer   = module.account_baseline.outbound_oidc_issuer
    audience = module.account_baseline.jwt_role.audience
    subject  = module.account_baseline.jwt_role.arn
  }
}

output "outbound_oidc_issuer" {
  value = module.account_baseline.outbound_oidc_issuer
}

output "jwt_role" {
  value = module.account_baseline.jwt_role
}

output "proxy_domain" {
  value = module.account_baseline.proxy_domain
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
