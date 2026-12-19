// One WebSocket to cmdn, re-opened with backoff. Emits parsed JSON messages and raw output bytes.
// onAuthFailed('token') = pair again, onAuthFailed('session') = unlock again; no reconnect after either.
export class Connection {
  constructor({ token, session, onMessage, onBinary, onStatus, onAuthFailed }) {
    this.token = token;
    this.session = session;
    this.onMessage = onMessage;
    this.onBinary = onBinary;
    this.onStatus = onStatus;
    this.onAuthFailed = onAuthFailed;
    this.socket = null;
    this.authed = false;
    this.closed = false;
    this.delay = 500;
    this.timer = 0;
    this.pingTimer = 0;
    this.authTimer = 0;
    this.lastMessage = 0;
    this.wake = () => {
      if (document.visibilityState !== 'visible' || this.closed) return;
      if (!this.socket || this.socket.readyState > WebSocket.OPEN || Date.now() - this.lastMessage > 40000) {
        this.delay = 500;
        this.reconnectNow();
      }
    };
    document.addEventListener('visibilitychange', this.wake);
    window.addEventListener('online', this.wake);
    window.addEventListener('pageshow', this.wake);
  }

  get ready() {
    return this.authed && this.socket?.readyState === WebSocket.OPEN;
  }

  connect() {
    clearTimeout(this.timer);
    this.timer = 0;
    if (this.closed) return;
    const url = `${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/api/ws`;
    const socket = new WebSocket(url);
    socket.binaryType = 'arraybuffer';
    this.socket = socket;
    this.authed = false;
    let errorText = '';
    let reauth = false;
    this.onStatus('connecting');
    socket.onopen = () => {
      this.lastMessage = Date.now();
      socket.send(JSON.stringify({ type: 'auth', token: this.token, session: this.session }));
      // A server that rejects the token without closing must not leave us waiting forever.
      clearTimeout(this.authTimer);
      this.authTimer = setTimeout(() => { if (socket === this.socket && !this.authed) socket.close(); }, 8000);
    };
    socket.onmessage = event => {
      if (socket !== this.socket) return;
      this.lastMessage = Date.now();
      if (typeof event.data !== 'string') {
        if (this.authed) this.onBinary(new Uint8Array(event.data));
        return;
      }
      let message;
      try { message = JSON.parse(event.data); } catch { return; }
      if (message.type === 'error' && message.reauth) reauth = true;
      if (!this.authed) {
        if (message.type === 'error') { errorText = message.message || ''; return; }
        if (message.type !== 'state') return;
        this.authed = true;
        clearTimeout(this.authTimer);
        this.delay = 500;
        this.onStatus('online');
        this.startPing();
      }
      if (message.type !== 'pong') this.onMessage(message);
    };
    socket.onclose = event => {
      if (socket !== this.socket) return;
      const wasAuthed = this.authed;
      this.authed = false;
      clearInterval(this.pingTimer);
      if (this.closed) return;
      if (event.code === 4401) return this.fail('token');
      if (event.code === 4403 || reauth) return this.fail('session');
      this.onStatus('offline', errorText);
      if (wasAuthed) this.schedule();
      // A close before the first state can be bad credentials or just the network (a proxy may hide the
      // close code). Ask over HTTP which one it is.
      else {
        void this.checkAuth().then(result => {
          if (this.closed || this.socket !== socket) return; // reconnected meanwhile
          if (result) this.fail(result);
          else this.schedule();
        });
      }
    };
  }

  fail(kind) {
    this.close();
    this.onAuthFailed(kind);
  }

  // '' when the credentials are fine or the PC is unreachable, else 'token' or 'session'.
  async checkAuth() {
    try {
      const response = await fetch('/api/vapid', {
        headers: { Authorization: `Bearer ${this.token}`, 'X-Cmdn-Session': this.session },
        cache: 'no-store',
      });
      if (response.status !== 401) return '';
      const body = await response.json().catch(() => ({}));
      return body.reauth ? 'session' : 'token';
    } catch {
      return '';
    }
  }

  schedule() {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      this.timer = 0;
      this.connect();
    }, this.delay);
    this.delay = Math.min(this.delay * 2, 15000);
  }

  reconnectNow() {
    const old = this.socket;
    this.socket = null;
    if (old && old.readyState <= WebSocket.OPEN) old.close();
    this.connect();
  }

  startPing() {
    clearInterval(this.pingTimer);
    this.pingTimer = setInterval(() => {
      if (Date.now() - this.lastMessage > 60000) {
        this.reconnectNow();
        return;
      }
      this.send({ type: 'ping' });
    }, 25000);
  }

  send(message) {
    if (!this.ready) return false;
    this.socket.send(JSON.stringify(message));
    return true;
  }

  close() {
    this.closed = true;
    clearTimeout(this.timer);
    clearInterval(this.pingTimer);
    clearTimeout(this.authTimer);
    document.removeEventListener('visibilitychange', this.wake);
    window.removeEventListener('online', this.wake);
    window.removeEventListener('pageshow', this.wake);
    this.socket?.close();
    this.socket = null;
  }
}
