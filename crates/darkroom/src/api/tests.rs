use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hmac::{Hmac, Mac};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::sync::Semaphore;
use tower::ServiceExt;

use super::*;
use crate::config::Config;
use crate::schema::{JobKind, Metadata, Placeholder, SCHEMA_VERSION, SourceInfo, Timings, Warning};
use crate::tools::Tools;

const SECRET: &[u8] = b"test-secret-0123456789";

fn test_state(mode: AuthMode, max_jobs: usize) -> Arc<AppState> {
    let toml = r#"
        [storage]
        backend = "filesystem"
        root = "/nonexistent/darkroom-test-store"

        [tools]
        vips = "/nonexistent/darkroom-test/vips"
        vipsheader = "/nonexistent/darkroom-test/vipsheader"
        ffmpeg = "/nonexistent/darkroom-test/ffmpeg"
        ffprobe = "/nonexistent/darkroom-test/ffprobe"
        exiftool = "/nonexistent/darkroom-test/exiftool"
    "#;
    let mut config = Config::from_toml_and_env(toml, []).unwrap();
    // Set after loading: validation reads the secret from the process environment.
    config.auth.mode = mode;
    config.server.max_concurrent_jobs = max_jobs;
    config.server.max_body_bytes = 4096;
    Arc::new(AppState {
        tools: Tools::new(config.tools.clone()),
        storage: crate::storage::Storage::filesystem(
            &std::env::temp_dir().join("darkroom-api-tests"),
        )
        .unwrap(),
        jobs: Arc::new(Semaphore::new(max_jobs)),
        auth_secret: (mode != AuthMode::None).then(|| SECRET.to_vec()),
        config,
    })
}

fn sample_response(job_id: &str) -> JobResponse {
    JobResponse {
        schema_version: SCHEMA_VERSION,
        job_id: job_id.to_string(),
        kind: JobKind::Photo,
        profile: "web-photo".into(),
        source: SourceInfo {
            key: "originals/a.jpg".into(),
            format: "jpeg".into(),
            mime: "image/jpeg".into(),
            bytes: 1234,
            sha256: "00".repeat(32),
        },
        metadata: Metadata {
            width: 10,
            height: 20,
            ..Metadata::default()
        },
        placeholder: Placeholder::default(),
        outputs: vec![],
        timings_ms: Timings::default(),
        warnings: vec![Warning::new("no_utc_offset", "unknown offset")],
    }
}

fn ok_runner() -> JobRunner {
    Arc::new(|_state, req| Box::pin(async move { Ok(sample_response(&req.job_id)) }))
}

fn app(mode: AuthMode) -> Router {
    router_with_runner(test_state(mode, 1), ok_runner())
}

fn valid_body() -> Value {
    json!({
        "job_id": "job_01",
        "source": { "key": "originals/a.jpg" },
        "output": { "prefix": "derived/job_01/" },
        "profile": "web-photo",
    })
}

fn post() -> axum::http::request::Builder {
    Request::post("/v1/jobs").header("content-type", "application/json")
}

fn json_post(body: &Value) -> Request<Body> {
    post().body(Body::from(body.to_string())).unwrap()
}

async fn send(app: Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, body)
}

fn assert_error(
    (status, body): &(StatusCode, Value),
    want_status: u16,
    code: &str,
    job_id: Option<&str>,
) {
    assert_eq!(status.as_u16(), want_status, "{body}");
    assert_eq!(body["schema_version"], 1);
    assert_eq!(body["error"]["code"], code, "{body}");
    assert_eq!(body["error"]["job_id"], json!(job_id), "{body}");
    let retryable = matches!(code, "storage_error" | "busy" | "timeout" | "internal");
    assert_eq!(body["error"]["retryable"], retryable);
    assert!(body["error"]["message"].is_string());
}

fn now() -> i64 {
    now_unix()
}

fn sign(ts: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET).unwrap();
    mac.update(ts.as_bytes());
    mac.update(b".");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

fn hmac_post(ts: &str, sig: &str, body: &str) -> Request<Body> {
    post()
        .header("x-darkroom-timestamp", ts)
        .header("x-darkroom-signature", sig)
        .body(Body::from(body.to_string()))
        .unwrap()
}

// ---------------------------------------------------------------- healthz

#[tokio::test]
async fn healthz_reports_version_and_null_tools_without_auth() {
    let app = app(AuthMode::Hmac);
    let (status, body) = send(
        app.clone(),
        Request::get("/healthz").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "tools": { "vips": null, "ffmpeg": null, "ffprobe": null, "exiftool": null },
        })
    );
    // Cached: a second call returns the same body.
    let (status2, body2) = send(app, Request::get("/healthz").body(Body::empty()).unwrap()).await;
    assert_eq!(status2, StatusCode::OK);
    assert_eq!(body, body2);
}

#[tokio::test]
async fn unknown_route_and_wrong_method_keep_axum_defaults() {
    let (status, _) = send(
        app(AuthMode::None),
        Request::get("/nope").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(
        app(AuthMode::None),
        Request::get("/v1/jobs").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

// ---------------------------------------------------------------- auth

#[tokio::test]
async fn none_mode_needs_no_credentials() {
    let (status, body) = send(app(AuthMode::None), json_post(&valid_body())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn bearer_missing_invalid_and_valid() {
    let r = send(app(AuthMode::Bearer), json_post(&valid_body())).await;
    assert_error(&r, 401, "unauthorized", None);

    for bad in [
        "Bearer wrong-secret",
        "Bearer test-secret-012345678",
        "Bearer test-secret-01234567890",
        "Basic dGVzdA==",
        "Bearer ",
        "Bearertest-secret-0123456789",
    ] {
        let req = post()
            .header("authorization", bad)
            .body(Body::from(valid_body().to_string()))
            .unwrap();
        let r = send(app(AuthMode::Bearer), req).await;
        assert_error(&r, 401, "unauthorized", None);
    }

    for good in [
        "Bearer test-secret-0123456789",
        "bearer test-secret-0123456789",
    ] {
        let req = post()
            .header("authorization", good)
            .body(Body::from(valid_body().to_string()))
            .unwrap();
        let (status, body) = send(app(AuthMode::Bearer), req).await;
        assert_eq!(status, StatusCode::OK, "{good}: {body}");
    }
}

#[tokio::test]
async fn auth_is_checked_before_the_body_is_parsed() {
    let req = post()
        .header("authorization", "Bearer nope")
        .body(Body::from("{not json"))
        .unwrap();
    let r = send(app(AuthMode::Bearer), req).await;
    assert_error(&r, 401, "unauthorized", None);
}

#[tokio::test]
async fn hmac_valid_signature_lower_and_upper_hex() {
    let body = valid_body().to_string();
    let ts = now().to_string();
    let sig = sign(&ts, body.as_bytes());
    for s in [sig.clone(), sig.to_uppercase()] {
        let (status, resp) = send(
            app(AuthMode::Hmac),
            hmac_post(&ts, &format!("v1={s}"), &body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{resp}");
    }
}

#[tokio::test]
async fn hmac_bad_signature() {
    let body = valid_body().to_string();
    let ts = now().to_string();
    // Signed over a different body.
    let sig = sign(&ts, b"{}");
    let r = send(
        app(AuthMode::Hmac),
        hmac_post(&ts, &format!("v1={sig}"), &body),
    )
    .await;
    assert_error(&r, 401, "unauthorized", None);
}

#[tokio::test]
async fn hmac_stale_timestamp() {
    let body = valid_body().to_string();
    for ts in [now() - 301, now() + 301] {
        let ts = ts.to_string();
        let sig = sign(&ts, body.as_bytes());
        let r = send(
            app(AuthMode::Hmac),
            hmac_post(&ts, &format!("v1={sig}"), &body),
        )
        .await;
        assert_error(&r, 401, "unauthorized", None);
    }
    // Inside the window is fine.
    let ts = (now() - 200).to_string();
    let sig = sign(&ts, body.as_bytes());
    let (status, _) = send(
        app(AuthMode::Hmac),
        hmac_post(&ts, &format!("v1={sig}"), &body),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn hmac_malformed_or_missing_headers() {
    let body = valid_body().to_string();
    let ts = now().to_string();
    let sig = sign(&ts, body.as_bytes());
    let cases = [
        (ts.clone(), sig.clone()),                // no "v1=" prefix
        (ts.clone(), format!("v2={sig}")),        // wrong version
        (ts.clone(), "v1=zz".to_string()),        // not hex
        (ts.clone(), "v1=".to_string()),          // empty
        ("12a".to_string(), format!("v1={sig}")), // timestamp not a number
        ("-5".to_string(), format!("v1={sig}")),  // negative
        (String::new(), format!("v1={sig}")),     // empty timestamp
    ];
    for (ts, sig) in cases {
        let r = send(app(AuthMode::Hmac), hmac_post(&ts, &sig, &body)).await;
        assert_error(&r, 401, "unauthorized", None);
    }
    // Missing both headers.
    let r = send(app(AuthMode::Hmac), json_post(&valid_body())).await;
    assert_error(&r, 401, "unauthorized", None);
    // Missing the signature only.
    let req = post()
        .header("x-darkroom-timestamp", &ts)
        .body(Body::from(body.clone()))
        .unwrap();
    let r = send(app(AuthMode::Hmac), req).await;
    assert_error(&r, 401, "unauthorized", None);
}

// ---------------------------------------------------------------- request parsing

#[tokio::test]
async fn bad_json_is_400_with_null_job_id() {
    let req = post().body(Body::from("{not json")).unwrap();
    let r = send(app(AuthMode::None), req).await;
    assert_error(&r, 400, "invalid_request", None);
}

#[tokio::test]
async fn schema_error_echoes_a_valid_job_id() {
    let mut body = valid_body();
    body.as_object_mut().unwrap().remove("source");
    let r = send(app(AuthMode::None), json_post(&body)).await;
    assert_error(&r, 400, "invalid_request", Some("job_01"));
}

#[tokio::test]
async fn wrong_content_type_is_400() {
    let req = Request::post("/v1/jobs")
        .header("content-type", "text/plain")
        .body(Body::from(valid_body().to_string()))
        .unwrap();
    let r = send(app(AuthMode::None), req).await;
    assert_error(&r, 400, "invalid_request", None);

    let req = Request::post("/v1/jobs")
        .body(Body::from(valid_body().to_string()))
        .unwrap();
    let r = send(app(AuthMode::None), req).await;
    assert_error(&r, 400, "invalid_request", None);

    let req = Request::post("/v1/jobs")
        .header("content-type", "Application/JSON; charset=utf-8")
        .body(Body::from(valid_body().to_string()))
        .unwrap();
    let (status, _) = send(app(AuthMode::None), req).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn body_over_limit_is_400() {
    let mut body = valid_body();
    body["padding"] = json!("x".repeat(5000));
    let r = send(app(AuthMode::None), json_post(&body)).await;
    assert_error(&r, 400, "invalid_request", None);
}

#[tokio::test]
async fn stalled_body_times_out_with_400() {
    use futures::StreamExt;
    let mut state = test_state(AuthMode::None, 1);
    Arc::get_mut(&mut state)
        .unwrap()
        .config
        .server
        .body_timeout_s = 1;
    let app = router_with_runner(state.clone(), ok_runner());
    // Half a request, then nothing.
    let chunks =
        futures::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from("{\"job_id\":"))])
            .chain(futures::stream::pending());
    let req = post().body(Body::from_stream(chunks)).unwrap();
    let started = std::time::Instant::now();
    let r = send(app, req).await;
    assert_error(&r, 400, "invalid_request", None);
    assert!(
        r.1["error"]["message"]
            .as_str()
            .unwrap()
            .contains("within 1 s")
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    // No permit was taken.
    assert_eq!(state.jobs.available_permits(), 1);
}

#[tokio::test]
async fn invalid_job_id_is_400_with_null_job_id() {
    for id in ["", "has space", "a/b", "é", &"a".repeat(129)] {
        let mut body = valid_body();
        body["job_id"] = json!(id);
        let r = send(app(AuthMode::None), json_post(&body)).await;
        assert_error(&r, 400, "invalid_request", None);
    }
    let mut body = valid_body();
    body["job_id"] = json!("A-z_9".repeat(25) + "abc");
    let (status, _) = send(app(AuthMode::None), json_post(&body)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn unknown_profile_is_400() {
    let mut body = valid_body();
    body["profile"] = json!("nope");
    let r = send(app(AuthMode::None), json_post(&body)).await;
    assert_error(&r, 400, "invalid_request", Some("job_01"));
}

#[tokio::test]
async fn prefix_without_slash_is_400() {
    let mut body = valid_body();
    body["output"]["prefix"] = json!("derived/job_01");
    let r = send(app(AuthMode::None), json_post(&body)).await;
    assert_error(&r, 400, "invalid_request", Some("job_01"));
}

#[tokio::test]
async fn options_accept_empty_object_and_reject_unknown_fields() {
    let mut body = valid_body();
    body["options"] = json!({});
    let (status, _) = send(app(AuthMode::None), json_post(&body)).await;
    assert_eq!(status, StatusCode::OK);

    body["options"] = json!({ "raw_strategy": "develop" });
    let r = send(app(AuthMode::None), json_post(&body)).await;
    assert_error(&r, 400, "invalid_request", Some("job_01"));
}

#[tokio::test]
async fn unknown_top_level_field_is_400() {
    let mut body = valid_body();
    body["extra"] = json!(1);
    let r = send(app(AuthMode::None), json_post(&body)).await;
    assert_error(&r, 400, "invalid_request", Some("job_01"));
}

// ---------------------------------------------------------------- running

#[tokio::test]
async fn busy_when_no_permit_is_free() {
    let state = test_state(AuthMode::None, 1);
    let _held = state.jobs.clone().try_acquire_owned().unwrap();
    let r = send(
        router_with_runner(state, ok_runner()),
        json_post(&valid_body()),
    )
    .await;
    assert_error(&r, 503, "busy", Some("job_01"));
}

#[tokio::test]
async fn permit_is_held_while_the_job_runs_and_released_after() {
    let state = test_state(AuthMode::None, 1);
    let seen = state.clone();
    let runner: JobRunner = Arc::new(move |_s, req| {
        let free = seen.jobs.available_permits();
        Box::pin(async move {
            assert_eq!(free, 0);
            Ok(sample_response(&req.job_id))
        })
    });
    let (status, body) = send(
        router_with_runner(state.clone(), runner),
        json_post(&valid_body()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(state.jobs.available_permits(), 1);
}

#[tokio::test]
async fn runner_success_passes_the_response_through() {
    let (status, body) = send(app(AuthMode::None), json_post(&valid_body())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        serde_json::to_value(sample_response("job_01")).unwrap()
    );
}

#[tokio::test]
async fn runner_errors_map_to_status_and_retryable() {
    for (code, status, name) in [
        (ErrorCode::SourceNotFound, 404, "source_not_found"),
        (ErrorCode::UnsupportedFormat, 415, "unsupported_format"),
        (ErrorCode::DecodeFailed, 422, "decode_failed"),
        (ErrorCode::StorageError, 502, "storage_error"),
        (ErrorCode::Timeout, 504, "timeout"),
    ] {
        let runner: JobRunner = Arc::new(move |_s, _r| {
            Box::pin(async move { Err(JobError::new(code, "it went wrong")) })
        });
        let r = send(
            router_with_runner(test_state(AuthMode::None, 1), runner),
            json_post(&valid_body()),
        )
        .await;
        assert_error(&r, status, name, Some("job_01"));
        assert_eq!(r.1["error"]["message"], "it went wrong");
    }
}

#[tokio::test]
async fn runner_panic_is_500_internal() {
    let state = test_state(AuthMode::None, 1);
    let runner: JobRunner = Arc::new(|_s, _r| Box::pin(async { panic!("boom") }));
    let r = send(
        router_with_runner(state.clone(), runner),
        json_post(&valid_body()),
    )
    .await;
    assert_error(&r, 500, "internal", Some("job_01"));
    assert!(!r.1["error"]["message"].as_str().unwrap().contains("boom"));
    assert_eq!(state.jobs.available_permits(), 1);
}

#[test]
fn job_id_rules() {
    assert!(is_valid_job_id("01JFZ_abc-XYZ"));
    assert!(is_valid_job_id(&"a".repeat(128)));
    assert!(!is_valid_job_id(""));
    assert!(!is_valid_job_id(&"a".repeat(129)));
    assert!(!is_valid_job_id("a.b"));
    assert!(!is_valid_job_id("a\nb"));
}
