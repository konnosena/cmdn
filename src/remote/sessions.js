// The PC's Claude Code, Codex, agy and OpenCode sessions, as the session list shows them.

// A tool the PC adds later still shows, under its own id.
const toolLabels = { claude: 'Claude', codex: 'Codex', agy: 'agy', opencode: 'OpenCode' };
export const toolLabel = tool => toolLabels[tool] || tool;

export const groups = ['今日', '昨日', '過去7日間', 'それ以前'];

// The PC checks the id again and takes the folder only from its own scan; this only drops what could not be shown.
function valid(item) {
  return typeof item?.tool === 'string' && /^[a-z][a-z0-9-]{0,31}$/.test(item.tool)
    && typeof item.id === 'string' && item.id.length > 0 && item.id.length <= 200
    && typeof item.title === 'string' && typeof item.folder === 'string' && typeof item.path === 'string'
    && Number.isFinite(item.updated);
}

export function sessionItems(items) {
  return Array.isArray(items) ? items.filter(valid) : [];
}

export const sessionKey = ({ tool, id }) => `${tool}:${id}`;

// Calendar days between two times, so that 23:59 and 00:01 are a day apart.
function daysBetween(time, now) {
  const day = value => {
    const date = new Date(value);
    return Date.UTC(date.getFullYear(), date.getMonth(), date.getDate());
  };
  return Math.round((day(now) - day(time)) / 86_400_000);
}

export function groupOf(time, now) {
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

// Every word of the query, in the title, the folder or the tool's name.
export function matchSessions(items, query) {
  const terms = normalize(query).split(/\s+/).filter(Boolean);
  if (!terms.length) return items;
  return items.filter(item => {
    const text = normalize(`${item.title} ${item.folder} ${toolLabel(item.tool)}`);
    return terms.every(term => text.includes(term));
  });
}
