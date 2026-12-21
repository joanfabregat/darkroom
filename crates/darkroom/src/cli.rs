//! Local mode: run one job on a file on disk, without a server or object storage.
//!
//! The job runs exactly as it would through the API. The input is linked into a
//! private filesystem store inside the output directory, the outputs are moved next
//! to it, and the response is the API response with keys rewritten to file names.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::io::AsyncReadExt;
use tokio::sync::Semaphore;

use crate::config::Config;
use crate::error::JobError;
use crate::schema::{JobKind, JobRequest, JobResponse, OutputRef, SourceRef};
use crate::sniff::{SNIFF_LEN, sniff};
use crate::state::AppState;
use crate::storage::Storage;
use crate::tools::{ProcessLimits, Tool, Tools};

const SOURCE_KEY: &str = "in/source";
const OUTPUT_PREFIX: &str = "out/";

/// What `darkroom process` was asked to do.
pub struct ProcessRequest<'a> {
    pub input: &'a Path,
    pub out_dir: &'a Path,
    /// `None`: `web-photo` or `web-video`, depending on the file.
    pub profile: Option<&'a str>,
    pub job_id: &'a str,
    /// TOML configuration text (may be empty). Its `storage` and `paths` sections are
    /// replaced: local mode always reads the input file and writes to `out_dir`.
    pub config_text: &'a str,
}

/// Run one job on a local file. `env` supplies `DARKROOM__*` overrides, as for the server.
pub async fn process(
    req: &ProcessRequest<'_>,
    env: impl IntoIterator<Item = (String, String)>,
) -> Result<JobResponse, JobError> {
    let input = std::fs::canonicalize(req.input).map_err(|e| {
        JobError::source_not_found(format!("cannot read {}: {e}", req.input.display()))
    })?;
    if !input.is_file() {
        return Err(JobError::invalid(format!(
            "{} is not a file",
            req.input.display()
        )));
    }
    let profile = match req.profile {
        Some(p) => p.to_string(),
        None => default_profile(&input).await?.to_string(),
    };
    check_job_id(req.job_id)?;

    std::fs::create_dir_all(req.out_dir)
        .map_err(|e| JobError::invalid(format!("cannot create {}: {e}", req.out_dir.display())))?;
    // Inside the output directory, so the final move is a rename on the same disk.
    let store = tempfile::Builder::new()
        .prefix(".darkroom-")
        .tempdir_in(req.out_dir)
        .map_err(|e| JobError::internal(format!("cannot create work directory: {e}")))?;
    link_source(&input, &store.path().join(SOURCE_KEY))?;
    std::fs::create_dir_all(store.path().join(OUTPUT_PREFIX))
        .map_err(|e| JobError::internal(format!("cannot create work directory: {e}")))?;

    let config = local_config(req.config_text, store.path(), env)?;
    let state = AppState {
        tools: Tools::new(config.tools.clone()),
        storage: Storage::filesystem(store.path()).map_err(JobError::internal)?,
        jobs: Arc::new(Semaphore::new(1)),
        auth_secret: None,
        config,
    };
    std::fs::create_dir_all(&state.config.scratch_dir)
        .map_err(|e| JobError::internal(format!("cannot create scratch directory: {e}")))?;

    let mut resp = crate::job::run(
        &state,
        JobRequest {
            job_id: req.job_id.to_string(),
            source: SourceRef {
                key: SOURCE_KEY.into(),
            },
            output: OutputRef {
                prefix: OUTPUT_PREFIX.into(),
            },
            profile,
            options: None,
        },
    )
    .await?;

    for output in &mut resp.outputs {
        let name = output
            .key
            .strip_prefix(OUTPUT_PREFIX)
            .ok_or_else(|| JobError::internal(format!("unexpected output key {}", output.key)))?
            .to_string();
        let from = store.path().join(&output.key);
        let to = req.out_dir.join(&name);
        std::fs::rename(&from, &to).map_err(|e| {
            JobError::internal(format!("cannot move output to {}: {e}", to.display()))
        })?;
        output.key = name;
    }
    resp.source.key = input.display().to_string();
    Ok(resp)
}

/// `web-photo` for photos, `web-video` for videos.
async fn default_profile(input: &Path) -> Result<&'static str, JobError> {
    let mut file = tokio::fs::File::open(input)
        .await
        .map_err(|e| JobError::source_not_found(format!("cannot read input: {e}")))?;
    let mut head = Vec::with_capacity(SNIFF_LEN);
    (&mut file)
        .take(SNIFF_LEN as u64)
        .read_to_end(&mut head)
        .await
        .map_err(|e| JobError::source_not_found(format!("cannot read input: {e}")))?;
    Ok(match sniff(&head)?.kind {
        JobKind::Photo => "web-photo",
        JobKind::Video => "web-video",
    })
}

/// The same rule as the API's `job_id`: it names the scratch directory.
fn check_job_id(id: &str) -> Result<(), JobError> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(JobError::invalid(
            "job id must be 1-128 characters from A-Z, a-z, 0-9, '-' and '_'",
        ))
    }
}

/// A symlink where possible: the job copies the source into its scratch directory
/// anyway, so copying it here too would read a large video twice.
fn link_source(input: &Path, link: &Path) -> Result<(), JobError> {
    let parent = link.parent().expect("source key has a directory");
    std::fs::create_dir_all(parent)
        .map_err(|e| JobError::internal(format!("cannot create work directory: {e}")))?;
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(input, link);
    #[cfg(not(unix))]
    let linked = std::fs::copy(input, link).map(|_| ());
    linked.map_err(|e| JobError::internal(format!("cannot link input: {e}")))
}

/// The configuration file with local storage and paths forced, then the environment.
fn local_config(
    text: &str,
    store_root: &Path,
    env: impl IntoIterator<Item = (String, String)>,
) -> Result<Config, JobError> {
    let mut table: toml::Table =
        toml::from_str(text).map_err(|e| JobError::invalid(format!("config: {e}")))?;
    let mut storage = toml::Table::new();
    storage.insert("backend".into(), "filesystem".into());
    storage.insert(
        "root".into(),
        store_root.to_string_lossy().into_owned().into(),
    );
    table.insert("storage".into(), storage.into());
    let mut paths = toml::Table::new();
    paths.insert(
        "source_prefixes".into(),
        toml::Value::Array(vec!["in/".into()]),
    );
    paths.insert(
        "output_prefixes".into(),
        toml::Value::Array(vec![OUTPUT_PREFIX.into()]),
    );
    table.insert("paths".into(), paths.into());
    let text = toml::to_string(&table).map_err(|e| JobError::internal(e.to_string()))?;
    let env = env.into_iter().filter(|(k, _)| {
        !k.starts_with("DARKROOM__STORAGE__") && !k.starts_with("DARKROOM__PATHS__")
    });
    Config::from_toml_and_env(&text, env).map_err(|e| JobError::invalid(e.to_string()))
}

/// One line of `darkroom doctor`.
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

/// Is every tool there, with the features darkroom relies on?
pub async fn doctor(tools: &Tools) -> Vec<Check> {
    let mut checks = Vec::new();
    for (name, version) in tools.versions().await {
        checks.push(Check {
            name,
            ok: version.is_some(),
            detail: version.unwrap_or_else(|| "not found".into()),
        });
    }
    let features: [(&'static str, Tool, &[&str], &str); 5] = [
        ("vips heifload", Tool::Vips, &["-l", "foreign"], "heifload"),
        ("vips heifsave", Tool::Vips, &["-l", "foreign"], "heifsave"),
        (
            "ffmpeg libx264",
            Tool::Ffmpeg,
            &["-hide_banner", "-encoders"],
            "libx264",
        ),
        (
            "ffmpeg zscale",
            Tool::Ffmpeg,
            &["-hide_banner", "-filters"],
            " zscale ",
        ),
        (
            "ffmpeg tonemap",
            Tool::Ffmpeg,
            &["-hide_banner", "-filters"],
            " tonemap ",
        ),
    ];
    let limits = ProcessLimits {
        timeout: std::time::Duration::from_secs(10),
        memory_bytes: 0,
        cpu_s: 0,
    };
    let cwd = std::env::temp_dir();
    for (name, tool, args, needle) in features {
        let ok = match tools.run(tool, args, &cwd, limits, &[]).await {
            Ok(o) => String::from_utf8_lossy(&o.stdout).contains(needle),
            Err(_) => false,
        };
        checks.push(Check {
            name,
            ok,
            detail: if ok { "yes" } else { "missing" }.into(),
        });
    }
    checks
}

/// Default output directory for `input`: `<stem>.darkroom` next to it.
pub fn default_out_dir(input: &Path) -> PathBuf {
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output".into());
    input.with_file_name(format!("{stem}.darkroom"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_forces_local_storage_and_paths() {
        let root = Path::new("/tmp/x");
        let c = local_config(
            "[storage]\nbackend = \"s3\"\nbucket = \"b\"\n[limits]\njob_timeout_s = 5\n",
            root,
            [
                ("DARKROOM__STORAGE__BACKEND".to_string(), "s3".to_string()),
                (
                    "DARKROOM__LIMITS__MAX_MEGAPIXELS".to_string(),
                    "10".to_string(),
                ),
            ],
        )
        .unwrap();
        assert_eq!(c.storage.root.as_deref(), Some(root));
        assert_eq!(c.paths.source_prefixes, ["in/"]);
        assert_eq!(c.paths.output_prefixes, ["out/"]);
        assert_eq!(c.limits.job_timeout_s, 5);
        assert_eq!(c.limits.max_megapixels, 10.0);
    }

    #[test]
    fn empty_config_is_enough() {
        let c = local_config("", Path::new("/tmp/x"), []).unwrap();
        assert!(c.profiles.contains_key("web-photo"));
        assert!(c.profiles.contains_key("web-video"));
    }

    #[test]
    fn job_ids() {
        assert!(check_job_id("cli").is_ok());
        assert!(check_job_id("a-b_C9").is_ok());
        assert!(check_job_id("").is_err());
        assert!(check_job_id("a/b").is_err());
        assert!(check_job_id(&"a".repeat(129)).is_err());
    }

    #[test]
    fn default_out_dir_is_next_to_input() {
        assert_eq!(
            default_out_dir(Path::new("/p/IMG_0001.HEIC")),
            Path::new("/p/IMG_0001.darkroom")
        );
    }

    #[tokio::test]
    async fn missing_input_is_source_not_found() {
        let out = tempfile::tempdir().unwrap();
        let err = process(
            &ProcessRequest {
                input: Path::new("/nonexistent/x.jpg"),
                out_dir: out.path(),
                profile: None,
                job_id: "cli",
                config_text: "",
            },
            [],
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, crate::error::ErrorCode::SourceNotFound);
    }

    #[tokio::test]
    async fn unknown_format_is_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("x.bin");
        std::fs::write(&input, b"not a picture").unwrap();
        let err = process(
            &ProcessRequest {
                input: &input,
                out_dir: &dir.path().join("out"),
                profile: None,
                job_id: "cli",
                config_text: "",
            },
            [],
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, crate::error::ErrorCode::UnsupportedFormat);
    }
}
