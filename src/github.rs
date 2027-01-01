//! GitHub authentication helpers supporting GitHub App installation tokens and personal access token fallback.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::{Deserialize, Serialize};

const GITHUB_API_BASE: &str = "https://api.github.com";
const GITHUB_ACCEPT: &str = "application/vnd.github+json";
const GITHUB_API_VERSION: &str = "2022-11-28";
const USER_AGENT: &str = "infinite-monkeys";

#[derive(Debug, Serialize)]
struct AppJwtClaims<'a> {
    iat: i64,
    exp: i64,
    iss: &'a str,
}

#[derive(Debug, Deserialize)]
struct InstallationResponse {
    id: u64,
}

#[derive(Debug, Deserialize)]
struct AccessTokenResponse {
    token: String,
}

/// Returns a GitHub bearer token for `owner`/`repo`:
/// 1. GitHub App installation token when `MONKEYS_GITHUB_APP_ID` and
///    `MONKEYS_GITHUB_APP_PRIVATE_KEY_FILE` are set (using `MONKEYS_GITHUB_INSTALLATION_ID`
///    if provided, or discovering the repo's installation via the GitHub API).
/// 2. `MONKEYS_GITHUB_TOKEN` personal access token fallback.
/// 3. `gh auth token` by default (unless `MONKEYS_GITHUB_CLI` is `0`/`false`/`no`).
///    When `MONKEYS_GITHUB_CLI` is unset, a missing or unauthenticated `gh` falls back to `Ok(None)`.
/// 4. `Ok(None)` when no authentication mode is available.
pub fn token_for_repo(owner: &str, repo: &str) -> Result<Option<String>, String> {
    let app_id = env_var("MONKEYS_GITHUB_APP_ID");
    let key_file = env_var("MONKEYS_GITHUB_APP_PRIVATE_KEY_FILE");

    match (app_id, key_file) {
        (Some(app_id), Some(key_file)) => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|error| format!("system clock error while minting GitHub App JWT: {error}"))?
                .as_secs() as i64;
            let app_jwt = app_jwt_from_file(&app_id, Path::new(&key_file), now)?;
            let installation_id = match env_var("MONKEYS_GITHUB_INSTALLATION_ID") {
                Some(raw) => parse_installation_id(&raw)?,
                None => fetch_installation_id(owner, repo, &app_jwt)?,
            };
            let token = exchange_installation_token(installation_id, &app_jwt)?;
            Ok(Some(token))
        }
        (Some(_), None) | (None, Some(_)) => Err(
            "Both MONKEYS_GITHUB_APP_ID and MONKEYS_GITHUB_APP_PRIVATE_KEY_FILE must be set for GitHub App authentication."
                .to_string(),
        ),
        (None, None) => {
            if let Some(token) = env_var("MONKEYS_GITHUB_TOKEN") {
                return Ok(Some(token));
            }
            match gh_cli_mode() {
                GhCliMode::Disabled => Ok(None),
                GhCliMode::Explicit => gh_cli_token().map(Some),
                GhCliMode::Default => Ok(gh_cli_token().ok()),
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GhCliMode {
    Default,
    Explicit,
    Disabled,
}

fn gh_cli_mode() -> GhCliMode {
    match env_var("MONKEYS_GITHUB_CLI")
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        Some("0" | "false" | "no") => GhCliMode::Disabled,
        Some("1" | "true" | "yes") => GhCliMode::Explicit,
        _ => GhCliMode::Default,
    }
}

fn resolve_gh_binary() -> std::path::PathBuf {
    for candidate in ["/opt/homebrew/bin/gh", "/usr/local/bin/gh"] {
        let p = std::path::Path::new(candidate);
        if p.is_file() {
            return p.to_path_buf();
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let local = std::path::PathBuf::from(home).join(".local/bin/gh");
        if local.is_file() {
            return local;
        }
    }
    std::path::PathBuf::from("gh")
}

fn gh_cli_token() -> Result<String, String> {
    let gh_bin = resolve_gh_binary();
    let output = std::process::Command::new(&gh_bin)
        .args(["auth", "token"])
        .output()
        .map_err(|error| format!("failed to run `{} auth token`: {error}", gh_bin.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("`gh auth token` failed: {}", stderr.trim()));
    }
    let token = String::from_utf8(output.stdout)
        .map_err(|error| format!("`gh auth token` returned non-UTF-8 output: {error}"))?;
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err("`gh auth token` returned an empty token.".to_string());
    }
    Ok(trimmed.to_string())
}

/// Mints an RS256 GitHub App JWT (`iat = now - 60`, `exp = now + 540`, `iss = app_id`).
pub fn mint_app_jwt(app_id: &str, pem: &[u8], now: i64) -> Result<String, String> {
    let app_id = app_id.trim();
    if app_id.is_empty() {
        return Err("MONKEYS_GITHUB_APP_ID must not be empty.".to_string());
    }
    let encoding_key = EncodingKey::from_rsa_pem(pem)
        .map_err(|error| format!("invalid GitHub App RSA private key PEM: {error}"))?;
    let claims = AppJwtClaims {
        iat: now - 60,
        exp: now + 540,
        iss: app_id,
    };
    encode(&Header::new(Algorithm::RS256), &claims, &encoding_key)
        .map_err(|error| format!("failed to sign GitHub App JWT: {error}"))
}

fn app_jwt_from_file(app_id: &str, key_file: &Path, now: i64) -> Result<String, String> {
    let pem = std::fs::read(key_file).map_err(|error| {
        format!(
            "failed to read GitHub App private key file {}: {error}",
            key_file.display()
        )
    })?;
    mint_app_jwt(app_id, &pem, now)
}

fn parse_installation_id(raw: &str) -> Result<u64, String> {
    let id = raw.trim().parse::<u64>().map_err(|_| {
        format!("MONKEYS_GITHUB_INSTALLATION_ID must be a positive integer, got `{raw}`.")
    })?;
    if id == 0 {
        return Err("MONKEYS_GITHUB_INSTALLATION_ID must be greater than zero.".to_string());
    }
    Ok(id)
}

fn fetch_installation_id(owner: &str, repo: &str, app_jwt: &str) -> Result<u64, String> {
    let url = format!("{GITHUB_API_BASE}/repos/{owner}/{repo}/installation");
    let mut response = ureq::get(&url)
        .header("Authorization", &format!("Bearer {app_jwt}"))
        .header("Accept", GITHUB_ACCEPT)
        .header("User-Agent", USER_AGENT)
        .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
        .call()
        .map_err(|error| {
            format!("failed to discover GitHub App installation for {owner}/{repo}: {error}")
        })?;
    let installation: InstallationResponse = response
        .body_mut()
        .read_json()
        .map_err(|error| format!("invalid GitHub App installation response: {error}"))?;
    Ok(installation.id)
}

fn exchange_installation_token(installation_id: u64, app_jwt: &str) -> Result<String, String> {
    let url = format!("{GITHUB_API_BASE}/app/installations/{installation_id}/access_tokens");
    let mut response = ureq::post(&url)
        .header("Authorization", &format!("Bearer {app_jwt}"))
        .header("Accept", GITHUB_ACCEPT)
        .header("User-Agent", USER_AGENT)
        .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
        .send_json(serde_json::json!({}))
        .map_err(|error| {
            format!(
                "failed to mint GitHub App installation token for installation {installation_id}: {error}"
            )
        })?;
    let body: AccessTokenResponse = response
        .body_mut()
        .read_json()
        .map_err(|error| format!("invalid GitHub App access token response: {error}"))?;
    if body.token.trim().is_empty() {
        return Err("GitHub App access token response contained an empty token.".to_string());
    }
    Ok(body.token)
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{DecodingKey, Validation, decode, decode_header};

    #[derive(Debug, Deserialize)]
    struct DecodedClaims {
        iat: i64,
        exp: i64,
        iss: String,
    }

    fn test_rsa_keypair() -> (Vec<u8>, Vec<u8>) {
        let dir = std::env::temp_dir().join(format!("imk-github-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let private_path = dir.join("app.pem");
        let public_path = dir.join("app.pub.pem");

        let gen_status = std::process::Command::new("openssl")
            .args([
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
                "-out",
            ])
            .arg(&private_path)
            .status()
            .expect("openssl is needed to make a test key");
        assert!(gen_status.success());

        let pub_status = std::process::Command::new("openssl")
            .args(["rsa", "-pubout", "-in"])
            .arg(&private_path)
            .arg("-out")
            .arg(&public_path)
            .status()
            .expect("openssl is needed to export the test public key");
        assert!(pub_status.success());

        let private_pem = std::fs::read(&private_path).unwrap();
        let public_pem = std::fs::read(&public_path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        (private_pem, public_pem)
    }

    #[test]
    fn mint_app_jwt_signs_rs256_token_with_expected_claims() {
        let (private_pem, public_pem) = test_rsa_keypair();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;

        let token = mint_app_jwt("123456", &private_pem, now).unwrap();
        let header = decode_header(&token).unwrap();
        assert_eq!(header.alg, Algorithm::RS256);

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_required_spec_claims(&["exp", "iat", "iss"]);
        let decoded = decode::<DecodedClaims>(
            &token,
            &DecodingKey::from_rsa_pem(&public_pem).unwrap(),
            &validation,
        )
        .unwrap();

        assert_eq!(decoded.claims.iss, "123456");
        assert_eq!(decoded.claims.iat, now - 60);
        assert_eq!(decoded.claims.exp, now + 540);
    }

    #[test]
    fn mint_app_jwt_rejects_empty_app_id_and_invalid_pem() {
        let (private_pem, _) = test_rsa_keypair();
        assert!(mint_app_jwt("   ", &private_pem, 1_700_000_000).is_err());
        assert!(mint_app_jwt("123456", b"not a valid pem", 1_700_000_000).is_err());
        assert!(mint_app_jwt("123456", b"", 1_700_000_000).is_err());
    }

    #[test]
    fn app_jwt_from_file_reports_missing_private_key_file() {
        let missing =
            std::env::temp_dir().join(format!("imk-missing-{}.pem", uuid::Uuid::new_v4()));
        let error = app_jwt_from_file("123456", &missing, 1_700_000_000).unwrap_err();
        assert!(error.contains("failed to read GitHub App private key file"));
    }

    #[test]
    fn parse_installation_id_accepts_positive_integers_only() {
        assert_eq!(parse_installation_id("42"), Ok(42));
        assert_eq!(parse_installation_id(" 987654 "), Ok(987654));
        assert!(parse_installation_id("0").is_err());
        assert!(parse_installation_id("abc").is_err());
        assert!(parse_installation_id("-1").is_err());
    }
}
