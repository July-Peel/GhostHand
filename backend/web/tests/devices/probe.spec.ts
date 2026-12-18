/**
 * B-T02, B-T05, B-T08, B-T09: Probe eligibility, SSH zero-request guard, fixed stats formatting, and SSE dedup.
 */
import assert from 'node:assert/strict'
import { formatRatePct, isDeviceProbeEligibleClient } from '../../src/services/probes'
import { useProbeStore } from '../../src/state/probeStore'
import { getMockDevicesResponse } from '../../src/mocks/devices'

export function runProbeUiTests() {
  const { devices } = getMockDevicesResponse()
  const ssh = devices.find(d => d.ssh_managed)!
  const legacy = devices.find(d => d.id === 'dev_legacy_win')!
  const win = devices.find(d => d.id === 'dev_win_office')!

  assert.equal(isDeviceProbeEligibleClient(ssh).eligible, false)
  assert.equal(isDeviceProbeEligibleClient(legacy).eligible, false)
  assert.equal(isDeviceProbeEligibleClient(win).eligible, true)

  // Stage 1 §4.4 fixed worked example formatting (B-T09)
  assert.equal(formatRatePct(25, 1, 4), '25%（1/4）')
  assert.equal(formatRatePct(50, 2, 4), '50%（2/4）')
  assert.equal(formatRatePct(null, 0, 0), '—')

  // B-T05 / B04: Probe store deduplication by (conn_gen, revision, sample_no)
  const store = useProbeStore.getState()
  store.clearAll()
  const first = store.applyTcpDelta({
    device_id: 'dev_a', target_id: 't1', conn_gen: 2, revision: 7, sample_no: 10,
    sampled_at: 1000, received_at: 1000, outcome: 'ok', latency_us: 20000, dns_us: 1000,
    family: 'ipv4', effective_interval_ms: 15000,
  })
  const dup = store.applyTcpDelta({
    device_id: 'dev_a', target_id: 't1', conn_gen: 2, revision: 7, sample_no: 10,
    sampled_at: 1000, received_at: 1000, outcome: 'ok', latency_us: 20000, dns_us: 1000,
    family: 'ipv4', effective_interval_ms: 15000,
  })
  const oldGen = store.applyTcpDelta({
    device_id: 'dev_a', target_id: 't1', conn_gen: 1, revision: 7, sample_no: 99,
    sampled_at: 1000, received_at: 1000, outcome: 'ok', latency_us: 20000, dns_us: 1000,
    family: 'ipv4', effective_interval_ms: 15000,
  })
  assert.equal(first, true)
  assert.equal(dup, false)
  assert.equal(oldGen, false)
}
