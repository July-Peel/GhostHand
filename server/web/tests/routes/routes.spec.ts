/**
 * B-T01: Route resolution, deep-link sanitization, and reserved `/devices/new` verification.
 */
import assert from 'node:assert/strict'
import { parseRoute, sanitizeRedirectTarget } from '../../src/app/router'

export function runRouteTests() {
  assert.deepEqual(parseRoute('/'), { kind: 'overview' })
  assert.deepEqual(parseRoute('/devices/new'), { kind: 'pairing' })
  assert.deepEqual(parseRoute('/devices/dev_01'), { kind: 'device', deviceId: 'dev_01' })
  assert.deepEqual(parseRoute('/devices/dev_01/chat'), { kind: 'device_chat', deviceId: 'dev_01' })
  assert.deepEqual(parseRoute('/devices/dev_01/probe'), { kind: 'device_probe', deviceId: 'dev_01' })
  assert.deepEqual(parseRoute('/devices/dev_01/terminal'), { kind: 'device_terminal', deviceId: 'dev_01' })
  assert.deepEqual(parseRoute('/devices/dev_01/music'), { kind: 'device_music', deviceId: 'dev_01' })
  assert.deepEqual(parseRoute('/devices/dev_01/sms'), { kind: 'device_sms', deviceId: 'dev_01' })
  assert.deepEqual(parseRoute('/chat'), { kind: 'free_chat' })
  assert.deepEqual(parseRoute('/settings'), { kind: 'settings', section: 'model' })
  assert.deepEqual(parseRoute('/settings/audio'), { kind: 'settings', section: 'audio' })
  assert.deepEqual(parseRoute('/settings/security'), { kind: 'settings', section: 'security' })
  assert.deepEqual(parseRoute('/settings/account'), { kind: 'settings', section: 'security' })
  assert.equal(parseRoute('/devices/new/chat').kind, 'not_found')
  assert.equal(parseRoute('/api/unknown').kind, 'not_found')

  // Deep-link redirect whitelist rejects external or unregistered targets.
  assert.equal(sanitizeRedirectTarget('//evil.example/phish'), '/')
  assert.equal(sanitizeRedirectTarget('/api/session'), '/')
}
