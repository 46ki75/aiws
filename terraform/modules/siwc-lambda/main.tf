terraform {
  required_providers {
    archive = {
      source  = "hashicorp/archive"
      version = "2.8.1"
    }
    aws = {
      source = "hashicorp/aws"
    }
  }
}

variable "environment" {
  type     = string
  nullable = false
}

variable "permissions_boundary_arn" {
  type     = string
  nullable = false
}

locals {
  function_name = "aiws-${var.environment}-siwc"
  tags = {
    Project     = "aiws"
    Environment = var.environment
  }
}

resource "aws_cloudwatch_log_group" "siwc" {
  name              = "/aws/lambda/${local.function_name}"
  retention_in_days = 7
  log_group_class   = "STANDARD"
  tags              = local.tags
}

resource "aws_iam_role" "execution" {
  name                 = "${local.function_name}-execution"
  permissions_boundary = var.permissions_boundary_arn
  tags                 = local.tags

  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "lambda.amazonaws.com" }
      Action    = "sts:AssumeRole"
    }]
  })
}

resource "aws_iam_role_policy" "logs" {
  name = "${local.function_name}-logs"
  role = aws_iam_role.execution.name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect   = "Allow"
      Action   = ["logs:CreateLogStream", "logs:PutLogEvents"]
      Resource = "${aws_cloudwatch_log_group.siwc.arn}:*"
    }]
  })
}

output "log_group" {
  value = {
    name = aws_cloudwatch_log_group.siwc.name
    arn  = aws_cloudwatch_log_group.siwc.arn
  }
}

output "execution_role" {
  value = {
    name = aws_iam_role.execution.name
    arn  = aws_iam_role.execution.arn
  }
}
