# The target Turpin's default `build` hook bakes (docs/5.3.7 *The profile*): the
# one image, `dp`, for both architectures it ships for (docs/5.1.3 *Technology
# decisions*). Turpin sets the labels and the output on the command line
# (`--set dp.labels...`, `--set dp.output=type=oci,...`), as it does for every
# application, so they are not here.

group "default" {
  targets = ["dp"]
}

target "dp" {
  context    = "."
  dockerfile = "Dockerfile"
  platforms  = ["linux/amd64", "linux/arm64"]
}
