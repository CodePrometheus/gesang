import { useRef, useState } from "react";
import { GesangClient } from "@gesang/sdk";

interface WebAuthnSignalStatic {
  signalUnknownCredential?: (options: { rpId: string; credentialId: string }) => Promise<void>;
}

interface SignInViewProps {
  logoSrc: string;
  defaultBaseUrl: string;
  onAuthenticated: (baseUrl: string, token: string) => void;
  onAnnounce: (msg: string) => void;
}

function base64UrlToBuffer(b64u: string): ArrayBuffer {
  const padded = b64u.replace(/-/g, "+").replace(/_/g, "/");
  const bin = atob(padded.padEnd(Math.ceil(padded.length / 4) * 4, "="));
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) {
    bytes[i] = bin.charCodeAt(i);
  }
  return bytes.buffer;
}

function bufferToBase64Url(buf: ArrayBuffer): string {
  const bytes = new Uint8Array(buf);
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/**
 * Standalone editorial Sign-In view supporting:
 * 1. Argon2id Master Password + HttpOnly Session Cookie
 * 2. WebAuthn Passkey / Touch ID discovery login (never derives rpId client-side)
 * 3. Collapsible legacy Bearer API token fallback for scripts/headless access
 */
export function SignInView({
  logoSrc,
  defaultBaseUrl,
  onAuthenticated,
  onAnnounce,
}: SignInViewProps) {
  const [baseUrl, setBaseUrl] = useState(defaultBaseUrl);
  const [password, setPassword] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const [legacyToken, setLegacyToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const webAuthnAbortRef = useRef<AbortController | null>(null);

  const normalizedOrigin = () =>
    (baseUrl.trim() || window.location.origin).replace(/\/+$/, "");

  async function handlePasswordSignIn(e: React.FormEvent) {
    e.preventDefault();
    if (!password) {
      setError("Master password is required.");
      return;
    }
    setBusy(true);
    setError(null);
    const origin = normalizedOrigin();
    const client = new GesangClient({ baseUrl: origin });
    try {
      await client.loginWithPassword(password, {
        issueBearer: false,
        deviceName: "web-browser",
      });
      setPassword("");
      onAnnounce("Signed in to Gesang Hub.");
      onAuthenticated(origin, "");
    } catch (err) {
      setError(
        err instanceof Error
          ? err.message
          : "Sign-in failed. Check your server URL and master password.",
      );
    } finally {
      setBusy(false);
    }
  }

  async function handlePasskeySignIn() {
    if (!window.PublicKeyCredential) {
      setError("Passkeys are not supported in this browser.");
      return;
    }
    webAuthnAbortRef.current?.abort();
    const abortController = new AbortController();
    webAuthnAbortRef.current = abortController;
    setBusy(true);
    setError(null);
    const origin = normalizedOrigin();
    const client = new GesangClient({ baseUrl: origin });
    let lastRpId: string | undefined;
    let lastCredId: string | undefined;
    try {
      const { challengeId, options } = await client.passkeyLoginOptions();
      const pubKey = (options as { publicKey?: Record<string, unknown> }).publicKey ?? options;
      const challengeRaw =
        typeof pubKey.challenge === "string"
          ? base64UrlToBuffer(pubKey.challenge)
          : (pubKey.challenge as ArrayBuffer);
      const rpId = typeof pubKey.rpId === "string" ? pubKey.rpId : undefined;
      lastRpId = rpId;
      const requestOptions: CredentialRequestOptions = {
        signal: abortController.signal,
        publicKey: {
          challenge: challengeRaw,
          rpId,
          timeout: typeof pubKey.timeout === "number" ? pubKey.timeout : 60_000,
          userVerification:
            (pubKey.userVerification as UserVerificationRequirement | undefined) ?? "preferred",
        },
      };
      const cred = (await navigator.credentials.get(requestOptions)) as PublicKeyCredential | null;
      if (!cred) {
        setError("Passkey verification was canceled.");
        return;
      }
      lastCredId = cred.id;
      const assertion = cred.response as AuthenticatorAssertionResponse;
      const payload = {
        id: cred.id,
        rawId: bufferToBase64Url(cred.rawId),
        type: cred.type,
        response: {
          authenticatorData: bufferToBase64Url(assertion.authenticatorData),
          clientDataJSON: bufferToBase64Url(assertion.clientDataJSON),
          signature: bufferToBase64Url(assertion.signature),
          userHandle: assertion.userHandle
            ? bufferToBase64Url(assertion.userHandle)
            : null,
        },
      };
      await client.passkeyLoginVerify(challengeId, payload);
      onAnnounce("Signed in with Passkey.");
      onAuthenticated(origin, "");
    } catch (err) {
      const status = (err as { status?: number })?.status;
      if (status === 404) {
        const pkStatic = window.PublicKeyCredential as unknown as WebAuthnSignalStatic;
        if (pkStatic.signalUnknownCredential && lastRpId && lastCredId) {
          void pkStatic
            .signalUnknownCredential({ rpId: lastRpId, credentialId: lastCredId })
            .catch(() => undefined);
        }
        setError("This passkey is no longer recognized by the hub.");
      } else {
        setError(err instanceof Error ? err.message : "Passkey sign-in failed.");
      }
    } finally {
      if (webAuthnAbortRef.current === abortController) {
        webAuthnAbortRef.current = null;
      }
      setBusy(false);
    }
  }

  async function handleLegacyTokenSubmit(e: React.FormEvent) {
    e.preventDefault();
    const cleaned = legacyToken.trim();
    if (!cleaned) {
      setError("Bearer token is required.");
      return;
    }
    setBusy(true);
    setError(null);
    const origin = normalizedOrigin();
    const probe = new GesangClient({ baseUrl: origin, token: cleaned });
    try {
      await probe.listNodes();
      setLegacyToken("");
      onAnnounce("Connected with API token.");
      onAuthenticated(origin, cleaned);
    } catch (err) {
      setError(
        err instanceof Error
          ? `Could not verify token against ${origin}: ${err.message}`
          : "Authentication failed.",
      );
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="connect-screen">
      <div className="connect-card">
        <div className="connect-header">
          <img src={logoSrc} alt="" className="brand-mark-lg" />
          <h1>Sign in to Gesang</h1>
          <p className="muted text-sm">
            Enter your hub master password or use Touch ID / Passkey to continue.
          </p>
        </div>

        {error && (
          <div className="callout callout-err" role="alert">
            {error}
          </div>
        )}

        <form className="dialog-form" onSubmit={(e) => void handlePasswordSignIn(e)}>
          <div className="field">
            <label htmlFor="signin-hub-url">Hub URL</label>
            <input
              id="signin-hub-url"
              type="url"
              className="input mono"
              placeholder={window.location.origin}
              value={baseUrl}
              onChange={(e) => setBaseUrl(e.target.value)}
            />
          </div>

          <div className="field">
            <label htmlFor="signin-username">Account</label>
            <input
              id="signin-username"
              name="username"
              type="text"
              className="input"
              defaultValue="owner"
              autoComplete="username webauthn"
              spellCheck={false}
            />
          </div>

          <div className="field">
            <label htmlFor="signin-password">Master password</label>
            <div className="inline-form">
              <input
                id="signin-password"
                name="password"
                type={showPassword ? "text" : "password"}
                className="input"
                autoComplete="current-password"
                enterKeyHint="done"
                required
                value={password}
                onChange={(e) => setPassword(e.target.value)}
              />
              <button
                type="button"
                className="btn"
                onClick={() => setShowPassword((prev) => !prev)}
                aria-label={showPassword ? "Hide password" : "Show password"}
              >
                {showPassword ? "Hide" : "Show"}
              </button>
            </div>
          </div>

          <button type="submit" className="btn btn-primary" disabled={busy}>
            {busy ? "Signing in..." : "Sign in"}
          </button>

          <button
            type="button"
            className="btn"
            disabled={busy}
            onClick={() => void handlePasskeySignIn()}
          >
            Sign in with Passkey / Fingerprint
          </button>
        </form>

        <details className="raw-detail">
          <summary>Use legacy API token</summary>
          <form className="dialog-form mt-2" onSubmit={(e) => void handleLegacyTokenSubmit(e)}>
            <div className="field">
              <label htmlFor="legacy-token">Bearer token</label>
              <input
                id="legacy-token"
                type="password"
                className="input mono"
                autoComplete="off"
                value={legacyToken}
                onChange={(e) => setLegacyToken(e.target.value)}
              />
            </div>
            <button type="submit" className="btn" disabled={busy}>
              Connect with token
            </button>
          </form>
        </details>
      </div>
    </div>
  );
}
