# @gesang/sdk

TypeScript OpenAPI 3.1 + SSE client and dual-track extension devkit for Gesang.

## Client

```ts
import { GesangClient } from "@gesang/sdk";

const client = new GesangClient({
  baseUrl: "http://127.0.0.1:8080",
  token: process.env.GESANG_TOKEN,
});

const session = await client.self();
for await (const event of client.streamEvents(session.agent.id)) {
  console.log(event.kind, event.id);
}
```

## Extensions

```ts
import {
  defineIsolatedExtension,
  serveIsolatedExtension,
  validateExtensionManifest,
} from "@gesang/sdk/extensions";
```
