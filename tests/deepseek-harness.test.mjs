import assert from 'node:assert/strict';
import test from 'node:test';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { setTimeout as delay } from 'node:timers/promises';
import { runInNewContext } from 'node:vm';
import { attach } from '../integrations/deepseek-harness/index.mjs';
import { startNavigation } from '../integrations/deepseek-harness/transport.mjs';

function fixture(t, query) {
  const hooks = new Map();
  attach({
    on: (event, fn) => hooks.set(event, fn),
    effect: fn => t.after(fn()),
    get: () => undefined,
  }, query);
  return hooks;
}

const session = { id: 'isolated-thread', header: { cwd: 'D:/fixture' } };

test('单次审批和完成回复都沿用原会话', async t => {
  const payloads = [];
  const hooks = fixture(t, async request => {
    payloads.push(request);
    const decision = request.method === 'poll_decision' ? { decision: 'allow_once' } : null;
    return { ok: true, preview: true, decision };
  });
  const emit = (type, data) => hooks.get('session/event')(session, { type, data });
  emit('turn/start');
  emit('tool/call', { name: 'fixture', callId: 'one', arguments: '{"operation":"fixture"}' });
  const answer = await hooks.get('approval/request')({ agent: { session }, toolName: 'fixture', callId: 'one' }, () => 'native');
  assert.equal(answer, 'allowed-once');
  assert.equal(payloads[0].interaction.operation, '{"operation":"fixture"}');
  assert.equal(payloads[0].session, session.id);
  assert.equal(payloads[1].id, payloads[0].id);
  assert.equal(payloads[2].id, payloads[0].id);
  const fallback = await hooks.get('approval/request')({ agent: { session }, toolName: 'different', callId: 'one' }, () => 'native');
  assert.equal(fallback, 'native');
  emit('assistant/message', { message: { content: [{ type: 'text', text: '# 已完成' }] } });
  emit('turn/end');
  await delay(0);
  assert.deepEqual(payloads.at(-1), { method: 'complete', id: payloads.at(-1).id, session: session.id, markdown: '# 已完成' });
});

test('单个回调保留多选和自填，权限范围问题交给原界面', async t => {
  const answers = [{ id: 'choice', selected: ['甲', '乙'], custom: '丙' }];
  const sent = [];
  const hooks = fixture(t, async request => {
    sent.push(request);
    return { ok: true, preview: true, decision: request.method === 'poll_decision' ? { decision: 'answer', answers } : null };
  });
  const ask = hooks.get('user-questions/request');
  assert.deepEqual(await ask({ agent: { session }, questions: [{ id: 'choice', multiSelect: true,
    question: '选择', options: [{ label: '甲' }, { label: '乙' }] }] }, () => 'native'), { answers });
  assert.equal(sent[0].interaction.questions[0].multiple, true);
  assert.equal(await ask({ agent: { session }, questions: [{ intent: { kind: 'approval' } }] }, () => 'native'), 'native');
  assert.equal(sent.length, 3);
});

test('关闭预览、断开连接和原生取消分别走原有回调', async t => {
  const hooks = fixture(t, async () => ({ ok: false, error: 'interaction_hidden' }));
  const approve = hooks.get('approval/request');
  assert.equal(await approve({ agent: { session }, toolName: 'fixture' }, () => 'native'), 'native');
  assert.equal(await approve({ agent: { session }, toolName: 'fixture', signal: AbortSignal.abort() }, () => 'native'), 'cancelled');
  const offline = fixture(t, async () => null).get('approval/request');
  assert.equal(await offline({ agent: { session }, toolName: 'fixture' }, () => 'native'), 'native');
});

test('界面经回环连接打开原会话，并向岛仔确认同一个跳转', async t => {
  const listener = createServer();
  const port = await new Promise(resolve => listener.listen(0, '127.0.0.1', () => resolve(listener.address().port)));
  await new Promise(resolve => listener.close(resolve));
  const route = 'a'.repeat(48);
  const endpoint = `http://127.0.0.1:${port}/${route}`;
  const requests = [];
  const opened = [];
  t.after(startNavigation({ port, route }, async request => {
    requests.push(request);
    return request.method === 'poll_open' ? { ok: true, open: { request_id: 'jump-1', session: session.id } } : { ok: true };
  }));

  let client;
  let poll;
  const window = { __ModuleLoader__: { load: module => { client = module.factory(); } },
    setTimeout: fn => { poll = fn; }, clearTimeout: () => {}, focus: () => {} };
  const template = await readFile(new URL('../integrations/deepseek-harness/navigation-client.js', import.meta.url), 'utf8');
  runInNewContext(template.replace('__DAOZAI_NAVIGATION_ENDPOINT__', endpoint), { window, fetch, AbortController });
  client.apply({ effect: fn => t.after(fn()), uiWorkspace: { openSession: target => opened.push(target) },
    sessions: { list: { getSnapshot: () => ({ byId: { [session.id]: {} } }) } } });
  const untrusted = await fetch(endpoint, { headers: { Origin: 'https://unrelated.example' } });
  assert.equal(untrusted.status, 404);
  await poll();
  assert.deepEqual(opened, [session.id]);
  assert.deepEqual(requests, [{ method: 'poll_open' }, { method: 'ack_open', request_id: 'jump-1', opened: true }]);
});
