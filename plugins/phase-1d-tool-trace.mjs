import assert from 'node:assert/strict';
import { isDeepStrictEqual } from 'node:util';

export const relayTools = [
  'project_context', 'memory_search', 'memory_get', 'memory_write',
  'memory_update', 'memory_history', 'session_checkpoint',
];

export function trackCalls(turn, expected, { acp = false, cancel = false } = {}) {
  const calls = new Map();
  const notes = new Set();
  function mark(reason) { notes.add(reason); }
  function observe(id, name) {
    if (typeof id !== 'string' || !id) { mark('missing-call-id'); return; }
    if (!calls.has(id)) {
      // One extra record is sufficient to demonstrate the count violation.
      if (calls.size >= expected.length + 1) { mark('extra-call'); return; }
      calls.set(id, { seq: calls.size + 1 });
    }
    const call = calls.get(id);
    if (name) {
      if (!relayTools.includes(name) || (call.name && call.name !== name)) mark('unexpected-tool');
      call.name = relayTools.includes(name) ? name : 'unexpected';
      if (expected[call.seq - 1] !== call.name) mark('unexpected-order-or-count');
    }
    return call;
  }
  function input(call, value) {
    if (value == null) return;
    if (typeof value === 'string') {
      try { value = JSON.parse(value); } catch { mark('invalid-structured-input'); return; }
    }
    if (typeof value !== 'object' || Array.isArray(value)) { mark('invalid-structured-input'); return; }
    if (call.args && !isDeepStrictEqual(call.args, value)) mark('changed-tool-input');
    call.args = value;
  }
  function start(call) {
    if (call.started) mark('duplicate-start');
    call.started = true;
  }
  function allow(call, decision) {
    if (call.approval) mark('duplicate-approval');
    call.approval = decision;
  }
  function finish(call, outcome) {
    if (call.outcome) mark('duplicate-terminal');
    if (!call.started) mark('missing-start');
    if (acp && call.approval !== (cancel ? 'cancelled' : 'allow_once')) mark('missing-matched-approval');
    if (call.approval === 'allow_once' && !call.args) mark('missing-structured-input');
    call.outcome = outcome;
  }
  function summary(extra) {
    return {
      session: turn, runtime: acp ? 'Antigravity ACP' : 'Codex exec',
      expected: [...expected], ...extra,
      calls: [...calls.values()].map(c => ({
        alias: 'call-' + c.seq, method: c.name ?? 'unidentified', started: Boolean(c.started),
        approval: c.approval ?? (acp ? 'missing' : 'configured-per-tool'),
        structuredInput: Boolean(c.args), businessResponse: Boolean(c.response), terminal: c.outcome ?? 'missing',
      })),
      violations: [...notes],
    };
  }
  function check({ terminal, exitCode, expectedTerminal, conflict = false }) {
    if (calls.size !== expected.length) mark('wrong-call-count');
    for (const call of calls.values()) {
      if (!call.started || !call.name || expected[call.seq - 1] !== call.name) mark('unexpected-order-or-count');
      if (cancel) {
        if (call.approval !== 'cancelled' || ![undefined, 'failed', 'cancelled'].includes(call.outcome)) {
          mark('tool-dispatched-or-not-cancelled');
        }
      } else {
        if (!call.args) mark('missing-structured-input');
        if (!(call.outcome === 'ok' || (conflict && call.outcome === 'conflict'))) mark('unexpected-terminal');
      }
    }
    if (terminal !== expectedTerminal || exitCode !== 0) mark('unexpected-turn-terminal');
    assert.equal(notes.size, 0, JSON.stringify(summary({ terminal, exitCode })));
    return [...calls.values()];
  }
  return { observe, start, input, allow, finish, mark, summary, check };
}
