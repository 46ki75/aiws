variable "siwc_green_arn" {
  type     = string
  nullable = false

  validation {
    condition     = endswith(var.siwc_green_arn, ":green")
    error_message = "The proxy must target the green Lambda alias."
  }
}

variable "jwt" {
  type     = object({ issuer = string, audience = string, subject = string })
  nullable = false

  validation {
    condition = (
      startswith(var.jwt.issuer, "https://") &&
      var.jwt.audience == "https://${var.custom_domain_name}" &&
      endswith(var.jwt.subject, ":role/aiws-${var.environment}-jwt")
    )
    error_message = "Use this environment's outbound issuer, proxy origin and JWT role ARN."
  }
}

data "aws_region" "current" {}

locals {
  siwc_endpoints = {
    responses   = "responses"
    messages    = "messages"
    completions = "chat/completions"
  }

  # Keep the existing API-key permission addresses when adding JWT methods.
  siwc_routes = merge(
    { for key, endpoint in local.siwc_endpoints : key => {
      path   = "/siwc/api-key/v1/${endpoint}"
      scheme = "api_key"
    } },
    { for key, endpoint in local.siwc_endpoints : "jwt-${key}" => {
      path   = "/siwc/jwt/v1/${endpoint}"
      scheme = "jwt"
    } },
  )

  security_schemes = {
    api_key = { type = "apiKey", in = "header", name = "x-api-key" }
    # REST imports use OpenAPI's apiKey header shape even for a native JWT authorizer.
    jwt = {
      type                           = "apiKey"
      in                             = "header"
      name                           = "Authorization"
      "x-amazon-apigateway-authtype" = "jwt"
      "x-amazon-apigateway-authorizer" = {
        type = "jwt"
        jwtConfiguration = {
          defaultAlgorithms = ["RS256"]
          issuers = [{
            issuer    = var.jwt.issuer
            audiences = [var.jwt.audience]
            # The account-wide issuer can mint tokens for other IAM principals too.
            additionalClaims = [{
              claimName      = "sub"
              format         = "SINGLE_STRING"
              required       = true
              expectedValues = [var.jwt.subject]
            }]
          }]
        }
      }
    }
  }

  siwc_paths = {
    for route in local.siwc_routes : route.path => {
      post = {
        security  = [{ (route.scheme) = [] }]
        responses = { "200" = { description = "Streaming inference response" } }
        "x-amazon-apigateway-integration" = {
          type                 = "aws_proxy"
          httpMethod           = "POST"
          responseTransferMode = "STREAM"
          timeoutInMillis      = 900000
          passthroughBehavior  = "when_no_match"
          uri                  = "arn:aws:apigateway:${data.aws_region.current.region}:lambda:path/2021-11-15/functions/${var.siwc_green_arn}/response-streaming-invocations"
        }
      }
    }
  }
}

# The release creates green only after testing blue. Never expose $LATEST.
data "aws_lambda_alias" "green" {
  count = var.public_endpoint_enabled ? 1 : 0

  function_name = var.siwc_green_arn
  name          = "green"

  lifecycle {
    postcondition {
      condition     = can(regex("^[1-9][0-9]*$", self.function_version))
      error_message = "Release SIWC to a numbered green version before enabling the endpoint."
    }
  }
}

resource "aws_lambda_permission" "siwc" {
  for_each = var.public_endpoint_enabled ? local.siwc_routes : {}

  statement_id_prefix = "AllowApiGateway-${each.key}-"
  action              = "lambda:InvokeFunction"
  principal           = "apigateway.amazonaws.com"
  function_name       = trimsuffix(var.siwc_green_arn, ":green")
  qualifier           = "green"
  source_arn          = "${aws_api_gateway_stage.proxy.execution_arn}/POST${each.value.path}"

  # Don't allow the first invocation before the stage throttle is configured.
  depends_on = [aws_api_gateway_method_settings.defaults, data.aws_lambda_alias.green]
}
