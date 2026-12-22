#!/usr/bin/env node
/**
 * Two headless Chrome processes negotiate WebRTC from two network
 * namespaces on one machine. Each namespace has its own stack and
 * address. This is not a second physical host and not a NAT test.
 */
import { spawn, spawnSync } from 'node:child_process';
import { createServer } from 'node:http';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));

function findChrome() {
  for (const name of [process.env.CHROME_PATH, 'google-chrome', 'chromium'].filter(Boolean)) {
    const probe = spawnSync(name, ['--version'], { encoding: 'utf8' });
    if (!probe.error && probe.status === 0) return name;
  }
  return null;
}

function startSignal(bindHost) {
  const state = { offer: null, answer: null, offerCand: [], answerCand: [] };
  const server = createServer(async (req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    const read = () => new Promise((resolve) => {
      const chunks = [];
      req.on('data', (c) => chunks.push(c));
      req.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')));
    });
    const send = (code, body) => {
      res.writeHead(code, { 'content-type': 'application/json', 'access-control-allow-origin': '*' });
      res.end(body === undefined ? '' : JSON.stringify(body));
    };
    if (req.method === 'OPTIONS') return send(204);
    if (req.method === 'GET' && (url.pathname === '/' || url.pathname === '/cross-peer.html')) {
      const html = readFileSync(path.join(SCRIPT_DIR, 'cross-peer.html'));
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
      res.end(html);
      return;
    }
    if (req.method === 'POST' && url.pathname === '/offer') {
      state.offer = JSON.parse(await read());
      return send(204);
    }
    if (req.method === 'POST' && url.pathname === '/answer') {
      state.answer = JSON.parse(await read());
      return send(204);
    }
    if (req.method === 'POST' && url.pathname === '/candidate/offer') {
      state.offerCand.push(JSON.parse(await read()));
      return send(204);
    }
    if (req.method === 'POST' && url.pathname === '/candidate/answer') {
      state.answerCand.push(JSON.parse(await read()));
      return send(204);
    }
    if (req.method === 'GET' && url.pathname === '/offer') {
      return state.offer ? send(200, state.offer) : send(204);
    }
    if (req.method === 'GET' && url.pathname === '/answer') {
      return state.answer ? send(200, state.answer) : send(204);
    }
    if (req.method === 'GET' && url.pathname === '/candidate/offer') {
      return state.offerCand.length ? send(200, state.offerCand.shift()) : send(204);
    }
    if (req.method === 'GET' && url.pathname === '/candidate/answer') {
      return state.answerCand.length ? send(200, state.answerCand.shift()) : send(204);
    }
    send(404, { error: 'not found' });
  });
  return new Promise((resolve) => {
    server.listen(0, bindHost, () => resolve({ server, port: server.address().port }));
  });
}

async function openCdp(chrome, pageUrl, debugHost) {
  const dir = mkdtempSync(path.join(tmpdir(), 'neartc-xhost-'));
  const child = spawn(chrome, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
    '--disable-features=WebRtcHideLocalIpsWithMdns',
    `--user-data-dir=${dir}`, '--remote-debugging-port=0', pageUrl,
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  const localWs = await new Promise((resolve, reject) => {
    let out = '';
    const timer = setTimeout(() => reject(new Error('devtools timeout')), 15000);
    child.stderr.on('data', (chunk) => {
      out += chunk;
      const match = out.match(/DevTools listening on (ws:\/\/\S+)/);
      if (match) { clearTimeout(timer); resolve(match[1]); }
    });
    child.on('exit', (code) => reject(new Error('chrome exited ' + code)));
  });
  const localPort = new URL(localWs.replace('ws://', 'http://')).port;
  const forwardPort = 18000 + Number(process.env.NEARTC_FORWARD_SLOT || 0);
  const forward = spawn('python3', [
    path.join(SCRIPT_DIR, 'tcp-forward.py'), debugHost, String(forwardPort), localPort,
  ], { stdio: ['ignore', 'pipe', 'pipe'] });
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('forward timeout')), 5000);
    forward.stdout.on('data', () => { clearTimeout(timer); resolve(); });
    forward.on('exit', (code) => reject(new Error('forward exited ' + code)));
  });
  const wsPath = new URL(localWs.replace('ws://', 'http://')).pathname;
  const ws = new WebSocket(`ws://${debugHost}:${forwardPort}${wsPath}`);
  await new Promise((resolve, reject) => {
    ws.addEventListener('open', resolve);
    ws.addEventListener('error', reject);
  });
  let nextId = 1;
  const pending = new Map();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.id && pending.has(msg.id)) {
      pending.get(msg.id)(msg);
      pending.delete(msg.id);
    }
  });
  const send = (method, params = {}, sessionId) => new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, (msg) => msg.error ? reject(new Error(msg.error.message)) : resolve(msg.result ?? {}));
    ws.send(JSON.stringify({ id, method, params, sessionId }));
  });
  const targets = await send('Target.getTargets');
  const page = (targets.targetInfos ?? []).find((t) => t.type === 'page');
  const { sessionId } = await send('Target.attachToTarget', { targetId: page.targetId, flatten: true });
  return { child, ws, dir, sessionId, send, forward };
}

async function waitResult(peer, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const res = await peer.send('Runtime.evaluate', {
      expression: 'window.__NEARTC_CROSS__ ? JSON.stringify(window.__NEARTC_CROSS__) : null',
      returnByValue: true,
    }, peer.sessionId);
    const raw = res.result?.value;
    if (raw) {
      const value = JSON.parse(raw);
      if (value.done) return value;
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  return { done: false, ok: false, reason: 'timeout' };
}

async function main() {
  const chrome = findChrome();
  if (!chrome) {
    console.error('no chrome');
    process.exit(2);
  }
  const role = process.env.NEARTC_ROLE;
  const signal = process.env.NEARTC_SIGNAL;
  const debugHost = process.env.NEARTC_DEBUG_HOST;
  if (!role || !signal || !debugHost) {
    console.error('NEARTC_ROLE, NEARTC_SIGNAL and NEARTC_DEBUG_HOST are required');
    process.exit(2);
  }
  if (role === 'signal') {
    const bindHost = process.env.NEARTC_BIND || '0.0.0.0';
    const { port } = await startSignal(bindHost);
    console.log(String(port));
    return;
  }
  const page = `${signal}/cross-peer.html?role=${role}&signal=${encodeURIComponent(signal)}`;
  const peer = await openCdp(chrome, page, debugHost);
  try {
    const result = await waitResult(peer, 25000);
    const text = JSON.stringify(result, null, 2);
    console.log(text);
    process.exit(result.ok ? 0 : 1);
  } finally {
    try { peer.ws.close(); } catch {}
    try { peer.child.kill('SIGTERM'); } catch {}
    try { peer.forward.kill('SIGTERM'); } catch {}
    try { rmSync(peer.dir, { recursive: true, force: true }); } catch {}
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(2);
});
