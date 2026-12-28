# Base images are pinned by digest so a rebuild gets exactly the same bits.
# Dependabot opens a PR when a newer one is out (.github/dependabot.yml).

# The web UI. It's the same for every platform, so it's always built on the machine's own.
FROM --platform=$BUILDPLATFORM node:26-alpine@sha256:5f34ae846dc28d3666d2929d94301a3cf79ca946c36f467525ee869dfb171e33 AS ui
WORKDIR /ui
COPY ui/package.json ui/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci --no-audit --no-fund
COPY ui ./
RUN npm run build

FROM rust:1-alpine@sha256:1906bb6dd3d6de828a5b0707f06fb35c1f1de4e79c3bceb0193df54e7caa6d32 AS build
ARG TARGETARCH
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY --from=ui /ui/dist ./ui/dist
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=hoard-target-$TARGETARCH \
    cargo build --release --locked && cp target/release/hoard /hoard
RUN mkdir /empty

# One static binary, plus the certificates to trust Hugging Face with. No shell, no packages.
FROM scratch
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /hoard /hoard
# Mount points owned by the default user, so the image also works without volumes (for a quick try).
COPY --from=build --chown=1000:1000 /empty /models
COPY --from=build --chown=1000:1000 /empty /config
ENV MODELS_DIR=/models CONFIG_DIR=/config

ARG VERSION=dev
LABEL org.opencontainers.image.title="Hoard" \
      org.opencontainers.image.description="A hand-drawn, self-hosted shelf for your Hugging Face models." \
      org.opencontainers.image.source="https://github.com/Mr-Sunglasses/hoard" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.version=$VERSION

# Never run as root, even without the compose file (which sets your own PUID:PGID).
USER 1000:1000

EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 CMD ["/hoard", "healthcheck"]
CMD ["/hoard"]
