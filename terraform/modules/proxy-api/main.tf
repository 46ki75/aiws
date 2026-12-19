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

variable "public_endpoint_enabled" {
  type     = bool
  nullable = false
}

variable "custom_domain_name" {
  type     = string
  nullable = false
}

variable "throttling" {
  type     = object({ rate = number, burst = number })
  nullable = false

  validation {
    condition     = var.throttling.rate > 0 && var.throttling.burst > 0 && floor(var.throttling.burst) == var.throttling.burst
    error_message = "Specify a positive request rate and a positive integer burst capacity."
  }
}

locals {
  tags = {
    Project     = "aiws"
    Environment = var.environment
  }
}

resource "aws_api_gateway_rest_api" "proxy" {
  name                         = "aiws-${var.environment}-proxy"
  api_key_source               = "HEADER"
  disable_execute_api_endpoint = !var.public_endpoint_enabled
  security_policy              = "SecurityPolicy_TLS13_1_2_PFS_PQ_2025_09"
  endpoint_access_mode         = "STRICT"
  tags                         = local.tags

  endpoint_configuration {
    types = ["REGIONAL"]
  }
}

resource "aws_api_gateway_deployment" "proxy" {
  rest_api_id = aws_api_gateway_rest_api.proxy.id

  # Deploy changes to the REST snapshot, not stage throttles or alias promotions.
  triggers = {
    endpoint = sha256(jsonencode([
      aws_api_gateway_rest_api.proxy.api_key_source,
      aws_api_gateway_rest_api.proxy.disable_execute_api_endpoint,
      aws_api_gateway_rest_api.proxy.security_policy,
      aws_api_gateway_rest_api.proxy.endpoint_access_mode,
    ]))
    siwc = sha256(jsonencode([for key, integration in aws_api_gateway_integration.siwc : [
      aws_api_gateway_resource.endpoint[key].path,
      aws_api_gateway_method.siwc[key].authorization,
      aws_api_gateway_method.siwc[key].api_key_required,
      integration.http_method,
      integration.integration_http_method,
      integration.type,
      integration.uri,
      integration.response_transfer_mode,
      integration.timeout_milliseconds,
    ]]))
  }

  lifecycle {
    create_before_destroy = true
  }
}

resource "aws_cloudwatch_log_group" "access" {
  name              = "/aws/apigateway/${aws_api_gateway_rest_api.proxy.name}"
  retention_in_days = 7
  log_group_class   = "STANDARD"
  tags              = local.tags
}

resource "aws_api_gateway_stage" "proxy" {
  rest_api_id   = aws_api_gateway_rest_api.proxy.id
  deployment_id = aws_api_gateway_deployment.proxy.id
  stage_name    = var.environment
  tags          = local.tags
  depends_on    = [aws_api_gateway_account.logging]

  access_log_settings {
    destination_arn = aws_cloudwatch_log_group.access.arn
    format = jsonencode({
      requestId         = "$context.requestId"
      extendedRequestId = "$context.extendedRequestId"
      apiKeyId          = "$context.identity.apiKeyId"
      httpMethod        = "$context.httpMethod"
      resourcePath      = "$context.resourcePath"
      status            = "$context.status"
      responseType      = "$context.error.responseType"
      latencyMs         = "$context.responseLatency"
    })
  }
}

resource "aws_api_gateway_base_path_mapping" "proxy" {
  # Disabling execute-api alone does not block requests through a custom domain.
  count = var.public_endpoint_enabled ? 1 : 0

  domain_name = var.custom_domain_name
  api_id      = aws_api_gateway_rest_api.proxy.id
  stage_name  = aws_api_gateway_stage.proxy.stage_name
}

resource "aws_api_gateway_method_settings" "defaults" {
  rest_api_id = aws_api_gateway_rest_api.proxy.id
  stage_name  = aws_api_gateway_stage.proxy.stage_name
  method_path = "*/*"

  settings {
    throttling_rate_limit  = var.throttling.rate
    throttling_burst_limit = var.throttling.burst
    caching_enabled        = false
    logging_level          = "OFF"
    data_trace_enabled     = false
    metrics_enabled        = false
  }
}

output "access_log_group_name" {
  value = aws_cloudwatch_log_group.access.name
}

output "rest_api_id" {
  value = aws_api_gateway_rest_api.proxy.id
}

output "invoke_url" {
  value = var.public_endpoint_enabled ? "https://${aws_api_gateway_base_path_mapping.proxy[0].domain_name}" : null
}
