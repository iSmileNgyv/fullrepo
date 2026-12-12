# AI Coding: S3.2 report, release, distribution and deployment metadata

Date: 2026-12-13. Scope: make FullRepo releasable, installable, updatable and deployable without users compiling Rust,
standalone (no GitHub, GitHub Actions, registry or other service). Usage and operations:
[RELEASES.md](RELEASES.md).

**S3.2 is implemented, accepted, merged into `main` (`5ec1283`) and deployed to production on 2026-12-13** (4.1 s
downtime). Release 0.2.0 is published at https://fullrepo.iso.com.az/api/downloads and the owner's Mac was updated
through `install.sh` ([deployment record](#deployment-record-2026-12-13)). Windows: the CLI is cross-built but was not run. `brew install` could not be completed on the test Mac
(outdated Command Line Tools); the formula, download and checksum were verified.

## Status

| Item | State |
| --- | --- |
| Code | `feat/s3.2-release`, [commits](#commits). Builds on `1073296` (S3.1 production acceptance) |
| Focused tests | Focused S3.2 tests pass ([evidence](../deploy/s3.2-acceptance/evidence/03-tests.txt)). The one full server + runner run was **not clean: 411 passed, 1 failed** (`workspaces::the_feature_is_off_by_default`, an unchanged S3 test, under full parallel load); it passed in 3 later runs and the cause was not found ([details](#test-results)) |
| Release builds | `dist/0.2.0` (5 platforms + VSIX) and `dist/0.2.0-beta.1` (3 platforms), verified ([evidence](../deploy/s3.2-acceptance/evidence/02-artifacts.txt)). `dist/` is not committed |
| End-to-end acceptance | `deploy/s3.2-acceptance/run.sh` with Homebrew and Linux: 17 PASS, 1 BLOCKED, exit 0 ([evidence](../deploy/s3.2-acceptance/evidence/01-acceptance-macos-brew-linux.txt)) |
| Production | **Deployed** `5ec1283` (image `e7e22a5ad150`), 0.2.0 published, Mac updated: [record](#deployment-record-2026-12-13) |
| S3.1 ChatGPT Plus acceptance | Already documented in [AI-CODING-S3.1-REPORT.md](AI-CODING-S3.1-REPORT.md#production-acceptance-with-chatgpt-plus) (`1073296`); `native-agent-test`, its files and PR #4 untouched |

## Recovered from the interrupted session

The previous session had written, uncommitted and untested: the shared release library
(`fullrepo-remote/src/release.rs`), release channels/compatibility/assets and publish/withdraw on the server, the public
downloads endpoints and `install.sh`, `fr self-update`, `fr agent restart`, the `~/.fullrepo`-is-not-a-repository fix,
the `fullrepo-release` tool, `release/build.sh`, `release/components.toml`, VS Code 0.5.0 with the CLI version check,
and the API.md contract. Its design was kept. `docs/RELEASES.md` was referenced but missing.

## Completed in this session

- Compiled and tested everything above (first test run of the S3.2 code).
- Fixed defects found by the tests and the end-to-end run:
  - `fullrepo-release publish` read the error code from `code` instead of the server's `error` field, so re-publishing
    an existing release failed instead of resuming;
  - re-publishing streamed each existing asset again and broke on the server's early "already present" answer
    (broken pipe): it now lists the release's assets first, skips identical ones and refuses a different file under an
    existing name before sending anything;
  - `release/build.sh --notes` with a relative path failed after the script changed directory;
  - agents reported `CARGO_PKG_VERSION` (`0.2.0`) instead of the build version (`0.2.0-beta.1`) to the server;
  - the generated Homebrew formula's `homepage` pointed at GitHub; it is now the FullRepo server it came from.
- Added: `fullrepo-release status` (deployed version per target from `/api/version`, newest downloads per channel);
  `fr agent status` shows the running agent's version and says when it is older than the installed `fr`;
  `build.sh --clean` (removes each platform's cargo output after packaging); a test that the release manifest's runner
  protocol and version equal the runner's; release notes `release/notes/0.2.0.md`.
- Documentation: [RELEASES.md](RELEASES.md), this report, README, `deploy/README.md` variables, roadmap, plan.
- Acceptance script `deploy/s3.2-acceptance/run.sh` and evidence.

## Architecture decisions

| Decision | Why |
| --- | --- |
| Releases and their files live in FullRepo itself: release assets of a repository (`fullrepo_release_assets`, files by SHA-256 under `<blob path>/.releases/`) | Standalone; reuses the existing release model, permissions, audit, blob volume and its backup. No artifact registry was built: assets are immutable files attached to a release |
| Public downloads only for the published releases of one configured repository | A device must install `fr` before it has credentials; nothing else of that repository (code, history) becomes public. Off by default |
| One product version for server, CLI and agent; compatibility declared (`minimumServer`, `runnerProtocol`, server `minimumClient`, extension `minimumCliVersion`) | One Cargo workspace; versions may drift between server and devices, so the rule is explicit and checked by `fr self-update` |
| Channels `stable`/`beta`; beta also receives newer stable; semantic order | Simple, no per-device rollout logic |
| SHA-256 manifest from the same server over HTTPS, no signatures | Integrity and transport authenticity without a key-management system; signatures listed as a possible addition |
| Update = download to the binary's directory, verify, run `--version`, keep `fr.previous`, one rename | Atomic on Unix, instant rollback, no installer framework; credentials and agent state are separate files and never written |
| Agent restart detaches (SIGHUP) instead of stopping | Reuses S3.1 recovery: running commands continue and are taken over by the new process |
| Homebrew: the server generates a formula; users keep it in a local tap | Homebrew needs a tap but not GitHub; a shared tap would need a git host, so it is optional and outside FullRepo |
| Cross-building on the Mac (zigbuild for Linux glibc 2.17, mingw for Windows) via `release/build.sh` | No CI service required; a native agent session can run the same script. Not a CI/CD platform |
| Deployment metadata as a TOML file checked by `fullrepo-release components`, read live by `fullrepo-release status` | Data for people, scripts and a future management page; nothing executes it automatically |
| Idempotent schema at start instead of a numbered migration | The previous server image keeps working on the same database, so server rollback needs no database restore |
| API additive only | The Next.js modernization's existing `Release` type remains valid; Downloads is outside its scope and gets the contract in [RELEASES.md](RELEASES.md#api-for-the-downloads-and-releases-page). Its worktrees were only read |

## Final review before deployment (2026-12-13)

| Check | Finding | Change | Verified by |
| --- | --- | --- | --- |
| Release mode deletes releases | Turning release mode on or off deleted all releases silently (and left their files on disk); the web UI only asked `confirm()` | 409 `releases_exist` unless `"deleteReleases": true`; 409 `releases_published` while any release is published, even with the flag; asset files of deleted releases (and of a removed repository) are deleted; the web UI sends the flag only after confirming the server's count | `release_assets::published_releases_are_protected`, contract `disabling_release_mode_deletes_releases_only_when_confirmed` |
| Public download authorization | Only published releases of the configured repository are public; the repository's API stays private (tested in S3.2). **Gap**: a push user could add an asset to a published release, and `resolve` picks the first match by name, so a second `cli/macos/arm64` file could be served to installers | Published releases are frozen (no asset added or removed, 409 `release_published`); publish needs manage (was push) and refuses two builds for one component/platform (409 `release_ambiguous`); manifests with such duplicates are rejected by `fr self-update` too | same server test; `fullrepo-remote` release tests |
| Artifact immutability | Names immutable, SHA-256 checked while streaming, files by hash (unchanged) | — | S3.2 tests |
| Checksum verification | install.sh, `fr self-update`, Homebrew check size and SHA-256 before replacing (unchanged). install.sh split the server's line with glob expansion on | `set -f` while splitting | acceptance rerun |
| Self-update | HTTPS only, manifest validated, only the `fr` entry extracted, version checked (unchanged). **Gap**: `--rollback` renamed `fr` away before moving the previous binary in: a kill between left no `fr` | Rollback copies both files, then one rename; stale staging from a killed update is removed by the next run | unit tests (failed replace/rollback leave `fr` intact, stale cleanup), `interrupted-update.sh`: `kill -9` during the download leaves `fr` unchanged, next update cleans up and succeeds, rollback leaves no temporary files ([evidence](../deploy/s3.2-acceptance/evidence/04-interrupted-update.txt)) |
| Trust model | Releases are unsigned | Documented: [RELEASES.md, trust model](RELEASES.md#trust-model-and-limits) | — |

Because the self-update code changed, `dist/0.2.0` was rebuilt from the merge commit before publishing (the earlier
`79b4456` build is superseded).

## Test results

Commands were run on this Mac (macOS 27, arm64) with the Docker test PostgreSQL. Only tests for changed components were
run; S3 sandbox images and container suites were not rebuilt or rerun (unchanged).

| Test | Result |
| --- | --- |
| `cargo check --workspace --all-targets` | PASS, no warnings |
| `fullrepo-remote` release unit tests | PASS 10/10 |
| `fullrepo-release` unit tests | PASS 4/4 (also after the fixes) |
| `fullrepo-cli` (self-update units 5, `cli_basic` 18 incl. the settings-directory test, other binaries) | PASS, 0 failed |
| `fullrepo-core` | PASS |
| `fullrepo-server` `release_assets` 4, `releases` 4, `downloads` unit 1 | PASS |
| `fullrepo-runner` lib | PASS 21/21 |
| `fullrepo-server` + `fullrepo-runner`, every test binary (42), run once | **411 PASS, 1 FAIL**. The failure: `workspaces::the_feature_is_off_by_default` (unchanged S3 code), during that full parallel run; its assertion message was not captured. Afterwards: alone PASS, whole `workspaces` binary twice 15/15 PASS. So the full regression run was not clean; the failure is intermittent and its cause unknown. The full suite was not rerun after the review changes (only focused tests, as instructed) |
| clippy on changed crates | no new warnings |
| VS Code extension `npm test` | PASS 13/13 |
| `release/build.sh 0.2.0-beta.1` | PASS (6 min 53 s) |
| `release/build.sh 0.2.0` | Artifacts PASS; manifest step FAIL on relative `--notes` (fixed `af6241d`), completed with `fullrepo-release manifest` + `verify`: 6 artifacts verified |
| Linux binaries | highest glibc symbol 2.17 (both) |

End-to-end, `BREW=1 LINUX=1 deploy/s3.2-acceptance/run.sh` (real server, fake identity provider, temporary HOME):

| # | Scenario | Result |
| --- | --- | --- |
| 1 | `dist/0.2.0-beta.1` and `dist/0.2.0` verify | PASS |
| 2 | `/api/version` anonymous | PASS |
| 3 | `fullrepo-release publish` both; publishing again uploads nothing | PASS |
| 4 | Anonymous overview, manifest, resolve; every artifact byte-identical; `shasum -c SHA256SUMS`; repository release API stays 401 | PASS |
| 5 | `curl …/install.sh \| sh` (beta): SHA-256 verified, `fullrepo` → `fr`, update settings | PASS |
| 6 | Login, agent set up and running 0.2.0-beta.1; server records device version 0.2.0-beta.1 | PASS |
| 7 | `fr self-update` 0.2.0-beta.1 → 0.2.0 with a command running on the agent: agent restarted on 0.2.0, the command completed once (`recovered: true`), server records 0.2.0, credentials and agent identity/config byte-identical | PASS |
| 8 | Second update: up to date | PASS |
| 9 | `--rollback` (agent follows) and again forward; credentials untouched | PASS |
| 10 | Downgrade refused without `--allow-downgrade`; `--channel` switches and is remembered | PASS |
| 11 | Tampered manifest (self-update) and wrong SHA-256 (install.sh) refused; binary unchanged; nothing left behind | PASS |
| 12 | Withdraw hides 0.2.0 (assets kept), publish restores it | PASS |
| 13 | VSIX in the release with its minimum CLI version | PASS |
| 14 | macos-x86_64 under Rosetta: `--version`, init/add/commit, `agent --help` | PASS |
| 15 | Homebrew formula from the server: valid Ruby, `brew fetch` downloads and verifies SHA-256 | PASS |
| 16 | `brew install` from the local tap | **BLOCKED**: Homebrew 7.0 requires Command Line Tools for Xcode 27 on this Mac ("too outdated"); updating them needs the owner (sudo). Test tap, trust entry and developer mode were restored |
| 17 | linux/arm64 Debian 12 container: install.sh, init/add/commit, agent present, self-update, rollback | PASS |
| 18 | linux/amd64 Debian 12 container (emulated): the same | PASS |

Side effect found and reverted during the Homebrew test: an earlier version of the script set
`HOMEBREW_NO_INSTALL_FROM_API`, which cloned `homebrew/core` (1.5 GB), and `brew tap-new` turned developer mode on and
left a trust entry. All three were undone (untap, `brew developer off`, `brew untrust`); the final script avoids them
and restores the trust store.

## Supported platforms

| Platform | CLI | Native agent | Evidence |
| --- | --- | --- | --- |
| macOS arm64 | yes | yes | end-to-end, this report |
| macOS x86_64 | yes | yes | under Rosetta only; not run on Intel hardware |
| Linux arm64, glibc ≥ 2.17 | yes | yes | Debian 12 container (install, update, rollback; agent binary present, agent not run in the container). The agent itself was accepted on Linux in S3.1 |
| Linux x86_64, glibc ≥ 2.17 | yes | yes | Debian 12 container under emulation, same scope |
| Windows x86_64 | built, not run | no | PE32+ console executable; no Windows machine |
| VS Code ≥ 1.90 | extension 0.5.0 | — | unit tests, VSIX packaged; not installed in VS Code during S3.2 |

## Known limitations

- Windows CLI not run; Windows self-update path (rename-based) untested. No Windows native agent.
- macOS binaries not notarized; x86_64 build unsigned. Intel Mac not tested on hardware.
- `brew install` not completed (Command Line Tools on the test Mac); no shared Homebrew tap (needs a git host).
- No detached signatures: authenticity relies on HTTPS to the user's server.
- Linux: glibc only (no musl/Alpine). The agent was not started inside the Linux containers in S3.2 (it was accepted on
  Linux in S3.1 and its code is unchanged except the restart signal and version file).
- `fr agent restart` ends open interactive terminals (commands continue).
- Production not deployed; `/install.sh` and downloads need `FULLREPO_RELEASES_DOWNLOADS_REPOSITORY` and a
  published release after deployment.
- Turning release mode off on the downloads repository deletes its releases (existing release-mode rule).

## Deployment and rollback

Performed on 2026-12-13 as planned here ([record](#deployment-record-2026-12-13)); the steps stay as the procedure for
the next release (per [`release/components.toml`](../release/components.toml) target `production`, S1 convention,
shared host: only FullRepo's own images and containers):

1. `fullrepo-release status release/components.toml --target production` (records what runs: S3.1 answers 404).
2. Build `fullrepo:<commit>` on the host from `git archive`, with `FULLREPO_BUILD_VERSION=0.2.0` and
   `FULLREPO_BUILD_COMMIT=<commit>`; `docker tag fullrepo:latest fullrepo:prev`.
3. Back up the database (`pg_dump -Fc`) and the blob volume (now also holds release assets).
4. Set `FULLREPO_RELEASES_DOWNLOADS_REPOSITORY=downloads` (optional `FULLREPO_RELEASES_MINIMUM_CLIENT`); recreate only
   the `server` service.
5. Health: `/healthz` 200, `/api/version` = 0.2.0 and the commit, anonymous `/api/auth/self` and `/mcp` 401, runner
   WebSocket 101, `/api/downloads` 200, other containers unchanged.
6. Create the `downloads` repository, push one commit, enable release mode, then from the Mac:
   `release/build.sh 0.2.0 --clean` on the merged commit and
   `fullrepo-release publish dist/0.2.0 --server https://fullrepo.iso.com.az --repository downloads`.
7. On the owner's Mac: `curl -fsSL https://fullrepo.iso.com.az/install.sh | sh`, `fr agent restart` (agent and its
   commands keep running), `fr agent status`.

Rollback: `docker tag fullrepo:prev fullrepo:latest` and recreate `server` (no database restore needed: no numbered
migration; added columns and table are ignored by the S3.1 image). Withdraw a bad CLI release with
`DELETE …/releases/<v>/publish`; devices use `fr self-update --rollback`.

## Deployment record (2026-12-13)

| Item | Result |
| --- | --- |
| Merge | `feat/s3.2-release` into `main` with a merge commit `5ec1283` (`6a37f7d..5ec1283`, no force). Only S3.1/S3.2 commits; `feat/modern-ui` and `feat/workbench-design` not included |
| Artifacts | `dist/0.2.0` rebuilt from `5ec128388a10` after the review (the `79b4456` build is superseded and was never published); 16/16 focused acceptance PASS on them, macOS and Linux containers ([evidence](../deploy/s3.2-acceptance/evidence/05-acceptance-final-0.2.0.txt)) |
| Before | Host: 59 % disk (162 GB free), load ≈ 15 from other projects; FullRepo healthy, 0 restarts, image `f77448cb0176` (`6d087bf`); 64 containers snapshotted |
| Image | Built on the host from `git archive 5ec1283` with `FULLREPO_BUILD_VERSION=0.2.0`, `FULLREPO_BUILD_COMMIT=5ec128388a10`: `fullrepo:5ec1283` = `e7e22a5ad150` |
| Backup | Online, database first: `backups/fullrepo-20261212T235038Z-pre-5ec1283` (database 84.7 MB, 51 table-data sections in `pg_restore --list`; blobs 433 MB, 20,989 files), `sha256sum -c` OK |
| Configuration | `compose.yaml`: `FULLREPO_RELEASES_DOWNLOADS_REPOSITORY` (default empty), `…_MINIMUM_CLIENT` (default `0.1.0`), `…_MAX_ASSET_BYTES`; `.env` (0600): `FULLREPO_RELEASES_DOWNLOADS_REPOSITORY=downloads`. Copies `compose.yaml.pre-5ec1283`, `.env.pre-5ec1283` |
| Switch | `fullrepo:prev` = `f77448cb0176` (S3.1), `latest` = `5ec1283`, `docker compose up -d --no-deps --no-build --force-recreate server`: **downtime 4.1 s** (polled `/healthz` every 0.2 s) |
| After | healthy, 0 restarts, 0 error lines; `/api/version` 0.2.0 `5ec128388a10`; `/healthz`, `/login` 200; anonymous `/api/auth/self`, `/api/runners`, `/mcp`, repository API 401; runner WebSocket 101 (over HTTP/1.1; curl's default HTTP/2 gives 400, as WebSocket upgrades are HTTP/1.1); schema: 4 release columns and `fullrepo_release_assets`, numbered migrations unchanged (15). Only `fullrepo-server` changed among the 64 containers |
| Existing functions | MCP `tools/list`: 62 tools (as in S3.1); `list_runners`: the Mac device with its project; `native-agent-test` PR #4 still OPEN at `9e6a8d1f…`; acceptance files untouched |
| Downloads | Repository `downloads` (private), one commit, release mode on. `fullrepo-release publish`: 6 artifacts + `SHA256SUMS`, published. Anonymous download of every file byte-identical to `dist/0.2.0` with matching `X-Checksum-Sha256`, `shasum -c` OK, resolve for 5 platforms, Homebrew formula `ruby -c` OK, repository API still 401 ([evidence](../deploy/s3.2-acceptance/evidence/07-production-downloads.txt)) |
| Mac | `curl -fsSL https://fullrepo.iso.com.az/install.sh \| sh`: SHA-256 verified, `fr 0.1.0` → `0.2.0`, old binary `fr.previous`, `fullrepo` → `fr` (old `fullrepo` kept as `fullrepo.previous`); credentials file, agent identity and config byte-identical; `fr self-update --check`: up to date, fits |
| Agent | `fr agent start` (0.2.0): same device `rnr_0JWRN790J6TEEXB8MWMEW2W7A6`, online, server records version 0.2.0, project `native-agent-test` with write/commands/terminals as before; a native session read `README.md` through MCP, then was ended (files kept). The agent was stopped before the deployment and was stopped again afterwards |
| Rollback readiness | Server: `docker tag fullrepo:prev fullrepo:latest` (`f77448cb0176`) and recreate `server` (no database restore: no numbered migration). Optional: restore `compose.yaml.pre-5ec1283`/`.env.pre-5ec1283`. Data: the verified backup above. Downloads: `DELETE …/releases/0.2.0/publish`. Mac: `fr self-update --rollback` (back to 0.1.0 from `fr.previous`) |

## Commits

| Commit | Content |
| --- | --- |
| `9871f9b` | S3.2 implementation (server, CLI, release tool, build script, metadata, extension, contract, acceptance script) |
| `79b4456` | Release notes for 0.2.0 (the `dist/0.2.0` binaries were built from this commit) |
| `76cd328` | README, `deploy/README.md`, roadmap |
| `af6241d` | `build.sh` resolves `--notes` before changing directory (`dist/0.2.0-beta.1` built from this commit) |
| `c4ac739` | Publish fixes, `status` message, acceptance script, evidence, RELEASES.md and this report |
| `9ba8477` | Report: commit id |
| `9d0f3d3` | Review: release-mode protection, frozen published releases, publish needs manage, interruption-safe rollback, `install.sh` `set -f`, trust model |
| `5ec1283` | Merge into `main` (deployed) |
| next commit on `main` | Deployment record and evidence |

## Resuming (for another session)

- Branch `feat/s3.2-release` (main worktree `/Users/ismile/IdeaProjects/FullRepo`). Untracked `.fullrepo/` and
  `*.fullrepoignore` files predate S3.2 (this repository's own FullRepo working copy): do not commit or delete them.
- The Docker test PostgreSQL runs on tmpfs: after a Docker restart create the database
  (`docker exec fullrepo-test-pg createdb -U fullrepo_user fullrepo_rs_test`) or use `cli/e2e/docker-postgres.sh`.
- Disk is tight: use `CARGO_INCREMENTAL=0`, `release/build.sh --clean`; `cli/target/debug/build/fullrepo-server`
  grows to >10 GB with test binaries and can be deleted.
- Rebuild the test releases: `release/build.sh 0.2.0 --clean --notes release/notes/0.2.0.md` and
  `release/build.sh 0.2.0-beta.1 --clean --cli --targets "macos-arm64 linux-arm64 linux-x86_64"`, then
  `BREW=1 LINUX=1 deploy/s3.2-acceptance/run.sh`.
- Open follow-ups (not required for S3.2): run `fr.exe` on Windows; `brew install` once the Command Line Tools are
  updated; an Intel Mac; optional signatures.
