locals {
  proxy_domain_name = var.environment == "prod" ? "aiws.ikuma.cloud" : "${var.environment}-aiws.ikuma.cloud"
}

resource "aws_acm_certificate" "proxy" {
  domain_name       = local.proxy_domain_name
  validation_method = "DNS"
  tags              = local.tags

  lifecycle {
    create_before_destroy = true
  }
}

# The ikuma.cloud account publishes the CNAME. Wait for issuance before using the certificate.
resource "aws_acm_certificate_validation" "proxy" {
  certificate_arn = aws_acm_certificate.proxy.arn
}

resource "aws_api_gateway_domain_name" "proxy" {
  domain_name              = local.proxy_domain_name
  regional_certificate_arn = aws_acm_certificate_validation.proxy.certificate_arn
  endpoint_access_mode     = "STRICT"
  security_policy          = "SecurityPolicy_TLS13_1_2_PFS_PQ_2025_09"
  routing_mode             = "BASE_PATH_MAPPING_ONLY"
  tags                     = local.tags

  endpoint_configuration {
    types = ["REGIONAL"]
  }

  # Replacing this domain also invalidates the other account's Route 53 alias.
  lifecycle {
    prevent_destroy = true
  }
}

output "proxy_domain" {
  value = {
    name                 = aws_api_gateway_domain_name.proxy.domain_name
    regional_domain_name = aws_api_gateway_domain_name.proxy.regional_domain_name
    regional_zone_id     = aws_api_gateway_domain_name.proxy.regional_zone_id
  }
}
