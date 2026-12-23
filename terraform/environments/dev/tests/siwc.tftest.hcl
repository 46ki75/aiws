mock_provider "aws" {
  mock_data "aws_caller_identity" {
    override_during = plan
    defaults        = { account_id = "741297776677" }
  }

  mock_data "aws_cloudformation_stack" {
    override_during = plan
    defaults = {
      parameters = { GitHubOidcProvider = "disabled" }
      outputs    = { ApplicationRoleBoundaryArn = "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary" }
    }
  }

  mock_resource "aws_acm_certificate" {
    override_during = plan
    defaults        = { arn = "arn:aws:acm:ap-northeast-1:741297776677:certificate/test" }
  }

  mock_resource "aws_api_gateway_domain_name" {
    override_during = plan
    defaults = {
      regional_domain_name = "d-example.execute-api.ap-northeast-1.amazonaws.com"
      regional_zone_id     = "ZEXAMPLE"
    }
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

  mock_resource "aws_api_gateway_stage" {
    override_during = plan
    defaults = {
      execution_arn = "arn:aws:execute-api:ap-northeast-1:741297776677:abc123/dev"
    }
  }

  mock_resource "aws_lambda_function" {
    override_during = plan
    defaults        = { arn = "arn:aws:lambda:ap-northeast-1:741297776677:function:aiws-dev-siwc" }
  }

  mock_data "aws_lambda_alias" {
    override_during = plan
    defaults        = { function_version = "7" }
  }
}

run "old_bootstrap" {
  command = plan

  module {
    source = "../../modules/account-baseline"
  }

  variables {
    environment = "dev"
  }

  override_data {
    target          = data.aws_cloudformation_stack.bootstrap
    override_during = plan
    values          = { outputs = { SiwcRoleBoundaryArn = "old" } }
  }

  expect_failures = [data.aws_cloudformation_stack.bootstrap]
}

run "outbound_federation_defaults_off" {
  command = plan

  module {
    source = "../../modules/account-baseline"
  }

  variables {
    environment = "dev"
  }

  assert {
    condition = (
      aws_acm_certificate.proxy.domain_name == "dev-aiws.ikuma.cloud" &&
      aws_acm_certificate.proxy.validation_method == "DNS" &&
      aws_acm_certificate_validation.proxy.certificate_arn == aws_acm_certificate.proxy.arn &&
      aws_api_gateway_domain_name.proxy.regional_certificate_arn == aws_acm_certificate_validation.proxy.certificate_arn &&
      aws_api_gateway_domain_name.proxy.domain_name == aws_acm_certificate.proxy.domain_name &&
      aws_api_gateway_domain_name.proxy.endpoint_configuration[0].types == tolist(["REGIONAL"]) &&
      aws_api_gateway_domain_name.proxy.endpoint_access_mode == "STRICT" &&
      aws_api_gateway_domain_name.proxy.security_policy == "SecurityPolicy_TLS13_1_2_PFS_PQ_2025_09" &&
      aws_api_gateway_domain_name.proxy.routing_mode == "BASE_PATH_MAPPING_ONLY" &&
      output.proxy_domain == {
        name                 = "dev-aiws.ikuma.cloud"
        regional_domain_name = "d-example.execute-api.ap-northeast-1.amazonaws.com"
        regional_zone_id     = "ZEXAMPLE"
      }
    )
    error_message = "Provision the DNS-validated Regional domain and its alias target independently of federation."
  }

  assert {
    condition = (
      length(aws_iam_outbound_web_identity_federation.account) == 0 && output.outbound_oidc_issuer == null &&
      length(aws_iam_role.jwt) == 0 && length(aws_iam_role_policy.jwt) == 0 && output.jwt_role == null
    )
    error_message = "Accounts must opt in before Terraform manages their outbound issuer and JWT role."
  }
}

run "jwt_role" {
  command = plan

  module {
    source = "../../modules/account-baseline"
  }

  variables {
    environment                  = "dev"
    outbound_identity_federation = true
  }

  override_resource {
    target          = aws_iam_role.jwt[0]
    override_during = plan
    values          = { arn = "arn:aws:iam::741297776677:role/aiws-dev-jwt" }
  }

  assert {
    condition = (
      aws_iam_role.jwt[0].name == "aiws-dev-jwt" &&
      aws_iam_role.jwt[0].permissions_boundary == "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary" &&
      output.jwt_role.arn == "arn:aws:iam::741297776677:role/aiws-dev-jwt" &&
      output.jwt_role.audience == "https://dev-aiws.ikuma.cloud" &&
      jsondecode(aws_iam_role.jwt[0].assume_role_policy).Statement == [{
        Sid       = "LocalAdministrators"
        Effect    = "Allow"
        Principal = { AWS = "arn:aws:iam::741297776677:root" }
        Action    = "sts:AssumeRole"
        Condition = {
          ArnLike = {
            "aws:PrincipalArn" = "arn:aws:iam::741297776677:role/aws-reserved/sso.amazonaws.com/ap-northeast-1/AWSReservedSSO_AdministratorAccess_*"
          }
        }
      }]
    )
    error_message = "Only same-account SSO administrators may assume the dedicated, bounded JWT role."
  }

  assert {
    condition = (
      aws_iam_role_policy.jwt[0].role == aws_iam_role.jwt[0].name &&
      jsondecode(aws_iam_role_policy.jwt[0].policy).Statement == [{
        Effect   = "Allow"
        Action   = "sts:GetWebIdentityToken"
        Resource = "*"
        Condition = {
          "ForAllValues:StringEquals" = { "sts:IdentityTokenAudience" = output.jwt_role.audience }
          Null                        = { "sts:IdentityTokenAudience" = "false" }
          NumericLessThanEquals       = { "sts:DurationSeconds" = 300 }
          StringEquals                = { "sts:SigningAlgorithm" = "RS256", "sts:SubjectMode" = "AWSIdentity" }
        }
      }]
    )
    error_message = "Require a nonempty, environment-only audience and AWS role subject for RS256 JWTs of at most five minutes."
  }
}

run "stg_proxy" {
  command = plan

  module {
    source = "../stg"
  }

  override_data {
    target          = module.account_baseline.data.aws_caller_identity.current
    override_during = plan
    values          = { account_id = "211307046118" }
  }

  override_data {
    target          = module.account_baseline.data.aws_cloudformation_stack.bootstrap
    override_during = plan
    values = {
      parameters = { GitHubOidcProvider = "create" }
      outputs    = { ApplicationRoleBoundaryArn = "arn:aws:iam::211307046118:policy/aiws-stg-siwc-boundary" }
    }
  }

  override_resource {
    target          = module.account_baseline.aws_iam_outbound_web_identity_federation.account[0]
    override_during = plan
    values          = { issuer_identifier = "https://stg.tokens.sts.global.api.aws" }
  }

  override_resource {
    target          = module.siwc_lambda.aws_lambda_function.siwc
    override_during = plan
    values          = { arn = "arn:aws:lambda:ap-northeast-1:211307046118:function:aiws-stg-siwc" }
  }

  override_resource {
    target          = module.siwc_lambda.aws_iam_role.release[0]
    override_during = plan
    values          = { arn = "arn:aws:iam::211307046118:role/aiws-stg-siwc-release" }
  }

  assert {
    condition = (
      output.siwc_lambda.execution_role.name == "aiws-stg-siwc-execution" &&
      output.siwc_lambda.release_role_arn == "arn:aws:iam::211307046118:role/aiws-stg-siwc-release" &&
      output.proxy_storage.oauth_table.name == "aiws-stg-oauth" &&
      output.proxy_api.access_log_group_name == "/aws/apigateway/aiws-stg-proxy" &&
      output.proxy_api.invoke_url == "https://stg-aiws.ikuma.cloud"
    )
    error_message = "Staging must use its own release role and serve the proxy at the staging domain root."
  }

  assert {
    condition = (
      output.outbound_oidc_issuer == "https://stg.tokens.sts.global.api.aws" &&
      output.proxy_domain.name == "stg-aiws.ikuma.cloud" &&
      output.jwt_role.audience == "https://${output.proxy_domain.name}"
    )
    error_message = "Staging must use its own issuer and audience."
  }
}

run "prod_proxy" {
  command = plan

  module {
    source = "../prod"
  }

  override_data {
    target          = module.account_baseline.data.aws_caller_identity.current
    override_during = plan
    values          = { account_id = "722285836028" }
  }

  override_data {
    target          = module.account_baseline.data.aws_cloudformation_stack.bootstrap
    override_during = plan
    values = {
      parameters = { GitHubOidcProvider = "existing" }
      outputs    = { ApplicationRoleBoundaryArn = "arn:aws:iam::722285836028:policy/aiws-prod-siwc-boundary" }
    }
  }

  override_resource {
    target          = module.account_baseline.aws_iam_outbound_web_identity_federation.account[0]
    override_during = plan
    values          = { issuer_identifier = "https://prod.tokens.sts.global.api.aws" }
  }

  override_resource {
    target          = module.siwc_lambda.aws_lambda_function.siwc
    override_during = plan
    values          = { arn = "arn:aws:lambda:ap-northeast-1:722285836028:function:aiws-prod-siwc" }
  }

  override_resource {
    target          = module.siwc_lambda.aws_iam_role.release[0]
    override_during = plan
    values          = { arn = "arn:aws:iam::722285836028:role/aiws-prod-siwc-release" }
  }

  assert {
    condition = (
      output.siwc_lambda.execution_role.name == "aiws-prod-siwc-execution" &&
      output.siwc_lambda.release_role_arn == "arn:aws:iam::722285836028:role/aiws-prod-siwc-release" &&
      output.proxy_storage.oauth_table.name == "aiws-prod-oauth" &&
      output.proxy_api.access_log_group_name == "/aws/apigateway/aiws-prod-proxy" &&
      output.proxy_api.invoke_url == "https://aiws.ikuma.cloud"
    )
    error_message = "Production must use its own release role and serve the proxy at the production domain root."
  }

  assert {
    condition = (
      output.outbound_oidc_issuer == "https://prod.tokens.sts.global.api.aws" &&
      output.proxy_domain.name == "aiws.ikuma.cloud" &&
      output.jwt_role.audience == "https://${output.proxy_domain.name}"
    )
    error_message = "Production must use its own issuer and audience."
  }
}

run "bootstrap" {
  command = plan

  module {
    source = "../../modules/siwc-lambda"
  }

  variables {
    environment                    = "dev"
    permissions_boundary_arn       = "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary"
    reserved_concurrent_executions = 20
    github_releases                = true
    legacy_ssm                     = true
    jwt_issuers                    = { aws = "https://dev.tokens.sts.global.api.aws", oidc = ["https://login.example.org/tenant/"] }
    oauth_table                    = { name = "aiws-dev-oauth", arn = "arn:aws:dynamodb:ap-northeast-1:741297776677:table/aiws-dev-oauth" }
    history_table                  = { name = "aiws-dev-history", arn = "arn:aws:dynamodb:ap-northeast-1:741297776677:table/aiws-dev-history" }
    history_bucket                 = { name = "aiws-dev-history-741297776677", arn = "arn:aws:s3:::aiws-dev-history-741297776677" }
  }

  assert {
    condition = (
      !aws_lambda_function.siwc.publish &&
      aws_lambda_function.siwc.filename == "${path.root}/.terraform/siwc-placeholder.zip" &&
      aws_lambda_function.siwc.source_code_hash == data.archive_file.placeholder.output_base64sha256 &&
      basename(data.archive_file.placeholder.source_file) == "bootstrap" &&
      file(data.archive_file.placeholder.source_file) == "#!/bin/sh\nexit 1\n" &&
      data.archive_file.placeholder.output_file_mode == "0755" &&
      aws_lambda_function.siwc.architectures[0] == "arm64" &&
      aws_lambda_function.siwc.runtime == "provided.al2023" &&
      aws_lambda_function.siwc.reserved_concurrent_executions == var.reserved_concurrent_executions &&
      aws_lambda_function.siwc.logging_config[0].log_group == "/aws/lambda/aiws-dev-siwc" &&
      aws_cloudwatch_log_group.siwc.retention_in_days == 7
    )
    error_message = "Provision only the inert, unpublished placeholder, never the application package."
  }

  assert {
    condition = (
      output.alias_arns == {
        blue  = "${aws_lambda_function.siwc.arn}:blue"
        green = "${aws_lambda_function.siwc.arn}:green"
      }
    )
    error_message = "The release owns the aliases; Terraform only predicts their ARNs."
  }

  assert {
    condition = (
      aws_lambda_function.siwc.environment[0].variables == tomap({
        AIWS_SIWC_PARAMETER_PREFIX = "aiws-dev-siwc"
        AIWS_SIWC_JWT_ISSUERS      = jsonencode({ aws = "https://dev.tokens.sts.global.api.aws", oidc = ["https://login.example.org/tenant/"] })
        AIWS_SIWC_OAUTH_TABLE      = "aiws-dev-oauth"
        AIWS_SIWC_HISTORY_TABLE    = "aiws-dev-history"
        AIWS_SIWC_HISTORY_BUCKET   = "aiws-dev-history-741297776677"
      }) &&
      length(jsondecode(aws_iam_role_policy.parameters.policy).Statement) == 2 &&
      jsondecode(aws_iam_role_policy.parameters.policy).Statement[1] == {
        Effect   = "Allow"
        Action   = "ssm:GetParameters"
        Resource = "arn:aws:ssm:ap-northeast-1:741297776677:parameter/aiws-dev-siwc-access-token"
      }
    )
    error_message = "Pass only issuer URLs, storage names and the parameter prefix. Scope SSM reads to the upstream dev access token."
  }

  assert {
    condition = (
      aws_iam_role_policy.parameters.role == aws_iam_role.execution.name &&
      jsondecode(aws_iam_role_policy.parameters.policy).Statement[0] == {
        Effect   = "Allow"
        Action   = ["dynamodb:GetItem", "dynamodb:UpdateItem"]
        Resource = "arn:aws:dynamodb:ap-northeast-1:741297776677:table/aiws-dev-oauth"
        Condition = {
          "ForAllValues:StringEquals" = { "dynamodb:LeadingKeys" = ["active"] }
          Null                        = { "dynamodb:LeadingKeys" = "false" }
        }
      }
    )
    error_message = "Only the execution role may read and rotate the environment's active OAuth grant."
  }

  assert {
    condition = (
      aws_iam_role_policy.history.role == aws_iam_role.execution.name &&
      jsondecode(aws_iam_role_policy.history.policy).Statement == [
        {
          Effect   = "Allow"
          Action   = "dynamodb:UpdateItem"
          Resource = "arn:aws:dynamodb:ap-northeast-1:741297776677:table/aiws-dev-history"
        },
        {
          Effect   = "Allow"
          Action   = ["s3:GetObject", "s3:PutObject"]
          Resource = "arn:aws:s3:::aiws-dev-history-741297776677/threads/*"
        }
      ]
    )
    error_message = "Only grant cursor updates and access to this environment's thread snapshots."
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
    error_message = "GitHub access must require the dev environment and release workflow on main."
  }

  assert {
    condition = jsondecode(aws_iam_role.release[0].assume_role_policy).Statement[1] == {
      Sid       = "LocalDevAdministrators"
      Effect    = "Allow"
      Action    = "sts:AssumeRole"
      Principal = { AWS = "arn:aws:iam::741297776677:root" }
      Condition = {
        ArnLike = {
          "aws:PrincipalArn" = "arn:aws:iam::741297776677:role/aws-reserved/sso.amazonaws.com/ap-northeast-1/AWSReservedSSO_AdministratorAccess_*"
        }
      }
    }
    error_message = "Local dev releases must use SSO, not Terraform credentials."
  }

  assert {
    condition = jsondecode(aws_iam_role_policy.release[0].policy).Statement == [
      {
        Effect   = "Allow"
        Action   = ["lambda:GetFunctionConfiguration", "lambda:UpdateFunctionCode", "lambda:PublishVersion", "lambda:CreateAlias", "lambda:UpdateAlias"]
        Resource = aws_lambda_function.siwc.arn
      },
      {
        Effect   = "Allow"
        Action   = "lambda:GetAlias"
        Resource = [output.alias_arns.blue, output.alias_arns.green]
      },
      {
        Effect   = "Allow"
        Action   = "lambda:InvokeFunction"
        Resource = output.alias_arns.blue
      },
    ]
    error_message = "UpdateAlias needs the unqualified SIWC function; restrict GetAlias to blue and green and invocation to blue."
  }
}

run "protected_release" {
  command = plan

  module {
    source = "../../modules/siwc-lambda"
  }

  variables {
    environment              = "prod"
    permissions_boundary_arn = "arn:aws:iam::722285836028:policy/aiws-prod-siwc-boundary"
    github_releases          = true
    jwt_issuers              = { aws = "https://prod.tokens.sts.global.api.aws", oidc = [] }
    oauth_table              = { name = "aiws-prod-oauth", arn = "arn:aws:dynamodb:ap-northeast-1:722285836028:table/aiws-prod-oauth" }
    history_table            = { name = "aiws-prod-history", arn = "arn:aws:dynamodb:ap-northeast-1:722285836028:table/aiws-prod-history" }
    history_bucket           = { name = "aiws-prod-history-722285836028", arn = "arn:aws:s3:::aiws-prod-history-722285836028" }
  }

  assert {
    condition = (
      !contains(keys(aws_lambda_function.siwc.environment[0].variables), "AIWS_SIWC_PARAMETER_PREFIX") &&
      aws_lambda_function.siwc.environment[0].variables.AIWS_SIWC_OAUTH_TABLE == "aiws-prod-oauth" &&
      length(jsondecode(aws_iam_role_policy.parameters.policy).Statement) == 1 &&
      jsondecode(aws_iam_role_policy.parameters.policy).Statement[0].Resource == var.oauth_table.arn
    )
    error_message = "Without legacy migration, no SSM configuration or permission should remain."
  }

  assert {
    condition = (
      length(jsondecode(aws_iam_role.release[0].assume_role_policy).Statement) == 1 &&
      jsondecode(aws_iam_role.release[0].assume_role_policy).Statement[0].Action == "sts:AssumeRoleWithWebIdentity" &&
      endswith(jsondecode(aws_iam_role.release[0].assume_role_policy).Statement[0].Condition.StringEquals["token.actions.githubusercontent.com:sub"], ":environment:aiws-prod")
    )
    error_message = "Production must not inherit the local dev deployment path."
  }
}

run "shared_concurrency" {
  command = plan

  module {
    source = "../../modules/siwc-lambda"
  }

  variables {
    environment              = "dev"
    permissions_boundary_arn = "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary"
    github_releases          = false
    jwt_issuers              = { aws = "https://dev.tokens.sts.global.api.aws", oidc = [] }
    oauth_table              = { name = "aiws-dev-oauth", arn = "arn:aws:dynamodb:ap-northeast-1:741297776677:table/aiws-dev-oauth" }
    history_table            = { name = "aiws-dev-history", arn = "arn:aws:dynamodb:ap-northeast-1:741297776677:table/aiws-dev-history" }
    history_bucket           = { name = "aiws-dev-history-741297776677", arn = "arn:aws:s3:::aiws-dev-history-741297776677" }
  }

  assert {
    condition     = aws_lambda_function.siwc.reserved_concurrent_executions == -1
    error_message = "Omitting the reservation must use shared concurrency, not disable invocations."
  }

  assert {
    condition = (
      length(aws_iam_role.release) == 1 &&
      one(jsondecode(aws_iam_role.release[0].assume_role_policy).Statement).Action == "sts:AssumeRole"
    )
    error_message = "Dev must support local releases without a GitHub OIDC provider."
  }
}

# Defaults for the proxy-api module runs.
variables {
  environment              = "dev"
  siwc_green_arn           = "arn:aws:lambda:ap-northeast-1:741297776677:function:aiws-dev-siwc:green"
  public_endpoint_enabled  = true
  permissions_boundary_arn = "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary"
  custom_domain_name       = "dev-aiws.ikuma.cloud"
  throttling               = { rate = 1, burst = 5 }
  usage_plan               = { daily_quota = 1000, clients = ["pi"] }
  jwt = {
    issuer   = "https://dev.tokens.sts.global.api.aws"
    audience = "https://dev-aiws.ikuma.cloud"
    subject  = "arn:aws:iam::741297776677:role/aiws-dev-jwt"
  }
}

run "streaming_api" {
  command = plan

  module {
    source = "../../modules/proxy-api"
  }

  variables {
    usage_plan = { daily_quota = 1000, clients = ["pi", "other"] }
  }

  override_resource {
    target          = aws_iam_role.logs
    override_during = plan
    values          = { arn = "arn:aws:iam::741297776677:role/aiws-dev-apigateway-logs" }
  }

  assert {
    condition = (
      aws_iam_role.logs.name == "aiws-dev-apigateway-logs" &&
      aws_iam_role.logs.permissions_boundary == var.permissions_boundary_arn &&
      jsondecode(aws_iam_role.logs.assume_role_policy).Statement[0].Principal == { Service = "apigateway.amazonaws.com" } &&
      aws_iam_role_policy_attachment.logs.role == aws_iam_role.logs.name &&
      aws_iam_role_policy_attachment.logs.policy_arn == "arn:aws:iam::aws:policy/service-role/AmazonAPIGatewayPushToCloudWatchLogs" &&
      aws_api_gateway_account.logging.cloudwatch_role_arn == aws_iam_role.logs.arn
    )
    error_message = "Register the bounded API Gateway logging role for the Region."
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

  assert {
    condition = (
      aws_api_gateway_rest_api.proxy.endpoint_configuration[0].types == tolist(["REGIONAL"]) &&
      aws_api_gateway_rest_api.proxy.endpoint_access_mode == "STRICT" &&
      aws_api_gateway_rest_api.proxy.disable_execute_api_endpoint &&
      one(jsondecode(aws_api_gateway_rest_api.proxy.body).servers)["x-amazon-apigateway-endpoint-configuration"].disableExecuteApiEndpoint &&
      aws_api_gateway_stage.proxy.stage_name == "dev" &&
      one(aws_api_gateway_base_path_mapping.proxy).domain_name == "dev-aiws.ikuma.cloud" &&
      one(aws_api_gateway_base_path_mapping.proxy).api_id == aws_api_gateway_rest_api.proxy.id &&
      one(aws_api_gateway_base_path_mapping.proxy).stage_name == "dev" &&
      one(aws_api_gateway_base_path_mapping.proxy).base_path == null &&
      output.invoke_url == "https://dev-aiws.ikuma.cloud"
    )
    error_message = "Map the domain root to the Regional dev stage without enabling the execute-api URL."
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
      output.jwt_issuers == { aws = var.jwt.issuer, oidc = [] } &&
      aws_api_gateway_rest_api.proxy.fail_on_warnings &&
      aws_api_gateway_rest_api.proxy.put_rest_api_mode == "overwrite" &&
      aws_api_gateway_deployment.openapi.triggers.siwc == sha256(aws_api_gateway_rest_api.proxy.body) &&
      jsondecode(aws_api_gateway_rest_api.proxy.body).components.securitySchemes == {
        api_key = { type = "apiKey", in = "header", name = "x-api-key" }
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
    )
    error_message = "Require native JWT verification for the environment issuer, audience and exact role subject, separately from API keys."
  }

  assert {
    condition = (
      toset(keys(jsondecode(aws_api_gateway_rest_api.proxy.body).paths)) == toset([
        "/siwc/api-key/v1/responses", "/siwc/api-key/v1/messages", "/siwc/api-key/v1/chat/completions",
        "/siwc/jwt/v1/responses", "/siwc/jwt/v1/messages", "/siwc/jwt/v1/chat/completions",
      ]) &&
      alltrue([for path, route in jsondecode(aws_api_gateway_rest_api.proxy.body).paths :
        keys(route) == ["post"] &&
        (startswith(path, "/siwc/jwt/") ? route.post.security == [{ jwt = [] }] : route.post.security == [{ api_key = [] }]) &&
        route.post["x-amazon-apigateway-integration"] == {
          type                 = "aws_proxy"
          httpMethod           = "POST"
          responseTransferMode = "STREAM"
          timeoutInMillis      = 900000
          passthroughBehavior  = "when_no_match"
          uri                  = "arn:aws:apigateway:ap-northeast-1:lambda:path/2021-11-15/functions/${var.siwc_green_arn}/response-streaming-invocations"
        }
      ])
    )
    error_message = "Each of the six POST routes must require exactly its own credential and stream from green."
  }

  assert {
    condition = (
      length(aws_lambda_permission.siwc) == 6 &&
      alltrue([for permission in aws_lambda_permission.siwc :
        permission.principal == "apigateway.amazonaws.com" &&
        permission.action == "lambda:InvokeFunction" &&
        permission.function_name == "arn:aws:lambda:ap-northeast-1:741297776677:function:aiws-dev-siwc" &&
        permission.qualifier == "green"
      ]) &&
      toset([for permission in aws_lambda_permission.siwc : permission.source_arn]) == toset([
        for path in keys(jsondecode(aws_api_gateway_rest_api.proxy.body).paths) :
        "arn:aws:execute-api:ap-northeast-1:741297776677:abc123/dev/POST${path}"
      ])
    )
    error_message = "Only the exact stage, method, and route may invoke the green alias."
  }
}

run "external_oidc_issuers" {
  command = plan

  module {
    source = "../../modules/proxy-api"
  }

  variables {
    oidc_issuers = {
      personal = {
        issuer    = "https://cognito-idp.us-east-1.amazonaws.com/us-east-1_example"
        audiences = ["dev-app-client"]
        claims    = { sub = "alice", token_use = "id" }
        enabled   = true
      }
      staged = {
        issuer    = "https://staged.example.org"
        audiences = ["aiws-dev"]
        claims    = { aiws_access = "granted" }
      }
      team = {
        issuer    = "https://login.example.org/tenant/"
        audiences = ["aiws-dev", "aiws-dev-cli"]
        claims    = { aiws_access = "granted" }
        enabled   = true
      }
    }
  }

  assert {
    condition = output.jwt_issuers == {
      aws  = var.jwt.issuer
      oidc = ["https://cognito-idp.us-east-1.amazonaws.com/us-east-1_example", "https://staged.example.org", "https://login.example.org/tenant/"]
    }
    error_message = "Lambda must learn the exact issuer URLs, including staged providers, without taking over claim validation."
  }

  assert {
    condition = jsondecode(aws_api_gateway_rest_api.proxy.body).components.securitySchemes.jwt["x-amazon-apigateway-authorizer"].jwtConfiguration == {
      defaultAlgorithms = ["RS256"]
      issuers = [
        {
          issuer           = var.jwt.issuer
          audiences        = [var.jwt.audience]
          additionalClaims = [{ claimName = "sub", format = "SINGLE_STRING", required = true, expectedValues = [var.jwt.subject] }]
        },
        {
          issuer    = "https://cognito-idp.us-east-1.amazonaws.com/us-east-1_example"
          audiences = ["dev-app-client"]
          additionalClaims = [
            { claimName = "sub", format = "SINGLE_STRING", required = true, expectedValues = ["alice"] },
            { claimName = "token_use", format = "SINGLE_STRING", required = true, expectedValues = ["id"] }
          ]
        },
        {
          issuer    = "https://login.example.org/tenant/"
          audiences = ["aiws-dev", "aiws-dev-cli"]
          additionalClaims = [
            { claimName = "aiws_access", format = "SINGLE_STRING", required = true, expectedValues = ["granted"] },
            { claimName = "sub", format = "SINGLE_STRING", required = true }
          ]
        }
      ]
    }
    error_message = "Only enabled issuers may be trusted, each with its own audiences, access checks and required subject."
  }
}

run "cannot_override_aws_issuer" {
  command = plan
  module {
    source = "../../modules/proxy-api"
  }
  variables {
    oidc_issuers = { duplicate = { issuer = "https://dev.tokens.sts.global.api.aws", audiences = ["other"], claims = { sub = "any" } } }
  }
  expect_failures = [var.oidc_issuers]
}

run "oidc_requires_access_rule" {
  command = plan
  module {
    source = "../../modules/proxy-api"
  }
  variables {
    oidc_issuers = { team = { issuer = "https://login.example.org", audiences = ["aiws"], claims = {} } }
  }
  expect_failures = [var.oidc_issuers]
}

run "oidc_requires_audience" {
  command = plan
  module {
    source = "../../modules/proxy-api"
  }
  variables {
    oidc_issuers = { team = { issuer = "https://login.example.org", audiences = [], claims = { sub = "alice" } } }
  }
  expect_failures = [var.oidc_issuers]
}

run "cognito_requires_id_tokens" {
  command = plan
  module {
    source = "../../modules/proxy-api"
  }
  variables {
    oidc_issuers = {
      pool = {
        issuer    = "https://cognito-idp.us-east-1.amazonaws.com/us-east-1_example"
        audiences = ["dev-app-client"]
        claims    = { sub = "alice" }
        enabled   = true
      }
    }
  }
  expect_failures = [var.oidc_issuers]
}

run "updated_cognito_issuer_rejects_access_tokens" {
  command = plan
  module {
    source = "../../modules/proxy-api"
  }
  variables {
    oidc_issuers = {
      pool = {
        issuer    = "https://issuer-cognito-idp.us-east-1.amazonaws.com/us-east-1_example"
        audiences = ["dev-app-client"]
        claims    = { sub = "alice", token_use = "access" }
        enabled   = true
      }
    }
  }
  expect_failures = [var.oidc_issuers]
}

run "cognito_token_type_alone_is_not_an_access_rule" {
  command = plan
  module {
    source = "../../modules/proxy-api"
  }
  variables {
    oidc_issuers = {
      pool = {
        issuer    = "https://cognito-idp.us-east-1.amazonaws.com/us-east-1_example"
        audiences = ["dev-app-client"]
        claims    = { token_use = "id" }
      }
    }
  }
  expect_failures = [var.oidc_issuers]
}

run "unpublished_endpoint" {
  command = plan

  module {
    source = "../../modules/proxy-api"
  }

  override_data {
    target          = data.aws_lambda_alias.green[0]
    override_during = plan
    values          = { function_version = "$LATEST" }
  }

  expect_failures = [data.aws_lambda_alias.green[0]]
}

run "disabled_endpoint" {
  command = plan

  module {
    source = "../../modules/proxy-api"
  }

  variables {
    public_endpoint_enabled = false
    throttling              = { rate = 0.5, burst = 3 }
    usage_plan              = { daily_quota = 200, clients = ["pi"] }
  }

  assert {
    condition = (
      aws_api_gateway_rest_api.proxy.disable_execute_api_endpoint &&
      one(jsondecode(aws_api_gateway_rest_api.proxy.body).servers)["x-amazon-apigateway-endpoint-configuration"].disableExecuteApiEndpoint &&
      jsondecode(aws_api_gateway_rest_api.proxy.body)["x-amazon-apigateway-endpoint-access-mode"] == "STRICT" &&
      jsondecode(aws_api_gateway_rest_api.proxy.body)["x-amazon-apigateway-security-policy"] == "SecurityPolicy_TLS13_1_2_PFS_PQ_2025_09" &&
      length(aws_api_gateway_base_path_mapping.proxy) == 0 && output.invoke_url == null &&
      length(aws_lambda_permission.siwc) == 0 && length(data.aws_lambda_alias.green) == 0 &&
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
    target          = module.account_baseline.data.aws_cloudformation_stack.bootstrap
    override_during = plan
    values = {
      parameters = { GitHubOidcProvider = "create" }
      outputs    = { ApplicationRoleBoundaryArn = "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary" }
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
    target          = module.account_baseline.data.aws_cloudformation_stack.bootstrap
    override_during = plan
    values = {
      parameters = { GitHubOidcProvider = "existing" }
      outputs    = { ApplicationRoleBoundaryArn = "arn:aws:iam::741297776677:policy/aiws-dev-siwc-boundary" }
    }
  }

  assert {
    condition     = module.siwc_lambda.release_role_arn == "arn:aws:iam::741297776677:role/aiws-dev-siwc-release"
    error_message = "Reusing an OIDC provider must also enable the dedicated release role."
  }
}

run "github_disabled" {
  command = plan

  assert {
    condition = (
      output.proxy_domain.name == "dev-aiws.ikuma.cloud" &&
      output.proxy_api.invoke_url == "https://dev-aiws.ikuma.cloud" &&
      output.outbound_oidc_issuer == "https://dev.tokens.sts.global.api.aws" &&
      output.jwt_role.audience == "https://dev-aiws.ikuma.cloud"
    )
    error_message = "Dev must use the custom domain as its invoke URL and JWT audience independently of GitHub OIDC."
  }

  assert {
    condition     = module.siwc_lambda.release_role_arn == "arn:aws:iam::741297776677:role/aiws-dev-siwc-release"
    error_message = "Disabling GitHub must not disable local dev releases."
  }
}
