# darkroom on Google Cloud Run

Build and push the image to Artifact Registry, then deploy with authentication
turned on (Cloud Run is reachable from the internet unless you restrict ingress):

```sh
gcloud run deploy darkroom \
  --image REGION-docker.pkg.dev/PROJECT/REPO/darkroom:VERSION \
  --region REGION \
  --cpu 2 --memory 8Gi \
  --concurrency 1 \
  --timeout 900 \
  --no-cpu-throttling \
  --set-env-vars DARKROOM__AUTH__MODE=hmac \
  --set-env-vars DARKROOM__STORAGE__BACKEND=s3,DARKROOM__STORAGE__BUCKET=BUCKET \
  --set-env-vars DARKROOM__STORAGE__ENDPOINT=https://storage.googleapis.com,DARKROOM__STORAGE__REGION=auto \
  --set-secrets DARKROOM_AUTH_SECRET=darkroom-hmac:latest \
  --set-secrets AWS_ACCESS_KEY_ID=darkroom-hmac-key-id:latest,AWS_SECRET_ACCESS_KEY=darkroom-hmac-key-secret:latest
```

Notes:

- `--concurrency 1` matches darkroom's one-job-per-instance default; Cloud Run then
  starts more instances for parallel jobs.
- Google Cloud Storage is used through its S3-compatible XML API with HMAC keys
  for a service account that can only read the source prefix and write the output
  prefix.
- `--timeout` must be at least `limits.job_timeout_s`.
- Cloud Run's filesystem is in memory: `/tmp` counts against `--memory`, so leave
  room for the source file and its outputs.
