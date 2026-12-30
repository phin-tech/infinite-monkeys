# Infinite Monkeys developer commands. Loads `.env` automatically if present.
set dotenv-load

db := env("MONKEYS_DB_PATH", "monkeys.sqlite")
listen := env("MONKEYS_LISTEN", "127.0.0.1:8088")
public_url := env("MONKEYS_PUBLIC_URL", "http://127.0.0.1:8088")
oidc_issuer := env("MONKEYS_OIDC_ISSUER", "https://auth.lofwyr.net")
oidc_client_id := env("MONKEYS_OIDC_CLIENT_ID", "monkeys")
oidc_secret_file := env("MONKEYS_OIDC_CLIENT_SECRET_FILE", "")

# List available recipes.
default:
    @just --list

# Type-check and build the Svelte 5 Control Room UI into `web/dist/index.html`.
build-web:
    npm --prefix web run check
    npm --prefix web run build

# Run Vite dev server with HMR proxying API calls to `127.0.0.1:8088`.
dev-web:
    npm --prefix web run dev

# Run the Tauri v2 desktop app in development mode.
dev-desktop:
    npm --prefix web run tauri -- dev

# Build the Tauri v2 desktop app bundle.
build-desktop:
    npm --prefix web run tauri -- build

# Format check, clippy, Svelte build, and all unit + integration tests.
check: build-web
    cargo fmt -- --check
    cargo clippy --all-targets -- -D warnings
    cargo test

# Build the standalone `monkeys` binary (with embedded Svelte UI).
build: build-web
    cargo build

# Run locally with no auth (loopback only, SQLite, gh CLI for GitHub; no Postgres, OIDC, or GitHub App).
dev-local:
    env -u MONKEYS_DATABASE_URL -u MONKEYS_OIDC_ISSUER -u MONKEYS_OIDC_CLIENT_ID -u MONKEYS_OIDC_CLIENT_SECRET_FILE -u MONKEYS_GITHUB_APP_ID -u MONKEYS_GITHUB_APP_PRIVATE_KEY_FILE -u MONKEYS_GITHUB_INSTALLATION_ID \
        cargo run -- serve --db {{db}} --listen {{listen}} --no-auth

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
