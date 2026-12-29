# Infinite Monkeys: one static-ish binary on a slim base, running as a non-root user, with its SQLite file on /data.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 monkeys \
 && mkdir /data && chown 10001:10001 /data
COPY --from=build /src/target/release/monkeys /usr/local/bin/monkeys
USER 10001
EXPOSE 8080
ENTRYPOINT ["monkeys"]
CMD ["serve", "--db", "/data/work.sqlite", "--listen", "0.0.0.0:8080"]
