const cacheName = 'ghosthand-static-v3'

self.addEventListener('install', event => {
  event.waitUntil(self.skipWaiting())
})

self.addEventListener('activate', event => {
  event.waitUntil((async () => {
    // Clear legacy theme caches so hot-swapping theme packs never serves stale assets.
    for (const name of await caches.keys()) {
      if (name.startsWith('ghosthand-static-')) {
        await caches.delete(name)
      }
    }
    await self.clients.claim()
  })())
})

self.addEventListener('fetch', () => {
  // Pass through to network so theme pack switching & /_builtin fallback are always immediate.
})
