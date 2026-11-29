import { readFile } from 'node:fs/promises';
import { createConnection } from 'node:net';
import { createServer } from 'node:http';

export const SOURCE = 'daozai.deepseek-harness';
const FRAME_LIMIT = 128 * 1024;

export async function send(file, request, signal) {
  if (signal?.aborted) return null;
  let value;
  try {
    value = JSON.parse(await readFile(file, 'utf8'));
  } catch {
    return null;
  }
  const { host, port, token, source, version } = value ?? {};
  if (signal?.aborted || host !== '127.0.0.1' || source !== SOURCE || version !== 1 ||
      !Number.isInteger(port) || port < 1 || port > 65535 || typeof token !== 'string' || !/^[0-9a-f]{64}$/.test(token)) return null;
  const frame = Buffer.from(JSON.stringify({ ...request, version, source, token }) + '\n');
  if (frame.length > FRAME_LIMIT) return null;

  return new Promise(resolve => {
    const socket = createConnection({ host, port });
    let buffer = Buffer.alloc(0);
    const finish = result => {
      signal?.removeEventListener('abort', abort);
      socket.destroy();
      resolve(result);
    };
    const abort = () => finish(null);
    signal?.addEventListener('abort', abort, { once: true });
    if (signal?.aborted) abort();
    socket.setTimeout(750, abort);
    socket.once('connect', () => socket.write(frame));
    socket.once('error', abort);
    socket.once('close', abort);
    socket.on('data', data => {
      if (buffer.length + data.length > FRAME_LIMIT) return finish(null);
      buffer = Buffer.concat([buffer, data]);
      const end = buffer.indexOf(10);
      if (end < 0) return;
      try { finish(JSON.parse(buffer.subarray(0, end).toString('utf8'))); }
      catch { finish(null); }
    });
  });
}

// 这里只传待打开的会话。岛仔凭据留在 Harness 主进程。
export function startNavigation(config, query) {
  const { port, route } = config;
  const authority = `127.0.0.1:${port}`;
  let pending = null;
  let fetching = false;
  let closed = false;
  const server = createServer(async (req, res) => {
    const origin = req.headers.origin;
    if (req.headers.host !== authority || req.url !== `/${route}` ||
        (origin && origin !== 'null' && !/^https?:\/\/(?:localhost|127\.0\.0\.1)(?::[0-9]{1,5})?$/.test(origin))) {
      res.writeHead(404).end();
      return;
    }
    res.setHeader('Cache-Control', 'no-store');
    if (origin) res.setHeader('Access-Control-Allow-Origin', origin);
    if (req.method === 'GET') {
      if (pending) {
        if (pending.expires > Date.now()) {
          res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(pending.request));
          return;
        }
        pending = null;
      }
      if (fetching || closed) { res.writeHead(204).end(); return; }
      fetching = true;
      try {
        const { open } = await query({ method: 'poll_open' }) ?? {};
        if (typeof open?.session !== 'string' || typeof open?.request_id !== 'string') {
          res.writeHead(204).end();
          return;
        }
        pending = { request: open, expires: Date.now() + 4500 };
        res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(open));
      } finally {
        fetching = false;
      }
      return;
    }
    if (req.method !== 'POST') { res.writeHead(405).end(); return; }
    let ack;
    try {
      let body = '';
      for await (const chunk of req) {
        body += chunk.toString('utf8');
        if (body.length > 512) { res.writeHead(413).end(); return; }
      }
      ack = JSON.parse(body);
    }
    catch { res.writeHead(400).end(); return; }
    if (!pending || pending.expires <= Date.now() || pending.request.request_id !== ack?.request_id || typeof ack.opened !== 'boolean') {
      res.writeHead(409).end();
      return;
    }
    // 同一请求只有一次客户端确认。
    pending = null;
    const result = await query({ method: 'ack_open', request_id: ack.request_id, opened: ack.opened });
    res.writeHead(result?.ok ? 204 : 409).end();
  });
  server.requestTimeout = 1600;
  server.headersTimeout = 1600;
  server.on('error', () => {});
  server.listen(port, '127.0.0.1');
  return () => { closed = true; server.close(); server.closeAllConnections(); };
}
