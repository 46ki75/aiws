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

variable "oauth_capacity" {
  type     = object({ read = number, write = number })
  nullable = false
}

variable "history_capacity" {
  type     = object({ read = number, write = number })
  nullable = false
}

locals {
  prefix = "aiws-${var.environment}"
  tags = {
    Project     = "aiws"
    Environment = var.environment
  }
}

resource "aws_dynamodb_table" "oauth" {
  name                        = "${local.prefix}-oauth"
  table_class                 = "STANDARD"
  billing_mode                = "PROVISIONED"
  read_capacity               = var.oauth_capacity.read
  write_capacity              = var.oauth_capacity.write
  deletion_protection_enabled = true
  hash_key                    = "id"
  tags                        = local.tags

  # One active item, atomically replaced on sign-in. Older grants are not retained.
  attribute {
    name = "id"
    type = "S"
  }

  # Never expire a refresh claim: the issuer may already have rotated the token.
  ttl {
    enabled = false
  }
}

resource "aws_dynamodb_table" "history" {
  name           = "${local.prefix}-history"
  table_class    = "STANDARD"
  billing_mode   = "PROVISIONED"
  read_capacity  = var.history_capacity.read
  write_capacity = var.history_capacity.write
  hash_key       = "principal_id"
  range_key      = "thread_id"
  tags           = local.tags

  attribute {
    name = "principal_id"
    type = "S"
  }

  attribute {
    name = "thread_id"
    type = "S"
  }

  # TTL cleanup is asynchronous. The proxy must check expiry before claiming a cursor.
  ttl {
    attribute_name = "expires_at"
    enabled        = true
  }
}

output "oauth_table" {
  value = {
    name = aws_dynamodb_table.oauth.name
    arn  = aws_dynamodb_table.oauth.arn
  }
}

output "history_table" {
  value = {
    name = aws_dynamodb_table.history.name
    arn  = aws_dynamodb_table.history.arn
  }
}
