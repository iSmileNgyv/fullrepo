# FullRepo

A self-hosted version control system: a Rust server, a Rust CLI and a VS Code extension.

```
cli/                 Rust workspace (cargo)
  crates/fullrepo-core     repository format, index, commit, branch, merge, stash (no network)
  crates/fullrepo-remote   HTTP client, pack codec, credentials, protocol v2
  crates/fullrepo-cli      the `fullrepo` binary (short alias: `fr`)
  crates/fullrepo-server   the server (axum + sqlx + PostgreSQL), binary `fullrepo-server`
  crates/fullrepo-release  release tooling for maintainers (manifest, publish, deployment status)
  DESIGN.md                format and protocol contract shared by server and CLI
contract-tests/      black-box HTTP contract tests for the server (API.md)
vscode/              VS Code extension (works through the CLI)
deploy/              server Dockerfile and deployment notes
release/             release build script, deployment metadata (components.toml), release notes
docker-compose.yml   local server + PostgreSQL
ROADMAP.md           planned work
```

## Server

```bash
cp .env.example .env              # set the Keycloak client secret and your public URL (see deploy/README.md)
docker compose up -d --build      # http://127.0.0.1:8081
```

## CLI

Prebuilt from your FullRepo server (macOS and Linux; Windows and Homebrew in [docs/RELEASES.md](docs/RELEASES.md)):

```bash
curl -fsSL https://<your FullRepo server>/install.sh | sh
fr self-update                     # later: newest release, SHA-256 verified (--rollback to go back)
```

From source:

```bash
cd cli && cargo build --release   # target/release/fullrepo and target/release/fr
cargo install --locked --path cli/crates/fullrepo-cli
```

```bash
fullrepo init
fr save "first commit"             # stage all changes and commit
fr changes                         # local changes and origin divergence
fr undo --list                     # inspect recent operations before undoing
fr login http://127.0.0.1:8081       # browser sign-in (SSO), stores a personal access token
fullrepo push
```

Repository data lives in `.fullrepo/`; ignore rules in `.fullrepoignore`.

## Tests

PostgreSQL for the server tests runs in Docker (`fullrepo-test-pg`, port 55432).

```bash
cd cli && cargo test                          # core, remote, CLI and server tests
cd cli && bash e2e/run.sh                     # end-to-end: real server + CLI
contract-tests/run.sh                         # HTTP contract suite against the release server
cd vscode && npm run compile && npm test      # extension
```
