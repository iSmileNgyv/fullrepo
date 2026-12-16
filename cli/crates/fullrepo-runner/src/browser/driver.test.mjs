// Unit tests of the driver's pure helpers: node --test driver.test.mjs (run by `cargo test -p
// fullrepo-runner` too, see browser.rs). The browser itself is tested in fullrepo-server's tests/native.rs.
import { test } from 'node:test';
import assert from 'node:assert/strict';

process.argv[2] = '--test'; // load without reading requests from stdin
const { redactUrl, withoutCallback, allowedUrl } = await import('./driver.mjs');

test('codes and tokens in the fragment are redacted', () => {
  assert.equal(
    redactUrl('https://app.example/cb#state=s1&session_state=x&code=secret-code'),
    'https://app.example/cb#state=s1&session_state=redacted&code=redacted',
  );
  assert.equal(
    redactUrl('https://app.example/#access_token=t0k&token_type=Bearer'),
    'https://app.example/#access_token=redacted&token_type=redacted',
  );
  assert.equal(redactUrl('https://app.example/docs#section-2'), 'https://app.example/docs#section-2');
  assert.equal(redactUrl('https://app.example/?q=1&code=abc'), 'https://app.example/?q=1&code=redacted');
});

test('a sign-in callback is not opened again with its one-time parameters', () => {
  assert.equal(
    withoutCallback('https://procurax.example/api/auth/callback/keycloak?code=c1&state=s1&session_state=x&iss=https%3A%2F%2Fauth'),
    'https://procurax.example/api/auth/callback/keycloak',
  );
  assert.equal(withoutCallback('https://spa.example/app#state=s1&code=c1&tab=2'), 'https://spa.example/app#tab=2');
  assert.equal(withoutCallback('https://spa.example/app#id_token=x&state=s1'), 'https://spa.example/app');
  // Not a callback: left as it is.
  assert.equal(withoutCallback('https://app.example/orders?state=open&page=2'), 'https://app.example/orders?state=open&page=2');
  assert.equal(withoutCallback('not a url'), 'not a url');
});

test('the handoff control address is loopback, other origins need listing', () => {
  assert.equal(allowedUrl('http://fullrepo-handoff.localhost/abc', []), true);
  assert.equal(allowedUrl('https://auth.iso.com.az/realms/iso', ['https://procurax.iso.com.az']), false);
  assert.equal(
    allowedUrl('https://auth.iso.com.az/realms/iso', ['https://procurax.iso.com.az', 'https://auth.iso.com.az']),
    true,
  );
});

import { mkdtempSync, writeFileSync, rmSync, symlinkSync, mkdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createHash, randomUUID } from 'node:crypto';
const { readArtifact } = await import('./driver.mjs');

test('artifact chunks preserve bytes, digest, and workspace scope', () => {
  const dir = mkdtempSync(join(tmpdir(), 'fr-artifact-'));
  try {
    const bytes = Buffer.from('original screenshot fixture');
    const sha = createHash('sha256').update(bytes).digest('hex');
    const artifactId = 'shot-' + randomUUID() + '-' + sha;
    const path = join(dir, artifactId + '.png');
    writeFileSync(path, bytes);
    const a = readArtifact({ artifactId, length: 8 }, dir);
    const b = readArtifact({ artifactId, offset: a.nextOffset }, dir);
    assert.equal(a.sha256, sha);
    assert.equal(a.eof, false);
    assert.equal(b.eof, true);
    assert.deepEqual(Buffer.concat([Buffer.from(a.data,'base64'), Buffer.from(b.data,'base64')]), bytes);
    const other = join(dir, 'other');
    mkdirSync(other);
    assert.throws(() => readArtifact({ artifactId }, other), {code:'artifact_not_found'});
    assert.throws(() => readArtifact({ artifactId:'../secret' }, dir), {code:'invalid_input'});
    assert.throws(() => readArtifact({ artifactId, offset:-1 }, dir), {code:'invalid_input'});
    assert.throws(() => readArtifact({ artifactId, length:65537 }, dir), {code:'invalid_input'});
    writeFileSync(path, 'tampered');
    assert.throws(() => readArtifact({ artifactId }, dir), {code:'artifact_changed'});
    rmSync(path);
    const target = join(dir,'target');
    writeFileSync(target, bytes);
    symlinkSync(target,path);
    assert.throws(() => readArtifact({ artifactId }, dir), {code:'artifact_not_found'});
  } finally { rmSync(dir,{recursive:true,force:true}); }
});
