import { folderName } from './folder-tree.js';

export const sessionTools = { claude: 'Claude', codex: 'Codex', agy: 'agy', opencode: 'OpenCode' };
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
// The id forms each tool gives its sessions, as cmdn's backend checks them too.
const idPatterns = { claude: uuid, codex: uuid, agy: uuid, opencode: /^ses_[0-9A-Za-z]{26}$/ };
export const isSessionId = (tool, id) =>
  Object.hasOwn(idPatterns, tool) && typeof id === 'string' && idPatterns[tool].test(id);
// OpenCode's ids tell upper and lower case apart; the backend lowercases the others.
export const sessionKey = session => `${session.tool}:${session.id}`;

// While the list is shown it refreshes this often, and its times follow.
const refreshInterval = 30_000;
const loadingDelay = 300;
const groups = ['今日', '昨日', '過去7日間', 'それ以前'];

function validSession(session) {
  return Object.hasOwn(sessionTools, session?.tool) && isSessionId(session.tool, session.id)
    && typeof session.title === 'string' && typeof session.cwd === 'string'
    && Number.isFinite(session.updated);
}

// Calendar days between two times, so that 23:59 and 00:01 are a day apart.
function daysBetween(time, now) {
  const day = value => {
    const date = new Date(value);
    return Date.UTC(date.getFullYear(), date.getMonth(), date.getDate());
  };
  return Math.round((day(now) - day(time)) / 86_400_000);
}

function groupOf(time, now) {
  const days = daysBetween(time, now);
  return groups[days <= 0 ? 0 : days === 1 ? 1 : days < 7 ? 2 : 3];
}

const clock = time => {
  const date = new Date(time);
  return `${date.getHours()}:${String(date.getMinutes()).padStart(2, '0')}`;
};

export function relativeTime(time, now) {
  const days = daysBetween(time, now);
  if (days <= 0) {
    const minutes = Math.floor((now - time) / 60_000);
    if (minutes < 1) return 'たった今';
    return minutes < 60 ? `${minutes}分前` : clock(time);
  }
  if (days === 1) return `昨日 ${clock(time)}`;
  const date = new Date(time);
  const day = `${date.getMonth() + 1}/${date.getDate()}`;
  return date.getFullYear() === new Date(now).getFullYear() ? day : `${date.getFullYear()}/${day}`;
}

const normalize = text => text.normalize('NFKC').toLowerCase();

export class SessionList {
  constructor({ list, search, clear, load, open }) {
    this.list = list;
    this.search = search;
    this.clear = clear;
    this.load = load;
    this.open = open;
    this.sessions = undefined;
    this.visible = false;
    this.loading = false;
    this.again = false;
    this.rendered = '';
    this.focusKey = undefined;
    this.timer = undefined;

    search.addEventListener('input', () => {
      clear.hidden = !search.value;
      this.render();
    });
    search.addEventListener('keydown', event => {
      if (event.isComposing) return;
      if (event.key === 'Escape' && search.value) {
        event.preventDefault();
        this.clearSearch();
      } else if (event.key === 'ArrowDown' || event.key === 'Enter') {
        const row = this.rows()[0];
        if (!row) return;
        event.preventDefault();
        row.focus();
      }
    });
    clear.addEventListener('click', () => this.clearSearch());
    list.addEventListener('keydown', event => this.moveFocus(event));
    list.addEventListener('focusin', event => {
      const row = event.target.closest?.('.session-row');
      if (!row) return;
      this.focusKey = row.dataset.key;
      for (const other of this.rows()) other.tabIndex = other === row ? 0 : -1;
    });
    window.addEventListener('focus', () => {
      if (this.visible) void this.refresh();
    });
  }

  show() {
    if (this.visible) return;
    this.visible = true;
    void this.refresh();
    this.timer = setInterval(() => {
      if (!document.hidden) void this.refresh();
    }, refreshInterval);
  }

  hide() {
    this.visible = false;
    clearInterval(this.timer);
    this.timer = undefined;
  }

  clearSearch() {
    this.search.value = '';
    this.clear.hidden = true;
    this.render();
    this.search.focus();
  }

  rows() {
    return [...this.list.querySelectorAll('.session-row')];
  }

  async refresh() {
    if (this.loading) {
      this.again = true;
      return;
    }
    this.loading = true;
    // Only a slow first scan shows that it is loading.
    const slow = setTimeout(() => {
      if (!this.sessions) this.showMessage('読み込み中…');
    }, loadingDelay);
    try {
      const sessions = await this.load();
      this.sessions = Array.isArray(sessions) ? sessions.filter(validSession) : [];
    } catch (error) {
      console.error(error);
      this.sessions ??= [];
    } finally {
      clearTimeout(slow);
      this.loading = false;
    }
    this.render();
    if (this.again) {
      this.again = false;
      void this.refresh();
    }
  }

  showMessage(text) {
    const message = document.createElement('p');
    message.className = 'session-empty';
    message.textContent = text;
    this.list.replaceChildren(message);
    this.rendered = '';
  }

  render() {
    if (!this.sessions) return;
    const now = Date.now();
    const terms = normalize(this.search.value).split(/\s+/).filter(Boolean);
    const shown = this.sessions.filter(session => {
      const text = normalize(`${session.title} ${folderName(session.cwd)} ${sessionTools[session.tool]}`);
      return terms.every(term => text.includes(term));
    });
    // Skip the work, and keep the hovered row, while nothing on screen would change.
    const signature = JSON.stringify([Math.floor(now / 60_000), terms, shown]);
    if (signature === this.rendered) return;
    this.rendered = signature;

    if (!shown.length) {
      this.showMessage('セッションはありません');
      this.rendered = signature;
      return;
    }
    const focused = this.list.contains(document.activeElement);
    const scroll = this.list.scrollTop;
    const content = document.createDocumentFragment();
    let section;
    let group;
    for (const session of shown) {
      const name = groupOf(session.updated, now);
      if (name !== group) {
        group = name;
        section = document.createElement('section');
        section.className = 'session-group';
        section.setAttribute('aria-label', name);
        const heading = document.createElement('h3');
        heading.className = 'session-group-title';
        heading.textContent = name;
        section.append(heading);
        content.append(section);
      }
      section.append(this.row(session, now));
    }
    this.list.replaceChildren(content);
    this.list.scrollTop = scroll;
    const rows = this.rows();
    const current = rows.find(row => row.dataset.key === this.focusKey) || rows[0];
    current.tabIndex = 0;
    if (focused) current.focus({ preventScroll: true });
  }

  row(session, now) {
    const folder = folderName(session.cwd);
    const tool = sessionTools[session.tool];
    const time = relativeTime(session.updated, now);
    const row = document.createElement('button');
    row.className = 'session-row';
    row.type = 'button';
    row.tabIndex = -1;
    row.dataset.key = sessionKey(session);
    row.title = `${session.title}\n${session.cwd}`;
    row.setAttribute('aria-label', `${session.title}、${folder}、${tool}、${time}`);
    const title = document.createElement('span');
    title.className = 'session-title truncate';
    title.textContent = session.title;
    const meta = document.createElement('span');
    meta.className = 'session-meta';
    meta.setAttribute('aria-hidden', 'true');
    const place = document.createElement('span');
    place.className = 'session-folder truncate';
    place.textContent = folder;
    const marker = document.createElement('span');
    marker.className = 'session-tool';
    marker.dataset.tool = session.tool;
    marker.textContent = tool;
    const when = document.createElement('span');
    when.className = 'session-time';
    when.textContent = time;
    meta.append(place, marker, when);
    row.append(title, meta);
    row.addEventListener('click', () => this.open({ ...session }));
    return row;
  }

  moveFocus(event) {
    const rows = this.rows();
    const index = rows.indexOf(document.activeElement);
    if (index < 0) return;
    const next = {
      ArrowDown: rows[index + 1],
      ArrowUp: index === 0 ? this.search : rows[index - 1],
      Home: rows[0],
      End: rows.at(-1),
    }[event.key];
    if (!next) return;
    event.preventDefault();
    next.focus();
  }
}
