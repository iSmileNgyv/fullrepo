# FullRepo web

FullRepo uses the Next.js App Router, TypeScript, and the existing Rust API. The browser keeps using the typed API client in `src/lib/api.ts`. Rust owns identity, authorization, sessions, CSRF, tokens, and every business operation.

## Local preview

Use Node.js 22 LTS and a local Rust API. Register the local frontend URL with a development ISO/OIDC client and configure Rust with `FULLREPO_PUBLIC_BASE_URL=http://localhost:5173`. For plain HTTP on loopback, set `FULLREPO_AUTH_COOKIE_SECURE=false` in Rust. Keep the registered redirect URI and browser origin consistent, including the hostname.

```sh
cd web
npm ci
FULLREPO_SERVER=http://localhost:8081 npm run dev
```

Open `http://localhost:5173`. Next rewrites same-origin `/api`, `/auth`, `/mcp`, `/.well-known`, and `/healthz` for local HTTP preview. Run external MCP clients, CLI, and runners against Rust directly during local development. The preview app can also run with the isolated browser test fixture by starting `node tests/fixture.mjs` in another terminal and using `FULLREPO_SERVER=http://127.0.0.1:4190 npm run dev -- --hostname 127.0.0.1`. Open `http://127.0.0.1:5173/login`.

## Build and deploy the web component

```sh
cd web
npm ci
npm run lint
npm run typecheck
npm run build
```

For a local production preview, set `FULLREPO_SERVER` **when building** and run `PORT=5173 npm start`. The production container uses Next's standalone server and delegates API routing to the edge.

```sh
docker build -t fullrepo-web:local web
docker run --rm -p 127.0.0.1:3000:3000 fullrepo-web:local
```

Run those Docker commands from the repository root. Keep both component ports private behind the existing HTTPS origin. Use this routing pattern inside the FullRepo site's Caddy block and substitute the actual private upstream names.

```caddyfile
@rust path /api /api/* /auth /auth/* /mcp /mcp/* /.well-known /.well-known/* /healthz /runner /runner/*
handle @rust {
    reverse_proxy fullrepo-server:8081
}
handle {
    reverse_proxy fullrepo-web:3000
}
```

Keep raw paths, query strings, Origin, forwarded host and scheme, cookies, redirect locations, streaming responses, and WebSocket upgrades intact. Do not cache auth or API responses at the proxy. Keep existing secrets, OIDC registration, and `FULLREPO_PUBLIC_BASE_URL` on the Rust service. The standalone image includes Next's static assets. Runtime-created repository keys and slash-containing branches resolve through App Router dynamic and catch-all segments. A static export cannot enumerate these routes.

The root API Compose example remains server plus PostgreSQL. An existing Rust image can serve behind the new edge routes without being rebuilt. New server-only builds omit the bundled Vite assets.

## Design system and library choices

- `src/index.css` defines semantic canvas, surface, text, border, accent, status, and diff tokens and Tailwind mappings. Geist and Geist Mono are self-hosted with Fontsource under their font licenses.
- `components/ui.tsx` contains buttons, inputs, surfaces, badges, skeletons, and errors. `AppShell` supplies the workspace navigation and `RepoLayout` supplies permission-aware context. Add future pages through an App Router segment and the appropriate navigation group once the corresponding API exists.
- The [shadcn sidebar](https://ui.shadcn.com/docs/components/sidebar) and [dashboard blocks](https://ui.shadcn.com/blocks) were reviewed. FullRepo uses their sidebar structure and composes Radix Dialog directly with the existing UI. The generic dashboard blocks would add components and data surfaces with no matching repository workflow. [shadcn MIT license](https://github.com/shadcn-ui/ui/blob/main/LICENSE.md), [Radix MIT license](https://github.com/radix-ui/primitives/blob/main/LICENSE)
- cmdk handles palette navigation, next-themes handles persisted system and explicit themes, Sonner provides operation feedback, and React Resizable Panels provides keyboard-adjustable code panes. [cmdk MIT](https://github.com/pacocoursey/cmdk/blob/main/LICENSE), [next-themes MIT](https://github.com/pacocoursey/next-themes/blob/main/LICENSE), [Sonner MIT](https://github.com/emilkowalski/sonner/blob/main/LICENSE.md), [React Resizable Panels MIT](https://github.com/bvaughn/react-resizable-panels/blob/main/LICENSE.md)
- TanStack Query retains the existing cache. TanStack Virtual renders large source directories and source files while preserving file and line links. Automation history remains API-bounded and paginated where supported. [TanStack Virtual MIT](https://github.com/TanStack/virtual/blob/main/LICENSE)
- The lazy Shiki source viewer and unified/split diff already accept Rust's patch and file model and preserve line anchors. Monaco and Git Diff View were reviewed as alternatives. Keeping the existing rendering avoids a duplicate editor engine and patch conversion. [Shiki MIT](https://github.com/shikijs/shiki/blob/main/LICENSE), [Monaco MIT](https://github.com/microsoft/monaco-editor/blob/main/LICENSE), [Git Diff View](https://github.com/MrWangJustToDo/git-diff-view)

## Browser validation and visual evidence

```sh
cd web
npx playwright install chromium
npm test
```

The suite starts a dedicated loopback API fixture. Its credentials and content are synthetic. Set `FULLREPO_SCREENSHOTS` to an output directory to capture desktop/mobile and light/dark PNGs. For before/after capture, also set `FULLREPO_BASELINE_WEB` to the baseline commit's `web` directory with its own installed Vite dependencies. Example from the new checkout's `web` directory:

```sh
FULLREPO_BASELINE_WEB=/path/to/baseline/web \
FULLREPO_SCREENSHOTS=/tmp/fullrepo-screenshots npm test
```

To exercise the production build with the fixture, first build with `FULLREPO_SERVER=http://127.0.0.1:4190 npm run build`, then set `FULLREPO_TEST_PRODUCTION=1` when running the browser suite. See [the feature inventory](../docs/FRONTEND_MODERNIZATION.md) for verification coverage.
