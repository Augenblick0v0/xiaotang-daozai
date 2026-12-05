import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { setTimeout as delay } from 'node:timers/promises';
import { send, startNavigation } from './transport.mjs';

export const name = 'daozai-deepseek-harness';
export const inject = ['agents', 'userQuestions'];

export function apply(ctx) {
  const config = JSON.parse(readFileSync(new URL('./connection.json', import.meta.url), 'utf8'));
  const query = (request, signal) => send(config.file, request, signal);
  ctx.effect(() => startNavigation(config, query), '岛仔：会话跳转');
  attach(ctx, query);
}

const rootSession = session => !!session?.id && session.header?.origin !== 'subagent';
const truncate = (text, limit) => Buffer.from(typeof text === 'string' ? text : '').subarray(0, limit).toString('utf8');

const questionOffer = questions => {
  if (!Array.isArray(questions) || !questions.length || questions.some(q => q?.intent)) return null;
  return { kind: 'question', questions: questions.map(q => ({ id: q.id, prompt: q.question,
    detail: q.detail ?? '', multiple: q.multiSelect === true,
    options: (q.options ?? []).map(o => ({ label: o.label, description: o.description ?? '' })) })) };
};

export function attach(ctx, query) {
  const shutdown = new AbortController();
  const running = new Map();
  const turns = new WeakMap();
  const handled = new Set();
  let waiting = false;
  let refreshing = false;

  async function decision(session, interaction, aborted) {
    if (waiting || !rootSession(session) || !interaction || shutdown.signal.aborted || aborted?.aborted) return null;
    waiting = true;
    const signal = aborted ? AbortSignal.any([shutdown.signal, aborted]) : shutdown.signal;
    const id = randomUUID();
    const status = { method: 'status_update', id, session: session.id, action_label: '回到会话',
      title: interaction.kind === 'approval' ? '等待审批' : '等待回答', ttl_seconds: 8, interaction };
    let published = false;
    try {
      // 刚进入一轮时，任务状态可能占用同一刷新间隔。
      let result = await query(status, signal);
      if (result?.error === 'busy') {
        await delay(300, undefined, { signal });
        result = await query(status, signal);
      }
      if (!result?.ok || !result.preview) return null;
      published = true;
      let refreshAt = Date.now() + 2400;
      while (!signal.aborted) {
        const reply = await query({ method: 'poll_decision', id }, signal);
        if (!reply?.ok) return null;
        if (reply.decision) return reply.decision;
        if (Date.now() >= refreshAt) {
          const refreshed = await query(status, signal);
          if (!refreshed?.ok || !refreshed.preview) return null;
          refreshAt = Date.now() + 2400;
        }
        await delay(300, undefined, { signal });
      }
      return null;
    } catch {
      return null;
    } finally {
      if (published) await query({ method: 'status_clear', id });
      waiting = false;
    }
  }

  ctx.on('session/event', (session, event) => {
    if (!rootSession(session)) return;
    const data = event?.data ?? {};
    const turn = turns.get(session);
    if (event.type === 'turn/start') {
      const next = { id: randomUUID(), text: '', calls: new Map() };
      turns.set(session, next);
      if (running.size >= 16) running.delete(running.keys().next().value);
      running.set(session.id, next.id);
    } else if (turn && event.type === 'assistant/message') {
      const content = data.message?.content;
      if (Array.isArray(content)) {
        const text = content.filter(block => block?.type === 'text').map(block => block.text).join('\n');
        if (text) turn.text = truncate(text, 32000);
      }
    } else if (turn && event.type === 'tool/call' && turn.calls.size < 64 && typeof data.arguments === 'string'
        && Buffer.byteLength(data.arguments) <= 12000) {
      turn.calls.set(data.callId, { name: data.name, operation: data.arguments });
    } else if (turn && event.type === 'tool/result') {
      turn.calls.delete(data.message?.toolCallId);
    } else if (turn && event.type === 'turn/end') {
      turns.delete(session);
      running.delete(session.id);
      void (async () => {
        await query({ method: 'status_clear', id: turn.id });
        const preview = (await query({ method: 'status' }))?.preview;
        await query({ method: 'complete', id: turn.id, session: session.id, markdown: preview ? turn.text : '' });
      })();
    }
  }, { global: true });

  ctx.on('approval/request', async (req, next) => {
    const session = req.agent?.session;
    const call = turns.get(session)?.calls.get(req.callId);
    const operation = call?.name === req.toolName ? call?.operation ?? '' : '';
    const cwd = typeof session?.header?.cwd === 'string' ? session.header.cwd : '';
    const reply = await decision(session, { kind: 'approval', tool: req.toolName,
      cwd, operation, reason: truncate(req.reason, 2300) }, req.signal);
    if (req.signal?.aborted) return 'cancelled';
    if (reply?.decision === 'allow_once' && cwd && operation) return 'allowed-once';
    if (reply?.decision === 'deny') return 'rejected';
    return next();
  }, { prepend: true });

  ctx.on('user-questions/request', async (req, next) => {
    const reply = await decision(req.agent?.session, questionOffer(req.questions), req.signal);
    if (req.signal?.aborted) throw req.signal.reason;
    if (reply?.decision === 'answer' && Array.isArray(reply.answers)) return { answers: reply.answers };
    return next();
  }, { prepend: true });

  ctx.effect(() => {
    const timer = setInterval(async () => {
      if (waiting || refreshing) return;
      refreshing = true;
      try {
        const service = ctx.get('userQuestions');
        const continued = (ctx.get('agents')?.list() ?? []).filter(agent => rootSession(agent.session))
          .flatMap(agent => (service?.continued?.(agent) ?? []).map(question => ({ agent, question,
            key: JSON.stringify([agent.session.id, question.callId]) })));
        const active = new Set(continued.map(item => item.key));
        for (const key of handled) if (!active.has(key)) handled.delete(key);
        const queued = continued.find(item => !handled.has(item.key) && questionOffer(item.question.questions));
        if (queued) {
          const { agent, question, key } = queued;
          const snapshot = questionOffer(question.questions);
          const lifetime = new AbortController();
          const current = () => service.continued?.(agent)?.find(item => item.callId === question.callId);
          const original = JSON.stringify(snapshot);
          const watcher = setInterval(() => {
            if (JSON.stringify(questionOffer(current()?.questions)) !== original) lifetime.abort();
          }, 450);
          try {
            const reply = await decision(agent.session, snapshot, lifetime.signal);
            if (reply?.decision === 'return_to_client') handled.add(key);
            if (reply?.decision === 'answer' && !lifetime.signal.aborted && Array.isArray(reply.answers)
                && JSON.stringify(questionOffer(current()?.questions)) === original) {
              handled.add(key);
              await service.answer(agent, question.callId, { answers: reply.answers });
            }
          } finally {
            clearInterval(watcher);
          }
          return;
        }
        const entry = Array.from(running.entries()).at(-1);
        if (entry) {
          const [session, id] = entry;
          await query({ method: 'status_update', id, session, title: '处理中',
            action_label: '回到会话', ttl_seconds: 8 }, shutdown.signal);
        }
      } catch { /* 原生客户端可能已先处理同一个问题。 */ }
      finally { refreshing = false; }
    }, 1500);
    timer.unref();
    return () => { clearInterval(timer); shutdown.abort(); };
  }, '岛仔：任务状态和延后提问');
}
