# syntax=docker/dockerfile:1.20

FROM rust:1.94.0-bookworm AS toolchain
WORKDIR /src
COPY rust-toolchain.toml ./
RUN rustc --version

FROM toolchain AS dependencies
COPY Cargo.toml Cargo.lock ./
COPY --parents common/Cargo.toml common/tests/fixture/Cargo.toml lsp/Cargo.toml parser/Cargo.toml plugin_api/Cargo.toml plugins/*/Cargo.toml ./
# Build the locked dependency graph before copying the application sources.
# Remove the placeholder packages so only third-party binaries can be reused.
RUN set -eu; \
    for crate in common common/tests/fixture lsp parser plugin_api plugins/*; do \
        mkdir -p "$crate/src"; \
        case "$crate" in \
            lsp|parser) echo 'fn main() {}' > "$crate/src/main.rs" ;; \
            *) touch "$crate/src/lib.rs" ;; \
        esac; \
    done; \
    cargo build --locked --release --workspace --exclude xenomorph_test_plugin; \
    cargo clean --release -p xenomorph_common -p xenomorph_plugin_api \
        -p xenomorph_parser -p xenomorph_lsp \
        -p xenomorph_java -p xenomorph_json_schema -p xenomorph_pydantic -p xenomorph_typescript

FROM dependencies AS build
COPY --parents common/src lsp/src parser/src plugin_api/src plugins/*/src ./
# One Cargo invocation shares common, plugin_api, and unified dependency features.
RUN cargo build --offline --locked --release --workspace --exclude xenomorph_test_plugin \
    && mkdir /out \
    && cp target/release/xeno target/release/xenomorph_lsp target/release/libxenomorph_*.so /out/

FROM scratch AS linux-artifacts
COPY --from=build /out/ /

# Match the builder's glibc. Debian's /bin points to /usr/bin.
FROM debian:bookworm-slim AS runtime
WORKDIR /workspace
ARG VERSION
LABEL org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.source="https://github.com/WingSMC/xenomorph"

FROM runtime AS lsp
COPY --link --from=build /out/libxenomorph_*.so /usr/bin/
COPY --link --from=build /out/xenomorph_lsp /usr/bin/
ENTRYPOINT ["/bin/xenomorph_lsp"]

FROM runtime AS cli
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates git openssh-client \
    && rm -rf /var/lib/apt/lists/*
COPY --link --from=build /out/libxenomorph_*.so /usr/bin/
COPY --link --from=build /out/xeno /usr/bin/
ENTRYPOINT ["/bin/xeno"]
