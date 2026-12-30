# Both images are pinned by digest. Update the tag and digest together.
FROM rust:1.100.1-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src src
# Cargo refuses the manifest if the targets it names are missing.
COPY benches benches
COPY examples examples
RUN cargo build --release --locked --bin ferrumdb \
    && strip target/release/ferrumdb \
    && mkdir /data

# glibc and little else: no shell and no package manager. UID and GID are 65532.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
COPY --from=build /build/target/release/ferrumdb /usr/local/bin/ferrumdb
# A new named volume copies this directory's owner, so the server can write to it.
COPY --from=build --chown=65532:65532 /data /data
USER 65532:65532
# Relative journal and snapshot paths land here.
WORKDIR /data
VOLUME ["/data"]
EXPOSE 6380
# Exec form makes the server process 1, so it receives SIGTERM directly.
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=10s --timeout=3s --start-period=30s --retries=3 \
    CMD ["/usr/local/bin/ferrumdb", "--health-check", "127.0.0.1:6380"]
ENTRYPOINT ["/usr/local/bin/ferrumdb", "--bind", "0.0.0.0", "--port", "6380"]
