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

variable "oidc_issuers" {
  description = "External RS256 issuers with stable per-user subjects. Stage the Lambda configuration before enabling each issuer on the gateway."
  type = map(object({
    issuer    = string
    audiences = set(string)
    claims    = map(string)
    enabled   = optional(bool, false)
  }))
  default  = {}
  nullable = false

  validation {
    condition = (
      length(var.oidc_issuers) <= 9 &&
      length(distinct([for provider in var.oidc_issuers : provider.issuer])) == length(var.oidc_issuers) &&
      alltrue([for provider in var.oidc_issuers :
        provider.issuer != var.jwt.issuer && can(regex("^https://[^/?#@[:space:]]+(/[^?#[:space:]]*)?$", provider.issuer))
      ])
    )
    error_message = "Use up to nine distinct HTTPS issuers without query strings or fragments, separate from the AWS issuer."
  }

  validation {
    condition = alltrue([for provider in var.oidc_issuers :
      length(provider.audiences) >= 1 && length(provider.audiences) <= 100 &&
      alltrue([for audience in provider.audiences : trimspace(audience) != ""])
    ])
    error_message = "Each external issuer requires 1–100 nonempty audiences."
  }

  # REST JWT authorizers check Cognito access tokens against client_id, not
  # their optional resource audience. Pin ID tokens on both user pool URL forms.
  validation {
    condition = alltrue([for provider in var.oidc_issuers :
      lookup(provider.claims, "token_use", "") == "id" && length(provider.claims) > 1
      if can(regex("(?i)^https://(issuer-)?cognito-idp[.][a-z0-9-]+[.]amazonaws[.]com([.]cn)?/", provider.issuer))
    ])
    error_message = "Cognito user pools require token_use = \"id\" and a separate exact access claim, such as sub."
  }

  validation {
    condition = alltrue([for provider in var.oidc_issuers :
      length(provider.claims) > 0 && length(merge({ sub = null }, provider.claims)) <= 10 &&
      alltrue([for name, value in provider.claims :
        !contains(["iss", "aud", "exp", "nbf", "iat", "scope", "scp"], name) &&
        trimspace(name) != "" && trimspace(value) != ""
      ])
    ])
    error_message = "Require at least one exact string claim for access. Use at most ten rules including sub, excluding reserved JWT claims."
  }
}

# Lambda versions and REST deployments roll out separately. Include staged
# issuers here, but never accept their tokens until explicitly enabled below.
output "jwt_issuers" {
  value = {
    aws  = var.jwt.issuer
    oidc = [for provider in var.oidc_issuers : provider.issuer]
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

  external_issuers = [for provider in var.oidc_issuers : {
    issuer    = provider.issuer
    audiences = provider.audiences
    # Require sub even if the exact-match access rule is for another claim.
    additionalClaims = [for name, value in merge({ sub = null }, provider.claims) : merge({
      claimName = name
      format    = "SINGLE_STRING"
      required  = true
    }, value == null ? {} : { expectedValues = [value] })]
  } if provider.enabled]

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
          issuers = concat([{
            issuer    = var.jwt.issuer
            audiences = [var.jwt.audience]
            # The account-wide issuer can mint tokens for other IAM principals too.
            additionalClaims = [{
              claimName      = "sub"
              format         = "SINGLE_STRING"
              required       = true
              expectedValues = [var.jwt.subject]
            }]
          }], local.external_issuers)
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
