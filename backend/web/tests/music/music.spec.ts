/**
 * B-T06: Music search generation guard (late response never overwrites newer query) and recording grouping.
 */
import assert from 'node:assert/strict'
import { usePlayerStore } from '../../src/state/player'
import { groupCandidatesByRecording } from '../../src/services/music'

export function runMusicUiTests() {
  const store = usePlayerStore.getState()
  store.clearAll()

  const gen1 = store.beginSearch('dev_win')
  const gen2 = store.beginSearch('dev_win')

  // Out-of-order response from gen1 MUST be dropped.
  const appliedOld = store.completeSearch('dev_win', gen1, [{
    track_id: 'trk_wy_1', platform: 'wy', song_id: '1', title: '春三月', artist: '司南',
    album: '春三月', duration_ms: 232000, version_tag: 'original', is_original: true, qualities: [],
  }], [])
  assert.equal(appliedOld, false)

  const appliedNew = store.completeSearch('dev_win', gen2, [{
    track_id: 'trk_wy_2', platform: 'wy', song_id: '2', title: '忘记时间', artist: '胡歌',
    album: 'OST', duration_ms: 274000, version_tag: 'original', is_original: true, qualities: [],
  }], [])
  assert.equal(appliedNew, true)
  assert.equal(usePlayerStore.getState().getDeviceState('dev_win').candidates[0].title, '忘记时间')

  // Grouping separates original vs DJ versions.
  const groups = groupCandidatesByRecording([
    { track_id: 'trk_wy_1', platform: 'wy', song_id: '1', title: '春三月', artist: '司南', album: 'A', duration_ms: 232000, version_tag: 'original', is_original: true, qualities: [] },
    { track_id: 'trk_tx_1', platform: 'tx', song_id: '1', title: '春三月', artist: '司南', album: 'A', duration_ms: 232000, version_tag: 'original', is_original: true, qualities: [] },
    { track_id: 'trk_kg_2', platform: 'kg', song_id: '2', title: '春三月', artist: '司南', album: 'DJ', duration_ms: 205000, version_tag: 'dj', is_original: false, qualities: [] },
  ])
  assert.equal(groups.length, 2)
  assert.equal(groups[0].variants.length, 2)
}
