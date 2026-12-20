import test from 'node:test';
import assert from 'node:assert/strict';
import { splitAutolinkUrl } from '../src/utils/markdownLink.ts';

test('splitAutolinkUrl strips trailing markdown bold/italic/strikethrough delimiters', () => {
  assert.deepEqual(splitAutolinkUrl('http://192.168.50.95:8477**'), {
    url: 'http://192.168.50.95:8477',
    trailing: '**',
  });
  assert.deepEqual(splitAutolinkUrl('http://192.168.50.95:8477.**'), {
    url: 'http://192.168.50.95:8477',
    trailing: '.**',
  });
  assert.deepEqual(splitAutolinkUrl('http://192.168.50.95:8477**).'), {
    url: 'http://192.168.50.95:8477',
    trailing: '**).',
  });
  assert.deepEqual(splitAutolinkUrl('https://example.com/app*'), {
    url: 'https://example.com/app',
    trailing: '*',
  });
  assert.deepEqual(splitAutolinkUrl('https://example.com/old~~'), {
    url: 'https://example.com/old',
    trailing: '~~',
  });
  assert.deepEqual(splitAutolinkUrl('https://example.com/app__'), {
    url: 'https://example.com/app',
    trailing: '__',
  });
});

test('splitAutolinkUrl preserves valid internal underscores, query params, and balanced parens', () => {
  assert.deepEqual(
    splitAutolinkUrl('https://en.wikipedia.org/wiki/Rust_(programming_language)'),
    {
      url: 'https://en.wikipedia.org/wiki/Rust_(programming_language)',
      trailing: '',
    }
  );
  assert.deepEqual(
    splitAutolinkUrl('https://en.wikipedia.org/wiki/Rust_(programming_language)).'),
    {
      url: 'https://en.wikipedia.org/wiki/Rust_(programming_language)',
      trailing: ').',
    }
  );
  assert.deepEqual(
    splitAutolinkUrl('http://192.168.50.95:8477/api?a=1&amp;b=2**'),
    {
      url: 'http://192.168.50.95:8477/api?a=1&amp;b=2',
      trailing: '**',
    }
  );
  assert.deepEqual(
    splitAutolinkUrl('http://192.168.50.95:8477&#39;'),
    {
      url: 'http://192.168.50.95:8477',
      trailing: '&#39;',
    }
  );
});
