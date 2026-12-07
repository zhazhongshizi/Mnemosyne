import assert from 'node:assert/strict';
import { test } from 'node:test';
import { trackCalls } from './phase-1d-tool-trace.mjs';

const end = { terminal: 'end_turn', expectedTerminal: 'end_turn', exitCode: 0 };

test('ACP approves and completes each concrete call ID, including repeated tool names', () => {
  const trace = trackCalls('fixture', ['memory_get', 'memory_get'], { acp: true });
  for (const id of ['private-first', 'private-second']) {
    const call = trace.observe(id, 'memory_get');
    trace.start(call);
    trace.input(call, { project_id: 'private-project' });
    trace.allow(call, 'allow_once');
    trace.finish(call, 'ok');
  }
  assert.equal(trace.check(end).length, 2);
  assert.doesNotMatch(JSON.stringify(trace.summary(end)), /private-|project_id/);
});

test('approval for another ID, duplicate terminal and extra file execution fail closed', () => {
  const trace = trackCalls('fixture', ['project_context'], { acp: true });
  const call = trace.observe('first', 'project_context');
  trace.start(call);
  trace.input(call, { project_id: 'private-project' });
  trace.allow(trace.observe('other', 'project_context'), 'allow_once');
  trace.finish(call, 'ok');
  trace.finish(call, 'ok');
  trace.mark('non-mcp-action');
  assert.throws(() => trace.check(end), /missing-matched-approval/);
  assert.deepEqual(trace.summary(end).violations, ['unexpected-order-or-count', 'missing-matched-approval',
    'duplicate-terminal', 'non-mcp-action', 'wrong-call-count', 'missing-structured-input', 'unexpected-terminal']);
});

test('a cancelled approval cannot count as a dispatched successful call', () => {
  const trace = trackCalls('fixture', ['project_context'], { acp: true, cancel: true });
  const call = trace.observe('first', 'project_context');
  trace.start(call);
  trace.allow(call, 'cancelled');
  const end = { terminal: 'cancelled', expectedTerminal: 'cancelled', exitCode: 0 };
  assert.equal(trace.check(end).length, 1);
  trace.finish(call, 'ok');
  assert.throws(() => trace.check(end), /tool-dispatched-or-not-cancelled/);
});
