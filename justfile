# Infinite Monkeys developer commands. Loads `.env` automatically if present.
set dotenv-load

db := env("MONKEYS_DB_PATH", "monkeys.sqlite")
listen := env("MONKEYS_LISTEN", "127.0.0.1:8088")
public_url := env("MONKEYS_PUBLIC_URL", "http://127.0.0.1:8088")
oidc_issuer := env("MONKEYS_OIDC_ISSUER", "https://auth.house.48farragut.com")
oidc_client_id := env("MONKEYS_OIDC_CLIENT_ID", "infinite-monkeys")
oidc_secret_file := env("MONKEYS_OIDC_CLIENT_SECRET_FILE", "")

# List available recipes.
default:
    @just --list

# Format check, clippy, and all unit + integration tests.
check:
    cargo fmt -- --check
    cargo clippy --all-targets -- -D warnings
    cargo test

# Build the standalone `monkeys` binary.
build:
    cargo build

# Run locally without OIDC (uses SQLite unless MONKEYS_DATABASE_URL is set).
dev:
    cargo run -- serve --db {{db}} --listen {{listen}}

# Run locally with Authelia OIDC sign-in (set MONKEYS_OIDC_CLIENT_SECRET_FILE in .env or env).
dev-authelia:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "{{oidc_secret_file}}" ]; then
        echo "Set MONKEYS_OIDC_CLIENT_SECRET_FILE (in .env or your shell) to your Authelia OIDC client secret file." >&2
        exit 1
    fi
    exec cargo run -- serve \
        --db "{{db}}" \
        --listen "{{listen}}" \
        --public-url "{{public_url}}" \
        --oidc-issuer "{{oidc_issuer}}" \
        --oidc-client-id "{{oidc_client_id}}" \
        --oidc-client-secret-file "{{oidc_secret_file}}"

# Create a new agent bearer token (`imk_...`).
agent-add name:
    cargo run -- agent add {{name}} --db {{db}}

# Revoke an agent's bearer token.
agent-revoke name:
    cargo run -- agent revoke {{name}} --db {{db}}
