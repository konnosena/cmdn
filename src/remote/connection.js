// One WebSocket to cmdn, re-opened with backoff. Emits parsed JSON messages and raw output bytes.
export class Connection {
  constructor({ token, onMessage, onBinary, onStatus, onAuthFailed }) {
    this.token = token;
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
    this.onStatus('connecting');
    socket.onopen = () => {
      this.lastMessage = Date.now();
      socket.send(JSON.stringify({ type: 'auth', token: this.token }));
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
    socket.onclose = () => {
      if (socket !== this.socket) return;
      const wasAuthed = this.authed;
      this.authed = false;
      clearInterval(this.pingTimer);
      if (this.closed) return;
      this.onStatus('offline', errorText);
      if (wasAuthed) this.schedule();
      // A close before the first state can be a bad token or just the network. Only a 401 means the former.
      else {
        void this.checkToken().then(valid => {
          if (this.closed || this.socket !== socket) return; // reconnected meanwhile
          if (valid) this.schedule();
          else this.onAuthFailed();
        });
      }
    };
  }

  async checkToken() {
    try {
      const response = await fetch('/api/vapid', { headers: { Authorization: `Bearer ${this.token}` }, cache: 'no-store' });
      return response.status !== 401;
    } catch {
      return true;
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
