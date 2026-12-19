terraform {
  required_version = "~> 1.17.0"

  backend "s3" {
    bucket              = "aiws-dev-tfstate-741297776677"
    key                 = "aiws/terraform.tfstate"
    region              = "ap-northeast-1"
    encrypt             = true
    use_lockfile        = true
    allowed_account_ids = ["741297776677"]
  }
}
