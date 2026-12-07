variable "VERSION" {}
variable "CLI_IMAGE" {}
variable "LSP_IMAGE" {}
variable "HTTP_PROXY" { default = null }
variable "HTTPS_PROXY" { default = null }
variable "NO_PROXY" { default = null }

group "default" {
  targets = ["cli", "lsp", "linux-artifacts"]
}

target "_xenomorph" {
  context    = "."
  dockerfile = "docker/Dockerfile"
  args = {
    VERSION     = VERSION
    HTTP_PROXY  = HTTP_PROXY
    HTTPS_PROXY = HTTPS_PROXY
    NO_PROXY    = NO_PROXY
  }
}

target "cli" {
  inherits = ["_xenomorph"]
  target   = "cli"
  tags     = [CLI_IMAGE]
  output   = ["type=docker"]
}

target "lsp" {
  inherits = ["_xenomorph"]
  target   = "lsp"
  tags     = [LSP_IMAGE]
  output   = ["type=docker"]
}

target "linux-artifacts" {
  inherits = ["_xenomorph"]
  target   = "linux-artifacts"
  output   = ["type=local,dest=target/docker-linux"]
}
