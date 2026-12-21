//! Configuration: one TOML file (path in `DARKROOM_CONFIG`) plus environment overrides.
//!
//! Any key can be overridden with an environment variable `DARKROOM__SECTION__KEY`
//! (double underscores separate levels, names are lowercased). The value is parsed
//! as a TOML value when possible (`42`, `true`, `["a/","b/"]`), else used as a string.
//! Example: `DARKROOM__STORAGE__BUCKET=media`.
//!
//! Secrets never live in the file: the auth secret and storage credentials come
//! from environment variables only.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use serde::Deserialize;

use crate::profile::{Profile, default_profiles};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub auth: AuthConfig,
    pub storage: StorageConfig,
    #[serde(default)]
    pub paths: PathsConfig,
    #[serde(default)]
    pub limits: LimitsConfig,
    #[serde(default)]
    pub tools: ToolsConfig,
    /// Parent directory for per-job scratch directories. Must be writable (`/tmp` on a
    /// read-only root filesystem).
    #[serde(default = "default_scratch_dir")]
    pub scratch_dir: PathBuf,
    /// Profiles from the file. They replace built-in profiles of the same name;
    /// built-in profiles with other names stay available.
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServerConfig {
    pub listen: SocketAddr,
    /// Jobs allowed to run at once. Extra requests get `503 busy`.
    pub max_concurrent_jobs: usize,
    /// How long a shutdown waits for running jobs to finish.
    pub shutdown_grace_s: u64,
    /// Maximum size of a request body (the JSON job request).
    pub max_body_bytes: usize,
    /// How long a client may take to send the request body. A slow or stalled
    /// client is answered `400 invalid_request` instead of holding the connection.
    pub body_timeout_s: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:8080".parse().unwrap(),
            max_concurrent_jobs: 1,
            shutdown_grace_s: 300,
            max_body_bytes: 64 * 1024,
            body_timeout_s: 30,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// No check: only behind private networking (e.g. a container behind a Durable Object).
    #[default]
    None,
    /// `Authorization: Bearer <secret>`.
    Bearer,
    /// `X-Darkroom-Timestamp` + `X-Darkroom-Signature: v1=<hex hmac-sha256>`.
    Hmac,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AuthConfig {
    pub mode: AuthMode,
    /// Name of the environment variable holding the bearer token or HMAC secret.
    pub secret_env: String,
    /// Allowed clock difference for HMAC timestamps.
    pub hmac_tolerance_s: u64,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            mode: AuthMode::None,
            secret_env: "DARKROOM_AUTH_SECRET".into(),
            hmac_tolerance_s: 300,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageBackend {
    /// Any S3-compatible service. Credentials come from the standard
    /// `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` environment variables.
    S3,
    /// A local directory, for tests and development.
    Filesystem,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    pub backend: StorageBackend,
    /// S3: bucket name.
    #[serde(default)]
    pub bucket: Option<String>,
    /// S3: endpoint URL, e.g. an R2, B2 or Garage endpoint. Empty means AWS.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// S3: region (`auto` for R2).
    #[serde(default)]
    pub region: Option<String>,
    /// S3: use virtual-hosted-style URLs instead of path-style.
    #[serde(default)]
    pub virtual_hosted_style: bool,
    /// S3: allow plain HTTP endpoints (local Garage only).
    #[serde(default)]
    pub allow_http: bool,
    /// Filesystem: root directory.
    #[serde(default)]
    pub root: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PathsConfig {
    /// Source keys must start with one of these prefixes.
    pub source_prefixes: Vec<String>,
    /// Output prefixes must start with one of these prefixes.
    pub output_prefixes: Vec<String>,
}

impl Default for PathsConfig {
    fn default() -> Self {
        Self {
            source_prefixes: vec!["originals/".into()],
            output_prefixes: vec!["derived/".into()],
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LimitsConfig {
    pub max_input_bytes: u64,
    /// Decompression-bomb guard, checked from the header before decoding.
    pub max_megapixels: f64,
    pub max_video_duration_s: f64,
    /// Wall-clock limit for a whole job (download to upload).
    pub job_timeout_s: u64,
    /// Data-segment limit (RLIMIT_DATA) for each decoder/encoder process.
    pub process_memory_bytes: u64,
    /// CPU-time limit (RLIMIT_CPU) for each decoder/encoder process.
    pub process_cpu_s: u64,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_input_bytes: 2 * 1024 * 1024 * 1024,
            max_megapixels: 120.0,
            max_video_duration_s: 600.0,
            job_timeout_s: 900,
            process_memory_bytes: 3 * 1024 * 1024 * 1024,
            process_cpu_s: 1800,
        }
    }
}

/// Programs darkroom runs. Bare names are looked up in `PATH`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ToolsConfig {
    pub vips: PathBuf,
    pub vipsheader: PathBuf,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub exiftool: PathBuf,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            vips: "vips".into(),
            vipsheader: "vipsheader".into(),
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            exiftool: "exiftool".into(),
        }
    }
}

fn default_scratch_dir() -> PathBuf {
    std::env::temp_dir().join("darkroom")
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config file {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid config: {0}")]
    Parse(String),
    #[error("invalid config: {0}")]
    Invalid(String),
}

impl Config {
    /// Load from `DARKROOM_CONFIG` (if set) and the process environment.
    pub fn load() -> Result<Self, ConfigError> {
        let text = match std::env::var_os("DARKROOM_CONFIG") {
            Some(path) => {
                let path = PathBuf::from(path);
                std::fs::read_to_string(&path)
                    .map_err(|source| ConfigError::Read { path, source })?
            }
            None => String::new(),
        };
        Self::from_toml_and_env(&text, std::env::vars())
    }

    pub fn from_toml_and_env(
        text: &str,
        env: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, ConfigError> {
        let mut value: toml::Table =
            toml::from_str(text).map_err(|e| ConfigError::Parse(e.to_string()))?;
        for (name, raw) in env {
            let Some(rest) = name.strip_prefix("DARKROOM__") else {
                continue;
            };
            let path: Vec<String> = rest.split("__").map(|s| s.to_ascii_lowercase()).collect();
            if path.iter().any(|p| p.is_empty()) {
                return Err(ConfigError::Invalid(format!(
                    "bad override variable {name}"
                )));
            }
            set_path(&mut value, &path, parse_env_value(&raw));
        }
        let mut config: Config = toml::Value::Table(value)
            .try_into()
            .map_err(|e: toml::de::Error| ConfigError::Parse(e.to_string()))?;
        let mut profiles = default_profiles();
        profiles.append(&mut config.profiles);
        config.profiles = profiles;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError::Invalid(m));
        if self.server.max_concurrent_jobs == 0 {
            return bad("server.max_concurrent_jobs must be at least 1".into());
        }
        if self.server.body_timeout_s == 0 {
            return bad("server.body_timeout_s must be at least 1".into());
        }
        match self.storage.backend {
            StorageBackend::S3 if self.storage.bucket.as_deref().unwrap_or("").is_empty() => {
                return bad("storage.bucket is required for the s3 backend".into());
            }
            StorageBackend::Filesystem if self.storage.root.is_none() => {
                return bad("storage.root is required for the filesystem backend".into());
            }
            _ => {}
        }
        for (what, prefixes) in [
            ("paths.source_prefixes", &self.paths.source_prefixes),
            ("paths.output_prefixes", &self.paths.output_prefixes),
        ] {
            if prefixes.is_empty() {
                return bad(format!("{what} must list at least one prefix"));
            }
            for p in prefixes {
                if !p.ends_with('/') || p.starts_with('/') || p.split('/').any(|s| s == "..") {
                    return bad(format!(
                        "{what}: {p:?} must end with '/', not start with '/', and not contain '..'"
                    ));
                }
            }
        }
        if self.auth.mode != AuthMode::None {
            match std::env::var(&self.auth.secret_env) {
                Ok(s) if s.len() >= 16 => {}
                _ => {
                    return bad(format!(
                        "auth mode needs a secret of at least 16 bytes in ${}",
                        self.auth.secret_env
                    ));
                }
            }
        }
        for (name, profile) in &self.profiles {
            profile
                .validate()
                .map_err(|e| ConfigError::Invalid(format!("profile {name}: {e}")))?;
        }
        Ok(())
    }
}

fn parse_env_value(raw: &str) -> toml::Value {
    // Parse as the right-hand side of a TOML assignment; fall back to a plain string.
    toml::from_str::<toml::Table>(&format!("v = {raw}"))
        .ok()
        .and_then(|mut t| t.remove("v"))
        .unwrap_or_else(|| toml::Value::String(raw.to_string()))
}

fn set_path(table: &mut toml::Table, path: &[String], value: toml::Value) {
    let (last, parents) = path.split_last().expect("non-empty path");
    let mut current = table;
    for key in parents {
        let entry = current
            .entry(key.clone())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if !entry.is_table() {
            *entry = toml::Value::Table(toml::Table::new());
        }
        current = entry.as_table_mut().expect("just made a table");
    }
    current.insert(last.clone(), value);
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
        [storage]
        backend = "filesystem"
        root = "/tmp/store"
    "#;

    #[test]
    fn minimal_config_has_default_profiles() {
        let c = Config::from_toml_and_env(MINIMAL, []).unwrap();
        assert!(c.profiles.contains_key("web-photo"));
        assert!(c.profiles.contains_key("web-video"));
        assert_eq!(c.server.max_concurrent_jobs, 1);
        assert_eq!(c.auth.mode, AuthMode::None);
    }

    #[test]
    fn env_overrides_nested_keys_and_types() {
        let env = [
            (
                "DARKROOM__SERVER__MAX_CONCURRENT_JOBS".to_string(),
                "3".to_string(),
            ),
            (
                "DARKROOM__PATHS__SOURCE_PREFIXES".into(),
                r#"["in/", "up/"]"#.into(),
            ),
            ("DARKROOM__STORAGE__ROOT".into(), "/srv/media".into()),
            ("UNRELATED".into(), "x".into()),
        ];
        let c = Config::from_toml_and_env(MINIMAL, env).unwrap();
        assert_eq!(c.server.max_concurrent_jobs, 3);
        assert_eq!(c.paths.source_prefixes, vec!["in/", "up/"]);
        assert_eq!(
            c.storage.root.as_deref(),
            Some(std::path::Path::new("/srv/media"))
        );
    }

    #[test]
    fn s3_needs_bucket() {
        let err = Config::from_toml_and_env("[storage]\nbackend = \"s3\"\n", []).unwrap_err();
        assert!(err.to_string().contains("bucket"));
    }

    #[test]
    fn rejects_bad_prefixes() {
        let text = format!("{MINIMAL}\n[paths]\nsource_prefixes = [\"originals\"]\n");
        assert!(Config::from_toml_and_env(&text, []).is_err());
    }

    #[test]
    fn rejects_unknown_keys() {
        let text = format!("{MINIMAL}\n[server]\nlisten_typo = 1\n");
        assert!(Config::from_toml_and_env(&text, []).is_err());
    }

    #[test]
    fn file_profile_replaces_builtin_of_same_name() {
        let text = format!(
            "{MINIMAL}\n[profiles.web-photo.photo]\nwidths = [320]\nformats = [\"webp\"]\n"
        );
        let c = Config::from_toml_and_env(&text, []).unwrap();
        let photo = c.profiles["web-photo"].photo.as_ref().unwrap();
        assert_eq!(photo.images.widths, vec![320]);
        assert!(c.profiles["web-photo"].video.is_none());
        assert!(c.profiles.contains_key("web-video"));
    }
}
