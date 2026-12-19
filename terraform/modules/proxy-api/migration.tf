# The old snapshot depends on the individual methods in state. Destroying it
# while switching the stage creates a cycle. Retain it for rollback instead.
removed {
  from = aws_api_gateway_deployment.proxy
  lifecycle {
    destroy = false
  }
}

# The REST API's OpenAPI body now owns these objects. Deleting them separately
# could remove the API-key routes immediately after PutRestApi imports them.
removed {
  from = aws_api_gateway_integration.siwc
  lifecycle {
    destroy = false
  }
}

removed {
  from = aws_api_gateway_method.siwc
  lifecycle {
    destroy = false
  }
}

removed {
  from = aws_api_gateway_resource.endpoint
  lifecycle {
    destroy = false
  }
}

removed {
  from = aws_api_gateway_resource.chat
  lifecycle {
    destroy = false
  }
}

removed {
  from = aws_api_gateway_resource.v1
  lifecycle {
    destroy = false
  }
}

removed {
  from = aws_api_gateway_resource.api_key
  lifecycle {
    destroy = false
  }
}

removed {
  from = aws_api_gateway_resource.siwc
  lifecycle {
    destroy = false
  }
}
