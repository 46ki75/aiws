terraform {
  required_providers {
    aws = {
      source = "hashicorp/aws"
    }
  }
}

variable "outbound_identity_federation" {
  type     = bool
  default  = false
  nullable = false
}

resource "aws_iam_outbound_web_identity_federation" "account" {
  count = var.outbound_identity_federation ? 1 : 0

  # Deleting this singleton disables token issuance for the entire account.
  lifecycle {
    prevent_destroy = true
  }
}

output "outbound_oidc_issuer" {
  value = one(aws_iam_outbound_web_identity_federation.account[*].issuer_identifier)
}

resource "aws_ssm_service_setting" "document_public_sharing" {
  setting_id    = "/ssm/documents/console/public-sharing-permission"
  setting_value = "Disable"

  # Destroying this resource resets the account's regional setting to the AWS default.
  lifecycle {
    prevent_destroy = true
  }
}
