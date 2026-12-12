# Releases, downloads and updates (S3.2)

How FullRepo is versioned, built, published, installed, updated, rolled back and deployed, without users compiling
Rust. Everything runs on the user's own FullRepo server; no GitHub, GitHub Actions, package registry or other
service is required. Report and test evidence: [AI-CODING-S3.2-REPORT.md](AI-CODING-S3.2-REPORT.md).

## Versions and compatibility

- **One product version** for the server, the CLI (`fr`, also installed as `fullrepo`) and the native agent (inside
  `fr` on macOS and Linux): the workspace version in `cli/Cargo.toml` (`0.2.0`). Release builds set
  `FULLREPO_BUILD_VERSION` (which may carry a pre-release such as `0.2.0-beta.1`) and `FULLREPO_BUILD_COMMIT`;
  `fr --version`, `GET /api/version` and the version an agent reports to the server all show it.
- **Semantic versions** only for published releases. A pre-release (`X.Y.Z-…`) is on the `beta` channel; a release
  without one is `stable` (default) or `beta`. Order is semantic (`0.10.0` > `0.9.0`, `1.0.0-beta.10` >
  `1.0.0-beta.2`, `1.0.0` > `1.0.0-rc.1`).
- **Channels**: `stable` receives stable releases; `beta` receives beta and stable releases, whichever is newest.
- **Compatibility is declared, not assumed from equal versions**:
  - each release manifest has `compatibility.minimumServer` (default `<major>.<minor>.0`, so patch releases fit any
    server of their minor version) and `compatibility.runnerProtocol` (`1`);
  - the server advertises `minimumClient` (`FULLREPO_RELEASES_MINIMUM_CLIENT`, default `0.1.0`) and its runner
    protocol at `GET /api/version`;
  - `fr self-update` refuses a release that does not fit the server it updates from (`--force` overrides);
  - the VS Code extension declares `fullrepo.minimumCliVersion` in `package.json` and warns once when the CLI is older.

## Supported platforms

| Platform | Artifact | `fr` | `fr agent` | Verified in S3.2 |
| --- | --- | --- | --- | --- |
| macOS Apple silicon (arm64) | `fr-<v>-macos-arm64.tar.gz` | yes | yes | install.sh, update with a running agent, rollback, tamper rejection; Homebrew formula fetch and checksum (`brew install` itself blocked on the test Mac by outdated Command Line Tools) ([report](AI-CODING-S3.2-REPORT.md#test-results)) |
| macOS Intel (x86_64) | `fr-<v>-macos-x86_64.tar.gz` | yes | yes | under Rosetta 2 on Apple silicon: `--version`, init/add/commit, `agent --help`. Not run on Intel hardware |
| Linux arm64 (glibc ≥ 2.17) | `fr-<v>-linux-arm64.tar.gz` | yes | yes | Debian 12 container: install.sh, init/add/commit, self-update, rollback |
| Linux x86_64 (glibc ≥ 2.17) | `fr-<v>-linux-x86_64.tar.gz` | yes | yes | Debian 12 container (amd64, emulated): the same |
| Windows x86_64 | `fr-<v>-windows-x86_64.tar.gz` (`fr.exe`) | built, **not run** | **no** | cross-built only; no Windows machine was available. The native agent is not supported on Windows |
| VS Code extension | `fullrepo-vscode-<ext v>.vsix` | — | — | packaged, unit tests; works through the CLI |

Linux binaries are built against glibc 2.17 (cargo-zigbuild) with libdbus compiled in, so they run on Ubuntu 14.04+,
Debian 8+, RHEL/CentOS 7+ without extra packages. Alpine (musl) is not supported.

## For users

### Install (macOS, Linux)

```sh
curl -fsSL https://<your FullRepo server>/install.sh | sh
fr login https://<your FullRepo server>
```

The installer asks the server for the build of this OS and processor (`/api/downloads/resolve`), downloads it, checks
its size and SHA-256 against the server's release manifest, runs the new binary to confirm its version, and only then
puts it in `~/.local/bin` (`fr`, plus `fullrepo` → `fr`). A binary it replaces is kept as `fr.previous`. It writes
`~/.fullrepo/update.json` (`{"server","channel"}`) for `fr self-update`. Options as environment variables:
`FULLREPO_CHANNEL=beta`, `FULLREPO_VERSION=<exact>`, `FULLREPO_INSTALL_DIR=<dir>`, `FULLREPO_SERVER=<url>`.

### Windows (CLI only)

Download `fr-<v>-windows-x86_64.tar.gz` from `https://<server>/api/downloads` (or the Downloads page), check it
against `SHA256SUMS`, extract it with `tar -xzf` (built into Windows 10+) and put `fr.exe` on `PATH`. `fr agent` is
not available on Windows. This build is cross-compiled and was not run on Windows during S3.2.

### Homebrew (macOS, Linux)

Homebrew installs only formulae from taps (not from a URL), and a formula that downloads a prebuilt archive needs no
GitHub: FullRepo's server generates the formula for its newest release. A local tap is enough:

```sh
brew tap-new --no-git fullrepo/local
curl -fsSL https://<server>/api/downloads/homebrew/fullrepo.rb > "$(brew --repository fullrepo/local)/Formula/fullrepo.rb"
brew trust --tap fullrepo/local                 # recent Homebrew (7.0 here) loads third-party taps only when trusted
brew install fullrepo/local/fullrepo           # fr and fullrepo
# update: fetch the formula again, then
brew upgrade fullrepo/local/fullrepo
```

Notes from verifying this on Homebrew 7.0: `brew tap-new` switches Homebrew's developer mode on (`brew developer
off` switches it back); the formula has no bottle, so Homebrew treats it as built from source and requires
Command Line Tools matching the macOS version, even though it only copies `fr`. A Homebrew installation is updated with `brew upgrade`; `fr self-update` detects a `Cellar` path and says so. A shared
tap (a repository other machines `brew tap`) is possible but needs a git host, so it is not part of FullRepo.

### Update, channels, rollback

```sh
fr self-update --check              # installed, available, whether it fits the server
fr self-update                      # newest on the remembered channel
fr self-update --channel beta       # switch channel (remembered)
fr self-update --version 0.2.1      # an exact version (--allow-downgrade for an older one)
fr self-update --rollback           # back to the binary the last update replaced (again: forward)
fr self-update --server https://…   # another update server (remembered)
```

- Downloads only over HTTPS (plain HTTP only for `localhost`, or with `FULLREPO_ALLOW_HTTP_UPDATE=1`).
- The archive is checked for size and SHA-256 against the manifest, only the `fr` entry is extracted, and the new binary
  must report the expected version. The final step is a single rename in the same directory: `fr` is never missing or
  half written. `--rollback` copies both files first and also ends with one rename. An update killed during the
  download leaves `fr` unchanged; its staging directory is removed by the next `fr self-update` (after ten minutes).
  Verified by `deploy/s3.2-acceptance/interrupted-update.sh`. On Windows a running `.exe` must be renamed away first, so
  there is a short moment without `fr.exe` (restored if the second rename fails; not run on Windows). The replaced binary stays as `fr.previous` (`fr.previous.exe` on Windows); a separate `fullrepo` file
  is updated too, a `fullrepo` link follows by itself.
- **Never touched**: `~/.fullrepo/credentials.json` and the OS keychain entry, the native agent's identity, configuration,
  shared projects and sessions (`~/.fullrepo-agent`). The acceptance test compares their hashes before and after.
- **A running native agent** is restarted with the new binary (`fr agent restart`): the agent leaves on `SIGHUP`
  without stopping anything, running commands continue under their supervisors and the new agent takes them over, as
  after a crash (S3.1 recovery). Open interactive terminals end. `--no-agent-restart` skips it; `fr agent status` then
  shows that the running agent is older than the installed `fr`.

## For maintainers

### Build host

macOS (Apple silicon) builds all platforms:

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu x86_64-pc-windows-gnu
brew install zig mingw-w64 && cargo install cargo-zigbuild
# Node.js 20+ for the extension
```

A Linux host builds its own platform with plain cargo (`release/build.sh <v> --targets linux-x86_64`).

### Build

```sh
release/build.sh 0.2.0 --clean               # stable; every platform + VSIX into dist/0.2.0/
release/build.sh 0.2.0-beta.1 --clean        # beta channel (pre-release)
release/build.sh 0.2.0 --notes NOTES.md --targets "macos-arm64 linux-x86_64" --cli
```

It refuses a dirty work tree (`--allow-dirty` marks the commit `-dirty`) and a version whose `X.Y.Z` is not the
workspace version. For each platform it builds `fr` (`--locked`, release profile, `CARGO_INCREMENTAL=0`), runs
`--version` where the platform runs on the build host, and packs `fr` alone into `fr-<v>-<os>-<arch>.tar.gz`. Then it
packages the VSIX (`npm ci`, `npm test`, `vsce package`), writes `manifest.json` and `SHA256SUMS`
(`fullrepo-release manifest`) and verifies them. `--clean` deletes each platform's cargo output after packaging (about
1–2 GB each) so a full build fits a small disk. `dist/` is ignored by version control.

### Publish

Once per server: create a repository for the downloads (for example `downloads`), push one commit to its default branch,
then turn on release mode (`PUT /api/repositories/downloads/settings {"releaseEnabled":true}`). Changing release mode
deletes a repository's releases and their files, so the server refuses it while releases exist (409
`releases_exist`) unless the request also says `"deleteReleases": true`, and refuses it outright while any release is
published (409 `releases_published`: withdraw first). The web UI asks for confirmation before sending the flag. Set
`FULLREPO_RELEASES_DOWNLOADS_REPOSITORY=downloads` on the server.

```sh
cli/target/release/fullrepo-release publish dist/0.2.0 --server https://<server> --repository downloads
```

It verifies `dist/0.2.0`, creates the release (version, channel, notes, compatibility, source commit), uploads every
artifact and `SHA256SUMS` with its SHA-256 (the server checks it while streaming to disk; assets are immutable, so
publishing again uploads nothing and a different file under the same name is refused), then publishes it. Credentials
come from `fr login` or `FULLREPO_EMAIL` + `FULLREPO_TOKEN`; uploading needs push, publishing and withdrawing manage.
A published release is **frozen**: its assets can be neither added nor removed (409 `release_published`), and it can
only be published with one build per component and platform (409 `release_ambiguous`), so what an installer resolves
cannot change under a published version.
`--no-publish` uploads without publishing.

Withdraw a bad release: `DELETE /api/repositories/<key>/releases/<v>/publish`. It disappears from `/api/downloads`
and the previous release is the newest again; its assets stay (publish again with `POST …/publish`). Devices that
already updated go back with `fr self-update --rollback`.

### Deployment metadata

[`release/components.toml`](../release/components.toml) describes the components (server, web, cli, agent, vscode):
build command, artifacts, platforms, distribution, compatibility, how to read the running version; and the deployment
targets (`production`, `downloads`): ordered deploy steps, health checks, rollback steps, notes. It is data for people,
scripts and a future management page; nothing runs it automatically. A FullRepo native agent session on the build
machine (S3.1) can run its commands.

```sh
cli/target/release/fullrepo-release components release/components.toml [--json]   # validate / print
cli/target/release/fullrepo-release status release/components.toml [--target production] [--json]
```

`status` reads what each target runs: `GET <url>/api/version` (version, commit, runner protocol, minimum client,
downloads on/off) and the newest published version per channel. A server before 0.2.0 reports "unknown". Device
versions are on the server's runner list (`version`, updated at every connection).

### Server configuration (S3.2)

| Variable | Default | Meaning |
| --- | --- | --- |
| `FULLREPO_RELEASES_DOWNLOADS_REPOSITORY` | empty (downloads off) | Repository whose **published** releases are downloadable without sign-in. Nothing else of it becomes public |
| `FULLREPO_RELEASES_MINIMUM_CLIENT` | `0.1.0` | Oldest CLI/agent version, advertised at `/api/version` |
| `FULLREPO_RELEASES_MAX_ASSET_BYTES` | 536870912 (512 MiB) | Largest asset accepted |

Assets live under `<blob path>/.releases/<sha256[0..2]>/<sha256[2..]>`, inside the blob volume (so in its backup) but
outside every repository's blob directory (blob GC does not see them). The schema change is idempotent and applied at
start (`releases/schema.sql`: four nullable/defaulted columns on `fullrepo_releases`, table `fullrepo_release_assets`);
there is no numbered migration, so the previous server image keeps working on the same database.

## API for the Downloads and Releases page

Coordinated with the independent Next.js modernization (which is not changed here): the page needs only these
endpoints. Full table in [contract-tests/API.md §4.7](../contract-tests/API.md).

Public (no sign-in):

| Endpoint | Answer |
| --- | --- |
| `GET /api/version` | `{product, version, commit?, runnerProtocol, minimumClient, downloads}`, always on |
| `GET /api/downloads` | `{product, server: <version>, latest: {stable, beta}, releases: [Manifest]}` newest first, at most 50; 404 `downloads_disabled` when off |
| `GET /api/downloads/manifest?channel=stable\|beta` or `?version=` | `Manifest` |
| `GET /api/downloads/resolve?os=&arch=[&component=cli][&channel=][&version=]` | one text line `<version> <name> <size> <sha256> <url>` |
| `GET /api/downloads/homebrew/fullrepo.rb[?channel=]` | Homebrew formula |
| `GET /api/downloads/{version}/{name}` | the file, `X-Checksum-Sha256`, `ETag`, `Cache-Control: public, immutable` |
| `GET /install.sh` | the installer with the server address filled in |

```text
Manifest  {schema: 1, product, version, channel, commit?, publishedAt?, notes?,
           compatibility: {minimumServer?, runnerProtocol?, minimumCli?},
           artifacts: [{name, component: cli|vscode|checksums, os: macos|linux|windows|any,
                        arch: arm64|x86_64|any, target?, agent?, size, sha256, url}]}
```

Signed in (repository permissions), for managing releases: `GET/POST /api/repositories/{key}/releases`,
`GET …/latest?channel=`, `POST|DELETE …/{version}/publish`, `GET …/{version}/assets`,
`PUT|GET|DELETE …/{version}/assets/{name}`. A `Release` now also has `channel`, `compatibility`, `sourceCommit`,
`publishedAt` and `assets`.

## Trust model and limits

Releases are **not signed**. What protects a user:

| Threat | Protection | Not protected |
| --- | --- | --- |
| Corrupted or truncated download, a proxy altering bytes without TLS | Size and SHA-256 from the release manifest, checked by `install.sh`, `fr self-update` and Homebrew before anything is replaced | — |
| A network attacker | HTTPS to the user's own server (`fr self-update` refuses plain HTTP except to `localhost`) | A machine that trusts a hostile CA, or `FULLREPO_ALLOW_HTTP_UPDATE=1` |
| A person with push access to the downloads repository | Uploads cannot replace a file (immutable names, checked SHA-256); publishing and withdrawing need manage; a published release is frozen | — |
| The server itself, or an account with manage permission on the downloads repository | **Nothing**: the manifest and the binary come from the same place, so a compromised server can serve a matching pair | Needs detached signatures with a key kept off the server (for example minisign); a possible addition |
| A bad but genuine release | Withdraw it; `fr self-update --rollback` on devices | Devices that updated keep it until they roll back |

Platform limits: Windows `fr.exe` is cross-built and was **not run**, and has no native agent. macOS binaries are not
notarized: the arm64 build is ad-hoc signed by the linker (required on Apple silicon), the x86_64 build is unsigned
(Intel Macs run unsigned binaries) and was run only under Rosetta. `curl` and `fr self-update` do not set the
quarantine attribute, so Gatekeeper does not block them; a browser download needs `xattr -d com.apple.quarantine fr`.
Linux builds need glibc ≥ 2.17 (no musl/Alpine). Homebrew installs were not completed on the test Mac (outdated Command
Line Tools); the formula, download and checksum were verified. The VSIX is not on the Visual Studio Marketplace:
`code --install-extension fullrepo-vscode-<v>.vsix`.
