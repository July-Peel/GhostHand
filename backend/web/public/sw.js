const cacheName = 'ghosthand-static-v2'
const maxCachedAssets = 32

self.addEventListener('install', event => {
  event.waitUntil(self.skipWaiting())
})

self.addEventListener('activate', event => {
  event.waitUntil((async () => {
    for (const name of await caches.keys()) {
      if (name.startsWith('ghosthand-static-') && name !== cacheName) {
        await caches.delete(name)
      }
    }
    await self.clients.claim()
  })())
})

self.addEventListener('fetch', event => {
  const { request } = event
  if (request.method !== 'GET') return

  const url = new URL(request.url)
  // Strictly cache only same-origin immutable static assets under /assets/ with no signed query params.
  // Never cache /api/*, HTML navigations, SSE streams, auth cookies, or signed/query URLs.
  if (
    url.origin !== self.location.origin ||
    !url.pathname.startsWith('/assets/') ||
    url.search !== ''
  ) {
    return
  }

  event.respondWith((async () => {
    const cache = await caches.open(cacheName)
    const existing = await cache.match(request)
    if (existing) return existing

    const response = await fetch(request)
    if (response.ok && response.type === 'basic') {
      await cache.put(request, response.clone())
      const entries = await cache.keys()
      for (const entry of entries.slice(0, Math.max(0, entries.length - maxCachedAssets))) {
        await cache.delete(entry)
      }
    }
    return response
  })())
})
