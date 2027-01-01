FROM rust:1.101.0-slim-trixie AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --locked --release --bin spawnpoint

FROM ghcr.io/prefix-dev/pixi:0.87.0 AS pixi
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tini \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -g 60000 controller && useradd -M -u 60000 -g controller controller \
    && mkdir -p /home/agent /etc/spawnpoint /var/lib/spawnpoint
COPY --from=pixi /usr/local/bin/pixi /usr/local/bin/
COPY --from=build /build/target/release/spawnpoint /usr/local/bin/
ENV HOME=/home/agent USER=agent PATH=/home/agent/.pixi/bin:/usr/local/bin:/usr/bin:/bin
EXPOSE 8080
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/spawnpoint"]
