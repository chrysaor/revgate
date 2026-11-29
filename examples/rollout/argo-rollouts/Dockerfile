FROM rust:1.100.0-slim-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY schema ./schema
RUN cargo build --release --locked

FROM debian:trixie-slim
RUN apt-get update && apt-get install --yes --no-install-recommends jq && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/revgate /usr/local/bin/revgate
COPY examples/rollout/judge.sh /usr/local/bin/judge.sh
USER 65532:65532
WORKDIR /tmp
ENTRYPOINT ["/usr/local/bin/judge.sh"]
