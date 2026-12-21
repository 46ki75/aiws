# CreateFunction needs a ZIP even before the first release. Never read a build artifact.
data "archive_file" "placeholder" {
  type             = "zip"
  source_file      = "${path.module}/bootstrap"
  output_file_mode = "0755"
  output_path      = "${path.root}/.terraform/siwc-placeholder.zip"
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
      Effect   = "Allow"
      Action   = "ssm:GetParameters"
      Resource = "arn:aws:ssm:${data.aws_region.current.region}:${data.aws_caller_identity.current.account_id}:parameter/${local.function_name}-access-token"
    }]
  })
}

variable "history_table" {
  type     = object({ name = string, arn = string })
  nullable = false
}

variable "history_bucket" {
  type     = object({ name = string, arn = string })
  nullable = false
}

resource "aws_iam_role_policy" "history" {
  name = "${local.function_name}-history"
  role = aws_iam_role.execution.name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect   = "Allow"
        Action   = "dynamodb:UpdateItem"
        Resource = var.history_table.arn
      },
      {
        Effect   = "Allow"
        Action   = ["s3:GetObject", "s3:PutObject"]
        Resource = "${var.history_bucket.arn}/threads/*"
      }
    ]
  })
}

resource "aws_lambda_function" "siwc" {
  function_name                  = local.function_name
  role                           = aws_iam_role.execution.arn
  filename                       = data.archive_file.placeholder.output_path
  source_code_hash               = data.archive_file.placeholder.output_base64sha256
  runtime                        = "provided.al2023"
  handler                        = "bootstrap"
  architectures                  = ["arm64"]
  memory_size                    = 512
  timeout                        = 900
  reserved_concurrent_executions = var.reserved_concurrent_executions
  publish                        = false
  tags                           = local.tags

  logging_config {
    log_group  = aws_cloudwatch_log_group.siwc.name
    log_format = "JSON"
  }

  environment {
    variables = {
      AIWS_SIWC_PARAMETER_PREFIX = local.function_name
      AIWS_SIWC_HISTORY_TABLE    = var.history_table.name
      AIWS_SIWC_HISTORY_BUCKET   = var.history_bucket.name
    }
  }

  depends_on = [aws_iam_role_policy.logs, aws_iam_role_policy.parameters, aws_iam_role_policy.history]

  lifecycle {
    # A configuration change must never upload the placeholder over released code.
    ignore_changes  = [filename, source_code_hash]
    prevent_destroy = true
  }
}

# Hand existing aliases to the release workflow without changing traffic.
removed {
  from = aws_lambda_alias.siwc
  lifecycle {
    destroy = false
  }
}

locals {
  alias_arns = { for color in ["blue", "green"] : color => "${aws_lambda_function.siwc.arn}:${color}" }
}

output "alias_arns" {
  description = "Expected alias ARNs. Only a release creates the aliases."
  value       = local.alias_arns
}
