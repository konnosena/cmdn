// Requests that programs make through OSC sequences: clipboard writes (52) and notifications (9, 777, 99).

// The longest OSC 52 payload taken, in base64 characters: 4 MiB, about 3 MiB of text.
export const clipboardPayloadLimit = 4 * 1024 * 1024;
// The longest OSC 9 or 777 payload read as a notification, and the longest OSC 99 chunk.
export const notificationPayloadLimit = 64 * 1024;
export const titleLength = 100;
export const bodyLength = 500;
// What OSC 99 keeps of a notification while its chunks arrive, in UTF-16 units.
const kittyTitleLimit = 1024;
const kittyBodyLimit = 4096;
const kittyPendingLimit = 16;

// Matches notification::clean on the native side: control characters (and bidirectional
// overrides) become spaces, runs of spaces collapse, and text past the limit ends in an ellipsis.
export function cleanText(text, limit) {
  const cleaned = String(text).toWellFormed()
    .replace(/[\p{Cc}\u202A-\u202E\u2066-\u2069]/gu, ' ')
    .replace(/ {2,}/g, ' ')
    .replace(/^ | $/g, '');
  const characters = Array.from(cleaned);
  return characters.length > limit ? `${characters.slice(0, limit - 1).join('')}…` : cleaned;
}

// Base64 to UTF-8 text, or undefined when it is not base64.
export function decodeBase64(text) {
  let binary;
  try {
    binary = atob(text);
  } catch {
    return undefined;
  }
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index++) bytes[index] = binary.charCodeAt(index);
  return new TextDecoder().decode(bytes);
}

// The text an OSC 52 `Pc;Pd` asks to copy, or undefined. Reads (`?`) are never answered,
// as in Windows Terminal, and an empty payload does not clear the clipboard.
export function clipboardText(data) {
  const separator = data.indexOf(';');
  if (separator < 0 || data.length - separator - 1 > clipboardPayloadLimit) return undefined;
  const targets = data.slice(0, separator);
  const payload = data.slice(separator + 1);
  if (!/^[cpqs0-7]*$/.test(targets) || !payload || payload === '?') return undefined;
  return decodeBase64(payload) || undefined;
}

// Assembles kitty's OSC 99 notifications, `metadata;payload`, from their chunks.
// Only i= (id), d= (done), p= (title or body) and e= (base64) are read; nothing is ever answered.
export class KittyNotifications {
  constructor() {
    this.pending = new Map();
  }

  clear() {
    this.pending.clear();
  }

  // Returns { title, body } once a notification is complete.
  handle(data) {
    if (data.length > notificationPayloadLimit) return undefined;
    const separator = data.indexOf(';');
    const metadata = separator < 0 ? data : data.slice(0, separator);
    const payload = separator < 0 ? '' : data.slice(separator + 1);
    const keys = new Map();
    for (const field of metadata.split(':')) {
      const equals = field.indexOf('=');
      if (equals > 0) keys.set(field.slice(0, equals), field.slice(equals + 1));
    }
    const type = keys.get('p') ?? 'title';
    const id = keys.get('i') ?? '';
    // Queries (?), close and alive requests stand alone; icons and buttons are not shown but may end a notification.
    if (!['title', 'body', 'icon', 'buttons'].includes(type) || !/^[\w.+-]{0,64}$/.test(id)) return undefined;

    const notification = this.pending.get(id) ?? { title: '', body: '' };
    this.pending.delete(id);
    if (type === 'title' || type === 'body') {
      const text = keys.get('e') === '1' ? decodeBase64(payload) : payload;
      if (text === undefined) return undefined;
      const limit = type === 'title' ? kittyTitleLimit : kittyBodyLimit;
      notification[type] = (notification[type] + text).slice(0, limit);
    }
    if (keys.get('d') === '0') {
      if (this.pending.size >= kittyPendingLimit) this.pending.delete(this.pending.keys().next().value);
      this.pending.set(id, notification);
      return undefined;
    }
    return notification.title || notification.body ? notification : undefined;
  }
}
