# Loghub collector image. Build from the repository root:
#   podman build -t docker.io/randomsi/loghub-collector:latest -f deploy/collector/Dockerfile .
#
# Build stage: Alpine's musl toolchain yields a fully static binary.
# Runtime stage: `scratch`. The binary is static and needs no libc, shell or CA
# bundle (the hub link is pinned by fingerprint), and `scratch` needs no extra
# registry, so the image rebuilds offline once the Rust base is cached.

FROM docker.io/library/rust:1.99-alpine AS build
RUN apk add --no-cache musl-dev gcc
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p loghub-collector \
      --config 'profile.release.strip=true' \
 && mkdir -p /out/var/lib/loghub-collector \
 && cp target/release/loghub-collector /out/loghub-collector \
 && chown -R 10001:10001 /out/var/lib/loghub-collector

FROM scratch
COPY --from=build /out/ /
ENV LOGHUB_STATE_DIR=/var/lib/loghub-collector
# Numeric user: scratch has no /etc/passwd. Docker socket access comes from
# `group_add` (see deploy/collector/compose.yaml).
USER 10001:10001
VOLUME /var/lib/loghub-collector
ENTRYPOINT ["/loghub-collector"]
CMD ["run"]
