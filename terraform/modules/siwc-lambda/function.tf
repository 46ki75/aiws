variable "bootstrap_zip" {
  type     = string
  nullable = false
}

variable "reserved_concurrent_executions" {
  type     = number
  default  = -1 # Use the shared pool; zero disables invocations.
  nullable = false
}

data "aws_caller_identity" "current" {}
data "aws_region" "current" {}

resource "aws_iam_role_policy" "parameters" {
  name = "${local.function_name}-parameters"
  role = aws_iam_role.execution.name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect = "Allow"
      Action = "ssm:GetParameters"
      Resource = [for token in ["proxy", "access"] :
        "arn:aws:ssm:${data.aws_region.current.region}:${data.aws_caller_identity.current.account_id}:parameter/${local.function_name}-${token}-token"
      ]
    }]
  })
}

resource "aws_lambda_function" "siwc" {
  function_name                  = local.function_name
  role                           = aws_iam_role.execution.arn
  filename                       = var.bootstrap_zip
  runtime                        = "provided.al2023"
  handler                        = "bootstrap"
  architectures                  = ["arm64"]
  memory_size                    = 512
  timeout                        = 900
  reserved_concurrent_executions = var.reserved_concurrent_executions
  publish                        = true
  tags                           = local.tags

  logging_config {
    log_group  = aws_cloudwatch_log_group.siwc.name
    log_format = "JSON"
  }

  environment {
    variables = {
      AIWS_SIWC_PARAMETER_PREFIX = local.function_name
    }
  }

  depends_on = [aws_iam_role_policy.logs, aws_iam_role_policy.parameters]

  lifecycle {
    # Only creation needs a local ZIP. Subsequent code releases belong to Actions.
    ignore_changes = [filename, source_code_hash]
  }
}

resource "aws_lambda_alias" "siwc" {
  for_each = toset(["blue", "green"])

  name             = each.key
  function_name    = aws_lambda_function.siwc.function_name
  function_version = aws_lambda_function.siwc.version

  lifecycle {
    # Publishing code or changing configuration must not promote a release.
    ignore_changes = [function_version]
  }
}

output "alias_arns" {
  value = { for color, alias in aws_lambda_alias.siwc : color => alias.arn }
}
