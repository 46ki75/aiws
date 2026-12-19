terraform {
  required_providers {
    aws = {
      source = "hashicorp/aws"
    }
  }
}

resource "aws_ssm_service_setting" "document_public_sharing" {
  setting_id    = "/ssm/documents/console/public-sharing-permission"
  setting_value = "Disable"

  # Destroying this resource resets the account's regional setting to the AWS default.
  lifecycle {
    prevent_destroy = true
  }
}
