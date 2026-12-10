# syntax=docker/dockerfile:1
# The Rigel CLI, built from this repository, as a test runner container.
# Build context is the repository root (see ../docker-compose.yml). The first build compiles
# Rigel (several minutes); later builds reuse the cargo cache mounts.
FROM rust:1.97-bookworm AS build
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake clang libclang-dev perl pkg-config libdbus-1-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
# Only what the Rust build reads, so editing the example or the runner never recompiles Rigel.
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY apps apps
COPY third_party third_party
COPY templates templates
COPY docs/file-format.md docs/file-format.md
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p rigel-cli \
    && cp target/release/rigel /usr/local/bin/rigel \
    && strip /usr/local/bin/rigel

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl libdbus-1-3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/rigel /usr/local/bin/rigel
COPY examples/cross-service-e2e/runner/entrypoint.sh /usr/local/bin/shopkit-tests
RUN chmod 0755 /usr/local/bin/shopkit-tests
WORKDIR /project
ENTRYPOINT ["/usr/local/bin/shopkit-tests"]
CMD ["e2e"]
