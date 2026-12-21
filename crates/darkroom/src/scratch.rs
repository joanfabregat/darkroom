//! Per-job scratch directories, wiped when the job ends, even on failure or panic.
//!
//! Each job gets `<scratch_dir>/job-<sanitised id>-<random>/`, created with mode
//! 0700. The directory is a [`tempfile::TempDir`], so dropping the [`Scratch`]
//! (normal end, error, or unwinding panic) removes it recursively. A crash or a
//! kill leaves it behind; [`clean_stale`] removes such leftovers at startup.

use std::path::Path;

use tempfile::TempDir;

use crate::error::JobError;

/// Name prefix of every job scratch directory. [`clean_stale`] only removes
/// directories whose name starts with it.
const DIR_PREFIX: &str = "job-";

/// Longest part of the job id kept in the directory name.
const MAX_ID_CHARS: usize = 64;

/// A job's private directory under `scratch_dir`. Dropping it removes the directory.
#[derive(Debug)]
pub struct Scratch {
    dir: TempDir,
}

impl Scratch {
    /// Create a new private directory under `parent` (created if missing).
    pub fn create(parent: &Path, job_id: &str) -> Result<Self, JobError> {
        // The messages leave out the host path: it is configuration, not caller data.
        std::fs::create_dir_all(parent).map_err(|e| {
            JobError::internal(format!("cannot create the scratch parent directory: {e}"))
        })?;
        let prefix = format!("{DIR_PREFIX}{}-", sanitise(job_id));
        let mut builder = tempfile::Builder::new();
        builder.prefix(&prefix);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder
            .tempdir_in(parent)
            .map_err(|e| JobError::internal(format!("cannot create a scratch directory: {e}")))?;
        Ok(Self { dir })
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

/// Keep ASCII letters, digits, `-` and `_`; replace anything else with `_`.
fn sanitise(job_id: &str) -> String {
    let id: String = job_id
        .chars()
        .take(MAX_ID_CHARS)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if id.is_empty() { "anon".into() } else { id }
}

/// Remove leftovers of earlier runs (e.g. after a crash). Called once at startup.
///
/// Only directories named `job-*` are removed; other entries (files, symlinks,
/// other directories) are left alone. A missing `parent` is fine. Every leftover is
/// tried; the first error, if any, is returned at the end.
pub fn clean_stale(parent: &Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut first_error = None;
    for entry in entries {
        let result = entry.and_then(|entry| {
            let is_job_dir = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(DIR_PREFIX));
            // `DirEntry::file_type` does not follow symlinks: a `job-*` symlink is
            // not a directory and is left alone.
            if is_job_dir && entry.file_type()?.is_dir() {
                match std::fs::remove_dir_all(entry.path()) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
            }
            Ok(())
        });
        if let Err(e) = result {
            first_error.get_or_insert(e);
        }
    }
    first_error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_and_drop() {
        let parent = tempfile::tempdir().unwrap();
        let nested = parent.path().join("missing/parent");
        let scratch = Scratch::create(&nested, "job_01HX../../ü").unwrap();
        let path = scratch.path().to_path_buf();
        assert!(path.is_dir());
        assert_eq!(path.parent().unwrap(), nested);
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("job-job_01HX_______-"), "{name}");
        assert!(name.len() > "job-job_01HX_______-".len(), "{name}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        std::fs::create_dir_all(path.join("a/b")).unwrap();
        std::fs::write(path.join("a/b/c.bin"), b"x").unwrap();
        drop(scratch);
        assert!(!path.exists());
    }

    #[test]
    fn two_scratches_for_one_job_differ() {
        let parent = tempfile::tempdir().unwrap();
        let a = Scratch::create(parent.path(), "same").unwrap();
        let b = Scratch::create(parent.path(), "same").unwrap();
        assert_ne!(a.path(), b.path());
    }

    #[test]
    fn sanitises_ids() {
        assert_eq!(sanitise("abc-DEF_123"), "abc-DEF_123");
        assert_eq!(sanitise("a/b\\c.d e"), "a_b_c_d_e");
        assert_eq!(sanitise(""), "anon");
        assert_eq!(sanitise(&"x".repeat(200)).len(), MAX_ID_CHARS);
    }

    #[test]
    fn removed_on_panic() {
        let parent = tempfile::tempdir().unwrap();
        let p = parent.path().to_path_buf();
        let result = std::panic::catch_unwind(move || {
            let scratch = Scratch::create(&p, "boom").unwrap();
            std::fs::write(scratch.path().join("f"), b"x").unwrap();
            panic!("job failed");
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn clean_stale_removes_only_job_dirs() {
        let parent = tempfile::tempdir().unwrap();
        let p = parent.path();
        std::fs::create_dir_all(p.join("job-old-abc/deep")).unwrap();
        std::fs::write(p.join("job-old-abc/deep/f"), b"x").unwrap();
        std::fs::create_dir(p.join("job-")).unwrap();
        std::fs::create_dir(p.join("keep-dir")).unwrap();
        std::fs::write(p.join("job-file"), b"not a dir").unwrap();
        std::fs::write(p.join("other"), b"x").unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("precious"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), p.join("job-link")).unwrap();

        clean_stale(p).unwrap();

        let mut left: Vec<String> = std::fs::read_dir(p)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        #[cfg(unix)]
        assert_eq!(left, ["job-file", "job-link", "keep-dir", "other"]);
        #[cfg(not(unix))]
        assert_eq!(left, ["job-file", "keep-dir", "other"]);
        assert!(outside.path().join("precious").exists());
    }

    #[test]
    fn clean_stale_missing_parent_is_ok() {
        let parent = tempfile::tempdir().unwrap();
        clean_stale(&parent.path().join("nope")).unwrap();
    }

    #[test]
    fn clean_stale_removes_any_job_dir() {
        // A live scratch is a `job-*` dir too: clean_stale is for startup only,
        // before any job runs.
        let parent = tempfile::tempdir().unwrap();
        let scratch = Scratch::create(parent.path(), "live").unwrap();
        clean_stale(parent.path()).unwrap();
        assert!(!scratch.path().exists());
    }
}
