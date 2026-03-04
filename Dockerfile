FROM rust:1.93.0-slim-bookworm AS builder
RUN rustup target add x86_64-unknown-linux-musl

# Build the release binary
WORKDIR /opt/weblog-fixer
COPY src ./src
COPY README.md LICENSE Cargo.toml ./

RUN cargo build --release --target x86_64-unknown-linux-musl

FROM scratch
COPY --from=builder /opt/weblog-fixer/target/x86_64-unknown-linux-musl/release/weblog-fixer /weblog-fixer
ENTRYPOINT ["/weblog-fixer"]

# Metadata
LABEL org.opencontainers.image.authors="Luke Campbell <luke@axds.co>"
LABEL org.opencontainers.image.url="https://git.axiom/axiom/weblog-fixer/"
LABEL org.opencontainers.image.source="https://git.axiom/axiom/weblog-fixer/"
LABEL org.opencontainers.image.licenses="MIT"
