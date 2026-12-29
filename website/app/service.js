// Shows notifications, which phones only have for service workers, and hears of clicks on them
// (see client/src/web/popup.rs). It keeps nothing of koeyo.
addEventListener('install', () => skipWaiting());
addEventListener('activate', (event) => event.waitUntil(clients.claim()));

addEventListener('notificationclick', (event) => {
  event.notification.close();
  event.waitUntil(
    (async () => {
      const [page] = await clients.matchAll({ type: 'window' });
      if (!page) return clients.openWindow('./');
      page.postMessage(event.notification.data);
      return page.focus();
    })(),
  );
});
