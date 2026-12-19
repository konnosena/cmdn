// Dev-only stand-in for cmdn's remote server: serves dist/remote and speaks the phone protocol
// with fake panes. Run `node scripts/build.mjs --web-only` first.
//   node scripts/remote-mock.mjs [--port 47823] [--code ABCD2345]
// Inspect: GET /mock/log (every WS message received). Simulate: POST /mock/desktop-claim?pane=ID
// (the desktop takes the pane back), POST /mock/drop (cut every WebSocket).
import { createHash, generateKeyPairSync, randomBytes } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { extname, join, normalize } from 'node:path';

const arg = name => {
  const index = process.argv.indexOf(name);
  return index > 0 ? process.argv[index + 1] : undefined;
};
const port = Number(arg('--port') || 47823);
const alphabet = 'ABCDEFGHJKMNPQRSTUVWXYZ23456789';
const pairCode = arg('--code') || Array.from(randomBytes(8), byte => alphabet[byte % alphabet.length]).join('');
const root = 'dist/remote';
const tokens = new Set();
const log = [];
const pushes = [];
const clients = new Set();

const { publicKey } = generateKeyPairSync('ec', { namedCurve: 'prime256v1' });
const jwk = publicKey.export({ format: 'jwk' });
const vapidKey = Buffer.concat([Buffer.from([4]), Buffer.from(jwk.x, 'base64url'), Buffer.from(jwk.y, 'base64url')]).toString('base64url');

const banner = 'Microsoft Windows [Version 10.0.26300.1]\r\n(c) Microsoft Corporation. All rights reserved.\r\n\r\n';
// Queries a terminal answers on its own. The phone must never answer them.
const queries = '\x1b[6n\x1b[c\x1b[>c\x1b[?1004h\x1b]10;?\x07\x1b]11;?\x1b\\\x1b[?2004$p\x1bP$qm\x1b\\\x1b[18t\x1b[5n';

const panes = new Map();
function pane(id, shell, options = {}) {
  const value = {
    id, shell, number: options.number || 1, label: { cmd: 'cmd', powershell: 'PowerShell', wsl: 'WSL' }[shell],
    running: options.running ?? true, activity: options.activity || '',
    cwd: options.cwd || 'C:\\work\\demo',
    ring: Buffer.from(options.ring ?? ''), line: '',
    desktop: options.size || { cols: 120, rows: 30 }, remote: null, owner: 'desktop', size: null, subscribers: new Set(),
  };
  value.size = { ...value.desktop };
  panes.set(id, value);
  return value;
}
const prompt = p => (p.shell === 'powershell' ? `PS ${p.cwd}> ` : p.shell === 'wsl' ? 'me@pc:~$ ' : `${p.cwd}>`);
pane('p-echo', 'cmd', { ring: `${banner}C:\\work\\demo>` });
pane('p-dsr', 'powershell', { ring: `PowerShell 7.5\r\n${queries}PS C:\\work\\demo> `, size: { cols: 100, rows: 30 } });
pane('p-wsl', 'wsl', { number: 2, running: false });
pane('p-busy', 'cmd', { activity: 'working', cwd: 'C:\\Users\\me\\プロジェクト', ring: `${banner}C:\\Users\\me\\プロジェクト>claude\r\n` });

const workspaces = [
  { path: 'C:\\work\\demo', name: 'demo', tabs: [
    { key: 't1', name: '', active: true, panes: ['p-echo'] },
    { key: 't2', name: 'claude', active: false, panes: ['p-dsr', 'p-wsl'] },
  ] },
  { path: 'C:\\Users\\me\\プロジェクト', name: 'プロジェクト', tabs: [{ key: 't3', name: '', active: true, panes: ['p-busy'] }] },
];

function publishedState() {
  return {
    activeWorkspace: workspaces[0].path,
    workspaces: workspaces.map(workspace => ({
      path: workspace.path, name: workspace.name,
      tabs: workspace.tabs.map(tab => ({
        key: tab.key, name: tab.name, active: tab.active,
        panes: tab.panes.map(id => {
          const p = panes.get(id);
          return { id, number: p.number, shell: p.shell, label: p.label, activity: p.activity, running: p.running };
        }),
      })),
    })),
  };
}

function broadcastState() {
  const state = publishedState();
  for (const client of clients) if (client.authed) client.sendJson({ type: 'state', state });
}

function output(p, data) {
  const bytes = Buffer.isBuffer(data) ? data : Buffer.from(data);
  p.ring = Buffer.concat([p.ring, bytes]).subarray(-1024 * 1024);
  for (const client of p.subscribers) client.sendBinary(bytes);
}

function applySize(p, size) {
  if (!size || (size.cols === p.size.cols && size.rows === p.size.rows)) return;
  p.size = { ...size };
  console.log(`[size] ${p.id} -> ${size.cols}x${size.rows} (${p.owner})`);
  for (const client of p.subscribers) client.sendJson({ type: 'size', pane: p.id, ...p.size });
}

function echo(p, data) {
  for (const char of data) {
    if (char === '\r') {
      const line = p.line;
      p.line = '';
      // `query` makes the pane ask the terminal questions right after the user typed.
      output(p, `\r\n${line ? `echo: ${line}\r\n` : ''}${line === 'query' ? queries : ''}${prompt(p)}`);
    } else if (char === '\x7f') {
      if (p.line) {
        p.line = p.line.slice(0, -1);
        output(p, '\b \b');
      }
    } else if (char === '\x03') {
      p.line = '';
      output(p, `^C\r\n${prompt(p)}`);
    } else if (char >= ' ') {
      p.line += char;
      output(p, char);
    } else {
      output(p, `<${char.charCodeAt(0).toString(16)}>`);
    }
  }
}

function handleMessage(client, message) {
  log.push({ at: Date.now(), ...message, token: message.token ? '***' : undefined });
  if (!client.authed) {
    if (message.type === 'auth' && tokens.has(message.token)) {
      client.authed = true;
      clearTimeout(client.authTimer);
      client.sendJson({ type: 'state', state: publishedState() });
    } else {
      client.sendJson({ type: 'error', message: '認証に失敗しました' });
      client.close(4401);
    }
    return;
  }
  const p = panes.get(message.pane);
  switch (message.type) {
    case 'ping':
      client.sendJson({ type: 'pong' });
      break;
    case 'attach':
      client.attached?.subscribers.delete(client);
      client.attached = null;
      if (!p || !p.running) {
        client.sendJson({ type: 'error', message: 'ペインが起動していません' });
        break;
      }
      client.attached = p;
      client.sendJson({ type: 'attached', pane: p.id, ...p.size });
      client.sendBinary(p.ring);
      p.subscribers.add(client);
      if (p.id === 'p-dsr') {
        // A multibyte character split across two frames.
        const bytes = Buffer.from('日本語の出力\r\nPS C:\\work\\demo> ');
        setTimeout(() => output(p, bytes.subarray(0, 4)), 100);
        setTimeout(() => output(p, bytes.subarray(4)), 200);
      }
      break;
    case 'detach':
      client.attached?.subscribers.delete(client);
      client.attached = null;
      break;
    case 'resize':
      if (!p) break;
      p.remote = { cols: message.cols, rows: message.rows };
      if (p.owner === 'remote') applySize(p, p.remote);
      break;
    case 'input':
      if (!p?.running) break;
      if (message.claim && p.owner !== 'remote') {
        p.owner = 'remote';
        applySize(p, p.remote);
      }
      echo(p, String(message.data));
      break;
    case 'start':
      if (!p || p.running) break;
      setTimeout(() => {
        p.running = true;
        p.ring = Buffer.from(`Welcome to Ubuntu\r\n${prompt(p)}`);
        broadcastState();
      }, 600);
      break;
    case 'open-tab': {
      const workspace = workspaces.find(item => item.path === message.workspace);
      if (!workspace) break;
      setTimeout(() => {
        const id = `p-new-${randomBytes(3).toString('hex')}`;
        const p2 = pane(id, message.shell, { cwd: workspace.path, ring: `${message.shell === 'cmd' ? banner : ''}` });
        output(p2, prompt(p2));
        for (const tab of workspace.tabs) tab.active = false;
        workspace.tabs.push({ key: id, name: '', active: true, panes: [id] });
        broadcastState();
      }, 500);
      break;
    }
  }
}

// --- minimal RFC 6455 -------------------------------------------------------

function frame(opcode, payload) {
  const length = payload.length;
  const head = length < 126 ? Buffer.from([0x80 | opcode, length])
    : length < 65536 ? Buffer.from([0x80 | opcode, 126, length >> 8, length & 255])
      : Buffer.concat([Buffer.from([0x80 | opcode, 127]), (() => { const b = Buffer.alloc(8); b.writeBigUInt64BE(BigInt(length)); return b; })()]);
  return Buffer.concat([head, payload]);
}

function upgrade(request, socket) {
  const key = request.headers['sec-websocket-key'];
  if (!key || new URL(request.url, 'http://x').pathname !== '/api/ws') {
    socket.destroy();
    return;
  }
  const accept = createHash('sha1').update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  socket.setNoDelay(true);
  const client = {
    authed: false, attached: null, socket,
    sendJson: message => socket.writable && socket.write(frame(1, Buffer.from(JSON.stringify(message)))),
    sendBinary: bytes => socket.writable && socket.write(frame(2, bytes)),
    close: code => {
      const payload = Buffer.alloc(2);
      payload.writeUInt16BE(code);
      if (socket.writable) socket.end(frame(8, payload));
    },
  };
  client.authTimer = setTimeout(() => { if (!client.authed) client.close(4408); }, 5000);
  clients.add(client);
  let buffer = Buffer.alloc(0);
  socket.on('data', chunk => {
    buffer = Buffer.concat([buffer, chunk]);
    for (;;) {
      if (buffer.length < 2) return;
      const opcode = buffer[0] & 15;
      const masked = buffer[1] & 128;
      let length = buffer[1] & 127;
      let offset = 2;
      if (length === 126) { if (buffer.length < 4) return; length = buffer.readUInt16BE(2); offset = 4; }
      else if (length === 127) { if (buffer.length < 10) return; length = Number(buffer.readBigUInt64BE(2)); offset = 10; }
      const total = offset + (masked ? 4 : 0) + length;
      if (buffer.length < total) return;
      const mask = masked ? buffer.subarray(offset, offset + 4) : null;
      const payload = Buffer.from(buffer.subarray(total - length, total));
      if (mask) for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i & 3];
      buffer = buffer.subarray(total);
      if (opcode === 8) { socket.end(frame(8, Buffer.alloc(0))); return; }
      if (opcode === 9) { socket.write(frame(10, payload)); continue; }
      if (opcode !== 1) continue;
      let message;
      try { message = JSON.parse(payload.toString('utf8')); } catch { continue; }
      handleMessage(client, message);
    }
  });
  const cleanup = () => {
    clients.delete(client);
    client.attached?.subscribers.delete(client);
    clearTimeout(client.authTimer);
  };
  socket.on('close', cleanup);
  socket.on('error', cleanup);
}

// --- HTTP -------------------------------------------------------------------

const types = {
  '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8', '.css': 'text/css; charset=utf-8',
  '.png': 'image/png', '.webmanifest': 'application/manifest+json', '.txt': 'text/plain; charset=utf-8',
};

function json(response, status, body) {
  response.writeHead(status, { 'Content-Type': 'application/json' });
  response.end(JSON.stringify(body));
}

async function body(request) {
  const chunks = [];
  for await (const chunk of request) chunks.push(chunk);
  return Buffer.concat(chunks);
}

function authed(request) {
  const match = /^Bearer (.+)$/.exec(request.headers.authorization || '');
  return Boolean(match && tokens.has(match[1]));
}

const server = createServer(async (request, response) => {
  const url = new URL(request.url, 'http://x');
  const path = url.pathname;
  try {
    if (path === '/api/pair' && request.method === 'POST') {
      const { code, name } = JSON.parse((await body(request)).toString() || '{}');
      if (code !== pairCode) return json(response, 400, { error: 'コードが違うか、有効期限が切れています' });
      const token = randomBytes(32).toString('base64url');
      tokens.add(token);
      console.log(`[pair] ${name}`);
      return json(response, 200, { token, device: { id: randomBytes(4).toString('hex'), name } });
    }
    if (path.startsWith('/api/')) {
      if (!authed(request)) return json(response, 401, { error: 'unauthorized' });
      if (path === '/api/vapid') return json(response, 200, { publicKey: vapidKey });
      if (path === '/api/push') {
        const data = request.method === 'POST' ? JSON.parse((await body(request)).toString()) : null;
        pushes.push({ method: request.method, data });
        console.log(`[push] ${request.method}`);
        response.writeHead(204);
        return response.end();
      }
      if (path === '/api/upload' && request.method === 'POST') {
        const data = await body(request);
        const ext = { 'image/png': 'png', 'image/jpeg': 'jpg', 'image/gif': 'gif', 'image/webp': 'webp', 'image/heic': 'heic' }[request.headers['content-type']];
        if (!ext) return json(response, 415, { error: '対応していない形式です' });
        console.log(`[upload] ${data.length} bytes`);
        return json(response, 200, { path: `C:\\Users\\me\\AppData\\Local\\Temp\\cmdn-clipboard\\remote-20261219-120000-000.${ext}` });
      }
      return json(response, 404, { error: 'not found' });
    }
    if (path === '/mock/log') return json(response, 200, { log, pushes, panes: [...panes.values()].map(p => ({ id: p.id, owner: p.owner, size: p.size, remote: p.remote })) });
    if (path === '/mock/drop' && request.method === 'POST') {
      for (const client of clients) client.socket.destroy();
      return json(response, 200, {});
    }
    if (path === '/mock/desktop-claim' && request.method === 'POST') {
      const p = panes.get(url.searchParams.get('pane'));
      if (!p) return json(response, 404, {});
      p.owner = 'desktop';
      applySize(p, p.desktop);
      return json(response, 200, { size: p.size });
    }
    const file = normalize(join(root, path === '/' ? 'index.html' : decodeURIComponent(path)));
    if (!file.startsWith(normalize(root))) return json(response, 403, {});
    const data = await readFile(file);
    const headers = { 'Content-Type': types[extname(file)] || 'application/octet-stream' };
    if (/index\.html$|sw\.js$/.test(file)) headers['Cache-Control'] = 'no-cache';
    if (file.endsWith('sw.js')) headers['Service-Worker-Allowed'] = '/';
    response.writeHead(200, headers);
    response.end(data);
  } catch (error) {
    if (error.code === 'ENOENT') return json(response, 404, { error: 'not found' });
    console.error(error);
    json(response, 500, { error: String(error) });
  }
});
server.on('upgrade', upgrade);

// A busy pane so the list shows changing activity.
let tick = 0;
setInterval(() => {
  const p = panes.get('p-busy');
  tick++;
  output(p, `\x1b[90m[${new Date().toLocaleTimeString()}]\x1b[0m working ${tick}\r\n`);
  const next = ['working', 'working', 'blocked', 'ready'][tick % 4];
  if (next !== p.activity) {
    p.activity = next;
    broadcastState();
  }
}, 4000);

server.listen(port, '127.0.0.1', () => {
  console.log(`cmdn remote mock on http://127.0.0.1:${port}/  pairing code: ${pairCode}`);
  console.log(`pair link: http://127.0.0.1:${port}/#pair=${pairCode}`);
});
