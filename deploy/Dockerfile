# Build from the repository root:  docker build -f deploy/Dockerfile -t rigel-server .
# Keep at or above the workspace rust-version (Cargo.toml).
FROM rust:1.97-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release -p rigel-server --locked \
    && strip target/release/rigel-server

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home rigel
COPY --from=build /src/target/release/rigel-server /usr/local/bin/rigel-server
USER 10001
EXPOSE 8080
ENV RIGEL_BIND=0.0.0.0:8080
HEALTHCHECK --interval=10s --timeout=4s --start-period=10s --retries=5 \
    CMD ["/usr/local/bin/rigel-server", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/rigel-server"]
