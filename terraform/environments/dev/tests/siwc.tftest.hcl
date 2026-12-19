mock_provider "aws" {
  mock_data "aws_caller_identity" {
    override_during = plan
    defaults        = { account_id = "741297776677" }
  }

  mock_data "aws_region" {
    override_during = plan
    defaults        = { region = "ap-northeast-1" }
  }

  mock_resource "aws_iam_outbound_web_identity_federation" {
    override_during = plan
    defaults        = { issuer_identifier = "https://dev.tokens.sts.global.api.aws" }
  }

  mock_resource "aws_api_gateway_rest_api" {
    override_during = plan
    defaults        = { id = "abc123" }
  }

  mock_resource "aws_api_gateway_resource" {
    override_during = plan
  }

  mock_resource "aws_api_gateway_stage" {
    override_during = plan
    defaults = {
      execution_arn = "arn:aws:execute-api:ap-northeast-1:741297776677:abc123/dev"
    }
  }

  mock_resource "aws_lambda_function" {
    override_during = plan
    defaults = {
      arn     = "arn:aws:lambda:ap-northeast-1:741297776677:function:aiws-dev-siwc"
      version = "7"
    }
  }
}

override_resource {
  target          = module.siwc_lambda.aws_lambda_alias.siwc["green"]
  override_during = plan
  values          = { arn = "arn:aws:lambda:ap-northeast-1:741297776677:function:aiws-dev-siwc:green" }
}

run "outbound_federation_defaults_off" {
  command = plan

  module {
    source = "../../modules/account-baseline"
  }

  assert {
    condition     = length(aws_iam_outbound_web_identity_federation.account) == 0 && output.outbound_oidc_issuer == null
    error_message = "Accounts must opt in before Terraform manages their outbound issuer."
  }
}

run "bootstrap" {
  command = plan

  module {
    source = "../../modules/siwc-lambda"
  }

  variables {
    environment                    = "dev"
    bootstrap_zip                  = "bootstrap.zip"
    permissions_boundary_arn       = "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary"
    reserved_concurrent_executions = 20
    github_releases                = true
  }

  override_resource {
    target          = aws_lambda_alias.siwc["blue"]
    override_during = plan
    values          = { arn = "arn:aws:lambda:ap-northeast-1:741297776677:function:aiws-dev-siwc:blue" }
  }

  override_resource {
    target          = aws_lambda_alias.siwc["green"]
    override_during = plan
    values          = { arn = "arn:aws:lambda:ap-northeast-1:741297776677:function:aiws-dev-siwc:green" }
  }

  assert {
    condition = (
      aws_lambda_function.siwc.publish &&
      aws_lambda_function.siwc.architectures[0] == "arm64" &&
      aws_lambda_function.siwc.runtime == "provided.al2023" &&
      aws_lambda_function.siwc.reserved_concurrent_executions == var.reserved_concurrent_executions &&
      aws_lambda_function.siwc.logging_config[0].log_group == "/aws/lambda/aiws-dev-siwc" &&
      aws_cloudwatch_log_group.siwc.retention_in_days == 7
    )
    error_message = "Bootstrap must publish the ARM64 package and reuse the managed log group."
  }

  assert {
    condition = (
      toset(keys(aws_lambda_alias.siwc)) == toset(["blue", "green"]) &&
      alltrue([for color, alias in aws_lambda_alias.siwc :
        alias.name == color && alias.function_name == "aiws-dev-siwc" && alias.function_version == "7"
      ])
    )
    error_message = "Both aliases must start on the same numbered bootstrap version."
  }

  assert {
    condition = (
      aws_lambda_function.siwc.environment[0].variables == tomap({ AIWS_SIWC_PARAMETER_PREFIX = "aiws-dev-siwc" }) &&
      jsondecode(aws_iam_role_policy.parameters.policy).Statement == [{
        Effect   = "Allow"
        Action   = "ssm:GetParameters"
        Resource = "arn:aws:ssm:ap-northeast-1:741297776677:parameter/aiws-dev-siwc-access-token"
      }]
    )
    error_message = "Pass only the parameter prefix and scope SSM reads to the upstream dev access token."
  }

  assert {
    condition = (
      aws_iam_role.execution.permissions_boundary == var.permissions_boundary_arn &&
      aws_iam_role.release[0].permissions_boundary == var.permissions_boundary_arn
    )
    error_message = "Both SIWC roles must use the permissions boundary from the bootstrap stack."
  }

  assert {
    condition = jsondecode(aws_iam_role.release[0].assume_role_policy).Statement[0].Condition.StringEquals == {
      "token.actions.githubusercontent.com:aud"      = "sts.amazonaws.com"
      "token.actions.githubusercontent.com:sub"      = "repo:46ki75@85323087/aiws@1502268128:environment:aiws-dev"
      "token.actions.githubusercontent.com:ref"      = "refs/heads/main"
      "token.actions.githubusercontent.com:workflow" = "Release SIWC"
    }
    error_message = "Release access must require the dev environment and release workflow on main."
  }

  assert {
    condition = jsondecode(aws_iam_role_policy.release[0].policy).Statement == [
      {
        Effect   = "Allow"
        Action   = ["lambda:GetFunctionConfiguration", "lambda:UpdateFunctionCode", "lambda:PublishVersion"]
        Resource = aws_lambda_function.siwc.arn
      },
      {
        Effect   = "Allow"
        Action   = ["lambda:GetAlias", "lambda:UpdateAlias"]
        Resource = [aws_lambda_alias.siwc["blue"].arn, aws_lambda_alias.siwc["green"].arn]
      },
      {
        Effect   = "Allow"
        Action   = "lambda:InvokeFunction"
        Resource = aws_lambda_alias.siwc["blue"].arn
      },
    ]
    error_message = "Releases may publish code, manage the two aliases, and invoke only blue."
  }
}

run "shared_concurrency" {
  command = plan

  module {
    source = "../../modules/siwc-lambda"
  }

  variables {
    environment              = "dev"
    bootstrap_zip            = "bootstrap.zip"
    permissions_boundary_arn = "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary"
    github_releases          = false
  }

  assert {
    condition     = aws_lambda_function.siwc.reserved_concurrent_executions == -1
    error_message = "Omitting the reservation must use shared concurrency, not disable invocations."
  }
}

run "streaming_api" {
  command = plan

  module {
    source = "../../modules/proxy-api"
  }

  variables {
    environment             = "dev"
    siwc_green_arn          = "arn:aws:lambda:ap-northeast-1:741297776677:function:aiws-dev-siwc:green"
    public_endpoint_enabled = true
    custom_domain_name      = "dev-aiws.ikuma.cloud"
    throttling              = { rate = 1, burst = 5 }
    usage_plan              = { daily_quota = 1000, clients = ["pi", "other"] }
  }

  override_resource {
    target          = aws_cloudwatch_log_group.access
    override_during = plan
    values          = { arn = "arn:aws:logs:ap-northeast-1:741297776677:log-group:/aws/apigateway/aiws-dev-proxy" }
  }

  override_resource {
    target          = aws_api_gateway_usage_plan.proxy
    override_during = plan
    values          = { id = "plan123" }
  }

  override_resource {
    target          = aws_api_gateway_api_key.client["pi"]
    override_during = plan
    values          = { id = "pi123" }
  }

  override_resource {
    target          = aws_api_gateway_api_key.client["other"]
    override_during = plan
    values          = { id = "other123" }
  }

  override_resource {
    target          = aws_api_gateway_resource.endpoint["responses"]
    override_during = plan
    values          = { path = "/siwc/api-key/v1/responses" }
  }

  override_resource {
    target          = aws_api_gateway_resource.endpoint["messages"]
    override_during = plan
    values          = { path = "/siwc/api-key/v1/messages" }
  }

  override_resource {
    target          = aws_api_gateway_resource.endpoint["completions"]
    override_during = plan
    values          = { path = "/siwc/api-key/v1/chat/completions" }
  }

  assert {
    condition = (
      aws_api_gateway_rest_api.proxy.endpoint_configuration[0].types == tolist(["REGIONAL"]) &&
      aws_api_gateway_rest_api.proxy.endpoint_access_mode == "STRICT" &&
      !aws_api_gateway_rest_api.proxy.disable_execute_api_endpoint &&
      aws_api_gateway_stage.proxy.stage_name == "dev" &&
      one(aws_api_gateway_base_path_mapping.proxy).domain_name == "dev-aiws.ikuma.cloud" &&
      one(aws_api_gateway_base_path_mapping.proxy).api_id == aws_api_gateway_rest_api.proxy.id &&
      one(aws_api_gateway_base_path_mapping.proxy).stage_name == "dev" &&
      one(aws_api_gateway_base_path_mapping.proxy).base_path == null &&
      output.invoke_url == "https://dev-aiws.ikuma.cloud"
    )
    error_message = "Map the domain root to the Regional dev stage without replacing the existing stage URL."
  }

  assert {
    condition = (
      aws_api_gateway_method_settings.defaults.method_path == "*/*" &&
      aws_api_gateway_method_settings.defaults.stage_name == "dev" &&
      aws_api_gateway_method_settings.defaults.settings[0].throttling_rate_limit == 1 &&
      aws_api_gateway_method_settings.defaults.settings[0].throttling_burst_limit == 5 &&
      !aws_api_gateway_method_settings.defaults.settings[0].metrics_enabled &&
      aws_api_gateway_method_settings.defaults.settings[0].logging_level == "OFF" &&
      !aws_api_gateway_method_settings.defaults.settings[0].data_trace_enabled &&
      !aws_api_gateway_method_settings.defaults.settings[0].caching_enabled
    )
    error_message = "Each method must inherit the throttle without logging or caching conversation data."
  }

  assert {
    condition = (
      aws_api_gateway_rest_api.proxy.api_key_source == "HEADER" &&
      one(aws_api_gateway_usage_plan.proxy.api_stages).api_id == aws_api_gateway_rest_api.proxy.id &&
      one(aws_api_gateway_usage_plan.proxy.api_stages).stage == "dev" &&
      aws_api_gateway_usage_plan.proxy.quota_settings[0].period == "DAY" &&
      aws_api_gateway_usage_plan.proxy.quota_settings[0].limit == 1000 &&
      output.usage_plan_id == "plan123" &&
      output.api_key_ids == tomap({ pi = "pi123", other = "other123" }) &&
      toset(keys(aws_api_gateway_usage_plan_key.client)) == var.usage_plan.clients &&
      alltrue([for client, binding in aws_api_gateway_usage_plan_key.client :
        aws_api_gateway_api_key.client[client].enabled &&
        binding.key_type == "API_KEY" && binding.key_id == output.api_key_ids[client] &&
        binding.usage_plan_id == output.usage_plan_id
      ])
    )
    error_message = "Each client needs its own header key on the same stage and daily quota plan."
  }

  assert {
    condition = (
      aws_cloudwatch_log_group.access.retention_in_days == 7 &&
      output.access_log_group_name == "/aws/apigateway/aiws-dev-proxy" &&
      aws_api_gateway_stage.proxy.access_log_settings[0].destination_arn == aws_cloudwatch_log_group.access.arn &&
      jsondecode(aws_api_gateway_stage.proxy.access_log_settings[0].format) == {
        requestId         = "$context.requestId"
        extendedRequestId = "$context.extendedRequestId"
        apiKeyId          = "$context.identity.apiKeyId"
        httpMethod        = "$context.httpMethod"
        resourcePath      = "$context.resourcePath"
        status            = "$context.status"
        responseType      = "$context.error.responseType"
        latencyMs         = "$context.responseLatency"
      }
    )
    error_message = "Keep seven days of structured access metadata without credentials or request bodies."
  }

  assert {
    condition = (
      aws_api_gateway_resource.siwc.path_part == "siwc" &&
      aws_api_gateway_resource.api_key.parent_id == aws_api_gateway_resource.siwc.id &&
      aws_api_gateway_resource.api_key.path_part == "api-key" &&
      aws_api_gateway_resource.v1.parent_id == aws_api_gateway_resource.api_key.id &&
      aws_api_gateway_resource.v1.path_part == "v1" &&
      aws_api_gateway_resource.chat.parent_id == aws_api_gateway_resource.v1.id &&
      aws_api_gateway_resource.chat.path_part == "chat" &&
      toset(keys(aws_api_gateway_method.siwc)) == toset(["responses", "messages", "completions"]) &&
      alltrue([for key, route in aws_api_gateway_resource.endpoint :
        route.path_part == key && route.parent_id == (key == "completions" ? aws_api_gateway_resource.chat.id : aws_api_gateway_resource.v1.id)
      ])
    )
    error_message = "Expose only the three supported SIWC API-key routes."
  }

  assert {
    condition = alltrue([for key, method in aws_api_gateway_method.siwc :
      method.http_method == "POST" && method.authorization == "NONE" && method.api_key_required &&
      method.resource_id == aws_api_gateway_resource.endpoint[key].id &&
      aws_api_gateway_integration.siwc[key].resource_id == method.resource_id &&
      aws_api_gateway_integration.siwc[key].type == "AWS_PROXY" &&
      aws_api_gateway_integration.siwc[key].integration_http_method == "POST" &&
      aws_api_gateway_integration.siwc[key].response_transfer_mode == "STREAM" &&
      aws_api_gateway_integration.siwc[key].timeout_milliseconds == 900000 &&
      aws_api_gateway_integration.siwc[key].uri == "arn:aws:apigateway:ap-northeast-1:lambda:path/2021-11-15/functions/${var.siwc_green_arn}/response-streaming-invocations"
    ])
    error_message = "All POST routes must require the gateway key and stream from green."
  }

  assert {
    condition = alltrue([for key in keys(aws_api_gateway_method.siwc) :
      aws_lambda_permission.siwc[key].principal == "apigateway.amazonaws.com" &&
      aws_lambda_permission.siwc[key].action == "lambda:InvokeFunction" &&
      aws_lambda_permission.siwc[key].function_name == "arn:aws:lambda:ap-northeast-1:741297776677:function:aiws-dev-siwc" &&
      aws_lambda_permission.siwc[key].qualifier == "green" &&
      aws_lambda_permission.siwc[key].source_arn == "arn:aws:execute-api:ap-northeast-1:741297776677:abc123/dev/POST${aws_api_gateway_resource.endpoint[key].path}"
    ])
    error_message = "Only the exact stage, method, and route may invoke the green alias."
  }
}

run "disabled_endpoint" {
  command = plan

  module {
    source = "../../modules/proxy-api"
  }

  variables {
    environment             = "dev"
    siwc_green_arn          = "arn:aws:lambda:ap-northeast-1:741297776677:function:aiws-dev-siwc:green"
    public_endpoint_enabled = false
    custom_domain_name      = "dev-aiws.ikuma.cloud"
    throttling              = { rate = 0.5, burst = 3 }
    usage_plan              = { daily_quota = 200, clients = ["pi"] }
  }

  assert {
    condition = (
      aws_api_gateway_rest_api.proxy.disable_execute_api_endpoint &&
      length(aws_api_gateway_base_path_mapping.proxy) == 0 && output.invoke_url == null &&
      aws_api_gateway_usage_plan.proxy.quota_settings[0].limit == 200 &&
      keys(aws_api_gateway_api_key.client) == ["pi"] &&
      aws_api_gateway_method_settings.defaults.settings[0].throttling_rate_limit == 0.5 &&
      aws_api_gateway_method_settings.defaults.settings[0].throttling_burst_limit == 3
    )
    error_message = "Configure keys, quotas and throttles without exposing the stage on either hostname."
  }
}

override_resource {
  target          = module.siwc_lambda.aws_iam_role.release[0]
  override_during = plan
  values          = { arn = "arn:aws:iam::741297776677:role/aiws-dev-siwc-release" }
}

run "github_create" {
  command = plan

  override_data {
    target          = data.aws_cloudformation_stack.bootstrap
    override_during = plan
    values = {
      parameters = { GitHubOidcProvider = "create" }
      outputs = {
        ProxyDomainName        = "dev-aiws.ikuma.cloud"
        SiwcRoleBoundaryArn    = "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary"
        TerraformDeployRoleArn = "arn:aws:iam::741297776677:role/aiws-dev-terraform"
      }
    }
  }

  assert {
    condition     = module.siwc_lambda.release_role_arn == "arn:aws:iam::741297776677:role/aiws-dev-siwc-release"
    error_message = "The release workflow must have a dedicated role, not the shared Terraform role."
  }
}

run "github_existing" {
  command = plan

  override_data {
    target          = data.aws_cloudformation_stack.bootstrap
    override_during = plan
    values = {
      parameters = { GitHubOidcProvider = "existing" }
      outputs = {
        ProxyDomainName        = "dev-aiws.ikuma.cloud"
        SiwcRoleBoundaryArn    = "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary"
        TerraformDeployRoleArn = "arn:aws:iam::741297776677:role/aiws-dev-terraform"
      }
    }
  }

  assert {
    condition     = module.siwc_lambda.release_role_arn == "arn:aws:iam::741297776677:role/aiws-dev-siwc-release"
    error_message = "Reusing an OIDC provider must also enable the dedicated release role."
  }
}

run "github_disabled" {
  command = plan

  override_data {
    target          = data.aws_cloudformation_stack.bootstrap
    override_during = plan
    values = {
      parameters = { GitHubOidcProvider = "disabled" }
      outputs = {
        ProxyDomainName        = "dev-aiws.ikuma.cloud"
        SiwcRoleBoundaryArn    = "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary"
        TerraformDeployRoleArn = "arn:aws:iam::741297776677:role/aiws-dev-terraform"
      }
    }
  }

  assert {
    condition     = output.outbound_oidc_issuer == "https://dev.tokens.sts.global.api.aws"
    error_message = "Dev must expose the AWS-issued outbound issuer independently of GitHub OIDC."
  }

  assert {
    condition     = module.siwc_lambda.release_role_arn == null
    error_message = "The shared Terraform role alone must not enable GitHub releases."
  }
}
