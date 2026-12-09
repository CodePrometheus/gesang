# Gesang Web Console

Static-first responsive PWA consuming `@gesang/sdk`.

## Development

```sh
pnpm install
pnpm dev
```

## Production Build & Test

```sh
pnpm typecheck
pnpm build
pnpm test
```

The static bundle is emitted to `dist/` with zero SSR runtime dependencies.
