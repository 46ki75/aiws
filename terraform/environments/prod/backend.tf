terraform {
  required_version = "~> 1.17.0"

  backend "s3" {
    bucket              = "aiws-prod-tfstate-722285836028"
    key                 = "aiws/terraform.tfstate"
    region              = "ap-northeast-1"
    encrypt             = true
    use_lockfile        = true
    allowed_account_ids = ["722285836028"]
  }
}
