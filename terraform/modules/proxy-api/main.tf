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
  description = "Serve the stage at the custom domain root. The default execute-api endpoint stays disabled."
  type        = bool
  nullable    = false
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
  api_name             = "aiws-${var.environment}-proxy"
  security_policy      = "SecurityPolicy_TLS13_1_2_PFS_PQ_2025_09"
  endpoint_access_mode = "STRICT"
  tags = {
    Project     = "aiws"
    Environment = var.environment
  }
}

resource "aws_api_gateway_rest_api" "proxy" {
  name                         = local.api_name
  api_key_source               = "HEADER"
  disable_execute_api_endpoint = true
  security_policy              = local.security_policy
  endpoint_access_mode         = local.endpoint_access_mode
  tags                         = local.tags

  endpoint_configuration {
    types = ["REGIONAL"]
  }

  # Provider 6.75.0 lacks REST jwtConfiguration. Keep all methods in one
  # definition so an import cannot drop one set of routes or retain stale ones.
  put_rest_api_mode = "overwrite"
  fail_on_warnings  = true
  body = jsonencode({
    openapi = "3.0.1"
    info    = { title = local.api_name, version = "1" }
    servers = [{
      url = "https://${var.custom_domain_name}"
      "x-amazon-apigateway-endpoint-configuration" = {
        disableExecuteApiEndpoint = true
      }
    }]
    "x-amazon-apigateway-security-policy"      = local.security_policy
    "x-amazon-apigateway-endpoint-access-mode" = local.endpoint_access_mode
    components                                 = { securitySchemes = local.security_schemes }
    paths                                      = local.siwc_paths
  })
}

resource "aws_api_gateway_deployment" "openapi" {
  rest_api_id = aws_api_gateway_rest_api.proxy.id

  # Deploy changes to the REST snapshot, not stage throttles or alias promotions.
  triggers = {
    endpoint = sha256(jsonencode([
      aws_api_gateway_rest_api.proxy.api_key_source,
      aws_api_gateway_rest_api.proxy.disable_execute_api_endpoint,
      aws_api_gateway_rest_api.proxy.security_policy,
      aws_api_gateway_rest_api.proxy.endpoint_access_mode,
    ]))
    siwc = sha256(aws_api_gateway_rest_api.proxy.body)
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
  deployment_id = aws_api_gateway_deployment.openapi.id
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
  count = var.public_endpoint_enabled ? 1 : 0

  domain_name = var.custom_domain_name
  api_id      = aws_api_gateway_rest_api.proxy.id
  stage_name  = aws_api_gateway_stage.proxy.stage_name

  # Do not accept traffic before the throttles, invocation grants and keys are ready.
  depends_on = [aws_lambda_permission.siwc, aws_api_gateway_usage_plan_key.client]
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
