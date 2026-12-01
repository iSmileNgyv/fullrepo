/*
 * Locating and running the `fullrepo` CLI. Nothing here knows about `.fullrepo`: the extension only
 * runs CLI commands and renders their output. No `vscode` import, so it is unit-testable.
 */
import { execFile, spawn } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { isFullrepoCliVersion } from './model';

export interface CliResult { code: number; stdout: string; stderr: string; }
export interface CliBytes { code: number; stdout: Buffer; stderr: string; }

export interface ResolveDeps {
    configured: string;
    home: string;
    /** `fullrepo` as found on the user's PATH by a login shell (undefined: not found). */
    shellLookup: () => Promise<string | undefined>;
    exists: (p: string) => boolean;
    /** Output of `<bin> --version` (rejects/undefined when it cannot run). */
    versionOf: (bin: string) => Promise<string | undefined>;
}

export class CliNotFoundError extends Error {}

export const INSTALL_HINT = 'Install the FullRepo CLI (the `fullrepo` binary, `fullrepo --version` prints "fullrepo 0.x.y") '
    + 'and make it available on your PATH or in ~/.local/bin, or set "fullrepo.cliPath".';

/**
 * Lookup order: `fullrepo.cliPath`, `fullrepo` on the login-shell PATH, ~/.local/bin,
 * /opt/homebrew/bin, /usr/local/bin. A candidate whose `--version` does not look like the
 * FullRepo CLI (e.g. an unrelated program with the same name) is skipped, never used.
 */
export async function resolveCli(d: ResolveDeps): Promise<string> {
    if (d.configured) {
        const v = await d.versionOf(d.configured);
        if (v !== undefined && isFullrepoCliVersion(v)) { return d.configured; }
        throw new CliNotFoundError(`"fullrepo.cliPath" (${d.configured}) is not the FullRepo CLI`
            + (v ? ` (its --version says: ${v.trim().split('\n')[0]})` : ' (it could not be run)') + `. ${INSTALL_HINT}`);
    }
    const candidates: string[] = [];
    const fromShell = await d.shellLookup();
    if (fromShell) { candidates.push(fromShell); }
    for (const p of [path.join(d.home, '.local', 'bin', 'fullrepo'), '/opt/homebrew/bin/fullrepo', '/usr/local/bin/fullrepo']) {
        if (!candidates.includes(p) && d.exists(p)) { candidates.push(p); }
    }
    const rejected: string[] = [];
    for (const c of candidates) {
        const v = await d.versionOf(c);
        if (v !== undefined && isFullrepoCliVersion(v)) { return c; }
        rejected.push(c);
    }
    throw new CliNotFoundError((rejected.length
        ? `Found ${rejected.join(', ')} but it is not the FullRepo CLI. `
        : 'The fullrepo CLI was not found. ') + INSTALL_HINT);
}

function run(bin: string, args: string[], timeoutMs: number): Promise<string | undefined> {
    return new Promise(resolve => {
        execFile(bin, args, { timeout: timeoutMs, encoding: 'utf8' }, (err, stdout) => resolve(err ? undefined : stdout));
    });
}

/** `command -v fullrepo` in a login shell, so PATH edits in .zprofile/.zshrc/.bash_profile apply. */
export async function lookupInLoginShell(): Promise<string | undefined> {
    const shell = process.env.SHELL || '/bin/zsh';
    for (const flags of [['-l', '-c'], ['-l', '-i', '-c']]) {
        const out = await run(shell, [...flags, 'command -v fullrepo'], 5000);
        const line = out?.split('\n').map(l => l.trim()).filter(l => l.startsWith('/')).pop();
        if (line) { return line; }
    }
    return undefined;
}

export function defaultDeps(configured: string): ResolveDeps {
    return {
        configured,
        home: os.homedir(),
        shellLookup: lookupInLoginShell,
        exists: p => fs.existsSync(p),
        versionOf: bin => run(bin, ['--version'], 10000),
    };
}

let cached: { key: string; bin: Promise<string> } | undefined;

/** Resolved once per `fullrepo.cliPath` value; a failed lookup is retried next time. */
export function cliBinary(configured: string): Promise<string> {
    if (!cached || cached.key !== configured) {
        const bin = resolveCli(defaultDeps(configured));
        const entry = { key: configured, bin };
        cached = entry;
        bin.catch(() => { if (cached === entry) { cached = undefined; } });
    }
    return cached.bin;
}

const ANSI = /\x1b\[[0-9;]*m/g;

export async function runBytes(bin: string, cwd: string, args: string[]): Promise<CliBytes> {
    return new Promise(resolve => {
        const child = spawn(bin, args, { cwd });
        const out: Buffer[] = [];
        let stderr = '';
        child.stdout.on('data', (b: Buffer) => out.push(b));
        child.stderr.on('data', (b: Buffer) => { stderr += b.toString().replace(ANSI, ''); });
        child.on('error', e => resolve({ code: -1, stdout: Buffer.alloc(0), stderr: `${bin} failed to start: ${e.message}` }));
        child.on('close', code => resolve({ code: code ?? -1, stdout: Buffer.concat(out), stderr }));
        child.stdin.end();
    });
}

export async function runText(bin: string, cwd: string, args: string[]): Promise<CliResult> {
    const r = await runBytes(bin, cwd, args);
    return { code: r.code, stdout: r.stdout.toString('utf8').replace(ANSI, ''), stderr: r.stderr };
}

/** Splits a long path list so a command line never gets too long. */
export function chunk<T>(items: T[], size = 200): T[][] {
    const out: T[][] = [];
    for (let i = 0; i < items.length; i += size) { out.push(items.slice(i, i + size)); }
    return out;
}
