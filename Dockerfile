# syntax=docker/dockerfile:1
#
# The one image `dp` ships in (docs/5.1.3 *Technology decisions*): the same
# image in every environment, configured by that environment's `.env`
# (docs/5.4.1). It builds for ARM64, the architecture `dp` ships for, with
# `docker buildx bake` of `docker-bake.hcl`, as Turpin's `build` does. The
# x86-64 DuckDB shell stays pinned for a native x86-64 build.
#
# Base images are pinned by tag. Pin them by digest too once the release
# process can read one: it is a seam of #11 (docs/5.1.3, the packaging row).

# The builder's compiler is the one `rust-toolchain.toml` pins, so the image
# and CI build with the same one. Debian 12 is the builder's and the runtime's
# alike, so the binary's glibc is the runtime's.
FROM rust:1.100.1-slim-bookworm AS builder

# The bundled DuckDB compiles C++ and its build script wants `cc`/`c++`.
RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY src ./src
COPY sql ./sql
COPY examples ./examples

# The binary, and the step that installs the DuckDB extensions with the same
# DuckDB crate, into the home the runtime user will have. `dp` itself never
# installs one: autoinstall stays off.
ENV HOME=/home/dp
RUN mkdir -p /home/dp \
    && cargo build --release --locked --bin dp --example install_extensions \
    && ./target/release/examples/install_extensions \
    && chmod -R a+rX /home/dp/.duckdb

# The DuckDB command-line shell `dp-adhoc` opens a read-only session with
# (docs/5.3.2 *An ad hoc session*). Its version is the DuckDB the `duckdb` crate
# bundles, so the shell loads the extensions installed above: DuckDB keeps them
# in a folder named for its own version, which is how the build knows the
# bundled one. Each architecture's download is checked against its SHA-256, and
# the build stops where the pinned version is not the bundled one: change the
# three together.
ARG TARGETARCH
ARG DUCKDB_CLI_VERSION=2.0.1
ARG DUCKDB_CLI_SHA256_AMD64=b676268be4d39e4e41a904442c9796c9914e645cc085c7505f048f2c992b5eca
ARG DUCKDB_CLI_SHA256_ARM64=84e37891fcc45c887e30220f51a4914995cd8174139e87f8efd311ac83c956a7
RUN test -d "/home/dp/.duckdb/extensions/v${DUCKDB_CLI_VERSION}" \
    && case "$TARGETARCH" in \
        amd64) sum=$DUCKDB_CLI_SHA256_AMD64 ;; \
        arm64) sum=$DUCKDB_CLI_SHA256_ARM64 ;; \
        *) echo "no DuckDB shell pinned for $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && curl -fsSL -o /tmp/duckdb.tar.gz "https://github.com/duckdb/duckdb/releases/download/v${DUCKDB_CLI_VERSION}/duckdb-cli-linux-${TARGETARCH}.tar.gz" \
    && echo "$sum  /tmp/duckdb.tar.gz" | sha256sum -c - \
    && tar -xzf /tmp/duckdb.tar.gz -C /usr/local/bin --no-same-owner duckdb \
    && chmod 0755 /usr/local/bin/duckdb && rm /tmp/duckdb.tar.gz

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home-dir /home/dp --no-create-home dp

# The SQL `dp` runs is compiled into the binary (`include_str!`), so the
# binary is all of the program. The extensions are DuckDB's default
# extension folder under `HOME`, which is where it reads them.
COPY --from=builder /build/target/release/dp /usr/local/bin/dp
COPY --from=builder /usr/local/bin/duckdb /usr/local/bin/duckdb
COPY --from=builder /home/dp/.duckdb /home/dp/.duckdb

# Turpin's payload (docs/5.3.7 *The profile*): the hooks, the host files' sources
# and the profile's host keys, which `turpin build` assembles in
# `.turpin-payload/` of the worktree and each deploy takes out of this image.
# Without it a build by hand fails here, which is right: such an image has no
# payload to deploy.
COPY .turpin-payload /turpin

ENV HOME=/home/dp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/dp"]
