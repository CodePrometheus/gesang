import type { ApiProblem } from "./types.js";

/**
 * Structured HTTP API error mapped from `ApiProblem` or non-2xx responses.
 */
export class GesangApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly problem: ApiProblem | undefined;
  readonly retryAfterMs: number | undefined;
  readonly headers: Headers;

  constructor(options: {
    status: number;
    message: string;
    code?: string | undefined;
    problem?: ApiProblem | undefined;
    retryAfterMs?: number | undefined;
    headers?: Headers | undefined;
  }) {
    super(options.message);
    this.name = "GesangApiError";
    this.status = options.status;
    this.code = options.code ?? options.problem?.code ?? `http_${options.status}`;
    this.problem = options.problem;
    this.retryAfterMs = options.retryAfterMs;
    this.headers = options.headers ?? new Headers();
  }

  get isConflict(): boolean {
    return this.status === 409 || this.code === "conflict";
  }

  get isUnauthorized(): boolean {
    return this.status === 401;
  }

  get isForbidden(): boolean {
    return this.status === 403;
  }

  get isNotFound(): boolean {
    return this.status === 404;
  }

  get isRetryable(): boolean {
    return this.status === 429 || this.status === 502 || this.status === 503 || this.status === 504;
  }
}

/**
 * Raised when downloaded artifact bytes fail SHA-256 verification.
 */
export class ArtifactIntegrityError extends Error {
  readonly expectedSha256: string;
  readonly actualSha256: string;

  constructor(expectedSha256: string, actualSha256: string) {
    super(`Artifact SHA-256 mismatch: expected ${expectedSha256}, got ${actualSha256}`);
    this.name = "ArtifactIntegrityError";
    this.expectedSha256 = expectedSha256;
    this.actualSha256 = actualSha256;
  }
}

/**
 * Raised when an SSE stream receives malformed frames or unrecoverable errors.
 */
export class SseProtocolError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "SseProtocolError";
  }
}
