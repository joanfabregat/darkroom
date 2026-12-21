//! Running external programs (vips, ffmpeg, ffprobe, exiftool) as separate processes
//! with resource limits. Every decoder of untrusted input goes through [`Tools::run`].

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::config::{LimitsConfig, ToolsConfig};
use crate::error::JobError;

/// Which program to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Vips,
    Vipsheader,
    Ffmpeg,
    Ffprobe,
    Exiftool,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::Vips => "vips",
            Tool::Vipsheader => "vipsheader",
            Tool::Ffmpeg => "ffmpeg",
            Tool::Ffprobe => "ffprobe",
            Tool::Exiftool => "exiftool",
        }
    }
}

/// Per-process limits.
#[derive(Debug, Clone, Copy)]
pub struct ProcessLimits {
    /// Wall-clock limit; the process is killed when it expires.
    pub timeout: Duration,
    /// RLIMIT_DATA in bytes (0 = unlimited).
    pub memory_bytes: u64,
    /// RLIMIT_CPU in seconds (0 = unlimited).
    pub cpu_s: u64,
}

impl ProcessLimits {
    pub fn from_config(limits: &LimitsConfig, timeout: Duration) -> Self {
        Self {
            timeout,
            memory_bytes: limits.process_memory_bytes,
            cpu_s: limits.process_cpu_s,
        }
    }
}

/// The captured result of a successful run.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Why a run failed. Pipelines map this to a [`JobError`], usually with
/// [`ToolError::into_job_error`].
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("{tool} could not be started: {source}")]
    Spawn {
        tool: &'static str,
        source: std::io::Error,
    },
    #[error("{tool} timed out")]
    Timeout { tool: &'static str },
    #[error("{tool} failed ({status}): {stderr}")]
    Failed {
        tool: &'static str,
        status: String,
        /// Last part of stderr, trimmed.
        stderr: String,
    },
}

impl ToolError {
    /// Default mapping: a tool that cannot start is `internal`, a timeout is `timeout`,
    /// and a failure on the input is `decode_failed` (the input is the usual cause).
    pub fn into_job_error(self) -> JobError {
        match &self {
            ToolError::Spawn { .. } => JobError::internal(self.to_string()),
            ToolError::Timeout { .. } => JobError::timeout(self.to_string()),
            ToolError::Failed { .. } => JobError::decode(self.to_string()),
        }
    }
}

impl From<ToolError> for JobError {
    fn from(e: ToolError) -> Self {
        e.into_job_error()
    }
}

/// Paths of the programs and default limits.
#[derive(Debug, Clone)]
pub struct Tools {
    config: ToolsConfig,
}

impl Tools {
    pub fn new(config: ToolsConfig) -> Self {
        Self { config }
    }

    pub fn path(&self, tool: Tool) -> &Path {
        match tool {
            Tool::Vips => &self.config.vips,
            Tool::Vipsheader => &self.config.vipsheader,
            Tool::Ffmpeg => &self.config.ffmpeg,
            Tool::Ffprobe => &self.config.ffprobe,
            Tool::Exiftool => &self.config.exiftool,
        }
    }

    /// Run `tool` with `args` in `cwd`, without a shell, with stdin closed, a clean
    /// environment (only `PATH`, `HOME=cwd`, `LC_ALL=C` and `extra_env`), and `limits`.
    /// Returns stdout/stderr on exit status 0.
    pub async fn run<I, S>(
        &self,
        tool: Tool,
        args: I,
        cwd: &Path,
        limits: ProcessLimits,
        extra_env: &[(&str, &str)],
    ) -> Result<ToolOutput, ToolError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let name = tool.name();
        let mut cmd = Command::new(self.path(tool));
        cmd.args(args)
            .current_dir(cwd)
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .env("HOME", cwd)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        apply_rlimits(&mut cmd, limits);

        let mut child = cmd
            .spawn()
            .map_err(|source| ToolError::Spawn { tool: name, source })?;
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(ToolError::Spawn {
                tool: name,
                source: std::io::Error::other("stdout or stderr is not piped"),
            });
        };
        // Both pipes are drained to the end so the program never blocks on a full
        // pipe, but only a bounded amount is kept: a crafted input can make a decoder
        // print without end, and this process has no memory limit of its own.
        let run = async {
            let (out, err, status) = tokio::join!(
                read_head(stdout, MAX_STDOUT_BYTES),
                read_tail(stderr, MAX_STDERR_BYTES),
                child.wait()
            );
            Ok::<_, std::io::Error>((out?, err?, status?))
        };
        let ((stdout, stdout_overflow), stderr, status) =
            match tokio::time::timeout(limits.timeout, run).await {
                Ok(Ok(out)) => out,
                Ok(Err(source)) => return Err(ToolError::Spawn { tool: name, source }),
                // The child is dropped when this function returns, and kill_on_drop
                // kills it.
                Err(_) => return Err(ToolError::Timeout { tool: name }),
            };
        if !status.success() {
            return Err(ToolError::Failed {
                tool: name,
                status: describe_status(&status),
                stderr: tail(&stderr, 600),
            });
        }
        if stdout_overflow {
            return Err(ToolError::Failed {
                tool: name,
                status: "exit 0".into(),
                stderr: format!("output is larger than {MAX_STDOUT_BYTES} bytes"),
            });
        }
        Ok(ToolOutput { stdout, stderr })
    }

    /// Version strings for `/healthz`. A missing tool reports `null`.
    pub async fn versions(&self) -> Vec<(&'static str, Option<String>)> {
        let limits = ProcessLimits {
            timeout: Duration::from_secs(10),
            memory_bytes: 0,
            cpu_s: 0,
        };
        let cwd = std::env::temp_dir();
        let mut out = Vec::new();
        for (tool, args) in [
            (Tool::Vips, &["--version"][..]),
            (Tool::Ffmpeg, &["-hide_banner", "-version"][..]),
            (Tool::Ffprobe, &["-hide_banner", "-version"][..]),
            (Tool::Exiftool, &["-ver"][..]),
        ] {
            let v = match self.run(tool, args, &cwd, limits, &[]).await {
                Ok(o) => parse_version(tool, &String::from_utf8_lossy(&o.stdout)),
                Err(_) => None,
            };
            out.push((tool.name(), v));
        }
        out
    }
}

fn parse_version(tool: Tool, stdout: &str) -> Option<String> {
    let first = stdout.lines().next()?.trim();
    let v = match tool {
        // "vips-8.16.0" or "vips-8.16.0-Tue ..."
        Tool::Vips | Tool::Vipsheader => first
            .strip_prefix("vips-")
            .unwrap_or(first)
            .split(['-', ' '])
            .next()
            .unwrap_or(first),
        // "ffmpeg version 7.1.1-1 Copyright ..."
        Tool::Ffmpeg | Tool::Ffprobe => first.split_whitespace().nth(2).unwrap_or(first),
        Tool::Exiftool => first,
    };
    (!v.is_empty()).then(|| v.to_string())
}

fn describe_status(status: &std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return match sig {
                libc::SIGKILL => "killed (memory or CPU limit?)".into(),
                libc::SIGXCPU => "CPU time limit reached".into(),
                libc::SIGSEGV => "crashed (SIGSEGV)".into(),
                s => format!("signal {s}"),
            };
        }
    }
    match status.code() {
        Some(c) => format!("exit {c}"),
        None => "unknown status".into(),
    }
}

/// Most stdout kept from one run. The tools print JSON or a few lines of text; the
/// largest legitimate output (ffprobe on a file with many streams) is far below this.
pub const MAX_STDOUT_BYTES: usize = 16 * 1024 * 1024;

/// Most stderr kept from one run: its last part, which is where the error is.
pub const MAX_STDERR_BYTES: usize = 64 * 1024;

/// Read `r` to the end, keeping the first `max` bytes. The flag is true when more
/// was discarded.
async fn read_head<R: tokio::io::AsyncRead + Unpin>(
    mut r: R,
    max: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    use tokio::io::AsyncReadExt;
    let mut kept = Vec::new();
    let mut overflow = false;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            return Ok((kept, overflow));
        }
        let room = max - kept.len();
        if n > room {
            overflow = true;
        }
        kept.extend_from_slice(&buf[..n.min(room)]);
    }
}

/// Read `r` to the end, keeping the last `max` bytes.
async fn read_tail<R: tokio::io::AsyncRead + Unpin>(
    mut r: R,
    max: usize,
) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut kept = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            let start = kept.len().saturating_sub(max);
            return Ok(kept.split_off(start));
        }
        kept.extend_from_slice(&buf[..n]);
        // Trim in batches so the buffer stays under 2 × max without copying on
        // every read.
        if kept.len() > 2 * max {
            kept.drain(..kept.len() - max);
        }
    }
}

/// The last `max` bytes of `bytes` as trimmed text.
pub fn tail(bytes: &[u8], max: usize) -> String {
    let start = bytes.len().saturating_sub(max);
    String::from_utf8_lossy(&bytes[start..]).trim().to_string()
}

#[allow(unsafe_code)]
fn apply_rlimits(cmd: &mut Command, limits: ProcessLimits) {
    #[cfg(unix)]
    {
        let ProcessLimits {
            memory_bytes,
            cpu_s,
            ..
        } = limits;
        // SAFETY: the closure runs in the child between fork and exec and only calls
        // setrlimit, which is async-signal-safe; it allocates nothing.
        unsafe {
            cmd.pre_exec(move || {
                if memory_bytes > 0 {
                    let rl = libc::rlimit {
                        rlim_cur: memory_bytes as libc::rlim_t,
                        rlim_max: memory_bytes as libc::rlim_t,
                    };
                    if libc::setrlimit(libc::RLIMIT_DATA, &rl) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if cpu_s > 0 {
                    let rl = libc::rlimit {
                        rlim_cur: cpu_s as libc::rlim_t,
                        rlim_max: (cpu_s + 5) as libc::rlim_t,
                    };
                    if libc::setrlimit(libc::RLIMIT_CPU, &rl) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                let core = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                libc::setrlimit(libc::RLIMIT_CORE, &core);
                Ok(())
            });
        }
    }
}

/// Make `path` safe to pass as a program argument: an absolute path, so a file name
/// starting with `-` is never read as an option.
pub fn arg_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quick() -> ProcessLimits {
        ProcessLimits {
            timeout: Duration::from_secs(5),
            memory_bytes: 512 * 1024 * 1024,
            cpu_s: 5,
        }
    }

    fn tools_with(vips: &str) -> Tools {
        Tools::new(ToolsConfig {
            vips: vips.into(),
            ..ToolsConfig::default()
        })
    }

    #[tokio::test]
    async fn runs_a_program_and_captures_output() {
        let t = tools_with("/bin/echo");
        let out = t
            .run(Tool::Vips, ["hello"], &std::env::temp_dir(), quick(), &[])
            .await
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hello");
    }

    #[tokio::test]
    async fn failure_maps_to_decode_failed() {
        let t = tools_with("/bin/false");
        let err = t
            .run(
                Tool::Vips,
                Vec::<&str>::new(),
                &std::env::temp_dir(),
                quick(),
                &[],
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed { .. }));
        assert_eq!(
            err.into_job_error().code,
            crate::error::ErrorCode::DecodeFailed
        );
    }

    #[tokio::test]
    async fn timeout_kills_the_process() {
        let t = tools_with("/bin/sleep");
        let mut limits = quick();
        limits.timeout = Duration::from_millis(200);
        let start = std::time::Instant::now();
        let err = t
            .run(Tool::Vips, ["30"], &std::env::temp_dir(), limits, &[])
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Timeout { .. }));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn endless_stdout_is_bounded_and_fails() {
        // More than the cap on stdout: the run fails instead of buffering it all.
        let t = tools_with("/bin/sh");
        let cmd = format!("head -c {} /dev/zero", MAX_STDOUT_BYTES + 1);
        let err = t
            .run(
                Tool::Vips,
                ["-c", &cmd],
                &std::env::temp_dir(),
                quick(),
                &[],
            )
            .await
            .unwrap_err();
        match &err {
            ToolError::Failed { stderr, .. } => assert!(stderr.contains("larger than")),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            err.into_job_error().code,
            crate::error::ErrorCode::DecodeFailed
        );
    }

    #[tokio::test]
    async fn stderr_keeps_only_its_end() {
        let t = tools_with("/bin/sh");
        let cmd = format!(
            "head -c {} /dev/zero | tr '\\0' a >&2; echo END >&2",
            4 * MAX_STDERR_BYTES
        );
        let out = t
            .run(
                Tool::Vips,
                ["-c", &cmd],
                &std::env::temp_dir(),
                quick(),
                &[],
            )
            .await
            .unwrap();
        assert!(out.stderr.len() <= MAX_STDERR_BYTES);
        assert!(String::from_utf8_lossy(&out.stderr).ends_with("END\n"));
    }

    #[tokio::test]
    async fn read_helpers_at_the_edges() {
        let (head, overflow) = read_head(&b"abcdef"[..], 6).await.unwrap();
        assert_eq!((head.as_slice(), overflow), (&b"abcdef"[..], false));
        let (head, overflow) = read_head(&b"abcdefg"[..], 6).await.unwrap();
        assert_eq!((head.as_slice(), overflow), (&b"abcdef"[..], true));
        assert_eq!(read_tail(&b"abcdefg"[..], 3).await.unwrap(), b"efg");
        assert_eq!(read_tail(&b"ab"[..], 3).await.unwrap(), b"ab");
    }

    #[tokio::test]
    async fn missing_program_is_internal() {
        let t = tools_with("/nonexistent/vips");
        let err = t
            .run(Tool::Vips, ["x"], &std::env::temp_dir(), quick(), &[])
            .await
            .unwrap_err();
        assert_eq!(err.into_job_error().code, crate::error::ErrorCode::Internal);
    }

    #[test]
    fn version_parsing() {
        assert_eq!(
            parse_version(Tool::Vips, "vips-8.16.1\n").as_deref(),
            Some("8.16.1")
        );
        assert_eq!(
            parse_version(Tool::Ffmpeg, "ffmpeg version 7.1.1-1+b1 Copyright (c)\n").as_deref(),
            Some("7.1.1-1+b1")
        );
        assert_eq!(
            parse_version(Tool::Exiftool, "13.10\n").as_deref(),
            Some("13.10")
        );
    }
}
