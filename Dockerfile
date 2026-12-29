# Infinite Monkeys: Svelte 5 Control Room built into a single HTML file, embedded in one Rust binary on a slim base.
FROM node:22-slim AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY --from=web /web/dist/index.html ./web/dist/index.html
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 monkeys \
 && mkdir /data && chown 10001:10001 /data
COPY --from=build /src/target/release/monkeys /usr/local/bin/monkeys
USER 10001
EXPOSE 8080
ENTRYPOINT ["monkeys"]
CMD ["serve", "--db", "/data/work.sqlite", "--listen", "0.0.0.0:8080"]
