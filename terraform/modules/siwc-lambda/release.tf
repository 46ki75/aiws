variable "github_releases" {
  type     = bool
  nullable = false
}

resource "aws_iam_role" "release" {
  count                = var.github_releases ? 1 : 0
  name                 = "${local.function_name}-release"
  permissions_boundary = var.permissions_boundary_arn
  tags                 = local.tags

  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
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
    }]
  })
}

resource "aws_iam_role_policy" "release" {
  count = var.github_releases ? 1 : 0
  name  = "${local.function_name}-release"
  role  = aws_iam_role.release[0].name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        # UpdateAlias requires the unqualified function ARN even when Name specifies an alias.
        Effect   = "Allow"
        Action   = ["lambda:GetFunctionConfiguration", "lambda:UpdateFunctionCode", "lambda:PublishVersion", "lambda:UpdateAlias"]
        Resource = aws_lambda_function.siwc.arn
      },
      {
        Effect   = "Allow"
        Action   = "lambda:GetAlias"
        Resource = [for alias in aws_lambda_alias.siwc : alias.arn]
      },
      {
        Effect   = "Allow"
        Action   = "lambda:InvokeFunction"
        Resource = aws_lambda_alias.siwc["blue"].arn
      }
    ]
  })
}

output "release_role_arn" {
  value = one(aws_iam_role.release[*].arn)
}
