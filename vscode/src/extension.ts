import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import * as vscode from 'vscode';
import { createTwoFilesPatch } from 'diff';
import { chunk, CliBytes, CliNotFoundError, CliResult, cliBinary, runBytes, runText } from './cli';
import {
    BranchList, Change, Commit, FileChange, Kind, Status, cliVersion, compareVersions, letter, parseBranches, parseCommit, parseLog,
    parseStatus, remoteShortName,
} from './model';

/*
 * The extension never reads or writes `.fullrepo`: every read and write goes through the `fullrepo`
 * CLI (status/log/branch/show --json, add, restore, commit, ...) and this file only renders
 * the output. The one place `.fullrepo` is even named is the file watcher, which uses changes
 * there purely as a "something happened, run status again" signal.
 */

const SCHEME = 'fullrepo';
const out = vscode.window.createOutputChannel('FullRepo');

const CHANGE_LABEL: Record<Change, string> = { A: 'Added', M: 'Modified', D: 'Deleted', U: 'Untracked' };
const CHANGE_COLOR: Record<Change, string> = {
    A: 'gitDecoration.addedResourceForeground',
    M: 'gitDecoration.modifiedResourceForeground',
    D: 'gitDecoration.deletedResourceForeground',
    U: 'gitDecoration.untrackedResourceForeground',
};

function short(id: string | null | undefined) {
    return id ? id.slice(0, 8) : '';
}

function firstLine(s: string | undefined) {
    return (s ?? '').split('\n')[0];
}

function ago(ts: string) {
    const sec = (Date.now() - Date.parse(ts)) / 1000;
    if (!isFinite(sec)) { return ''; }
    const units: [number, string][] = [[31536000, 'il'], [2592000, 'ay'], [86400, 'gün'], [3600, 'saat'], [60, 'dəq']];
    for (const [s, n] of units) { if (sec >= s) { return `${Math.floor(sec / s)} ${n} əvvəl`; } }
    return 'indicə';
}

// ---------------------------------------------------------------- CLI

let cliErrorShown = false;

/** Repositories with an operation running; drives the `fullrepo.busy` context key (command `enablement`). */
let busyRepos = 0;
function setBusyContext() {
    void vscode.commands.executeCommand('setContext', 'fullrepo.busy', busyRepos > 0);
}
const delay = (ms: number) => new Promise<void>(r => setTimeout(r, ms));

/** Set at activation from package.json (`fullrepo.minimumCliVersion`). */
let minimumCli: string | undefined;
let checkedCli: string | undefined;

/** Warns once per binary when the CLI is older than this extension needs; it still runs. */
async function checkCliVersion(bin: string): Promise<void> {
    if (!minimumCli || checkedCli === bin) { return; }
    checkedCli = bin;
    const r = await runText(bin, os.tmpdir(), ['--version']);
    const version = cliVersion(r.stdout);
    const order = version ? compareVersions(version, minimumCli) : undefined;
    out.appendLine(`CLI ${bin}: ${version ?? 'unknown version'} (extension needs ${minimumCli} or newer)`);
    if (order !== undefined && order < 0) {
        void vscode.window.showWarningMessage(`FullRepo: the CLI at ${bin} is ${version}; this extension needs ${minimumCli} or newer. `
            + 'Update it with "fr self-update" or from your FullRepo server\'s downloads.');
    }
}

async function binary(): Promise<string> {
    const configured = vscode.workspace.getConfiguration('fullrepo').get<string>('cliPath')?.trim() ?? '';
    try {
        const bin = await cliBinary(configured);
        void checkCliVersion(bin);
        return bin;
    } catch (e) {
        if (e instanceof CliNotFoundError && !cliErrorShown) {
            cliErrorShown = true;
            void vscode.window.showErrorMessage(`FullRepo: ${e.message}`, 'Open Settings').then(a => {
                cliErrorShown = false;
                if (a) { void vscode.commands.executeCommand('workbench.action.openSettings', 'fullrepo.cliPath'); }
            });
        }
        throw e;
    }
}

function fmtArgs(args: string[]) {
    return args.map(a => (/\s/.test(a) ? JSON.stringify(a) : a)).join(' ');
}

/** Runs the CLI. `quiet` commands (read-only polling) are only logged when they fail. */
async function runCli(cwd: string, args: string[], quiet = false): Promise<CliResult> {
    const bin = await binary();
    const res = await runText(bin, cwd, args);
    if (!quiet || res.code !== 0) {
        out.appendLine(`\n> fullrepo ${fmtArgs(args)}   (${cwd})`);
        if (!quiet) { out.append(res.stdout); }
        out.append(res.stderr);
    }
    return res;
}

async function runCliBytes(cwd: string, args: string[]): Promise<CliBytes> {
    return runBytes(await binary(), cwd, args);
}

function errorText(res: CliResult) {
    return (res.stderr.trim() || res.stdout.trim()).split('\n').slice(0, 4).join(' ').slice(0, 400) || `exit ${res.code}`;
}

/** Virtual document: the content `fullrepo show <spec>` prints (`:path` = index, `rev:path`). */
function contentUri(root: string, rel: string, spec: string): vscode.Uri {
    return vscode.Uri.from({ scheme: SCHEME, path: path.join(root, rel), query: JSON.stringify({ root, spec }) });
}

// ---------------------------------------------------------------- SCM

class Resource implements vscode.SourceControlResourceState {
    readonly resourceUri: vscode.Uri;
    readonly command: vscode.Command;
    readonly decorations: vscode.SourceControlResourceDecorations;
    readonly contextValue: string;

    constructor(readonly scm: ScmRepo, readonly group: 'merge' | 'staged' | 'working', readonly rel: string, readonly change: Change) {
        this.resourceUri = vscode.Uri.file(path.join(scm.root, rel));
        this.contextValue = `${group}:${change}`;
        this.command = { title: 'Open Changes', command: 'fullrepo.openChange', arguments: [this] };
        this.decorations = {
            strikeThrough: change === 'D',
            tooltip: CHANGE_LABEL[change],
            faded: change === 'D',
        };
    }
}

class ScmRepo implements vscode.Disposable {
    readonly sc: vscode.SourceControl;
    readonly mergeGroup: vscode.SourceControlResourceGroup;
    readonly stagedGroup: vscode.SourceControlResourceGroup;
    readonly workingGroup: vscode.SourceControlResourceGroup;
    status: Status;
    staged = new Map<string, Change>();
    working = new Map<string, Change>();   // unstaged changes + untracked ('U')
    conflicts = new Set<string>();
    private raw = '';
    private disposables: vscode.Disposable[] = [];
    private timer: NodeJS.Timeout | undefined;
    private busyDepth = 0;
    private busyTitle = '';
    private running: Promise<void> | null = null;
    private dirty = false;
    private readonly changed = new vscode.EventEmitter<void>();
    readonly onDidChange = this.changed.event;
    private readonly tracked = new Map<string, boolean>();
    private readonly probing = new Set<string>();
    private readonly quickDiff: vscode.QuickDiffProvider;

    constructor(readonly root: string, initial: Status, initialRaw: string, private readonly docs: DocumentProvider) {
        this.status = initial;
        const name = path.basename(root);
        this.sc = vscode.scm.createSourceControl('fullrepo', `FullRepo`, vscode.Uri.file(root));
        this.sc.inputBox.placeholder = `Message (⌘Enter to commit on "${name}")`;
        this.sc.acceptInputCommand = { command: 'fullrepo.commit', title: 'Commit', arguments: [this.sc] };
        this.quickDiff = {
            provideOriginalResource: uri => {
                const rel = this.rel(uri);
                if (rel === null || this.status.untracked.includes(rel)) { return undefined; }
                if (this.staged.get(rel) === 'A' || this.tracked.get(rel) === true) { return contentUri(root, rel, `:${rel}`); }
                if (!this.tracked.has(rel)) { this.probe(rel); }
                return undefined;
            },
        };
        this.sc.quickDiffProvider = this.quickDiff;
        this.mergeGroup = this.sc.createResourceGroup('merge', 'Merge Changes');
        this.stagedGroup = this.sc.createResourceGroup('staged', 'Staged Changes');
        this.workingGroup = this.sc.createResourceGroup('working', 'Changes');
        this.mergeGroup.hideWhenEmpty = true;
        this.stagedGroup.hideWhenEmpty = true;

        // Work-tree edits, plus a few repository files used only as "something changed" signals
        // (a commit/checkout/merge made in a terminal). The extension never opens those files.
        const watcher = vscode.workspace.createFileSystemWatcher(new vscode.RelativePattern(root, '**/*'));
        const onFs = (uri: vscode.Uri) => {
            const rel = this.rel(uri);
            if (rel === null) { return; }
            if (rel === '.fullrepo' || rel.startsWith('.fullrepo/')) {
                if (!/^\.fullrepo\/(HEAD|index\.json|MERGE_STATE|stash\.json|refs\/.*)$/.test(rel)) { return; }
            } else if (rel.startsWith('.git/') || rel.includes('/node_modules/') || rel.startsWith('node_modules/')) {
                return;
            }
            this.schedule();
        };
        watcher.onDidChange(onFs, null, this.disposables);
        watcher.onDidCreate(onFs, null, this.disposables);
        watcher.onDidDelete(onFs, null, this.disposables);
        this.disposables.push(watcher, this.sc, this.changed);
        this.apply(initial, initialRaw);
    }

    rel(uri: vscode.Uri): string | null {
        if (uri.scheme !== 'file') { return null; }
        const r = path.relative(this.root, uri.fsPath);
        return r && !r.startsWith('..') && !path.isAbsolute(r) ? r.split(path.sep).join('/') : null;
    }

    schedule(delay = 400) {
        clearTimeout(this.timer);
        this.timer = setTimeout(() => { void this.refresh(); }, delay);
    }

    private probe(rel: string) {
        if (this.probing.has(rel)) { return; }
        this.probing.add(rel);
        void runCliBytes(this.root, ['show', `:${rel}`]).then(r => {
            this.probing.delete(rel);
            this.tracked.set(rel, r.code === 0);
            if (r.code === 0) { this.sc.quickDiffProvider = this.quickDiff; }   // ask VS Code to query again
        }, () => this.probing.delete(rel));
    }

    async refresh(): Promise<void> {
        if (this.running) { this.dirty = true; return this.running; }
        this.running = (async () => {
            do {
                this.dirty = false;
                try {
                    const res = await runCli(this.root, ['status', '--json'], true);
                    if (res.code !== 0) { throw new Error(errorText(res)); }
                    if (res.stdout !== this.raw) { this.apply(parseStatus(res.stdout), res.stdout); }
                } catch (e) {
                    out.appendLine(`status error: ${(e as Error).message}`);
                }
            } while (this.dirty);
        })();
        try { await this.running; } finally { this.running = null; }
    }

    private apply(s: Status, raw: string) {
        this.status = s;
        this.raw = raw;
        this.conflicts = new Set(s.merge?.conflicts ?? []);
        this.staged = new Map(s.staged.map(c => [c.path, letter(c.kind)]));
        this.working = new Map<string, Change>([
            ...s.unstaged.map(c => [c.path, letter(c.kind)] as [string, Change]),
            ...s.untracked.map(p => [p, 'U'] as [string, Change]),
        ]);
        for (const [p, c] of this.staged) { if (c === 'A') { this.tracked.delete(p); } }
        this.render();
        this.docs.invalidate(this.root);
    }

    get busy() { return this.busyDepth > 0; }

    /**
     * Runs an operation with visible feedback, like the git extension: the action button turns
     * into a disabled spinner, the status bar shows what is running and every mutating command
     * is disabled (`fullrepo.busy`) until it ends. Nested calls (sync = pull + push) only
     * update the title. The spinner stays at least a moment so a fast operation is still seen.
     */
    async runBusy<T>(title: string, fn: () => Promise<T>): Promise<T> {
        const outer = this.busyDepth === 0;
        this.busyDepth++;
        this.busyTitle = title;
        if (outer) { busyRepos++; setBusyContext(); }
        this.render();
        try {
            if (!outer) { return await fn(); }
            const [result] = await Promise.all([fn(), delay(400)]);
            return result;
        } finally {
            this.busyDepth--;
            if (this.busyDepth === 0) { busyRepos--; setBusyContext(); }
            this.render();
        }
    }

    private render() {
        const s = this.status;
        const sort = (m: Map<string, Change>) => [...m.entries()].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
        this.mergeGroup.resourceStates = [...this.conflicts].sort().map(p => new Resource(this, 'merge', p, 'M'));
        this.stagedGroup.resourceStates = sort(this.staged).map(([p, c]) => new Resource(this, 'staged', p, c));
        this.workingGroup.resourceStates = sort(this.working).map(([p, c]) => new Resource(this, 'working', p, c));
        this.sc.count = this.staged.size + this.working.size + this.conflicts.size;

        const dirty = this.working.size + this.staged.size > 0 ? '*' : '';
        const merging = s.merge ? ' (merging)' : '';
        const branchTitle = `$(git-branch) ${s.branch ?? short(s.head)}${dirty}${merging}`;
        const commands: vscode.Command[] = [{ title: branchTitle, command: 'fullrepo.checkout', tooltip: 'FullRepo: Checkout', arguments: [this.sc] }];
        if (s.branch && !s.upstream) {
            commands.push({ title: '$(cloud-upload)', command: 'fullrepo.push', tooltip: 'FullRepo: Publish branch', arguments: [this.sc] });
        } else if (s.branch && s.upstream) {
            commands.push({
                title: `$(sync) ${s.upstream.behind}↓ ${s.upstream.ahead}↑`,
                command: 'fullrepo.sync',
                tooltip: `FullRepo: Sync (pull ${s.upstream.behind}, push ${s.upstream.ahead})`,
                arguments: [this.sc],
            });
        }
        if (this.busy) {
            commands.splice(1, commands.length - 1, { title: `$(loading~spin) ${this.busyTitle}…`, command: 'fullrepo.showOutput', tooltip: `FullRepo: ${this.busyTitle} gedir` });
        }
        this.sc.statusBarCommands = commands;
        this.renderActionButton(s);
        this.changed.fire();
    }

    /**
     * The blue button under the commit box. Proposed API: when the editor does not allow it,
     * assigning throws and the button is simply absent; everything else keeps working.
     */
    private renderActionButton(s: Status) {
        const args = [this.sc];
        const ahead = s.upstream?.ahead ?? 0;
        const behind = s.upstream?.behind ?? 0;
        const button: vscode.SourceControlActionButton = this.busy
            ? { command: { command: 'fullrepo.showOutput', title: `$(loading~spin) ${this.busyTitle}…`, arguments: args }, enabled: false }
            : s.merge
            ? { command: { command: 'fullrepo.commit', title: '$(check) Merge Continue', arguments: args }, enabled: true }
            : this.staged.size || this.working.size
                ? {
                    command: { command: 'fullrepo.commit', title: this.staged.size ? '$(check) Commit' : '$(check) Commit All', arguments: args },
                    secondaryCommands: [[
                        { command: 'fullrepo.commitAndPush', title: 'Commit & Push', arguments: args },
                        { command: 'fullrepo.commitAndSync', title: 'Commit & Sync', arguments: args },
                        { command: 'fullrepo.commitAllAndPush', title: 'Commit All & Push', arguments: args },
                    ], [
                        { command: 'fullrepo.generateMessage', title: 'Generate Commit Message', arguments: args },
                    ]],
                    enabled: true,
                }
                : ahead || behind
                    ? { command: { command: 'fullrepo.sync', title: `$(sync) Sync Changes ${behind}↓ ${ahead}↑`, arguments: args }, enabled: true }
                    : s.branch && !s.upstream && s.head
                        ? { command: { command: 'fullrepo.push', title: '$(cloud-upload) Publish Branch', arguments: args }, enabled: true }
                        : { command: { command: 'fullrepo.commit', title: '$(check) Commit', arguments: args }, enabled: false };
        try {
            this.sc.actionButton = button;
        } catch {
            // proposed API not enabled
        }
    }

    dispose() {
        clearTimeout(this.timer);
        this.disposables.forEach(d => d.dispose());
    }
}

// ---------------------------------------------------------------- model

class Model implements vscode.Disposable {
    readonly repos = new Map<string, ScmRepo>();
    private readonly changed = new vscode.EventEmitter<void>();
    readonly onDidChange = this.changed.event;

    constructor(readonly docs: DocumentProvider) {}

    /** Asks the CLI whether `dir` is inside a repository (it walks up by itself). */
    private async probe(dir: string): Promise<{ status: Status; raw: string } | undefined> {
        const res = await runCli(dir, ['status', '--json'], true).catch(() => undefined);
        if (!res || res.code !== 0) { return undefined; }
        try {
            const status = parseStatus(res.stdout);
            return status.root === os.homedir() ? undefined : { status, raw: res.stdout };
        } catch (e) {
            out.appendLine(`${(e as Error).message}`);
            return undefined;
        }
    }

    async discover() {
        const found = new Map<string, { status: Status; raw: string }>();
        for (const f of vscode.workspace.workspaceFolders ?? []) {
            if (f.uri.scheme !== 'file') { continue; }
            const own = await this.probe(f.uri.fsPath);
            if (own) { found.set(own.status.root, own); continue; }
            // A folder holding several repositories: look one level down.
            let names: string[] = [];
            try {
                names = (await fs.promises.readdir(f.uri.fsPath, { withFileTypes: true }))
                    .filter(e => e.isDirectory() && !e.name.startsWith('.') && e.name !== 'node_modules')
                    .map(e => e.name).slice(0, 100);
            } catch { /* unreadable folder */ }
            for (const batch of chunk(names, 8)) {
                const results = await Promise.all(batch.map(n => this.probe(path.join(f.uri.fsPath, n))));
                for (const r of results) { if (r) { found.set(r.status.root, r); } }
            }
        }
        for (const [root, r] of this.repos) {
            if (!found.has(root)) { r.dispose(); this.repos.delete(root); }
        }
        for (const [root, { status, raw }] of found) {
            const existing = this.repos.get(root);
            if (existing) { continue; }
            const r = new ScmRepo(root, status, raw, this.docs);
            r.onDidChange(() => this.changed.fire());
            this.repos.set(root, r);
        }
        void vscode.commands.executeCommand('setContext', 'fullrepo.hasRepo', this.repos.size > 0);
        await Promise.all([...this.repos.values()].map(r => r.refresh()));
        this.changed.fire();
    }

    forUri(uri: vscode.Uri | undefined): ScmRepo | undefined {
        if (!uri) { return undefined; }
        let best: ScmRepo | undefined;
        for (const r of this.repos.values()) {
            if (r.rel(uri) !== null && (!best || r.root.length > best.root.length)) { best = r; }
        }
        return best;
    }

    /** Picks the repository from a command argument (SourceControl, group, resource, Uri). */
    async pick(arg?: unknown): Promise<ScmRepo | undefined> {
        if (arg instanceof Resource) { return arg.scm; }
        if (arg instanceof vscode.Uri) { return this.forUri(arg); }
        const a = arg as { rootUri?: vscode.Uri; resourceStates?: vscode.SourceControlResourceState[] } | undefined;
        if (a?.rootUri) { return this.repos.get(a.rootUri.fsPath); }
        const first = a?.resourceStates?.[0];
        if (first instanceof Resource) { return first.scm; }
        const all = [...this.repos.values()];
        if (all.length <= 1) { return all[0]; }
        const active = this.forUri(vscode.window.activeTextEditor?.document.uri);
        if (active) { return active; }
        const chosen = await vscode.window.showQuickPick(all.map(r => ({ label: path.basename(r.root), description: r.root, r })), { placeHolder: 'Choose a repository' });
        return chosen?.r;
    }

    dispose() {
        this.repos.forEach(r => r.dispose());
        this.changed.dispose();
    }
}

// ---------------------------------------------------------------- content, decorations

/** Serves `fullrepo show <spec>` output as a read-only document (diff left sides, quick diff). */
class DocumentProvider implements vscode.TextDocumentContentProvider {
    private readonly emitter = new vscode.EventEmitter<vscode.Uri>();
    readonly onDidChange = this.emitter.event;
    /** Index / HEAD views change when the repository changes; commit views never do. */
    private readonly mutable = new Map<string, vscode.Uri>();

    async provideTextDocumentContent(uri: vscode.Uri): Promise<string> {
        const { root, spec } = JSON.parse(uri.query) as { root: string; spec: string };
        if (!spec) { return ''; }
        if (spec.startsWith(':') || spec.startsWith('HEAD:')) { this.mutable.set(uri.toString(), uri); }
        const r = await runCliBytes(root, ['show', spec]);
        if (r.code !== 0) { out.appendLine(`show ${spec}: ${r.stderr.trim()}`); return ''; }
        return r.stdout.toString('utf8');
    }

    invalidate(root: string) {
        for (const [key, uri] of this.mutable) {
            try {
                if ((JSON.parse(uri.query) as { root: string }).root === root) { this.emitter.fire(uri); }
            } catch { this.mutable.delete(key); }
        }
    }
}

class Decorations implements vscode.FileDecorationProvider {
    private readonly emitter = new vscode.EventEmitter<vscode.Uri[] | undefined>();
    readonly onDidChangeFileDecorations = this.emitter.event;

    constructor(private model: Model) {
        model.onDidChange(() => this.emitter.fire(undefined));
    }

    provideFileDecoration(uri: vscode.Uri): vscode.FileDecoration | undefined {
        if (uri.scheme === SCHEME) { return undefined; }
        const r = this.model.forUri(uri);
        const rel = r?.rel(uri);
        if (!r || !rel) { return undefined; }
        if (r.conflicts.has(rel)) {
            return new vscode.FileDecoration('!', 'Conflict', new vscode.ThemeColor('gitDecoration.conflictingResourceForeground'));
        }
        const c = r.working.get(rel) ?? r.staged.get(rel);
        if (!c) { return undefined; }
        const d = new vscode.FileDecoration(c, CHANGE_LABEL[c], new vscode.ThemeColor(CHANGE_COLOR[c]));
        d.propagate = c !== 'D';
        return d;
    }
}

// ---------------------------------------------------------------- history

type HistoryNode =
    | { kind: 'commit'; scm: ScmRepo; commit: Commit; incoming: boolean; refs: string[] }
    | { kind: 'file'; scm: ScmRepo; commit: Commit; rel: string; change: Kind };

const HISTORY_LIMIT = 500;

/** Old and new side of a file change in a commit, as `fullrepo show` specs ('' = empty side). */
function commitSides(c: Commit, rel: string, change: Kind): { left: string; right: string } {
    return {
        left: change === 'added' || !c.parents[0] ? '' : `${c.parents[0]}:${rel}`,
        right: change === 'deleted' ? '' : `${c.id}:${rel}`,
    };
}

class HistoryProvider implements vscode.TreeDataProvider<HistoryNode> {
    private readonly emitter = new vscode.EventEmitter<void>();
    readonly onDidChangeTreeData = this.emitter.event;

    constructor(private model: Model) {
        model.onDidChange(() => this.emitter.fire());
        vscode.window.onDidChangeActiveTextEditor(() => { if (model.repos.size > 1) { this.emitter.fire(); } });
    }

    private current(): ScmRepo | undefined {
        return this.model.forUri(vscode.window.activeTextEditor?.document.uri) ?? [...this.model.repos.values()][0];
    }

    async getChildren(node?: HistoryNode): Promise<HistoryNode[]> {
        if (!node) {
            const scm = this.current();
            if (!scm) { return []; }
            const s = scm.status;
            const log = async (args: string[]) => {
                const r = await runCli(scm.root, ['log', '--json', '-n', String(HISTORY_LIMIT), ...args], true);
                return r.code === 0 ? parseLog(r.stdout) : [];
            };
            const [local, remote, branches] = await Promise.all([
                s.head ? log([]) : Promise.resolve([]),
                s.upstream ? log(['--rev', s.upstream.name]) : Promise.resolve([]),
                runCli(scm.root, ['branch', '--json'], true).then(r => (r.code === 0 ? parseBranches(r.stdout) : undefined)),
            ]);
            const refs = refMap(branches);
            const localIds = new Set(local.map(c => c.id));
            const byId = new Map<string, Commit>();
            for (const c of [...local, ...remote]) { byId.set(c.id, c); }
            return [...byId.values()]
                .sort((a, b) => b.timestamp.localeCompare(a.timestamp))
                .slice(0, HISTORY_LIMIT)
                .map(c => ({ kind: 'commit', scm, commit: c, incoming: !localIds.has(c.id), refs: refs.get(c.id) ?? [] }));
        }
        if (node.kind === 'commit') {
            const r = await runCli(node.scm.root, ['show', '--json', node.commit.id], true);
            if (r.code !== 0) { out.appendLine(`show: ${errorText(r)}`); return []; }
            return (parseCommit(r.stdout).files ?? []).map((f: FileChange) => ({ kind: 'file', scm: node.scm, commit: node.commit, rel: f.path, change: f.kind }));
        }
        return [];
    }

    getTreeItem(node: HistoryNode): vscode.TreeItem {
        if (node.kind === 'commit') {
            const c = node.commit;
            const item = new vscode.TreeItem(firstLine(c.message) || '(no message)', vscode.TreeItemCollapsibleState.Collapsed);
            const refs = node.refs.length ? `[${node.refs.join(', ')}] ` : '';
            item.description = `${refs}${short(c.id)} · ${ago(c.timestamp)}`;
            item.tooltip = new vscode.MarkdownString(
                `**${short(c.id)}**${node.incoming ? ' — *incoming (pull edilməyib)*' : ''}\n\n` +
                `${new Date(c.timestamp).toLocaleString()}${c.author ? ` · ${c.author}` : ''}\n\n${c.message}\n\n` +
                `parent: \`${short(c.parents[0])}\`${c.parents[1] ? ` · merge: \`${short(c.parents[1])}\`` : ''}`);
            item.iconPath = new vscode.ThemeIcon(
                node.incoming ? 'cloud-download' : c.parents.length > 1 ? 'git-merge' : 'git-commit',
                node.incoming ? new vscode.ThemeColor('charts.blue') : undefined);
            item.contextValue = 'commit';
            return item;
        }
        const label = letter(node.change);
        const item = new vscode.TreeItem(path.basename(node.rel), vscode.TreeItemCollapsibleState.None);
        item.description = path.dirname(node.rel) === '.' ? CHANGE_LABEL[label] : path.dirname(node.rel);
        item.resourceUri = vscode.Uri.file(path.join(node.scm.root, node.rel));
        item.iconPath = vscode.ThemeIcon.File;
        item.tooltip = `${CHANGE_LABEL[label]}: ${node.rel}`;
        item.command = { title: 'Open', command: 'fullrepo.openCommitFile', arguments: [node] };
        item.contextValue = 'commitFile';
        return item;
    }
}

function refMap(b: BranchList | undefined): Map<string, string[]> {
    const refs = new Map<string, string[]>();
    for (const br of b?.branches ?? []) {
        if (br.commit) { refs.set(br.commit, [...(refs.get(br.commit) ?? []), br.current ? `★ ${br.name}` : br.name]); }
    }
    return refs;
}

// ---------------------------------------------------------------- commit message (AI)

const MAX_DIFF_CHARS = 24000;

/**
 * Unified diff of the staged changes (all changes when nothing is staged), straight from
 * `fullrepo diff`. Long input makes the model costlier and hides the main change, so it is cut.
 */
async function changeDiff(scm: ScmRepo): Promise<string> {
    const useStaged = scm.staged.size > 0;
    const r = await runCli(scm.root, useStaged ? ['diff', '--staged'] : ['diff'], true);
    let text = r.code === 0 ? r.stdout : '';
    if (!useStaged) {
        // `fullrepo diff` does not show untracked files; include the new ones as additions.
        for (const rel of scm.status.untracked.slice(0, 20)) {
            if (text.length > MAX_DIFF_CHARS) { break; }
            try {
                const data = await fs.promises.readFile(path.join(scm.root, rel));
                const body = data.subarray(0, 8000).includes(0) ? '[binary]\n' : data.toString('utf8');
                text += createTwoFilesPatch(`a/${rel}`, `b/${rel}`, '', body, '', '', { context: 2 });
            } catch { /* vanished or unreadable */ }
        }
    }
    return text.length > MAX_DIFF_CHARS ? text.slice(0, MAX_DIFF_CHARS) + '\n… (diff kəsildi)\n' : text;
}

async function generateMessage(scm: ScmRepo) {
    await scm.refresh();
    const diff = await changeDiff(scm);
    if (!diff.trim()) { vscode.window.showInformationMessage('FullRepo: mesaj yazmaq üçün dəyişiklik yoxdur.'); return; }

    const models = await vscode.lm.selectChatModels();
    if (!models.length) {
        vscode.window.showWarningMessage('FullRepo: AI modeli tapılmadı — GitHub Copilot Chat və ya başqa dil modeli genişlənməsi qur.');
        return;
    }
    const model = models.find(m => m.vendor === 'copilot') ?? models[0];
    const language = vscode.workspace.getConfiguration('fullrepo').get<string>('commitMessageLanguage') || 'English';
    const prompt = [
        `Write a commit message in ${language} for the diff below.`,
        'First line: imperative mood, at most 72 characters, no trailing period.',
        'If the change is not trivial, add a blank line and a short body explaining why, wrapped at 72 characters.',
        'Output only the commit message, no code fences, no quotes.',
        '',
        diff,
    ].join('\n');

    await vscode.window.withProgress({ location: vscode.ProgressLocation.SourceControl, title: 'Commit mesajı yazılır…', cancellable: true }, async (_p, token) => {
        const response = await model.sendRequest([vscode.LanguageModelChatMessage.User(prompt)], {}, token);
        let text = '';
        for await (const chunkText of response.text) {
            text += chunkText;
            scm.sc.inputBox.value = text.replace(/^```\w*\n?|```$/g, '').trim();
        }
    });
}

// ---------------------------------------------------------------- activate

export async function activate(context: vscode.ExtensionContext) {
    minimumCli = (context.extension.packageJSON as { fullrepo?: { minimumCliVersion?: string } }).fullrepo?.minimumCliVersion;
    const docs = new DocumentProvider();
    const model = new Model(docs);
    context.subscriptions.push(
        out,
        model,
        vscode.workspace.registerTextDocumentContentProvider(SCHEME, docs),
        vscode.window.registerFileDecorationProvider(new Decorations(model)),
        vscode.window.registerTreeDataProvider('fullrepo.history', new HistoryProvider(model)),
        vscode.workspace.onDidChangeWorkspaceFolders(() => { void model.discover(); }),
        vscode.workspace.onDidChangeConfiguration(e => { if (e.affectsConfiguration('fullrepo.cliPath')) { void model.discover(); } }),
        vscode.window.onDidChangeWindowState(s => { if (s.focused) { model.repos.forEach(r => r.schedule(100)); } }),
    );

    const reg = (id: string, fn: (...args: any[]) => unknown) =>
        context.subscriptions.push(vscode.commands.registerCommand(id, async (...args) => {
            try { await fn(...args); } catch (e) {
                if (!(e instanceof CliNotFoundError)) { vscode.window.showErrorMessage(`FullRepo: ${(e as Error).message}`); }
            }
        }));

    /** Resource commands: single click, multi-selection or a whole group. */
    const resources = (args: any[]): Resource[] => {
        const list = Array.isArray(args[1]) ? args[1] : args[0] ? [args[0]] : [];
        const flat = list.flatMap((x: any) => (x?.resourceStates ? x.resourceStates : [x]));
        if (flat.length) { return flat.filter((x: unknown): x is Resource => x instanceof Resource); }
        const uri = vscode.window.activeTextEditor?.document.uri;
        const r = model.forUri(uri);
        const rel = r && uri ? r.rel(uri) : null;
        const c = rel ? r!.working.get(rel) : undefined;
        return r && rel && c ? [new Resource(r, 'working', rel, c)] : [];
    };

    /** CLI operation: progress in the SCM view, status refreshed afterwards. */
    const cli = async (scm: ScmRepo, args: string[], title: string): Promise<boolean> => {
        const res = await scm.runBusy(title, async () => {
            const r = await vscode.window.withProgress(
                { location: vscode.ProgressLocation.SourceControl, title },
                () => vscode.window.withProgress({ location: vscode.ProgressLocation.Window, title: `FullRepo: ${title}` }, () => runCli(scm.root, args)));
            await scm.refresh();
            return r;
        });
        if (res.code !== 0) {
            if (scm.status.merge && (args[0] === 'merge' || args[0] === 'pull')) {
                vscode.window.showWarningMessage('FullRepo: merge produced conflicts — resolve them, then use Merge: Continue.');
                return false;
            }
            const action = await vscode.window.showErrorMessage(`FullRepo ${args[0]}: ${errorText(res)}`, 'Show Output');
            if (action) { out.show(); }
            return false;
        }
        if (res.stderr.trim()) { vscode.window.showWarningMessage(`FullRepo ${args[0]}: ${errorText({ ...res, stdout: '' })}`); }
        const last = res.stdout.trim().split('\n').filter(Boolean).pop();
        if (last) { vscode.window.setStatusBarMessage(`FullRepo: ${last}`, 5000); }
        return true;
    };

    /** Runs `fullrepo <verb> [flags] -- <paths>` in chunks; stops at the first failure. */
    const withPaths = async (scm: ScmRepo, head: string[], paths: string[], title: string): Promise<boolean> => {
        for (const part of chunk(paths)) {
            if (!(await cli(scm, [...head, '--', ...part], title))) { return false; }
        }
        return true;
    };

    reg('fullrepo.refresh', async () => { await model.discover(); });

    reg('fullrepo.init', async () => {
        const folder = vscode.workspace.workspaceFolders?.[0];
        if (!folder) { return; }
        const res = await runCli(folder.uri.fsPath, ['init']);
        if (res.code !== 0) { throw new Error(errorText(res)); }
        await model.discover();
    });

    /**
     * Commit, then optionally push or sync (pull + push) — like git's "Commit & Push" menu.
     * `all`: unstaged changes are staged first.
     */
    const commitFlow = async (arg: unknown, after: 'none' | 'push' | 'sync', all = false) => {
        const scm = await model.pick(arg);
        if (!scm || scm.busy) { return; }
        await scm.refresh();
        // Questions first, so the spinner below never waits on a dialog.
        const merging = !!scm.status.merge;
        let stageAll = false;
        let msg = '';
        if (!merging) {
            stageAll = all && scm.working.size > 0;
            if (!scm.staged.size && !stageAll) {
                if (!scm.working.size) { vscode.window.showInformationMessage('FullRepo: commit üçün dəyişiklik yoxdur.'); return; }
                const yes = await vscode.window.showWarningMessage('Staged dəyişiklik yoxdur. Hamısını stage edib commit edək?', { modal: true }, 'Yes');
                if (yes !== 'Yes') { return; }
                stageAll = true;
            }
            msg = scm.sc.inputBox.value.trim();
            if (!msg) {
                msg = (await vscode.window.showInputBox({ prompt: 'Commit mesajı' }))?.trim() ?? '';
                if (!msg) { return; }
            }
        }
        // One spinner from the click to the end of push/sync; the nested steps only change its title.
        await scm.runBusy('Commit', async () => {
            if (merging) {
                if (scm.conflicts.size && !(await withPaths(scm, ['add'], [...scm.conflicts], 'Resolve'))) { return; }
                if (!(await cli(scm, ['merge', '--continue'], 'Merge continue'))) { return; }
            } else {
                if (stageAll && !(await cli(scm, ['add', '-A'], 'Stage all'))) { return; }
                if (!(await cli(scm, ['commit', '-m', msg], 'Commit'))) { return; }
            }
            scm.sc.inputBox.value = '';
            if (after === 'none') { return; }
            if (after === 'sync') {
                if (!(await cli(scm, ['pull'], 'Pull'))) { return; }
                if (scm.status.merge) { vscode.window.showWarningMessage('FullRepo: pull konflikt verdi — həll edib commit et.'); return; }
            }
            if (await cli(scm, ['push'], 'Push')) {
                vscode.window.setStatusBarMessage(`$(check) FullRepo: ${after === 'sync' ? 'Sync' : 'Push'} tamamlandı`, 4000);
            }
        });
    };

    reg('fullrepo.commit', (arg?: unknown) => commitFlow(arg, 'none'));
    reg('fullrepo.commitAll', (arg?: unknown) => commitFlow(arg, 'none', true));
    reg('fullrepo.commitAndPush', (arg?: unknown) => commitFlow(arg, 'push'));
    reg('fullrepo.commitAndSync', (arg?: unknown) => commitFlow(arg, 'sync'));
    reg('fullrepo.commitAllAndPush', (arg?: unknown) => commitFlow(arg, 'push', true));

    reg('fullrepo.generateMessage', async (arg?: unknown) => {
        const scm = await model.pick(arg);
        if (scm && !scm.busy) { await scm.runBusy('Mesaj yazılır', () => generateMessage(scm)); }
    });

    reg('fullrepo.stage', async (...args) => {
        const list = resources(args);
        for (const scm of new Set(list.map(r => r.scm))) {
            await withPaths(scm, ['add'], list.filter(r => r.scm === scm).map(r => r.rel), 'Stage');
        }
    });

    reg('fullrepo.stageAll', async (arg?: unknown) => {
        const scm = await model.pick(arg);
        if (scm) { await cli(scm, ['add', '-A'], 'Stage all'); }
    });

    reg('fullrepo.unstage', async (...args) => {
        const list = resources(args);
        for (const scm of new Set(list.map(r => r.scm))) {
            await withPaths(scm, ['restore', '--staged'], list.filter(r => r.scm === scm).map(r => r.rel), 'Unstage');
        }
    });

    reg('fullrepo.unstageAll', async (arg?: unknown) => {
        const scm = await model.pick(arg);
        if (scm && scm.staged.size) { await withPaths(scm, ['restore', '--staged'], [...scm.staged.keys()], 'Unstage'); }
    });

    const discard = async (list: Resource[]) => {
        list = list.filter(r => r.group === 'working');
        if (!list.length) { return; }
        const untracked = list.filter(r => r.change === 'U');
        const what = list.length === 1 ? `"${list[0].rel}"` : `${list.length} fayl`;
        const detail = untracked.length ? `${untracked.length} untracked fayl Zibil qutusuna gedəcək.` : 'Bu geri qaytarılmır.';
        const yes = await vscode.window.showWarningMessage(`${what} üzrə dəyişiklikləri ləğv edək?`, { modal: true, detail }, 'Discard');
        if (yes !== 'Discard') { return; }
        for (const r of untracked) { await vscode.workspace.fs.delete(r.resourceUri, { useTrash: true }); }
        for (const scm of new Set(list.map(r => r.scm))) {
            const tracked = list.filter(r => r.scm === scm && r.change !== 'U').map(r => r.rel);
            if (tracked.length) { await withPaths(scm, ['checkout'], tracked, 'Discard'); } else { await scm.refresh(); }
        }
    };

    reg('fullrepo.discard', (...args) => discard(resources(args)));
    reg('fullrepo.discardAll', async (arg?: unknown) => {
        const scm = await model.pick(arg);
        if (scm) { await discard(scm.workingGroup.resourceStates as Resource[]); }
    });

    reg('fullrepo.openFile', async (...args) => {
        for (const r of resources(args)) {
            if (r.change !== 'D') { await vscode.window.showTextDocument(r.resourceUri, { preview: false }); }
        }
    });

    reg('fullrepo.openChange', async (r: Resource) => {
        const root = r.scm.root;
        const name = path.basename(r.rel);
        const idx = contentUri(root, r.rel, `:${r.rel}`);
        const head = contentUri(root, r.rel, `HEAD:${r.rel}`);
        if (r.group === 'merge' || r.change === 'U') { return vscode.window.showTextDocument(r.resourceUri); }
        if (r.group === 'working') {
            if (r.change === 'D') { return vscode.commands.executeCommand('vscode.open', idx, {}, `${name} (Deleted)`); }
            return vscode.commands.executeCommand('vscode.diff', idx, r.resourceUri, `${name} (Working Tree)`);
        }
        if (r.change === 'A') { return vscode.commands.executeCommand('vscode.open', idx, {}, `${name} (Index, added)`); }
        if (r.change === 'D') { return vscode.commands.executeCommand('vscode.open', head, {}, `${name} (Deleted)`); }
        return vscode.commands.executeCommand('vscode.diff', head, idx, `${name} (Index)`);
    });

    const openCommitDiff = async (scm: ScmRepo, c: Commit, rel: string, change: Kind) => {
        const { left, right } = commitSides(c, rel, change);
        await vscode.commands.executeCommand('vscode.diff',
            contentUri(scm.root, rel, left), contentUri(scm.root, rel, right),
            `${path.basename(rel)} (${short(c.parents[0]) || '∅'} ↔ ${short(c.id)})`);
    };

    reg('fullrepo.openCommitFile', async (node: HistoryNode) => {
        if (node.kind === 'file') { await openCommitDiff(node.scm, node.commit, node.rel, node.change); }
    });

    reg('fullrepo.copyCommitId', async (node: HistoryNode) => {
        await vscode.env.clipboard.writeText(node.commit.id);
        vscode.window.setStatusBarMessage(`Kopyalandı: ${node.commit.id}`, 3000);
    });

    reg('fullrepo.checkoutCommit', async (node: HistoryNode) => {
        const yes = await vscode.window.showWarningMessage(`${short(node.commit.id)} commit-inə checkout (detached HEAD)?`, { modal: true }, 'Checkout');
        if (yes) { await cli(node.scm, ['checkout', node.commit.id], 'Checkout'); }
    });

    reg('fullrepo.fileHistory', async (uri?: vscode.Uri) => {
        uri = uri instanceof vscode.Uri ? uri : vscode.window.activeTextEditor?.document.uri;
        const scm = model.forUri(uri);
        const rel = scm && uri ? scm.rel(uri) : null;
        if (!scm || !rel) { vscode.window.showWarningMessage('FullRepo: fayl repo-da deyil.'); return; }
        const res = await runCli(scm.root, ['log', '--json', '--stat', '-n', String(HISTORY_LIMIT), '--', rel], true);
        if (res.code !== 0) { throw new Error(errorText(res)); }
        const items = parseLog(res.stdout).flatMap(c => {
            const f = c.files?.find(x => x.path === rel);
            if (!f) { return []; }
            return [{ label: firstLine(c.message) || '(no message)', description: `${short(c.id)} · ${ago(c.timestamp)}`, detail: f.kind === 'added' ? 'Added' : f.kind === 'deleted' ? 'Deleted' : 'Modified', c, f }];
        });
        if (!items.length) { vscode.window.showInformationMessage('FullRepo: bu faylın tarixçəsi yoxdur.'); return; }
        const chosen = await vscode.window.showQuickPick(items, { placeHolder: `${rel} — tarixçə`, matchOnDescription: true });
        if (chosen) { await openCommitDiff(scm, chosen.c, rel, chosen.f.kind); }
    });

    const simple = (id: string, args: string[], title: string) =>
        reg(id, async (arg?: unknown) => { const scm = await model.pick(arg); if (scm) { await cli(scm, args, title); } });
    simple('fullrepo.push', ['push'], 'Push');
    simple('fullrepo.pull', ['pull'], 'Pull');
    simple('fullrepo.fetch', ['fetch'], 'Fetch');
    simple('fullrepo.mergeContinue', ['merge', '--continue'], 'Merge continue');
    simple('fullrepo.stashPop', ['stash', 'pop'], 'Stash pop');

    reg('fullrepo.sync', async (arg?: unknown) => {
        const scm = await model.pick(arg);
        if (!scm) { return; }
        await scm.runBusy('Sync', async () => {
            if (!(await cli(scm, ['pull'], 'Pull'))) { return; }
            if (scm.status.merge) { vscode.window.showWarningMessage('FullRepo: pull konflikt verdi — həll edib commit et.'); return; }
            if (scm.status.upstream?.ahead || (scm.status.branch && !scm.status.upstream)) {
                if (!(await cli(scm, ['push'], 'Push'))) { return; }
            }
            vscode.window.setStatusBarMessage('$(check) FullRepo: Sync tamamlandı', 4000);
        });
    });

    reg('fullrepo.mergeAbort', async (arg?: unknown) => {
        const scm = await model.pick(arg);
        if (!scm) { return; }
        const yes = await vscode.window.showWarningMessage('Merge dayandırılsın? Konflikt həlləri itəcək.', { modal: true }, 'Abort');
        if (yes) { await cli(scm, ['merge', '--abort'], 'Merge abort'); }
    });

    reg('fullrepo.stash', async (arg?: unknown) => {
        const scm = await model.pick(arg);
        if (!scm) { return; }
        const msg = await vscode.window.showInputBox({ prompt: 'Stash mesajı (boş ola bilər)' });
        if (msg === undefined) { return; }
        await cli(scm, msg ? ['stash', '-m', msg] : ['stash'], 'Stash');
    });

    type BranchItem = vscode.QuickPickItem & { value?: string; create?: boolean; remote?: boolean };
    const branchPick = async (scm: ScmRepo, placeHolder: string, withRemote: boolean, withCreate: boolean) => {
        const r = await runCli(scm.root, ['branch', '--json'], true);
        if (r.code !== 0) { throw new Error(errorText(r)); }
        const list = parseBranches(r.stdout);
        const locals = list.branches.filter(b => !b.remote);
        const items: BranchItem[] = [];
        if (withCreate) { items.push({ label: '$(plus) Create new branch…', create: true }); }
        items.push(...locals.filter(b => !b.current).map(b => ({ label: `$(git-branch) ${b.name}`, description: short(b.commit), value: b.name })));
        if (withRemote) {
            items.push(...list.branches.filter(b => b.remote && !locals.some(l => `origin/${l.name}` === b.name))
                .map(b => ({ label: `$(cloud) ${b.name}`, description: 'remote', value: b.name, remote: true })));
        }
        return vscode.window.showQuickPick(items, { placeHolder });
    };

    reg('fullrepo.checkout', async (arg?: unknown) => {
        const scm = await model.pick(arg);
        if (!scm) { return; }
        const chosen = await branchPick(scm, `Checkout (indiki: ${scm.status.branch ?? 'detached'})`, true, true);
        if (!chosen) { return; }
        if (chosen.create) { return vscode.commands.executeCommand('fullrepo.createBranch', scm.sc); }
        if (chosen.remote) {
            // a remote-tracking branch without a local one: create the local branch from it
            await cli(scm, ['checkout', '-b', remoteShortName(chosen.value!), chosen.value!], `Checkout ${chosen.value}`);
        } else {
            await cli(scm, ['checkout', chosen.value!], `Checkout ${chosen.value}`);
        }
    });

    reg('fullrepo.createBranch', async (arg?: unknown) => {
        const scm = await model.pick(arg);
        if (!scm) { return; }
        const name = (await vscode.window.showInputBox({ prompt: 'Yeni branch adı', validateInput: v => (/^[\w./-]+$/.test(v) ? null : 'Yalnız hərf, rəqəm, . / - _') }))?.trim();
        if (name) { await cli(scm, ['checkout', '-b', name], `Branch ${name}`); }
    });

    reg('fullrepo.deleteBranch', async (arg?: unknown) => {
        const scm = await model.pick(arg);
        if (!scm) { return; }
        const chosen = await branchPick(scm, 'Silinəcək branch', false, false);
        if (!chosen?.value) { return; }
        const yes = await vscode.window.showWarningMessage(`"${chosen.value}" branch-i silinsin?`, { modal: true }, 'Delete', 'Force Delete');
        if (yes) { await cli(scm, ['branch', yes === 'Delete' ? '-d' : '-D', chosen.value], `Delete ${chosen.value}`); }
    });

    reg('fullrepo.merge', async (arg?: unknown) => {
        const scm = await model.pick(arg);
        if (!scm) { return; }
        const chosen = await branchPick(scm, `"${scm.status.branch}" içinə merge ediləcək branch`, false, false);
        if (chosen?.value) { await cli(scm, ['merge', chosen.value], `Merge ${chosen.value}`); }
    });

    reg('fullrepo.showOutput', () => out.show());

    await model.discover();
}

export function deactivate() {}
