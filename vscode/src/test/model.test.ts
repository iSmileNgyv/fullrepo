import { test } from 'node:test';
import * as assert from 'node:assert/strict';
import { cliVersion, compareVersions, isFullrepoCliVersion, letter, parseBranches, parseCommit, parseLog, parseStatus, remoteShortName } from '../model';

const STATUS = {
    root: '/work/proj', branch: 'main', head: 'a'.repeat(64),
    upstream: { name: 'origin/main', commit: 'b'.repeat(64), ahead: 1, behind: 2 },
    merge: { theirs: 'origin/dev', theirsCommit: 'c'.repeat(64), oursCommit: 'a'.repeat(64), message: 'Merge', conflicts: ['f.txt'] },
    staged: [{ path: 'a.txt', kind: 'modified' }, { path: 'n.txt', kind: 'added' }],
    unstaged: [{ path: 'sub/b.txt', kind: 'deleted' }],
    untracked: ['new.txt'],
};

test('parseStatus: full document', () => {
    const s = parseStatus(JSON.stringify(STATUS));
    assert.equal(s.branch, 'main');
    assert.deepEqual(s.upstream, STATUS.upstream);
    assert.deepEqual(s.merge?.conflicts, ['f.txt']);
    assert.deepEqual(s.staged.map(c => letter(c.kind)), ['M', 'A']);
    assert.deepEqual(s.unstaged, [{ path: 'sub/b.txt', kind: 'deleted' }]);
    assert.deepEqual(s.untracked, ['new.txt']);
});

test('parseStatus: detached, unborn, no upstream/merge', () => {
    const s = parseStatus(JSON.stringify({ ...STATUS, branch: null, head: null, upstream: null, merge: null, staged: [], unstaged: [], untracked: [] }));
    assert.equal(s.branch, null);
    assert.equal(s.head, null);
    assert.equal(s.upstream, null);
    assert.equal(s.merge, null);
});

test('parseStatus: rejects garbage with a helpful message', () => {
    assert.throws(() => parseStatus('On branch main\nnothing to commit'), /not JSON/);
    assert.throws(() => parseStatus('[]'), /expected an object/);
    assert.throws(() => parseStatus(JSON.stringify({ ...STATUS, staged: [{ path: 'x', kind: 'renamed' }] })), /bad change kind/);
    assert.throws(() => parseStatus(JSON.stringify({ ...STATUS, root: undefined })), /"root"/);
});

test('parseLog / parseCommit', () => {
    const c = { id: 'x1', parents: ['p1', 'p2'], message: 'm', timestamp: '2026-01-01T00:00:00.000Z', author: null, branch: 'main' };
    const log = parseLog(JSON.stringify([c, { ...c, id: 'x2', parents: [], files: [{ path: 'a', kind: 'added', binary: false, insertions: 3, deletions: 0 }] }]));
    assert.equal(log.length, 2);
    assert.deepEqual(log[0].parents, ['p1', 'p2']);
    assert.equal(log[0].files, undefined);
    assert.equal(log[1].files?.[0].insertions, 3);
    assert.deepEqual(parseLog('[]'), []);
    assert.throws(() => parseLog('{}'), /expected an array/);
    assert.equal(parseCommit(JSON.stringify(c)).id, 'x1');
});

test('parseBranches', () => {
    const b = parseBranches(JSON.stringify({
        current: null, head: 'h', branches: [
            { name: 'main', commit: 'h', current: false, remote: false },
            { name: 'origin/main', commit: 'h', current: false, remote: true },
            { name: 'new', commit: null, current: true, remote: false },
        ],
    }));
    assert.equal(b.current, null);
    assert.equal(b.branches.filter(x => x.remote).length, 1);
    assert.equal(b.branches[2].commit, null);
    assert.equal(remoteShortName('origin/feature/x'), 'feature/x');
});

test('isFullrepoCliVersion', () => {
    assert.ok(isFullrepoCliVersion('fullrepo 0.1.0\n'));
    assert.ok(isFullrepoCliVersion('fullrepo 0.1.0'));
    assert.ok(!isFullrepoCliVersion(''));
    assert.ok(!isFullrepoCliVersion('other-tool 1.2'));
    assert.ok(!isFullrepoCliVersion('fullrepo: command not found'));
});

test('cliVersion and compareVersions', () => {
    assert.equal(cliVersion('fr 0.2.0\n'), '0.2.0');
    assert.equal(cliVersion('fullrepo 0.3.0-beta.2'), '0.3.0-beta.2');
    assert.equal(cliVersion('other 1.0.0'), undefined);
    assert.equal(compareVersions('0.1.0', '0.2.0'), -1);
    assert.equal(compareVersions('0.10.0', '0.9.0'), 1);
    assert.equal(compareVersions('0.2.0-beta.1', '0.2.0'), -1);
    assert.equal(compareVersions('0.2.0-beta.10', '0.2.0-beta.2'), 1);
    assert.equal(compareVersions('0.2.0', '0.2.0'), 0);
    assert.equal(compareVersions('x', '0.2.0'), undefined);
});
