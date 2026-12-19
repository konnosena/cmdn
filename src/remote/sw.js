// No fetch handler on purpose: a cached app.js could outlive a protocol change.
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', event => event.waitUntil(self.clients.claim()));

self.addEventListener('push', event => {
  let message = {};
  try { message = event.data ? event.data.json() : {}; } catch { message = { body: event.data?.text() }; }
  const pane = typeof message.pane === 'string' ? message.pane : '';
  event.waitUntil(self.registration.showNotification(message.title || 'cmdn', {
    body: message.body || '',
    icon: 'icon-192.png',
    badge: 'icon-192.png',
    tag: pane || 'cmdn',
    renotify: true,
    data: { pane },
  }));
});

self.addEventListener('notificationclick', event => {
  event.notification.close();
  const pane = event.notification.data?.pane || '';
  const target = pane ? `/#pane=${encodeURIComponent(pane)}` : '/';
  event.waitUntil((async () => {
    const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    const client = windows.find(item => new URL(item.url).origin === self.location.origin);
    if (client) {
      await client.focus();
      client.postMessage({ type: 'open-pane', pane });
      return;
    }
    await self.clients.openWindow(target);
  })());
});
