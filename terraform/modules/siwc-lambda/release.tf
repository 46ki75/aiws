variable "github_releases" {
  type     = bool
  nullable = false
}

locals {
  github_release_trust = var.github_releases ? [{
    Effect = "Allow"
    Principal = {
      Federated = "arn:aws:iam::${data.aws_caller_identity.current.account_id}:oidc-provider/token.actions.githubusercontent.com"
    }
    Action = "sts:AssumeRoleWithWebIdentity"
    Condition = {
      StringEquals = {
        "token.actions.githubusercontent.com:aud"      = "sts.amazonaws.com"
        "token.actions.githubusercontent.com:sub"      = "repo:46ki75@85323087/aiws@1502268128:environment:aiws-${var.environment}"
        "token.actions.githubusercontent.com:ref"      = "refs/heads/main"
        "token.actions.githubusercontent.com:workflow" = "Release SIWC"
      }
    }
  }] : []

  dev_release_trust = var.environment == "dev" ? [{
    Sid       = "LocalDevAdministrators"
    Effect    = "Allow"
    Action    = "sts:AssumeRole"
    Principal = { AWS = "arn:aws:iam::${data.aws_caller_identity.current.account_id}:root" }
    Condition = {
      ArnLike = {
        "aws:PrincipalArn" = "arn:aws:iam::${data.aws_caller_identity.current.account_id}:role/aws-reserved/sso.amazonaws.com/ap-northeast-1/AWSReservedSSO_AdministratorAccess_*"
      }
    }
  }] : []
}

resource "aws_iam_role" "release" {
  count                = var.github_releases || var.environment == "dev" ? 1 : 0
  name                 = "${local.function_name}-release"
  permissions_boundary = var.permissions_boundary_arn
  tags                 = local.tags

  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = concat(local.github_release_trust, local.dev_release_trust)
  })
}

resource "aws_iam_role_policy" "release" {
  count = length(aws_iam_role.release)
  name  = "${local.function_name}-release"
  role  = aws_iam_role.release[count.index].name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        # UpdateAlias requires the unqualified function ARN even when Name specifies an alias.
        Effect   = "Allow"
        Action   = ["lambda:GetFunctionConfiguration", "lambda:UpdateFunctionCode", "lambda:PublishVersion", "lambda:CreateAlias", "lambda:UpdateAlias"]
        Resource = aws_lambda_function.siwc.arn
      },
      {
        Effect   = "Allow"
        Action   = "lambda:GetAlias"
        Resource = values(local.alias_arns)
      },
      {
        Effect   = "Allow"
        Action   = "lambda:InvokeFunction"
        Resource = local.alias_arns.blue
      }
    ]
  })
}

output "release_role_arn" {
  value = one(aws_iam_role.release[*].arn)
}
