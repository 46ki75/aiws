module "account_baseline" {
  source = "../../modules/account-baseline"

  environment                  = "prod"
  outbound_identity_federation = true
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
