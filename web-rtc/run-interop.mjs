#!/usr/bin/env node
/**
 * WebRTC interoperability driver.
 *
 * Launches headless Chrome with a throwaway user-data-dir, loads
 * web-rtc/interop.html (two RTCPeerConnections in one page, no signaling
 * server), drives it over the DevTools protocol (CDP), waits for
 * window.__NEARTC_INTEROP__.done and prints the result as JSON.
 *
 * Exits 0 only if the page reports success AND ICE reached connected/completed
 * AND DTLS, SCTP and the DataChannel reached connected/open. Anything else
 * exits non-zero.
 *
 * Uses only Node built-ins; Node >= 21 provides the WebSocket client used for
 * CDP (the `ws` package is used as a fallback if the built-in is missing).
 *
 * Usage:
 *   node web-rtc/run-interop.mjs [--json <path>] [--timeout <ms>]
 *                                [--chrome <binary>] [--stun <host[:port]>]
 *                                [--turn <host:port>] [--turn-user <u>] [--turn-cred <c>]
 *                                [--ice-policy all|relay] [--expect-pair host|relay]
 *                                [--url <page-url>]
 */
import { spawn, spawnSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const PAGE_PATH = path.join(SCRIPT_DIR, 'interop.html');
const DEFAULT_TIMEOUT_MS = 30000;
const DEVTOOLS_WAIT_MS = 15000;
const CDP_CALL_TIMEOUT_MS = 10000;
const POLL_INTERVAL_MS = 200;
const CHROME_CANDIDATES = [
  'google-chrome',
  'google-chrome-stable',
  'google-chrome-beta',
  'chromium',
  'chromium-browser',
  'chrome',
];

function usage() {
  return `Usage: node run-interop.mjs [options]
  --json <path>    also write the result JSON to <path>
  --timeout <ms>   overall wait for window.__NEARTC_INTEROP__.done (default ${DEFAULT_TIMEOUT_MS})
  --chrome <bin>   Chrome/Chromium binary to launch (default: CHROME_PATH or PATH lookup)
  --stun <host>    optional STUN server for the page (srflx candidates); needs network
  --turn <host>    optional TURN server host:port (relay candidates)
  --turn-user <u>  TURN username (required with --turn)
  --turn-cred <c>  TURN credential (required with --turn)
  --ice-policy     all (default) or relay; relay refuses host/srflx candidates
  --expect-pair    require the selected local candidate type to be host or relay
  --url <url>      load this page URL instead of web-rtc/interop.html`;
}

function parseArgs(argv) {
  const opts = {
    json: null, timeout: DEFAULT_TIMEOUT_MS, chrome: null, stun: null, url: null,
    turn: null, turnUser: null, turnCred: null, icePolicy: 'all', expectPair: null,
  };
  const need = (i, flag) => {
    if (i >= argv.length) throw new Error(`${flag} requires a value`);
    return argv[i];
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--json') opts.json = need(++i, a);
    else if (a === '--timeout') {
      const n = Number(need(++i, a));
      if (!Number.isFinite(n) || n < 1000) throw new Error('--timeout must be >= 1000 ms');
      opts.timeout = n;
    } else if (a === '--chrome') opts.chrome = need(++i, a);
    else if (a === '--stun') opts.stun = need(++i, a);
    else if (a === '--turn') opts.turn = need(++i, a);
    else if (a === '--turn-user') opts.turnUser = need(++i, a);
    else if (a === '--turn-cred') opts.turnCred = need(++i, a);
    else if (a === '--ice-policy') {
      opts.icePolicy = need(++i, a);
      if (opts.icePolicy !== 'all' && opts.icePolicy !== 'relay') {
        throw new Error('--ice-policy must be all or relay');
      }
    } else if (a === '--expect-pair') {
      opts.expectPair = need(++i, a);
      if (opts.expectPair !== 'host' && opts.expectPair !== 'relay') {
        throw new Error('--expect-pair must be host or relay');
      }
    }
    else if (a === '--url') opts.url = need(++i, a);
    else if (a === '--help' || a === '-h') { console.log(usage()); process.exit(0); }
    else throw new Error(`unknown argument: ${a}\n${usage()}`);
  }
  return opts;
}

function findChrome(explicit) {
  const names = [explicit, process.env.CHROME_PATH, ...CHROME_CANDIDATES].filter(Boolean);
  for (const name of names) {
    const probe = spawnSync(name, ['--version'], { encoding: 'utf8' });
    if (!probe.error && probe.status === 0) return name;
  }
  return null;
}

async function openWebSocket(url) {
  if (typeof WebSocket === 'function') return new WebSocket(url);
  try {
    const mod = await import('ws');
    const WS = mod.WebSocket ?? mod.default;
    return new WS(url);
  } catch {
    throw new Error('no WebSocket client available: need Node >= 21 (built-in) or the `ws` package');
  }
}

function waitFor(ws, event) {
  return new Promise((resolve, reject) => {
    const onOk = () => { cleanup(); resolve(); };
    const onErr = () => { cleanup(); reject(new Error(`${event} failed`)); };
    const cleanup = () => {
      ws.removeEventListener('open', onOk);
      ws.removeEventListener('close', onErr);
      ws.removeEventListener('error', onErr);
    };
    ws.addEventListener('open', onOk);
    ws.addEventListener('close', onErr);
    ws.addEventListener('error', onErr);
  });
}

function waitForDevTools(child) {
  return new Promise((resolve, reject) => {
    let out = '';
    const timer = setTimeout(() => {
      cleanup();
      reject(new Error(`Chrome did not expose a DevTools endpoint within ${DEVTOOLS_WAIT_MS}ms; stderr:\n${out}`));
    }, DEVTOOLS_WAIT_MS);
    const onData = (chunk) => {
      out += chunk;
      const m = out.match(/DevTools listening on (ws:\/\/\S+)/);
      if (m) { cleanup(); resolve(m[1]); }
    };
    const onExit = (code) => { cleanup(); reject(new Error(`Chrome exited early (code ${code}); stderr:\n${out}`)); };
    const cleanup = () => {
      clearTimeout(timer);
      child.stderr.removeListener('data', onData);
      child.removeListener('exit', onExit);
    };
    child.stderr.on('data', onData);
    child.on('exit', onExit);
  });
}

class Cdp {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 1;
    this.pending = new Map();
    this.consoleLines = [];
    ws.addEventListener('message', (ev) => this.onMessage(ev.data));
  }

  onMessage(data) {
    let msg;
    try { msg = JSON.parse(typeof data === 'string' ? data : Buffer.from(data).toString('utf8')); }
    catch { return; }
    if (msg.id !== undefined) {
      const entry = this.pending.get(msg.id);
      if (!entry) return;
      this.pending.delete(msg.id);
      if (msg.error) entry.reject(new Error(`CDP ${entry.method} failed: ${msg.error.message}`));
      else entry.resolve(msg.result ?? {});
      return;
    }
    if (msg.method === 'Runtime.consoleAPICalled') {
      const text = (msg.params?.args ?? []).map((a) => a.value ?? a.description ?? '').join(' ');
      this.noteConsole(`console.${msg.params?.type}: ${text}`);
    } else if (msg.method === 'Runtime.exceptionThrown') {
      const d = msg.params?.exceptionDetails;
      this.noteConsole(`exception: ${d?.exception?.description ?? d?.text ?? 'unknown'}`);
    }
  }

  noteConsole(line) {
    this.consoleLines.push(line);
    if (this.consoleLines.length > 50) this.consoleLines.shift();
  }

  send(method, params = {}, sessionId = undefined) {
    const id = this.nextId++;
    const msg = { id, method, params };
    if (sessionId !== undefined) msg.sessionId = sessionId;
    this.ws.send(JSON.stringify(msg));
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`CDP call timed out: ${method}`));
      }, CDP_CALL_TIMEOUT_MS);
      this.pending.set(id, {
        method,
        resolve: (v) => { clearTimeout(timer); resolve(v); },
        reject: (e) => { clearTimeout(timer); reject(e); },
      });
    });
  }

  async evaluateJson(sessionId, expression) {
    const res = await this.send('Runtime.evaluate', { expression, returnByValue: true }, sessionId);
    if (res.exceptionDetails) {
      throw new Error(`page evaluation failed: ${res.exceptionDetails.text} ${res.exceptionDetails.exception?.description ?? ''}`);
    }
    return res.result?.value;
  }

  async attachToPage(pageUrl) {
    // Poll the target list: the tab is opened at launch but registration is async.
    const deadline = Date.now() + 10000;
    for (;;) {
      const res = await this.send('Target.getTargets');
      const targets = res.targetInfos ?? [];
      const page = targets.find((t) => t.type === 'page' && t.url.startsWith(pageUrl));
      if (page) {
        const { sessionId } = await this.send('Target.attachToTarget', { targetId: page.targetId, flatten: true });
        return sessionId;
      }
      if (Date.now() > deadline) {
        throw new Error(`no page target for ${pageUrl}; saw: ${targets.map((t) => `${t.type}:${t.url}`).join(', ') || 'none'}`);
      }
      await new Promise((r) => setTimeout(r, 100));
    }
  }

  async waitForResult(sessionId, timeoutMs) {
    const deadline = Date.now() + timeoutMs;
    let last = null;
    while (Date.now() < deadline) {
      const raw = await this.evaluateJson(
        sessionId,
        'window.__NEARTC_INTEROP__ ? JSON.stringify(window.__NEARTC_INTEROP__) : null',
      );
      if (raw) {
        last = JSON.parse(raw);
        if (last.done) return { snapshot: last, timedOut: false };
      }
      await new Promise((r) => setTimeout(r, POLL_INTERVAL_MS));
    }
    return { snapshot: last, timedOut: true };
  }
}

function computePass(snapshot, expectPair) {
  if (!snapshot) return false;
  const iceOk = ['connected', 'completed'].includes(String(snapshot.initiator?.ice?.state));
  const dtlsOk = snapshot.dtlsState === 'connected';
  const sctpOk = snapshot.sctpState === 'connected';
  const dcOk = snapshot.dataChannelState === 'open';
  const pairOk = !expectPair || snapshot.candidatePair?.local?.type === expectPair;
  return snapshot.ok === true && iceOk && dtlsOk && sctpOk && dcOk && pairOk;
}

function pageUrlWithIce(baseUrl, opts) {
  const url = new URL(baseUrl);
  if (opts.stun) url.searchParams.set('stun', opts.stun);
  if (opts.turn) {
    url.searchParams.set('turn', opts.turn);
    url.searchParams.set('turnUser', opts.turnUser ?? '');
    url.searchParams.set('turnCred', opts.turnCred ?? '');
  }
  if (opts.icePolicy && opts.icePolicy !== 'all') url.searchParams.set('icePolicy', opts.icePolicy);
  return url.href;
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const chromeBin = findChrome(opts.chrome);
  if (!chromeBin) {
    console.error('error: no Chrome/Chromium found (tried --chrome, CHROME_PATH, and: ' + CHROME_CANDIDATES.join(', ') + ')');
    process.exit(2);
  }

  if (opts.turn && (!opts.turnUser || !opts.turnCred)) {
    console.error('error: --turn requires --turn-user and --turn-cred');
    process.exit(2);
  }
  if (opts.icePolicy === 'relay' && opts.turn && !opts.expectPair) opts.expectPair = 'relay';

  let pageUrl = opts.url ?? pathToFileURL(PAGE_PATH).href;
  if (!opts.url) pageUrl = pageUrlWithIce(pageUrl, opts);

  const userDataDir = mkdtempSync(path.join(tmpdir(), 'neartc-chrome-'));
  const chromeArgs = [
    '--headless=new',
    '--no-sandbox', // CI containers run as root; harmless otherwise
    '--disable-gpu',
    '--disable-dev-shm-usage',
    '--no-first-run',
    '--no-default-browser-check',
    '--disable-background-timer-throttling',
    '--disable-renderer-backgrounding',
    `--user-data-dir=${userDataDir}`,
    '--remote-debugging-port=0',
    pageUrl,
  ];

  let child = null;
  let ws = null;
  let exitCode = 1;
  let snapshot = null;

  try {
    child = spawn(chromeBin, chromeArgs, { stdio: ['ignore', 'ignore', 'pipe'] });
    const wsUrl = await waitForDevTools(child);
    console.error(`chrome: ${chromeBin} (devtools ${wsUrl})`);
    console.error(`page:   ${pageUrl}`);

    ws = await openWebSocket(wsUrl);
    await waitFor(ws, 'open');
    const cdp = new Cdp(ws);
    const sessionId = await cdp.attachToPage(pageUrl);
    const { snapshot: s, timedOut } = await cdp.waitForResult(sessionId, opts.timeout);

    if (timedOut || !s) {
      snapshot = s ?? {
        schema: 'neartc-interop/1', done: false, ok: false,
        reason: `automation: no result within ${opts.timeout}ms`,
      };
      if (timedOut && s) {
        snapshot.ok = false;
        snapshot.reason = `automation: timed out after ${opts.timeout}ms waiting for done`;
      }
    } else {
      snapshot = s;
    }

    const pass = computePass(snapshot, opts.expectPair);
    const out = JSON.stringify(snapshot, null, 2);
    console.log(out);
    if (opts.json) {
      mkdirSync(path.dirname(path.resolve(opts.json)), { recursive: true });
      writeFileSync(opts.json, out + '\n');
      console.error(`result written to ${opts.json}`);
    }
    if (!pass) {
      if (cdp.consoleLines.length) {
        console.error('--- last page console output ---');
        for (const line of cdp.consoleLines) console.error('  ' + line);
      }
      const pair = snapshot.candidatePair?.local?.type ?? 'none';
      const pairNote = opts.expectPair && pair !== opts.expectPair
        ? `; expected candidate pair ${opts.expectPair}, got ${pair}`
        : '';
      console.error(`FAIL: ${snapshot.reason ?? 'ICE/DataChannel did not reach connected'}${pairNote}`);
      exitCode = 1;
    } else {
      console.error(`PASS: ice=${snapshot.initiator.ice.state} dtls=${snapshot.dtlsState} sctp=${snapshot.sctpState} dc=${snapshot.dataChannelState} rtt=${snapshot.rttMs}ms pair=${snapshot.candidatePair?.local?.type}/${snapshot.candidatePair?.remote?.type}`);
      exitCode = 0;
    }
  } catch (err) {
    console.error('error: ' + err.message);
    if (ws) { snapshot = { schema: 'neartc-interop/1', done: false, ok: false, reason: 'driver error: ' + err.message }; }
    exitCode = 2;
  } finally {
    try { ws?.close(); } catch { /* ignore */ }
    if (child) {
      child.kill('SIGTERM');
      const exited = await new Promise((resolve) => {
        const t = setTimeout(() => resolve(false), 3000);
        child.once('exit', () => { clearTimeout(t); resolve(true); });
      });
      if (!exited) child.kill('SIGKILL');
    }
    try {
      // Chrome may still flush profile files briefly after exit; retry briefly.
      rmSync(userDataDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    } catch { /* leave the temp dir behind rather than masking the run result */ }
  }
  process.exit(exitCode);
}

process.on('SIGINT', () => process.exit(130));
process.on('SIGTERM', () => process.exit(143));

main();
