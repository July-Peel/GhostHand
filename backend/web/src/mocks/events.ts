import type { ProbeLiveDelta } from '../state/probeStore'

/** Start a dev-only simulated probe SSE ticker so Overview & Probe pages show live motion. */
export function startMockProbeStream(onDelta: (delta: ProbeLiveDelta) => void): () => void {
  let seq = 21
  const timer = window.setInterval(() => {
    seq += 1
    const latUs = Math.round(21_000 + Math.random() * 5_500)
    const now = Date.now()
    onDelta({
      device_id: 'dev_linux_edge',
      target_id: 't_api_edge',
      conn_gen: 4,
      revision: 3,
      sample_no: seq,
      sampled_at: now - 40,
      received_at: now,
      outcome: 'ok',
      latency_us: latUs,
      dns_us: 1800,
      family: 'ipv4',
      effective_interval_ms: 15000,
    })
  }, 5000)
  return () => window.clearInterval(timer)
}
