FROM rust:1.100.0-slim-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:trixie-slim
COPY --from=build /src/target/release/checkout /usr/local/bin/checkout
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/checkout"]
