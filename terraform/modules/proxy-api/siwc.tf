variable "siwc_green_arn" {
  type     = string
  nullable = false

  validation {
    condition     = endswith(var.siwc_green_arn, ":green")
    error_message = "The proxy must target the green Lambda alias."
  }
}

data "aws_region" "current" {}

resource "aws_api_gateway_resource" "siwc" {
  rest_api_id = aws_api_gateway_rest_api.proxy.id
  parent_id   = aws_api_gateway_rest_api.proxy.root_resource_id
  path_part   = "siwc"
}

resource "aws_api_gateway_resource" "api_key" {
  rest_api_id = aws_api_gateway_rest_api.proxy.id
  parent_id   = aws_api_gateway_resource.siwc.id
  path_part   = "api-key"
}

resource "aws_api_gateway_resource" "v1" {
  rest_api_id = aws_api_gateway_rest_api.proxy.id
  parent_id   = aws_api_gateway_resource.api_key.id
  path_part   = "v1"
}

resource "aws_api_gateway_resource" "chat" {
  rest_api_id = aws_api_gateway_rest_api.proxy.id
  parent_id   = aws_api_gateway_resource.v1.id
  path_part   = "chat"
}

resource "aws_api_gateway_resource" "endpoint" {
  for_each = {
    responses   = aws_api_gateway_resource.v1.id
    messages    = aws_api_gateway_resource.v1.id
    completions = aws_api_gateway_resource.chat.id
  }

  rest_api_id = aws_api_gateway_rest_api.proxy.id
  parent_id   = each.value
  path_part   = each.key
}

resource "aws_api_gateway_method" "siwc" {
  for_each = aws_api_gateway_resource.endpoint

  rest_api_id = aws_api_gateway_rest_api.proxy.id
  resource_id = each.value.id
  http_method = "POST"

  # API Gateway meters X-API-Key; the proxy authenticates the separate Bearer token.
  authorization    = "NONE"
  api_key_required = true
}

resource "aws_api_gateway_integration" "siwc" {
  for_each = aws_api_gateway_method.siwc

  rest_api_id             = aws_api_gateway_rest_api.proxy.id
  resource_id             = each.value.resource_id
  http_method             = each.value.http_method
  type                    = "AWS_PROXY"
  integration_http_method = "POST"
  response_transfer_mode  = "STREAM"
  timeout_milliseconds    = 900000
  uri                     = "arn:aws:apigateway:${data.aws_region.current.region}:lambda:path/2021-11-15/functions/${var.siwc_green_arn}/response-streaming-invocations"
}

resource "aws_lambda_permission" "siwc" {
  for_each = aws_api_gateway_method.siwc

  statement_id_prefix = "AllowApiGateway-${each.key}-"
  action              = "lambda:InvokeFunction"
  principal           = "apigateway.amazonaws.com"
  function_name       = trimsuffix(var.siwc_green_arn, ":green")
  qualifier           = "green"
  source_arn          = "${aws_api_gateway_stage.proxy.execution_arn}/${each.value.http_method}${aws_api_gateway_resource.endpoint[each.key].path}"

  # Don't allow the first invocation before the stage throttle is configured.
  depends_on = [aws_api_gateway_method_settings.defaults]
}
