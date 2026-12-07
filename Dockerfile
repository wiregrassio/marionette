# syntax=docker/dockerfile:1.7
#
# One build, two images. `core` is scratch plus two static binaries. `kit` is alpine plus the
# same binaries and the userland real work needs (git, iperf3, jq). Neither image can be built
# unless the test stage passes: both copy its stamp.
#
# Jitter's source arrives as a named build context, read-only:
#   docker build --build-context jitter=<path to the jitter repo> ...
# Use scripts/build.sh; it passes every argument this file requires.

ARG RUST_IMAGE=rust:1.99.1-alpine
ARG ALPINE_IMAGE=alpine:3.22

FROM ${RUST_IMAGE} AS toolchain
RUN rustup component add rustfmt clippy

# Jitter, static, from the named context. Only the files the build needs are read.
FROM toolchain AS jitter-build
WORKDIR /jitter
COPY --from=jitter Cargo.toml Cargo.lock ./
COPY --from=jitter crates ./crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/jitter/target,id=jitter-target \
    cargo build --release --locked -p jitter \
    && cp target/release/jitter /jitter.bin

FROM toolchain AS source
WORKDIR /src
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY src ./src
COPY tests ./tests

FROM source AS build
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=marionette-release \
    cargo build --release --locked \
    && cp target/release/marionette /marionette.bin

# What the tests need that a real container has: git and the two binaries' toolchain.
# scripts/test.sh runs this stage against the working tree for a fast loop.
FROM toolchain AS test-env
RUN apk add --no-cache git
COPY --from=jitter-build /jitter.bin /bin/jitter
WORKDIR /src

# The gate: format, lint with warnings denied, then every test, with a mount at /target. The
# tests run the release profile, so the binary they drive is built the way the shipped one is.
FROM test-env AS test
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY src ./src
COPY tests ./tests
COPY deploy ./deploy
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=marionette-test \
    --mount=type=tmpfs,target=/target \
    --mount=type=tmpfs,target=/run/marionette \
    cargo fmt --check \
    && cargo clippy --locked --all-targets -- -D warnings \
    && { MARIONETTE_TEST_FIELD=disposable \
         cargo test --release --locked -- --test-threads=1 > /test.log 2>&1 \
         || { cat /test.log; exit 1; }; } \
    && cat /test.log \
    && grep -E '^test result:' /test.log > /tested

FROM scratch AS core
ARG MARIONETTE_REVISION
ARG JITTER_REVISION
COPY --from=build /marionette.bin /bin/marionette
COPY --from=jitter-build /jitter.bin /bin/jitter
COPY --from=test /tested /etc/marionette/tested
ENV PATH=/bin
LABEL org.opencontainers.image.title="marionette" \
      org.opencontainers.image.revision="${MARIONETTE_REVISION}" \
      io.wiregrass.marionette.flavor="core" \
      io.wiregrass.marionette.jitter-revision="${JITTER_REVISION}"
HEALTHCHECK --interval=10s --timeout=3s --start-period=10s --retries=2 \
    CMD ["/bin/marionette", "health"]
ENTRYPOINT ["/bin/marionette"]
CMD ["init"]

FROM ${ALPINE_IMAGE} AS kit
ARG MARIONETTE_REVISION
ARG JITTER_REVISION
RUN apk add --no-cache git iperf3 jq
COPY --from=build /marionette.bin /bin/marionette
COPY --from=jitter-build /jitter.bin /bin/jitter
COPY --from=test /tested /etc/marionette/tested
LABEL org.opencontainers.image.title="marionette" \
      org.opencontainers.image.revision="${MARIONETTE_REVISION}" \
      io.wiregrass.marionette.flavor="kit" \
      io.wiregrass.marionette.jitter-revision="${JITTER_REVISION}"
HEALTHCHECK --interval=10s --timeout=3s --start-period=10s --retries=2 \
    CMD ["/bin/marionette", "health"]
ENTRYPOINT ["/bin/marionette"]
CMD ["init"]
