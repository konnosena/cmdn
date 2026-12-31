import { TerminalView } from './remote/term-view.js';
import { icon } from './icons.js';

const get = id => document.getElementById('pc-' + id);
const api = window.cmdn;

function button(label, active, click) {
  const item = document.createElement('button');
  item.classList.toggle('is-current', active);
  item.setAttribute('aria-pressed', String(active));
  const name = document.createElement('span');
  name.className = 'truncate cmd-tab-label';
  name.textContent = label;
  item.append(name);
  item.onclick = click;
  return item;
}

const timeFormat = new Intl.DateTimeFormat('ja-JP', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' });
const lastUsed = time => time > 0 ? '最終接続 ' + timeFormat.format(time) : '';

// One row of a .remote-devices list: name, a muted line of facts, then actions.
function deviceItem(name, facts, actions) {
  const row = document.createElement('li');
  row.className = 'remote-device';
  const details = document.createElement('span');
  details.className = 'remote-device-details';
  const title = document.createElement('span');
  title.className = 'remote-device-name truncate';
  title.textContent = title.title = name;
  const meta = document.createElement('span');
  meta.className = 'remote-device-meta truncate';
  meta.append(...facts.filter(([text]) => text).flatMap(([text, className], index) => {
    const part = document.createElement('span');
    part.textContent = text;
    if (className) part.className = className;
    return index ? [' · ', part] : [part];
  }));
  details.append(title, meta);
  const group = document.createElement('span');
  group.className = 'remote-device-actions';
  group.append(...actions);
  row.append(details, group);
  return row;
}

export function setupPC(appearance, focusLocal) {
  const dialog = get('dialog');
  const local = document.querySelector('.app-columns');
  const view = get('view');
  const info = (text, error = false) => {
    get('info').textContent = text || '';
    get('info').hidden = !text;
    if (error) get('info').dataset.kind = 'error';
    else delete get('info').dataset.kind;
  };
  // This PC as host: null, or { kind: 'invite' | 'waiting' | 'connected', address, name, device }.
  let hosting = null;
  // A start in progress: hosting is set once it succeeds.
  let starting = false;
  let invitation;
  let addresses;
  let records = [];
  let days = 30;
  let client;
  let terminal;
  let tree;
  let folder;
  let pane;
  let attached;
  let pendingTab;
  let lastSize;
  let sent = Promise.resolve();

  get('emergency').onclick = async () => {
    get('emergency').disabled = true;
    try {
      await api.pcEmergency();
      get('panic').open = false;
      get('invite').value = '';
      await refreshDevices();
      info('すべての登録を解除しました。');
    } catch (error) { info(error.message, true); }
    finally { get('emergency').disabled = false; }
  };

  const approval = get('approval');
  let requestId;
  function answer(allow) {
    const id = requestId;
    requestId = null;
    approval.close();
    if (id) api.pcApprove(id, allow).catch(error => info(error.message, true));
  }
  get('allow').onclick = () => answer(true);
  get('deny').onclick = () => answer(false);
  approval.oncancel = event => { event.preventDefault(); answer(false); };
  api.onPcApproval(({ id, peer }) => {
    requestId = id;
    get('request').textContent = peer;
    approval.showModal();
    get('deny').focus();
  });
  api.onApprovalEnded?.(({ id }) => {
    if (id === requestId) { requestId = null; approval.close(); }
  });

  async function history() {
    if (!get('audit').open) return;
    try {
      const entries = await api.pcHistory();
      const items = entries.map(entry => {
        const row = document.createElement('p');
        const stamp = document.createElement('time');
        stamp.textContent = new Date(entry.time).toLocaleString('ja-JP');
        row.append(stamp, (entry.incoming ? '受信' : '送信') + ' · ' + entry.peer + ' · ' + entry.event);
        return row;
      });
      get('history').replaceChildren(...(items.length ? items : ['履歴はありません。']));
    } catch (error) { get('history').textContent = error.message; }
  }
  get('audit').ontoggle = history;

  function confirmButton(label, consequence, action) {
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.className = 'toolbar-button';
    remove.textContent = label;
    remove.onclick = async () => {
      if (remove.dataset.confirm !== 'yes') {
        remove.dataset.confirm = 'yes';
        remove.textContent = '確定';
        if (consequence()) info(consequence());
        setTimeout(() => { remove.dataset.confirm = ''; remove.textContent = label; }, 5000);
        return;
      }
      await action();
    };
    return remove;
  }
  async function forget(device) {
    try {
      await api.pcForget(device.id);
      await refreshDevices();
      info(device.name + ' の登録を解除しました。');
    } catch (error) { info(error.message, true); }
  }
  function peerRow(device) {
    const live = hosting?.kind === 'connected' && hosting.device === device.id;
    const facts = device.legacy ? [['再登録が必要です', 'remote-device-warn']]
      : [[device.android ? 'Android' : 'PC'], [device.address], live ? ['接続中', 'remote-device-state'] : [lastUsed(device.lastUsed)]];
    const remove = confirmButton('登録解除', () => hosting ? '登録を解除すると待ち受けも終了します。' : '', () => forget(device));
    remove.setAttribute('aria-label', device.name + ' の登録を解除');
    return deviceItem(device.name, facts, [remove]);
  }
  function targetRow(device) {
    const ip = document.createElement('input');
    ip.value = device.address;
    ip.spellcheck = false;
    ip.setAttribute('aria-label', device.name + ' のIPv4アドレス');
    const join = document.createElement('button');
    join.type = 'button';
    join.className = 'toolbar-button';
    join.textContent = '接続';
    join.disabled = !!client || !!device.legacy;
    join.onclick = () => connect(ip.value.trim(), device);
    ip.onkeydown = event => { if (event.key === 'Enter' && !join.disabled) join.click(); };
    const remove = confirmButton('削除', () => '', () => forget(device));
    remove.setAttribute('aria-label', device.name + ' を削除');
    const facts = device.legacy ? [['再登録が必要です', 'remote-device-warn']] : [[lastUsed(device.lastUsed)]];
    return deviceItem(device.name, facts, [ip, join, remove]);
  }

  function render() {
    const incoming = records.filter(item => item.incoming);
    const targets = records.filter(item => !item.incoming);
    const connected = client?.connected;

    get('open').hidden = !hosting;
    get('open').textContent = hosting?.kind === 'connected' ? hosting.name + ' が接続中' : hosting?.kind === 'waiting' ? '待ち受け中' : '招待中';
    get('open').title = get('open').textContent;

    const state = get('host-state');
    state.textContent = hosting?.kind === 'connected' ? hosting.name + ' が接続中'
      : hosting?.kind === 'waiting' ? hosting.address + ' で待ち受け中'
      : hosting?.kind === 'invite' ? hosting.address + ' で招待中' : '';
    state.hidden = !state.textContent;
    get('address').hidden = get('share').hidden = !!hosting;
    get('wait').hidden = !!hosting || !incoming.some(item => !item.legacy);
    get('address').disabled = get('share').disabled = get('wait').disabled = starting || addresses?.length === 0;
    get('stop').hidden = !hosting;
    get('stop').textContent = hosting?.kind === 'invite' ? 'キャンセル' : '待ち受けを終了';
    get('invite-view').hidden = hosting?.kind !== 'invite' || !invitation;
    get('allowed').hidden = get('expiry-row').hidden = !incoming.length;
    get('peers').replaceChildren(...incoming.map(peerRow));
    get('days').value = String(days);

    get('client-live').hidden = !connected;
    get('client-state').textContent = connected ? client.ip + ' に接続中' : '';
    get('saved').hidden = !!connected || !targets.length;
    get('targets').replaceChildren(...targets.map(targetRow));
    get('join').hidden = !!connected;
    get('invite').disabled = get('connect').disabled = !!client;
  }
  function apply(list) {
    records = Array.isArray(list?.devices) ? list.devices : [];
    if ([7, 30, 90].includes(list?.days)) days = list.days;
    render();
  }
  async function refreshDevices() {
    try { apply(await api.pcDevices()); } catch (error) { info(error.message, true); }
  }
  get('days').onchange = async () => {
    try { apply(await api.pcSetExpiry(Number(get('days').value))); }
    catch (error) { info(error.message, true); render(); }
  };

  function clearInvitation() {
    clearInterval(invitation?.timer);
    invitation = undefined;
    get('code').value = '';
    get('qr').removeAttribute('src');
  }
  function countdown() {
    if (!invitation) return;
    const left = Math.max(0, Math.ceil((invitation.expiresAt - Date.now()) / 1000));
    get('expiry').textContent = `残り ${Math.floor(left / 60)}:${String(left % 60).padStart(2, '0')}`;
  }
  async function showInvitation(code) {
    clearInvitation();
    invitation = { code, expiresAt: Date.now() + 5 * 60_000 };
    invitation.timer = setInterval(countdown, 1000);
    countdown();
    get('code').value = code;
    try {
      const svg = await api.pcQr(code);
      if (invitation?.code === code) get('qr').src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(svg);
    } catch (error) { info(error.message, true); }
  }

  async function openSettings() {
    if (dialog.open) return;
    info('');
    render();
    dialog.showModal();
    void history();
    void refreshDevices();
    if (hosting) return;
    try {
      addresses = await api.pcAddresses();
      const previous = get('address').value;
      get('address').replaceChildren(...addresses.map(ip => new Option(ip, ip)));
      if (addresses.includes(previous)) get('address').value = previous;
      if (!addresses.length) info('LANかTailscaleのアドレスがありません。', true);
    } catch (error) { info(error.message, true); }
    render();
  }
  get('open').onclick = openSettings;
  api.onPcSettings(openSettings);
  get('close').onclick = () => dialog.close();
  get('share').onclick = () => start('enroll');
  get('wait').onclick = () => start('saved');
  async function start(mode) {
    if (hosting || starting) return;
    starting = true;
    render();
    try {
      const address = get('address').value;
      const code = await api.pcShare(address, mode);
      info('');
      hosting = mode === 'saved' ? { kind: 'waiting', address } : { kind: 'invite', address };
      if (code) await showInvitation(code);
    } catch (error) { info(error.message, true); }
    starting = false;
    render();
  }
  async function copyInvitation() {
    try {
      await api.pcCopy(get('code').value);
      info('招待をコピーしました。');
    } catch (error) { info(error.message, true); }
  }
  get('copy').onclick = copyInvitation;
  get('code').oncopy = event => { event.preventDefault(); void copyInvitation(); };
  get('code').ondragstart = event => event.preventDefault();
  get('stop').onclick = api.pcStop;
  api.onPcStatus(({ connected, name, device, reason, waiting, address }) => {
    void history();
    if (connected || waiting) clearInvitation();
    hosting = connected ? { kind: 'connected', name, device, address: hosting?.address }
      : waiting ? { kind: 'waiting', address } : null;
    if (!hosting) clearInvitation();
    info(connected || waiting ? '' : reason, false);
    void refreshDevices();
    render();
  });

  function showRemote(on) {
    local.hidden = on;
    view.hidden = !on;
    get('switch').textContent = on ? 'このPCに戻る' : client?.ip || '';
    if (!on) focusLocal();
    else if (attached) terminal.focus();
  }
  get('switch').onclick = () => showRemote(view.hidden);

  function leave(reason) {
    if (!client) return;
    api.pcDisconnect();
    client = tree = folder = pane = attached = pendingTab = undefined;
    terminal?.clear();
    get('folders').replaceChildren();
    get('tabs').replaceChildren();
    get('switch').hidden = true;
    showRemote(false);
    render();
    if (!dialog.open) void openSettings().then(() => info(reason));
    else { info(reason); void refreshDevices(); void history(); }
  }
  get('leave').onclick = get('disconnect').onclick = () => leave('接続を切りました。');

  function send(message) {
    const target = client;
    sent = sent.then(() => {
      if (target && target === client) return api.pcSend(message);
    }).catch(() => {
      if (target === client) leave('送信できなかったため切断しました。');
    });
  }

  function resize() {
    if (!attached || !terminal.natural || lastSize === terminal.natural) return;
    lastSize = terminal.natural;
    send({ type: 'resize', pane: attached, ...lastSize });
  }
  function createTerminal() {
    const settings = appearance();
    terminal = new TerminalView({
      display: { fontSize: settings.fontSize || 14, theme: settings.theme || {}, lineHeight: 1, contrast: 1 },
      onNaturalSize: resize,
      onInput(data) {
        if (attached && !view.hidden) send({ type: 'input', pane: attached, data, claim: true });
      },
    });
    terminal.mount(get('terminal'));
    const term = terminal.terminal;
    term.attachCustomKeyEventHandler(event => {
      if (event.type !== 'keydown' || !event.ctrlKey || event.altKey || event.isComposing) return true;
      const key = event.key.toLowerCase();
      if (key === 'c' && term.hasSelection()) api.writeClipboard(term.getSelection());
      else if (key === 'v') {
        const id = attached;
        const source = client;
        navigator.clipboard.readText().then(text => {
          if (source === client && id === attached && !view.hidden) {
            terminal.lastUserEvent = performance.now();
            term.paste(text);
          }
        }).catch(() => info('クリップボードを読み取れません。'));
      } else return true;
      event.preventDefault();
      return false;
    });
  }

  function message(text, start = false) {
    get('terminal').hidden = true;
    get('empty').hidden = false;
    get('message').textContent = text;
    get('start').hidden = !start;
  }
  function select(next, selected) {
    if (folder?.path !== next?.path) pendingTab = null;
    folder = next;
    const tab = folder?.tabs.find(t => t.active) || folder?.tabs[0];
    const target = selected || tab?.panes[0];
    if (pane?.id !== target?.id || pane?.running !== target?.running || !target) {
      if (pane) send({ type: 'detach' });
      attached = null;
      pane = target;
      if (pane?.running) {
        message('接続中…');
        send({ type: 'attach', pane: pane.id });
      } else if (pane) message('このペインは停止しています。', true);
      else message(folder ? 'タブを追加してください。' : '接続先でフォルダーを開いてください。');
    }
    renderList();
    if (attached && !view.hidden && !dialog.open && document.activeElement === document.body) terminal.focus();
  }

  function renderList() {
    const items = tree.workspaces.map(workspace => {
      const item = button(workspace.name || workspace.path, workspace === folder, () => select(workspace));
      const path = document.createElement('small');
      path.className = 'truncate';
      path.textContent = item.title = workspace.path;
      item.append(path);
      return item;
    });
    get('folders').replaceChildren(...items);
    const tabs = (folder?.tabs || []).flatMap(tab => tab.panes.map(p => {
      const label = tab.name || tab.title || p.label + ' ' + tab.number;
      const item = button(label + (tab.panes.length > 1 ? ' · ' + p.number : ''), pane?.id === p.id, () => select(folder, p));
      item.classList.add('cmd-tab');
      if (p.activity) {
        const activity = document.createElement('span');
        activity.className = 'activity-icon';
        activity.dataset.activity = p.activity;
        item.append(activity);
      }
      item.title = label + ' (' + p.label + ')';
      if (['cmd', 'powershell', 'wsl'].includes(p.shell)) {
        const glyph = icon(p.shell);
        glyph.classList.add('cmd-tab-shell');
        glyph.dataset.shell = p.shell;
        item.prepend(glyph);
      }
      return item;
    }));
    get('tabs').replaceChildren(...tabs);
    get('tabs').querySelector('.is-current')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    get('add').disabled = !folder || folder.canAdd === false;
    get('add').hidden = folder?.canAdd === false;
  }
  get('start').onclick = () => {
    if (pane) send({ type: 'start', pane: pane.id });
  };
  get('add').onclick = () => {
    if (!folder || folder.canAdd === false) return;
    pendingTab = new Set(folder.tabs.map(t => t.key));
    send({ type: 'open-tab', workspace: folder.path, shell: pane?.shell || 'cmd' });
  };

  view.addEventListener('keydown', event => {
    if (!event.ctrlKey || event.altKey || event.metaKey || event.isComposing || !folder) return;
    const panes = folder.tabs.flatMap(tab => tab.panes);
    let next;
    if (event.key === 'Tab' && panes.length) {
      const index = panes.findIndex(p => p.id === pane?.id);
      next = panes[(index + (event.shiftKey ? -1 : 1) + panes.length) % panes.length];
    } else if (!event.shiftKey && /^[1-9]$/.test(event.key)) {
      next = event.key === '9' ? panes.at(-1) : panes[Number(event.key) - 1];
    } else if (event.shiftKey && event.code === 'KeyT') {
      if (!event.repeat) get('add').click();
    } else return;
    event.preventDefault();
    event.stopPropagation();
    if (next) select(folder, next);
  }, true);

  function receive(buffer) {
    const [kind] = new Uint8Array(buffer, 0, 1);
    const data = new Uint8Array(buffer, 1);
    if (kind === 2) return leave('接続が終了しました。');
    if (kind === 1) {
      if (attached) terminal.write(data);
      return;
    }
    const event = JSON.parse(new TextDecoder().decode(data));
    if (event.type === 'state') {
      tree = event.state;
      const next = tree.workspaces.find(w => w.path === (folder?.path || tree.activeWorkspace)) || tree.workspaces[0];
      const added = pendingTab && next?.tabs.find(tab => !pendingTab.has(tab.key));
      if (added) pendingTab = null;
      select(next, added?.panes[0] || next?.tabs.flatMap(t => t.panes).find(p => p.id === pane?.id));
    } else if (event.type === 'attached' && event.pane === pane?.id) {
      attached = event.pane;
      lastSize = null;
      get('terminal').hidden = false;
      get('empty').hidden = true;
      if (!terminal) createTerminal();
      terminal.reset(event.cols, event.rows);
      resize();
      if (!view.hidden && !dialog.open) terminal.focus();
    } else if (event.type === 'size' && event.pane === attached) terminal.setSize(event.cols, event.rows);
    else if (event.type === 'exit' && event.pane === attached) {
      attached = null;
      message('終了しました。', true);
    } else if (event.type === 'error') {
      pendingTab = null;
      message(event.message, !!pane);
    }
  }

  get('join').onsubmit = event => {
    event.preventDefault();
    void connect(get('invite').value.trim());
  };
  async function connect(invitation, device) {
    if (client) return;
    const target = { ip: device ? device.name + ' · ' + invitation : invitation.split(':')[1] || invitation };
    message('接続中…');
    client = target;
    get('add').hidden = false;
    render();
    info(device ? 'Windows Helloで本人確認してください。'
      : 'Windows Helloで本人確認し、接続先のPCで登録を承認してください。初回は確認が2回あります。');
    try {
      await api.pcConnect(invitation, buffer => {
        if (client !== target) return;
        try { receive(buffer); } catch { leave('接続先のデータを読み取れませんでした。'); }
      }, device?.id);
      if (client !== target) return;
      target.connected = true;
      get('invite').value = '';
      get('switch').hidden = false;
      get('name').textContent = target.ip;
      info('');
      render();
      dialog.close();
      showRemote(true);
    } catch (error) {
      client = undefined;
      render();
      info(error.message, true);
    }
    void refreshDevices();
  }
}
