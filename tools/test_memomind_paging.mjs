// node --test tools/test_memomind_paging.mjs
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { LINE_CHARS, PAGE_LINES, pageText, paginate } from '../memomind/paging.js';

const EMAIL = `Subject: Docs Site Shipping Update

Hi,

We're shipping the docs site on Friday. Alex will review the change log by Thursday, and I'll record the demo video. Once the build passes, I'll send the release notes to the team.

Best,
Sam`;

test('a one-page result has no page count, and press is done', () => {
  assert.deepEqual(paginate('Ship Friday'), ['Ship Friday']);
  assert.equal(pageText(['Ship Friday'], 0), 'Ship Friday\n\npress done · hold close');
});

test('every line fits and every page holds at most PAGE_LINES lines', () => {
  const pages = paginate(EMAIL);
  assert.ok(pages.length > 1);
  for (const page of pages) {
    const lines = page.split('\n');
    assert.ok(lines.length <= PAGE_LINES);
    assert.ok(lines.every((line) => line.length <= LINE_CHARS));
    assert.notEqual(lines[0], '');
  }
});

test('no word is lost or reordered', () => {
  const words = (text) => text.split(/\s+/).filter(Boolean);
  assert.deepEqual(words(paginate(EMAIL).join('\n')), words(EMAIL));
});

test('footer counts pages and names each gesture', () => {
  const pages = ['one', 'two', 'three'];
  assert.equal(pageText(pages, 0), 'one\n\n1/3 · press next · hold close');
  assert.equal(pageText(pages, 1), 'two\n\n2/3 · press next · double back · hold close');
  assert.equal(pageText(pages, 2), 'three\n\n3/3 · press done · double back · hold close');
});
