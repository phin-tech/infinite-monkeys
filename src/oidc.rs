//! Signing people in through an OpenID Connect provider (Authelia): the authorization code flow with PKCE, and the ID
//! token checked against the provider's keys. The routes that use it, `/login` and `/auth/callback`, are in `main.rs`.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub enum OidcError {
    #[error("could not reach the sign-in provider: {0}")]
    Unreachable(String),
    #[error("the sign-in provider refused the login: {0}")]
    Refused(String),
    #[error("the sign-in provider's answer didn't check out: {0}")]
    Invalid(String),
}

/// The identity a verified ID token names.
#[derive(Debug, Clone, PartialEq)]
pub struct Identity {
    pub username: String,
    pub email: Option<String>,
    pub groups: Vec<String>,
}

/// This server as a client of one provider: where to send people, and how to trade a code for their ID token.
#[derive(Debug, Clone)]
pub struct Client {
    issuer: String,
    client_id: String,
    client_secret: String,
    redirect_uri: String,
    endpoints: Endpoints,
}

#[derive(Debug, Clone, Deserialize)]
struct Endpoints {
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
}

#[derive(Deserialize)]
struct TokenAnswer {
    id_token: String,
}

#[derive(Deserialize)]
struct Keys {
    keys: Vec<Key>,
}

#[derive(Deserialize)]
struct Key {
    kid: Option<String>,
    n: String,
    e: String,
}

#[derive(Deserialize)]
struct Claims {
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    preferred_username: Option<String>,
    sub: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    groups: Vec<String>,
}

impl Client {
    /// Reads the provider's discovery document, so the endpoints are the provider's own, not guessed.
    pub fn discover(
        issuer: &str,
        client_id: &str,
        client_secret: &str,
        redirect_uri: &str,
    ) -> Result<Client, OidcError> {
        let issuer = issuer.trim_end_matches('/').to_string();
        let url = format!("{issuer}/.well-known/openid-configuration");
        let endpoints: Endpoints = read_json(&url)?;
        Ok(Client {
            issuer,
            client_id: client_id.to_string(),
            client_secret: client_secret.to_string(),
            redirect_uri: redirect_uri.to_string(),
            endpoints,
        })
    }

    /// The page the browser is sent to, to sign in. `state` and `nonce` are checked when it comes back.
    pub fn login_url(&self, state: &str, nonce: &str, challenge: &str) -> String {
        let query = [
            ("response_type", "code"),
            ("client_id", self.client_id.as_str()),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("scope", "openid profile email groups"),
            ("state", state),
            ("nonce", nonce),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ]
        .iter()
        .map(|(key, value)| format!("{key}={}", percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&");
        format!("{}?{query}", self.endpoints.authorization_endpoint)
    }

    /// Trades the code the browser came back with for the ID token, proving the PKCE `verifier` that made the challenge.
    pub fn exchange(&self, code: &str, verifier: &str) -> Result<String, OidcError> {
        let basic = STANDARD.encode(format!("{}:{}", self.client_id, self.client_secret));
        let mut response = ureq::post(&self.endpoints.token_endpoint)
            .header("Authorization", &format!("Basic {basic}"))
            .send_form([
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", self.redirect_uri.as_str()),
                ("code_verifier", verifier),
            ])
            .map_err(|error| OidcError::Refused(error.to_string()))?;
        let answer: TokenAnswer = response
            .body_mut()
            .read_json()
            .map_err(|error| OidcError::Invalid(error.to_string()))?;
        Ok(answer.id_token)
    }

    /// Checks an ID token: its signature against the provider's keys, its issuer and audience, its expiry, and that
    /// its nonce is the one this login started with.
    pub fn verify(&self, id_token: &str, expected_nonce: &str) -> Result<Identity, OidcError> {
        let keys: Keys = read_json(&self.endpoints.jwks_uri)?;
        let header =
            decode_header(id_token).map_err(|error| OidcError::Invalid(error.to_string()))?;
        let key = keys
            .keys
            .iter()
            .find(|key| key.kid.is_some() && key.kid == header.kid)
            .ok_or_else(|| {
                OidcError::Invalid("no key of the provider's matches the token".to_string())
            })?;
        let decoding_key = DecodingKey::from_rsa_components(&key.n, &key.e)
            .map_err(|error| OidcError::Invalid(error.to_string()))?;
        verify_with(
            id_token,
            &decoding_key,
            &self.issuer,
            &self.client_id,
            expected_nonce,
        )
    }
}

/// The check itself, against one key, so it can be tested without a provider.
fn verify_with(
    id_token: &str,
    key: &DecodingKey,
    issuer: &str,
    client_id: &str,
    expected_nonce: &str,
) -> Result<Identity, OidcError> {
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[issuer]);
    validation.set_audience(&[client_id]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    let claims = decode::<Claims>(id_token, key, &validation)
        .map_err(|error| OidcError::Invalid(error.to_string()))?
        .claims;
    if claims.nonce.as_deref() != Some(expected_nonce) {
        return Err(OidcError::Invalid(
            "the token's nonce is not this login's".to_string(),
        ));
    }
    Ok(Identity {
        username: claims.preferred_username.unwrap_or(claims.sub),
        email: claims.email,
        groups: claims.groups,
    })
}

/// A new PKCE verifier: 64 random hex characters, within the 43 to 128 RFC 7636 allows.
pub fn new_verifier() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// The S256 challenge for a verifier: its SHA-256, base64url without padding.
pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A `state` or `nonce` for one login: random, and unguessable.
pub fn new_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn read_json<T: for<'de> Deserialize<'de>>(url: &str) -> Result<T, OidcError> {
    let mut response = ureq::get(url)
        .call()
        .map_err(|error| OidcError::Unreachable(format!("{url}: {error}")))?;
    response
        .body_mut()
        .read_json()
        .map_err(|error| OidcError::Invalid(format!("{url}: {error}")))
}

/// RFC 3986 percent-encoding, which leaves only the unreserved characters as they are.
fn percent_encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{EncodingKey, Header, encode};
    use serde_json::json;

    const ISSUER: &str = "https://auth.example.test";
    const CLIENT: &str = "infinite-monkeys";

    /// A throwaway RSA key pair, made by openssl when the tests run, so no private key sits in the repository.
    struct TestKey {
        private_pem: String,
        n: String,
        e: String,
    }

    fn test_key() -> TestKey {
        let dir = std::env::temp_dir().join(format!(
            "infinite-monkeys-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let key_path = dir.join("key.pem");
        let status = std::process::Command::new("openssl")
            .args([
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
                "-out",
            ])
            .arg(&key_path)
            .status()
            .expect("openssl is needed to make a test key");
        assert!(status.success());
        let modulus = std::process::Command::new("openssl")
            .args(["rsa", "-noout", "-modulus", "-in"])
            .arg(&key_path)
            .output()
            .unwrap();
        // openssl prints `Modulus=<hex>`; the JWKS wants the same bytes, base64url-encoded.
        let output = String::from_utf8(modulus.stdout).unwrap();
        let digits = output.trim().trim_start_matches("Modulus=");
        let bytes: Vec<u8> = (0..digits.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).unwrap())
            .collect();
        let private_pem = std::fs::read_to_string(&key_path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        TestKey {
            private_pem,
            n: URL_SAFE_NO_PAD.encode(bytes),
            e: URL_SAFE_NO_PAD.encode([0x01, 0x00, 0x01]),
        }
    }

    fn sign(key: &TestKey, claims: serde_json::Value) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("main".to_string());
        encode(
            &header,
            &claims,
            &EncodingKey::from_rsa_pem(key.private_pem.as_bytes()).unwrap(),
        )
        .unwrap()
    }

    fn valid_claims() -> serde_json::Value {
        json!({
            "iss": ISSUER,
            "aud": CLIENT,
            "sub": "sam-sub",
            "preferred_username": "sam",
            "email": "sam@example.test",
            "groups": ["admins"],
            "nonce": "the-nonce",
            "exp": far_future(),
        })
    }

    fn far_future() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 600
    }

    fn decoding(key: &TestKey) -> DecodingKey {
        DecodingKey::from_rsa_components(&key.n, &key.e).unwrap()
    }

    #[test]
    fn the_pkce_challenge_is_the_one_rfc_7636_gives_for_its_example_verifier() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn a_new_verifier_is_long_enough_for_pkce_and_differs_each_time() {
        let first = new_verifier();
        assert!(first.len() >= 43 && first.len() <= 128);
        assert_ne!(first, new_verifier());
    }

    #[test]
    fn the_login_page_carries_the_state_nonce_and_challenge() {
        let client = Client {
            issuer: ISSUER.to_string(),
            client_id: CLIENT.to_string(),
            client_secret: "secret".to_string(),
            redirect_uri: "https://work.example.test/auth/callback".to_string(),
            endpoints: Endpoints {
                authorization_endpoint: format!("{ISSUER}/api/oidc/authorization"),
                token_endpoint: format!("{ISSUER}/api/oidc/token"),
                jwks_uri: format!("{ISSUER}/jwks.json"),
            },
        };
        let url = client.login_url("state-1", "nonce-1", "chal");
        assert!(url.starts_with(&format!("{ISSUER}/api/oidc/authorization?")));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=state-1"));
        assert!(url.contains("redirect_uri=https%3A%2F%2Fwork.example.test%2Fauth%2Fcallback"));
    }

    #[test]
    fn an_id_token_signed_by_the_provider_names_its_user() {
        let key = test_key();
        let token = sign(&key, valid_claims());
        let identity = verify_with(&token, &decoding(&key), ISSUER, CLIENT, "the-nonce").unwrap();
        assert_eq!(identity.username, "sam");
        assert_eq!(identity.email.as_deref(), Some("sam@example.test"));
        assert_eq!(identity.groups, ["admins"]);
    }

    #[test]
    fn an_id_token_for_another_login_is_refused() {
        let key = test_key();
        let token = sign(&key, valid_claims());
        assert!(verify_with(&token, &decoding(&key), ISSUER, CLIENT, "another-nonce").is_err());
    }

    #[test]
    fn an_id_token_for_another_client_or_issuer_is_refused() {
        let key = test_key();
        let token = sign(&key, valid_claims());
        assert!(verify_with(&token, &decoding(&key), ISSUER, "someone-else", "the-nonce").is_err());
        assert!(
            verify_with(
                &token,
                &decoding(&key),
                "https://evil.example.test",
                CLIENT,
                "the-nonce"
            )
            .is_err()
        );
    }

    #[test]
    fn an_expired_id_token_is_refused() {
        let key = test_key();
        let mut claims = valid_claims();
        claims["exp"] = json!(1_000);
        let token = sign(&key, claims);
        assert!(verify_with(&token, &decoding(&key), ISSUER, CLIENT, "the-nonce").is_err());
    }

    #[test]
    fn an_id_token_signed_by_another_key_is_refused() {
        let signer = test_key();
        let other = test_key();
        let token = sign(&signer, valid_claims());
        assert!(verify_with(&token, &decoding(&other), ISSUER, CLIENT, "the-nonce").is_err());
    }

    #[test]
    fn percent_encoding_keeps_only_unreserved_characters() {
        assert_eq!(percent_encode("a b/c~d"), "a%20b%2Fc~d");
    }
}
