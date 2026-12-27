# One image: the web app, the API and the engine in one static program, without root and without a shell.
# docker build -f deploy/Dockerfile -t emaigrator:dev .

FROM --platform=$BUILDPLATFORM node:24-alpine AS web
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY web .
RUN npm run build

# No cross compiler: each architecture is built on its own kind of machine.
FROM rust:1.100.1-alpine AS build
# Without the variable, rustup downloads what rust-toolchain.toml names for work on the code.
ENV RUSTUP_TOOLCHAIN=1.100.1 SQLX_OFFLINE=true
RUN apk add --no-cache musl-dev && cargo install --locked cargo-auditable --version 0.7.8
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY .sqlx .sqlx
COPY crates crates
COPY --from=web /src/web/dist web/dist
# Cargo compares times only. With a kept "target" it would take over the build of another branch, or an older web app.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=emaigrator-target,target=/src/target,sharing=locked \
    find crates web/dist -exec touch {} + && \
    cargo auditable build --release --locked -p emaigrator && \
    cp target/release/emaigrator /emaigrator

# Only the program. The release puts the tested files of both architectures in the place of this stage.
FROM scratch AS out
ARG TARGETARCH
COPY --from=build /emaigrator /${TARGETARCH}/emaigrator

# No RUN from here on, so nothing has to run on a foreign architecture.
FROM gcr.io/distroless/static-debian13:nonroot
ARG TARGETARCH
COPY LICENSE NOTICE THIRD-PARTY-LICENSES /licenses/
COPY --from=out /${TARGETARCH}/emaigrator /emaigrator
USER 65532:65532
# The default of the program is 127.0.0.1, which nobody outside the container reaches.
ENV EMAIGRATOR_LISTEN=0.0.0.0:8080
EXPOSE 8080
# The command gives up after 3 s, so 5 s are enough for it. A first start with migrations has a minute. After that,
# 30 s without a good answer are more than a short break of the database.
# "health" does not see the option of "serve --config <file>": name a settings file with EMAIGRATOR_CONFIG.
HEALTHCHECK --interval=10s --timeout=5s --start-period=60s --retries=3 CMD ["/emaigrator", "health"]
ENTRYPOINT ["/emaigrator"]
CMD ["serve"]
