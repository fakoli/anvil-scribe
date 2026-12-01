// node --test tools/test_memomind_config.mjs
import assert from 'node:assert/strict';
import { test } from 'node:test';

import * as scribeConfig from '../memomind/config.js';

test('accepts https URLs and strips trailing slashes', () => {
  const res = scribeConfig.validateServerUrl('  https://scribe.example.test:8454/api///  ');
  assert.deepEqual(res, { ok: true, url: 'https://scribe.example.test:8454/api' });
});

test('accepts loopback http://127.0.0.1 and http://[::1]', () => {
  assert.deepEqual(
    scribeConfig.validateServerUrl('http://127.0.0.1:8790/'),
    { ok: true, url: 'http://127.0.0.1:8790' },
  );
  assert.deepEqual(
    scribeConfig.validateServerUrl('http://[::1]:8790'),
    { ok: true, url: 'http://[::1]:8790' },
  );
});

test('rejects non-loopback http, creds, query, fragment, oversized, non-http schemes', () => {
  const bad = [
    'http://scribe.example.test:8790',
    'http://127.0.0.1.example.test:8790',
    'http://127.0.0.2:8790',
    'https://user:pass@scribe.example.test:8790',
    'https://scribe.example.test:8790?token=abc',
    'https://scribe.example.test:8790#frag',
    'javascript:alert(1)',
    'ftp://scribe.example.test',
    'not a url',
    `https://scribe.example.test/${'a'.repeat(scribeConfig.MAX_URL_LENGTH)}`,
  ];
  for (const candidate of bad) {
    const res = scribeConfig.validateServerUrl(candidate);
    assert.equal(res.ok, false, `expected reject for ${candidate.slice(0, 60)}`);
  }
});

test('validateApiKey rejects control chars, whitespace, non-ASCII, and oversized tokens', () => {
  assert.deepEqual(scribeConfig.validateApiKey('  '), { ok: true, key: '' });
  assert.deepEqual(scribeConfig.validateApiKey('  tok_abc.123  '), { ok: true, key: 'tok_abc.123' });
  for (const bad of ['a\r\nb', 'a\nb', 'a\0b', 'two words', 'tab\there', 'dash—here', 'x'.repeat(scribeConfig.MAX_API_KEY_LENGTH + 1)]) {
    assert.equal(scribeConfig.validateApiKey(bad).ok, false);
    assert.throws(() => scribeConfig.buildAuthHeaders(bad));
  }
});

test('normalizeConfig defaults textScale and ruledPaper cleanly', () => {
  assert.deepEqual(scribeConfig.normalizeConfig(null), {
    serverUrl: '',
    rememberKey: false,
    textScale: 'default',
    ruledPaper: true,
  });
  assert.equal(scribeConfig.normalizeConfig({ textScale: 'huge' }).textScale, 'default');
  assert.equal(scribeConfig.normalizeConfig({ ruledPaper: false }).ruledPaper, false);
});
