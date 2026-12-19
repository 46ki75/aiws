variable "usage_plan" {
  type     = object({ daily_quota = number, clients = set(string) })
  nullable = false

  validation {
    condition     = var.usage_plan.daily_quota > 0 && floor(var.usage_plan.daily_quota) == var.usage_plan.daily_quota
    error_message = "Specify a positive integer daily request quota per client."
  }

  validation {
    condition     = alltrue([for client in var.usage_plan.clients : can(regex("^[a-z0-9]+(-[a-z0-9]+)*$", client))])
    error_message = "Use lowercase, hyphen-separated client names, not key values."
  }
}

resource "aws_api_gateway_usage_plan" "proxy" {
  name = aws_api_gateway_rest_api.proxy.name
  tags = local.tags

  api_stages {
    api_id = aws_api_gateway_rest_api.proxy.id
    stage  = aws_api_gateway_stage.proxy.stage_name
  }

  quota_settings {
    limit  = var.usage_plan.daily_quota
    period = "DAY"
  }
}

resource "aws_api_gateway_api_key" "client" {
  for_each = var.usage_plan.clients

  # API Gateway generates the value. The provider still saves it in state.
  name    = "${aws_api_gateway_rest_api.proxy.name}-${each.key}"
  enabled = true
  tags    = local.tags
}

resource "aws_api_gateway_usage_plan_key" "client" {
  for_each = aws_api_gateway_api_key.client

  key_id        = each.value.id
  key_type      = "API_KEY"
  usage_plan_id = aws_api_gateway_usage_plan.proxy.id
}

output "usage_plan_id" {
  value = aws_api_gateway_usage_plan.proxy.id
}

output "api_key_ids" {
  value = tomap({ for client, key in aws_api_gateway_api_key.client : client => key.id })
}
