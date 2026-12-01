import { test } from 'node:test';
import * as assert from 'node:assert/strict';
import { chunk, CliNotFoundError, resolveCli, ResolveDeps } from '../cli';

const FULLREPO = 'fullrepo 0.1.0\n';
const OTHER = 'other-tool 1.0\n';

function deps(over: Partial<ResolveDeps> & { versions?: Record<string, string | undefined>; existing?: string[] }): ResolveDeps {
    const versions = over.versions ?? {};
    const existing = over.existing ?? Object.keys(versions);
    return {
        configured: '',
        home: '/Users/me',
        shellLookup: async () => undefined,
        exists: p => existing.includes(p),
        versionOf: async b => versions[b],
        ...over,
    };
}

test('configured path wins and must be the FullRepo CLI', async () => {
    assert.equal(await resolveCli(deps({ configured: '/x/fullrepo', versions: { '/x/fullrepo': FULLREPO, '/Users/me/.local/bin/fullrepo': FULLREPO } })), '/x/fullrepo');
    await assert.rejects(resolveCli(deps({ configured: '/x/fullrepo', versions: { '/x/fullrepo': OTHER } })), CliNotFoundError);
});

test('login-shell PATH beats ~/.local/bin and /usr/local/bin', async () => {
    const r = await resolveCli(deps({
        shellLookup: async () => '/opt/tools/fullrepo',
        versions: { '/opt/tools/fullrepo': FULLREPO, '/Users/me/.local/bin/fullrepo': FULLREPO, '/usr/local/bin/fullrepo': OTHER },
    }));
    assert.equal(r, '/opt/tools/fullrepo');
});

test('an unrelated program in /usr/local/bin is never preferred', async () => {
    const r = await resolveCli(deps({ versions: { '/usr/local/bin/fullrepo': OTHER, '/Users/me/.local/bin/fullrepo': FULLREPO } }));
    assert.equal(r, '/Users/me/.local/bin/fullrepo');
    // even when the shell PATH resolves to it first
    const r2 = await resolveCli(deps({
        shellLookup: async () => '/usr/local/bin/fullrepo',
        versions: { '/usr/local/bin/fullrepo': OTHER, '/opt/homebrew/bin/fullrepo': FULLREPO },
    }));
    assert.equal(r2, '/opt/homebrew/bin/fullrepo');
});

test('only an unrelated program present: error telling the user to install FullRepo', async () => {
    await assert.rejects(
        resolveCli(deps({ versions: { '/usr/local/bin/fullrepo': OTHER } })),
        (e: Error) => e instanceof CliNotFoundError && /not the FullRepo CLI/.test(e.message) && /Install the FullRepo CLI/.test(e.message));
});

test('nothing found', async () => {
    await assert.rejects(resolveCli(deps({})), /was not found/);
});

test('chunk', () => {
    assert.deepEqual(chunk([1, 2, 3, 4, 5], 2), [[1, 2], [3, 4], [5]]);
    assert.deepEqual(chunk([], 2), []);
});
