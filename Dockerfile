# syntax=docker/dockerfile:1.29.0@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183

# Images pinned by multi-arch index digest; Renovate keeps the digests (and the syntax
# directive) up to date.
#
#   build    the binary, with the dependencies in a layer of their own
#   runtime  distroless: glibc, CA certificates, a non-root user and the binary
#
#   docker build --build-arg REVISION=$(git rev-parse HEAD) -t ripstack .

# The dependencies are built in a layer of their own (cargo-chef), which the CI's layer
# cache keeps until Cargo.lock or the manifest changes. Cache mounts would not survive
# between CI runs.
FROM rust:1.100.1-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819 AS chef
RUN cargo install cargo-chef@0.1.78 --locked
WORKDIR /src

# The recipe: the manifest and lock file only, so source changes keep the next layer.
FROM chef AS planner
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
COPY --from=planner /src/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY migrations ./migrations
# The commit being built (CI passes github.sha), compiled in: `ripstack --version` shows it.
ARG REVISION=unknown
RUN RIPSTACK_REVISION="$REVISION" cargo build --release --locked \
 && cp target/release/ripstack /ripstack

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:29ee70762214fe8190cea04ef1c0a84a8365879e047ce8f911ae5a5ab2355fa2
ARG REVISION=unknown

LABEL org.opencontainers.image.title="ripstack" \
      org.opencontainers.image.description="A caching, drop-in replacement for the ipstack API" \
      org.opencontainers.image.source="https://github.com/Fjordmail/ripstack" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.revision="${REVISION}"

COPY --from=build --chmod=0755 /ripstack /usr/local/bin/ripstack

ENV LOG_FORMAT=json
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/ripstack"]
CMD ["serve"]
