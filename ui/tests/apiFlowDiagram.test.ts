import test from 'node:test';
import assert from 'node:assert/strict';
import {
  DEFAULT_API_FLOW_DIAGRAM,
  DEFAULT_API_FLOW_JSON,
  addApiFlowReturnStep,
  addApiFlowService,
  addApiFlowStep,
  buildApiFlowSvg,
  computeApiFlowLayout,
  duplicateApiFlowStep,
  isApiFlowJsonText,
  moveApiFlowService,
  moveApiFlowStep,
  parseApiFlowDiagram,
  removeApiFlowService,
  removeApiFlowStep,
  serializeApiFlowDiagram,
} from '../src/utils/apiFlowDiagram.ts';

test('parseApiFlowDiagram and serializeApiFlowDiagram roundtrip cleanly and handle bad input', () => {
  const parsed = parseApiFlowDiagram(DEFAULT_API_FLOW_JSON);
  assert.equal(parsed.services.length, 4);
  assert.equal(parsed.steps.length, 6);
  assert.equal(parsed.title, 'Checkout API Flow');

  const fallback = parseApiFlowDiagram('{invalid');
  assert.equal(fallback.services.length, DEFAULT_API_FLOW_DIAGRAM.services.length);
  assert.equal(isApiFlowJsonText(DEFAULT_API_FLOW_JSON), true);
  assert.equal(isApiFlowJsonText('plain text'), false);

  const reserialized = serializeApiFlowDiagram(parsed);
  const again = parseApiFlowDiagram(reserialized);
  assert.deepEqual(again.services.map((s) => s.id), parsed.services.map((s) => s.id));
  assert.deepEqual(again.steps.map((s) => s.label), parsed.steps.map((s) => s.label));
});

test('builder mutations add, reorder, duplicate, return, and remove services & steps', () => {
  let d = parseApiFlowDiagram(DEFAULT_API_FLOW_JSON);
  d = addApiFlowService(d, { name: 'Stripe API', kind: 'external', color: 'rose' });
  assert.equal(d.services.length, 5);
  assert.equal(d.services[4].id, 'stripe_api');

  d = moveApiFlowService(d, 4, 3);
  assert.equal(d.services[3].id, 'stripe_api');

  d = addApiFlowStep(d, {
    from: 'orders',
    to: 'stripe_api',
    method: 'POST',
    label: '/v1/charges',
    latency: '140 ms',
  });
  const lastStep = d.steps[d.steps.length - 1];
  assert.equal(lastStep.from, 'orders');
  assert.equal(lastStep.to, 'stripe_api');

  // + Return reverses the previous hop into a dashed response arrow
  d = addApiFlowReturnStep(d);
  const retStep = d.steps[d.steps.length - 1];
  assert.equal(retStep.from, 'stripe_api');
  assert.equal(retStep.to, 'orders');
  assert.equal(retStep.kind, 'response');

  const countBeforeDup = d.steps.length;
  d = duplicateApiFlowStep(d, countBeforeDup - 1);
  assert.equal(d.steps.length, countBeforeDup + 1);
  d = moveApiFlowStep(d, d.steps.length - 1, d.steps.length - 2);
  d = removeApiFlowStep(d, d.steps.length - 1);
  assert.equal(d.steps.length, countBeforeDup);

  // Removing a service cleans up steps referencing it
  d = removeApiFlowService(d, 'stripe_api');
  assert.equal(d.services.length, 4);
  assert.equal(d.steps.some((s) => s.from === 'stripe_api' || s.to === 'stripe_api'), false);
});

test('computeApiFlowLayout and buildApiFlowSvg render vertical lifelines, top-to-bottom stack, activation bars, and self-calls', () => {
  const d = parseApiFlowDiagram({
    version: 1,
    title: 'Auth & Cache <v2>',
    services: [
      { id: 'client', name: 'Mobile <iOS>', subtitle: 'App', kind: 'client', color: 'sky' },
      { id: 'auth', name: 'Auth API', subtitle: ':8443', kind: 'gateway', color: 'violet' },
    ],
    steps: [
      { id: 's1', from: 'client', to: 'auth', method: 'POST', label: '/oauth/token', kind: 'request', latency: '18 ms', group: 'Handshake' },
      { id: 's2', from: 'auth', to: 'auth', method: 'SIGN', label: 'Sign RS256 JWT', kind: 'request', latency: '2 ms' },
      { id: 's3', from: 'auth', to: 'client', method: '200 OK', label: 'access_token', kind: 'response', note: 'Expires in 3600s' },
    ],
  });

  const layout = computeApiFlowLayout(d);
  assert.equal(layout.lanes.length, 2);
  assert.ok(layout.lanes[1].cx > layout.lanes[0].cx, 'services must lay out left-to-right');
  assert.equal(layout.steps.length, 3);
  assert.ok(layout.steps[0].y < layout.steps[1].y && layout.steps[1].y < layout.steps[2].y, 'steps must flow top-to-bottom');
  assert.equal(layout.steps[1].isSelf, true);
  assert.ok(layout.activations.length >= 2, 'activation bars should be computed on active lifelines');
  assert.equal(layout.groups.length, 1);

  for (const theme of ['dark', 'light'] as const) {
    const { svg, width, height } = buildApiFlowSvg(d, { theme });
    assert.ok(width > 300 && height > 200);
    assert.ok(svg.startsWith('<svg ') && svg.endsWith('</svg>'));
    assert.equal(svg.includes('<foreignObject'), false);
    assert.ok(svg.includes('Mobile &lt;iOS&gt;'), 'service names must be XML-escaped');
    assert.ok(svg.includes('HANDSHAKE'), 'group divider banner should render');
    assert.ok(svg.includes('Sign RS256 JWT'), 'self-call label should render');
    assert.ok(svg.includes('18 ms'), 'latency pill should render');
    assert.ok(svg.includes('Expires in 3600s'), 'step note should render');
  }
});
