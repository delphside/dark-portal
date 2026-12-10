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
FROM rust:1.100.0-slim-bookworm AS builder

# The bundled DuckDB compiles C++ and its build script wants `cc`/`c++`.
RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential ca-certificates curl unzip \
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
# (docs/5.3.2 *An ad hoc session*). Its version is the DuckDB `libduckdb-sys`
# bundles, which `upgrade.sh` in its source names (the `duckdb` crate's own
# version says nothing about the engine), so the shell loads the extensions
# installed above, which are that version's. Each architecture's download is
# checked against its SHA-256, and the build stops where the pinned version is
# not the bundled one: change the three together.
ARG TARGETARCH
ARG DUCKDB_CLI_VERSION=1.4.5
ARG DUCKDB_CLI_SHA256_AMD64=ff4ef9ec59fe3e1a1f3dd1004c6218d1fd59c0533c185c968c4403fd0240d02b
ARG DUCKDB_CLI_SHA256_ARM64=c6d1c19631bb4d7a2a5dcf30586d888e167ce6fb22396060110c7a32e2bfc298
RUN bundled=$(sed -n 's/^DUCKDB_VERSION=\${1:-v\(.*\)}$/\1/p' "$CARGO_HOME"/registry/src/*/libduckdb-sys-*/upgrade.sh) \
    && test "$bundled" = "$DUCKDB_CLI_VERSION" \
    && case "$TARGETARCH" in \
        amd64) sum=$DUCKDB_CLI_SHA256_AMD64 ;; \
        arm64) sum=$DUCKDB_CLI_SHA256_ARM64 ;; \
        *) echo "no DuckDB shell pinned for $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && curl -fsSL -o /tmp/duckdb.zip "https://github.com/duckdb/duckdb/releases/download/v${DUCKDB_CLI_VERSION}/duckdb_cli-linux-${TARGETARCH}.zip" \
    && echo "$sum  /tmp/duckdb.zip" | sha256sum -c - \
    && unzip -d /usr/local/bin /tmp/duckdb.zip duckdb \
    && chmod 0755 /usr/local/bin/duckdb && rm /tmp/duckdb.zip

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
