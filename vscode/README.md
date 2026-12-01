# FullRepo for VS Code

Source Control panel for FullRepo repositories: changes, staging, gutter diffs, history, branches, stash, push/pull.

The extension does not touch repository files itself. Every read and write goes through the
`fullrepo` CLI (`status --json`, `log --json`, `branch --json`, `show`, `add`, `restore`,
`commit`, `push`, ...) and the extension only renders the output. The JSON contract is in
`cli/DESIGN.md` §3.1.

## CLI lookup

1. the `fullrepo.cliPath` setting,
2. `fullrepo` on the PATH of your login shell,
3. `~/.local/bin/fullrepo`, `/opt/homebrew/bin/fullrepo`, `/usr/local/bin/fullrepo`.

A binary whose `--version` does not print `fullrepo <version>` (for example an unrelated
program with the same name) is rejected with an error asking you to install the FullRepo CLI.

## Development

```
npm ci
npm test          # compiles, then runs the node:test unit tests (JSON parsing, CLI lookup)
npx @vscode/vsce package --allow-missing-repository
```
