terraform {
  required_providers {
    aws = {
      source = "hashicorp/aws"
    }
  }
}

variable "environment" {
  type     = string
  nullable = false
}

variable "outbound_identity_federation" {
  description = "Opt into the account-wide issuer and a dedicated JWT role for this proxy."
  type        = bool
  default     = false
  nullable    = false
}

data "aws_cloudformation_stack" "bootstrap" {
  name = "aiws-${var.environment}-bootstrap"

  lifecycle {
    postcondition {
      condition     = contains(keys(self.outputs), "ApplicationRoleBoundaryArn")
      error_message = "The bootstrap stack needs migration. Follow bootstrap/MIGRATE.md before updating the stack to avoid deleting the live domain and certificate."
    }
  }
}

locals {
  permissions_boundary_arn = data.aws_cloudformation_stack.bootstrap.outputs["ApplicationRoleBoundaryArn"]
  tags = {
    Project     = "aiws"
    Environment = var.environment
  }
}

output "permissions_boundary_arn" {
  value = local.permissions_boundary_arn
}

output "github_oidc_enabled" {
  value = data.aws_cloudformation_stack.bootstrap.parameters["GitHubOidcProvider"] != "disabled"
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
