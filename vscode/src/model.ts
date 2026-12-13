/*
 * Types and parsers for the FullRepo CLI's machine-readable output (see cli/DESIGN.md §3.1).
 * No `vscode` import here, so everything in this file is unit-testable with plain node.
 */

export type Kind = 'added' | 'modified' | 'deleted';

export interface PathChange { path: string; kind: Kind; }

export interface Upstream { name: string; commit: string; ahead: number; behind: number; }

export interface MergeInfo {
    theirs: string;
    theirsCommit: string;
    oursCommit: string;
    message: string;
    conflicts: string[];
}

export interface Status {
    root: string;
    branch: string | null;      // null: detached HEAD
    head: string | null;        // null: unborn branch
    upstream: Upstream | null;
    merge: MergeInfo | null;
    staged: PathChange[];
    unstaged: PathChange[];
    untracked: string[];
}

export interface FileChange { path: string; kind: Kind; binary: boolean; insertions: number; deletions: number; }

export interface Commit {
    id: string;
    parents: string[];          // [first, merge]
    message: string;
    timestamp: string;
    author: string | null;
    branch: string | null;
    files?: FileChange[];
}

export interface BranchEntry { name: string; commit: string | null; current: boolean; remote: boolean; }

export interface BranchList { current: string | null; head: string | null; branches: BranchEntry[]; }

/** Display letter used by the SCM view: Added, Modified, Deleted, Untracked. */
export type Change = 'A' | 'M' | 'D' | 'U';

export function letter(k: Kind): Change {
    return k === 'added' ? 'A' : k === 'deleted' ? 'D' : 'M';
}

type Obj = Record<string, unknown>;

function fail(what: string, why: string): never {
    throw new Error(`unexpected ${what} output from the fullrepo CLI: ${why}`);
}

function parseJson(text: string, what: string): unknown {
    try {
        return JSON.parse(text);
    } catch (e) {
        return fail(what, `not JSON (${(e as Error).message}); is the fullrepo CLI up to date?`);
    }
}

function obj(v: unknown, what: string): Obj {
    if (typeof v !== 'object' || v === null || Array.isArray(v)) { fail(what, 'expected an object'); }
    return v as Obj;
}

function str(o: Obj, key: string, what: string): string {
    const v = o[key];
    if (typeof v !== 'string') { fail(what, `field "${key}" must be a string`); }
    return v;
}

function strOrNull(o: Obj, key: string, what: string): string | null {
    const v = o[key];
    if (v === null || v === undefined) { return null; }
    if (typeof v !== 'string') { fail(what, `field "${key}" must be a string or null`); }
    return v;
}

function num(o: Obj, key: string, what: string): number {
    const v = o[key];
    if (typeof v !== 'number') { fail(what, `field "${key}" must be a number`); }
    return v;
}

function strList(o: Obj, key: string, what: string): string[] {
    const v = o[key];
    if (!Array.isArray(v) || v.some(x => typeof x !== 'string')) { fail(what, `field "${key}" must be a string array`); }
    return v as string[];
}

function kind(o: Obj, what: string): Kind {
    const k = o.kind;
    if (k !== 'added' && k !== 'modified' && k !== 'deleted') { fail(what, `bad change kind ${JSON.stringify(k)}`); }
    return k;
}

function pathChanges(o: Obj, key: string, what: string): PathChange[] {
    const v = o[key];
    if (!Array.isArray(v)) { fail(what, `field "${key}" must be an array`); }
    return v.map(x => { const e = obj(x, what); return { path: str(e, 'path', what), kind: kind(e, what) }; });
}

export function parseStatus(text: string): Status {
    const what = 'status';
    const o = obj(parseJson(text, what), what);
    let upstream: Upstream | null = null;
    if (o.upstream) {
        const u = obj(o.upstream, what);
        upstream = { name: str(u, 'name', what), commit: str(u, 'commit', what), ahead: num(u, 'ahead', what), behind: num(u, 'behind', what) };
    }
    let merge: MergeInfo | null = null;
    if (o.merge) {
        const m = obj(o.merge, what);
        merge = {
            theirs: str(m, 'theirs', what),
            theirsCommit: str(m, 'theirsCommit', what),
            oursCommit: str(m, 'oursCommit', what),
            message: str(m, 'message', what),
            conflicts: strList(m, 'conflicts', what),
        };
    }
    return {
        root: str(o, 'root', what),
        branch: strOrNull(o, 'branch', what),
        head: strOrNull(o, 'head', what),
        upstream,
        merge,
        staged: pathChanges(o, 'staged', what),
        unstaged: pathChanges(o, 'unstaged', what),
        untracked: strList(o, 'untracked', what),
    };
}

function commit(v: unknown, what: string): Commit {
    const o = obj(v, what);
    const c: Commit = {
        id: str(o, 'id', what),
        parents: strList(o, 'parents', what),
        message: typeof o.message === 'string' ? o.message : '',
        timestamp: typeof o.timestamp === 'string' ? o.timestamp : '',
        author: strOrNull(o, 'author', what),
        branch: strOrNull(o, 'branch', what),
    };
    if (o.files !== undefined) {
        if (!Array.isArray(o.files)) { fail(what, 'field "files" must be an array'); }
        c.files = o.files.map(x => {
            const f = obj(x, what);
            return { path: str(f, 'path', what), kind: kind(f, what), binary: f.binary === true, insertions: Number(f.insertions) || 0, deletions: Number(f.deletions) || 0 };
        });
    }
    return c;
}

export function parseLog(text: string): Commit[] {
    const v = parseJson(text, 'log');
    if (!Array.isArray(v)) { fail('log', 'expected an array'); }
    return v.map(x => commit(x, 'log'));
}

export function parseCommit(text: string): Commit {
    return commit(parseJson(text, 'show'), 'show');
}

export function parseBranches(text: string): BranchList {
    const what = 'branch';
    const o = obj(parseJson(text, what), what);
    const list = o.branches;
    if (!Array.isArray(list)) { fail(what, 'field "branches" must be an array'); }
    return {
        current: strOrNull(o, 'current', what),
        head: strOrNull(o, 'head', what),
        branches: list.map(x => {
            const b = obj(x, what);
            return { name: str(b, 'name', what), commit: strOrNull(b, 'commit', what), current: b.current === true, remote: b.remote === true };
        }),
    };
}

/** FullRepo CLI: `fullrepo 0.1.0` (or `fr 0.1.0`). Anything else is another program. */
export function isFullrepoCliVersion(output: string): boolean {
    return /^(fullrepo|fr) \d/.test(output.trim());
}

/** `fr 0.2.0` → `0.2.0`. */
export function cliVersion(output: string): string | undefined {
    return /^(?:fullrepo|fr) (\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)/.exec(output.trim())?.[1];
}

/** Semantic version order (`1.2.0-beta.1` < `1.2.0` < `1.10.0`); undefined for non-versions. */
export function compareVersions(a: string, b: string): number | undefined {
    const parse = (v: string) => /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$/.exec(v.trim());
    const x = parse(a), y = parse(b);
    if (!x || !y) { return undefined; }
    for (let i = 1; i <= 3; i++) {
        const d = Number(x[i]) - Number(y[i]);
        if (d !== 0) { return Math.sign(d); }
    }
    if (!x[4] || !y[4]) { return x[4] ? -1 : y[4] ? 1 : 0; }
    const xs = x[4].split('.'), ys = y[4].split('.');
    for (let i = 0; i < Math.max(xs.length, ys.length); i++) {
        if (xs[i] === undefined) { return -1; }
        if (ys[i] === undefined) { return 1; }
        const xn = /^\d+$/.test(xs[i]), yn = /^\d+$/.test(ys[i]);
        if (xn && yn && Number(xs[i]) !== Number(ys[i])) { return Math.sign(Number(xs[i]) - Number(ys[i])); }
        if (xn !== yn) { return xn ? -1 : 1; }
        if (xs[i] !== ys[i]) { return xs[i] < ys[i] ? -1 : 1; }
    }
    return 0;
}

/** `refs/remotes`-style names: `origin/feature/x` → `feature/x`. */
export function remoteShortName(name: string): string {
    return name.replace(/^origin\//, '');
}
