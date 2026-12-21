// Example Worker that forwards darkroom jobs to a container instance.
// One Durable Object (and so one container) per instance name: spread jobs over
// a few names to run several at once, since darkroom runs one job per instance.
import { Container, getContainer } from "@cloudflare/containers";

interface Env {
  DARKROOM: DurableObjectNamespace<Darkroom>;
  R2_ENDPOINT: string;
  R2_BUCKET: string;
  R2_ACCESS_KEY_ID: string;
  R2_SECRET_ACCESS_KEY: string;
}

export class Darkroom extends Container<Env> {
  defaultPort = 8080;
  sleepAfter = "5m";

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.envVars = {
      DARKROOM__STORAGE__BACKEND: "s3",
      DARKROOM__STORAGE__ENDPOINT: env.R2_ENDPOINT,
      DARKROOM__STORAGE__BUCKET: env.R2_BUCKET,
      DARKROOM__STORAGE__REGION: "auto",
      AWS_ACCESS_KEY_ID: env.R2_ACCESS_KEY_ID,
      AWS_SECRET_ACCESS_KEY: env.R2_SECRET_ACCESS_KEY,
      // Private networking already protects the container.
      DARKROOM__AUTH__MODE: "none",
    };
  }
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    // Only accept calls from your own code (e.g. a service binding or a queue
    // consumer in the same Worker). Never expose this fetch handler publicly
    // without authentication.
    const url = new URL(request.url);
    if (url.pathname !== "/v1/jobs" && url.pathname !== "/healthz") {
      return new Response("not found", { status: 404 });
    }
    const slot = Math.floor(Math.random() * 4); // up to max_instances
    return getContainer(env.DARKROOM, `darkroom-${slot}`).fetch(request);
  },
};
