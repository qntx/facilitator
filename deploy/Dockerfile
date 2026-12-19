# syntax=docker/dockerfile:1

# Base images are pinned by digest. Checked on 2026-12-19 with docker buildx
# imagetools inspect; docker-library/repo-info tracks the Docker Hub Rust tag history:
# docker.io/library/rust:1.100.1-slim-bookworm index e7e97f5b (created 2026-11-30,
# RUST_VERSION=1.100.1, matching rust-toolchain.toml) is the newest index of the tag
# outside the 7-day cooldown; newer rebuilds are adopted after the cooldown.
# gcr.io/distroless/cc-debian12:nonroot still resolves to the pinned digest
# (glibc 2.36, CA certificates, no shell).
ARG RUST_IMAGE=docker.io/library/rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc
ARG DISTROLESS_IMAGE=gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f

FROM ${RUST_IMAGE} AS builder
ARG TARGETARCH
ARG SOURCE_DATE_EPOCH=0
ENV CARGO_INCREMENTAL=0
ENV SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH}
ENV RUSTFLAGS="--remap-path-prefix=/src=. --remap-path-prefix=/usr/local/cargo/registry=/deps --remap-path-prefix=/usr/local/cargo/git=/git-deps"
WORKDIR /src
COPY . .
RUN --mount=type=cache,id=facilitator-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=facilitator-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=facilitator-target-${TARGETARCH},target=/build/target,sharing=locked \
    set -eu; \
    command -v gcc >/dev/null; \
    cargo build --release --locked -p facilitator --bin facilitator --target-dir /build/target; \
    cp /build/target/release/facilitator /facilitator; \
    install -d -m 0700 -o 65532 -g 65532 /image-var-lib/facilitator

FROM ${DISTROLESS_IMAGE}
ARG IMAGE_CREATED=1970-01-01T00:00:00Z
ARG IMAGE_REVISION=unknown
ARG IMAGE_VERSION=dev
LABEL org.opencontainers.image.title="facilitator" \
      org.opencontainers.image.description="x402 facilitator product binary hosting the r402 engine" \
      org.opencontainers.image.source="https://github.com/qntx/facilitator" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0" \
      org.opencontainers.image.revision="${IMAGE_REVISION}" \
      org.opencontainers.image.created="${IMAGE_CREATED}" \
      org.opencontainers.image.version="${IMAGE_VERSION}"
COPY --from=builder --chown=0:0 --chmod=0555 /facilitator /usr/local/bin/facilitator
COPY --from=builder --chown=65532:65532 --chmod=0700 /image-var-lib/facilitator /var/lib/facilitator
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/facilitator"]
CMD ["serve", "--config", "/etc/facilitator/facilitator.toml"]
ENV FACILITATOR_LISTEN=0.0.0.0:8402 \
    FACILITATOR_METRICS_LISTEN=0.0.0.0:9402
EXPOSE 8402 9402
VOLUME ["/var/lib/facilitator"]
# No HEALTHCHECK: distroless has no shell and the binary has no HTTP client.
# Orchestrators probe GET /healthz for liveness and GET /readyz for readiness.
