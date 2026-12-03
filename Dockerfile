# The indexer, the audit tool and the feed's first consumer, in one image. Build from the repository root:
#   docker build -t shred-indexer .
# The entry point is the indexer and the default command is `serve`: configured by environment variables
# (docs/operations.md section 2), it resumes from /data, imports the chain's state into an empty /data and
# parks after a stop on a cause. The audit tool (bootstrap, shadow) is run with --entrypoint risex-audit, and the
# feed consumer with --entrypoint feed-watch.

FROM rust:1.96-bookworm AS build
# clang and cmake: native dependencies of the build (the allocator and the compression library).
RUN apt-get update \
    && apt-get install -y --no-install-recommends clang libclang-dev cmake \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p risex-indexer -p risex-audit -p risex-watch
# The release profile keeps line tables for CPU profiles (415 MB a binary); the image does not need them.
# `--build-arg STRIP=0` keeps them for a profile taken in the container.
ARG STRIP=1
RUN if [ "$STRIP" = 1 ]; then strip target/release/shred-indexer target/release/risex-audit target/release/feed-watch; fi

FROM debian:bookworm-slim
# ca-certificates: the endpoints are https and wss. bash: the compose health check reads /healthz with it.
# The uid 10001 is also written in deploy/compose.yaml (the feed volume's `uid=`) and in the chart's statefulset.yaml
# (`runAsUser`, `runAsGroup`, `fsGroup`): change them together.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home-dir /data indexer \
    && mkdir /data && chown indexer /data
COPY --from=build /src/target/release/shred-indexer /src/target/release/risex-audit /src/target/release/feed-watch /usr/local/bin/
WORKDIR /app
COPY config ./config
COPY audit/roots.toml ./audit/roots.toml
COPY audit/layout ./audit/layout
USER indexer
VOLUME /data
# 9090: /livez, /healthz and /metrics. 8080: the account history service, when API__LISTEN is set.
EXPOSE 9090 8080
ENTRYPOINT ["shred-indexer"]
CMD ["serve"]
