module "account_baseline" {
  source = "../../modules/account-baseline"
}

module "proxy_storage" {
  source = "../../modules/proxy-storage"

  environment      = "dev"
  oauth_capacity   = { read = 2, write = 2 }
  history_capacity = { read = 4, write = 4 }
}

output "proxy_storage" {
  value = module.proxy_storage
}
