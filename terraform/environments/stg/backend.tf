terraform {
  required_version = "~> 1.17.0"

  backend "s3" {
    bucket              = "aiws-stg-tfstate-211307046118"
    key                 = "aiws/terraform.tfstate"
    region              = "ap-northeast-1"
    encrypt             = true
    use_lockfile        = true
    allowed_account_ids = ["211307046118"]
  }
}
