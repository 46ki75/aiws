data "aws_caller_identity" "current" {}

locals {
  iam_prefix   = "arn:aws:iam::${data.aws_caller_identity.current.account_id}"
  jwt_audience = "https://${local.proxy_domain_name}"
}

resource "aws_iam_role" "jwt" {
  count = length(aws_iam_outbound_web_identity_federation.account)

  name                 = "aiws-${var.environment}-jwt"
  permissions_boundary = local.permissions_boundary_arn
  tags                 = local.tags

  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Sid       = "LocalAdministrators"
      Effect    = "Allow"
      Principal = { AWS = "${local.iam_prefix}:root" }
      Action    = "sts:AssumeRole"
      Condition = {
        ArnLike = {
          # For an SSO session IAM evaluates the underlying role ARN, not the STS session ARN.
          "aws:PrincipalArn" = "${local.iam_prefix}:role/aws-reserved/sso.amazonaws.com/ap-northeast-1/AWSReservedSSO_AdministratorAccess_*"
        }
      }
    }]
  })
}

resource "aws_iam_role_policy" "jwt" {
  count = length(aws_iam_role.jwt)

  name = "RequestProxyJwt"
  role = aws_iam_role.jwt[count.index].name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect   = "Allow"
      Action   = "sts:GetWebIdentityToken"
      Resource = "*"
      Condition = {
        # ForAllValues alone also matches a missing audience.
        "ForAllValues:StringEquals" = { "sts:IdentityTokenAudience" = local.jwt_audience }
        Null                        = { "sts:IdentityTokenAudience" = "false" }
        NumericLessThanEquals       = { "sts:DurationSeconds" = 300 }
        StringEquals = {
          "sts:SigningAlgorithm" = "RS256"
          "sts:SubjectMode"      = "AWSIdentity"
        }
      }
    }]
  })
}

output "jwt_role" {
  value = one([for role in aws_iam_role.jwt : {
    arn      = role.arn
    audience = local.jwt_audience
  }])
}
