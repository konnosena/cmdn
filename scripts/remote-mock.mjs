// Dev-only stand-in for cmdn's remote server: serves dist/remote and speaks the phone protocol
// with fake panes. Run `node scripts/build.mjs --web-only` first.
//   node scripts/remote-mock.mjs [--port 47823] [--code ABCD2345] [--idle-ms 900000]
// Open it as http://localhost:<port>/ (WebAuthn needs a domain as RP ID, not an IP address).
// Passkeys: challenges, origin, RP ID hash, flags, userHandle and base64url fields are checked; signatures
// and attestation are not. Pairing returns a ticket that only authorizes registering the passkey.
// Inspect: GET /mock/log (every WS message received; sizes lists every PTY size change). Simulate:
// POST /mock/desktop-claim?pane=ID (the PC user clicks or types in the pane), POST /mock/drop (cut every WebSocket), POST /mock/expire-sessions
// (sessions end silently; the next HTTP call gets 401 reauth), POST /mock/lock (sessions end and
// sockets close with 4403), POST /mock/revoke (devices removed, sockets close with 4401; their passkeys
// then get 401 unknownCredential).
// Web updates: GET /api/web-version reports dist/remote's version. POST /mock/web-version {"version":"x"} makes it
// report another one; add "serve":true to also put it in the served index.html, as if that build were installed.
// POST /mock/web-version {} goes back to the built one. /mock/log lists the checks under webVersionChecks.
// Order: each workspace carries updatedAt, as the PC does (ms; 0 = nothing since startup). Activity changes, input,
// start and open-tab bump it. POST /mock/bump?path=FOLDER[&at=MS] sets it by hand (at=0 resets), omit updatedAt
// from the state with ?legacy=1 (POST /mock/bump?legacy=1, again with legacy=0 to restore).
// Sessions: the state says sessions:true and {type:"sessions"} lists made-up Claude Code, Codex, agy and OpenCode
// sessions. {type:"resume-session",tool,id} brings the session's running pane forward or opens one (marked with
// session:{tool,id}), in a new folder if it is not open. POST /mock/sessions?off=1 acts as a cmdn without them
// (off=0 back), ?empty=1 lists none, ?slow=MS delays the answer. --root DIR serves another build of the web app.
// Width (protocol 4): the state says width:true. {type:"claim",pane,cols,rows} gives the pane that client's size,
// {type:"resize"} stores the client's size and applies it while the client owns the pane, input with claim:true
// takes it at the stored size, and release, detach, attaching elsewhere or disconnecting give it back to the
// desktop size. At least 20x5. POST /mock/width?off=1 acts as an older cmdn (off=0 back). The pane p-size is a
// program that redraws a full-width frame on each resize and prints the size it got.
import { createHash, generateKeyPairSync, randomBytes } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { extname, join, normalize } from 'node:path';

const arg = name => {
  const index = process.argv.indexOf(name);
  return index > 0 ? process.argv[index + 1] : undefined;
};
const port = Number(arg('--port') || 47823);
const idleMs = Number(arg('--idle-ms') || 900000);
const alphabet = 'ABCDEFGHJKMNPQRSTUVWXYZ23456789';
const pairCode = arg('--code') || Array.from(randomBytes(8), byte => alphabet[byte % alphabet.length]).join('');
const root = arg('--root') || 'dist/remote';
// id -> { id, name, credential: { id } | null, ticket, ticketExpires, challenge: { value, expires } | null }
// A device is pending (no credential) until its passkey is registered with the pairing ticket.
const devices = new Map();
// Discoverable logins: outstanding challenges (value -> expires), at most 32.
const loginChallenges = new Map();
const loginFailures = [];
// session -> { deviceId, lastActive }
const sessions = new Map();
const issuedSessions = [];
const issuedTickets = [];
const passkeyLog = [];
const log = [];
const pushes = [];
const clients = new Set();
let clientCount = 0;
const webVersionChecks = [];
// { version, serve } while the reported web app version is overridden.
let webOverride = null;
const builtVersion = async () => JSON.parse(await readFile(join(root, 'web.json'), 'utf8')).version;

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
    // remote: client id -> its size; owner: 'desktop' or the owning client's id.
    desktop: options.size || { cols: 120, rows: 30 }, remote: new Map(), owner: 'desktop', size: null, subscribers: new Set(),
  };
  value.size = { ...value.desktop };
  panes.set(id, value);
  return value;
}
const prompt = p => (p.shell === 'powershell' ? `PS ${p.cwd}> ` : p.shell === 'wsl' ? 'me@pc:~$ ' : `${p.cwd}>`);
pane('p-echo', 'cmd', { ring: `${banner}C:\\work\\demo>` });
pane('p-dsr', 'powershell', { ring: `PowerShell 7.5\r\n${queries}PS C:\\work\\demo> `, size: { cols: 100, rows: 30 } });
pane('p-wsl', 'wsl', { number: 2, running: false });
pane('p-size', 'cmd', { cwd: 'C:\\work\\sizes' });
// Claude Code's symbols, which phone fonts lack (src/remote/fonts).
const claude = [
  '❯ fix the failing test', '', '⏺ Update(src/app.js)', '  ⎿  Updated src/app.js with 2 additions', '',
  '✻ Thinking… (esc to interrupt)', '  ⏸ plan mode on (shift+tab to cycle)', '  ⏵⏵ auto mode on (shift+tab to cycle)', '',
].join('\r\n');
pane('p-busy', 'cmd', { activity: 'working', cwd: 'C:\\Users\\me\\プロジェクト', ring: `${banner}C:\\Users\\me\\プロジェクト>claude\r\n${claude}` });
// For the phone's display themes: the 16 colours, 256 colours, truecolor (Claude Code's own picks for a dark
// terminal: faint on a light one), bold, dim and Japanese, then numbered lines to scroll.
const sgr = (codes, text) => `\x1b[${codes}m${text}\x1b[0m`;
const ansiNames = ['black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white'];
const swatches = [
  '\x1b[1m色見本\x1b[0m',
  ansiNames.map((name, i) => sgr(30 + i, name)).join(' '),
  ansiNames.map((name, i) => sgr(90 + i, name)).join(' '),
  `${ansiNames.map((_, i) => sgr(40 + i, ` ${i} `)).join('')}${ansiNames.map((_, i) => sgr(100 + i, ` ${i + 8}`.padEnd(3))).join('')}`,
  `256: ${Array.from({ length: 36 }, (_, i) => sgr(`38;5;${16 + i * 6}`, '█')).join('')}${Array.from({ length: 24 }, (_, i) => sgr(`38;5;${232 + i}`, '█')).join('')}`,
  `${sgr('38;5;250', '256色 250 明るい灰色')} ${sgr('38;5;244', '256色 244')} ${sgr('38;5;214', '256色 214')}`,
  sgr('38;2;255;255;255', '本文 rgb(255,255,255) Claude Codeの白い文字'),
  sgr('38;2;200;200;200', '薄い灰色 rgb(200,200,200) light gray'),
  sgr('38;2;153;153;153', '補足 rgb(153,153,153) inactive'),
  sgr('38;2;80;80;80', 'とても薄い rgb(80,80,80) subtle'),
  `${sgr('38;2;215;119;87', '⏺')} ${sgr('1;38;2;255;255;255', 'Update')}(src/app.js)`,
  `  ${sgr('38;2;153;153;153', '⎿  Updated src/app.js with 2 additions')}`,
  sgr('48;2;34;92;43;38;2;255;255;255', '+ const added = true; // 追加'),
  sgr('48;2;122;41;54;38;2;255;255;255', '- const removed = true; // 削除'),
  sgr('38;2;177;185;249', '❯ 次は何をしますか? (suggestion)'),
  `${sgr(1, '太字 bold')} ${sgr(2, 'dim 暗い')} ${sgr('2;38;2;153;153;153', 'dim gray')} ${sgr(3, 'italic')} ${sgr(4, 'underline')}`,
  '日本語：吾輩は猫である。名前はまだ無い。どこで生れたかとんと見当がつかぬ。',
  sgr('38;2;136;136;136', '─'.repeat(40)),
];
const numbered = Array.from({ length: 60 }, (_, i) => `L${String(i + 1).padStart(3, '0')} ${sgr(90, 'scroll line')} ${['red', 'green', 'blue'].map((name, k) => sgr(31 + [0, 1, 3][k], name)).join(' ')}`);
pane('p-colors', 'cmd', { ring: `${[...numbered, ...swatches].join('\r\n')}\r\nC:\\work\\demo>` });

const workspaces = [
  { path: 'C:\\work\\demo', name: 'demo', updatedAt: 0, tabs: [
    { key: 't1', name: '', active: true, panes: ['p-echo'] },
    { key: 't2', name: 'claude', active: false, panes: ['p-dsr', 'p-wsl'] },
    { key: 't4', name: '色見本', active: false, panes: ['p-colors'] },
    { key: 't5', name: '', title: 'Claude Code', active: false, panes: ['p-size'] },
  ] },
  { path: 'C:\\Users\\me\\プロジェクト', name: 'プロジェクト', updatedAt: 0, tabs: [{ key: 't3', name: '', title: 'Fix the login bug', active: true, panes: ['p-busy'] }] },
];

// Made-up sessions, newest first as the PC sends them; times are relative to the mock's start.
const minute = 60_000;
const started = Date.now();
const fixtureSessions = [
  { tool: 'claude', id: '3f2a9c1e-7b4d-4e8a-9c21-5d6e7f8a9b01', title: 'ログイン画面の入力チェックを直す', path: 'C:\\work\\demo', age: 4 * minute },
  { tool: 'codex', id: '8b1c2d3e-4f5a-4b6c-8d7e-9f0a1b2c3d4e', title: 'Add retries to the upload client', path: 'C:\\Users\\me\\プロジェクト', age: 38 * minute },
  { tool: 'opencode', id: 'ses_4Fq9ZrT2mXc8LpB1kD7wQe3NaY', title: 'READMEのセットアップ手順を見直す', path: 'C:\\work\\demo', age: 3 * 60 * minute },
  { tool: 'agy', id: 'c0ffee00-1234-4abc-9def-0123456789ab', title: 'Refactor the settings dialog', path: 'C:\\work\\docs', age: 26 * 60 * minute },
  { tool: 'claude', id: '5e6f7a8b-9c0d-4e1f-a2b3-c4d5e6f7a8b9', title: 'テストが時々落ちる原因を調べる', path: 'C:\\Users\\me\\プロジェクト', age: 3 * 24 * 60 * minute },
  { tool: 'codex', id: '0a1b2c3d-4e5f-4a6b-8c7d-8e9f0a1b2c3d', title: 'Move the config file to TOML', path: 'C:\\work\\demo', age: 10 * 24 * 60 * minute },
  { tool: 'claude', id: '9d8c7b6a-5f4e-4d3c-b2a1-0f9e8d7c6b5a', title: 'ドキュメントサイトのCIを用意する', path: 'C:\\work\\docs', age: 45 * 24 * 60 * minute },
];
const sessionMode = { off: false, empty: false, slow: 0 };
const folderName = path => path.split('\\').filter(Boolean).at(-1) || path;
const sessionList = () => (sessionMode.empty ? [] : fixtureSessions.map(({ tool, id, title, path, age }) => ({
  tool, id, title, folder: folderName(path), path, updated: started - age,
})));
// The panes opened for a session, while they run: pane id -> { tool, id }.
const paneSessions = new Map();

function resumeSession(client, message) {
  const session = fixtureSessions.find(item => item.tool === message.tool && item.id === message.id);
  if (!session) {
    client.sendJson({ type: 'error', message: 'セッションが見つかりません。' });
    return;
  }
  const running = [...paneSessions].find(([id, value]) => value.tool === session.tool && value.id === session.id && panes.get(id)?.running);
  if (running) {
    const workspace = workspaceOf(running[0]);
    for (const tab of workspace.tabs) tab.active = tab.panes.includes(running[0]);
    bump(workspace);
    broadcastState();
    return;
  }
  setTimeout(() => {
    let workspace = workspaces.find(item => item.path === session.path);
    if (!workspace) {
      workspace = { path: session.path, name: folderName(session.path), updatedAt: 0, tabs: [] };
      workspaces.push(workspace);
    }
    const id = `p-resume-${randomBytes(3).toString('hex')}`;
    const command = { claude: 'claude --resume', codex: 'codex resume', agy: 'agy --resume', opencode: 'opencode --session' }[session.tool];
    const p2 = pane(id, 'cmd', { cwd: session.path, ring: `${banner}${session.path}>${command} ${session.id}\r\n\r\n⏺ ${session.title}\r\n\r\n❯ ` });
    p2.activity = 'ready';
    paneSessions.set(id, { tool: session.tool, id: session.id });
    for (const tab of workspace.tabs) tab.active = false;
    workspace.tabs.push({ key: id, name: '', title: session.title, active: true, panes: [id] });
    bump(workspace);
    broadcastState();
  }, 500);
}

let legacy = false;
// Never goes backwards or repeats, so a bump always changes the order.
function bump(workspace, at) {
  workspace.updatedAt = at ?? Math.max(workspace.updatedAt + 1, Date.now());
}
const workspaceOf = id => workspaces.find(workspace => workspace.tabs.some(tab => tab.panes.includes(id)));

function publishedState() {
  return {
    activeWorkspace: workspaces[0].path,
    workspaces: workspaces.map(workspace => ({
      path: workspace.path, name: workspace.name,
      ...(legacy ? {} : { updatedAt: workspace.updatedAt }),
      tabs: workspace.tabs.map(tab => ({
        key: tab.key, name: tab.name, active: tab.active,
        ...(legacy ? {} : { title: tab.title || '' }),
        panes: tab.panes.map(id => {
          const p = panes.get(id);
          const session = !sessionMode.off && paneSessions.get(id);
          return { id, number: p.number, shell: p.shell, label: p.label, activity: p.activity, running: p.running, ...(session ? { session } : {}) };
        }),
      })),
    })),
  };
}

const widthMode = { off: false };
const stateMessage = () => ({
  type: 'state', state: publishedState(), ...(sessionMode.off ? {} : { sessions: true }), ...(widthMode.off ? {} : { width: true }),
});

function broadcastState() {
  const message = stateMessage();
  for (const client of clients) if (client.authed) client.sendJson(message);
}

function output(p, data) {
  const bytes = Buffer.isBuffer(data) ? data : Buffer.from(data);
  p.ring = Buffer.concat([p.ring, bytes]).subarray(-1024 * 1024);
  for (const client of p.subscribers) client.sendBinary(bytes);
}

const sizes = [];
function applySize(p, size) {
  if (!size || (size.cols === p.size.cols && size.rows === p.size.rows)) return;
  p.size = { ...size };
  const owner = p.owner === 'desktop' ? 'desktop' : `client ${p.owner}`;
  console.log(`[size] ${p.id} -> ${size.cols}x${size.rows} (${owner})`);
  sizes.push({ at: Date.now(), pane: p.id, ...p.size, owner });
  for (const client of p.subscribers) client.sendJson({ type: 'size', pane: p.id, ...p.size });
  if (p.id === 'p-size') drawSize(p);
}
// Like Claude Code: clears and redraws its frame at the new width.
function drawSize(p) {
  const { cols, rows } = p.size;
  const inner = cols - 2;
  const fit = text => text.padEnd(inner).slice(0, inner);
  const lines = [
    `╭${'─'.repeat(inner)}╮`,
    `│${fit(' ✻ Welcome to the size demo')}│`,
    `│${fit('')}│`,
    `│${fit(`   cwd: ${p.cwd}`)}│`,
    `╰${'─'.repeat(inner)}╯`,
    '',
    `\x1b[38;2;215;119;87m⏺\x1b[0m Window size: ${cols} columns × ${rows} rows`,
    '',
    '─'.repeat(cols),
    `> ${p.line}`,
    '─'.repeat(cols),
    '  ? for shortcuts',
  ];
  output(p, `\x1b[2J\x1b[3J\x1b[H${lines.join('\r\n')}\x1b[10;${3 + p.line.length}H`);
}
drawSize(panes.get('p-size'));
const atLeast = ({ cols, rows }) => ({ cols: Math.max(20, cols), rows: Math.max(5, rows) });
// The client leaves the pane: its size is forgotten and, if it had the pane, the desktop size comes back.
function release(p, client) {
  if (!p) return;
  p.remote.delete(client.id);
  if (p.owner !== client.id) return;
  p.owner = 'desktop';
  applySize(p, p.desktop);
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

// The size demo keeps its own prompt line inside its frame.
function sizeInput(p, data) {
  for (const char of data) {
    if (char === '\r') p.line = '';
    else if (char === '\x7f') p.line = p.line.slice(0, -1);
    else if (char >= ' ') p.line += char;
  }
  drawSize(p);
}

function handleMessage(client, message) {
  log.push({ at: Date.now(), ...message, session: message.session ? '***' : undefined });
  if (!client.authed) {
    if (message.type !== 'auth' || !sessionValid(message.session)) {
      client.sendJson({ type: 'error', message: 'ロックを解除してください', reauth: true });
      client.close(4403);
    } else {
      client.authed = true;
      client.session = message.session;
      clearTimeout(client.authTimer);
      client.sendJson(stateMessage());
    }
    return;
  }
  touchSession(client.session);
  const p = panes.get(message.pane);
  switch (message.type) {
    case 'ping':
      client.sendJson({ type: 'pong' });
      break;
    case 'attach':
      if (client.attached !== p) release(client.attached, client);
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
      release(client.attached, client);
      client.attached?.subscribers.delete(client);
      client.attached = null;
      break;
    case 'resize':
      if (!p) break;
      p.remote.set(client.id, atLeast(message));
      if (p.owner === client.id) applySize(p, p.remote.get(client.id));
      break;
    case 'claim':
      if (!p || widthMode.off) break;
      p.remote.set(client.id, atLeast(message));
      p.owner = client.id;
      applySize(p, p.remote.get(client.id));
      break;
    case 'release':
      if (!widthMode.off) release(p, client);
      break;
    case 'input':
      if (!p?.running) break;
      if (message.claim && p.owner !== client.id && p.remote.has(client.id)) {
        p.owner = client.id;
        applySize(p, p.remote.get(client.id));
      }
      if (!message.data) break;
      if (p.id === 'p-size') {
        sizeInput(p, String(message.data));
        break;
      }
      echo(p, String(message.data));
      bump(workspaceOf(p.id));
      broadcastState();
      break;
    case 'start':
      if (!p || p.running) break;
      setTimeout(() => {
        p.running = true;
        p.ring = Buffer.from(`Welcome to Ubuntu\r\n${prompt(p)}`);
        bump(workspaceOf(p.id));
        broadcastState();
      }, 600);
      break;
    case 'sessions':
      if (sessionMode.off) client.sendJson({ type: 'error', message: '不明なメッセージです。' });
      else setTimeout(() => client.sendJson({ type: 'sessions', items: sessionList() }), sessionMode.slow);
      break;
    case 'resume-session':
      if (sessionMode.off) client.sendJson({ type: 'error', message: '不明なメッセージです。' });
      else resumeSession(client, message);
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
        bump(workspace);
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
    id: ++clientCount, authed: false, attached: null, socket,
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
    if (client.authed) touchSession(client.session);
    clients.delete(client);
    for (const p of panes.values()) release(p, client);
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
  '.woff2': 'font/woff2',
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

// A session lives while one of its sockets is open and until idleMs after its last use.
function sessionValid(session) {
  const entry = typeof session === 'string' && sessions.get(session);
  if (!entry || !devices.has(entry.deviceId)) return false;
  const open = [...clients].some(client => client.authed && client.session === session);
  if (!open && Date.now() - entry.lastActive > idleMs) {
    sessions.delete(session);
    return false;
  }
  return true;
}

function touchSession(session) {
  const entry = sessions.get(session);
  if (entry) entry.lastActive = Date.now();
}

function newSession(device) {
  const session = randomBytes(32).toString('base64url');
  sessions.set(session, { deviceId: device.id, lastActive: Date.now() });
  issuedSessions.push(session);
  return { session, idleMs, device: { id: device.id, name: device.name } };
}

function closeClients(filter, code) {
  for (const client of [...clients]) {
    if (!filter(client)) continue;
    client.sendJson({ type: 'error', message: code === 4403 ? 'ロックを解除してください' : '登録が解除されました', reauth: code === 4403 || undefined });
    client.authed = false;
    client.close(code);
  }
}

// --- passkeys (shape checks only) -------------------------------------------

const b64url = /^[A-Za-z0-9_-]+$/;
const isB64 = value => typeof value === 'string' && b64url.test(value);
const userHandleOf = device => Buffer.from(device.id).toString('base64url');

function ticketDevice(request) {
  const match = /^Bearer (.+)$/.exec(request.headers.authorization || '');
  const device = match && [...devices.values()].find(item => item.ticket === match[1]);
  return device && device.ticketExpires > Date.now() ? device : null;
}

// Throws a message when the ceremony result is malformed or does not answer a challenge of ours.
// Returns the device for a login.
function checkCeremony(kind, body, host, device) {
  if (!body || body.type !== 'public-key' || !isB64(body.id) || body.id !== body.rawId) throw new Error('id/rawId/type');
  const response = body.response || {};
  const fields = kind === 'create' ? ['clientDataJSON', 'attestationObject'] : ['clientDataJSON', 'authenticatorData', 'signature'];
  for (const field of fields) if (!isB64(response[field])) throw new Error(`response.${field} is not base64url`);
  const clientData = JSON.parse(Buffer.from(response.clientDataJSON, 'base64url').toString('utf8'));
  if (kind === 'create') {
    const challenge = device.challenge;
    device.challenge = null; // single use, even when the check fails
    if (!challenge || challenge.expires < Date.now() || clientData.challenge !== challenge.value) throw new Error('challenge');
  } else {
    const expires = loginChallenges.get(clientData.challenge);
    loginChallenges.delete(clientData.challenge);
    if (!expires || expires < Date.now()) throw new Error('challenge');
  }
  if (clientData.type !== `webauthn.${kind}`) throw new Error(`clientData.type ${clientData.type}`);
  if (clientData.origin !== `http://${host}`) throw new Error(`origin ${clientData.origin}`);
  if (kind === 'create') return device;
  const authData = Buffer.from(response.authenticatorData, 'base64url');
  // rpIdHash (32) | flags: UP (0x01) and UV (0x04) required.
  const rpIdHash = createHash('sha256').update(host.replace(/:\d+$/, '')).digest();
  if (!authData.subarray(0, 32).equals(rpIdHash)) throw new Error('rpIdHash');
  if ((authData[32] & 0x05) !== 0x05) throw new Error('UP/UV flags');
  const owner = [...devices.values()].find(item => item.credential?.id === body.id);
  if (!owner) throw Object.assign(new Error('unknown credential'), { unknown: true });
  if (response.userHandle !== userHandleOf(owner)) throw new Error('userHandle');
  return owner;
}

async function passkeyRoute(path, request, response) {
  const host = request.headers.host || '';
  const rpId = host.replace(/:\d+$/, '');
  const entry = { at: Date.now(), path };
  passkeyLog.push(entry);
  if (path === '/api/passkey/login/options') {
    const challenge = randomBytes(32).toString('base64url');
    loginChallenges.set(challenge, Date.now() + 120000);
    while (loginChallenges.size > 32) loginChallenges.delete(loginChallenges.keys().next().value);
    return json(response, 200, { publicKey: { challenge, rpId, userVerification: 'required', timeout: 120000 } });
  }
  if (path === '/api/passkey/login') {
    while (loginFailures.length && Date.now() - loginFailures[0] > 600000) loginFailures.shift();
    if (loginFailures.length >= 10) return json(response, 429, { error: '失敗が続いたため、しばらく待ってからやり直してください' });
    try {
      const data = JSON.parse((await body(request)).toString() || 'null');
      entry.body = data;
      const device = checkCeremony('get', data, host);
      entry.ok = true;
      console.log(`[passkey] login ok (${device.name})`);
      return json(response, 200, newSession(device));
    } catch (error) {
      loginFailures.push(Date.now());
      entry.error = error.message;
      console.log(`[passkey] login rejected: ${error.message}`);
      if (error.unknown) {
        return json(response, 401, { error: 'このスマホの登録は解除されています。PCで新しいペアリングコードを表示してください。', unknownCredential: true });
      }
      return json(response, 400, { error: '認証に失敗しました' });
    }
  }
  const device = ticketDevice(request);
  if (!device) return json(response, 401, { error: 'ペアリングの有効期限が切れました。もう一度コードを入力してください' });
  if (path === '/api/passkey/register/options') {
    const challenge = randomBytes(32).toString('base64url');
    device.challenge = { value: challenge, expires: Date.now() + 120000 };
    const label = `cmdn (mock-pc)`;
    return json(response, 200, { publicKey: {
      challenge,
      rp: { id: rpId, name: 'cmdn' },
      user: { id: userHandleOf(device), name: label, displayName: label },
      pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
      timeout: 120000,
      attestation: 'none',
      authenticatorSelection: { userVerification: 'required', residentKey: 'required', requireResidentKey: true },
    } });
  }
  if (path === '/api/passkey/register') {
    try {
      const data = JSON.parse((await body(request)).toString() || 'null');
      entry.body = data;
      checkCeremony('create', data, host, device);
      device.credential = { id: data.id };
      device.ticket = null;
      entry.ok = true;
      console.log(`[passkey] register ok (${device.name})`);
      return json(response, 200, newSession(device));
    } catch (error) {
      entry.error = error.message;
      console.log(`[passkey] register rejected: ${error.message}`);
      return json(response, 400, { error: '認証に失敗しました' });
    }
  }
  return json(response, 404, { error: 'not found' });
}

const server = createServer(async (request, response) => {
  const url = new URL(request.url, 'http://x');
  const path = url.pathname;
  try {
    if (path === '/api/pair' && request.method === 'POST') {
      const { code, name } = JSON.parse((await body(request)).toString() || '{}');
      if (code !== pairCode) return json(response, 400, { error: 'コードが違うか、有効期限が切れています' });
      const ticket = randomBytes(32).toString('base64url');
      const device = { id: randomBytes(16).toString('hex'), name, credential: null, ticket, ticketExpires: Date.now() + 600000, challenge: null };
      devices.set(device.id, device);
      issuedTickets.push(ticket);
      console.log(`[pair] ${name}`);
      return json(response, 200, { ticket, device: { id: device.id, name } });
    }
    if (path.startsWith('/api/passkey/') && request.method === 'POST') return passkeyRoute(path, request, response);
    // Like cmdn: no session needed, and none is touched.
    if (path === '/api/web-version' && request.method === 'GET') {
      webVersionChecks.push({ at: Date.now(), session: Boolean(request.headers['x-cmdn-session']) });
      response.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
      return response.end(JSON.stringify({ version: webOverride?.version || await builtVersion() }));
    }
    if (path.startsWith('/api/')) {
      const session = request.headers['x-cmdn-session'];
      if (!sessionValid(session)) return json(response, 401, { error: 'ロックを解除してください', reauth: true });
      touchSession(session);
      if (path === '/api/vapid') return json(response, 200, { publicKey: vapidKey });
      if (path === '/api/push') {
        const raw = (await body(request)).toString();
        const data = raw ? JSON.parse(raw) : null;
        if (request.method === 'DELETE' && typeof data?.endpoint !== 'string') return json(response, 400, { error: 'endpoint がありません' });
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
    if (path === '/mock/log') {
      return json(response, 200, {
        log, pushes, passkeys: passkeyLog, issuedSessions, issuedTickets, webVersionChecks,
        sessions: [...sessions.values()].map(({ deviceId, lastActive }) => ({ deviceId, lastActive })),
        sizes,
        panes: [...panes.values()].map(p => ({ id: p.id, owner: p.owner, size: p.size, remote: Object.fromEntries(p.remote) })),
      });
    }
    if (path === '/mock/web-version' && request.method === 'POST') {
      const { version, serve } = JSON.parse((await body(request)).toString() || '{}');
      webOverride = typeof version === 'string' && /^[A-Za-z0-9]{1,64}$/.test(version) ? { version, serve: Boolean(serve) } : null;
      console.log(`[web-version] ${webOverride ? `${version}${serve ? ' (served)' : ''}` : 'built'}`);
      return json(response, 200, { version: webOverride?.version || await builtVersion() });
    }
    if (path === '/mock/bump' && request.method === 'POST') {
      if (url.searchParams.has('legacy')) legacy = url.searchParams.get('legacy') === '1';
      const workspace = workspaces.find(item => item.path === url.searchParams.get('path'));
      if (workspace) bump(workspace, url.searchParams.has('at') ? Number(url.searchParams.get('at')) : undefined);
      broadcastState();
      return json(response, 200, workspaces.map(({ path, updatedAt }) => ({ path, updatedAt })));
    }
    if (path === '/mock/sessions' && request.method === 'POST') {
      for (const key of ['off', 'empty']) if (url.searchParams.has(key)) sessionMode[key] = url.searchParams.get(key) === '1';
      if (url.searchParams.has('slow')) sessionMode.slow = Number(url.searchParams.get('slow')) || 0;
      broadcastState();
      return json(response, 200, sessionMode);
    }
    if (path === '/mock/drop' && request.method === 'POST') {
      for (const client of clients) client.socket.destroy();
      return json(response, 200, {});
    }
    if (path === '/mock/expire-sessions' && request.method === 'POST') {
      sessions.clear();
      return json(response, 200, {});
    }
    if (path === '/mock/lock' && request.method === 'POST') {
      sessions.clear();
      closeClients(client => client.authed, 4403);
      return json(response, 200, {});
    }
    if (path === '/mock/revoke' && request.method === 'POST') {
      devices.clear();
      sessions.clear();
      closeClients(client => client.authed, 4401);
      return json(response, 200, {});
    }
    if (path === '/mock/width' && request.method === 'POST') {
      widthMode.off = url.searchParams.get('off') === '1';
      broadcastState();
      return json(response, 200, widthMode);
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
    let data = await readFile(file);
    if (webOverride?.serve && file === normalize(join(root, 'index.html'))) {
      data = data.toString('utf8').replace(/(<meta name="cmdn-web-version" content=")[^"]*/, `$1${webOverride.version}`);
    }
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
    bump(workspaceOf(p.id));
    broadcastState();
  }
}, 4000);

server.listen(port, '127.0.0.1', () => {
  console.log(`cmdn remote mock on http://localhost:${port}/  pairing code: ${pairCode}`);
  console.log(`pair link: http://localhost:${port}/#pair=${pairCode}`);
});
