use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const ORACLE_RELAY_BASE_URL: &str = "https://140.86.213.90.sslip.io";
pub const RELAY_EXAMPLES_DIR_NAME: &str = "relay_examples";
const ETAG_FILE_NAME: &str = ".etag";
const MANIFEST_FILE_NAME: &str = ".manifest.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExampleManifest {
    pub version: String,
    pub examples: Vec<ExampleManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExampleManifestEntry {
    pub name: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncSummary {
    pub version: String,
    pub updated: Vec<String>,
    pub removed: Vec<String>,
    pub not_modified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubmitResponse {
    pub ok: bool,
    pub id: String,
    pub name: String,
    pub kind: String,
    pub sha256: String,
}

pub fn relay_examples_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(RELAY_EXAMPLES_DIR_NAME)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

pub fn is_safe_ulam_filename(name: &str) -> bool {
    if name.len() < 6 || name.len() > 101 || name.contains("..") || !name.ends_with(".ulam") {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
}

pub fn load_manifest_sha256(data_dir: &Path, name: &str) -> Option<String> {
    let manifest_path = relay_examples_dir(data_dir).join(MANIFEST_FILE_NAME);
    let raw = std::fs::read_to_string(manifest_path).ok()?;
    let manifest: ExampleManifest = serde_json::from_str(&raw).ok()?;
    manifest
        .examples
        .into_iter()
        .find(|entry| entry.name == name)
        .map(|entry| entry.sha256)
}

fn atomic_write_bytes(target_path: &Path, bytes: &[u8]) -> Result<(), String> {
    let file_name = target_path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| "invalid target path".to_string())?;
    let temp_path = target_path.with_file_name(format!(".{file_name}.tmp"));
    std::fs::write(&temp_path, bytes).map_err(|err| format!("write temp failed: {err}"))?;
    std::fs::rename(&temp_path, target_path).map_err(|err| {
        let _ = std::fs::remove_file(&temp_path);
        format!("rename failed: {err}")
    })
}

fn build_http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(20))
        .timeout_write(Duration::from_secs(20))
        .build()
}

pub fn sync_examples(data_dir: &Path, base_url: &str) -> Result<SyncSummary, String> {
    let cache_dir = relay_examples_dir(data_dir);
    std::fs::create_dir_all(&cache_dir)
        .map_err(|err| format!("failed to create relay_examples dir: {err}"))?;

    let etag_path = cache_dir.join(ETAG_FILE_NAME);
    let previous_etag = std::fs::read_to_string(&etag_path)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    let trimmed_base = base_url.trim_end_matches('/');
    let manifest_url = format!("{trimmed_base}/v1/examples");
    let agent = build_http_agent();

    let mut request = agent.get(&manifest_url);
    if let Some(etag) = &previous_etag {
        request = request.set("If-None-Match", &format!("\"{etag}\""));
    }

    let response = match request.call() {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(format!("examples manifest HTTP {status}: {body}"));
        }
        Err(ureq::Error::Transport(transport)) => {
            return Err(format!("examples manifest request failed: {transport}"));
        }
    };

    if response.status() == 304 {
        return Ok(SyncSummary {
            version: previous_etag.unwrap_or_default(),
            updated: Vec::new(),
            removed: Vec::new(),
            not_modified: true,
        });
    }

    let header_etag = response
        .header("ETag")
        .map(|value| value.trim().trim_start_matches("W/").trim_matches('"').to_string());
    let manifest_body = response
        .into_string()
        .map_err(|err| format!("failed to read examples manifest: {err}"))?;
    let manifest: ExampleManifest = serde_json::from_str(&manifest_body)
        .map_err(|err| format!("failed to parse examples manifest: {err}"))?;

    let mut updated = Vec::new();
    let mut active_names = std::collections::BTreeSet::new();

    for entry in &manifest.examples {
        if !is_safe_ulam_filename(&entry.name) {
            continue;
        }
        active_names.insert(entry.name.clone());
        let local_path = cache_dir.join(&entry.name);
        if let Ok(existing_bytes) = std::fs::read(&local_path)
            && sha256_hex(&existing_bytes) == entry.sha256
        {
            continue;
        }

        let file_url = format!("{trimmed_base}/v1/examples/{}", entry.name);
        let file_response = match agent.get(&file_url).call() {
            Ok(resp) => resp,
            Err(ureq::Error::Status(status, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                return Err(format!("example {} HTTP {status}: {body}", entry.name));
            }
            Err(ureq::Error::Transport(transport)) => {
                return Err(format!("example {} fetch failed: {transport}", entry.name));
            }
        };
        let file_bytes = file_response
            .into_string()
            .map_err(|err| format!("failed to read {}: {err}", entry.name))?
            .into_bytes();
        let actual_sha = sha256_hex(&file_bytes);
        if actual_sha != entry.sha256 {
            return Err(format!(
                "sha256 mismatch for {}: expected {}, got {}",
                entry.name, entry.sha256, actual_sha
            ));
        }
        atomic_write_bytes(&local_path, &file_bytes)?;
        updated.push(entry.name.clone());
    }

    let mut removed = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&cache_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if is_safe_ulam_filename(file_name) && !active_names.contains(file_name) {
                if std::fs::remove_file(&path).is_ok() {
                    removed.push(file_name.to_string());
                }
            }
        }
    }

    let saved_manifest = serde_json::to_vec(&manifest)
        .map_err(|err| format!("failed to serialize manifest: {err}"))?;
    atomic_write_bytes(&cache_dir.join(MANIFEST_FILE_NAME), &saved_manifest)?;

    let etag_to_save = header_etag
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| manifest.version.clone());
    if !etag_to_save.is_empty() {
        atomic_write_bytes(&etag_path, etag_to_save.as_bytes())?;
    }

    Ok(SyncSummary {
        version: manifest.version,
        updated,
        removed,
        not_modified: false,
    })
}

pub fn submit_example(
    base_url: &str,
    name: &str,
    source: &str,
    base_sha256: Option<&str>,
    note: Option<&str>,
) -> Result<SubmitResponse, String> {
    if !is_safe_ulam_filename(name) {
        return Err(format!("invalid filename: {name}"));
    }
    if source.trim().is_empty() {
        return Err("source is empty".to_string());
    }

    let trimmed_base = base_url.trim_end_matches('/');
    let submit_url = format!("{trimmed_base}/v1/examples/submit");
    let mut payload = serde_json::json!({
        "name": name,
        "source": source,
    });
    if let Some(base_sha) = base_sha256
        && !base_sha.is_empty()
    {
        payload["base_sha256"] = serde_json::Value::String(base_sha.to_string());
    }
    if let Some(note_text) = note
        && !note_text.trim().is_empty()
    {
        payload["note"] = serde_json::Value::String(note_text.to_string());
    }

    let agent = build_http_agent();
    let response = match agent
        .post(&submit_url)
        .set("Content-Type", "application/json")
        .send_json(&payload)
    {
        Ok(resp) => resp,
        Err(ureq::Error::Status(status, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            return Err(format!("submit HTTP {status}: {body}"));
        }
        Err(ureq::Error::Transport(transport)) => {
            return Err(format!("submit request failed: {transport}"));
        }
    };

    let parsed: SubmitResponse = response
        .into_json()
        .map_err(|err| format!("invalid submit response: {err}"))?;
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_safe_ulam_filenames() {
        assert!(is_safe_ulam_filename("dna.ulam"));
        assert!(is_safe_ulam_filename("my_model-2.v1.ulam"));
        assert!(!is_safe_ulam_filename(""));
        assert!(!is_safe_ulam_filename(".ulam"));
        assert!(!is_safe_ulam_filename("../secret.ulam"));
        assert!(!is_safe_ulam_filename("sub/model.ulam"));
        assert!(!is_safe_ulam_filename("model.txt"));
        assert!(!is_safe_ulam_filename("a..b.ulam"));
    }

    #[test]
    fn computes_expected_sha256_hex() {
        assert_eq!(
            sha256_hex(b"hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn load_manifest_sha256_finds_entry() {
        let temp_dir = std::env::temp_dir().join(format!(
            "ullama_relay_examples_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let cache_dir = relay_examples_dir(&temp_dir);
        std::fs::create_dir_all(&cache_dir).unwrap();
        let manifest = ExampleManifest {
            version: "abc".to_string(),
            examples: vec![ExampleManifestEntry {
                name: "dna.ulam".to_string(),
                sha256: "0".repeat(64),
                size: 42,
            }],
        };
        std::fs::write(
            cache_dir.join(MANIFEST_FILE_NAME),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        assert_eq!(
            load_manifest_sha256(&temp_dir, "dna.ulam"),
            Some("0".repeat(64))
        );
        assert_eq!(load_manifest_sha256(&temp_dir, "missing.ulam"), None);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
