import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildUserQuestionPayload,
  isMultiSelectQuestion,
  toggleQuestionSelection,
} from '../src/utils/userQuestion.ts';

test('isMultiSelectQuestion recognizes multi_select and alias flags', () => {
  assert.equal(isMultiSelectQuestion(null), false);
  assert.equal(isMultiSelectQuestion({}), false);
  assert.equal(isMultiSelectQuestion({ multi_select: false }), false);
  assert.equal(isMultiSelectQuestion({ multi_select: true }), true);
  assert.equal(isMultiSelectQuestion({ is_multi_select: true }), true);
  assert.equal(isMultiSelectQuestion({ allow_multiple: true }), true);
  assert.equal(isMultiSelectQuestion({ response_type: 'multi_select' }), true);
  assert.equal(isMultiSelectQuestion({ response_type: 'multiple' }), true);
  assert.equal(isMultiSelectQuestion({ response_type: 'single' }), false);
});

test('toggleQuestionSelection adds and removes items cleanly', () => {
  let sel: string[] = [];
  sel = toggleQuestionSelection(sel, 'Lint');
  assert.deepEqual(sel, ['Lint']);
  sel = toggleQuestionSelection(sel, 'Tests');
  assert.deepEqual(sel, ['Lint', 'Tests']);
  sel = toggleQuestionSelection(sel, 'Lint');
  assert.deepEqual(sel, ['Tests']);
});

test('buildUserQuestionPayload formats multi-select answers with and without custom note', () => {
  assert.equal(
    buildUserQuestionPayload({ multiSelect: true, selectedOptions: [], freeText: '   ' }),
    null
  );

  assert.deepEqual(
    buildUserQuestionPayload({
      multiSelect: true,
      selectedOptions: ['Unit tests', 'Build', 'Unit tests'],
      freeText: '',
    }),
    {
      answer: 'Unit tests, Build',
      selectedOptions: ['Unit tests', 'Build'],
    }
  );

  assert.deepEqual(
    buildUserQuestionPayload({
      multiSelect: true,
      selectedOptions: ['Unit tests', 'Build'],
      freeText: 'Skip slow benchmarks',
    }),
    {
      answer: 'Unit tests, Build\nNote: Skip slow benchmarks',
      selectedOptions: ['Unit tests', 'Build'],
    }
  );

  assert.deepEqual(
    buildUserQuestionPayload({
      multiSelect: true,
      selectedOptions: [],
      freeText: 'Run custom script instead',
    }),
    {
      answer: 'Run custom script instead',
      selectedOptions: [],
    }
  );
});

test('buildUserQuestionPayload preserves single-select behavior', () => {
  assert.equal(buildUserQuestionPayload({ multiSelect: false, freeText: '' }), null);
  assert.deepEqual(
    buildUserQuestionPayload({ multiSelect: false, freeText: 'Staging' }),
    {
      answer: 'Staging',
      selectedOptions: [],
    }
  );
});
