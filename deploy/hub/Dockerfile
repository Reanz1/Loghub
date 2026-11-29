# Loghub hub image. Build from the repository root:
#   podman build -t docker.io/randomsi/loghub-hub:latest -f deploy/hub/Dockerfile .
#
# Stage 1 builds the web UI, stage 2 embeds it in a static musl binary, the
# runtime is `scratch` (no shell, no packages, nothing but the binary).

FROM docker.io/library/node:24-alpine AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM docker.io/library/rust:1.99-alpine AS build
RUN apk add --no-cache musl-dev gcc
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# The hub embeds web/dist at compile time.
COPY --from=web /web/dist ./web/dist
RUN cargo build --release --locked -p loghub-hub \
      --config 'profile.release.strip=true' \
 && mkdir -p /out/var/lib/loghub \
 && cp target/release/loghub-hub /out/loghub-hub \
 && chown -R 10001:10001 /out/var/lib/loghub \
 && chmod 700 /out/var/lib/loghub

FROM scratch
COPY --from=build /out/ /
USER 10001:10001
VOLUME /var/lib/loghub
EXPOSE 8443
ENTRYPOINT ["/loghub-hub"]
CMD ["--listen", "0.0.0.0:8443", "--data-dir", "/var/lib/loghub"]
