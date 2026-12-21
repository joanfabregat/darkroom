//! Object storage: S3-compatible services and the local filesystem, through `object_store`.
//!
//! Everything goes through one `Arc<dyn ObjectStore>`:
//!
//! - **s3**: [`AmazonS3Builder`], for AWS S3 and S3-compatible services (Cloudflare
//!   R2, Google Cloud Storage interoperability, Backblaze B2, Garage, MinIO).
//!   Only plain signed GET, PUT, multipart upload and DELETE requests are used: no
//!   conditional puts, no checksum headers, no S3 Express, so every one of those
//!   services accepts them.
//! - **filesystem**: [`LocalFileSystem`] rooted at `storage.root`, for tests and
//!   development. Its `put` writes a staging file next to the target and renames it
//!   into place, and its multipart upload does the same on completion (abort
//!   deletes the staging file), so a reader never sees a half-written file under
//!   the final name. It cannot store attributes, so Content-Type is dropped there.
//!
//! Error messages go back to API callers, so they never include the endpoint,
//! the bucket, credentials or host paths: the full error is logged instead.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::{Stream, StreamExt};
use object_store::aws::AmazonS3Builder;
use object_store::local::LocalFileSystem;
use object_store::path::Path as ObjectPath;
use object_store::{
    Attribute, AttributeValue, Attributes, ClientOptions, GetOptions, MultipartUpload, ObjectStore,
    ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinSet;

use crate::config::{StorageBackend, StorageConfig};
use crate::error::{ErrorCode, JobError};

/// Files up to this size are uploaded with one PUT; larger files use multipart upload.
const MULTIPART_THRESHOLD: u64 = 16 * 1024 * 1024;
/// Multipart part size. S3 needs at least 5 MiB for every part but the last, and
/// allows 10,000 parts, so 16 MiB parts cover objects up to about 160 GB.
const PART_SIZE: usize = 16 * 1024 * 1024;
/// Parts uploaded at once. Memory use of an upload is about
/// `(MAX_PARTS_IN_FLIGHT + 1) * PART_SIZE`.
const MAX_PARTS_IN_FLIGHT: usize = 2;

/// Result of a download.
#[derive(Debug, Clone)]
pub struct Downloaded {
    pub bytes: u64,
    /// Lowercase hex SHA-256 of the downloaded bytes.
    pub sha256: String,
}

pub struct Storage {
    store: Arc<dyn ObjectStore>,
    /// Whether the store keeps attributes such as Content-Type (`LocalFileSystem`
    /// rejects any put that carries them).
    attributes: bool,
    multipart_threshold: u64,
    part_size: usize,
}

impl std::fmt::Debug for Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The store's own Debug output can include the endpoint; keep it out.
        f.debug_struct("Storage")
            .field("attributes", &self.attributes)
            .finish_non_exhaustive()
    }
}

impl Storage {
    /// Build the storage client. Credentials come from the environment, never the request.
    pub fn from_config(config: &StorageConfig) -> Result<Self, String> {
        match config.backend {
            StorageBackend::S3 => Self::s3(config),
            StorageBackend::Filesystem => {
                let root = config
                    .root
                    .as_deref()
                    .ok_or("storage.root is required for the filesystem backend")?;
                Self::filesystem(root)
            }
        }
    }

    /// A filesystem-backed store rooted at `root` (created if missing).
    pub fn filesystem(root: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(root)
            .map_err(|e| format!("cannot create storage.root {}: {e}", root.display()))?;
        let store = LocalFileSystem::new_with_prefix(root)
            .map_err(|e| format!("cannot open storage.root {}: {e}", root.display()))?;
        Ok(Self::from_store(Arc::new(store), false))
    }

    /// Wrap any `object_store` implementation. `attributes` says whether it accepts
    /// attributes such as Content-Type on put.
    pub fn from_store(store: Arc<dyn ObjectStore>, attributes: bool) -> Self {
        Self {
            store,
            attributes,
            multipart_threshold: MULTIPART_THRESHOLD,
            part_size: PART_SIZE,
        }
    }

    fn s3(config: &StorageConfig) -> Result<Self, String> {
        let bucket = config
            .bucket
            .as_deref()
            .filter(|b| !b.is_empty())
            .ok_or("storage.bucket is required for the s3 backend")?;
        let endpoint = config.endpoint.as_deref().filter(|e| !e.is_empty());
        // R2 wants `auto`; most other S3-compatible services ignore the region but
        // need one for signing. Plain AWS defaults to us-east-1.
        let region = match (config.region.as_deref(), endpoint) {
            (Some(region), _) if !region.is_empty() => region,
            (_, Some(_)) => "auto",
            _ => "us-east-1",
        };

        // `from_env` reads every `AWS_*` variable, which is how credentials arrive:
        // AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY and the optional AWS_SESSION_TOKEN
        // (or the container/web-identity variables on AWS itself). The settings
        // below come after it, so the config file wins over any AWS_* variable for
        // the bucket, region, endpoint, addressing style and plain-HTTP switch.
        let client = ClientOptions::new()
            // A 1 GB body cannot fit the default 30 s whole-request timeout. The job
            // has its own wall-clock limit; a stalled connection is caught by the
            // read timeout below and retried.
            .with_timeout_disabled()
            .with_connect_timeout(Duration::from_secs(10))
            .with_read_timeout(Duration::from_secs(60));
        let mut builder = AmazonS3Builder::from_env()
            .with_client_options(client)
            .with_bucket_name(bucket)
            .with_region(region)
            // Path-style (`https://endpoint/bucket/key`) works on every
            // S3-compatible service; virtual-hosted style needs wildcard DNS.
            .with_virtual_hosted_style_request(config.virtual_hosted_style)
            // Set after the client options, which also carry this switch.
            .with_allow_http(config.allow_http);
        if let Some(endpoint) = endpoint {
            builder = builder.with_endpoint(endpoint);
        }
        // The builder's errors name config keys and values, never credentials.
        let store = builder
            .build()
            .map_err(|e| format!("invalid s3 storage configuration: {e}"))?;
        Ok(Self::from_store(Arc::new(store), true))
    }

    /// Stream `key` to `dest`. `source_not_found` if missing, `too_large` if over
    /// `max_bytes` (checked from the size first, then while streaming), `storage_error`
    /// for anything else.
    pub async fn download(
        &self,
        key: &str,
        dest: &Path,
        max_bytes: u64,
    ) -> Result<Downloaded, JobError> {
        let location = object_path(key)?;
        let result = self
            .store
            .get_opts(&location, GetOptions::default())
            .await
            .map_err(|e| store_error("download", e))?;
        let size = result.meta.size;
        if size > max_bytes {
            return Err(too_large(max_bytes));
        }
        let outcome = write_stream(result.into_stream(), dest, max_bytes, Some(size)).await;
        if outcome.is_err() {
            // Leave no partial file behind; the caller's scratch dir goes away anyway.
            let _ = tokio::fs::remove_file(dest).await;
        }
        outcome
    }

    /// Upload `src` to `key` with `content_type`. Returns the byte count.
    pub async fn upload(&self, key: &str, src: &Path, content_type: &str) -> Result<u64, JobError> {
        let location = object_path(key)?;
        let mut attributes = Attributes::new();
        if self.attributes {
            attributes.insert(
                Attribute::ContentType,
                AttributeValue::from(content_type.to_string()),
            );
        }
        let mut file = tokio::fs::File::open(src)
            .await
            .map_err(|e| local_error("open the file to upload", e))?;
        let len = file
            .metadata()
            .await
            .map_err(|e| local_error("read the file to upload", e))?
            .len();

        if len <= self.multipart_threshold {
            // Small file: one PUT, atomic on every backend.
            let mut data = Vec::with_capacity(len as usize);
            file.read_to_end(&mut data)
                .await
                .map_err(|e| local_error("read the file to upload", e))?;
            let written = data.len() as u64;
            self.store
                .put_opts(
                    &location,
                    PutPayload::from(Bytes::from(data)),
                    PutOptions::from(attributes),
                )
                .await
                .map_err(|e| store_error("upload", e))?;
            return Ok(written);
        }

        // Large file: multipart. The object only appears under `key` when the
        // upload completes; on any error the upload is aborted so no parts linger.
        let mut upload = self
            .store
            .put_multipart_opts(&location, PutMultipartOptions::from(attributes))
            .await
            .map_err(|e| store_error("upload", e))?;
        match self.send_parts(&mut file, upload.as_mut()).await {
            Ok(written) => match upload.complete().await {
                Ok(_) => Ok(written),
                Err(e) => {
                    abort(upload.as_mut()).await;
                    Err(store_error("upload", e))
                }
            },
            Err(e) => {
                abort(upload.as_mut()).await;
                Err(e)
            }
        }
    }

    /// Read `file` in `part_size` chunks and send each as a part, with at most
    /// [`MAX_PARTS_IN_FLIGHT`] parts uploading at once. Returns the bytes sent.
    async fn send_parts(
        &self,
        file: &mut tokio::fs::File,
        upload: &mut dyn MultipartUpload,
    ) -> Result<u64, JobError> {
        let mut in_flight = JoinSet::new();
        let mut written = 0u64;
        loop {
            let mut part = Vec::with_capacity(self.part_size);
            (&mut *file)
                .take(self.part_size as u64)
                .read_to_end(&mut part)
                .await
                .map_err(|e| local_error("read the file to upload", e))?;
            if part.is_empty() {
                break;
            }
            written += part.len() as u64;
            while in_flight.len() >= MAX_PARTS_IN_FLIGHT {
                join_part(&mut in_flight).await?;
            }
            // Parts are numbered in call order, whatever order they finish in.
            in_flight.spawn(upload.put_part(PutPayload::from(Bytes::from(part))));
        }
        while !in_flight.is_empty() {
            join_part(&mut in_flight).await?;
        }
        Ok(written)
    }

    /// Delete `key`. Deleting a missing key is not an error.
    pub async fn delete(&self, key: &str) -> Result<(), JobError> {
        let location = object_path(key)?;
        match self.store.delete(&location).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(store_error("delete", e)),
        }
    }
}

/// Convert a key to an `object_store` path without re-encoding it: the S3 key is
/// exactly the caller's string. Keys are validated by [`crate::keys`] first; this
/// only catches what `object_store` itself refuses.
fn object_path(key: &str) -> Result<ObjectPath, JobError> {
    ObjectPath::parse(key).map_err(|_| JobError::invalid("object key is not a valid path"))
}

/// Copy a byte stream to `dest`, hashing as it goes and stopping once more than
/// `max_bytes` arrive. `expected`, when known, is checked against the total.
async fn write_stream<S>(
    mut stream: S,
    dest: &Path,
    max_bytes: u64,
    expected: Option<u64>,
) -> Result<Downloaded, JobError>
where
    S: Stream<Item = object_store::Result<Bytes>> + Unpin,
{
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| local_error("create the download file", e))?;
    let mut hasher = Sha256::new();
    let mut bytes = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| store_error("download", e))?;
        bytes += chunk.len() as u64;
        if bytes > max_bytes {
            return Err(too_large(max_bytes));
        }
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| local_error("write the download file", e))?;
    }
    file.flush()
        .await
        .map_err(|e| local_error("write the download file", e))?;
    if let Some(expected) = expected.filter(|&expected| expected != bytes) {
        return Err(JobError::storage(format!(
            "download ended early: got {bytes} of {expected} bytes"
        )));
    }
    Ok(Downloaded {
        bytes,
        sha256: hex::encode(hasher.finalize()),
    })
}

async fn join_part(in_flight: &mut JoinSet<object_store::Result<()>>) -> Result<(), JobError> {
    match in_flight.join_next().await {
        Some(Ok(Ok(()))) | None => Ok(()),
        Some(Ok(Err(e))) => Err(store_error("upload", e)),
        Some(Err(e)) => Err(JobError::internal(format!("upload task failed: {e}"))),
    }
}

async fn abort(upload: &mut dyn MultipartUpload) {
    if let Err(e) = upload.abort().await {
        tracing::warn!(error = %e, "could not abort a multipart upload");
    }
}

fn too_large(max_bytes: u64) -> JobError {
    JobError::too_large(format!("source is larger than the {max_bytes}-byte limit"))
}

/// Map an `object_store` error to a job error. The message names only the
/// operation and the kind of failure: the full error, which can include the
/// endpoint URL, bucket or a host path, goes to the log.
fn store_error(operation: &str, error: object_store::Error) -> JobError {
    use object_store::Error as E;
    let (code, what) = match &error {
        E::NotFound { .. } => (ErrorCode::SourceNotFound, "object not found"),
        E::PermissionDenied { .. } => (ErrorCode::StorageError, "permission denied"),
        E::Unauthenticated { .. } => (ErrorCode::StorageError, "authentication failed"),
        E::Precondition { .. } => (ErrorCode::StorageError, "precondition failed"),
        E::AlreadyExists { .. } => (ErrorCode::StorageError, "object already exists"),
        E::NotSupported { .. } | E::NotImplemented { .. } => (
            ErrorCode::StorageError,
            "operation not supported by the store",
        ),
        E::InvalidPath { .. } => (ErrorCode::StorageError, "invalid object path"),
        _ => (ErrorCode::StorageError, "request failed"),
    };
    tracing::warn!(operation, error = %error, "storage {operation} failed");
    if code == ErrorCode::SourceNotFound {
        return JobError::new(code, "source object not found");
    }
    JobError::new(code, format!("storage {operation} failed: {what}"))
}

/// Map a local file error. The message keeps the I/O error kind, not the path.
fn local_error(action: &str, error: std::io::Error) -> JobError {
    tracing::warn!(error = %error, "cannot {action}");
    JobError::internal(format!("cannot {action}: {}", error.kind()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use object_store::memory::InMemory;

    fn sha256_hex(data: &[u8]) -> String {
        hex::encode(Sha256::digest(data))
    }

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    /// Every file under `root`, relative, sorted.
    fn files(root: &Path) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, root, out);
                } else {
                    let rel = path.strip_prefix(root).unwrap();
                    out.push(rel.to_str().unwrap().to_string());
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out.sort();
        out
    }

    fn fs_storage() -> (tempfile::TempDir, Storage) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::filesystem(&dir.path().join("store")).unwrap();
        (dir, storage)
    }

    #[tokio::test]
    async fn filesystem_root_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("a/b/store");
        let config = StorageConfig {
            backend: StorageBackend::Filesystem,
            bucket: None,
            endpoint: None,
            region: None,
            virtual_hosted_style: false,
            allow_http: false,
            root: Some(root.clone()),
        };
        Storage::from_config(&config).unwrap();
        assert!(root.is_dir());
    }

    #[tokio::test]
    async fn download_hashes_and_counts() {
        let (dir, storage) = fs_storage();
        let content = data(100_000);
        let src = dir.path().join("store/originals/x/a.bin");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(&src, &content).unwrap();

        let dest = dir.path().join("dl.bin");
        let got = storage
            .download("originals/x/a.bin", &dest, 100_000)
            .await
            .unwrap();
        assert_eq!(got.bytes, 100_000);
        assert_eq!(got.sha256, sha256_hex(&content));
        assert_eq!(std::fs::read(&dest).unwrap(), content);
    }

    #[tokio::test]
    async fn download_empty_object() {
        let (dir, storage) = fs_storage();
        let src = dir.path().join("store/originals/empty");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(&src, b"").unwrap();
        let dest = dir.path().join("dl.bin");
        let got = storage.download("originals/empty", &dest, 0).await.unwrap();
        assert_eq!(got.bytes, 0);
        assert_eq!(got.sha256, sha256_hex(b""));
    }

    #[tokio::test]
    async fn download_over_limit_is_too_large() {
        let (dir, storage) = fs_storage();
        let src = dir.path().join("store/originals/big.bin");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(&src, data(1001)).unwrap();
        let dest = dir.path().join("dl.bin");
        let err = storage
            .download("originals/big.bin", &dest, 1000)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::TooLarge);
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn download_missing_is_source_not_found() {
        let (dir, storage) = fs_storage();
        let dest = dir.path().join("dl.bin");
        let err = storage
            .download("originals/nope.jpg", &dest, 1000)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::SourceNotFound);
        assert!(!err.message.contains(dir.path().to_str().unwrap()), "{err}");
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn stream_over_limit_stops() {
        // The size from the metadata can be wrong; the stream is counted too.
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dl.bin");
        let chunks = vec![
            Ok(Bytes::from(vec![1u8; 600])),
            Ok(Bytes::from(vec![2u8; 600])),
        ];
        let err = write_stream(futures::stream::iter(chunks), &dest, 1000, Some(10))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::TooLarge);
    }

    #[tokio::test]
    async fn stream_short_or_failing_is_storage_error() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dl.bin");
        let chunks = vec![Ok(Bytes::from_static(b"abc"))];
        let err = write_stream(futures::stream::iter(chunks), &dest, 1000, Some(10))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::StorageError);

        let chunks = vec![
            Ok(Bytes::from_static(b"abc")),
            Err(object_store::Error::Generic {
                store: "S3",
                source: "connection reset talking to https://secret.example/bucket".into(),
            }),
        ];
        let err = write_stream(futures::stream::iter(chunks), &dest, 1000, None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::StorageError);
        assert!(!err.message.contains("secret"), "{err}");
    }

    #[tokio::test]
    async fn upload_small_and_download_back() {
        let (dir, storage) = fs_storage();
        let content = data(5000);
        let src = dir.path().join("out.jpg");
        std::fs::write(&src, &content).unwrap();
        let n = storage
            .upload("derived/m/r/w320.jpg", &src, "image/jpeg")
            .await
            .unwrap();
        assert_eq!(n, 5000);
        let stored = dir.path().join("store/derived/m/r/w320.jpg");
        assert_eq!(std::fs::read(&stored).unwrap(), content);
        assert_eq!(files(&dir.path().join("store")), ["derived/m/r/w320.jpg"]);

        // Uploading again overwrites.
        std::fs::write(&src, b"new").unwrap();
        assert_eq!(
            storage
                .upload("derived/m/r/w320.jpg", &src, "image/jpeg")
                .await
                .unwrap(),
            3
        );
        assert_eq!(std::fs::read(&stored).unwrap(), b"new");
    }

    #[tokio::test]
    async fn upload_multipart_on_filesystem() {
        let (dir, mut storage) = fs_storage();
        storage.multipart_threshold = 1000;
        storage.part_size = 333;
        let content = data(10_000);
        let src = dir.path().join("video.mp4");
        std::fs::write(&src, &content).unwrap();
        let n = storage
            .upload("derived/m/r/video-1080p.mp4", &src, "video/mp4")
            .await
            .unwrap();
        assert_eq!(n, 10_000);
        let stored = dir.path().join("store/derived/m/r/video-1080p.mp4");
        assert_eq!(std::fs::read(&stored).unwrap(), content);
        // No staging files left next to it.
        assert_eq!(
            files(&dir.path().join("store")),
            ["derived/m/r/video-1080p.mp4"]
        );
    }

    #[tokio::test]
    async fn upload_missing_source_writes_nothing() {
        let (dir, storage) = fs_storage();
        let err = storage
            .upload("derived/x", &dir.path().join("nope"), "image/jpeg")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Internal);
        assert!(!err.message.contains(dir.path().to_str().unwrap()), "{err}");
        assert!(files(&dir.path().join("store")).is_empty());
    }

    #[tokio::test]
    async fn percent_keys_stay_literal_on_filesystem() {
        let (dir, storage) = fs_storage();
        let src = dir.path().join("f");
        std::fs::write(&src, b"x").unwrap();
        storage
            .upload("derived/%2e%2e/f", &src, "text/plain")
            .await
            .unwrap();
        assert_eq!(files(&dir.path().join("store")), ["derived/%2e%2e/f"]);
        let got = storage
            .download("derived/%2e%2e/f", &dir.path().join("g"), 10)
            .await
            .unwrap();
        assert_eq!(got.bytes, 1);
    }

    #[tokio::test]
    async fn unicode_keys_round_trip() {
        let (dir, storage) = fs_storage();
        let src = dir.path().join("f");
        std::fs::write(&src, b"hello").unwrap();
        let key = "derived/médias/写真 1.jpg";
        storage.upload(key, &src, "image/jpeg").await.unwrap();
        let got = storage
            .download(key, &dir.path().join("g"), 10)
            .await
            .unwrap();
        assert_eq!(got.sha256, sha256_hex(b"hello"));
    }

    #[tokio::test]
    async fn delete_is_idempotent() {
        let (dir, storage) = fs_storage();
        let src = dir.path().join("f");
        std::fs::write(&src, b"x").unwrap();
        storage
            .upload("derived/a/f", &src, "text/plain")
            .await
            .unwrap();
        storage.delete("derived/a/f").await.unwrap();
        assert!(!dir.path().join("store/derived/a/f").exists());
        storage.delete("derived/a/f").await.unwrap();
        storage.delete("derived/never/was").await.unwrap();
    }

    #[tokio::test]
    async fn content_type_is_stored() {
        let memory = Arc::new(InMemory::new());
        let mut storage = Storage::from_store(memory.clone(), true);
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("f");
        std::fs::write(&src, data(2500)).unwrap();

        storage
            .upload("derived/small.avif", &src, "image/avif")
            .await
            .unwrap();
        storage.multipart_threshold = 1000;
        storage.part_size = 1000;
        storage
            .upload("derived/big.mp4", &src, "video/mp4")
            .await
            .unwrap();

        for (key, content_type) in [
            ("derived/small.avif", "image/avif"),
            ("derived/big.mp4", "video/mp4"),
        ] {
            let result = memory.get(&ObjectPath::from(key)).await.unwrap();
            assert_eq!(
                result
                    .attributes
                    .get(&Attribute::ContentType)
                    .map(|v| v.as_ref()),
                Some(content_type),
                "{key}"
            );
            assert_eq!(result.bytes().await.unwrap().as_ref(), data(2500));
        }

        let got = storage
            .download("derived/big.mp4", &dir.path().join("dl"), 2500)
            .await
            .unwrap();
        assert_eq!(got.sha256, sha256_hex(&data(2500)));
        let err = storage
            .download("derived/missing", &dir.path().join("dl"), 2500)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::SourceNotFound);
    }

    #[test]
    fn s3_builds_without_network() {
        // Building does no I/O; this checks the option wiring is accepted.
        let config = StorageConfig {
            backend: StorageBackend::S3,
            bucket: Some("media".into()),
            endpoint: Some("http://127.0.0.1:9000".into()),
            region: None,
            virtual_hosted_style: false,
            allow_http: true,
            root: None,
        };
        let storage = Storage::from_config(&config).unwrap();
        assert!(storage.attributes);
        assert!(!format!("{storage:?}").contains("127.0.0.1"));

        let config = StorageConfig {
            bucket: Some(String::new()),
            ..config
        };
        assert!(Storage::from_config(&config).is_err());
    }
}
