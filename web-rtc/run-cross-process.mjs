#!/usr/bin/env node
/**
 * Two headless Chrome processes negotiate WebRTC through a local signaling
 * server. This is cross-process on one host, not a second machine.
 */
import { spawn, spawnSync } from 'node:child_process';
import { createServer } from 'node:http';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const PAGE = pathToFileURL(path.join(SCRIPT_DIR, 'cross-peer.html')).href;

function findChrome() {
  for (const name of [process.env.CHROME_PATH, 'google-chrome', 'chromium'].filter(Boolean)) {
    const probe = spawnSync(name, ['--version'], { encoding: 'utf8' });
    if (!probe.error && probe.status === 0) return name;
  }
  return null;
}

function startSignal() {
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
    server.listen(0, '127.0.0.1', () => resolve({ server, port: server.address().port }));
  });
}

async function openCdp(chrome, pageUrl) {
  const dir = mkdtempSync(path.join(tmpdir(), 'neartc-cross-'));
  const child = spawn(chrome, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
    '--allow-file-access-from-files',
    `--user-data-dir=${dir}`, '--remote-debugging-port=0', pageUrl,
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  const wsUrl = await new Promise((resolve, reject) => {
    let out = '';
    const timer = setTimeout(() => reject(new Error('devtools timeout')), 15000);
    child.stderr.on('data', (chunk) => {
      out += chunk;
      const match = out.match(/DevTools listening on (ws:\/\/\S+)/);
      if (match) { clearTimeout(timer); resolve(match[1]); }
    });
    child.on('exit', (code) => reject(new Error('chrome exited ' + code)));
  });
  const ws = new WebSocket(wsUrl);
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
  return { child, ws, dir, sessionId, send };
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
  const { server, port } = await startSignal();
  const signal = `http://127.0.0.1:${port}`;
  const offerUrl = `${signal}/cross-peer.html?role=offer&signal=${encodeURIComponent(signal)}`;
  const answerUrl = `${signal}/cross-peer.html?role=answer&signal=${encodeURIComponent(signal)}`;
  let offer;
  let answer;
  try {
    answer = await openCdp(chrome, answerUrl);
    offer = await openCdp(chrome, offerUrl);
    const [offerResult, answerResult] = await Promise.all([
      waitResult(offer, 20000),
      waitResult(answer, 20000),
    ]);
    const report = { schema: 'neartc-cross-process/1', offer: offerResult, answer: answerResult };
    const text = JSON.stringify(report, null, 2);
    console.log(text);
    const jsonPath = process.argv.includes('--json') ? process.argv[process.argv.indexOf('--json') + 1] : null;
    if (jsonPath) writeFileSync(jsonPath, text + '\n');
    const ok = offerResult.ok && answerResult.ok;
    process.exit(ok ? 0 : 1);
  } finally {
    for (const peer of [offer, answer]) {
      try { peer?.ws.close(); } catch {}
      try { peer?.child.kill('SIGTERM'); } catch {}
      try { if (peer?.dir) rmSync(peer.dir, { recursive: true, force: true }); } catch {}
    }
    server.close();
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(2);
});
