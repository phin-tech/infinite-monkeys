//! Optional durable log storage backends (local filesystem or S3-compatible)
//! layered behind the in-memory `LogHub` so run logs never bloat the database.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub trait LogStore: Send + Sync {
    fn append(
        &self,
        run_id: &str,
        full_lines: &[String],
        new_lines: &[String],
    ) -> Result<(), String>;
    fn read_after(&self, run_id: &str, after_seq: u64) -> Result<(Vec<Value>, u64), String>;
}

/// Sanitize a run ID for safe filenames and S3 object keys.
pub fn sanitize_run_id(run_id: &str) -> String {
    let cleaned: String = run_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

/// Construct a `LogStore` from environment variables if configured.
///
/// Priority:
/// 1. `MONKEYS_LOG_DIR` -> `LocalFileLogStore`
/// 2. `MONKEYS_LOG_S3_BUCKET` -> `S3LogStore`
pub fn from_env() -> Option<Box<dyn LogStore>> {
    if let Ok(dir) = env::var("MONKEYS_LOG_DIR")
        && !dir.trim().is_empty()
    {
        match LocalFileLogStore::new(PathBuf::from(dir.trim())) {
            Ok(store) => {
                eprintln!("[logs] using local file log store: {}", store.dir.display());
                return Some(Box::new(store));
            }
            Err(err) => eprintln!("[logs] failed to init local file log store: {err}"),
        }
    }
    if let Ok(bucket) = env::var("MONKEYS_LOG_S3_BUCKET")
        && !bucket.trim().is_empty()
    {
        match S3LogStore::from_env(bucket.trim().to_string()) {
            Ok(store) => {
                eprintln!("[logs] using S3 log store: bucket={}", store.bucket);
                return Some(Box::new(store));
            }
            Err(err) => eprintln!("[logs] failed to init S3 log store: {err}"),
        }
    }
    None
}

/// Append-only local filesystem log store (`<dir>/<run_id>.log`).
pub struct LocalFileLogStore {
    pub dir: PathBuf,
}

impl LocalFileLogStore {
    pub fn new(dir: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&dir).map_err(|e| format!("create log dir {}: {e}", dir.display()))?;
        Ok(Self { dir })
    }

    fn path_for(&self, run_id: &str) -> PathBuf {
        self.dir.join(format!("{}.log", sanitize_run_id(run_id)))
    }
}

impl LogStore for LocalFileLogStore {
    fn append(
        &self,
        run_id: &str,
        _full_lines: &[String],
        new_lines: &[String],
    ) -> Result<(), String> {
        if new_lines.is_empty() {
            return Ok(());
        }
        let path = self.path_for(run_id);
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("open {}: {e}", path.display()))?;
        for line in new_lines {
            writeln!(file, "{line}").map_err(|e| format!("write {}: {e}", path.display()))?;
        }
        Ok(())
    }

    fn read_after(&self, run_id: &str, after_seq: u64) -> Result<(Vec<Value>, u64), String> {
        let path = self.path_for(run_id);
        if !path.exists() {
            return Ok((Vec::new(), 0));
        }
        let text =
            fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Ok(slice_lines(&text, after_seq))
    }
}

fn slice_lines(text: &str, after_seq: u64) -> (Vec<Value>, u64) {
    let mut items = Vec::new();
    let mut seq = 0u64;
    for line in text.lines() {
        seq += 1;
        if seq > after_seq {
            items.push(json!({ "seq": seq, "text": line }));
        }
    }
    (items, seq)
}

/// S3-compatible object log store using minimal AWS SigV4 (no AWS SDK dependency).
///
/// Works with AWS S3, MinIO, Cloudflare R2, and Backblaze B2.
pub struct S3LogStore {
    pub bucket: String,
    region: String,
    endpoint: String,
    prefix: String,
    access_key: String,
    secret_key: String,
}

impl S3LogStore {
    fn from_env(bucket: String) -> Result<Self, String> {
        let region = env::var("MONKEYS_LOG_S3_REGION")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "us-east-1".to_string());
        let endpoint = env::var("MONKEYS_LOG_S3_ENDPOINT")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("https://s3.{region}.amazonaws.com"));
        let prefix = env::var("MONKEYS_LOG_S3_PREFIX")
            .ok()
            .map(|s| s.trim().trim_start_matches('/').to_string())
            .unwrap_or_else(|| "runs/".to_string());
        let access_key = env::var("MONKEYS_LOG_S3_ACCESS_KEY")
            .or_else(|_| env::var("AWS_ACCESS_KEY_ID"))
            .map_err(|_| "missing MONKEYS_LOG_S3_ACCESS_KEY or AWS_ACCESS_KEY_ID".to_string())?;
        let secret_key = env::var("MONKEYS_LOG_S3_SECRET_KEY")
            .or_else(|_| env::var("AWS_SECRET_ACCESS_KEY"))
            .map_err(|_| {
                "missing MONKEYS_LOG_S3_SECRET_KEY or AWS_SECRET_ACCESS_KEY".to_string()
            })?;
        Ok(Self {
            bucket,
            region,
            endpoint,
            prefix,
            access_key,
            secret_key,
        })
    }

    fn key_and_url(&self, run_id: &str) -> (String, String, String) {
        let key = format!("{}{}.log", self.prefix, sanitize_run_id(run_id));
        let path = format!("/{}/{key}", self.bucket);
        let url = format!("{}{path}", self.endpoint);
        let host = self
            .endpoint
            .strip_prefix("https://")
            .or_else(|| self.endpoint.strip_prefix("http://"))
            .unwrap_or(&self.endpoint)
            .split('/')
            .next()
            .unwrap_or(&self.endpoint)
            .to_string();
        (path, host, url)
    }

    fn sign_headers(
        &self,
        method: &str,
        canonical_uri: &str,
        host: &str,
        payload: &[u8],
    ) -> (String, String, String) {
        let (amz_date, date_stamp) = utc_sigv4_timestamps();
        let payload_hash = hex_encode(&sha256(payload));
        let canonical_headers =
            format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "{method}\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );
        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex_encode(&sha256(canonical_request.as_bytes()))
        );
        let k_date = hmac_sha256(
            format!("AWS4{}", self.secret_key).as_bytes(),
            date_stamp.as_bytes(),
        );
        let k_region = hmac_sha256(&k_date, self.region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"s3");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        let signature = hex_encode(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.access_key
        );
        (amz_date, payload_hash, auth)
    }
}

impl LogStore for S3LogStore {
    fn append(
        &self,
        run_id: &str,
        full_lines: &[String],
        new_lines: &[String],
    ) -> Result<(), String> {
        if new_lines.is_empty() {
            return Ok(());
        }
        let payload = format!("{}\n", full_lines.join("\n"));
        let bytes = payload.as_bytes();
        let (path, host, url) = self.key_and_url(run_id);
        let (amz_date, payload_hash, auth) = self.sign_headers("PUT", &path, &host, bytes);
        let resp = ureq::put(&url)
            .header("x-amz-date", &amz_date)
            .header("x-amz-content-sha256", &payload_hash)
            .header("Authorization", &auth)
            .header("Content-Type", "text/plain; charset=utf-8")
            .send(bytes)
            .map_err(|e| format!("S3 PUT {url} failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("S3 PUT {url} returned HTTP {}", resp.status()));
        }
        Ok(())
    }

    fn read_after(&self, run_id: &str, after_seq: u64) -> Result<(Vec<Value>, u64), String> {
        let (path, host, url) = self.key_and_url(run_id);
        let (amz_date, payload_hash, auth) = self.sign_headers("GET", &path, &host, b"");
        let resp = ureq::get(&url)
            .header("x-amz-date", &amz_date)
            .header("x-amz-content-sha256", &payload_hash)
            .header("Authorization", &auth)
            .config()
            .http_status_as_error(false)
            .build()
            .call()
            .map_err(|e| format!("S3 GET {url} failed: {e}"))?;
        if resp.status().as_u16() == 404 {
            return Ok((Vec::new(), 0));
        }
        if !resp.status().is_success() {
            return Err(format!("S3 GET {url} returned HTTP {}", resp.status()));
        }
        let text = resp
            .into_body()
            .read_to_string()
            .map_err(|e| format!("S3 read body: {e}"))?;
        Ok(slice_lines(&text, after_seq))
    }
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().into()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_pad = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = sha256(key);
        k_pad[..32].copy_from_slice(&hashed);
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_pad[i];
        opad[i] ^= k_pad[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn utc_sigv4_timestamps() -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    let date_stamp = format!("{year:04}{month:02}{day:02}");
    let amz_date = format!("{date_stamp}T{hour:02}{min:02}{sec:02}Z");
    (amz_date, date_stamp)
}

/// Howard Hinnant's Gregorian calendar conversion from Unix days.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn sanitize_strips_path_traversal() {
        assert_eq!(sanitize_run_id("../../etc/passwd"), "etcpasswd");
        assert_eq!(sanitize_run_id("RUN-abc_123"), "RUN-abc_123");
    }

    #[test]
    fn local_file_log_store_appends_and_reads_after_seq() {
        let dir = env::temp_dir().join(format!("imk-log-store-{}", Uuid::new_v4().simple()));
        let store = LocalFileLogStore::new(dir.clone()).unwrap();
        let batch1 = vec!["line one".to_string(), "line two".to_string()];
        store.append("RUN-1", &batch1, &batch1).unwrap();
        let batch2 = vec!["line three".to_string()];
        let all = vec![
            "line one".to_string(),
            "line two".to_string(),
            "line three".to_string(),
        ];
        store.append("RUN-1", &all, &batch2).unwrap();

        let (lines, next_seq) = store.read_after("RUN-1", 0).unwrap();
        assert_eq!(next_seq, 3);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["text"], "line one");

        let (tail, next_seq2) = store.read_after("RUN-1", 2).unwrap();
        assert_eq!(next_seq2, 3);
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0]["text"], "line three");

        let (empty, _) = store.read_after("RUN-1", 3).unwrap();
        assert!(empty.is_empty());
        let (missing, missing_seq) = store.read_after("RUN-missing", 0).unwrap();
        assert!(missing.is_empty());
        assert_eq!(missing_seq, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_vector() {
        let mac = hmac_sha256(&[0x0b; 20], b"Hi There");
        assert_eq!(
            hex_encode(&mac),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }
}
